//! External model API protocol DTOs and explicit protocol conversions.
//!
//! Keep provider wire contracts here; business, billing, and risk logic stay in relay-core.

mod anthropic;

pub use anthropic::AnthropicMsgReq;

mod anthropic_stream;
pub use anthropic_stream::{AnthropicEvent, AnthropicStream};

pub mod cc_switch;

mod cc_switch_late_arguments;
pub use cc_switch_late_arguments::ResponseToolRepair;

mod cc_switch_vendor;
pub use cc_switch_vendor::{CodexChatBridge, CodexChatStream};

pub use cc_switch_vendor::{CodexAnthropicBridge, CodexAnthropicStream};

pub use cc_switch_vendor::{ClaudeResponsesBridge, ClaudeResponsesStream};

pub use cc_switch_vendor::ClaudeGeminiBridge;

pub use cc_switch_vendor::{
    GeminiSignatureStore, ReplayPrincipal, ReplayRoute, ReplayScope, SignatureLimits,
};

pub use cc_switch_vendor::GeminiChatShape;

pub use cc_switch_vendor::{GeminiChatRepair, GeminiChatReplay};

mod gemini_decisions;
pub use gemini_decisions::{DecisionQuestion, DecisionQuestionKind, GeminiDecisionsReq};
