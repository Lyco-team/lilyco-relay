//! Relay boundary for the pinned CC Switch conversion core.
//! Accept only explicit stateless wire features; never relax ChatReq validation.
use super::{
    streaming_codex_chat::ChatToResponsesState,
    transform_codex_chat::{
        CodexToolContext, build_codex_tool_context_from_request,
        chat_completion_to_response_with_context, responses_to_chat_completions_with_reasoning,
    },
};
use relay_core::{ChatReq, RelayError};
use serde_json::Value;

fn invalid() -> RelayError {
    RelayError::InvalidInput("unsupported or invalid Responses-to-Chat request field".into())
}
fn invalid_at(reason: &str) -> RelayError {
    RelayError::InvalidInput(format!(
        "unsupported or invalid Responses-to-Chat request field ({reason})"
    ))
}
fn upstream() -> RelayError {
    RelayError::UpstreamFailed("invalid Chat-to-Responses upstream event".into())
}
fn keys(value: &Value, allowed: &[&str]) -> Result<(), RelayError> {
    let Some(map) = value.as_object() else {
        return Err(invalid());
    };
    if let Some(bad) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
        let kind = map.get("type").and_then(Value::as_str).unwrap_or("root");
        return Err(RelayError::InvalidInput(format!(
            "unsupported or invalid Responses-to-Chat request field: {bad} (in {kind})"
        )));
    }
    Ok(())
}
fn validate_input(input: &Value) -> Result<(), RelayError> {
    if input.is_string() {
        return Ok(());
    }
    let items = input.as_array().ok_or_else(invalid)?;
    if items.len() > 1024 {
        return Err(invalid_at("too_many_input_items"));
    }
    for item in items {
        match item["type"].as_str().unwrap_or("message") {
            "message" => {
                keys(
                    item,
                    &[
                        "type",
                        "role",
                        "name",
                        "content",
                        "id",
                        "status",
                        "phase",
                        "end_turn",
                    ],
                )?;
                if !matches!(
                    item["role"].as_str(),
                    Some("user" | "assistant" | "system" | "developer")
                ) {
                    return Err(invalid());
                }
                if let Some(parts) = item["content"].as_array() {
                    for part in parts {
                        match part["type"].as_str() {
                            Some("input_text" | "output_text") => {
                                keys(part, &["type", "text", "annotations", "logprobs", "name"])?;
                                if !part["text"].is_string()
                                    || part
                                        .get("annotations")
                                        .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
                                {
                                    return Err(invalid());
                                }
                            }
                            Some("input_image") => {
                                keys(part, &["type", "image_url", "detail"])?;
                                if !part["image_url"].is_string() {
                                    return Err(invalid());
                                }
                            }
                            _ => {
                                return Err(invalid());
                            }
                        }
                    }
                } else if !item["content"].is_string() {
                    return Err(invalid());
                }
            }
            "function_call" => {
                keys(
                    item,
                    &[
                        "type",
                        "id",
                        "call_id",
                        "name",
                        "arguments",
                        "namespace",
                        "status",
                    ],
                )?;
                if !item["call_id"].as_str().is_some_and(|s| !s.is_empty())
                    || !item["name"].as_str().is_some_and(|s| !s.is_empty())
                    || !item["arguments"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .is_some_and(|v| v.is_object())
                {
                    return Err(invalid());
                }
            }
            "function_call_output" => {
                keys(
                    item,
                    &[
                        "type",
                        "id",
                        "call_id",
                        "name",
                        "namespace",
                        "output",
                        "status",
                    ],
                )?;
                let has_call_id = item["call_id"].as_str().is_some_and(|s| !s.is_empty());
                let has_name = item["name"].as_str().is_some_and(|s| !s.is_empty());
                if (!has_call_id && !has_name)
                    || !(item["output"].is_string() || item["output"].is_array())
                {
                    return Err(invalid_at("function_call_output_shape"));
                }
            }
            "reasoning" => {
                keys(item, &["type", "id", "summary", "content", "status"])?;
            }
            // Native opaque state, encrypted thinking, remote compaction and built-in tools
            // require separate tenant-scoped review before enabling.
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

// Codex CLI sends client-only correlation and cache hints even for stateless
// providers. Validate their shapes and never forward identifiers to another tenant.
fn validate_client_hints(body: &Value) -> Result<(), RelayError> {
    if let Some(key) = body.get("prompt_cache_key")
        && !key
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 256)
        {
            return Err(invalid());
        }
    if let Some(metadata) = body.get("client_metadata")
        && !metadata.as_object().is_some_and(|m| {
            m.len() <= 32
                && m.values()
                    .all(|v| v.as_str().is_some_and(|s| s.len() <= 8192))
        })
    {
        return Err(invalid());
    }
    // Optional response expansion, not permission to fabricate encrypted state.
    // `include` is stripped before the request reaches the upstream chat API,
    // and this bridge never fabricates an encrypted reasoning blob. Codex sends
    // the default `["reasoning.encrypted_content"]` selector together with a
    // non-empty `reasoning` object; accepting it is safe because the stateless
    // upstream cannot return encrypted content and Codex degrades gracefully.
    if let Some(include) = body.get("include")
        && !include.as_array().is_some_and(|a| {
            a.is_empty() || (a.len() == 1 && a[0] == "reasoning.encrypted_content")
        })
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_function(tool: &Value) -> Result<(), RelayError> {
    keys(
        tool,
        &[
            "type",
            "name",
            "description",
            "parameters",
            "strict",
            "defer_loading",
        ],
    )?;
    if tool["type"] != "function"
        || !tool["name"].as_str().is_some_and(|s| !s.trim().is_empty())
        || !tool["parameters"].is_object()
        || tool.get("strict").is_some_and(|v| !v.is_boolean())
        || tool.get("defer_loading").is_some_and(|v| !v.is_boolean())
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_tools(tools: &Value) -> Result<usize, RelayError> {
    let mut identities = std::collections::HashSet::new();
    let tools = tools.as_array().ok_or_else(invalid)?;
    for tool in tools {
        // Codex CLI declares built-in tools (e.g. web_search, custom/freeform, tool_search) on the wire.
        // The conversion layer skips non-function hosted tools so they never reach stateless upstreams.
        match tool.get("type").and_then(Value::as_str) {
            Some("web_search") => {
                keys(
                    tool,
                    &["type", "name", "external_web_access", "search_context_size"],
                )?;
                if tool.get("external_web_access").is_some_and(|v| !v.is_boolean()) {
                    return Err(invalid());
                }
                continue;
            }
            Some("custom" | "tool_search" | "local_shell") => {
                continue;
            }
            Some("namespace") => {
                keys(tool, &["type", "name", "description", "tools"])?;
                let ns = tool["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && s.len() <= 128)
                    .ok_or_else(invalid)?;
                for child in tool["tools"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                    .ok_or_else(invalid)?
                {
                    validate_function(child)?;
                    let name = child["name"].as_str().ok_or_else(invalid)?;
                    if !identities.insert((Some(ns), name)) {
                        return Err(invalid());
                    }
                }
            }
            _ => {
                validate_function(tool)?;
                let name = tool["name"].as_str().ok_or_else(invalid)?;
                if !identities.insert((None, name)) {
                    return Err(invalid());
                }
            }
        }
    }
    if identities.len() > 512 {
        return Err(invalid_at("too_many_tools"));
    }
    Ok(identities.len())
}

pub(super) fn validate_stateless_request(
    body: &Value,
    upstream_model: &str,
) -> Result<(Value, usize), RelayError> {
    keys(
        body,
        &[
            "model",
            "input",
            "instructions",
            "tools",
            "tool_choice",
            "stream",
            "stream_options",
            "service_tier",
            "max_output_tokens",
            "parallel_tool_calls",
            "temperature",
            "top_p",
            "reasoning",
            "store",
            "client_metadata",
            "prompt_cache_key",
            "prompt_cache_options",
            "include",
            "text",
            "access_programs",
            "request_country",
        ],
    )?;
    if body.get("store").is_some_and(|v| v != &Value::Bool(false))
        || body.get("instructions").is_some_and(|v| !v.is_string())
    {
        return Err(invalid());
    }
    validate_input(&body["input"])?;
    validate_client_hints(body)?;
    let tool_count = body
        .get("tools")
        .map(validate_tools)
        .transpose()?
        .unwrap_or(0);
    if let Some(reasoning) = body.get("reasoning") {
        keys(reasoning, &["effort", "summary"])?;
        if reasoning.get("effort").is_some_and(|v| !v.is_string())
            || reasoning.get("summary").is_some_and(|v| !v.is_string())
        {
            return Err(invalid());
        }
    }
    let mut request = body.clone();
    request["model"] = upstream_model.into();
    if let Some(obj) = request.as_object_mut() {
        for hint in [
            "client_metadata",
            "prompt_cache_key",
            "prompt_cache_options",
            "include",
            "service_tier",
            "stream_options",
            "text",
            "access_programs",
            "request_country",
        ] {
            obj.remove(hint);
        }
    }
    // Normalize Codex v0.1.0 multi-turn history items for stateless /chat/completions conversion:
    // - Strip message `phase`/`end_turn` metadata
    // - Flatten array `function_call_output.output` parts to plain text
    // - Drop stateless `reasoning` items that have no chat-completions equivalent
    if let Some(items) = request.get_mut("input").and_then(Value::as_array_mut) {
        items.retain(|item| item.get("type").and_then(Value::as_str) != Some("reasoning"));
        for item in items.iter_mut() {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("phase");
                obj.remove("end_turn");
                let item_type = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("message")
                    .to_string();
                if item_type == "function_call_output" {
                    let output_text = if let Some(parts) = obj.get("output").and_then(Value::as_array) {
                        parts
                            .iter()
                            .filter_map(|p| {
                                p.get("text")
                                    .and_then(Value::as_str)
                                    .or_else(|| p.as_str())
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        obj.get("output")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    };
                    let has_call_id = obj
                        .get("call_id")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty());
                    if !has_call_id {
                        // Unpaired named function_call_output (e.g. /goal state injection):
                        // represent as a user context message for /chat/completions.
                        let ns = obj.get("namespace").and_then(Value::as_str).unwrap_or("");
                        let name = obj.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let label = if ns.is_empty() {
                            name.to_string()
                        } else {
                            format!("{ns}.{name}")
                        };
                        *item = serde_json::json!({
                            "type": "message",
                            "role": "user",
                            "content": format!("[{label}]: {output_text}")
                        });
                    } else {
                        obj.remove("name");
                        obj.remove("namespace");
                        obj.insert("output".into(), Value::String(output_text));
                    }
                } else if item_type == "message" {
                    obj.remove("name");
                }
            }
        }
    }
    Ok((request, tool_count))
}

#[derive(Clone)]
pub struct CodexChatBridge {
    context: CodexToolContext,
}

impl CodexChatBridge {
    pub fn prepare(body: &Value, upstream_model: &str) -> Result<(Value, Self), RelayError> {
        let (request, tool_count) = validate_stateless_request(body, upstream_model)?;
        let context = build_codex_tool_context_from_request(&request);
        let mut converted = responses_to_chat_completions_with_reasoning(request, None, false)
            .map_err(|_| invalid())?;
        // Only models that advertise reasoning_effort support need the mapped
        // field. For others (e.g. Qwen) the conversion layer intentionally drops
        // the client's generic reasoning hint, which is valid.
        if super::transform::supports_reasoning_effort(upstream_model)
            && body
                .pointer("/reasoning/effort")
                .and_then(Value::as_str)
                .is_some_and(|e| !e.eq_ignore_ascii_case("none"))
            && converted.get("reasoning_effort").is_none()
        {
            return Err(invalid_at("missing_reasoning_effort"));
        }
        // Strip Codex-only function flags (`strict`, `defer_loading`) before ChatReq / upstream forwarding.
        if let Some(tools) = converted.get_mut("tools").and_then(Value::as_array_mut) {
            for tool in tools {
                if let Some(f) = tool.get_mut("function").and_then(Value::as_object_mut) {
                    f.remove("strict");
                    f.remove("defer_loading");
                }
            }
        }
        let mut checked = converted.clone();
        if let Some(obj) = checked.as_object_mut()
            && let Some(max) = obj.remove("max_completion_tokens")
            && obj.insert("max_tokens".into(), max).is_some()
        {
            return Err(invalid_at("duplicate_max_tokens"));
        }
        let req: ChatReq = serde_json::from_value(checked)
            .map_err(|e| invalid_at(&format!("chat_req_decode: {e}")))?;
        req.validate()?;
        if req.tools.len() != tool_count {
            return Err(invalid_at(&format!(
                "tool_count_mismatch: req={} expected={tool_count}",
                req.tools.len()
            )));
        }
        // Do not allow desktop history repair to silently replace malformed tool calls.
        let history = body["input"].as_array();
        let calls = history.map_or(0, |items| {
            items
                .iter()
                .filter(|i| i["type"] == "function_call")
                .count()
        });
        let outputs = history.map_or(0, |items| {
            items
                .iter()
                .filter(|i| {
                    i["type"] == "function_call_output"
                        && i.get("call_id")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                })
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
            return Err(invalid_at("tool_history_count_mismatch"));
        }
        Ok((converted, Self { context }))
    }

    pub fn finish_json(self, body: Value) -> Result<Value, RelayError> {
        let body = crate::cc_switch::unwrap_chat_completion_envelope(body);
        let choices = body["choices"]
            .as_array()
            .filter(|a| a.len() == 1)
            .ok_or_else(upstream)?;
        if !matches!(
            choices[0]["finish_reason"].as_str(),
            Some("stop" | "tool_calls" | "length")
        ) {
            return Err(upstream());
        }
        let reported = crate::cc_switch::parse_usage(&body).is_some();
        let mut result = chat_completion_to_response_with_context(body, &self.context)
            .map_err(|_| upstream())?;
        validate_output(&result["output"])?;
        if !reported {
            result["usage"] = Value::Null;
        }
        Ok(result)
    }
    pub fn stream(self) -> CodexChatStream {
        CodexChatStream {
            state: ChatToResponsesState::with_tool_context(self.context),
            bytes: 0,
            sequence: 0,
        }
    }
}
fn validate_item(item: &Value) -> Result<(), RelayError> {
    if item["type"] == "function_call" {
        let call = serde_json::json!({"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":item["arguments"]}});
        let call: relay_core::ChatToolCall =
            serde_json::from_value(call).map_err(|_| upstream())?;
        call.validate().map_err(|_| upstream())?;
    }
    Ok(())
}
pub(super) fn validate_output(output: &Value) -> Result<(), RelayError> {
    for item in output.as_array().ok_or_else(upstream)? {
        validate_item(item)?;
    }
    Ok(())
}
pub struct CodexChatStream {
    state: ChatToResponsesState,
    bytes: usize,
    sequence: u64,
}
impl CodexChatStream {
    pub fn push(&mut self, chunk: &Value) -> Result<Vec<Value>, RelayError> {
        self.bytes = self.bytes.saturating_add(chunk.to_string().len());
        if self.bytes > 16 * 1024 * 1024
            || chunk.get("error").is_some()
            || chunk["choices"].as_array().is_none_or(|a| a.len() > 1)
        {
            return Err(upstream());
        }
        let events = self.state.handle_chat_chunk(chunk);
        self.decode(events)
    }
    pub fn finish(&mut self) -> Result<Vec<Value>, RelayError> {
        if !matches!(
            self.state.finish_reason.as_deref(),
            Some("stop" | "tool_calls" | "length")
        ) {
            return Err(upstream());
        }
        let events = self.state.finalize();
        self.decode(events)
    }
    fn decode(&mut self, events: Vec<bytes::Bytes>) -> Result<Vec<Value>, RelayError> {
        decode_responses_frames(events, &mut self.sequence)
    }
}

pub(super) fn decode_responses_frames(
    events: Vec<bytes::Bytes>,
    sequence: &mut u64,
) -> Result<Vec<Value>, RelayError> {
    let mut out = Vec::new();
    for event in events {
        let text = std::str::from_utf8(&event).map_err(|_| upstream())?;
        let data = text
            .lines()
            .find_map(|s| s.strip_prefix("data: "))
            .ok_or_else(upstream)?;
        let mut value: Value = serde_json::from_str(data).map_err(|_| upstream())?;
        if value["type"] == "response.failed" {
            return Err(upstream());
        }
        if value["type"] == "response.output_item.done" {
            validate_item(&value["item"])?;
        }
        if value["type"] == "response.completed" {
            validate_output(&value["response"]["output"])?;
            if value["response"]["status"] == "incomplete" {
                value["type"] = "response.incomplete".into();
            }
        }
        value["sequence_number"] = (*sequence).into();
        *sequence = sequence.saturating_add(1);
        out.push(value);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn codex_cli_stateless_namespace_and_client_hints() {
        let body = json!({"model":"alias","input":[{"type":"message","role":"developer","content":[{"type":"input_text","text":"fixture"}]},{"type":"message","role":"user","content":[{"type":"input_text","text":"hello"}]}],
            "store":false,"stream":true,"reasoning":{},"include":["reasoning.encrypted_content"],
            "prompt_cache_key":"fixture","client_metadata":{"session_id":"fixture"},
            "tool_choice":"auto","parallel_tool_calls":true,
            "tools":[{"type":"namespace","name":"fixture","description":"test","tools":[{"type":"function","name":"read","parameters":{"type":"object"},"strict":false}]}]});
        let (chat, _) = CodexChatBridge::prepare(&body, "gemini-2.5-flash").unwrap();
        assert_eq!(chat["tools"][0]["function"]["name"], "fixture__read");
        assert!(chat.get("client_metadata").is_none());
        assert!(chat.get("prompt_cache_key").is_none());
        assert!(chat.get("include").is_none());
        let mut bad = body.clone();
        bad["include"] = json!(["unknown"]);
        assert!(CodexChatBridge::prepare(&bad, "gemini-2.5-flash").is_err());
        let mut with_reasoning = body.clone();
        with_reasoning["reasoning"] = json!({"effort":"high","summary":"auto"});
        let (chat, _) = CodexChatBridge::prepare(&with_reasoning, "gemini-2.5-flash").unwrap();
        assert!(chat.get("include").is_none());
        let mut with_web_search = body.clone();
        with_web_search["tools"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"web_search","external_web_access":true}));
        assert!(CodexChatBridge::prepare(&with_web_search, "gemini-2.5-flash").is_ok());
        let mut bad = body;
        bad["tools"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"unknown_hosted_tool"}));
        assert!(CodexChatBridge::prepare(&bad, "gemini-2.5-flash").is_err());
    }

    #[test]
    fn relay_boundary_converts_basic_stateless_requests_and_rejects_unknowns() {
        let body = json!({"model":"alias","input":"hello","stream":true,"store":false,
            "tools":[{"type":"function","name":"read_file","parameters":{"type":"object"}}]});
        let (chat, bridge) = CodexChatBridge::prepare(&body, "provider-model").unwrap();
        assert_eq!(chat["model"], "provider-model");
        assert_eq!(chat["messages"][0]["content"], "hello");
        assert_eq!(chat["stream_options"]["include_usage"], true);
        let mut state = bridge.stream();
        let events=state.push(&json!({"id":"chatcmpl-1","model":"provider-model","choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}]})).unwrap();
        assert!(
            events
                .iter()
                .any(|e| e["type"] == "response.output_text.delta")
        );
        let events = state.finish().unwrap();
        assert_eq!(events.last().unwrap()["type"], "response.completed");
        let mut bad = body.clone();
        bad["previous_response_id"] = "resp_other".into();
        assert!(CodexChatBridge::prepare(&bad, "provider-model").is_err());
        let mut bad = body;
        bad["store"] = true.into();
        assert!(CodexChatBridge::prepare(&bad, "provider-model").is_err());
    }
    #[test]
    fn relay_boundary_accepts_unpaired_named_goal_function_call_output() {
        let body = json!({
            "model": "free:sf-qwen2.5-7b",
            "stream": true,
            "store": false,
            "input": [
                {
                    "type": "function_call_output",
                    "name": "create_goal",
                    "namespace": "goals",
                    "output": "{\"status\":\"active\",\"objective\":\"写一个贪吃蛇\"}"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Reply with GOAL_OK"}]
                }
            ]
        });
        let (chat, _) = CodexChatBridge::prepare(&body, "Qwen/Qwen2.5-7B-Instruct").unwrap();
        let msgs = chat["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert!(
            msgs[0]["content"]
                .as_str()
                .unwrap()
                .contains("[goals.create_goal]:")
        );
        assert_eq!(msgs[1]["role"], "user");
    }

    #[test]
    fn relay_boundary_rejects_truncated_stream_completion() {
        let (_, bridge) =
            CodexChatBridge::prepare(&json!({"model":"m","input":"x","stream":true}), "m").unwrap();
        let mut state = bridge.stream();
        state
            .push(&json!({"choices":[{"delta":{"content":"partial"}}]}))
            .unwrap();
        assert!(state.finish().is_err());
    }
}
