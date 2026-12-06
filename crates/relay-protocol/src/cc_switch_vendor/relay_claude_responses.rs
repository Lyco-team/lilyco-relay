//! Strict Relay adapter for CC Switch's Anthropic -> Responses conversion.
//! Do not expose desktop synthetic signatures or server-side hosted tools.
use super::{
    streaming_responses::ResponsesToAnthropicState,
    transform_responses::{anthropic_to_responses, responses_to_anthropic_with_web_search_options},
};
use crate::AnthropicMsgReq;
use relay_core::RelayError;
use serde_json::Value;

fn invalid() -> RelayError {
    RelayError::InvalidInput("unsupported stateless Anthropic-to-Responses request".into())
}
fn upstream() -> RelayError {
    RelayError::UpstreamFailed("invalid Responses upstream event".into())
}

pub(super) fn validate_message_blocks(body: &Value) -> Result<(), RelayError> {
    for message in body["messages"].as_array().ok_or_else(invalid)? {
        if let Some(blocks) = message["content"].as_array() {
            for block in blocks {
                match block["type"].as_str() {
                    Some("text" | "image" | "tool_use") => {}
                    Some("tool_result") => {
                        if !block.get("content").is_none_or(|v| {
                            v.is_null()
                                || v.is_string()
                                || v.as_array()
                                    .is_some_and(|a| a.iter().all(|p| p["type"] == "text"))
                        }) {
                            return Err(invalid());
                        }
                    }
                    _ => return Err(invalid()),
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone)]
pub struct ClaudeResponsesBridge;
impl ClaudeResponsesBridge {
    pub fn prepare(body: &Value, upstream_model: &str) -> Result<Value, RelayError> {
        let typed: AnthropicMsgReq = serde_json::from_value(body.clone()).map_err(|_| invalid())?;
        let chat = typed.to_chat_req()?;
        chat.validate()?;
        if typed.max_tokens < 16
            || typed.top_k.is_some()
            || !typed.stop_sequences.is_empty()
            || typed.reasoning_effort.is_some()
            || typed
                .output_config
                .as_ref()
                .is_some_and(|config| config.effort.is_some())
            || body
                .get("thinking")
                .is_some_and(|v| !v.is_null() && v["type"] != "disabled")
            || typed.tools.iter().any(|t| t.strict == Some(true))
        {
            return Err(invalid());
        }
        validate_message_blocks(body)?;
        let mut request = body.clone();
        request["model"] = upstream_model.into();
        let mut result =
            anthropic_to_responses(request, None, false, false).map_err(|_| invalid())?;
        // No persistence or cross-user cache identifiers on the relay.
        result["store"] = false.into();
        result["stream"] = typed.stream.into();
        if let Some(relay_core::types::ChatResponseFormat::JsonSchema { json_schema }) =
            &chat.response_format
        {
            result["text"] = serde_json::json!({"format": {
                "type": "json_schema",
                "name": json_schema.name,
                "schema": json_schema.schema,
                "strict": json_schema.strict,
            }});
        }
        let tools = result["tools"].as_array().map_or(0, Vec::len);
        if tools != typed.tools.len() {
            return Err(invalid());
        }
        let input = result["input"].as_array().ok_or_else(invalid)?;
        let calls = chat
            .messages
            .iter()
            .map(|m| m.tool_calls.len())
            .sum::<usize>();
        let outputs = chat.messages.iter().filter(|m| m.role == "tool").count();
        if input
            .iter()
            .filter(|i| i["type"] == "function_call")
            .count()
            != calls
            || input
                .iter()
                .filter(|i| i["type"] == "function_call_output")
                .count()
                != outputs
        {
            return Err(invalid());
        }
        if let Some(parallel) = chat.parallel_tool_calls {
            result["parallel_tool_calls"] = parallel.into();
        }
        Ok(result)
    }
    pub fn finish_json(body: Value) -> Result<Value, RelayError> {
        validate_terminal(&body)?;
        let reported = crate::cc_switch::parse_usage(&body).is_some();
        let mut result = responses_to_anthropic_with_web_search_options(body, None, None)
            .map_err(|_| upstream())?;
        validate_content(&result["content"])?;
        if !reported {
            result["usage"] = Value::Null;
        }
        Ok(result)
    }
    pub fn stream() -> ClaudeResponsesStream {
        ClaudeResponsesStream {
            state: ResponsesToAnthropicState::new("web_search".into(), None, false),
            bytes: 0,
            terminal: false,
            reported: false,
        }
    }
}

fn validate_item(item: &Value) -> Result<(), RelayError> {
    match item["type"].as_str() {
        Some("message") => {
            if !item["content"].as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .all(|p| matches!(p["type"].as_str(), Some("output_text" | "refusal")))
            }) {
                return Err(upstream());
            }
        }
        Some("function_call") => {
            let call = serde_json::json!({"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":item["arguments"]}});
            let call: relay_core::ChatToolCall =
                serde_json::from_value(call).map_err(|_| upstream())?;
            call.validate().map_err(|_| upstream())?;
        }
        _ => return Err(upstream()),
    }
    Ok(())
}
fn validate_terminal(body: &Value) -> Result<(), RelayError> {
    if !matches!(body["status"].as_str(), Some("completed" | "incomplete"))
        || body.get("error").is_some_and(|v| !v.is_null())
    {
        return Err(upstream());
    }
    for item in body["output"].as_array().ok_or_else(upstream)? {
        validate_item(item)?;
    }
    Ok(())
}
fn validate_content(content: &Value) -> Result<(), RelayError> {
    for block in content.as_array().ok_or_else(upstream)? {
        match block["type"].as_str() {
            Some("text") if block["text"].is_string() => {}
            Some("tool_use")
                if block["id"].as_str().is_some_and(|s| !s.is_empty())
                    && block["name"].as_str().is_some_and(|s| !s.is_empty())
                    && block["input"].is_object() => {}
            _ => return Err(upstream()),
        }
    }
    Ok(())
}
pub struct ClaudeResponsesStream {
    state: ResponsesToAnthropicState,
    bytes: usize,
    terminal: bool,
    reported: bool,
}
impl ClaudeResponsesStream {
    pub fn push(&mut self, event: &Value) -> Result<Vec<Value>, RelayError> {
        self.bytes = self.bytes.saturating_add(event.to_string().len());
        if self.terminal || self.bytes > 16 * 1024 * 1024 {
            return Err(upstream());
        }
        let kind = event["type"].as_str().ok_or_else(upstream)?;
        match kind {
            "response.created"
            | "response.in_progress"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.refusal.delta"
            | "response.refusal.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done" => {}
            "response.output_item.added" => {
                if !matches!(
                    event["item"]["type"].as_str(),
                    Some("message" | "function_call")
                ) {
                    return Err(upstream());
                }
            }
            "response.output_item.done" => validate_item(&event["item"])?,
            "response.completed" | "response.incomplete" => {
                validate_terminal(&event["response"])?;
                self.terminal = true;
                self.reported = crate::cc_switch::parse_usage(event).is_some();
            }
            _ => return Err(upstream()),
        }
        let mut frames = Vec::new();
        let _flow = self.state.handle_event(kind, event, &mut frames);
        let end = self.state.take_terminal_frames();
        if self.terminal && end.is_empty() {
            return Err(upstream());
        }
        frames.extend(end);
        let mut result = Vec::new();
        for frame in frames {
            let text = std::str::from_utf8(&frame).map_err(|_| upstream())?;
            let data = text
                .lines()
                .find_map(|s| s.strip_prefix("data: "))
                .ok_or_else(upstream)?;
            let mut value: Value = serde_json::from_str(data).map_err(|_| upstream())?;
            if value["type"] == "error"
                || matches!(
                    value["content_block"]["type"].as_str(),
                    Some("thinking" | "redacted_thinking" | "server_tool_use")
                )
            {
                return Err(upstream());
            }
            if value["type"] == "message_delta" && !self.reported {
                value["usage"] = Value::Null;
            }
            result.push(value);
        }
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn native_structured_output_preserves_explicit_schema() {
        let schema = json!({"type":"object","properties":{"label":{"type":"string"}},
            "required":["label"],"additionalProperties":false});
        let mut body = json!({"model":"alias","max_tokens":128,"stream":true,
            "messages":[{"role":"user","content":"Return a label"}],
            "output_config":{"format":{"type":"json_schema","schema":schema}}});

        let mapped = ClaudeResponsesBridge::prepare(&body, "gpt-5").unwrap();
        assert_eq!(
            mapped["text"]["format"],
            json!({
                "type":"json_schema","name":"anthropic_output","strict":true,"schema":schema
            })
        );
        assert_eq!(mapped["store"], false);
        assert_eq!(mapped["stream"], true);
        body["output_config"]["effort"] = json!("high");
        assert!(ClaudeResponsesBridge::prepare(&body, "gpt-5").is_err());
    }

    #[test]
    fn stateless_reverse_preserves_tools_and_rejects_state() {
        let body = json!({"model":"alias","max_tokens":512,"messages":[{"role":"user","content":"read"}],
            "tools":[{"name":"read_file","input_schema":{"type":"object"}}],
            "tool_choice":{"type":"auto","disable_parallel_tool_use":true}});
        let mapped = ClaudeResponsesBridge::prepare(&body, "gpt-5").unwrap();
        assert_eq!(mapped["model"], "gpt-5");
        assert_eq!(mapped["max_output_tokens"], 512);
        assert_eq!(mapped["tools"][0]["name"], "read_file");
        assert_eq!(mapped["parallel_tool_calls"], false);
        assert_eq!(mapped["store"], false);
        let mut bad = body.clone();
        bad["stop_sequences"] = json!(["stop"]);
        assert!(ClaudeResponsesBridge::prepare(&bad, "gpt-5").is_err());
        let mut bad = body;
        bad["thinking"] = json!({"type":"enabled","budget_tokens":1024});
        assert!(ClaudeResponsesBridge::prepare(&bad, "gpt-5").is_err());
    }
}
