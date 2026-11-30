// CC Switch e716d8d831e4abe776574b09ad1fe927aa62c2d3; MIT, Copyright (c) 2025 Jason Young.
// See third_party/cc-switch/LICENSE. Adapted for Relay; no desktop runtime.
//! Pinned CC Switch conversion core. Upstream modules are isolated here.
#![allow(dead_code)]
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CodexChatReasoningConfig {
    #[serde(rename = "supportsThinking", skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(rename = "supportsEffort", skip_serializing_if = "Option::is_none")]
    pub supports_effort: Option<bool>,
    #[serde(rename = "thinkingParam", skip_serializing_if = "Option::is_none")]
    pub thinking_param: Option<String>,
    #[serde(rename = "effortParam", skip_serializing_if = "Option::is_none")]
    pub effort_param: Option<String>,
    #[serde(rename = "effortValueMode", skip_serializing_if = "Option::is_none")]
    pub effort_value_mode: Option<String>,
    /// 声明性字段：标注上游 reasoning 的回传位置（reasoning_content / reasoning /
    /// reasoning_details / think_tags）。当前响应侧 `extract_reasoning_field_text`
    /// 靠穷举字段提取、并不读取本字段；保留作文档说明与未来按格式分发（如 think_tags）的预留。
    #[serde(rename = "outputFormat", skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// 运行时字段（不持久化、不进 meta）：当前请求模型在平台侧声明的合法 effort
    /// 档位，由 resolve 按请求模型从供应商 `settings_config.modelCatalog` 的
    /// `reasoningLevels`（逐模型声明，见 #6228）查表填充。仅 "zen" 值映射消费：
    /// Some → 钳到合法档；None → 不发 effort 字段（模型未收录或为 toggle 型）。
    #[serde(skip)]
    pub effort_levels: Option<Vec<String>>,
}

mod codex_chat_common;
mod codex_chat_tool_history;
mod codex_compaction;
mod codex_responses_sse;
mod inline_think;
mod json_canonical;
mod sse;
mod streaming_codex_anthropic;
mod streaming_codex_chat;
mod thinking_optimizer;
mod tool_media;
mod transform;
mod transform_codex_anthropic;
mod transform_codex_chat;
mod transform_responses;

mod error {
    #[derive(Debug)]
    pub enum ProxyError {
        TransformError(String),
        InvalidRequest(String),
    }
    impl std::fmt::Display for ProxyError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::TransformError(msg) | Self::InvalidRequest(msg) => f.write_str(msg),
            }
        }
    }
    impl std::error::Error for ProxyError {}
}
mod relay_bridge;
pub use relay_bridge::{CodexChatBridge, CodexChatStream};

mod reasoning_bridge;
mod streaming_responses;

mod relay_anthropic_bridge;
pub use relay_anthropic_bridge::{CodexAnthropicBridge, CodexAnthropicStream};

mod relay_claude_responses;
pub use relay_claude_responses::{ClaudeResponsesBridge, ClaudeResponsesStream};

mod gemini_schema;
mod gemini_shadow;
mod streaming_gemini;
mod transform_gemini;

mod relay_claude_gemini;
pub use relay_claude_gemini::ClaudeGeminiBridge;

mod relay_signature_store;
pub use relay_signature_store::{
    GeminiSignatureStore, ReplayPrincipal, ReplayRoute, ReplayScope, SignatureLimits,
};

mod relay_chat_shape;
pub use relay_chat_shape::GeminiChatShape;

mod relay_chat_repair;
pub use relay_chat_repair::{GeminiChatRepair, GeminiChatReplay};
