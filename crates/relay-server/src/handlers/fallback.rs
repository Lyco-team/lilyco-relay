//! Capability-aware, availability-first failover for zero-rated models.
use std::collections::HashSet;

use axum::http::HeaderMap;
use relay_core::{
    ChatContent, ChatReq, ClientIp, ContentPart, ModelCapability, ModelConfig, RelayError,
};

use crate::state::AppState;

/// Extract explicit capability requirements from a validated request.
/// Returns `None` when the request uses unverified/non-portable features (e.g. `top_k`).
pub(super) fn required_capabilities(req: &ChatReq) -> Option<Vec<ModelCapability>> {
    if req.top_k.is_some() {
        return None;
    }
    let mut required = Vec::new();
    let uses_tools = !req.tools.is_empty()
        || req.tool_choice.is_some()
        || req.parallel_tool_calls.is_some()
        || req.messages.iter().any(|message| {
            message.role == "tool"
                || message.tool_call_id.is_some()
                || !message.tool_calls.is_empty()
        });
    if uses_tools {
        required.push(ModelCapability::Tools);
    }
    if req.response_format.is_some() {
        required.push(ModelCapability::JsonSchema);
    }
    if req.reasoning_effort.is_some() {
        required.push(ModelCapability::Reasoning);
    }
    for message in &req.messages {
        match &message.content {
            ChatContent::Null if message.role != "assistant" || message.tool_calls.is_empty() => {
                return None;
            }
            ChatContent::Parts(parts)
                if parts
                    .iter()
                    .any(|part| !matches!(part, ContentPart::Text { .. })) =>
            {
                if !required.contains(&ModelCapability::Vision) {
                    required.push(ModelCapability::Vision);
                }
            }
            _ => {}
        }
    }
    Some(required)
}

/// True when the request requires zero extra capabilities beyond plain text.
pub(super) fn supports_request(req: &ChatReq) -> bool {
    required_capabilities(req).is_some_and(|caps| caps.is_empty())
}

/// Only known pre-response availability failures are eligible.
pub(super) fn retryable(error: &RelayError) -> bool {
    if matches!(error, RelayError::UpstreamBackoff { .. }) {
        return true;
    }
    let RelayError::UpstreamFailed(detail) = error else {
        return false;
    };
    if detail == "free model channel cooling down or quota unavailable" {
        return true;
    }
    if detail.starts_with("channel ") && detail.ends_with(" cooling down") {
        return true;
    }
    if !detail.starts_with("upstream ") {
        return false;
    }
    if detail.ends_with(" stream connect timeout") || detail.ends_with(" network timeout") {
        return true;
    }
    detail
        .rsplit_once(" HTTP ")
        .and_then(|(_, status)| status.parse::<u16>().ok())
        .is_some_and(|status| status == 429 || (500..=599).contains(&status))
}

/// Resolve capability-compatible, key-scoped alternatives ordered availability-first
/// (currently un-cooled models ahead of cooled ones, preserving priority order within each tier).
pub(super) async fn candidates(
    st: &AppState,
    client: (&ClientIp, &HeaderMap),
    req: &ChatReq,
    original: &ModelConfig,
) -> Result<Vec<ModelConfig>, RelayError> {
    if !original.is_free_fallback_candidate() {
        return Ok(Vec::new());
    }
    let Some(required) = required_capabilities(req) else {
        return Ok(Vec::new());
    };
    let (ip, headers) = client;
    let raw = AppState::extract_bearer(headers)
        .ok_or_else(|| RelayError::Unauthorized("missing bearer api key".into()))?;
    let key = st.ledger.verify_api_key(&raw, &original.id).await?;
    st.risk.check_key_ip_whitelist(ip, &key.allowed_ips)?;

    let mut available = Vec::new();
    let mut cooling = Vec::new();
    let mut tried_targets = HashSet::from([(
        original.channel_id.clone(),
        original.upstream_model.clone(),
    )]);

    for id in &key.record.fallback_models {
        let Some(candidate) = st.router.find_model(id) else {
            continue;
        };
        if !candidate.is_free_fallback_candidate() || !candidate.supports_capabilities(&required) {
            continue;
        }
        let target = (
            candidate.channel_id.clone(),
            candidate.upstream_model.clone(),
        );
        if tried_targets.contains(&target) {
            continue;
        }
        match st.ledger.verify_api_key(&raw, &candidate.id).await {
            Ok(verified) => st.risk.check_key_ip_whitelist(ip, &verified.allowed_ips)?,
            Err(RelayError::Unauthorized(_)) => continue,
            Err(error) => return Err(error),
        }
        tried_targets.insert(target);
        if st.router.is_model_available(&candidate) {
            available.push(candidate);
        } else {
            cooling.push(candidate);
        }
    }
    available.extend(cooling);
    Ok(available)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_retry_availability_failures() {
        for detail in [
            "upstream a stream HTTP 429",
            "upstream a returned HTTP 503",
            "upstream a network timeout",
            "free model channel cooling down or quota unavailable",
        ] {
            assert!(retryable(&RelayError::UpstreamFailed(detail.into())));
        }
        for detail in [
            "upstream a stream HTTP 400",
            "upstream a stream HTTP 401",
            "upstream a stream HTTP 403",
            "upstream returned invalid tool-call JSON",
            "upstream a rejected request (HTTP 422)",
        ] {
            assert!(!retryable(&RelayError::UpstreamFailed(detail.into())));
        }
        assert!(!retryable(&RelayError::RateLimited("caller RPM".into())));
        assert!(!retryable(&RelayError::InsufficientPaid("quota".into())));
    }

    #[test]
    fn extracts_required_capabilities_accurately() {
        let base = json!({"model":"free:a","messages":[{"role":"user","content":"hello"}]});
        let req: ChatReq = serde_json::from_value(base.clone()).unwrap();
        assert!(supports_request(&req));
        assert_eq!(required_capabilities(&req), Some(vec![]));

        let mut schema_body = base.clone();
        schema_body["response_format"] = json!({"type":"json_schema","json_schema":{"name":"test","schema":{"type":"object"},"strict":true}});
        let req: ChatReq = serde_json::from_value(schema_body).unwrap();
        assert!(!supports_request(&req));
        assert_eq!(required_capabilities(&req), Some(vec![ModelCapability::JsonSchema]));

        let mut tools_body = base.clone();
        tools_body["tools"] = json!([{"type":"function","function":{"name":"read_file","parameters":{"type":"object"}}}]);
        tools_body["tool_choice"] = json!("auto");
        tools_body["parallel_tool_calls"] = json!(true);
        let req: ChatReq = serde_json::from_value(tools_body).unwrap();
        assert_eq!(required_capabilities(&req), Some(vec![ModelCapability::Tools]));

        let mut combined = base.clone();
        combined["tools"] = json!([{"type":"function","function":{"name":"read_file","parameters":{"type":"object"}}}]);
        combined["response_format"] = json!({"type":"json_schema","json_schema":{"name":"test","schema":{"type":"object"},"strict":true}});
        let req: ChatReq = serde_json::from_value(combined).unwrap();
        assert_eq!(
            required_capabilities(&req),
            Some(vec![ModelCapability::Tools, ModelCapability::JsonSchema])
        );

        let mut reasoning_body = base.clone();
        reasoning_body["reasoning_effort"] = json!("high");
        let req: ChatReq = serde_json::from_value(reasoning_body).unwrap();
        assert_eq!(required_capabilities(&req), Some(vec![ModelCapability::Reasoning]));

        let req: ChatReq = serde_json::from_value(json!({"model":"free:a","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/a.png"}}]}]})).unwrap();
        assert_eq!(required_capabilities(&req), Some(vec![ModelCapability::Vision]));

        let mut top_k_body = base;
        top_k_body["top_k"] = json!(20);
        let req: ChatReq = serde_json::from_value(top_k_body).unwrap();
        assert_eq!(required_capabilities(&req), None);
    }
}
