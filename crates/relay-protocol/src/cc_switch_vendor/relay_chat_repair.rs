//! Normalize the observed Gemini OpenAI-compatible tool SSE variant.
//! Based on CC Switch's stable-ID missing-index resolution, but rejects
//! ambiguous associations rather than merging unrelated calls.
use relay_core::{ChatToolCall, ChatToolCallFunction, ChatToolKind, RelayError};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn invalid() -> RelayError {
    RelayError::UpstreamFailed("invalid Gemini tool stream".into())
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    args: String,
}

impl PendingCall {
    fn record(&mut self, call: &Value) -> Result<(), RelayError> {
        if let Some(id) = call.get("id").filter(|v| !v.is_null()) {
            let id = id.as_str().ok_or_else(invalid)?;
            if !id.is_empty() {
                if !self.id.is_empty() && self.id != id {
                    return Err(invalid());
                }
                self.id = id.into();
            }
        }
        if call
            .get("type")
            .filter(|v| !v.is_null())
            .is_some_and(|v| v != "function")
        {
            return Err(invalid());
        }
        for (field, target, limit) in [
            ("name", &mut self.name, 64),
            ("arguments", &mut self.args, 128_000),
        ] {
            if let Some(value) = call["function"].get(field).filter(|v| !v.is_null()) {
                let text = value.as_str().ok_or_else(invalid)?;
                if field == "name" && target == text {
                    continue;
                }
                if target.len().saturating_add(text.len()) > limit {
                    return Err(invalid());
                }
                target.push_str(text);
            }
        }
        if self.id.len() > 128 {
            return Err(invalid());
        }
        Ok(())
    }
    fn validate(&self) -> Result<(), RelayError> {
        ChatToolCall {
            id: self.id.clone(),
            kind: ChatToolKind::Function,
            function: ChatToolCallFunction {
                name: self.name.clone(),
                arguments: self.args.clone(),
            },
        }
        .validate()
        .map_err(|_| invalid())
    }
}

/// State is request-local; no prompt/tool values are logged or retained across requests.
#[derive(Default)]
pub struct GeminiChatRepair {
    tools: BTreeMap<u64, PendingCall>,
    terminal: bool,
}
impl GeminiChatRepair {
    fn resolve_index(&self, call: &Value) -> Result<u64, RelayError> {
        let id = call["id"].as_str().filter(|id| !id.is_empty());
        let known = id.and_then(|id| self.tools.iter().find(|(_, t)| t.id == id).map(|(i, _)| *i));
        if let Some(index) = call.get("index").filter(|v| !v.is_null()) {
            let index = index.as_u64().filter(|i| *i < 128).ok_or_else(invalid)?;
            if known.is_some_and(|i| i != index) {
                return Err(invalid());
            }
            return Ok(index);
        }
        if let Some(index) = known {
            return Ok(index);
        }
        if id.is_some() {
            return (0..128)
                .find(|i| !self.tools.contains_key(i))
                .ok_or_else(invalid);
        }
        // Never guess which parallel call owns an anonymous continuation.
        if self.tools.len() == 1 && call["function"]["name"].as_str().is_none_or(str::is_empty) {
            return self.tools.keys().next().copied().ok_or_else(invalid);
        }
        Err(invalid())
    }
    pub fn repair(&mut self, chunk: &mut Value) -> Result<(), RelayError> {
        let Some(choices) = chunk["choices"].as_array_mut() else {
            return Err(invalid());
        };
        if choices.is_empty() {
            return Ok(());
        }
        if choices.len() != 1 || self.terminal || choices[0]["index"].as_u64().unwrap_or(0) != 0 {
            return Err(invalid());
        }
        let choice = &mut choices[0];
        let object = choice.as_object_mut().ok_or_else(invalid)?;
        let delta = object
            .get_mut("delta")
            .and_then(Value::as_object_mut)
            .ok_or_else(invalid)?;
        if let Some(calls) = delta.get_mut("tool_calls").filter(|v| !v.is_null()) {
            let calls = calls.as_array_mut().ok_or_else(invalid)?;
            if calls.len() > 128 || calls.iter().any(|call| !call.is_object()) {
                return Err(invalid());
            }
            // Reserve explicit indices first so a missing index cannot collide
            // with an explicit index later in the same frame.
            for call in calls
                .iter()
                .filter(|c| c.get("index").is_some_and(|v| !v.is_null()))
            {
                let index = self.resolve_index(call)?;
                self.tools.entry(index).or_default();
            }
            for call in calls {
                let index = self.resolve_index(call)?;
                let state = self.tools.entry(index).or_default();
                let repeated_name = call["function"]["name"]
                    .as_str()
                    .is_some_and(|n| !n.is_empty() && state.name == n);
                state.record(call)?;
                call["index"] = json!(index);
                if repeated_name {
                    if let Some(f) = call["function"].as_object_mut() {
                        f.remove("name");
                    }
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.terminal = true;
            if matches!(reason, "stop" | "tool_calls" | "function_call") && !self.tools.is_empty() {
                let mut ids = std::collections::HashSet::new();
                for call in self.tools.values() {
                    call.validate()?;
                    if !ids.insert(&call.id) {
                        return Err(invalid());
                    }
                }
                // Gemini's normal STOP can accompany real function calls.
                // Only rewrite it after all calls are validated.
                choice["finish_reason"] = json!("tool_calls");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gemini_unindexed_parallel_and_stop_repair() {
        let mut state = GeminiChatRepair::default();
        let mut v = json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"id":"call_a","type":"function","function":{"name":"Read","arguments":"{\"path\":"}},
            {"id":"call_b","type":"function","function":{"name":"Read","arguments":"{}"}}
        ]}}]});
        state.repair(&mut v).unwrap();
        assert_eq!(v["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
        assert_eq!(v["choices"][0]["delta"]["tool_calls"][1]["index"], 1);
        let mut tail = json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"id":"call_a","function":{"arguments":"\"fixture.txt\"}"}}
        ]},"finish_reason":"stop"}]});
        state.repair(&mut tail).unwrap();
        assert_eq!(tail["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
        assert_eq!(tail["choices"][0]["finish_reason"], "tool_calls");
    }
    #[test]
    fn malformed_arguments_and_ambiguous_anonymous_calls_fail_closed() {
        let mut state = GeminiChatRepair::default();
        let mut v = json!({"choices":[{"delta":{"tool_calls":[
            {"id":"a","function":{"name":"Read","arguments":"{}"}},
            {"id":"b","function":{"name":"Read","arguments":"{}"}}
        ]}}]});
        state.repair(&mut v).unwrap();
        assert!(state.repair(&mut json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"{}"}}]}}]})).is_err());
        let mut state = GeminiChatRepair::default();
        assert!(
            state
                .repair(&mut json!({"choices":[{"delta":{"tool_calls":[
            {"id":"a","function":{"name":"Read","arguments":"{"}}
        ]},"finish_reason":"stop"}]}))
                .is_err()
        );
    }
    #[test]
    fn malformed_choice_or_call_is_rejected_without_panicking() {
        for mut v in [
            json!({"choices":["invalid"]}),
            json!({"choices":[{"delta":"invalid"}]}),
            json!({"choices":[{"delta":{"tool_calls":[42]}}]}),
        ] {
            assert!(GeminiChatRepair::default().repair(&mut v).is_err());
        }
    }

    #[test]
    fn normal_text_stop_stays_stop() {
        let mut state = GeminiChatRepair::default();
        let mut v = json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]});
        state.repair(&mut v).unwrap();
        assert_eq!(v["choices"][0]["finish_reason"], "stop");
    }
}
