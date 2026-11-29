//! External model API protocol DTOs and explicit protocol conversions.
//!
//! Keep provider wire contracts here; business, billing, and risk logic stay in relay-core.

mod anthropic;

pub use anthropic::AnthropicMsgReq;
