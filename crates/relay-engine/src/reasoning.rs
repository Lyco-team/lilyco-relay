//! Conservative upstream reasoning-parameter routing.
//!
//! Adapted from CC Switch's claude_reasoning.rs and transform.rs
//! (MIT; see third_party/cc-switch/LICENSE, source commit e716d8d831e4abe776574b09ad1fe927aa62c2d3).
//! Only send a reasoning parameter when the upstream contract is known. Unknown
//! OpenAI-compatible gateways must not receive guessed fields that can cause 400s.

use relay_core::{ChannelConfig, ModelConfig, ReasoningEffort};
use serde_json::{Value, json};

enum ReasoningParameter {
    OpenAi(&'static str),
    OpenRouter(&'static str),
}

pub(crate) fn apply(
    body: &mut Value,
    channel: &ChannelConfig,
    model: &ModelConfig,
    effort: Option<&ReasoningEffort>,
) {
    let Some(effort) = effort else {
        return;
    };
    let upstream_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&model.upstream_model);
    let provider = format!(
        "{} {}",
        channel.provider.to_ascii_lowercase(),
        channel.base_url.to_ascii_lowercase()
    );
    let deepseek = format!("{provider} {}", upstream_model.to_ascii_lowercase());

    let parameter = if provider.contains("openrouter") {
        map_openrouter(effort).map(ReasoningParameter::OpenRouter)
    } else if deepseek.contains("deepseek") {
        map_deepseek(effort).map(ReasoningParameter::OpenAi)
    } else {
        map_openai(upstream_model, effort).map(ReasoningParameter::OpenAi)
    };

    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.remove("reasoning_effort");

    match parameter {
        Some(ReasoningParameter::OpenAi(value)) => {
            object.insert("reasoning_effort".into(), json!(value));
        }
        Some(ReasoningParameter::OpenRouter(value)) => {
            let reasoning = object.entry("reasoning").or_insert_with(|| json!({}));
            if let Some(reasoning) = reasoning.as_object_mut() {
                reasoning.insert("effort".into(), json!(value));
            }
        }
        None => {}
    }
}

fn map_deepseek(effort: &ReasoningEffort) -> Option<&'static str> {
    match effort {
        ReasoningEffort::Minimal | ReasoningEffort::Low => Some("low"),
        ReasoningEffort::Max => Some("max"),
        ReasoningEffort::Medium | ReasoningEffort::High | ReasoningEffort::Xhigh => Some("high"),
    }
}

fn map_openrouter(effort: &ReasoningEffort) -> Option<&'static str> {
    match effort {
        ReasoningEffort::Minimal => Some("minimal"),
        ReasoningEffort::Low => Some("low"),
        ReasoningEffort::Medium => Some("medium"),
        ReasoningEffort::High => Some("high"),
        ReasoningEffort::Xhigh | ReasoningEffort::Max => Some("xhigh"),
    }
}

fn map_openai(model: &str, effort: &ReasoningEffort) -> Option<&'static str> {
    let name = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .trim()
        .to_ascii_lowercase();
    if !supports_reasoning_effort(&name) {
        return None;
    }

    let requested = match effort {
        ReasoningEffort::Minimal => return None,
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High => "high",
        ReasoningEffort::Xhigh => "xhigh",
        ReasoningEffort::Max if supports_max_reasoning_effort(&name) => "max",
        ReasoningEffort::Max => "xhigh",
    };
    Some(clamp_reasoning_effort_for_model(&name, requested))
}

fn supports_reasoning_effort(model: &str) -> bool {
    is_openai_o_series(model)
        || model
            .strip_prefix("gpt-")
            .and_then(|rest| rest.chars().next())
            .is_some_and(|major| major.is_ascii_digit() && major >= '5')
        || model
            .strip_prefix("grok-4.")
            .and_then(|rest| rest.split(|ch: char| !ch.is_ascii_digit()).next())
            .and_then(|minor| minor.parse::<u32>().ok())
            .is_some_and(|minor| minor >= 5)
        || model.starts_with("grok-build-")
}

fn is_openai_o_series(model: &str) -> bool {
    model.len() > 1
        && model.starts_with('o')
        && model.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
}

fn supports_max_reasoning_effort(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("gpt-") else {
        return false;
    };
    let (version, variant) = rest.split_once('-').unwrap_or((rest, ""));
    if !matches!(variant, "" | "sol" | "terra" | "luna" | "astra") {
        return false;
    }
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    match (major.parse::<u32>(), minor.parse::<u32>()) {
        (Ok(major), Ok(minor)) => major > 5 || (major == 5 && minor >= 6),
        _ => false,
    }
}

fn clamp_reasoning_effort_for_model(model: &str, effort: &'static str) -> &'static str {
    if model == "gpt-5-pro" || model.starts_with("gpt-5-pro-") {
        return "high";
    }
    let is_gpt_pro =
        model.starts_with("gpt-") && (model.ends_with("-pro") || model.contains("-pro-"));
    if is_gpt_pro && effort == "low" {
        return "medium";
    }
    effort
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_core::BillingMode;

    fn channel(provider: &str, base_url: &str) -> ChannelConfig {
        ChannelConfig {
            id: "test".into(),
            provider: provider.into(),
            base_url: base_url.into(),
            api_key_env: "TEST_KEY".into(),
            weight: 100,
            enabled: true,
        }
    }

    fn model(upstream_model: &str) -> ModelConfig {
        ModelConfig {
            id: "test-model".into(),
            channel_id: "test".into(),
            upstream_model: upstream_model.into(),
            input_per_m: 1,
            output_per_m: 1,
            allow_free: false,
            billing_mode: BillingMode::Token,
            unit_credits: 0,
            capabilities: Vec::new(),
        }
    }

    fn routed_body(
        provider: &str,
        base_url: &str,
        upstream: &str,
        effort: ReasoningEffort,
    ) -> Value {
        let channel = channel(provider, base_url);
        let model = model(upstream);
        let mut body = json!({"model": upstream, "reasoning_effort": "high"});
        apply(&mut body, &channel, &model, Some(&effort));
        body
    }

    #[test]
    fn gemini_and_unknown_models_do_not_receive_guessed_effort_fields() {
        for (provider, url, model_name) in [
            (
                "gemini_openai",
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "gemini-2.5-flash",
            ),
            (
                "openai_compat",
                "https://gateway.example/v1",
                "free:qwen3-8b",
            ),
            (
                "openai_compat",
                "https://gateway.example/v1",
                "meta-llama/Llama-3.3-70B",
            ),
            ("openai_compat", "https://gateway.example/v1", "gpt-4o"),
        ] {
            let body = routed_body(provider, url, model_name, ReasoningEffort::High);
            assert!(body.get("reasoning_effort").is_none(), "{model_name}");
            assert!(body.get("reasoning").is_none(), "{model_name}");
        }
    }

    #[test]
    fn deepseek_uses_its_documented_effort_tiers() {
        let body = routed_body(
            "openai_compat",
            "https://api.lain42.top/v1",
            "deepseek-v4.1-flash",
            ReasoningEffort::Medium,
        );
        assert_eq!(body["reasoning_effort"], "high");

        let body = routed_body(
            "openai_compat",
            "https://api.lain42.top/v1",
            "deepseek-v4-pro",
            ReasoningEffort::Max,
        );
        assert_eq!(body["reasoning_effort"], "max");
    }

    #[test]
    fn openrouter_uses_nested_reasoning_effort_and_clamps_max() {
        let body = routed_body(
            "openrouter",
            "https://openrouter.ai/api/v1",
            "deepseek/deepseek-v4-pro",
            ReasoningEffort::Max,
        );
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["reasoning"]["effort"], "xhigh");
    }

    #[test]
    fn openai_families_are_allowlisted_and_max_is_model_clamped() {
        let body = routed_body(
            "openai_compat",
            "https://api.openai.com/v1",
            "gpt-6.2-astra",
            ReasoningEffort::Max,
        );
        assert_eq!(body["reasoning_effort"], "max");

        let body = routed_body(
            "openai_compat",
            "https://api.openai.com/v1",
            "gpt-6.2-astra-pro",
            ReasoningEffort::Max,
        );
        assert_eq!(body["reasoning_effort"], "xhigh");

        let body = routed_body(
            "openai_compat",
            "https://api.x.ai/v1",
            "grok-4.5",
            ReasoningEffort::High,
        );
        assert_eq!(body["reasoning_effort"], "high");
    }
}
