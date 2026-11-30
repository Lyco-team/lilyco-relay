//! Stateless boundary around the pinned Gemini conversion core.
use super::{
    relay_claude_responses::validate_message_blocks,
    streaming_gemini::create_anthropic_sse_stream_from_gemini,
    transform_gemini::{
        AnthropicToolSchemaHints, anthropic_to_gemini_with_shadow,
        extract_anthropic_tool_schema_hints, gemini_to_anthropic_with_shadow_and_hints,
    },
};
use crate::AnthropicMsgReq;
use futures_util::Stream;
use relay_core::RelayError;
use serde_json::Value;

fn invalid() -> RelayError {
    RelayError::InvalidInput("unsupported stateless Anthropic-to-Gemini request".into())
}
fn upstream() -> RelayError {
    RelayError::UpstreamFailed("invalid Gemini upstream response".into())
}
#[derive(Clone)]
pub struct ClaudeGeminiBridge {
    hints: AnthropicToolSchemaHints,
}
impl ClaudeGeminiBridge {
    pub fn prepare(body: &Value, model: &str) -> Result<(Value, Self), RelayError> {
        let typed: AnthropicMsgReq = serde_json::from_value(body.clone()).map_err(|_| invalid())?;
        let chat = typed.to_chat_req()?;
        chat.validate()?;
        if typed.top_k.is_some()
            || typed.output_config.is_some()
            || typed.reasoning_effort.is_some()
            || body
                .get("thinking")
                .is_some_and(|v| !v.is_null() && v["type"] != "disabled")
            || typed.tools.iter().any(|t| t.strict == Some(true))
            || chat.parallel_tool_calls == Some(false)
        {
            return Err(invalid());
        }
        validate_message_blocks(body)?;
        let mut request = body.clone();
        request["model"] = model.into();
        let hints = extract_anthropic_tool_schema_hints(&request);
        let converted =
            anthropic_to_gemini_with_shadow(request, None, None, None).map_err(|_| invalid())?;
        // The upstream desktop core fills a skip placeholder for Gemini 3+ history.
        // Do not send it: replay requires real, tenant-bound signatures.
        if converted
            .to_string()
            .contains(super::codex_chat_common::GEMINI_SKIP_THOUGHT_SIGNATURE)
        {
            return Err(invalid());
        }
        if body.pointer("/thinking/type").and_then(Value::as_str) == Some("disabled")
            && converted
                .pointer("/generationConfig/thinkingConfig/thinkingBudget")
                .and_then(Value::as_i64)
                != Some(0)
        {
            return Err(invalid());
        }
        let tools = converted
            .pointer("/tools/0/functionDeclarations")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if tools != typed.tools.len() {
            return Err(invalid());
        }
        let parts = converted["contents"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter_map(|c| c["parts"].as_array())
            .flatten()
            .collect::<Vec<_>>();
        if parts
            .iter()
            .filter(|p| p.get("functionCall").is_some())
            .count()
            != chat
                .messages
                .iter()
                .map(|m| m.tool_calls.len())
                .sum::<usize>()
            || parts
                .iter()
                .filter(|p| p.get("functionResponse").is_some())
                .count()
                != chat.messages.iter().filter(|m| m.role == "tool").count()
        {
            return Err(invalid());
        }
        Ok((converted, Self { hints }))
    }
    /// Validate raw chunks before they enter the upstream converter. Returns a
    /// terminal signal, independent of the converter's EOF behavior.
    pub fn validate_chunk(value: &Value) -> Result<bool, RelayError> {
        if !value.is_object() || value.get("error").is_some() {
            return Err(upstream());
        }
        let blocked = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .is_some();
        let mut terminal = blocked;
        if let Some(candidates) = value.get("candidates") {
            let candidates = candidates
                .as_array()
                .filter(|a| a.len() <= 1)
                .ok_or_else(upstream)?;
            for c in candidates {
                if let Some(reason) = c.get("finishReason") {
                    if !matches!(
                        reason.as_str(),
                        Some(
                            "STOP"
                                | "MAX_TOKENS"
                                | "SAFETY"
                                | "RECITATION"
                                | "SPII"
                                | "BLOCKLIST"
                                | "PROHIBITED_CONTENT"
                        )
                    ) {
                        return Err(upstream());
                    }
                    terminal = true;
                }
                if let Some(parts) = c.pointer("/content/parts") {
                    for p in parts.as_array().ok_or_else(upstream)? {
                        if let Some(call) = p.get("functionCall") {
                            if !call["name"]
                                .as_str()
                                .is_some_and(|s| !s.is_empty() && s.len() <= 128)
                                || !call["args"].is_object()
                            {
                                return Err(upstream());
                            }
                        } else if !p["text"].is_string() {
                            return Err(upstream());
                        }
                    }
                }
            }
        } else if !blocked && value.get("usageMetadata").is_none() {
            return Err(upstream());
        }
        Ok(terminal)
    }
    /// Normalize the raw measured counts; never use a desktop converter's
    /// default zero for missing or invalid upstream usage.
    pub fn anthropic_usage(body: &Value) -> Value {
        match crate::cc_switch::parse_usage(body) {
            Some(c) if c.cache_read <= c.input => serde_json::json!({
                "input_tokens":c.input-c.cache_read,
                "output_tokens":c.output,
                "cache_read_input_tokens":c.cache_read
            }),
            _ => Value::Null,
        }
    }

    pub fn finish_json(&self, body: Value) -> Result<Value, RelayError> {
        if !Self::validate_chunk(&body)? {
            return Err(upstream());
        }
        let usage = Self::anthropic_usage(&body);
        let mut result =
            gemini_to_anthropic_with_shadow_and_hints(body, None, None, None, Some(&self.hints))
                .map_err(|_| upstream())?;
        result["usage"] = usage;
        Ok(result)
    }
    pub fn stream<'a, E: std::error::Error + Send + 'static>(
        &self,
        raw: impl Stream<Item = Result<bytes::Bytes, E>> + Send + 'a,
    ) -> impl Stream<Item = Result<bytes::Bytes, std::io::Error>> + Send + 'a {
        create_anthropic_sse_stream_from_gemini(raw, None, None, None, Some(self.hints.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn measured_usage_does_not_double_count_cache_or_invent_zero() {
        let v = json!({"usageMetadata":{"promptTokenCount":"20","totalTokenCount":"28","cachedContentTokenCount":"5"}});
        assert_eq!(
            ClaudeGeminiBridge::anthropic_usage(&v),
            json!({"input_tokens":15,"output_tokens":8,"cache_read_input_tokens":5})
        );
        assert!(ClaudeGeminiBridge::anthropic_usage(&json!({})).is_null());
    }

    #[test]
    fn native_gemini_stateless_boundary() {
        let body = json!({"model":"alias","max_tokens":512,"messages":[{"role":"user","content":"hi"}],"tools":[{"name":"read_file","input_schema":{"type":"object"}}]});
        let (native, _) = ClaudeGeminiBridge::prepare(&body, "gemini-2.5-flash").unwrap();
        assert_eq!(native["generationConfig"]["maxOutputTokens"], 512);
        assert_eq!(
            native["tools"][0]["functionDeclarations"][0]["name"],
            "read_file"
        );
        let mut bad = body.clone();
        bad["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
        assert!(ClaudeGeminiBridge::prepare(&bad, "gemini-2.5-flash").is_err());
        assert!(
            ClaudeGeminiBridge::validate_chunk(&json!({"candidates":[{"finishReason":"OTHER"}]}))
                .is_err()
        );
        assert!(
            !ClaudeGeminiBridge::validate_chunk(
                &json!({"candidates":[{"content":{"parts":[{"text":"hi"}]}}]})
            )
            .unwrap()
        );
    }
}
