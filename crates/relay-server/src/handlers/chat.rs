use std::future::Future;
use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use relay_core::{
    ChatReq, ClientIp, EmbeddingReq, ImageGenReq, PricingRate, RelayError,
    RerankReq, TokenUsage,
};
use relay_engine::{UpstreamReply, RequestMetrics, RequestOutcome, RequestTiming, UsageObservation};
use super::stream::{BillingGuard, StreamBilling, StreamMode, stream_response};
use relay_protocol::AnthropicMsgReq;
use serde::Deserialize;
use serde_json::json;

use super::{client_ip_from, fallback};
use crate::state::AppState;


pub async fn api_health(State(st): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "service": "lilyco-relay",
        "license": "MIT",
        "models_count": st.router.all_models().len(),
        "risk": st.risk.stats()
    }))
}

pub async fn api_list_models(State(st): State<AppState>) -> impl IntoResponse {
    let data: Vec<_> = st
        .router
        .all_models()
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "object": "model",
                "owned_by": m.channel_id,
                "input_per_m": m.input_per_m,
                "output_per_m": m.output_per_m,
                "allow_free": m.allow_free,
                "billing_mode": m.billing_mode,
                "unit_credits": m.unit_credits
            })
        })
        .collect();
    Json(json!({ "object": "list", "data": data }))
}

pub async fn api_model_companies(State(st): State<AppState>) -> impl IntoResponse {
    let models = st.router.all_models();
    Json(json!({ "data": crate::model_companies::cards(&models) }))
}

pub(super) async fn execute_chat_pipeline<T, Finish>(
    st: &AppState,
    client: (&ClientIp, &HeaderMap),
    req: &ChatReq,
    finalize: impl FnOnce(UpstreamReply) -> Finish,
) -> Result<T, RelayError>
where
    Finish: Future<Output = Result<T, RelayError>>,
{
    let (ip, headers) = client;
    st.risk.check_ip(ip)?;
    req.validate()?;
    let raw_key = AppState::extract_bearer(headers)
        .ok_or_else(|| RelayError::Unauthorized("missing bearer api key".into()))?;
    let model = st
        .router
        .find_model(&req.model)
        .ok_or_else(|| RelayError::ModelNotFound(format!("unknown model {}", req.model)))?;
    let verified = match st.ledger.verify_api_key(&raw_key, &model.id).await {
        Ok(k) => {
            st.risk.record_auth_success(ip);
            k
        }
        Err(e) => {
            if matches!(e, RelayError::Unauthorized(_)) {
                st.risk.record_auth_failure(ip);
            }
            return Err(e);
        }
    };
    st.risk.check_key_ip_whitelist(ip, &verified.allowed_ips)?;
    let key_rec = verified.record;
    let policy = st.ledger.get_user_policy(&key_rec.username).await?;
    if policy.banned {
        return Err(RelayError::Forbidden("account is suspended".into()));
    }
    let rate = PricingRate {
        input_per_m: model.input_per_m,
        output_per_m: model.output_per_m,
        allow_free: model.allow_free,
    };
    let est_out = req.max_tokens.unwrap_or(512) as u64;
    let raw_est = rate.calculate_credits(relay_core::TokenUsage {
        prompt_tokens: req.estimate_prompt_tokens(),
        completion_tokens: est_out,
    });
    let est_hold = policy.apply_discount(raw_est);
    st.risk.check_key_spend(&key_rec.id, est_hold)?;
    let hold = st.ledger.pre_hold_paid(&key_rec, est_hold).await?;

    let pool = st.ledger.find_live_channels_with_owner(&model.id, &model.channel_id).await.unwrap_or_default();
    let started = std::time::Instant::now();
    let mut metrics = RequestMetrics { route: None, usage: UsageObservation::default(),
        timing: RequestTiming::default(), outcome: RequestOutcome::Failed };
    let mut resolved = model.id.clone();
    let initial = st.router.call_chat_with_pool(&model, req, &pool).await;
    let attempt = match initial {
        Err(error) if fallback::retryable(&error) => {
            retry_free_chat(st, client, req, (&model, error)).await
        }
        other => other.map(|reply| (reply, model.id.clone())),
    };
    let result = match attempt {
        Ok((reply, selected)) => {
            resolved = selected;
            let usage = reply.usage;
            metrics = reply.metrics.clone();
            finalize(reply).await.map(|output| (output, usage))
        }
        Err(error) => Err(error),
    };
    match result {
        Ok((output, usage)) => {
            let actual = policy.apply_discount(rate.calculate_credits(usage));
            st.ledger.settle_hold_with_metrics(&hold, (&resolved, usage, actual), Some(metrics)).await?;
            Ok(output)
        }
        Err(e) => {
            metrics.outcome = RequestOutcome::Failed;
            metrics.timing.latency_ms = Some(started.elapsed().as_millis() as u64);
            st.ledger.settle_hold_with_metrics(&hold, (&resolved, TokenUsage::default(), 0), Some(metrics)).await?;
            Err(e)
        }
    }
}

async fn retry_free_chat(
    st: &AppState,
    client: (&ClientIp, &HeaderMap),
    req: &ChatReq,
    original: (&relay_core::ModelConfig, RelayError),
) -> Result<(UpstreamReply, String), RelayError> {
    let (model, mut error) = original;
    for candidate in fallback::candidates(st, client, req, model).await? {
        let pool = st.ledger.find_live_channels_with_owner(&candidate.id, &candidate.channel_id).await?;
        let mut replacement = req.clone();
        replacement.model = candidate.id.clone();
        match st.router.call_chat_with_pool(&candidate, &replacement, &pool).await {
            Ok(mut reply) => {
                reply.model = candidate.id.clone();
                return Ok((reply, candidate.id));
            }
            Err(next) if fallback::retryable(&next) => error = next,
            Err(next) => return Err(next),
        }
    }
    Err(error)
}

async fn reserve_chat_pipeline(
    st: &AppState,
    ip: &ClientIp,
    headers: &HeaderMap,
    req: &ChatReq,
) -> Result<(relay_core::ModelConfig, BillingGuard), RelayError> {
    st.risk.check_ip(ip)?;
    req.validate()?;
    let raw_key = AppState::extract_bearer(headers)
        .ok_or_else(|| RelayError::Unauthorized("missing bearer api key".into()))?;
    let model = st
        .router
        .find_model(&req.model)
        .ok_or_else(|| RelayError::ModelNotFound(format!("unknown model {}", req.model)))?;
    let verified = match st.ledger.verify_api_key(&raw_key, &model.id).await {
        Ok(k) => {
            st.risk.record_auth_success(ip);
            k
        }
        Err(e) => {
            if matches!(e, RelayError::Unauthorized(_)) {
                st.risk.record_auth_failure(ip);
            }
            return Err(e);
        }
    };
    st.risk.check_key_ip_whitelist(ip, &verified.allowed_ips)?;
    let key_rec = verified.record;
    let policy = st.ledger.get_user_policy(&key_rec.username).await?;
    if policy.banned {
        return Err(RelayError::Forbidden("account is suspended".into()));
    }
    let rate = PricingRate {
        input_per_m: model.input_per_m,
        output_per_m: model.output_per_m,
        allow_free: model.allow_free,
    };
    let prompt_est = req.estimate_prompt_tokens();
    let est_out = req.max_tokens.unwrap_or(512) as u64;
    let est_hold = policy.apply_discount(rate.calculate_credits(TokenUsage {
        prompt_tokens: prompt_est,
        completion_tokens: est_out,
    }));
    st.risk.check_key_spend(&key_rec.id, est_hold)?;
    let ledger = st.ledger.clone();
    let model_id = model.id.clone();
    // The reservation task owns its guard even if the HTTP handler is cancelled
    // while waiting for a pre-hold or an upstream response.
    let guard = tokio::spawn(async move {
        let hold = ledger.pre_hold_paid(&key_rec, est_hold).await?;
        Ok::<_, RelayError>(BillingGuard::new(ledger, StreamBilling { hold, model_id, rate, policy }, prompt_est))
    }).await.map_err(|_| RelayError::Storage("stream reservation task failed".into()))??;
    Ok((model,guard))
}

async fn open_chat_stream_pipeline(st:&AppState,ip:&ClientIp,headers:&HeaderMap,req:&ChatReq)->Result<(reqwest::Response,BillingGuard),RelayError>{
    let (model,mut guard)=reserve_chat_pipeline(st,ip,headers,req).await?;
    let pool = st.ledger.find_live_channels_with_owner(&model.id, &model.channel_id).await.unwrap_or_default();
    let initial = st.router.open_chat_stream_scoped(&model, (req, guard.replay_principal().as_ref()), &pool).await;
    let attempt = match initial {
        Err(error) if fallback::retryable(&error) => {
            retry_free_stream(st, (ip, headers), req, (&model, error, &guard)).await
        }
        other => other.map(|resp| (resp, model.id.clone())),
    };
    match attempt {
        Ok((resp, selected)) => {
            guard.set_resolved_model(selected);
            Ok((resp, guard))
        }
        Err(e) => {
            guard.set_outcome(RequestOutcome::Failed);
            guard.settle().await?;
            Err(e)
        }
    }
}

// No SSE event has reached the client. Both models have independently zero rates.
async fn retry_free_stream(
    st: &AppState,
    client: (&ClientIp, &HeaderMap),
    req: &ChatReq,
    original: (&relay_core::ModelConfig, RelayError, &BillingGuard),
) -> Result<(reqwest::Response, String), RelayError> {
    let (model, mut error, guard) = original;
    for candidate in fallback::candidates(st, client, req, model).await? {
        let pool = st.ledger.find_live_channels_with_owner(&candidate.id, &candidate.channel_id).await?;
        let mut replacement = req.clone();
        replacement.model = candidate.id.clone();
        match st.router.open_chat_stream_scoped(&candidate, (&replacement, guard.replay_principal().as_ref()), &pool).await {
            Ok(resp) => return Ok((resp, candidate.id)),
            Err(next) if fallback::retryable(&next) => error = next,
            Err(next) => return Err(next),
        }
    }
    Err(error)
}

pub async fn api_openai_chat(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ChatReq>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    if req.stream {
        let (upstream, guard) = match open_chat_stream_pipeline(&st, &ip, &headers, &req).await {
            Ok(value) => value,
            Err(e) => return st.err_response(&headers, e),
        };
        let expose_usage = req.stream_options.as_ref().is_none_or(|options| options.include_usage);
        return stream_response(upstream, guard, StreamMode::OpenAi { expose_usage });
    }
    let reply = match execute_chat_pipeline(&st, (&ip, &headers), &req, |reply| async { Ok(reply) }).await {
        Ok(r) => r,
        Err(e) => return st.err_response(&headers, e),
    };
    let mut message = json!({
        "role": "assistant",
        "content": if reply.output.text.is_empty() {
            serde_json::Value::Null
        } else {
            json!(reply.output.text)
        }
    });
    if !reply.output.tool_calls.is_empty() {
        message["tool_calls"] = json!(reply.output.tool_calls);
    }
    let finish_reason = reply.output.finish_reason.as_deref().unwrap_or("stop");
    Json(json!({
        "id": reply.id,
        "object": "chat.completion",
        "model": reply.model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason
        }],
        "usage": {
            "prompt_tokens": reply.usage.prompt_tokens,
            "completion_tokens": reply.usage.completion_tokens,
            "total_tokens": reply.usage.prompt_tokens + reply.usage.completion_tokens
        }
    }))
    .into_response()
}

pub async fn api_anthropic_messages(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    // Support native Anthropic `x-api-key` header in addition to `Authorization: Bearer` (for Claude Code).
    if AppState::extract_bearer(&headers).is_none()
        && let Some(raw) = headers.get("x-api-key").and_then(|v| v.to_str().ok()).map(str::trim)
        && !raw.is_empty()
        && let Ok(val) = HeaderValue::from_str(&format!("Bearer {raw}"))
    {
        headers.insert(header::AUTHORIZATION, val);
    }
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    let req:AnthropicMsgReq=match serde_json::from_value(body.clone()){
        Ok(req)=>req,
        Err(_)=>return st.err_response(&headers,RelayError::InvalidInput("invalid Anthropic request".into())),
    };
    let chat_req = match req.to_chat_req() {
        Ok(c) => c,
        Err(e) => return st.err_response(&headers, e),
    };
    // Only explicitly configured Responses-only channels use the new path.
    // The old chat adapters retain their established behavior.
    if let Some(model)=st.router.find_model(&chat_req.model) {
        let pool=match st.ledger.find_live_channels_with_owner(&model.id,&model.channel_id).await{
            Ok(pool)=>pool,
            Err(e)=>return st.err_response(&headers,e),
        };
        if st.router.claude_native_provider(&model,&pool).is_some(){
            let (model,mut guard)=match reserve_chat_pipeline(&st,&ip,&headers,&chat_req).await{
                Ok(value)=>value,
                Err(e)=>return st.err_response(&headers,e),
            };
            return match st.router.open_claude_native_request(&model,&body,&pool).await{
                Ok(resp) if chat_req.stream && resp.extensions().get::<relay_protocol::ClaudeGeminiBridge>().is_some()=>super::stream::claude_gemini_stream(resp,guard),
                Ok(resp) if chat_req.stream=>super::stream::claude_responses_stream(resp,guard),
                Ok(resp)=>match super::stream::claude_native_json(resp,guard).await{
                    Ok(value)=>Json(value).into_response(),
                    Err(e)=>st.err_response(&headers,e),
                },
                Err(e)=>{
                    guard.set_outcome(RequestOutcome::Failed);
                    if let Err(settle)=guard.settle().await{return st.err_response(&headers,settle);}
                    st.err_response(&headers,e)
                }
            };
        }
    }
    if chat_req.stream {
        let (upstream, guard) = match open_chat_stream_pipeline(&st, &ip, &headers, &chat_req).await {
            Ok(value) => value,
            Err(e) => return st.err_response(&headers, e),
        };
        return stream_response(upstream, guard, StreamMode::Anthropic);
    }
    let reply = match execute_chat_pipeline(&st, (&ip, &headers), &chat_req, |reply| async { Ok(reply) }).await {
        Ok(r) => r,
        Err(e) => return st.err_response(&headers, e),
    };
    let mut content = Vec::new();
    if !reply.output.text.is_empty() {
        content.push(json!({ "type": "text", "text": reply.output.text }));
    }
    for call in reply.output.tool_calls {
        let input: serde_json::Value = match serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
            Ok(value) if value.is_object() => value,
            _ => return st.err_response(
                &headers,
                RelayError::UpstreamFailed("upstream returned invalid tool-call JSON".into()),
            ),
        };
        content.push(json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.function.name,
            "input": input
        }));
    }
    let stop_reason = match reply.output.finish_reason.as_deref() {
        Some("tool_calls") => "tool_use",
        Some("length") => "max_tokens",
        Some("content_filter") => "refusal",
        _ => "end_turn",
    };
    Json(json!({
        "id": reply.id,
        "type": "message",
        "role": "assistant",
        "model": reply.model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": serde_json::Value::Null,
        "usage": {
            "input_tokens": reply.usage.prompt_tokens,
            "output_tokens": reply.usage.completion_tokens
        }
    }))
    .into_response()
}


pub async fn api_get_model(
    State(st): State<AppState>,
    Path(model_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(m) = st.router.find_model(&model_id) else {
        return st.err_response(&headers, RelayError::ModelNotFound(model_id));
    };
    Json(json!({
        "id": m.id, "object": "model", "owned_by": m.channel_id,
        "input_per_m": m.input_per_m, "output_per_m": m.output_per_m, "allow_free": m.allow_free,
        "billing_mode": m.billing_mode, "unit_credits": m.unit_credits
    }))
    .into_response()
}

async fn forward_paid_endpoint<T: serde::Serialize>(
    st: &AppState,
    ip: &ClientIp,
    headers: &HeaderMap,
    model_id: &str,
    path_suffix: &str,
    body: &T,
) -> Result<serde_json::Value, RelayError> {
    st.risk.check_ip(ip)?;
    let raw_key = AppState::extract_bearer(headers).ok_or_else(|| {
        st.risk.record_auth_failure(ip);
        RelayError::Unauthorized("missing bearer api key".into())
    })?;
    let model = st
        .router
        .find_model(model_id)
        .ok_or_else(|| RelayError::ModelNotFound(format!("unknown model {model_id}")))?;
    let verified = st.ledger.verify_api_key(&raw_key, &model.id).await?;
    st.risk.check_key_ip_whitelist(ip, &verified.allowed_ips)?;
    let policy = st.ledger.get_user_policy(&verified.record.username).await?;
    if policy.banned {
        return Err(RelayError::Forbidden("account is suspended".into()));
    }
    let hold_cost = policy.apply_discount(model.compute_fixed_cost(1));
    st.risk.check_key_spend(&verified.record.id, hold_cost)?;
    let hold = st.ledger.pre_hold_paid(&verified.record, hold_cost).await?;
    let pool = st.ledger.find_live_channels_with_owner(&model.id, &model.channel_id).await.unwrap_or_default();
    match st
        .router
        .forward_json_endpoint_with_pool(&model, path_suffix, body, &pool)
        .await
    {
        Ok(val) => {
            let _ = st.ledger.settle_hold(&hold, &model.id, relay_core::TokenUsage::default(), hold_cost).await;
            Ok(val)
        }
        Err(e) => {
            let _ = st.ledger.refund_hold(&hold, &model.id).await;
            Err(e)
        }
    }
}

pub async fn api_embeddings(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<EmbeddingReq>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    match forward_paid_endpoint(&st, &ip, &headers, &req.model, "embeddings", &req).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => st.err_response(&headers, e),
    }
}

pub async fn api_images(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<ImageGenReq>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    match forward_paid_endpoint(&st, &ip, &headers, &req.model, "images/generations", &req).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => st.err_response(&headers, e),
    }
}


/// OpenAI Responses API passthrough (`POST /v1/responses`) for Codex & modern OpenAI SDKs.
pub async fn api_openai_responses(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    let Some(model_id) = body.get("model").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else {
        return st.err_response(&headers, RelayError::InvalidInput("missing model field".into()));
    };
    if let Err(e) = st.risk.check_ip(&ip) {
        return st.err_response(&headers, e);
    }
    let Some(raw_key) = AppState::extract_bearer(&headers) else {
        return st.err_response(&headers, RelayError::Unauthorized("missing bearer api key".into()));
    };
    let Some(model) = st.router.find_model(model_id) else {
        return st.err_response(&headers, RelayError::ModelNotFound(format!("unknown model {model_id}")));
    };
    let verified = match st.ledger.verify_api_key(&raw_key, &model.id).await {
        Ok(k) => {
            st.risk.record_auth_success(&ip);
            k
        }
        Err(e) => {
            if matches!(e, RelayError::Unauthorized(_)) {
                st.risk.record_auth_failure(&ip);
            }
            return st.err_response(&headers, e);
        }
    };
    if let Err(e) = st.risk.check_key_ip_whitelist(&ip, &verified.allowed_ips) {
        return st.err_response(&headers, e);
    }
    let policy = match st.ledger.get_user_policy(&verified.record.username).await {
        Ok(p) => p,
        Err(e) => return st.err_response(&headers, e),
    };
    if policy.banned {
        return st.err_response(&headers, RelayError::Forbidden("account is suspended".into()));
    }
    let rate = PricingRate {
        input_per_m: model.input_per_m,
        output_per_m: model.output_per_m,
        allow_free: model.allow_free,
    };
    let est_tokens = (body.to_string().len() / 4).max(128) as u64;
    let max_output = match body.get("max_output_tokens") {
        Some(v) => match v.as_u64().filter(|n| (1..=1_000_000).contains(n)) {
            Some(n) => n,
            None => return st.err_response(&headers,RelayError::InvalidInput("max_output_tokens must be 1..1000000".into())),
        },
        None => 512,
    };
    let est_hold = policy.apply_discount(rate.calculate_credits(TokenUsage {
        prompt_tokens: est_tokens,
        completion_tokens: max_output,
    }));
    if let Err(e) = st.risk.check_key_spend(&verified.record.id, est_hold) {
        return st.err_response(&headers, e);
    }
    if body.get("stream").is_some_and(|v| !v.is_boolean()) {
        return st.err_response(&headers, RelayError::InvalidInput("stream must be boolean".into()));
    }
    let ledger = st.ledger.clone();
    let model_id = model.id.clone();
    let key_rec = verified.record;
    let guard = tokio::spawn(async move {
        let hold = ledger.pre_hold_paid(&key_rec, est_hold).await?;
        Ok::<_, RelayError>(BillingGuard::new(ledger, StreamBilling { hold, model_id, rate, policy }, est_tokens))
    }).await;
    let mut guard = match guard {
        Ok(Ok(g)) => g,
        Ok(Err(e)) => return st.err_response(&headers,e),
        Err(_) => return st.err_response(&headers,RelayError::Storage("responses reservation failed".into())),
    };
    let pool = match st.ledger.find_live_channels_with_owner(&model.id, &model.channel_id).await {
        Ok(pool)=>pool,
        Err(e)=> {
            guard.set_outcome(RequestOutcome::Failed);
            if let Err(settle)=guard.settle().await {return st.err_response(&headers,settle);}
            return st.err_response(&headers,e);
        }
    };
    match st.router.open_responses_request(&model,&body,&pool).await {
        Ok(resp) if body["stream"] == true => super::stream::responses_stream(resp,guard),
        Ok(resp)=>match super::stream::responses_json(resp,guard).await {
            Ok(value)=>Json(value).into_response(),
            Err(e)=>st.err_response(&headers,e),
        },
        Err(e) => {
            guard.set_outcome(RequestOutcome::Failed);
            if let Err(settle) = guard.settle().await { return st.err_response(&headers,settle); }
            st.err_response(&headers,e)
        }
    }
}

/// Extract Relay API key from `x-goog-api-key`, `Authorization: Bearer`, or `?key=...` query param.
fn extract_google_or_bearer_key(headers: &HeaderMap, query_key: Option<&str>) -> Option<String> {
    if let Some(k) = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok()).map(str::trim)
        && !k.is_empty()
    {
        return Some(k.to_string());
    }
    if let Some(k) = AppState::extract_bearer(headers) {
        return Some(k);
    }
    query_key.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

#[derive(Deserialize, Default)]
pub struct GeminiKeyQuery {
    pub key: Option<String>,
}

/// Native Google Gemini REST passthrough (`POST /v1beta/models/{*model_action}`) for `gemini-api-cli`.
pub async fn api_gemini_v1beta(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(model_action): Path<String>,
    axum::extract::Query(q): axum::extract::Query<GeminiKeyQuery>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    if let Err(e) = st.risk.check_ip(&ip) {
        return st.err_response(&headers, e);
    }
    let Some((model_id, action)) = model_action.trim().trim_start_matches('/').rsplit_once(':') else {
        return st.err_response(&headers, RelayError::InvalidInput("expected {model}:{action}".into()));
    };
    let Some(raw_key) = extract_google_or_bearer_key(&headers, q.key.as_deref()) else {
        st.risk.record_auth_failure(&ip);
        return st.err_response(&headers, RelayError::Unauthorized("missing x-goog-api-key or bearer key".into()));
    };
    let Some(model) = st.router.find_model(model_id) else {
        return st.err_response(&headers, RelayError::ModelNotFound(format!("unknown model {model_id}")));
    };
    let verified = match st.ledger.verify_api_key(&raw_key, &model.id).await {
        Ok(k) => k,
        Err(e) => {
            st.risk.record_auth_failure(&ip);
            return st.err_response(&headers, e);
        }
    };
    if let Err(e) = st.risk.check_key_ip_whitelist(&ip, &verified.allowed_ips) {
        return st.err_response(&headers, e);
    }
    let policy = match st.ledger.get_user_policy(&verified.record.username).await {
        Ok(p) => p,
        Err(e) => return st.err_response(&headers, e),
    };
    if policy.banned {
        return st.err_response(&headers, RelayError::Forbidden("account is suspended".into()));
    }
    let rate = PricingRate {
        input_per_m: model.input_per_m,
        output_per_m: model.output_per_m,
        allow_free: model.allow_free,
    };
    let est_tokens = (body.to_string().len() / 4).max(128) as u64;
    let raw_est = if model.billing_mode == relay_core::BillingMode::Token {
        rate.calculate_credits(TokenUsage { prompt_tokens: est_tokens, completion_tokens: 512 })
    } else {
        model.compute_fixed_cost(1)
    };
    let est_hold = policy.apply_discount(raw_est);
    if let Err(e) = st.risk.check_key_spend(&verified.record.id, est_hold) {
        return st.err_response(&headers, e);
    }
    let hold = match st.ledger.pre_hold_paid(&verified.record, est_hold).await {
        Ok(h) => h,
        Err(e) => return st.err_response(&headers, e),
    };
    let pool = st.ledger.find_live_channels_with_owner(&model.id, &model.channel_id).await.unwrap_or_default();
    match st.router.call_gemini_v1beta_with_pool(&model, action, &body, &pool).await {
        Ok(mut val) => {
            let usage = relay_protocol::cc_switch::parse_usage(&val)
                .map(|u| u.billing_usage())
                .unwrap_or(TokenUsage { prompt_tokens: est_tokens, completion_tokens: 128 });
            let raw_actual = if model.billing_mode == relay_core::BillingMode::Token {
                rate.calculate_credits(usage)
            } else {
                model.compute_fixed_cost(1)
            };
            let actual = policy.apply_discount(raw_actual);
            let _ = st.ledger.settle_hold(&hold, &model.id, usage, actual).await;
            super::stream::strip_upstream_cost(&mut val);
            Json(val).into_response()
        }
        Err(e) => {
            let _ = st.ledger.refund_hold(&hold, &model.id).await;
            st.err_response(&headers, e)
        }
    }
}

/// Native Google Gemini Decisions API passthrough (`POST /v1beta/decisions`).
/// Validates strict request schema, enforces input-only zero-output credit estimation,
/// and settles strictly against upstream `usage.total_input_tokens`.
pub async fn api_gemini_decisions(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    axum::extract::Query(q): axum::extract::Query<GeminiKeyQuery>,
    headers: HeaderMap,
    Json(req): Json<relay_protocol::GeminiDecisionsReq>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    if let Err(e) = st.risk.check_ip(&ip) {
        return st.err_response(&headers, e);
    }
    if let Err(e) = req.validate() {
        return st.err_response(&headers, e);
    }
    let Some(raw_key) = extract_google_or_bearer_key(&headers, q.key.as_deref()) else {
        st.risk.record_auth_failure(&ip);
        return st.err_response(
            &headers,
            RelayError::Unauthorized("missing x-goog-api-key or bearer key".into()),
        );
    };
    let model_id = req.model.trim();
    let Some(model) = st.router.find_model(model_id) else {
        return st.err_response(
            &headers,
            RelayError::ModelNotFound(format!("unknown model {model_id}")),
        );
    };
    let verified = match st.ledger.verify_api_key(&raw_key, &model.id).await {
        Ok(k) => k,
        Err(e) => {
            if matches!(e, RelayError::Unauthorized(_)) {
                st.risk.record_auth_failure(&ip);
            }
            return st.err_response(&headers, e);
        }
    };
    if let Err(e) = st.risk.check_key_ip_whitelist(&ip, &verified.allowed_ips) {
        return st.err_response(&headers, e);
    }
    let policy = match st.ledger.get_user_policy(&verified.record.username).await {
        Ok(p) => p,
        Err(e) => return st.err_response(&headers, e),
    };
    if policy.banned {
        return st.err_response(
            &headers,
            RelayError::Forbidden("account is suspended".into()),
        );
    }
    let rate = PricingRate {
        input_per_m: model.input_per_m,
        output_per_m: model.output_per_m,
        allow_free: model.allow_free,
    };
    let est_input_tokens = req.estimate_input_tokens();
    let raw_est = if model.billing_mode == relay_core::BillingMode::Token {
        rate.calculate_credits(TokenUsage {
            prompt_tokens: est_input_tokens,
            completion_tokens: 0,
        })
    } else {
        model.compute_fixed_cost(1)
    };
    let est_hold = policy.apply_discount(raw_est);
    if let Err(e) = st.risk.check_key_spend(&verified.record.id, est_hold) {
        return st.err_response(&headers, e);
    }
    let hold = match st.ledger.pre_hold_paid(&verified.record, est_hold).await {
        Ok(h) => h,
        Err(e) => return st.err_response(&headers, e),
    };
    let pool = st
        .ledger
        .find_live_channels_with_owner(&model.id, &model.channel_id)
        .await
        .unwrap_or_default();
    match st
        .router
        .call_gemini_decisions_with_pool(&model, &req, &pool)
        .await
    {
        Ok(mut val) => {
            let usage = relay_protocol::cc_switch::parse_usage(&val)
                .map(|u| u.billing_usage())
                .unwrap_or(TokenUsage {
                    prompt_tokens: est_input_tokens,
                    completion_tokens: 0,
                });
            let raw_actual = if model.billing_mode == relay_core::BillingMode::Token {
                rate.calculate_credits(usage)
            } else {
                model.compute_fixed_cost(1)
            };
            let actual = policy.apply_discount(raw_actual);
            let _ = st.ledger.settle_hold(&hold, &model.id, usage, actual).await;
            super::stream::strip_upstream_cost(&mut val);
            Json(val).into_response()
        }
        Err(e) => {
            let _ = st.ledger.refund_hold(&hold, &model.id).await;
            st.err_response(&headers, e)
        }
    }
}



pub async fn api_rerank(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<RerankReq>,
) -> Response {
    let ip = match client_ip_from(&st, peer, &headers) {
        Ok(v) => v,
        Err(e) => return st.err_response(&headers, e),
    };
    match forward_paid_endpoint(&st, &ip, &headers, &req.model, "rerank", &req).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => st.err_response(&headers, e),
    }
}

