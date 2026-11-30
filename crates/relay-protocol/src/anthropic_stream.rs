//! Convert OpenAI chat chunks to ordered Anthropic Messages SSE events.
//! Parallel calls are buffered by provider index, then emitted in valid block order.
use relay_core::{ChatToolCall, ChatToolCallFunction, ChatToolKind, RelayError, TokenUsage};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct AnthropicEvent {
    pub name: &'static str,
    pub data: Value,
}

fn event(name: &'static str, data: Value) -> AnthropicEvent {
    AnthropicEvent { name, data }
}

fn invalid() -> RelayError {
    RelayError::UpstreamFailed("invalid or unsupported upstream chat stream".into())
}

#[derive(Default)]
struct ToolBuffer {
    id: String,
    name: String,
    arguments: String,
}

impl ToolBuffer {
    fn append(&mut self, delta: &Value) -> Result<(), RelayError> {
        if let Some(id) = delta["id"].as_str() {
            if !self.id.is_empty() && self.id != id {
                return Err(invalid());
            }
            self.id = id.into();
        }
        if delta["type"]
            .as_str()
            .is_some_and(|kind| kind != "function")
        {
            return Err(invalid());
        }
        if let Some(name) = delta["function"]["name"].as_str() {
            self.name.push_str(name);
        }
        if let Some(args) = delta["function"]["arguments"].as_str() {
            self.arguments.push_str(args);
        }
        if self.id.len() > 128 || self.name.len() > 64 || self.arguments.len() > 128_000 {
            return Err(invalid());
        }
        Ok(())
    }

    fn into_call(self) -> Result<ChatToolCall, RelayError> {
        let call = ChatToolCall {
            id: self.id,
            kind: ChatToolKind::Function,
            function: ChatToolCallFunction {
                name: self.name,
                arguments: self.arguments,
            },
        };
        call.validate().map_err(|_| invalid())?;
        Ok(call)
    }
}

#[derive(Default)]
pub struct AnthropicStream {
    text_open: bool,
    tools: BTreeMap<u64, ToolBuffer>,
    finish_reason: Option<String>,
}

impl AnthropicStream {
    pub fn start(id: &str, model: &str, prompt_tokens: u64) -> AnthropicEvent {
        event(
            "message_start",
            json!({"type":"message_start","message":{
                "id":id,"type":"message","role":"assistant","model":model,"content":[],
                "stop_reason":null,"stop_sequence":null,
                "usage":{"input_tokens":prompt_tokens,"output_tokens":0}
            }}),
        )
    }

    pub fn push(&mut self, chunk: &Value) -> Result<Vec<AnthropicEvent>, RelayError> {
        let choices = chunk["choices"].as_array().ok_or_else(invalid)?;
        if choices.is_empty() {
            return Ok(Vec::new()); // usage-only frame
        }
        if choices.len() != 1
            || choices[0]["index"].as_u64().unwrap_or(0) != 0
            || self.finish_reason.is_some()
        {
            return Err(invalid());
        }
        let choice = &choices[0];
        let delta = &choice["delta"];
        let mut out = Vec::new();
        // OpenAI reasoning text has no Anthropic signature; never fabricate one.
        if delta["reasoning_content"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
            || delta["reasoning"].as_str().is_some_and(|s| !s.is_empty())
        {
            return Err(RelayError::UpstreamFailed(
                "signed Anthropic thinking is not available from this upstream".into(),
            ));
        }
        if let Some(text) = delta["content"].as_str().filter(|s| !s.is_empty()) {
            if !self.text_open {
                self.text_open = true;
                out.push(event("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})));
            }
            out.push(event("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})));
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"]
                    .as_u64()
                    .filter(|index| *index < 128)
                    .ok_or_else(invalid)?;
                self.tools.entry(index).or_default().append(call)?;
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish_reason = Some(reason.to_owned());
        }
        Ok(out)
    }

    pub fn finish(self, usage: TokenUsage) -> Result<Vec<AnthropicEvent>, RelayError> {
        let reason =
            crate::cc_switch::map_stop_reason(self.finish_reason.as_deref()).ok_or_else(invalid)?;
        if (reason == "tool_use") == self.tools.is_empty() {
            return Err(invalid());
        }
        let mut out = Vec::new();
        if self.text_open {
            out.push(event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ));
        }
        let mut ids = std::collections::HashSet::new();
        for (offset, buffer) in self.tools.into_values().enumerate() {
            let call = buffer.into_call()?;
            if !ids.insert(call.id.clone()) {
                return Err(invalid());
            }
            let index = offset + usize::from(self.text_open);
            out.push(event("content_block_start", json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":call.id,"name":call.function.name,"input":{}}})));
            out.push(event("content_block_delta", json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":call.function.arguments}})));
            out.push(event(
                "content_block_stop",
                json!({"type":"content_block_stop","index":index}),
            ));
        }
        out.push(event("message_delta", json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":{"input_tokens":usage.prompt_tokens,"output_tokens":usage.completion_tokens}})));
        out.push(event("message_stop", json!({"type":"message_stop"})));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interleaved_parallel_tools_are_emitted_as_ordered_blocks() {
        let mut state = AnthropicStream::default();
        let events = state
            .push(
                &json!({"choices":[{"index":0,"delta":{"content":"Working","tool_calls":[
                    {"index":1,"id":"b","function":{"name":"read","arguments":r#"{"b":"#}},
                    {"index":0,"id":"a","function":{"name":"read","arguments":r#"{"a":"#}}
                ]}}]}),
            )
            .unwrap();
        assert_eq!(events[0].name, "content_block_start");
        state
            .push(&json!({"choices":[{"index":0,"delta":{"tool_calls":[
            {"index":0,"function":{"arguments":"1}"}},{"index":1,"function":{"arguments":"2}"}}
        ]},"finish_reason":"tool_calls"}]}))
            .unwrap();
        let end = state
            .finish(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 20,
            })
            .unwrap();
        assert_eq!(end[0].name, "content_block_stop");
        assert_eq!(end[1].data["content_block"]["id"], "a");
        assert_eq!(end[4].data["content_block"]["id"], "b");
        assert_eq!(end[7].data["delta"]["stop_reason"], "tool_use");
        assert_eq!(end[8].name, "message_stop");
    }

    #[test]
    fn incomplete_or_unsigned_thinking_stream_is_rejected() {
        let mut state = AnthropicStream::default();
        assert!(
            state
                .push(&json!({"choices":[{"delta":{"reasoning_content":"unsigned"}}]}))
                .is_err()
        );
        assert!(state.finish(TokenUsage::default()).is_err());
    }
}
