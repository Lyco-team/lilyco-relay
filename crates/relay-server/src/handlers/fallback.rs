//! Opt-in cross-model failover for zero-rated, plain-text chat.
use crate::state::AppState;
use axum::http::HeaderMap;
use relay_core::{ChatContent, ChatReq, ClientIp, ContentPart, ModelConfig, RelayError};

/// No cross-model retry for tool histories, reasoning controls, vision or JSON
/// schemas until the catalog has independently verified capability metadata.
pub(super) fn supports_request(req: &ChatReq) -> bool {
    req.tools.is_empty()
        && req.tool_choice.is_none()
        && req.parallel_tool_calls.is_none()
        && req.response_format.is_none()
        && req.reasoning_effort.is_none()
        && req.top_k.is_none()
        && req.messages.iter().all(|message| {
            message.role != "tool"
                && message.tool_call_id.is_none()
                && message.tool_calls.is_empty()
                && match &message.content {
                    ChatContent::Text(_) => true,
                    ChatContent::Parts(parts) => parts
                        .iter()
                        .all(|part| matches!(part, ContentPart::Text { .. })),
                    ChatContent::Null => false,
                }
        })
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

/// Resolve explicitly approved alternatives under the current key scope.
pub(super) async fn candidates(
    st: &AppState,
    client: (&ClientIp, &HeaderMap),
    req: &ChatReq,
    original: &ModelConfig,
) -> Result<Vec<ModelConfig>, RelayError> {
    if !original.is_free_fallback_candidate() || !supports_request(req) {
        return Ok(Vec::new());
    }
    let (ip, headers) = client;
    let raw = AppState::extract_bearer(headers)
        .ok_or_else(|| RelayError::Unauthorized("missing bearer api key".into()))?;
    let key = st.ledger.verify_api_key(&raw, &original.id).await?;
    st.risk.check_key_ip_whitelist(ip, &key.allowed_ips)?;
    let mut result = Vec::new();
    let mut channels = std::collections::HashSet::from([original.channel_id.clone()]);
    for id in &key.record.fallback_models {
        let Some(candidate) = st.router.find_model(id) else {
            continue;
        };
        if !candidate.is_free_fallback_candidate() || channels.contains(&candidate.channel_id) {
            continue;
        }
        match st.ledger.verify_api_key(&raw, &candidate.id).await {
            Ok(verified) => st.risk.check_key_ip_whitelist(ip, &verified.allowed_ips)?,
            Err(RelayError::Unauthorized(_)) => continue,
            Err(error) => return Err(error),
        }
        channels.insert(candidate.channel_id.clone());
        result.push(candidate);
    }
    Ok(result)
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
    fn complex_requests_are_not_retried_as_plain_text() {
        let base = json!({"model":"free:a","messages":[{"role":"user","content":"hello"}]});
        let req: ChatReq = serde_json::from_value(base.clone()).unwrap();
        assert!(supports_request(&req));
        for (name, value) in [
            (
                "response_format",
                json!({"type":"json_schema","json_schema":{"name":"test","schema":{"type":"object"},"strict":true}}),
            ),
            ("reasoning_effort", json!("high")),
            ("tool_choice", json!("auto")),
            ("parallel_tool_calls", json!(true)),
        ] {
            let mut body = base.clone();
            body[name] = value;
            let req: ChatReq = serde_json::from_value(body).unwrap();
            assert!(!supports_request(&req), "{name}");
        }
        let req: ChatReq = serde_json::from_value(json!({"model":"free:a","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid/a.png"}}]}]})).unwrap();
        assert!(!supports_request(&req));
    }
}
