use std::sync::{Arc, OnceLock};
use relay_protocol::{GeminiChatReplay, GeminiDecisionsReq, GeminiSignatureStore, ReplayPrincipal, ReplayRoute, ReplayScope, SignatureLimits};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dashmap::DashMap;
use relay_core::{
    AudioSpeechReq, BillingMode, ChannelConfig, ChannelProbeResult, ChatReq, ImageGenReq,
    MediaProtocol, ModelConfig, ModelPricingOverride, ModelsCatalog, MusicGenReq, RelayError,
    TokenUsage, VideoGenReq,
};
use reqwest::Client;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};

use crate::gemini_adapter;
use crate::ledger::{LiveChannel, RouteIdentity, RequestMetrics, RequestOutcome, RequestTiming, UsageObservation};
use crate::vertex_auth::VertexAuth;

fn global_vertex_auth() -> &'static VertexAuth {
    static VERTEX: OnceLock<VertexAuth> = OnceLock::new();
    VERTEX.get_or_init(VertexAuth::load_from_env)
}

fn db_vertex_auth(pool: &[LiveChannel]) -> Option<VertexAuth> {
    pool.iter()
        .find(|c| c.provider == "vertex_ai")
        .and_then(|c| VertexAuth::from_json_str(c.api_key.expose_secret()).ok())
}

/// Sanitized assistant output returned by an OpenAI-compatible upstream.
#[derive(Debug, Clone, Serialize)]
pub struct AssistantOutput {
    pub text: String,
    pub tool_calls: Vec<relay_core::ChatToolCall>,
    pub finish_reason: Option<String>,
}

/// Sanitized upstream completion reply (4 fields, Rule of 4).
#[derive(Debug, Clone, Serialize)]
pub struct UpstreamReply {
    pub id: String,
    pub model: String,
    pub output: AssistantOutput,
    pub usage: TokenUsage,
    #[serde(skip)]
    pub metrics: RequestMetrics,
}

#[derive(Deserialize)]
struct OpenAiChoiceMsg {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<relay_core::ChatToolCall>,
}

#[derive(Deserialize)]
struct OpenAiChoice {
    message: OpenAiChoiceMsg,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct OpenAiResp {
    id: Option<String>,
    choices: Option<Vec<OpenAiChoice>>,
}

/// Lock-free runtime state maps (4 fields, Rule of 4).
#[derive(Default)]
struct RouterState {
    cooldowns: DashMap<String, u64>,
    dynamic_models: DashMap<String, ModelConfig>,
    pricing_overrides: DashMap<String, ModelPricingOverride>,
    daily_counts: DashMap<String, (u64, u64)>,
}

/// Multi-upstream router with lock-free circuit-breaker, dynamic pricing & channel quotas (3 fields, Rule of 4).
pub struct UpstreamRouter {
    client: Client,
    catalog: ModelsCatalog,
    state: RouterState,
    gemini_signatures: Arc<GeminiSignatureStore>,
}

const DEFAULT_RATE_LIMIT_COOLDOWN_SECS: u64 = 15;
const MAX_RATE_LIMIT_COOLDOWN_SECS: u64 = 600;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn utc_day() -> u64 {
    now_unix() / 86_400
}

fn apply_channel_mapping(lc: &LiveChannel, model: &ModelConfig) -> ModelConfig {
    if let Some(mapped) = lc.policy.model_mapping.get(&model.id)
        && !mapped.trim().is_empty()
    {
        let mut cloned = model.clone();
        cloned.upstream_model = mapped.trim().to_string();
        return cloned;
    }
    model.clone()
}

impl UpstreamRouter {
    pub fn new(catalog: ModelsCatalog) -> Result<Self, RelayError> {
        // Long-running streaming & high-throughput client:
        // - read_timeout bounds idle stalls without killing active multi-minute reasoning/agent streams
        // - warm connection pool + TCP keepalive + nodelay maximize concurrent SSE throughput
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(12))
            .read_timeout(Duration::from_secs(120))
            .pool_max_idle_per_host(64)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true);
        if let Ok(proxy_url) = std::env::var("UPSTREAM_PROXY")
            && !proxy_url.trim().is_empty()
            && let Ok(proxy) = reqwest::Proxy::all(proxy_url.trim())
        {
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|e| RelayError::Config(format!("http client init: {e}")))?;
        Ok(Self {
            client,
            catalog,
            state: RouterState::default(),
            gemini_signatures: Arc::new(GeminiSignatureStore::new(SignatureLimits {
                ttl: Duration::from_secs(2 * 60 * 60),
                max_entries: 8192,
                max_bytes: 32 * 1024 * 1024,
                max_signature_bytes: 64 * 1024,
            })?),
        })
    }

    /// Hot-apply a model pricing override in memory (zero restart).
    pub fn set_pricing_override(&self, ov: ModelPricingOverride) {
        self.state.pricing_overrides.insert(ov.model_id.clone(), ov);
    }

    pub fn clear_pricing_override(&self, model_id: &str) {
        self.state.pricing_overrides.remove(model_id);
    }

    pub fn load_pricing_overrides(&self, list: Vec<ModelPricingOverride>) {
        for ov in list {
            self.set_pricing_override(ov);
        }
    }

    fn apply_pricing(&self, mut m: ModelConfig) -> ModelConfig {
        if let Some(ov) = self.state.pricing_overrides.get(&m.id) {
            m.billing_mode = ov.billing_mode;
            m.input_per_m = ov.rates.input_per_m;
            m.output_per_m = ov.rates.output_per_m;
            m.unit_credits = ov.rates.unit_credits;
            m.allow_free = ov.rates.allow_free;
        }
        m
    }

    fn try_consume_channel_quota(&self, lc: &LiveChannel) -> bool {
        if lc.policy.daily_limit == 0 {
            return true;
        }
        let today = utc_day();
        let mut entry = self.state.daily_counts.entry(lc.id.clone()).or_insert((today, 0));
        if entry.0 != today {
            entry.0 = today;
            entry.1 = 0;
        }
        if entry.1 >= lc.policy.daily_limit {
            return false;
        }
        entry.1 += 1;
        true
    }

    fn resolve_upstream_model(ch: &ChannelConfig, model: &ModelConfig) -> String {
        let m = model.upstream_model.as_str();
        if ch.provider == "openrouter" && !m.contains('/') {
            if m.starts_with("gemini-") || m.starts_with("gemma-") {
                return format!("google/{m}");
            }
            if m.starts_with("claude-") {
                return format!("anthropic/{m}");
            }
            if m.starts_with("gpt-") {
                return format!("openai/{m}");
            }
            if m.starts_with("deepseek-") {
                return format!("deepseek/{m}");
            }
        }
        if ch.provider == "gemini_openai"
            && let Some(stripped) = m.strip_prefix("google/")
        {
            return stripped.to_string();
        }
        m.to_string()
    }

    fn chat_payload(
        ch: &ChannelConfig,
        model: &ModelConfig,
        req: &ChatReq,
        stream: bool,
    ) -> Result<serde_json::Value, RelayError> {
        let mut body = serde_json::to_value(req)
            .map_err(|_| RelayError::InvalidInput("chat request serialization failed".into()))?;
        let Some(object) = body.as_object_mut() else {
            return Err(RelayError::InvalidInput(
                "chat request must serialize as an object".into(),
            ));
        };
        object.insert(
            "model".into(),
            serde_json::json!(Self::resolve_upstream_model(ch, model)),
        );
        object.insert("stream".into(), serde_json::json!(stream));
        if stream {
            object.insert(
                "stream_options".into(),
                serde_json::json!({ "include_usage": true }),
            );
        } else {
            object.remove("stream_options");
        }
        crate::reasoning::apply(&mut body, ch, model, req.reasoning_effort.as_ref());
        Ok(body)
    }

    pub fn catalog(&self) -> &ModelsCatalog {
        &self.catalog
    }

    /// Merged view of static `models.toml` + dynamically synced upstream models + live pricing overrides.
    pub fn all_models(&self) -> Vec<ModelConfig> {
        let mut out: Vec<ModelConfig> = self
            .catalog
            .models
            .iter()
            .cloned()
            .map(|m| self.apply_pricing(m))
            .collect();
        for entry in self.state.dynamic_models.iter() {
            let m = entry.value();
            if !out.iter().any(|existing| existing.id == m.id) {
                out.push(self.apply_pricing(m.clone()));
            }
        }
        out
    }

    /// Look up a model across both static catalog and dynamically synced models with live pricing overrides.
    pub fn find_model(&self, id: &str) -> Option<ModelConfig> {
        if let Some(m) = self.catalog.find_model(id) {
            return Some(self.apply_pricing(m.clone()));
        }
        self.state
            .dynamic_models
            .get(id)
            .map(|v| self.apply_pricing(v.value().clone()))
    }

    /// Dynamically pull `/models` from a live upstream channel and merge new models into memory.
    pub async fn sync_channel_models(&self, ch: &LiveChannel) -> Result<usize, RelayError> {
        let base = ch.base_url.trim_end_matches('/');
        let key = ch.api_key.expose_secret();
        let url = format!("{base}/models");
        let resp = self
            .client
            .get(&url)
            .bearer_auth(key)
            .send()
            .await
            .map_err(|e| RelayError::UpstreamFailed(format!("sync {}: {e}", ch.id)))?;
        if !resp.status().is_success() {
            return Err(RelayError::UpstreamFailed(format!(
                "sync {} http {}",
                ch.id,
                resp.status()
            )));
        }
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| RelayError::UpstreamFailed(format!("sync {} json: {e}", ch.id)))?;
        let arr = val
            .get("data")
            .and_then(|d| d.as_array())
            .or_else(|| val.get("models").and_then(|d| d.as_array()));
        let Some(items) = arr else {
            return Ok(0);
        };
        let is_free_pool = ch.id.to_lowercase().contains("free");
        let mut added = 0usize;
        for item in items.iter().take(120) {
            let raw_id = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if raw_id.is_empty() {
                continue;
            }
            let clean = raw_id.strip_prefix("models/").unwrap_or(raw_id);
            let model_id = if is_free_pool && !clean.starts_with("free:") {
                format!("free:{clean}")
            } else {
                clean.to_string()
            };
            if self.catalog.find_model(&model_id).is_some() {
                continue;
            }
            let free_flag = is_free_pool || clean.ends_with(":free");
            self.state.dynamic_models.insert(
                model_id.clone(),
                ModelConfig {
                    id: model_id,
                    channel_id: ch.id.clone(),
                    upstream_model: clean.to_string(),
                    input_per_m: if free_flag { 0 } else { 20 },
                    output_per_m: if free_flag { 0 } else { 80 },
                    allow_free: free_flag,
                    billing_mode: BillingMode::Token,
                    unit_credits: 0,
                },
            );
            added += 1;
        }
        Ok(added)
    }

    /// Live probe an upstream channel: measure latency, count `/models`, and query upstream balance.
    pub async fn probe_channel(&self, ch: &LiveChannel) -> ChannelProbeResult {
        let base = ch.base_url.trim_end_matches('/');
        let key = ch.api_key.expose_secret();
        let t0 = std::time::Instant::now();
        if ch.provider == "vertex_ai" {
            let auth = VertexAuth::from_json_str(key).ok();
            let (ok, detail) = match auth.as_ref() {
                Some(va) => match va.access_token(&self.client).await {
                    Ok(_) => (
                        true,
                        format!("Vertex OAuth2 正常 (project: {})", va.project_id().unwrap_or("default")),
                    ),
                    Err(e) => (false, format!("OAuth2 换取失败: {e}")),
                },
                None => (false, "无效的 Vertex JSON 凭证".to_string()),
            };
            return ChannelProbeResult {
                ok,
                latency_ms: t0.elapsed().as_millis() as u64,
                models_count: if ok { 4 } else { 0 },
                balance_text: detail,
            };
        }
        if ch.provider == "moss_gpu" {
            let health_url = format!("{base}/health");
            let (ok, detail) = match self.client.get(&health_url).send().await {
                Ok(r) if r.status().is_success() => {
                    let v = r.json::<serde_json::Value>().await.unwrap_or_default();
                    let w = v.get("workers_online").and_then(|x| x.as_u64()).unwrap_or(0);
                    (true, format!("MOSS GPU 算力池在线 (workers: {w})"))
                }
                _ => (false, "MOSS Broker 不可达".to_string()),
            };
            return ChannelProbeResult {
                ok,
                latency_ms: t0.elapsed().as_millis() as u64,
                models_count: if ok { 3 } else { 0 },
                balance_text: detail,
            };
        }
        let models_url = format!("{base}/models");
        let req = if ch.provider == "anthropic_native" {
            self.client
                .get(&models_url)
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        } else {
            self.client.get(&models_url).bearer_auth(key)
        };
        let (ok, models_count) = match req.send().await {
            Ok(r) if r.status().is_success() => {
                let cnt = r
                    .json::<serde_json::Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("data").and_then(|d| d.as_array()).map(|a| a.len()))
                    .unwrap_or(0);
                (true, cnt)
            }
            _ => (false, 0),
        };
        let latency_ms = t0.elapsed().as_millis() as u64;
        let balance_text = self.query_upstream_balance(base, &ch.provider, key).await;
        ChannelProbeResult { ok, latency_ms, models_count, balance_text }
    }

    async fn query_upstream_balance(&self, base: &str, provider: &str, key: &str) -> String {
        // 1. OpenRouter: GET /credits -> data.total_credits - data.total_usage
        if provider == "openrouter" || base.contains("openrouter.ai") {
            let url = format!("{base}/credits");
            if let Ok(r) = self.client.get(&url).bearer_auth(key).send().await
                && r.status().is_success()
                && let Ok(v) = r.json::<serde_json::Value>().await
            {
                let total = v.pointer("/data/total_credits").and_then(|x| x.as_f64()).unwrap_or(0.0);
                let used = v.pointer("/data/total_usage").and_then(|x| x.as_f64()).unwrap_or(0.0);
                return format!("${:.4} 可用 (总额 ${:.2})", (total - used).max(0.0), total);
            }
        }
        // 2. DeepSeek Official: GET /user/balance
        if base.contains("api.deepseek.com") {
            let root = base.trim_end_matches("/v1");
            if let Ok(r) = self.client.get(format!("{root}/user/balance")).bearer_auth(key).send().await
                && r.status().is_success()
                && let Ok(v) = r.json::<serde_json::Value>().await
                && let Some(arr) = v.get("balance_infos").and_then(|x| x.as_array())
                && let Some(first) = arr.first()
            {
                let cur = first.get("currency").and_then(|x| x.as_str()).unwrap_or("CNY");
                let bal = first.get("total_balance").and_then(|x| x.as_str()).unwrap_or("0");
                return format!("{bal} {cur}");
            }
        }
        // 3. SiliconFlow: GET /user/info
        if base.contains("siliconflow")
            && let Ok(r) = self.client.get(format!("{base}/user/info")).bearer_auth(key).send().await
            && r.status().is_success()
            && let Ok(v) = r.json::<serde_json::Value>().await
            && let Some(bal) = v.pointer("/data/totalBalance").and_then(|x| x.as_str())
        {
            return format!("¥{bal} CNY");
        }
        // 4. Generic OpenAI / New-API compatible: /dashboard/billing/credit_grants
        let root = base.trim_end_matches("/v1");
        if let Ok(r) = self
            .client
            .get(format!("{root}/v1/dashboard/billing/credit_grants"))
            .bearer_auth(key)
            .send()
            .await
            && r.status().is_success()
            && let Ok(v) = r.json::<serde_json::Value>().await
            && let Some(avail) = v.get("total_available").and_then(|x| x.as_f64())
        {
            return format!("${avail:.4} 可用");
        }
        "该上游未开放余额接口（已测通）".to_string()
    }

    fn model_cooldown_key(channel_id: &str, upstream_model: &str) -> String {
        format!("{channel_id}:{upstream_model}")
    }

    fn cooldown_remaining(&self, key: &str) -> u64 {
        self.state.cooldowns.get(key)
            .map_or(0, |until| until.saturating_sub(now_unix()))
    }

    fn is_cooled(&self, channel_id: &str) -> bool {
        self.cooldown_remaining(channel_id) > 0
    }

    fn model_cooldown_remaining(&self, channel_id: &str, upstream_model: &str) -> u64 {
        let model_key = Self::model_cooldown_key(channel_id, upstream_model);
        self.cooldown_remaining(channel_id)
            .max(self.cooldown_remaining(&model_key))
    }

    fn is_model_cooled(&self, channel_id: &str, upstream_model: &str) -> bool {
        self.model_cooldown_remaining(channel_id, upstream_model) > 0
    }

    fn trip_cooldown(&self, key: &str, secs: u64) {
        let until = now_unix().saturating_add(secs);
        let mut entry = self.state.cooldowns.entry(key.to_string()).or_insert(until);
        *entry = (*entry).max(until);
    }

    fn parse_retry_after_secs(headers: &reqwest::header::HeaderMap, fallback_secs: u64) -> u64 {
        // Parse RFC Retry-After delay-seconds; respect shorter upstream values
        // while clamping bounds to avoid tight loops or indefinite lockouts.
        headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(fallback_secs)
            .clamp(1, MAX_RATE_LIMIT_COOLDOWN_SECS)
    }

    fn model_cooling_error(&self, channel_id: &str, upstream_model: &str) -> RelayError {
        let model_key = Self::model_cooldown_key(channel_id, upstream_model);
        let model_remaining = self.cooldown_remaining(&model_key);
        if model_remaining > 0 {
            return RelayError::UpstreamBackoff {
                detail: format!("channel {channel_id} model {upstream_model} cooling down"),
                retry_after_secs: model_remaining,
            };
        }
        RelayError::UpstreamFailed(format!("channel {channel_id} cooling down"))
    }

    fn rate_limit_error(
        &self,
        scope: (&str, &str),
        headers: &reqwest::header::HeaderMap,
        fallback_secs: u64,
    ) -> RelayError {
        let (channel_id, upstream_model) = scope;
        let key = Self::model_cooldown_key(channel_id, upstream_model);
        let delay = Self::parse_retry_after_secs(headers, fallback_secs);
        self.trip_cooldown(&key, delay);
        RelayError::UpstreamBackoff {
            detail: format!("upstream {channel_id} model {upstream_model} returned HTTP 429"),
            retry_after_secs: self.cooldown_remaining(&key).max(1),
        }
    }

    /// Try all DB-backed pool channels first (automatic failover on 429/5xx), then fall back to TOML env channel.
    pub async fn call_chat_with_pool(
        &self,
        model: &ModelConfig,
        req: &ChatReq,
        pool: &[LiveChannel],
    ) -> Result<UpstreamReply, RelayError> {
        let mut last_err: Option<RelayError> = None;
        let mut cooled_err: Option<RelayError> = None;
        let pinned = model.id.starts_with("free:");
        let mut owner_present = false;
        for lc in pool {
            if pinned && lc.id != model.channel_id { continue; }
            owner_present |= lc.id == model.channel_id;
            let effective = apply_channel_mapping(lc, model);
            let ch = ChannelConfig {
                id: lc.id.clone(),
                provider: lc.provider.clone(),
                base_url: lc.base_url.clone(),
                api_key_env: String::new(),
                weight: 100,
                enabled: true,
            };
            let upstream_model = Self::resolve_upstream_model(&ch, &effective);
            if self.is_model_cooled(&lc.id, &upstream_model) {
                cooled_err.get_or_insert_with(|| self.model_cooling_error(&lc.id, &upstream_model));
                continue;
            }
            if !self.try_consume_channel_quota(lc) {
                continue;
            }
            match self.send_openai_compat(&ch, &effective, req, lc.api_key.expose_secret()).await {
                Ok(reply) => return Ok(reply),
                Err(e) => last_err = Some(e),
            }
        }
        if pinned && owner_present {
            return Err(last_err.or(cooled_err).unwrap_or_else(|| {
                RelayError::UpstreamFailed("free model channel cooling down or quota unavailable".into())
            }));
        }
        match self.call_chat(model, req).await {
            Ok(r) => Ok(r),
            Err(e) => Err(last_err.or(cooled_err).unwrap_or(e)),
        }
    }

    /// Open a true token-by-token upstream SSE stream (`stream: true`) with pool failover.
    pub async fn open_chat_stream_with_pool(
        &self,
        model: &ModelConfig,
        req: &ChatReq,
        pool: &[LiveChannel],
    ) -> Result<reqwest::Response, RelayError> {
        self.open_chat_stream_scoped(model, (req, None), pool).await
    }

    /// Authenticated principal is derived from the ledger hold, never request metadata.
    pub async fn open_chat_stream_scoped(
        &self,
        model: &ModelConfig,
        request: (&ChatReq, Option<&ReplayPrincipal<'_>>),
        pool: &[LiveChannel],
    ) -> Result<reqwest::Response, RelayError> {
        let (req, principal) = request;
        let mut last_err: Option<RelayError> = None;
        let mut cooled_err: Option<RelayError> = None;
        let pinned = model.id.starts_with("free:");
        let mut owner_present = false;
        for lc in pool {
            if pinned && lc.id != model.channel_id { continue; }
            owner_present |= lc.id == model.channel_id;
            let effective = apply_channel_mapping(lc, model);
            let ch = ChannelConfig {
                id: lc.id.clone(),
                provider: lc.provider.clone(),
                base_url: lc.base_url.clone(),
                api_key_env: String::new(),
                weight: 100,
                enabled: true,
            };
            let upstream_model = Self::resolve_upstream_model(&ch, &effective);
            if self.is_model_cooled(&lc.id, &upstream_model) {
                cooled_err.get_or_insert_with(|| self.model_cooling_error(&lc.id, &upstream_model));
                continue;
            }
            if !self.try_consume_channel_quota(lc) {
                continue;
            }
            match self.open_openai_stream(&ch, &effective, req, (lc.api_key.expose_secret(), principal)).await {
                Ok(resp) => return Ok(resp),
                Err(e) => last_err = Some(e),
            }
        }
        if pinned && owner_present {
            return Err(last_err.or(cooled_err).unwrap_or_else(|| {
                RelayError::UpstreamFailed("free model channel cooling down or quota unavailable".into())
            }));
        }
        if let Some(ch) = self.catalog.find_channel(&model.channel_id) {
            let upstream_model = Self::resolve_upstream_model(ch, model);
            if self.is_model_cooled(&ch.id, &upstream_model) {
                return Err(last_err.or(cooled_err).unwrap_or_else(|| self.model_cooling_error(&ch.id, &upstream_model)));
            }
            if let Ok(api_key) = std::env::var(&ch.api_key_env)
                && !api_key.trim().is_empty()
            {
                return self.open_openai_stream(ch, model, req, (&api_key, principal)).await;
            }
        }
        Err(last_err.or(cooled_err).unwrap_or_else(|| RelayError::UpstreamFailed("no live upstream channel".into())))
    }

    async fn open_openai_stream(
        &self,
        ch: &ChannelConfig,
        model: &ModelConfig,
        req: &ChatReq,
        auth: (&str, Option<&ReplayPrincipal<'_>>),
    ) -> Result<reqwest::Response, RelayError> {
        let (api_key, principal) = auth;
        let url = format!("{}/chat/completions", ch.base_url.trim_end_matches('/'));
        let mut body = Self::chat_payload(ch, model, req, true)?;
        let replay = if ch.provider == "gemini_openai" {
            principal.map(|principal| self.gemini_replay_context(ch, model, (api_key, principal))).transpose()?
        } else { None };
        if let Some(replay) = &replay {
            let _restored = replay.restore_history(&mut body)?;
        }
        let mut builder = self.client.post(&url).bearer_auth(api_key).json(&body);
        if ch.provider == "openrouter" {
            builder = builder
                .header("HTTP-Referer", "https://dev.lain42.top")
                .header("X-Title", "Lilyco Relay");
        }
        let mut resp = builder.send().await.map_err(|_| {
            self.trip_cooldown(&ch.id, 30);
            RelayError::UpstreamFailed(format!("upstream {} stream connect timeout", ch.id))
        })?;
        let status = resp.status();
        if !status.is_success() {
            if status.as_u16() == 429 {
                let upstream_model = Self::resolve_upstream_model(ch, model);
                return Err(self.rate_limit_error(
                    (&ch.id, &upstream_model),
                    resp.headers(),
                    DEFAULT_RATE_LIMIT_COOLDOWN_SECS,
                ));
            }
            if matches!(status.as_u16(), 401..=403) || status.is_server_error() {
                self.trip_cooldown(&ch.id, 30);
            }
            return Err(RelayError::UpstreamFailed(format!("upstream {} stream HTTP {}", ch.id, status.as_u16())));
        }
        resp.extensions_mut().insert(RouteIdentity { provider: ch.provider.clone(), channel_id: ch.id.clone() });
        if let Some(replay) = replay { resp.extensions_mut().insert(replay); }
        Ok(resp)
    }

    fn gemini_replay_context(
        &self, ch:&ChannelConfig, model:&ModelConfig,
        auth:(&str, &ReplayPrincipal<'_>),
    ) -> Result<GeminiChatReplay, RelayError> {
        let (credential, principal) = auth;
        // Fingerprint the effective credential in memory. It is never logged,
        // exposed, or used as a new authentication token.
        let digest = ring::digest::digest(&ring::digest::SHA256, credential.as_bytes());
        let revision = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>();
        let effective = Self::resolve_upstream_model(ch, model);
        let scope = ReplayScope::new(
            ReplayPrincipal{owner:principal.owner,key_id:principal.key_id},
            ReplayRoute{channel_id:&ch.id,upstream_model:&effective,endpoint:&ch.base_url,credential_revision:&revision},
            &format!("chat-tool-history:{}",model.id),
        )?;
        Ok(GeminiChatReplay::new(self.gemini_signatures.clone(),scope))
    }

    /// Forward validated ChatReq to Google AI Studio (Gemini), OpenRouter, or OpenAI-compatible upstream.
    /// Sanitizes all upstream errors so API keys or internal URLs are NEVER leaked!
    pub async fn call_chat(
        &self,
        model: &ModelConfig,
        req: &ChatReq,
    ) -> Result<UpstreamReply, RelayError> {
        let ch = self
            .catalog
            .find_channel(&model.channel_id)
            .ok_or_else(|| RelayError::ModelNotFound(format!("channel {} disabled", model.channel_id)))?;
        let upstream_model = Self::resolve_upstream_model(ch, model);
        if self.is_model_cooled(&ch.id, &upstream_model) {
            return Err(self.model_cooling_error(&ch.id, &upstream_model));
        }
        let api_key = std::env::var(&ch.api_key_env)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| RelayError::UpstreamFailed(format!("upstream env {} not set", ch.api_key_env)))?;

        self.send_openai_compat(ch, model, req, &api_key).await
    }

    async fn send_openai_compat(
        &self,
        ch: &ChannelConfig,
        model: &ModelConfig,
        req: &ChatReq,
        api_key: &str,
    ) -> Result<UpstreamReply, RelayError> {
        let started = std::time::Instant::now();
        let url = format!("{}/chat/completions", ch.base_url.trim_end_matches('/'));
        let payload = Self::chat_payload(ch, model, req, false)?;
        let mut builder = self
            .client
            .post(&url)
            .bearer_auth(api_key)
            .json(&payload);
        if ch.provider == "openrouter" {
            builder = builder
                .header("HTTP-Referer", "https://dev.lain42.top")
                .header("X-Title", "Lilyco Relay");
        }
        let resp = builder.send().await.map_err(|_| {
            self.trip_cooldown(&ch.id, 30);
            RelayError::UpstreamFailed(format!("upstream {} network timeout", ch.id))
        })?;
        let status = resp.status();
        if status.as_u16() == 429 {
            let upstream_model = Self::resolve_upstream_model(ch, model);
            return Err(self.rate_limit_error(
                (&ch.id, &upstream_model),
                resp.headers(),
                DEFAULT_RATE_LIMIT_COOLDOWN_SECS,
            ));
        }
        if matches!(status.as_u16(), 401..=403) || status.is_server_error() {
            self.trip_cooldown(&ch.id, 60);
            return Err(RelayError::UpstreamFailed(format!(
                "upstream {} returned HTTP {}",
                ch.id,
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(RelayError::UpstreamFailed(format!(
                "upstream {} rejected request (HTTP {})",
                ch.id,
                status.as_u16()
            )));
        }
        let raw: serde_json::Value = resp.json().await
            .map_err(|_| RelayError::UpstreamFailed("invalid upstream json".into()))?;
        let normalized = relay_protocol::cc_switch::unwrap_chat_completion_envelope(raw);
        let reported_usage = relay_protocol::cc_switch::parse_usage(&normalized);
        let observed = UsageObservation::from_response(&normalized, Some(&ch.provider));
        let parsed: OpenAiResp = serde_json::from_value(normalized)
            .map_err(|_| RelayError::UpstreamFailed("invalid upstream chat response".into()))?;
        let choice = parsed.choices.and_then(|mut choices| choices.pop());
        let text = choice
            .as_ref()
            .and_then(|choice| choice.message.content.clone())
            .unwrap_or_default();
        let tool_calls = choice
            .as_ref()
            .map(|choice| choice.message.tool_calls.clone())
            .unwrap_or_default();
        let finish_reason = choice.and_then(|choice| choice.finish_reason);
        for call in &tool_calls {
            call.validate().map_err(|_| RelayError::UpstreamFailed("upstream returned invalid tool call".into()))?;
        }
        if text.is_empty() && tool_calls.is_empty() {
            return Err(RelayError::UpstreamFailed("upstream returned neither text nor tool calls".into()));
        }
        let completion_chars = text.len()
            + tool_calls.iter().map(|call| call.function.arguments.len()).sum::<usize>();
        let usage = reported_usage.map_or_else(
            || TokenUsage {
                prompt_tokens: req.estimate_prompt_tokens(),
                completion_tokens: (completion_chars / 3).max(1) as u64,
            },
            |u| u.billing_usage(),
        );
        Ok(UpstreamReply {
            id: parsed.id.unwrap_or_else(|| format!("chatcmpl-l42-{}", now_unix())),
            model: model.id.clone(),
            output: AssistantOutput { text, tool_calls, finish_reason },
            usage,
            metrics: RequestMetrics { route: Some(RouteIdentity { provider: ch.provider.clone(), channel_id: ch.id.clone() }), usage: observed,
                timing: RequestTiming { latency_ms: Some(started.elapsed().as_millis() as u64), first_token_ms: None }, outcome: RequestOutcome::Success },
        })
    }

    /// Forward typed OpenAI-compatible endpoints (`/embeddings`, `/images/generations`, `/rerank`, `/responses`).
    pub async fn forward_json_endpoint<T: Serialize>(
        &self,
        model: &ModelConfig,
        path_suffix: &str,
        body: &T,
    ) -> Result<serde_json::Value, RelayError> {
        let ch = self
            .catalog
            .find_channel(&model.channel_id)
            .ok_or_else(|| RelayError::ModelNotFound(format!("channel {} disabled", model.channel_id)))?;
        if self.is_cooled(&ch.id) {
            return Err(RelayError::UpstreamFailed(format!("channel {} cooling down", ch.id)));
        }
        let api_key = std::env::var(&ch.api_key_env)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| RelayError::UpstreamFailed(format!("upstream env {} not set", ch.api_key_env)))?;
        let url = format!("{}/{}", ch.base_url.trim_end_matches('/'), path_suffix.trim_start_matches('/'));
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&api_key)
            .json(body)
            .send()
            .await
            .map_err(|_| {
                self.trip_cooldown(&ch.id, 30);
                RelayError::UpstreamFailed(format!("upstream {} timeout", ch.id))
            })?;
        if !resp.status().is_success() {
            return Err(RelayError::UpstreamFailed(format!("upstream {} HTTP {}", ch.id, resp.status().as_u16())));
        }
        resp.json::<serde_json::Value>()
            .await
            .map_err(|_| RelayError::UpstreamFailed("invalid upstream json".into()))
    }

    /// Forward JSON endpoint (images/embeddings/rerank) using DB live channel pool first,
    /// rewriting `model` to the channel's `upstream_model`, with fallback to static env channel.
    pub async fn forward_json_endpoint_with_pool<T: Serialize>(
        &self,
        model: &ModelConfig,
        path_suffix: &str,
        body: &T,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        if pool.is_empty() {
            return self.forward_json_endpoint(model, path_suffix, body).await;
        }
        let mut payload = serde_json::to_value(body)
            .map_err(|_| RelayError::UpstreamFailed("serialize payload failed".into()))?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("model".into(), serde_json::Value::String(model.upstream_model.clone()));
        }
        let mut last_err = None;
        let is_gemini_img = path_suffix.trim_start_matches('/') == "images/generations"
            && MediaProtocol::detect(&model.upstream_model).is_gemini_native();
        if is_gemini_img
            && let Ok(img_req) = serde_json::from_value::<ImageGenReq>(payload.clone())
        {
            if model.upstream_model.contains("nano-banana") {
                if let Some(db_va) = db_vertex_auth(pool) {
                    return gemini_adapter::vertex_generate_image(&self.client, &db_va, &model.upstream_model, &img_req).await;
                }
                let vauth = global_vertex_auth();
                if vauth.is_configured() {
                    return gemini_adapter::vertex_generate_image(&self.client, vauth, &model.upstream_model, &img_req).await;
                }
            }
            for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
                if self.is_cooled(&ch.id) {
                    continue;
                }
                match gemini_adapter::generate_image(&self.client, ch, &model.upstream_model, &img_req).await {
                    Ok(v) => return Ok(v),
                    Err(e) => {
                        if e.to_string().contains("429") || e.to_string().contains("50") {
                            self.trip_cooldown(&ch.id, 60);
                        }
                        last_err = Some(e);
                    }
                }
            }
            return Err(last_err.unwrap_or_else(|| {
                RelayError::UpstreamFailed("no live gemini channel available for native image".into())
            }));
        }
        for ch in pool {
            if self.is_cooled(&ch.id) || !self.try_consume_channel_quota(ch) {
                continue;
            }
            let effective = apply_channel_mapping(ch, model);
            let mut ch_payload = payload.clone();
            if let Some(obj) = ch_payload.as_object_mut() {
                obj.insert("model".into(), serde_json::Value::String(effective.upstream_model));
            }
            let url = format!("{}/{}", ch.base_url.trim_end_matches('/'), path_suffix.trim_start_matches('/'));
            match self
                .client
                .post(&url)
                .bearer_auth(ch.api_key.expose_secret())
                .json(&ch_payload)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    return resp
                        .json::<serde_json::Value>()
                        .await
                        .map_err(|_| RelayError::UpstreamFailed("invalid upstream json".into()));
                }
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    if code == 429 || code >= 500 {
                        self.trip_cooldown(&ch.id, 60);
                    }
                    last_err = Some(RelayError::UpstreamFailed(format!("upstream {} HTTP {code}", ch.id)));
                }
                Err(_) => {
                    self.trip_cooldown(&ch.id, 30);
                    last_err = Some(RelayError::UpstreamFailed(format!("upstream {} timeout", ch.id)));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live upstream channel".into())))
    }

    /// Detect an explicitly configured Responses-only route. Mixed protocol pools
    /// cannot safely select the old Chat path or native Responses by inference.
    pub fn claude_native_provider(&self,model:&ModelConfig,pool:&[LiveChannel])->Option<&str>{
        if pool.is_empty(){
            self.catalog.find_channel(&model.channel_id).and_then(|c|match c.provider.as_str(){"openai_responses"=>Some("openai_responses"),"gemini_native"=>Some("gemini_native"),_=>None})
        }else{
            pool.iter().find_map(|c|match c.provider.as_str(){"openai_responses"=>Some("openai_responses"),"gemini_native"=>Some("gemini_native"),_=>None})
        }
    }

    pub async fn open_claude_native_request(&self,model:&ModelConfig,body:&serde_json::Value,pool:&[LiveChannel])->Result<reqwest::Response,RelayError>{
        let provider=self.claude_native_provider(model,pool).ok_or_else(||RelayError::InvalidInput("missing Claude native channel".into()))?;
        if pool.iter().any(|c|c.provider!=provider){
            return Err(RelayError::InvalidInput("Claude native conversion requires a dedicated protocol channel pool".into()));
        }
        // open_responses_request performs the effective per-channel model mapping
        // and quota check. Prepare with the resolved upstream model in that path.
        // Internal dispatch uses a separate function, not a client-controllable wire flag.
        if pool.is_empty(){
            let ch=self.catalog.find_channel(&model.channel_id)
                .ok_or_else(||RelayError::ModelNotFound("Responses channel not configured".into()))?;
            let upstream_model=Self::resolve_upstream_model(ch,model);
            if !ch.enabled{return Err(RelayError::UpstreamFailed("Responses channel unavailable".into()));}
            if self.is_model_cooled(&ch.id,&upstream_model){return Err(self.model_cooling_error(&ch.id,&upstream_model));}
            let key=std::env::var(&ch.api_key_env).ok().filter(|s|!s.trim().is_empty())
                .ok_or_else(||RelayError::UpstreamFailed("Responses channel credential unavailable".into()))?;
            let mut response=self.send_claude_native((&ch.base_url,&key,&ch.provider),body,(&ch.id,&upstream_model)).await?;
            response.extensions_mut().insert(RouteIdentity{provider:ch.provider.clone(),channel_id:ch.id.clone()});
            return Ok(response);
        }
        let mut cooled_err=None;
        for ch in pool{
            let effective=apply_channel_mapping(ch,model);
            if self.is_model_cooled(&ch.id,&effective.upstream_model){
                cooled_err.get_or_insert_with(||self.model_cooling_error(&ch.id,&effective.upstream_model));
                continue;
            }
            if !self.try_consume_channel_quota(ch){continue;}
            let mut response=self.send_claude_native((&ch.base_url,ch.api_key.expose_secret(),&ch.provider),body,(&ch.id,&effective.upstream_model)).await?;
            response.extensions_mut().insert(RouteIdentity{provider:ch.provider.clone(),channel_id:ch.id.clone()});
            return Ok(response);
        }
        Err(cooled_err.unwrap_or_else(||RelayError::UpstreamFailed("no live Claude Responses channel".into())))
    }


    async fn send_claude_native(&self,route:(&str,&str,&str),body:&serde_json::Value,target:(&str,&str))->Result<reqwest::Response,RelayError>{
        let (base,key,provider)=route;
        let (channel_id,model)=target;
        if provider=="openai_responses"{
            let payload=relay_protocol::ClaudeResponsesBridge::prepare(body,model)?;
            return self.send_responses_request(route,channel_id,&payload).await;
        }
        self.send_claude_gemini((base,key),body,(channel_id,model)).await
    }

    async fn send_claude_gemini(&self,endpoint:(&str,&str),body:&serde_json::Value,target:(&str,&str))->Result<reqwest::Response,RelayError>{
        let (base,key)=endpoint;
        let (channel_id,raw_model)=target;
        let model=crate::gemini_adapter::clean_model_id(raw_model);
        if model.is_empty()||!model.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_'|b'.')){
            return Err(RelayError::InvalidInput("invalid Gemini model path".into()));
        }
        let (payload,bridge)=relay_protocol::ClaudeGeminiBridge::prepare(body,&model)?;
        let root=crate::gemini_adapter::native_v1beta_root(base);
        let streaming=body["stream"]==true;
        let method=if streaming{"streamGenerateContent?alt=sse"}else{"generateContent"};
        let mut response=self.client.post(format!("{root}/models/{model}:{method}")).header("x-goog-api-key",key).json(&payload).send().await
            .map_err(|_|RelayError::UpstreamFailed("Gemini upstream connection failed".into()))?;
        if response.status().as_u16()==429{
            return Err(self.rate_limit_error((channel_id,raw_model),response.headers(),DEFAULT_RATE_LIMIT_COOLDOWN_SECS));
        }
        if !response.status().is_success(){return Err(RelayError::UpstreamFailed(format!("Gemini upstream HTTP {}",response.status().as_u16())));}
        if streaming&&!response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v|v.to_str().ok()).is_some_and(|v|v.starts_with("text/event-stream")){
            return Err(RelayError::UpstreamFailed("Gemini upstream did not return SSE".into()));
        }
        response.extensions_mut().insert(bridge);
        Ok(response)
    }

    /// Responses native or explicit Chat-only channel. Do not retry potentially accepted requests.
    pub async fn open_responses_request(
        &self,
        model: &ModelConfig,
        body: &serde_json::Value,
        pool: &[LiveChannel],
    ) -> Result<reqwest::Response, RelayError> {
        if pool.is_empty() {
            let ch = self.catalog.find_channel(&model.channel_id)
                .ok_or_else(|| RelayError::ModelNotFound("Responses channel not configured".into()))?;
            let upstream_model = Self::resolve_upstream_model(ch, model);
            if !ch.enabled {
                return Err(RelayError::UpstreamFailed("Responses channel unavailable".into()));
            }
            if self.is_model_cooled(&ch.id, &upstream_model) {
                return Err(self.model_cooling_error(&ch.id, &upstream_model));
            }
            let key = std::env::var(&ch.api_key_env).ok().filter(|s| !s.trim().is_empty())
                .ok_or_else(|| RelayError::UpstreamFailed("Responses channel credential unavailable".into()))?;
            let mut payload = body.clone();
            payload["model"] = serde_json::json!(upstream_model);
            let mut response = self.send_responses_request((&ch.base_url,&key,&ch.provider),&ch.id,&payload).await?;
            response.extensions_mut().insert(RouteIdentity { provider: ch.provider.clone(), channel_id: ch.id.clone() });
            return Ok(response);
        }
        let mut cooled_err = None;
        let mut last_err = None;
        for ch in pool {
            let effective = apply_channel_mapping(ch, model);
            if self.is_model_cooled(&ch.id, &effective.upstream_model) {
                cooled_err.get_or_insert_with(|| self.model_cooling_error(&ch.id, &effective.upstream_model));
                continue;
            }
            if !self.try_consume_channel_quota(ch) { continue; }
            let mut payload = body.clone();
            payload["model"] = serde_json::json!(effective.upstream_model);
            match self.send_responses_request((&ch.base_url, ch.api_key.expose_secret(), &ch.provider), &ch.id, &payload).await {
                Ok(mut response) => {
                    response.extensions_mut().insert(RouteIdentity { provider: ch.provider.clone(), channel_id: ch.id.clone() });
                    return Ok(response);
                }
                Err(e) => {
                    // Only trip failover cooldown when there are sibling channels in the pool
                    // to route around, and never cool down a channel on client InvalidInput errors.
                    if pool.len() > 1
                        && matches!(e, RelayError::UpstreamFailed(_))
                        && !self.is_model_cooled(&ch.id, &effective.upstream_model)
                    {
                        let key = Self::model_cooldown_key(&ch.id, &effective.upstream_model);
                        self.trip_cooldown(&key, 30);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err
            .or(cooled_err)
            .unwrap_or_else(|| RelayError::UpstreamFailed("no live Responses channel".into())))
    }

    async fn send_responses_request(
        &self,
        route: (&str, &str, &str),
        channel_id: &str,
        payload: &serde_json::Value,
    ) -> Result<reqwest::Response, RelayError> {
        let (base_url,key,provider)=route;
        let mut chat_bridge=None;
        let mut anthropic_bridge=None;
        let model=payload["model"].as_str()
            .ok_or_else(||RelayError::InvalidInput("missing upstream model".into()))?;
        if provider=="gemini_native"{
            // Preserve one per-request namespace map across both conversions.
            let clean=crate::gemini_adapter::clean_model_id(model);
            let (anthropic,bridge)=relay_protocol::CodexAnthropicBridge::prepare(payload,&clean)?;
            let mut response=self.send_claude_gemini((base_url,key),&anthropic,(channel_id,model)).await?;
            response.extensions_mut().insert(bridge);
            return Ok(response);
        }
        let (path,body)=match provider {
            "openai_chat" | "gemini_openai" | "openrouter" => {
                // These upstreams expose /chat/completions only; bridge /responses -> /chat/completions
                // and attach CodexChatBridge so responses_json/responses_stream convert back to Responses shape.
                // Generic "openai_compat" tries native /responses first and auto-falls back on 404/405 below.
                let (body,bridge)=relay_protocol::CodexChatBridge::prepare(payload,model)?;
                chat_bridge=Some(bridge);
                ("chat/completions",body)
            }
            "anthropic_native" => {
                let (body,bridge)=relay_protocol::CodexAnthropicBridge::prepare(payload,model)?;
                anthropic_bridge=Some(bridge);
                ("messages",body)
            }
            _=>("responses",payload.clone()),
        };
        let url=format!("{}/{}",base_url.trim_end_matches('/'),path);
        let request=self.client.post(url);
        let request=if anthropic_bridge.is_some() {
            request.header("x-api-key",key).header("anthropic-version","2023-06-01")
        } else {request.bearer_auth(key)};
        let mut response=request.json(&body).send().await
            .map_err(|_| RelayError::UpstreamFailed("responses upstream connection failed".into()))?;
        // Auto-fallback: if a generic provider returned 404/405 on /responses, retry via CodexChatBridge -> /chat/completions.
        if path == "responses" && matches!(response.status().as_u16(), 404 | 405) {
            let (chat_body, bridge) = relay_protocol::CodexChatBridge::prepare(payload, model)?;
            let fallback_url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            response = self
                .client
                .post(fallback_url)
                .bearer_auth(key)
                .json(&chat_body)
                .send()
                .await
                .map_err(|_| RelayError::UpstreamFailed("responses chat-bridge fallback failed".into()))?;
            chat_bridge = Some(bridge);
        }
        if response.status().as_u16() == 429 {
            return Err(self.rate_limit_error((channel_id, model), response.headers(), 5));
        }
        if !response.status().is_success() {
            return Err(RelayError::UpstreamFailed(format!("responses upstream HTTP {}",response.status().as_u16())));
        }
        if payload["stream"]==true && !response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream")) {
            return Err(RelayError::UpstreamFailed("responses upstream did not return SSE".into()));
        }
        if let Some(bridge)=chat_bridge {response.extensions_mut().insert(bridge);}
        if let Some(bridge)=anthropic_bridge {response.extensions_mut().insert(bridge);}
        Ok(response)
    }

    /// Dispatch native Gemini TTS (`/v1/audio/speech`) across live Gemini channel pool.
    pub async fn call_speech_with_pool(
        &self,
        model: &ModelConfig,
        req: &AudioSpeechReq,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        let mut last_err = None;
        for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
            if self.is_cooled(&ch.id) {
                continue;
            }
            match gemini_adapter::generate_speech(&self.client, ch, &model.upstream_model, req).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    self.trip_cooldown(&ch.id, 45);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live gemini tts channel".into())))
    }

    /// Dispatch native Lyria music generation (`/v1/music/generations`), preferring Vertex AI when configured.
    pub async fn call_music_with_pool(
        &self,
        model: &ModelConfig,
        req: &MusicGenReq,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        if let Some(db_va) = db_vertex_auth(pool) {
            return gemini_adapter::vertex_generate_music(&self.client, &db_va, &model.upstream_model, req).await;
        }
        let vauth = global_vertex_auth();
        if vauth.is_configured() {
            return gemini_adapter::vertex_generate_music(&self.client, vauth, &model.upstream_model, req).await;
        }
        let mut last_err = None;
        for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
            if self.is_cooled(&ch.id) {
                continue;
            }
            match gemini_adapter::generate_music(&self.client, ch, &model.upstream_model, req).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    self.trip_cooldown(&ch.id, 45);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live gemini music channel".into())))
    }

    /// Start async Veo video generation (`/v1/videos/generations`), preferring Vertex AI when configured.
    pub async fn call_video_with_pool(
        &self,
        model: &ModelConfig,
        req: &VideoGenReq,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        if let Some(db_va) = db_vertex_auth(pool) {
            return gemini_adapter::vertex_start_video(&self.client, &db_va, &model.upstream_model, req).await;
        }
        let vauth = global_vertex_auth();
        if vauth.is_configured() {
            return gemini_adapter::vertex_start_video(&self.client, vauth, &model.upstream_model, req).await;
        }
        let mut last_err = None;
        for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
            if self.is_cooled(&ch.id) {
                continue;
            }
            match gemini_adapter::start_video_job(&self.client, ch, &model.upstream_model, req).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    self.trip_cooldown(&ch.id, 45);
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live gemini video channel".into())))
    }

    /// Poll async Veo operation status (supports both Vertex AI operations and AI Studio operations).
    pub async fn poll_video_with_pool(
        &self,
        operation: &str,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        if operation.contains("/locations/") {
            if let Some(db_va) = db_vertex_auth(pool) {
                return gemini_adapter::vertex_poll_video(&self.client, &db_va, operation).await;
            }
            let vauth = global_vertex_auth();
            if vauth.is_configured() {
                return gemini_adapter::vertex_poll_video(&self.client, vauth, operation).await;
            }
        }
        let mut last_err = None;
        for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
            if self.is_cooled(&ch.id) {
                continue;
            }
            match gemini_adapter::poll_video_job(&self.client, ch, operation).await {
                Ok(v) => return Ok(v),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live gemini channel for poll".into())))
    }

    /// Passthrough native Google Gemini REST calls (`/v1beta/models/{model}:{action}`) with pool rotation.
    pub async fn call_gemini_v1beta_with_pool(
        &self,
        model: &ModelConfig,
        action: &str,
        payload: &serde_json::Value,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        let mut last_err = None;
        for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
            if self.is_cooled(&ch.id) || !self.try_consume_channel_quota(ch) {
                continue;
            }
            let effective = apply_channel_mapping(ch, model);
            match gemini_adapter::passthrough_v1beta(&self.client, ch, &effective.upstream_model, action, payload).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    if e.to_string().contains("429") || e.to_string().contains("50") {
                        self.trip_cooldown(&ch.id, 45);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live gemini channel available".into())))
    }

    async fn send_gemini_decisions(
        &self,
        channel: (&str, &str, &str),
        upstream_model: &str,
        req: &GeminiDecisionsReq,
    ) -> Result<serde_json::Value, RelayError> {
        let (channel_id, base_url, api_key) = channel;
        let payload = req.to_upstream_payload(upstream_model)?;
        let url = gemini_adapter::decisions_url(base_url);
        let resp = self
            .client
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|_| {
                self.trip_cooldown(channel_id, 30);
                RelayError::UpstreamFailed(format!("upstream {channel_id} timeout"))
            })?;
        let status = resp.status();
        if status.is_success() {
            return resp
                .json::<serde_json::Value>()
                .await
                .map_err(|_| RelayError::UpstreamFailed("invalid gemini decisions json".into()));
        }
        let code = status.as_u16();
        if code == 429 {
            return Err(self.rate_limit_error(
                (channel_id, upstream_model),
                resp.headers(),
                DEFAULT_RATE_LIMIT_COOLDOWN_SECS,
            ));
        }
        if matches!(code, 401..=403) || status.is_server_error() {
            self.trip_cooldown(channel_id, 30);
        }
        Err(RelayError::UpstreamFailed(format!(
            "upstream {channel_id} HTTP {code}"
        )))
    }

    /// Passthrough native Google Gemini Decisions API (`POST /v1beta/decisions`) with pool rotation,
    /// free-alias channel pinning, and model-scoped HTTP 429 cooldown passthrough.
    pub async fn call_gemini_decisions_with_pool(
        &self,
        model: &ModelConfig,
        req: &GeminiDecisionsReq,
        pool: &[LiveChannel],
    ) -> Result<serde_json::Value, RelayError> {
        let mut last_err: Option<RelayError> = None;
        let mut cooled_err: Option<RelayError> = None;
        let pinned = model.id.starts_with("free:");
        let mut owner_present = false;
        for ch in pool.iter().filter(|c| gemini_adapter::is_gemini_channel(c)) {
            if pinned && ch.id != model.channel_id {
                continue;
            }
            owner_present |= ch.id == model.channel_id;
            let effective = apply_channel_mapping(ch, model);
            let upstream_model = gemini_adapter::clean_model_id(&effective.upstream_model);
            if self.is_model_cooled(&ch.id, &upstream_model) {
                cooled_err.get_or_insert_with(|| self.model_cooling_error(&ch.id, &upstream_model));
                continue;
            }
            if !self.try_consume_channel_quota(ch) {
                continue;
            }
            match self
                .send_gemini_decisions(
                    (&ch.id, &ch.base_url, ch.api_key.expose_secret()),
                    &upstream_model,
                    req,
                )
                .await
            {
                Ok(val) => return Ok(val),
                Err(e) => last_err = Some(e),
            }
        }
        if pinned && owner_present {
            return Err(last_err.or(cooled_err).unwrap_or_else(|| {
                RelayError::UpstreamFailed(
                    "free model channel cooling down or quota unavailable".into(),
                )
            }));
        }
        if let Some(ch) = self.catalog.find_channel(&model.channel_id)
            && gemini_adapter::is_gemini_endpoint(&ch.provider, &ch.base_url)
            && let Ok(key) = std::env::var(&ch.api_key_env)
            && !key.trim().is_empty()
        {
            let upstream_model = gemini_adapter::clean_model_id(&model.upstream_model);
            if self.is_model_cooled(&ch.id, &upstream_model) {
                return Err(last_err
                    .or(cooled_err)
                    .unwrap_or_else(|| self.model_cooling_error(&ch.id, &upstream_model)));
            }
            return self
                .send_gemini_decisions((&ch.id, &ch.base_url, key.trim()), &upstream_model, req)
                .await
                .map_err(|e| last_err.or(cooled_err).unwrap_or(e));
        }
        Err(last_err.or(cooled_err).unwrap_or_else(|| {
            RelayError::UpstreamFailed("no live gemini channel available".into())
        }))
    }

    /// Passthrough raw binary/multipart payload (e.g. Whisper audio/transcriptions, images/edits) across live pool.
    pub async fn forward_raw_bytes_with_pool(
        &self,
        path_suffix: &str,
        content_type: &str,
        raw_body: bytes::Bytes,
        pool: &[LiveChannel],
    ) -> Result<(u16, String, bytes::Bytes), RelayError> {
        let mut last_err = None;
        for ch in pool {
            if self.is_cooled(&ch.id) || !self.try_consume_channel_quota(ch) {
                continue;
            }
            let url = format!("{}/{}", ch.base_url.trim_end_matches('/'), path_suffix.trim_start_matches('/'));
            match self
                .client
                .post(&url)
                .header("content-type", content_type)
                .bearer_auth(ch.api_key.expose_secret())
                .body(raw_body.clone())
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let code = resp.status().as_u16();
                    let resp_ct = resp
                        .headers()
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("application/json")
                        .to_string();
                    let out = resp
                        .bytes()
                        .await
                        .map_err(|_| RelayError::UpstreamFailed("failed reading upstream bytes".into()))?;
                    return Ok((code, resp_ct, out));
                }
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    if code == 429 || code >= 500 {
                        self.trip_cooldown(&ch.id, 60);
                    }
                    last_err = Some(RelayError::UpstreamFailed(format!("upstream {} HTTP {code}", ch.id)));
                }
                Err(_) => {
                    self.trip_cooldown(&ch.id, 30);
                    last_err = Some(RelayError::UpstreamFailed(format!("upstream {} timeout", ch.id)));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| RelayError::UpstreamFailed("no live upstream channel".into())))
    }

    /// Measure upstream channel connectivity latency in milliseconds.
    pub async fn probe_url(&self, base_url: &str) -> Result<u64, RelayError> {
        let start = std::time::Instant::now();
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let _ = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| RelayError::UpstreamFailed(format!("probe failed: {e}")))?;
        Ok(start.elapsed().as_millis() as u64)
    }
}

#[cfg(test)]
mod cooldown_tests {
    use super::*;

    #[test]
    fn later_failures_cannot_shorten_provider_backoff() {
        let router = UpstreamRouter::new(ModelsCatalog { channels: vec![], models: vec![] }).unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, reqwest::header::HeaderValue::from_static("120"));
        let error = router.rate_limit_error(("fixture", "model-a"), &headers, DEFAULT_RATE_LIMIT_COOLDOWN_SECS);
        assert_eq!(error.http_status(), 429);
        assert_eq!(error.code(), "upstream_rate_limited");
        assert!(matches!(error, RelayError::UpstreamBackoff { retry_after_secs: 119..=120, .. }));
        let key = UpstreamRouter::model_cooldown_key("fixture", "model-a");
        router.trip_cooldown(&key, 10);
        assert!((119..=120).contains(&router.cooldown_remaining(&key)));
        assert!(router.is_model_cooled("fixture", "model-a"));
    }

    #[test]
    fn model_scoped_429_does_not_block_sibling_model_on_same_channel() {
        let router = UpstreamRouter::new(ModelsCatalog { channels: vec![], models: vec![] }).unwrap();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, reqwest::header::HeaderValue::from_static("5"));
        let error = router.rate_limit_error(
            ("gemini-aistudio-free", "gemini-3.5-flash-lite"),
            &headers,
            DEFAULT_RATE_LIMIT_COOLDOWN_SECS,
        );
        assert!(matches!(error, RelayError::UpstreamBackoff { retry_after_secs: 4..=5, .. }));
        assert!(router.is_model_cooled("gemini-aistudio-free", "gemini-3.5-flash-lite"));
        assert!(!router.is_model_cooled("gemini-aistudio-free", "gemini-3.1-flash-lite"));
        assert!(!router.is_cooled("gemini-aistudio-free"));
        let cooling = router.model_cooling_error("gemini-aistudio-free", "gemini-3.5-flash-lite");
        assert_eq!(cooling.http_status(), 429);
        assert!(matches!(cooling, RelayError::UpstreamBackoff { retry_after_secs: 4..=5, .. }));

        // Channel-wide faults (e.g. 5xx / auth / timeout) still cool all models with HTTP 502.
        router.trip_cooldown("gemini-aistudio-free", 30);
        assert!(router.is_model_cooled("gemini-aistudio-free", "gemini-3.1-flash-lite"));
        let sibling_err = router.model_cooling_error("gemini-aistudio-free", "gemini-3.1-flash-lite");
        assert_eq!(sibling_err.http_status(), 502);
        assert!(matches!(sibling_err, RelayError::UpstreamFailed(_)));
    }

    #[test]
    fn retry_after_parsing_respects_short_delays_and_clamps_bounds() {
        let empty = reqwest::header::HeaderMap::new();
        assert_eq!(
            UpstreamRouter::parse_retry_after_secs(&empty, DEFAULT_RATE_LIMIT_COOLDOWN_SECS),
            DEFAULT_RATE_LIMIT_COOLDOWN_SECS
        );

        let mut short = reqwest::header::HeaderMap::new();
        short.insert(reqwest::header::RETRY_AFTER, reqwest::header::HeaderValue::from_static(" 7 "));
        assert_eq!(UpstreamRouter::parse_retry_after_secs(&short, DEFAULT_RATE_LIMIT_COOLDOWN_SECS), 7);

        let mut zero = reqwest::header::HeaderMap::new();
        zero.insert(reqwest::header::RETRY_AFTER, reqwest::header::HeaderValue::from_static("0"));
        assert_eq!(UpstreamRouter::parse_retry_after_secs(&zero, DEFAULT_RATE_LIMIT_COOLDOWN_SECS), 1);

        let mut huge = reqwest::header::HeaderMap::new();
        huge.insert(reqwest::header::RETRY_AFTER, reqwest::header::HeaderValue::from_static("999999"));
        assert_eq!(
            UpstreamRouter::parse_retry_after_secs(&huge, DEFAULT_RATE_LIMIT_COOLDOWN_SECS),
            MAX_RATE_LIMIT_COOLDOWN_SECS
        );

        let mut invalid = reqwest::header::HeaderMap::new();
        invalid.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("Wed, 21 Oct 2026 07:28:00 GMT"),
        );
        assert_eq!(
            UpstreamRouter::parse_retry_after_secs(&invalid, DEFAULT_RATE_LIMIT_COOLDOWN_SECS),
            DEFAULT_RATE_LIMIT_COOLDOWN_SECS
        );
    }
}
