//! Relay's restricted stateless boundary for the CC Switch native Anthropic converter.
//! Signed/encrypted reasoning replay remains disabled until tenant-bound provenance exists.
use super::{
    relay_bridge::{decode_responses_frames, validate_output, validate_stateless_request},
    streaming_codex_anthropic::AnthropicToResponsesState,
    transform_codex_anthropic::{
        anthropic_response_to_responses_with_context, responses_request_to_anthropic,
    },
    transform_codex_chat::{CodexToolContext, build_codex_tool_context_from_request},
};
use relay_core::RelayError;
use serde_json::Value;
use std::collections::HashMap;

fn invalid() -> RelayError {
    RelayError::InvalidInput("unsupported stateless Responses-to-Anthropic request".into())
}
fn upstream() -> RelayError {
    RelayError::UpstreamFailed("invalid native Anthropic response".into())
}
fn allowed_stop(value: &Value) -> bool {
    matches!(
        value.as_str(),
        Some(
            "end_turn"
                | "tool_use"
                | "stop_sequence"
                | "max_tokens"
                | "refusal"
                | "model_context_window_exceeded"
        )
    )
}
#[derive(Clone)]
pub struct CodexAnthropicBridge {
    context: CodexToolContext,
}
impl CodexAnthropicBridge {
    pub fn prepare(body: &Value, model: &str) -> Result<(Value, Self), RelayError> {
        let (request, count) = validate_stateless_request(body, model)?;
        // The existing stateless boundary validates tool history without silently dropping turns.
        // Do not accept an explicit reasoning request until signed history is tenant-bound.
        if body.pointer("/reasoning/effort").is_some() {
            return Err(invalid());
        }
        super::relay_bridge::CodexChatBridge::prepare(body, model)?;
        let context = build_codex_tool_context_from_request(&request);
        let converted = responses_request_to_anthropic(request, 512).map_err(|_| invalid())?;
        if converted
            .get("thinking")
            .is_some_and(|t| t["type"] != "disabled")
        {
            return Err(invalid());
        }
        let typed: crate::AnthropicMsgReq =
            serde_json::from_value(converted.clone()).map_err(|_| invalid())?;
        let req = typed.to_chat_req()?;
        req.validate()?;
        if req.tools.len() != count {
            return Err(invalid());
        }
        let history = body["input"].as_array();
        let calls = history.map_or(0, |a| {
            a.iter().filter(|v| v["type"] == "function_call").count()
        });
        let outputs = history.map_or(0, |a| {
            a.iter()
                .filter(|v| v["type"] == "function_call_output")
                .count()
        });
        if req
            .messages
            .iter()
            .map(|m| m.tool_calls.len())
            .sum::<usize>()
            != calls
            || req.messages.iter().filter(|m| m.role == "tool").count() != outputs
        {
            return Err(invalid());
        }
        Ok((converted, Self { context }))
    }
    pub fn finish_json(self, body: Value) -> Result<Value, RelayError> {
        if body["type"] != "message"
            || body["role"] != "assistant"
            || !allowed_stop(&body["stop_reason"])
            || body["content"].as_array().is_none_or(|a| {
                a.iter()
                    .any(|b| !matches!(b["type"].as_str(), Some("text" | "tool_use")))
            })
        {
            return Err(upstream());
        }
        let reported = crate::cc_switch::parse_usage(&body).is_some();
        let mut result = anthropic_response_to_responses_with_context(body, &self.context)
            .map_err(|_| upstream())?;
        validate_output(&result["output"])?;
        if !reported {
            result["usage"] = Value::Null;
        }
        Ok(result)
    }
    pub fn stream(self) -> CodexAnthropicStream {
        CodexAnthropicStream {
            state: AnthropicToResponsesState::with_tool_context(self.context),
            life: Life::default(),
            bytes: 0,
            sequence: 0,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Text,
    Tool,
    Closed,
}

#[derive(Default)]
struct Life {
    started: bool,
    stopped: bool,
    finish_seen: bool,
    blocks: HashMap<u64, BlockKind>,
}
pub struct CodexAnthropicStream {
    state: AnthropicToResponsesState,
    life: Life,
    bytes: usize,
    sequence: u64,
}
impl CodexAnthropicStream {
    pub fn push(&mut self, v: &Value) -> Result<Vec<Value>, RelayError> {
        self.bytes = self.bytes.saturating_add(v.to_string().len());
        if self.bytes > 16 * 1024 * 1024 || self.life.stopped || v.get("error").is_some() {
            return Err(upstream());
        }
        let event = v["type"].as_str().ok_or_else(upstream)?;
        let events = match event {
            "ping" => Vec::new(),
            "message_start"
                if !self.life.started
                    && v["message"]["role"] == "assistant"
                    && v["message"]["content"]
                        .as_array()
                        .is_some_and(|a| a.is_empty()) =>
            {
                self.life.started = true;
                self.state.handle_message_start(v)
            }
            "content_block_start" if self.life.started && !self.life.finish_seen => {
                let index = v["index"]
                    .as_u64()
                    .filter(|n| *n < 256)
                    .ok_or_else(upstream)?;
                let block = &v["content_block"];
                let kind = match block["type"].as_str() {
                    Some("text") if block["text"].is_string() => BlockKind::Text,
                    Some("tool_use")
                        if block["id"].as_str().is_some_and(|s| !s.is_empty())
                            && block["name"].as_str().is_some_and(|s| !s.is_empty())
                            && block["input"].is_object() =>
                    {
                        BlockKind::Tool
                    }
                    _ => return Err(upstream()),
                };
                if self.life.blocks.insert(index, kind).is_some() {
                    return Err(upstream());
                }
                self.state.handle_content_block_start(v)
            }
            "content_block_delta" if self.life.started && !self.life.finish_seen => {
                let index = v["index"].as_u64().ok_or_else(upstream)?;
                let delta = &v["delta"];
                let valid = match self.life.blocks.get(&index) {
                    Some(BlockKind::Text) => {
                        delta["type"] == "text_delta" && delta["text"].is_string()
                    }
                    Some(BlockKind::Tool) => {
                        delta["type"] == "input_json_delta" && delta["partial_json"].is_string()
                    }
                    _ => false,
                };
                if !valid {
                    return Err(upstream());
                }
                self.state.handle_content_block_delta(v)
            }
            "content_block_stop" if self.life.started && !self.life.finish_seen => {
                let index = v["index"].as_u64().ok_or_else(upstream)?;
                if !matches!(
                    self.life.blocks.get(&index),
                    Some(BlockKind::Text | BlockKind::Tool)
                ) {
                    return Err(upstream());
                }
                self.life.blocks.insert(index, BlockKind::Closed);
                self.state.handle_content_block_stop(v)
            }
            "message_delta"
                if self.life.started
                    && self
                        .life
                        .blocks
                        .values()
                        .all(|kind| *kind == BlockKind::Closed)
                    && !self.life.finish_seen
                    && allowed_stop(&v["delta"]["stop_reason"]) =>
            {
                self.life.finish_seen = true;
                self.state.handle_message_delta(v)
            }
            "message_stop"
                if self.life.started
                    && self.life.finish_seen
                    && self
                        .life
                        .blocks
                        .values()
                        .all(|kind| *kind == BlockKind::Closed) =>
            {
                self.life.stopped = true;
                self.state.finalize()
            }
            _ => return Err(upstream()),
        };
        decode_responses_frames(events, &mut self.sequence)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn native_anthropic_stream_rejects_reused_index_and_wrong_delta() {
        let make = || {
            CodexAnthropicBridge::prepare(
                &json!({"model":"alias","input":"hi","stream":true}),
                "claude-sonnet-4-6",
            )
            .unwrap()
            .1
            .stream()
        };
        let start = json!({"type":"message_start","message":{"id":"msg_fixture","role":"assistant","content":[]}});
        let text = json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}});
        let mut stream = make();
        stream.push(&start).unwrap();
        stream.push(&text).unwrap();
        assert!(stream.push(&json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}})).is_err());
        let mut stream = make();
        stream.push(&start).unwrap();
        stream.push(&text).unwrap();
        stream
            .push(&json!({"type":"content_block_stop","index":0}))
            .unwrap();
        assert!(stream.push(&text).is_err());
    }

    #[test]
    fn stateless_native_anthropic_boundary() {
        let (body, b) = CodexAnthropicBridge::prepare(
            &json!({"model":"alias","input":"hi","stream":true}),
            "claude-sonnet-4-6",
        )
        .unwrap();
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["model"], "claude-sonnet-4-6");
        let mut stream = b.stream();
        assert!(stream.push(&json!({"type":"message_stop"})).is_err());
        assert!(
            CodexAnthropicBridge::prepare(
                &json!({"model":"alias","input":"hi","reasoning":{"effort":"high"}}),
                "claude-sonnet-4-6"
            )
            .is_err()
        );
    }
}
