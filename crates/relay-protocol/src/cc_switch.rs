// Adapted from CC Switch (e716d8d831e4abe776574b09ad1fe927aa62c2d3), MIT, Copyright (c) 2025 Jason Young.
// See third_party/cc-switch/LICENSE. Local changes: u64 counters and Relay billing boundaries.
use relay_core::TokenUsage;
use serde_json::Value;
use std::borrow::Cow;

fn openai_cache_read_tokens(usage: &Value) -> u64 {
    // 每环要求「存在且非 0」：显式 0 按未上报处理，链继续向后找（#8041：
    // 部分中转把靠前字段硬编码为桩 0，真值只在低顺位字段）。官方端点同值
    // 非 0 不受影响；真 0 命中时各候选同为 0/缺失，结果不变。
    fn provided_nonzero(value: Option<&Value>) -> Option<&Value> {
        value.filter(|value| value.as_u64().is_some_and(|tokens| tokens > 0))
    }
    provided_nonzero(usage.get("cache_read_input_tokens"))
        .or_else(|| provided_nonzero(usage.pointer("/input_tokens_details/cached_tokens")))
        .or_else(|| provided_nonzero(usage.pointer("/prompt_tokens_details/cached_tokens")))
        // DeepSeek Chat 的文档化缓存命中字段，末位兜底：官方端点目前把同值
        // 镜像进未文档化的 prompt_tokens_details.cached_tokens（上面标准字段
        // 非 0 时已命中），仅当上游只发文档字段、不发镜像时本兜底生效（如部分
        // 中转），并防御未文档化镜像将来消失。prompt_tokens 本身已含命中+未命中
        // （miss 见 prompt_cache_miss_tokens，仅作参考、无需在此扣减），
        // 故命中数直接作 cache_read 即可。
        .or_else(|| provided_nonzero(usage.get("prompt_cache_hit_tokens")))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn openai_cache_write_tokens(usage: &Value) -> u64 {
    usage
        .get("cache_creation_input_tokens")
        .or_else(|| usage.pointer("/input_tokens_details/cache_write_tokens"))
        .or_else(|| usage.pointer("/prompt_tokens_details/cache_write_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn gemini_token_count(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn is_chat_completion_envelope(body: &Value) -> bool {
    !body.get("choices").is_some_and(Value::is_array)
        && body
            .get("data")
            .and_then(|data| data.get("choices"))
            .is_some_and(Value::is_array)
}

/// 把包在 `data` 里的 Chat Completions 响应解开；顶层的非 null 字段优先于 `data`
/// 里的同名字段。不是这种形状时原样返回。
pub fn unwrap_chat_completion_envelope(body: Value) -> Value {
    if !is_chat_completion_envelope(&body) {
        return body;
    }
    let Value::Object(mut outer) = body else {
        return Value::Null;
    };
    let Some(Value::Object(mut completion)) = outer.remove("data") else {
        return Value::Object(outer);
    };
    for (key, value) in outer {
        // 顶层 `choices` 此时只可能是非数组的占位值，不能盖掉 `data` 里的真值
        if key != "choices" && !value.is_null() {
            completion.insert(key, value);
        }
    }
    Value::Object(completion)
}

/// 只读场景（用量解析）用的同款解包：仅包层响应才复制一份。
pub(crate) fn chat_completion_body(body: &Value) -> Cow<'_, Value> {
    if is_chat_completion_envelope(body) {
        Cow::Owned(unwrap_chat_completion_envelope(body.clone()))
    } else {
        Cow::Borrowed(body)
    }
}

/// Cache metrics are observational only until Relay has separate cache tariffs.
/// Input totals for Chat/Responses/Gemini already include cached tokens.
pub struct UsageCounts {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}
impl UsageCounts {
    pub fn billing_usage(&self) -> TokenUsage {
        TokenUsage {
            prompt_tokens: self.input,
            completion_tokens: self.output,
        }
    }
}

/// Shared CC Switch-derived usage parser for Chat, Responses and Gemini.
/// Require complete counts rather than treating absent fields as free usage.
pub fn parse_usage(body: &Value) -> Option<UsageCounts> {
    let body = chat_completion_body(body);
    let body = body.as_ref();
    let body = if matches!(
        body["type"].as_str(),
        Some("response.completed" | "response.incomplete")
    ) {
        body.get("response")?
    } else {
        body
    };
    if let Some(usage) = body.get("usage") {
        let mut input = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| usage.get("total_input_tokens").and_then(gemini_token_count))?;
        let cache_read = openai_cache_read_tokens(usage);
        let cache_write = openai_cache_write_tokens(usage);
        if body["type"] == "message" {
            input = input.checked_add(cache_read)?.checked_add(cache_write)?;
        }
        let output = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| {
                usage
                    .get("total_output_tokens")
                    .and_then(gemini_token_count)
            })
            .or_else(|| {
                usage
                    .get("total_input_tokens")
                    .and_then(gemini_token_count)
                    .and_then(|_| usage.get("total_tokens").and_then(gemini_token_count))
                    .and_then(|total| total.checked_sub(input))
            })?;
        return Some(UsageCounts {
            input,
            output,
            cache_read,
            cache_write,
        });
    }
    let usage = body.get("usageMetadata")?;
    let input = gemini_token_count(usage.get("promptTokenCount")?)?;
    let total = gemini_token_count(usage.get("totalTokenCount")?)?;
    Some(UsageCounts {
        input,
        output: total.checked_sub(input)?,
        cache_read: usage
            .get("cachedContentTokenCount")
            .and_then(gemini_token_count)
            .unwrap_or(0),
        cache_write: 0,
    })
}

// CC Switch streaming.rs stop-reason mapping, with strict unknown/error handling.
pub fn map_stop_reason(finish_reason: Option<&str>) -> Option<&'static str> {
    finish_reason.and_then(|r| match r {
        "tool_calls" | "function_call" => Some("tool_use"),
        "stop" => Some("end_turn"),
        "length" => Some("max_tokens"),
        "content_filter" => Some("refusal"),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn native_anthropic_input_includes_read_and_write_cache_once() {
        let usage = json!({"input_tokens":12,"output_tokens":8,"cache_read_input_tokens":5,"cache_creation_input_tokens":3});
        let counts = parse_usage(&json!({"type":"message","usage":usage})).unwrap();
        assert_eq!(
            (
                counts.input,
                counts.output,
                counts.cache_read,
                counts.cache_write
            ),
            (20, 8, 5, 3)
        );
        let counts=parse_usage(&json!({"type":"response","usage":{"input_tokens":20,"output_tokens":8,"input_tokens_details":{"cached_tokens":5,"cache_write_tokens":3}}})).unwrap();
        assert_eq!(counts.input, 20);
    }

    #[test]
    fn extracts_wrapped_chat_and_deepseek_cache_without_double_counting() {
        let v = json!({"data":{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":12,
            "prompt_tokens_details":{"cached_tokens":0},"prompt_cache_hit_tokens":70}}});
        let u = parse_usage(&v).unwrap();
        assert_eq!((u.input, u.output, u.cache_read), (100, 12, 70));
        assert_eq!(u.billing_usage().prompt_tokens, 100);
        assert!(unwrap_chat_completion_envelope(v)["choices"].is_array());
    }
    #[test]
    fn extracts_responses_and_vertex_string_counts_including_thinking() {
        let v = json!({"type":"response.completed","response":{"usage":{"input_tokens":50,
            "output_tokens":20,"input_tokens_details":{"cached_tokens":15}}}});
        let u = parse_usage(&v).unwrap();
        assert_eq!((u.input, u.output, u.cache_read), (50, 20, 15));
        let v = json!({"usageMetadata":{"promptTokenCount":"100","totalTokenCount":"135",
            "candidatesTokenCount":"15","thoughtsTokenCount":"20","cachedContentTokenCount":"30"}});
        let u = parse_usage(&v).unwrap();
        assert_eq!((u.input, u.output, u.cache_read), (100, 35, 30));
        assert!(parse_usage(&json!({"usage":{"prompt_tokens":100}})).is_none());
    }

    #[test]
    fn extracts_gemini_decisions_zero_output_usage() {
        let v = json!({
            "answers": { "angry": { "type": "noul", "noul": 0.91, "confidence": 0.91 } },
            "usage": { "total_tokens": 208, "total_input_tokens": 208, "total_output_tokens": 0 }
        });
        let u = parse_usage(&v).unwrap();
        assert_eq!((u.input, u.output, u.cache_read, u.cache_write), (208, 0, 0, 0));
        assert_eq!(u.billing_usage().prompt_tokens, 208);
        assert_eq!(u.billing_usage().completion_tokens, 0);

        let fallback_total = json!({
            "usage": { "total_tokens": 424, "total_input_tokens": 424 }
        });
        let u2 = parse_usage(&fallback_total).unwrap();
        assert_eq!((u2.input, u2.output), (424, 0));

        assert!(parse_usage(&json!({"usage": {"total_input_tokens": 424}})).is_none());
    }
}
