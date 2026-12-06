//! Stateless boundary around the pinned Gemini conversion core.
use super::{
    relay_claude_responses::validate_message_blocks,
    relay_signature_store::{GeminiSignatureStore, ReplayScope},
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
        Self::prepare_inner(body, model, None)
    }

    /// Opt-in conversion boundary for a trusted server caller. Not enabled
    /// by any HTTP handler until authenticated scope propagation is wired.
    pub fn prepare_scoped(
        body: &Value,
        model: &str,
        replay: (&GeminiSignatureStore, ReplayScope),
    ) -> Result<(Value, Self), RelayError> {
        Self::prepare_inner(body, model, Some(replay))
    }

    fn prepare_inner(
        body: &Value,
        model: &str,
        replay: Option<(&GeminiSignatureStore, ReplayScope)>,
    ) -> Result<(Value, Self), RelayError> {
        let typed: AnthropicMsgReq = serde_json::from_value(body.clone()).map_err(|_| invalid())?;
        let chat = typed.to_chat_req()?;
        chat.validate()?;
        if typed.top_k.is_some()
            || typed
                .output_config
                .as_ref()
                .is_some_and(|config| config.effort.is_some())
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
        let mut converted =
            anthropic_to_gemini_with_shadow(request, None, None, None).map_err(|_| invalid())?;
        if body.pointer("/thinking/type").and_then(Value::as_str) == Some("disabled")
            && converted
                .pointer("/generationConfig/thinkingConfig/thinkingBudget")
                .and_then(Value::as_i64)
                != Some(0)
        {
            return Err(invalid());
        }
        if let Some(relay_core::types::ChatResponseFormat::JsonSchema { json_schema }) =
            &chat.response_format
        {
            // Do not combine tools and constrained JSON output without a
            // verified provider capability contract. Preserve the schema exactly.
            if !typed.tools.is_empty() || chat.tool_choice.is_some() {
                return Err(invalid());
            }
            let config = converted
                .get_mut("generationConfig")
                .and_then(Value::as_object_mut)
                .ok_or_else(invalid)?;
            config.insert("responseMimeType".into(), "application/json".into());
            config.insert("responseJsonSchema".into(), json_schema.schema.clone());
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
        Self::restore_history(body, &mut converted, replay)?;
        Ok((converted, Self { hints }))
    }
    fn restore_history(
        body: &Value,
        converted: &mut Value,
        replay: Option<(&GeminiSignatureStore, ReplayScope)>,
    ) -> Result<(), RelayError> {
        // Match original exposed call order, never an ID selected by another
        // client. The store additionally checks exact native name/args/ID.
        let mut tools = body["messages"]
            .as_array()
            .ok_or_else(invalid)?
            .iter()
            .filter(|m| m["role"] == "assistant")
            .filter_map(|m| m["content"].as_array())
            .flatten()
            .filter(|b| b["type"] == "tool_use");
        for part in converted["contents"]
            .as_array_mut()
            .ok_or_else(invalid)?
            .iter_mut()
            .filter_map(|c| c["parts"].as_array_mut())
            .flatten()
        {
            let tool = if part.get("functionCall").is_some() {
                Some(tools.next().ok_or_else(invalid)?)
            } else {
                None
            };
            if part.get("thoughtSignature").is_none() && part.get("thought_signature").is_none() {
                continue;
            }
            let (store, scope) = replay.ok_or_else(invalid)?;
            let tool = tool.ok_or_else(invalid)?;
            if part["thoughtSignature"] != super::codex_chat_common::GEMINI_SKIP_THOUGHT_SIGNATURE
                || part.get("thought_signature").is_some()
            {
                return Err(invalid());
            }
            part.as_object_mut()
                .ok_or_else(invalid)?
                .remove("thoughtSignature");
            store.restore(scope, tool, part)?;
        }
        if tools.next().is_some() {
            return Err(invalid());
        }
        Ok(())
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
    /// Capture genuine upstream tool signatures for JSON responses only.
    /// Pairing is checked again by the store (including exact arguments).
    pub fn finish_json_scoped(
        &self,
        body: Value,
        replay: (&GeminiSignatureStore, ReplayScope),
    ) -> Result<Value, RelayError> {
        let result = self.finish_json(body.clone())?;
        let Some(parts) = body
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        else {
            return Ok(result);
        };
        let native = parts
            .iter()
            .filter(|p| p.get("functionCall").is_some())
            .collect::<Vec<_>>();
        let exposed = result["content"]
            .as_array()
            .ok_or_else(upstream)?
            .iter()
            .filter(|p| p["type"] == "tool_use")
            .collect::<Vec<_>>();
        if native.len() != exposed.len() {
            return Err(upstream());
        }
        for (part, tool) in native.into_iter().zip(exposed) {
            if part.get("thoughtSignature").is_some() || part.get("thought_signature").is_some() {
                replay.0.record_upstream(replay.1, part, tool)?;
            }
        }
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
    fn scoped_json_signature_roundtrip_only_original_scope() {
        use super::super::relay_signature_store::{ReplayPrincipal, ReplayRoute, SignatureLimits};
        use std::time::Duration;
        let scope = |owner| {
            ReplayScope::new(
                ReplayPrincipal {
                    owner,
                    key_id: "key",
                },
                ReplayRoute {
                    channel_id: "channel",
                    upstream_model: "gemini-3-flash",
                    endpoint: "https://fixture.invalid",
                    credential_revision: "epoch1",
                },
                "session",
            )
            .unwrap()
        };
        let store = GeminiSignatureStore::new(SignatureLimits {
            ttl: Duration::from_secs(60),
            max_entries: 16,
            max_bytes: 4096,
            max_signature_bytes: 1024,
        })
        .unwrap();
        let mut req = json!({"model":"alias","max_tokens":512,"messages":[{"role":"user","content":"read"}],
            "tools":[{"name":"read","input_schema":{"type":"object"}}]});
        let (_, bridge) = ClaudeGeminiBridge::prepare(&req, "gemini-3-flash").unwrap();
        let raw = json!({"responseId":"fixture","modelVersion":"gemini-3-flash","candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[
            {"functionCall":{"name":"read","args":{"path":"fixture.txt"}},"thoughtSignature":"vendor-fixture-signature"}
        ]}}]});
        let result = bridge
            .finish_json_scoped(raw, (&store, scope("alice")))
            .unwrap();
        let id = result["content"][0]["id"].clone();
        req["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":result["content"]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"result"}]})
        ]);
        assert!(ClaudeGeminiBridge::prepare(&req, "gemini-3-flash").is_err());
        assert!(
            ClaudeGeminiBridge::prepare_scoped(&req, "gemini-3-flash", (&store, scope("bob")))
                .is_err()
        );
        let (native, _) =
            ClaudeGeminiBridge::prepare_scoped(&req, "gemini-3-flash", (&store, scope("alice")))
                .unwrap();
        assert_eq!(
            native["contents"][1]["parts"][0]["thoughtSignature"],
            "vendor-fixture-signature"
        );
        req["messages"][1]["content"][0]["input"]["path"] = "tampered.txt".into();
        assert!(
            ClaudeGeminiBridge::prepare_scoped(&req, "gemini-3-flash", (&store, scope("alice")))
                .is_err()
        );
    }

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
    fn native_structured_output_preserves_explicit_schema() {
        let schema = json!({"type":"object","properties":{"label":{"type":"string"}},
            "required":["label"],"additionalProperties":false});
        let mut body = json!({"model":"alias","max_tokens":128,"stream":true,
            "messages":[{"role":"user","content":"Return a label"}],
            "output_config":{"format":{"type":"json_schema","schema":schema}}});

        let (mapped, _) = ClaudeGeminiBridge::prepare(&body, "gemini-2.5-flash").unwrap();
        assert_eq!(
            mapped["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(mapped["generationConfig"]["responseJsonSchema"], schema);
        body["tools"] = json!([{"name":"read","input_schema":{"type":"object"}}]);
        assert!(ClaudeGeminiBridge::prepare(&body, "gemini-2.5-flash").is_err());
        body.as_object_mut().unwrap().remove("tools");
        body["output_config"]["effort"] = json!("high");
        assert!(ClaudeGeminiBridge::prepare(&body, "gemini-2.5-flash").is_err());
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
