use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::config::BillingMode;
use crate::error::RelayError;

/// Validated client IP newtype (zero-trust boundary).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientIp(String);

impl ClientIp {
    pub fn parse(raw: &str) -> Result<Self, RelayError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(RelayError::InvalidInput("invalid client ip length".into()));
        }
        let ok = trimmed
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '.' || c == ':');
        if !ok {
            return Err(RelayError::InvalidInput("invalid client ip chars".into()));
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Strongly-typed image URL part for OpenAI-compatible multimodal chat (1 field, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageUrlPart {
    pub url: String,
}

/// Strongly-typed multimodal content part (text or image_url).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrlPart },
}

/// Strongly-typed chat message content supporting plain text or multimodal vision parts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChatContent {
    Text(String),
    Parts(Vec<ContentPart>),
    #[default]
    Null,
}

impl ChatContent {
    pub fn validate(&self) -> Result<(), RelayError> {
        match self {
            Self::Null => Ok(()),
            Self::Text(s) => {
                if s.len() > 200_000 {
                    return Err(RelayError::InvalidInput("message text exceeds limit".into()));
                }
                Ok(())
            }
            Self::Parts(parts) => {
                if parts.is_empty() || parts.len() > 12 {
                    return Err(RelayError::InvalidInput("message parts must be 1..12 items".into()));
                }
                let mut img_count = 0usize;
                for part in parts {
                    match part {
                        ContentPart::Text { text } if text.len() > 200_000 => {
                            return Err(RelayError::InvalidInput("text part exceeds limit".into()));
                        }
                        ContentPart::ImageUrl { image_url } => {
                            img_count += 1;
                            if img_count > 4 {
                                return Err(RelayError::InvalidInput("at most 4 images per message".into()));
                            }
                            let u = image_url.url.trim();
                            let valid_scheme = u.starts_with("https://")
                                || u.starts_with("data:image/png;base64,")
                                || u.starts_with("data:image/jpeg;base64,")
                                || u.starts_with("data:image/jpg;base64,")
                                || u.starts_with("data:image/webp;base64,")
                                || u.starts_with("data:image/gif;base64,");
                            if !valid_scheme || u.len() > 8_000_000 {
                                return Err(RelayError::InvalidInput(
                                    "image_url must be https:// or base64 data:image/* under 6MB".into(),
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
        }
    }

    pub fn char_len(&self) -> usize {
        match self {
            Self::Null => 0,
            Self::Text(s) => s.len(),
            Self::Parts(parts) => parts
                .iter()
                .map(|p| match p {
                    ContentPart::Text { text } => text.len(),
                    ContentPart::ImageUrl { .. } => 1024,
                })
                .sum(),
        }
    }

    pub fn has_images(&self) -> bool {
        matches!(self, Self::Parts(parts) if parts.iter().any(|p| matches!(p, ContentPart::ImageUrl { .. })))
    }
}

impl From<String> for ChatContent {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for ChatContent {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

/// OpenAI Chat Completions tool type.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatToolKind {
    Function,
}

/// OpenAI Chat Completions function definition.
/// rule-of-4 exception: external JSON Schema is a variable-shaped protocol contract.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatToolFunction {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: serde_json::Value,
}

/// OpenAI Chat Completions tool definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatTool {
    #[serde(rename = "type")]
    pub kind: ChatToolKind,
    pub function: ChatToolFunction,
}

/// OpenAI Chat Completions tool-call function payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatToolCallFunction {
    pub name: String,
    pub arguments: String,
}

/// OpenAI Chat Completions tool call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: ChatToolKind,
    pub function: ChatToolCallFunction,
}

/// OpenAI Chat Completions tool-choice mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatToolChoiceMode {
    Auto,
    None,
    Required,
}

/// OpenAI Chat Completions named tool choice.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatToolChoiceName {
    pub name: String,
}

/// OpenAI Chat Completions named tool choice envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatToolChoiceFunction {
    #[serde(rename = "type")]
    pub kind: ChatToolKind,
    pub function: ChatToolChoiceName,
}

/// OpenAI Chat Completions tool choice.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ChatToolChoice {
    Mode(ChatToolChoiceMode),
    Function(ChatToolChoiceFunction),
}

/// Cross-provider reasoning effort hint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// Strictly typed chat message.
/// rule-of-4 exception: the OpenAI wire DTO mirrors role/content/name/tool_call_id/tool_calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default)]
    pub content: ChatContent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ChatToolCall>,
}

/// Supported OpenAI streaming options. Usage is always requested internally for billing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatStreamOptions {
    pub include_usage: bool,
}

/// Structured output contract at the OpenAI-compatible wire boundary.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChatResponseFormat {
    JsonSchema { json_schema: ChatJsonSchema },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatJsonSchema {
    pub name: String,
    pub schema: serde_json::Value,
    pub strict: bool,
}

impl ChatJsonSchema {
    fn validate(&self) -> Result<(), RelayError> {
        validate_tool_name(&self.name)?;
        if !self.schema.is_object() {
            return Err(RelayError::InvalidInput("response schema must be a JSON object".into()));
        }
        let size = serde_json::to_vec(&self.schema)
            .map_err(|_| RelayError::InvalidInput("response schema serialization failed".into()))?.len();
        if size > 64 * 1024 {
            return Err(RelayError::InvalidInput("response schema exceeds 64 KiB".into()));
        }
        Ok(())
    }
}

/// Strictly typed OpenAI Chat Completions request.
/// rule-of-4 exception: this external wire DTO mirrors the versioned OpenAI request contract.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatReq {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ChatTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ChatToolChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<ChatStreamOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ChatResponseFormat>,
}

impl ChatReq {
    pub fn validate(&self) -> Result<(), RelayError> {
        if self.model.trim().is_empty() || self.model.len() > 128 {
            return Err(RelayError::InvalidInput("model id must be 1..128 chars".into()));
        }
        if self.messages.is_empty() || self.messages.len() > 256 {
            return Err(RelayError::InvalidInput("messages must be 1..256 items".into()));
        }
        for message in &self.messages {
            let valid_role = matches!(message.role.as_str(), "system" | "user" | "assistant" | "tool");
            if !valid_role {
                return Err(RelayError::InvalidInput(format!("unsupported role: {}", message.role)));
            }
            if message.role == "tool" && message.tool_call_id.as_deref().is_none_or(str::is_empty) {
                return Err(RelayError::InvalidInput("tool message requires tool_call_id".into()));
            }
            if message.role != "tool" && message.tool_call_id.is_some() {
                return Err(RelayError::InvalidInput("tool_call_id is only valid for tool messages".into()));
            }
            if message.role != "assistant" && !message.tool_calls.is_empty() {
                return Err(RelayError::InvalidInput("tool_calls are only valid for assistant messages".into()));
            }
            if matches!(message.content, ChatContent::Null)
                && (message.role != "assistant" || message.tool_calls.is_empty())
            {
                return Err(RelayError::InvalidInput("null content requires assistant tool_calls".into()));
            }
            message.content.validate()?;
            for call in &message.tool_calls {
                call.validate()?;
            }
        }
        if self.tools.len() > 128 {
            return Err(RelayError::InvalidInput("tools must contain at most 128 items".into()));
        }
        let mut description_bytes = 0usize;
        for tool in &self.tools {
            validate_tool_name(&tool.function.name)?;
            if !tool.function.parameters.is_object() {
                return Err(RelayError::InvalidInput("tool parameters must be a JSON Schema object".into()));
            }
            if let Some(description) = &tool.function.description {
                // Claude Code and MCP can supply long UTF-8 tool manuals.
                // Bound both individual and aggregate sizes instead of truncating instructions.
                if description.len() > 64 * 1024 {
                    return Err(RelayError::InvalidInput("tool description exceeds 64 KiB".into()));
                }
                description_bytes = description_bytes.saturating_add(description.len());
                if description_bytes > 512 * 1024 {
                    return Err(RelayError::InvalidInput("total tool descriptions exceed 512 KiB".into()));
                }
            }
        }
        if let Some(ChatToolChoice::Function(choice)) = &self.tool_choice {
            validate_tool_name(&choice.function.name)?;
            if !self.tools.iter().any(|tool| tool.function.name == choice.function.name) {
                return Err(RelayError::InvalidInput("tool_choice references an undeclared tool".into()));
            }
        }
        if self.temperature.is_some_and(|v| !v.is_finite() || !(0.0..=2.0).contains(&v)) {
            return Err(RelayError::InvalidInput("temperature must be between 0 and 2".into()));
        }
        if self.top_p.is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v)) {
            return Err(RelayError::InvalidInput("top_p must be between 0 and 1".into()));
        }
        if self.top_k.is_some_and(|v| v == 0 || v > 1000) {
            return Err(RelayError::InvalidInput("top_k must be between 1 and 1000".into()));
        }
        if self.stop.len() > 4 || self.stop.iter().any(|v| v.is_empty() || v.len() > 256) {
            return Err(RelayError::InvalidInput("stop must contain at most 4 strings of 1..256 chars".into()));
        }
        if let Some(ChatResponseFormat::JsonSchema { json_schema }) = &self.response_format {
            json_schema.validate()?;
        }
        if self.stream_options.is_some() && !self.stream {
            return Err(RelayError::InvalidInput("stream_options requires stream=true".into()));
        }
        if self.max_tokens.is_some_and(|v| v == 0 || v > 1_000_000) {
            return Err(RelayError::InvalidInput("max_tokens must be between 1 and 1000000".into()));
        }
        Ok(())
    }

    pub fn estimate_prompt_tokens(&self) -> u64 {
        let message_chars: usize = self.messages.iter().map(|m| {
            m.content.char_len() + m.tool_calls.iter().map(|call| {
                call.id.len() + call.function.name.len() + call.function.arguments.len()
            }).sum::<usize>() + m.tool_call_id.as_deref().unwrap_or("").len()
        }).sum();
        let tool_chars: usize = self.tools.iter().map(|tool| {
            serde_json::to_string(&tool.function.parameters).map_or(0, |schema| schema.len())
                + tool.function.name.len()
                + tool.function.description.as_deref().unwrap_or("").len()
        }).sum();
        let schema_chars = self.response_format.as_ref()
            .and_then(|format| serde_json::to_vec(format).ok())
            .map_or(0, |encoded| encoded.len());
        (((message_chars + tool_chars + schema_chars) / 3).max(8)) as u64
    }
}

impl ChatToolCall {
    /// Validate both client history and upstream output before billing or forwarding.
    pub fn validate(&self) -> Result<(), RelayError> {
        validate_tool_name(&self.function.name)?;
        if self.id.trim().is_empty() || self.id.len() > 128 {
            return Err(RelayError::InvalidInput("tool call id must be 1..128 chars".into()));
        }
        if self.function.arguments.len() > 128_000 {
            return Err(RelayError::InvalidInput("tool call arguments exceed 128KB".into()));
        }
        let args: serde_json::Value = serde_json::from_str(&self.function.arguments)
            .map_err(|_| RelayError::InvalidInput("tool call arguments must be valid JSON".into()))?;
        if !args.is_object() {
            return Err(RelayError::InvalidInput("tool call arguments must be a JSON object".into()));
        }
        Ok(())
    }
}

fn validate_tool_name(name: &str) -> Result<(), RelayError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if valid {
        Ok(())
    } else {
        Err(RelayError::InvalidInput("tool name must match [A-Za-z0-9_-]{1,64}".into()))
    }
}

/// Sub-key issuance request (<= 4 top-level fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyIssueReq {
    pub name: String,
    pub quota_limit: u64,
    pub rpm_limit: u32,
    #[serde(default)]
    pub scope: KeyScope,
}

/// Optional key restrictions (<= 4 fields, Rule of 4).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyScope {
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub allowed_ips: String,
    #[serde(default)]
    pub expired_unix: i64,
    #[serde(default)]
    pub group_name: String,
}

/// Strictly typed OpenAI `/v1/embeddings` request (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingReq {
    pub model: String,
    pub input: Vec<String>,
    #[serde(default)]
    pub encoding_format: Option<String>,
}

/// Strictly typed OpenAI `/v1/images/generations` request (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageGenReq {
    pub model: String,
    pub prompt: String,
    #[serde(default)]
    pub size: Option<String>,
    #[serde(default)]
    pub n: Option<u8>,
}

/// Strictly typed `/v1/rerank` request (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RerankReq {
    pub model: String,
    pub query: String,
    pub documents: Vec<String>,
    #[serde(default)]
    pub top_n: Option<u32>,
}

/// Admin dynamic channel upsert payload (<= 4 composed fields, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelUpsertReq {
    pub id: String,
    pub provider: String,
    pub endpoint: ChannelEndpoint,
    pub routing: ChannelRouting,
}

/// Optional channel-level model redirection map and daily call cap (2 fields, Rule of 4).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelPolicy {
    #[serde(default)]
    pub model_mapping: HashMap<String, String>,
    #[serde(default)]
    pub daily_limit: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelEndpoint {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub policy: ChannelPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelRouting {
    pub models: Vec<String>,
    pub priority: i32,
    pub weight: u32,
    pub enabled: bool,
}

/// Model pricing rate numbers (4 fields, Rule of 4).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRateSpec {
    #[serde(default)]
    pub input_per_m: u64,
    #[serde(default)]
    pub output_per_m: u64,
    #[serde(default)]
    pub unit_credits: u64,
    #[serde(default)]
    pub allow_free: bool,
}

/// Live admin pricing override applied immediately without restart (3 fields, Rule of 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPricingOverride {
    pub model_id: String,
    #[serde(default)]
    pub billing_mode: BillingMode,
    pub rates: ModelRateSpec,
}

impl ModelPricingOverride {
    /// Detect potential cost-inversion or misconfigured zero-price anomalies.
    pub fn anomaly_warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        let id = self.model_id.to_ascii_lowercase();
        if !self.rates.allow_free {
            match self.billing_mode {
                BillingMode::Token if self.rates.input_per_m == 0 && self.rates.output_per_m == 0 => {
                    warnings.push("付费按 Token 模型输入与输出费率均为 0，存在成本倒挂风险".into());
                }
                BillingMode::PerCall if self.rates.unit_credits == 0 => {
                    warnings.push("付费按次模型 unit_credits 为 0，将回退最低 1 积分".into());
                }
                BillingMode::PerSecond if self.rates.unit_credits < 15 && id.starts_with("veo-") => {
                    warnings.push("Veo 按秒单价低于 15 积分/秒，可能低于 Vertex 上游成本".into());
                }
                _ => {}
            }
        }
        warnings
    }
}

/// Unified async multimodal task identity & routing metadata (4 fields, Rule of 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsyncTaskMeta {
    pub username: String,
    pub task_type: String,
    pub model: String,
    pub provider_op: String,
}

/// Unified async multimodal task execution outcome & timestamps (4 fields, Rule of 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsyncTaskResult {
    pub credits_charged: u64,
    pub result_json: String,
    pub created_unix: i64,
    pub updated_unix: i64,
}

/// Unified async multimodal task record stored in `relay_async_tasks` (4 fields, Rule of 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsyncTaskRecord {
    pub id: String,
    pub status: String,
    pub meta: AsyncTaskMeta,
    pub result: AsyncTaskResult,
}

/// Explicit, ordered opt-in list for free-model failover. Empty disables it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyFallbackReq {
    pub models: Vec<String>,
}

impl KeyFallbackReq {
    pub fn validate(&self) -> Result<(), RelayError> {
        if self.models.len() > 3 {
            return Err(RelayError::InvalidInput("at most three fallback models".into()));
        }
        let mut seen = std::collections::HashSet::new();
        for model in &self.models {
            if !model.starts_with("free:") || model.len() <= 5 || model.len() > 128
                || model.contains(',') || model.chars().any(char::is_whitespace)
                || !seen.insert(model) {
                return Err(RelayError::InvalidInput("fallback models must be distinct free model IDs".into()));
            }
        }
        Ok(())
    }
}

/// User / Admin API key update payload (4 fields, Rule of 4, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyUpdateReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub quota_limit: Option<u64>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub scope: Option<KeyScope>,
}

/// Admin channel quick enable/disable payload (1 field, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelToggleReq {
    pub enabled: bool,
}

/// Admin system option key/value update payload (2 fields, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionUpdateReq {
    pub key: String,
    pub value: String,
}

/// Admin redemption code list item (4 fields, Rule of 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedemptionRecord {
    pub code: String,
    pub credits: u64,
    pub wallet_type: String,
    pub used_by: String,
}

/// Per-model aggregated usage breakdown for analytics charts (4 fields, Rule of 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUsageBreakdown {
    pub model: String,
    pub requests: u64,
    pub tokens: u64,
    pub credits: u64,
}

/// Admin batch redemption code creation (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedemptionCreateReq {
    pub count: u32,
    pub credits: u64,
    pub wallet_type: String, // "paid" | "bonus"
    pub prefix: String,
}

/// User redeem code request (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedeemCodeReq {
    pub code: String,
}

impl KeyIssueReq {
    pub fn validate(&self) -> Result<(), RelayError> {
        let n = self.name.trim();
        if n.is_empty() || n.len() > 48 {
            return Err(RelayError::InvalidInput("key name must be 1..48 chars".into()));
        }
        if self.rpm_limit == 0 || self.rpm_limit > 6000 {
            return Err(RelayError::InvalidInput("rpm_limit must be 1..6000".into()));
        }
        Ok(())
    }
}

/// Token usage for exact billing settlement (<= 4 fields).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Model pricing rate in credits per 1M tokens (<= 4 fields).
#[derive(Debug, Clone, Copy)]
pub struct PricingRate {
    pub input_per_m: u64,
    pub output_per_m: u64,
    pub allow_free: bool,
}

impl PricingRate {
    /// Deterministic integer ceiling cost calculation (no float drift, zero-cost leak prevention).
    pub fn calculate_credits(&self, usage: TokenUsage) -> u64 {
        if self.allow_free && self.input_per_m == 0 && self.output_per_m == 0 {
            return 0;
        }
        let in_num = usage.prompt_tokens.saturating_mul(self.input_per_m);
        let out_num = usage.completion_tokens.saturating_mul(self.output_per_m);
        let total = in_num.saturating_add(out_num);
        if total == 0 {
            return 0;
        }
        total.div_ceil(1_000_000).max(1)
    }
}

/// RBAC role tier: Guest (unauthenticated), User (standard), Vip (discounted/priority), Admin (full control).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Guest,
    User,
    Vip,
    Admin,
}

impl UserRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::User => "user",
            Self::Vip => "vip",
            Self::Admin => "admin",
        }
    }

    pub fn parse_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "admin" => Self::Admin,
            "vip" => Self::Vip,
            "guest" => Self::Guest,
            _ => Self::User,
        }
    }

    pub fn default_max_keys(self) -> u32 {
        match self {
            Self::Guest => 0,
            Self::User => 5,
            Self::Vip => 20,
            Self::Admin => 100,
        }
    }

    pub fn default_discount_pct(self) -> u32 {
        match self {
            Self::Vip => 15,
            Self::Admin => 50,
            _ => 0,
        }
    }

    pub fn permissions(self) -> &'static [&'static str] {
        match self {
            Self::Guest => &["models:read", "docs:read"],
            Self::User => &["models:read", "keys:own", "chat:standard", "wallet:own", "logs:own"],
            Self::Vip => &[
                "models:read",
                "keys:vip",
                "chat:priority",
                "billing:vip_discount",
                "wallet:own",
                "logs:own",
            ],
            Self::Admin => &[
                "models:read",
                "keys:all",
                "chat:priority",
                "billing:admin",
                "channels:manage",
                "users:rbac",
                "risk:manage",
                "logs:all",
            ],
        }
    }
}

/// Resolved RBAC policy for a user (<= 4 fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRolePolicy {
    pub role: UserRole,
    pub max_keys: u32,
    pub discount_pct: u32,
    pub banned: bool,
}

impl UserRolePolicy {
    /// Apply integer VIP discount (0..=80%), preserving minimum 1 credit on paid models.
    pub fn apply_discount(&self, raw_credits: u64) -> u64 {
        if raw_credits == 0 || self.discount_pct == 0 {
            return raw_credits;
        }
        let pct = u64::from(self.discount_pct.min(80));
        let discounted = raw_credits.saturating_mul(100 - pct).div_ceil(100);
        discounted.max(1)
    }
}

/// Admin RBAC role update request (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminRoleUpdateReq {
    pub username: String,
    pub role: UserRole,
    #[serde(default)]
    pub discount_pct: Option<u32>,
    #[serde(default)]
    pub banned: Option<bool>,
}

/// Admin user summary row (<= 4 fields).
#[derive(Debug, Clone, Serialize)]
pub struct AdminUserSummary {
    pub username: String,
    pub policy: UserRolePolicy,
    pub paid_credits: i64,
    pub bonus_credits: i64,
}

/// Usage log row for dashboard & audit (<= 4 fields).
#[derive(Debug, Clone, Serialize)]
pub struct UsageLogItem {
    pub model: String,
    pub tokens: u64,
    pub credits: u64,
    pub created_at: i64,
}

/// New-user trial pass card (<= 4 fields; replaces free bonus points).
#[derive(Debug, Clone, Serialize)]
pub struct TrialCardItem {
    pub id: String,
    pub title: String,
    pub spec: String,
    pub expires_unix: i64, // 0 = not activated yet
}

/// Portal login/register proxy payload (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortalAuthReq {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub email: Option<String>,
}

/// Trial card activation payload (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivateTrialReq {
    pub card_id: String,
}

/// Batch pre-funded resell API key minting request (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResellKeyBatchReq {
    pub count: u32,
    pub quota_credits: u64,
    pub batch_name: String,
    #[serde(default)]
    pub expires_days: u32,
}

/// Upstream channel live probe & balance result (<= 4 fields).
#[derive(Debug, Clone, Serialize)]
pub struct ChannelProbeResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub models_count: usize,
    pub balance_text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_trust_rejects_unknown_fields_and_bad_roles() {
        let bad_json = r#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hi"}],"evil_inject":1}"#;
        assert!(serde_json::from_str::<ChatReq>(bad_json).is_err());

        let bad_role = ChatReq {
            model: "gemini-2.5-flash".into(),
            messages: vec![ChatMessage {
                role: "admin".into(),
                content: "hi".into(),
                name: None,
                tool_call_id: None,
                tool_calls: Vec::new(),
            }],
            ..ChatReq::default()
        };
        assert!(bad_role.validate().is_err());
    }

    #[test]
    fn claude_code_long_tool_descriptions_are_bounded() {
        let mut req: ChatReq = serde_json::from_value(serde_json::json!({
            "model":"m","messages":[{"role":"user","content":"hi"}],
            "tools":[{"type":"function","function":{"name":"Read","description":"a".repeat(16_000),"parameters":{"type":"object"}}}]
        })).unwrap();
        assert!(req.validate().is_ok());
        req.tools[0].function.description = Some("a".repeat(64 * 1024));
        assert!(req.validate().is_ok());
        req.tools[0].function.description = Some("a".repeat(64 * 1024 + 1));
        assert!(req.validate().is_err());
        req.tools[0].function.description = Some("a".repeat(64 * 1024));
        req.tools = vec![req.tools[0].clone(); 8];
        assert!(req.validate().is_ok());
        req.tools.push(req.tools[0].clone());
        assert!(req.validate().is_err());
    }

    #[test]
    fn openai_tool_history_accepts_null_and_counts_arguments() {
        let req: ChatReq = serde_json::from_value(serde_json::json!({
            "model":"m","stream":true,"stream_options":{"include_usage":true},
            "reasoning_effort":"high",
            "messages":[{"role":"assistant","content":null,"tool_calls":[{
                "id":"call_1","type":"function","function":{"name":"read","arguments":serde_json::json!({"path":"x".repeat(600)}).to_string()}
            }]},{"role":"tool","tool_call_id":"call_1","content":"ok"}]
        })).unwrap();
        assert!(req.validate().is_ok());
        assert!(req.estimate_prompt_tokens() > 200);
        assert!(serde_json::to_value(&req).unwrap()["messages"][0]["content"].is_null());
        let bad: ChatReq = serde_json::from_str(r#"{"model":"m","messages":[{"role":"user","content":null}]}"#).unwrap();
        assert!(bad.validate().is_err());
        let invalid = r#"{"model":"m","messages":[{"role":"user","content":"ok"}],"stream_options":{"include_usage":true,"unknown":1}}"#;
        assert!(serde_json::from_str::<ChatReq>(invalid).is_err());
    }

    #[test]
    fn pricing_rounds_up_to_prevent_zero_credit_leak() {
        let rate = PricingRate { input_per_m: 10, output_per_m: 40, allow_free: false };
        let cost = rate.calculate_credits(TokenUsage { prompt_tokens: 100, completion_tokens: 50 });
        assert_eq!(cost, 1);

        let free = PricingRate { input_per_m: 0, output_per_m: 0, allow_free: true };
        assert_eq!(free.calculate_credits(TokenUsage { prompt_tokens: 5000, completion_tokens: 2000 }), 0);
    }

    #[test]
    fn rbac_vip_discount_and_deny_unknown_fields() {
        let vip = UserRolePolicy { role: UserRole::Vip, max_keys: 20, discount_pct: 15, banned: false };
        assert_eq!(vip.apply_discount(100), 85);
        assert_eq!(vip.apply_discount(1), 1);
        assert_eq!(vip.apply_discount(0), 0);

        let bad_rbac = r#"{"username":"alice","role":"vip","hack":true}"#;
        assert!(serde_json::from_str::<AdminRoleUpdateReq>(bad_rbac).is_err());
    }
}
