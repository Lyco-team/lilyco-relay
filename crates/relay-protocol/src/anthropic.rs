use relay_core::{
    ChatContent, ChatMessage, ChatReq, ChatTool, ChatToolCall, ChatToolCallFunction,
    ChatToolChoice, ChatToolChoiceFunction, ChatToolChoiceMode, ChatToolChoiceName,
    ChatToolFunction, ChatToolKind, ContentPart, ImageUrlPart, ReasoningEffort, RelayError,
};
use relay_core::types::{ChatJsonSchema, ChatResponseFormat};
use serde::Deserialize;
use serde_json::Value;

/// Anthropic Messages API request DTO.
/// rule-of-4 exception: this mirrors the versioned external Anthropic request contract.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicMsgReq {
    pub model: String,
    pub messages: Vec<AnthropicMessage>,
    pub max_tokens: u32,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub system: Option<AnthropicSystemPrompt>,
    #[serde(default)]
    pub tools: Vec<AnthropicTool>,
    #[serde(default)]
    pub tool_choice: Option<AnthropicToolChoice>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    #[serde(default)]
    pub top_k: Option<u32>,
    #[serde(default)]
    pub stop_sequences: Vec<String>,
    #[serde(default)]
    pub thinking: Option<AnthropicThinkingConfig>,
    #[serde(default)]
    pub output_config: Option<AnthropicOutputConfig>,
    /// Compatibility alias observed in Claude Code proxy requests; Anthropic's
    /// documented control is output_config.effort.
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub metadata: Option<AnthropicMetadata>,
}

/// Anthropic role, including system messages used by current API betas.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnthropicRole {
    User,
    Assistant,
    System,
}

/// Anthropic input message.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicMessage {
    pub role: AnthropicRole,
    pub content: AnthropicMessageContent,
}

/// Anthropic content may be plain text or a sequence of typed blocks.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AnthropicMessageContent {
    Text(String),
    Blocks(Vec<AnthropicContentBlock>),
}

/// Cache hints are accepted at the wire boundary; generic OpenAI-compatible
/// providers do not share Anthropic prompt-cache semantics.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicCacheControl {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub ttl: Option<String>,
}

/// Anthropic content blocks used by Claude Code client conversations.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnthropicContentBlock {
    Text {
        text: String,
        #[serde(default)]
        cache_control: Option<AnthropicCacheControl>,
    },
    Image {
        source: AnthropicImageSource,
        #[serde(default)]
        cache_control: Option<AnthropicCacheControl>,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(default)]
        cache_control: Option<AnthropicCacheControl>,
    },
    ToolResult {
        tool_use_id: String,
        #[serde(default)]
        content: Option<AnthropicMessageContent>,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        cache_control: Option<AnthropicCacheControl>,
    },
    Thinking {
        thinking: String,
        #[serde(default)]
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
}

/// Supported Anthropic image source forms.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnthropicImageSource {
    Base64 { media_type: String, data: String },
    Url { url: String },
}

/// Anthropic system prompt.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum AnthropicSystemPrompt {
    Text(String),
    Blocks(Vec<AnthropicSystemBlock>),
}

/// Anthropic system text block.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicSystemBlock {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub cache_control: Option<AnthropicCacheControl>,
}

/// Anthropic client tool definition.
/// rule-of-4 exception: input_schema is an externally-defined JSON Schema document.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub input_schema: Value,
    #[serde(default)]
    pub cache_control: Option<AnthropicCacheControl>,
    #[serde(default)]
    pub strict: Option<bool>,
}

/// Anthropic tool choice.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnthropicToolChoice {
    Auto {
        #[serde(default)]
        disable_parallel_tool_use: Option<bool>,
    },
    Any {
        #[serde(default)]
        disable_parallel_tool_use: Option<bool>,
    },
    Tool {
        name: String,
        #[serde(default)]
        disable_parallel_tool_use: Option<bool>,
    },
    None {},
}

/// Anthropic thinking configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnthropicThinkingConfig {
    Enabled {
        budget_tokens: u32,
    },
    Adaptive {
        #[serde(default)]
        display: Option<String>,
    },
    Disabled {},
}

/// Anthropic output configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicOutputConfig {
    #[serde(default)]
    pub effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub format: Option<AnthropicOutputFormat>,
}

/// Anthropic structured-output format.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicOutputFormat {
    #[serde(rename = "type")]
    pub kind: String,
    pub schema: Value,
}

/// Anthropic request metadata.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicMetadata {
    #[serde(default)]
    pub user_id: Option<String>,
}

impl AnthropicMsgReq {
    /// Convert the Anthropic wire request to the relay's validated OpenAI-compatible chat DTO.
    pub fn to_chat_req(&self) -> Result<ChatReq, RelayError> {
        if self.max_tokens == 0 || self.max_tokens > 1_000_000 {
            return Err(RelayError::InvalidInput(
                "max_tokens must be between 1 and 1000000".into(),
            ));
        }
        if self.messages.is_empty() || self.messages.len() > 256 {
            return Err(RelayError::InvalidInput(
                "messages must be 1..256 items".into(),
            ));
        }
        let response_format = self.output_config.as_ref()
            .and_then(|config| config.format.as_ref())
            .map(|format| {
                if format.kind != "json_schema" {
                    return Err(RelayError::InvalidInput(
                        "unsupported Anthropic output format".into(),
                    ));
                }
                Ok(ChatResponseFormat::JsonSchema {
                    json_schema: ChatJsonSchema {
                        name: "anthropic_output".into(),
                        schema: format.schema.clone(),
                        strict: true,
                    },
                })
            })
            .transpose()?;

        let mut messages = Vec::new();
        if let Some(system) = &self.system {
            let text = match system {
                AnthropicSystemPrompt::Text(text) => text.clone(),
                AnthropicSystemPrompt::Blocks(blocks) => {
                    let mut joined = String::new();
                    for block in blocks {
                        if block.kind != "text" {
                            return Err(RelayError::InvalidInput(
                                "system prompt only supports text blocks".into(),
                            ));
                        }
                        if !joined.is_empty() {
                            joined.push('\n');
                        }
                        joined.push_str(&block.text);
                    }
                    joined
                }
            };
            if !text.is_empty() {
                messages.push(text_message("system", text));
            }
        }

        for message in &self.messages {
            messages.extend(convert_message(message)?);
        }

        let tools = self
            .tools
            .iter()
            .map(convert_tool)
            .collect::<Result<Vec<_>, _>>()?;
        let (tool_choice, parallel_tool_calls) = convert_tool_choice(self.tool_choice.as_ref());
        let reasoning_effort = resolve_reasoning_effort(self);

        let request = ChatReq {
            model: self.model.clone(),
            messages,
            stream: self.stream,
            max_tokens: Some(self.max_tokens),
            tools,
            tool_choice,
            temperature: self.temperature,
            top_p: self.top_p,
            top_k: self.top_k,
            stop: self.stop_sequences.clone(),
            reasoning_effort,
            parallel_tool_calls,
            stream_options: None,
            response_format,
        };
        request.validate()?;
        Ok(request)
    }
}

/// Resolve the client's requested effort before channel-specific upstream filtering.
/// Explicit Anthropic output_config.effort wins; enabled thinking budgets use CC Switch's
/// documented 4k/16k buckets. Disabled thinking never enables upstream reasoning.
fn resolve_reasoning_effort(request: &AnthropicMsgReq) -> Option<ReasoningEffort> {
    if matches!(
        &request.thinking,
        Some(AnthropicThinkingConfig::Disabled {})
    ) {
        return None;
    }
    request
        .output_config
        .as_ref()
        .and_then(|config| config.effort.clone())
        .or_else(|| request.reasoning_effort.clone())
        .or(match &request.thinking {
            Some(AnthropicThinkingConfig::Adaptive { .. }) => Some(ReasoningEffort::Xhigh),
            Some(AnthropicThinkingConfig::Enabled { budget_tokens }) => {
                Some(if *budget_tokens < 4_000 {
                    ReasoningEffort::Low
                } else if *budget_tokens < 16_000 {
                    ReasoningEffort::Medium
                } else {
                    ReasoningEffort::High
                })
            }
            Some(AnthropicThinkingConfig::Disabled {}) | None => None,
        })
}

fn convert_tool(tool: &AnthropicTool) -> Result<ChatTool, RelayError> {
    if !tool.input_schema.is_object() {
        return Err(RelayError::InvalidInput(
            "Anthropic tool input_schema must be a JSON Schema object".into(),
        ));
    }
    Ok(ChatTool {
        kind: ChatToolKind::Function,
        function: ChatToolFunction {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.input_schema.clone(),
        },
    })
}

fn convert_tool_choice(
    choice: Option<&AnthropicToolChoice>,
) -> (Option<ChatToolChoice>, Option<bool>) {
    match choice {
        None => (None, None),
        Some(AnthropicToolChoice::Auto {
            disable_parallel_tool_use,
        }) => (
            Some(ChatToolChoice::Mode(ChatToolChoiceMode::Auto)),
            disable_parallel_tool_use.map(|disabled| !disabled),
        ),
        Some(AnthropicToolChoice::Any {
            disable_parallel_tool_use,
        }) => (
            Some(ChatToolChoice::Mode(ChatToolChoiceMode::Required)),
            disable_parallel_tool_use.map(|disabled| !disabled),
        ),
        Some(AnthropicToolChoice::None {}) => {
            (Some(ChatToolChoice::Mode(ChatToolChoiceMode::None)), None)
        }
        Some(AnthropicToolChoice::Tool {
            name,
            disable_parallel_tool_use,
        }) => (
            Some(ChatToolChoice::Function(ChatToolChoiceFunction {
                kind: ChatToolKind::Function,
                function: ChatToolChoiceName { name: name.clone() },
            })),
            disable_parallel_tool_use.map(|disabled| !disabled),
        ),
    }
}

fn convert_message(message: &AnthropicMessage) -> Result<Vec<ChatMessage>, RelayError> {
    let role = match &message.role {
        AnthropicRole::User => "user",
        AnthropicRole::Assistant => "assistant",
        AnthropicRole::System => "system",
    };
    match &message.content {
        AnthropicMessageContent::Text(text) => Ok(vec![text_message(role, text.clone())]),
        AnthropicMessageContent::Blocks(blocks) if role == "assistant" => {
            convert_assistant_blocks(blocks)
        }
        AnthropicMessageContent::Blocks(blocks) => convert_user_blocks(role, blocks),
    }
}

fn convert_assistant_blocks(
    blocks: &[AnthropicContentBlock],
) -> Result<Vec<ChatMessage>, RelayError> {
    let mut parts = Vec::new();
    let mut tool_calls = Vec::new();
    for block in blocks {
        match block {
            AnthropicContentBlock::Text { text, .. } => {
                parts.push(ContentPart::Text { text: text.clone() });
            }
            AnthropicContentBlock::Image { source, .. } => {
                parts.push(ContentPart::ImageUrl {
                    image_url: ImageUrlPart {
                        url: image_source_url(source),
                    },
                });
            }
            AnthropicContentBlock::ToolUse {
                id, name, input, ..
            } => {
                if !input.is_object() {
                    return Err(RelayError::InvalidInput(
                        "Anthropic tool_use input must be a JSON object".into(),
                    ));
                }
                let arguments = serde_json::to_string(input).map_err(|_| {
                    RelayError::InvalidInput("invalid Anthropic tool_use input".into())
                })?;
                tool_calls.push(ChatToolCall {
                    id: id.clone(),
                    kind: ChatToolKind::Function,
                    function: ChatToolCallFunction {
                        name: name.clone(),
                        arguments,
                    },
                });
            }
            AnthropicContentBlock::Thinking { .. }
            | AnthropicContentBlock::RedactedThinking { .. } => {
                // Signed Anthropic thinking blocks cannot be replayed to a generic OpenAI-compatible provider.
            }
            AnthropicContentBlock::ToolResult { .. } => {
                return Err(RelayError::InvalidInput(
                    "tool_result blocks must be in user messages".into(),
                ));
            }
        }
    }
    let content = if parts.is_empty() && !tool_calls.is_empty() {
        ChatContent::Null
    } else {
        parts_to_content(parts)
    };
    Ok(vec![ChatMessage {
        role: "assistant".into(),
        content,
        name: None,
        tool_call_id: None,
        tool_calls,
    }])
}

fn convert_user_blocks(
    role: &str,
    blocks: &[AnthropicContentBlock],
) -> Result<Vec<ChatMessage>, RelayError> {
    let mut messages = Vec::new();
    let mut pending_parts = Vec::new();
    for block in blocks {
        match block {
            AnthropicContentBlock::Text { text, .. } => {
                pending_parts.push(ContentPart::Text { text: text.clone() });
            }
            AnthropicContentBlock::Image { source, .. } => {
                pending_parts.push(ContentPart::ImageUrl {
                    image_url: ImageUrlPart {
                        url: image_source_url(source),
                    },
                });
            }
            AnthropicContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => {
                flush_parts(role, &mut pending_parts, &mut messages);
                let mut result_content = match content {
                    Some(value) => convert_tool_result_content(value)?,
                    None => ChatContent::Text(String::new()),
                };
                if *is_error {
                    result_content = mark_tool_error(result_content);
                }
                messages.push(ChatMessage {
                    role: "tool".into(),
                    content: result_content,
                    name: None,
                    tool_call_id: Some(tool_use_id.clone()),
                    tool_calls: Vec::new(),
                });
            }
            AnthropicContentBlock::Thinking { .. }
            | AnthropicContentBlock::RedactedThinking { .. } => {
                // Thinking blocks are provider-specific and are not sent as user-visible prompt text.
            }
            AnthropicContentBlock::ToolUse { .. } => {
                return Err(RelayError::InvalidInput(
                    "tool_use blocks must be in assistant messages".into(),
                ));
            }
        }
    }
    flush_parts(role, &mut pending_parts, &mut messages);
    if messages.is_empty() {
        messages.push(text_message(role, String::new()));
    }
    Ok(messages)
}

fn convert_tool_result_content(
    content: &AnthropicMessageContent,
) -> Result<ChatContent, RelayError> {
    match content {
        AnthropicMessageContent::Text(text) => Ok(ChatContent::Text(text.clone())),
        AnthropicMessageContent::Blocks(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                match block {
                    AnthropicContentBlock::Text { text, .. } => {
                        parts.push(ContentPart::Text { text: text.clone() });
                    }
                    AnthropicContentBlock::Image { source, .. } => {
                        parts.push(ContentPart::ImageUrl {
                            image_url: ImageUrlPart {
                                url: image_source_url(source),
                            },
                        });
                    }
                    _ => {
                        return Err(RelayError::InvalidInput(
                            "tool_result content only supports text and image blocks".into(),
                        ));
                    }
                }
            }
            Ok(parts_to_content(parts))
        }
    }
}

fn flush_parts(role: &str, parts: &mut Vec<ContentPart>, messages: &mut Vec<ChatMessage>) {
    if parts.is_empty() {
        return;
    }
    let pending = std::mem::take(parts);
    messages.push(ChatMessage {
        role: role.into(),
        content: parts_to_content(pending),
        name: None,
        tool_call_id: None,
        tool_calls: Vec::new(),
    });
}

fn parts_to_content(parts: Vec<ContentPart>) -> ChatContent {
    if parts.is_empty() {
        ChatContent::Text(String::new())
    } else if parts.len() == 1 {
        match parts.into_iter().next() {
            Some(ContentPart::Text { text }) => ChatContent::Text(text),
            Some(part) => ChatContent::Parts(vec![part]),
            None => ChatContent::Text(String::new()),
        }
    } else {
        ChatContent::Parts(parts)
    }
}

fn image_source_url(source: &AnthropicImageSource) -> String {
    match source {
        AnthropicImageSource::Base64 { media_type, data } => {
            format!("data:{media_type};base64,{data}")
        }
        AnthropicImageSource::Url { url } => url.clone(),
    }
}

fn mark_tool_error(content: ChatContent) -> ChatContent {
    match content {
        ChatContent::Null => ChatContent::Text("[tool error]".into()),
        ChatContent::Text(text) => ChatContent::Text(format!("[tool error] {text}")),
        ChatContent::Parts(mut parts) => {
            parts.insert(
                0,
                ContentPart::Text {
                    text: "[tool error]".into(),
                },
            );
            ChatContent::Parts(parts)
        }
    }
}

fn text_message(role: &str, content: String) -> ChatMessage {
    ChatMessage {
        role: role.into(),
        content: ChatContent::Text(content),
        name: None,
        tool_call_id: None,
        tool_calls: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reasoning_effort_and_converts_tools() {
        let raw = r#"{
            "model":"gemini-2.5-flash",
            "max_tokens":2048,
            "stream":false,
            "reasoning_effort":"high",
            "system":"You are a coding assistant.",
            "tools":[{
                "name":"read_file",
                "description":"Read a file",
                "input_schema":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}
            }],
            "tool_choice":{"type":"auto"},
            "messages":[{"role":"user","content":"inspect src"}]
        }"#;
        let request: AnthropicMsgReq = serde_json::from_str(raw).expect("valid Anthropic request");
        let chat = request.to_chat_req().expect("convert request");
        assert_eq!(chat.messages[0].role, "system");
        assert_eq!(chat.tools.len(), 1);
        assert!(matches!(chat.reasoning_effort, Some(ReasoningEffort::High)));
        assert!(matches!(
            chat.tool_choice,
            Some(ChatToolChoice::Mode(ChatToolChoiceMode::Auto))
        ));
    }

    #[test]
    fn converts_tool_use_and_tool_result_history() {
        let raw = r#"{
            "model":"gemini-2.5-flash",
            "max_tokens":1024,
            "messages":[
                {"role":"assistant","content":[{"type":"tool_use","id":"call_1","name":"read_file","input":{"path":"src/lib.rs"}}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1","content":"file contents"}]}
            ]
        }"#;
        let request: AnthropicMsgReq = serde_json::from_str(raw).expect("valid tool conversation");
        let chat = request.to_chat_req().expect("convert tool conversation");
        assert_eq!(chat.messages.len(), 2);
        assert_eq!(chat.messages[0].tool_calls[0].id, "call_1");
        assert_eq!(chat.messages[1].role, "tool");
        assert_eq!(chat.messages[1].tool_call_id.as_deref(), Some("call_1"));
    }

    #[test]
    fn preserves_structured_output_schema_and_effort() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"value": {"type": "boolean"}},
            "required": ["value"],
            "additionalProperties": false
        });
        let request: AnthropicMsgReq = serde_json::from_value(serde_json::json!({
            "model": "gemini-2.5-flash",
            "max_tokens": 128,
            "messages": [{"role": "user", "content": "Return a boolean object"}],
            "output_config": {"effort": "low", "format": {"type": "json_schema", "schema": schema}}
        })).expect("valid structured output request");
        let chat = request.to_chat_req().expect("preserve structured output");
        let wire = serde_json::to_value(&chat).expect("serialize");
        assert_eq!(wire["response_format"]["type"], "json_schema");
        assert_eq!(wire["response_format"]["json_schema"]["schema"], schema);
        assert_eq!(wire["response_format"]["json_schema"]["strict"], true);
        assert_eq!(wire["reasoning_effort"], "low");
        let mut invalid = request.clone();
        invalid.output_config.as_mut().unwrap().format.as_mut().unwrap().schema =
            serde_json::json!(["not an object"]);
        assert!(invalid.to_chat_req().is_err());
        invalid.output_config.as_mut().unwrap().format.as_mut().unwrap().kind = "unknown".into();
        assert!(invalid.to_chat_req().is_err());
    }

    #[test]
    fn maps_official_output_config_effort_and_thinking() {
        let raw = r#"{
            "model":"gemini-2.5-flash",
            "max_tokens":1024,
            "output_config":{"effort":"xhigh"},
            "thinking":{"type":"adaptive"},
            "messages":[{"role":"user","content":"hello"}]
        }"#;
        let request: AnthropicMsgReq = serde_json::from_str(raw).expect("valid effort request");
        let chat = request.to_chat_req().expect("convert effort request");
        assert!(matches!(
            chat.reasoning_effort,
            Some(ReasoningEffort::Xhigh)
        ));
    }

    #[test]
    fn thinking_budget_maps_to_low_medium_and_high() {
        for (budget, expected) in [
            (3_999, ReasoningEffort::Low),
            (4_000, ReasoningEffort::Medium),
            (15_999, ReasoningEffort::Medium),
            (16_000, ReasoningEffort::High),
        ] {
            let raw = serde_json::json!({
                "model":"gemini-2.5-flash",
                "max_tokens":1024,
                "thinking":{"type":"enabled","budget_tokens":budget},
                "messages":[{"role":"user","content":"hello"}]
            });
            let request: AnthropicMsgReq =
                serde_json::from_value(raw).expect("valid budget request");
            let chat = request.to_chat_req().expect("convert budget request");
            assert!(matches!(
                (&chat.reasoning_effort, expected),
                (Some(ReasoningEffort::Low), ReasoningEffort::Low)
                    | (Some(ReasoningEffort::Medium), ReasoningEffort::Medium)
                    | (Some(ReasoningEffort::High), ReasoningEffort::High)
            ));
        }
    }

    #[test]
    fn adaptive_defaults_to_xhigh_and_disabled_thinking_suppresses_effort() {
        let adaptive: AnthropicMsgReq = serde_json::from_value(serde_json::json!({
            "model":"gpt-6.2-astra",
            "max_tokens":1024,
            "thinking":{"type":"adaptive"},
            "messages":[{"role":"user","content":"hello"}]
        }))
        .expect("valid adaptive request");
        assert!(matches!(
            adaptive.to_chat_req().unwrap().reasoning_effort,
            Some(ReasoningEffort::Xhigh)
        ));

        let disabled: AnthropicMsgReq = serde_json::from_value(serde_json::json!({
            "model":"gpt-6.2-astra",
            "max_tokens":1024,
            "thinking":{"type":"disabled"},
            "output_config":{"effort":"high"},
            "reasoning_effort":"max",
            "messages":[{"role":"user","content":"hello"}]
        }))
        .expect("valid disabled request");
        assert!(disabled.to_chat_req().unwrap().reasoning_effort.is_none());
    }

    #[test]
    fn rejects_unknown_fields_and_non_object_tool_inputs() {
        let unknown = r#"{"model":"m","max_tokens":1,"messages":[{"role":"user","content":"hi"}],"injected":true}"#;
        assert!(serde_json::from_str::<AnthropicMsgReq>(unknown).is_err());

        let invalid_tool = r#"{
            "model":"m","max_tokens":1,
            "tools":[{"name":"bad","input_schema":["not","object"]}],
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let request: AnthropicMsgReq =
            serde_json::from_str(invalid_tool).expect("typed tool schema");
        assert!(request.to_chat_req().is_err());
    }
}
