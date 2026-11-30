//! Content-free structural diagnostics for Gemini's OpenAI-compatible SSE.
//! Use the same content segment interpretation as the pinned CC Switch core.
use super::codex_chat_common::{ChatContentSegment, chat_content_segments};
use serde_json::Value;

#[derive(Default, Debug)]
struct PayloadCounts {
    text: u64,
    thinking: u64,
    tools: u64,
    refusals: u64,
}
#[derive(Default, Debug)]
struct ShapeCounts {
    missing_delta: u64,
    missing_tool_index: u64,
    non_string_arguments: u64,
    duplicate_reasoning_alias: u64,
}
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum Finish {
    #[default]
    Missing,
    Stop,
    Tools,
    Length,
    Filter,
    Other,
}
/// Stores only counters and an allowlisted terminal reason. Never stores content.
#[derive(Default, Debug)]
pub struct GeminiChatShape {
    chunks: u64,
    payload: PayloadCounts,
    shape: ShapeCounts,
    finish: Finish,
}
impl GeminiChatShape {
    pub fn observe(&mut self, raw: &Value) {
        self.chunks = self.chunks.saturating_add(1);
        let Some(choices) = raw["choices"].as_array() else {
            return;
        };
        for choice in choices {
            let delta = &choice["delta"];
            if !delta.is_object() {
                self.shape.missing_delta += 1;
            }
            for segment in chat_content_segments(&delta["content"]) {
                match segment {
                    ChatContentSegment::Text(_) => self.payload.text += 1,
                    ChatContentSegment::Thinking(_) => self.payload.thinking += 1,
                }
            }
            for key in ["reasoning", "reasoning_content"] {
                if delta[key].as_str().is_some_and(|s| !s.is_empty()) {
                    self.payload.thinking += 1;
                }
            }
            if delta.get("reasoning").is_some() && delta.get("reasoning_content").is_some() {
                self.shape.duplicate_reasoning_alias += 1;
            }
            if delta["refusal"].as_str().is_some_and(|s| !s.is_empty()) {
                self.payload.refusals += 1;
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for call in calls {
                    self.payload.tools += 1;
                    if call["index"].as_u64().is_none() {
                        self.shape.missing_tool_index += 1;
                    }
                    if call
                        .pointer("/function/arguments")
                        .is_some_and(|v| !v.is_null() && !v.is_string())
                    {
                        self.shape.non_string_arguments += 1;
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.finish = match reason {
                    "stop" => Finish::Stop,
                    "tool_calls" | "function_call" => Finish::Tools,
                    "length" => Finish::Length,
                    "content_filter" => Finish::Filter,
                    _ => Finish::Other,
                };
            }
        }
    }

    /// Do not forward a normal-stop terminal frame when no public payload has
    /// appeared. An explicit refusal/filter or length termination is different.
    pub fn empty_normal_stop(&self) -> bool {
        matches!(self.finish, Finish::Stop | Finish::Tools)
            && self.payload.text == 0
            && self.payload.tools == 0
            && self.payload.refusals == 0
    }
    pub fn needs_diagnostic(&self) -> bool {
        self.empty_normal_stop()
            || self.payload.tools > 0
            || self.shape.missing_delta > 0
            || self.shape.duplicate_reasoning_alias > 0
            || self.finish == Finish::Missing
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn empty_stop_and_thinking_only_are_not_successful_visible_output() {
        let mut shape = GeminiChatShape::default();
        shape.observe(&json!({"choices":[{"delta":{"reasoning_content":"private fixture"},"finish_reason":"stop"}]}));
        assert!(shape.empty_normal_stop());
        assert!(shape.needs_diagnostic());
        // Debug output cannot expose payloads or unknown finish reason strings.
        assert!(!format!("{shape:?}").contains("private fixture"));
    }
    #[test]
    fn tool_and_text_payloads_and_explicit_filter_are_not_empty_stop() {
        for delta in [
            json!({"content":[{"type":"text","text":"ok"}]}),
            json!({"tool_calls":[{"index":0,"function":{"name":"fixture","arguments":"{}"}}]}),
            json!({"refusal":"blocked"}),
        ] {
            let mut shape = GeminiChatShape::default();
            shape.observe(&json!({"choices":[{"delta":delta,"finish_reason":"stop"}]}));
            assert!(!shape.empty_normal_stop());
        }
        let mut shape = GeminiChatShape::default();
        shape.observe(&json!({"choices":[{"delta":{},"finish_reason":"content_filter"}]}));
        assert!(!shape.empty_normal_stop());
    }
    #[test]
    fn shape_diagnostics_count_structural_faults_without_retaining_values() {
        let mut shape = GeminiChatShape::default();
        shape.observe(&json!({"choices":[{"delta":{"reasoning":"fixture","reasoning_content":"fixture2",
            "tool_calls":[{"function":{"name":"fixture","arguments":{"private":"arg"}}}]},"finish_reason":"tool_calls"}]}));
        assert_eq!(shape.shape.missing_tool_index, 1);
        assert_eq!(shape.shape.non_string_arguments, 1);
        assert_eq!(shape.shape.duplicate_reasoning_alias, 1);
        assert!(!format!("{shape:?}").contains("fixture"));
        assert!(!format!("{shape:?}").contains("private"));
    }
}
