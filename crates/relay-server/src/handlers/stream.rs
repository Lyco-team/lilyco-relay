//! Shared streamed billing lifecycle and downstream protocol encoding.
use std::convert::Infallible;
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response, sse::{Event, KeepAlive, Sse}};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use relay_core::{PricingRate, RelayError, TokenUsage, UserRolePolicy};
use relay_engine::{HoldReceipt, RelayLedger};
use relay_protocol::{AnthropicEvent, AnthropicStream};
use serde_json::{Value, json};

pub(super) struct StreamBilling {
    pub hold: HoldReceipt,
    pub model_id: String,
    pub rate: PricingRate,
    pub policy: UserRolePolicy,
}

struct StreamUsage {
    prompt_est: u64,
    upstream: Option<TokenUsage>,
    chars: u64,
    observed: bool,
}

impl StreamUsage {
    fn usage(&self) -> TokenUsage {
        self.upstream.unwrap_or_else(|| if self.observed {
            TokenUsage { prompt_tokens: self.prompt_est, completion_tokens: (self.chars / 3).max(1) }
        } else {
            TokenUsage::default()
        })
    }
}

pub(super) struct BillingGuard {
    ledger: RelayLedger,
    billing: Option<StreamBilling>,
    usage: StreamUsage,
}

impl BillingGuard {
    pub fn new(ledger: RelayLedger, billing: StreamBilling, prompt_est: u64) -> Self {
        Self { ledger, billing: Some(billing), usage: StreamUsage {
            prompt_est, upstream: None, chars: 0, observed: false,
        }}
    }

    pub(super) fn observe(&mut self, value: &Value) {
        self.usage.observed = true;
        self.usage.chars = self.usage.chars.saturating_add(stream_output_chars(value));
        if let Some(usage) = relay_protocol::cc_switch::parse_usage(value) {
            self.usage.upstream = Some(usage.billing_usage());
        }
    }

    fn start_settlement(&mut self) -> Option<tokio::task::JoinHandle<Result<(), RelayError>>> {
        let billing = self.billing.take()?;
        let ledger = self.ledger.clone();
        let usage = self.usage.usage();
        let actual = if self.usage.observed {
            billing.policy.apply_discount(billing.rate.calculate_credits(usage))
        } else { 0 };
        Some(tokio::spawn(async move {
            let result = ledger.settle_hold(&billing.hold, &billing.model_id, usage, actual).await;
            if result.is_err() {
                eprintln!("relay stream settlement failed; receipt requires reconciliation");
            }
            result
        }))
    }

    pub async fn settle(&mut self) -> Result<(), RelayError> {
        match self.start_settlement() {
            Some(job) => job.await.map_err(|_| RelayError::Storage("stream settlement task failed".into()))?,
            None => Ok(()),
        }
    }
}

impl Drop for BillingGuard {
    fn drop(&mut self) {
        // A disconnected client drops the HTTP body; settlement runs independently
        // of that body and the normal path takes the same receipt only once.
        if self.billing.is_some() && tokio::runtime::Handle::try_current().is_ok() {
            let _job = self.start_settlement();
        }
    }
}

/// Native Responses uses typed event names and terminal response objects, not [DONE].
pub(super) fn responses_stream(upstream: reqwest::Response, mut guard: BillingGuard) -> Response {
    let stream = async_stream::stream! {
        let mut es = upstream.bytes_stream().eventsource();
        let mut terminal = false;
        while let Some(item) = es.next().await {
            let Ok(ev) = item else { break; };
            let Ok(value) = serde_json::from_str::<Value>(&ev.data) else { break; };
            let Some(kind) = value["type"].as_str() else { break; };
            if !kind.starts_with("response.") && kind != "error" { break; }
            if kind == "error" || kind == "response.failed" {
                // Never expose upstream credentials or error payloads.
                break;
            }
            guard.observe(&value);
            if matches!(kind, "response.output_text.delta" | "response.function_call_arguments.delta" | "response.reasoning_summary_text.delta" | "response.reasoning_text.delta") {
                guard.usage.chars = guard.usage.chars.saturating_add(value["delta"].as_str().map_or(0,str::len) as u64);
            }
            if matches!(kind, "response.completed" | "response.incomplete") {
                terminal = true;
                if guard.settle().await.is_ok() {
                    yield Ok::<Event, Infallible>(Event::default().event(kind).data(value.to_string()));
                } else {
                    yield Ok::<Event, Infallible>(Event::default().event("error").data(json!({"type":"error","code":"server_error","message":"stream settlement failed"}).to_string()));
                }
                break;
            }
            yield Ok::<Event, Infallible>(Event::default().event(kind).data(value.to_string()));
        }
        if !terminal {
            let _ = guard.settle().await;
            yield Ok::<Event, Infallible>(Event::default().event("error").data(json!({"type":"error","code":"upstream_error","message":"Responses stream ended without a terminal event"}).to_string()));
        }
    };
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}

pub(super) enum StreamMode {
    OpenAi { expose_usage: bool },
    Anthropic,
}

fn stream_output_chars(value: &Value) -> u64 {
    let Some(choices) = value["choices"].as_array() else { return 0; };
    choices.iter().map(|choice| {
        let delta = &choice["delta"];
        let text = ["content", "reasoning_content", "reasoning"].iter()
            .map(|key| delta[key].as_str().map_or(0, str::len)).sum::<usize>();
        let tool = delta["tool_calls"].as_array().map_or(0, |calls| {
            calls.iter().map(|call| {
                call["function"]["name"].as_str().map_or(0, str::len)
                    + call["function"]["arguments"].as_str().map_or(0, str::len)
            }).sum::<usize>()
        });
        (text + tool) as u64
    }).sum()
}

fn encode_event(event: AnthropicEvent) -> Event {
    Event::default().event(event.name).data(event.data.to_string())
}

fn stream_error(mode: &StreamMode, message: &str) -> Event {
    let error = json!({"error":{"type":"server_error","message":message}});
    match mode {
        StreamMode::OpenAi { .. } => Event::default().data(error.to_string()),
        StreamMode::Anthropic => Event::default().event("error").data(json!({
            "type":"error","error":{"type":"api_error","message":message}
        }).to_string()),
    }
}

fn openai_event(mut value: Value, expose_usage: bool) -> Option<Event> {
    if !expose_usage {
        let usage_only = value["usage"].is_object() && value["choices"].as_array().is_some_and(|c| c.is_empty());
        if usage_only { return None; }
        if let Some(object) = value.as_object_mut() { object.remove("usage"); }
    }
    Some(Event::default().data(value.to_string()))
}

pub(super) fn stream_response(upstream: reqwest::Response, mut guard: BillingGuard, mode: StreamMode) -> Response {
    let stream = async_stream::stream! {
        let mut es = upstream.bytes_stream().eventsource();
        let mut translator = AnthropicStream::default();
        let mut saw_done = false;
        let mut failure = "upstream stream ended before completion";
        if matches!(mode, StreamMode::Anthropic) {
            if let Some(billing) = guard.billing.as_ref() {
                let start = AnthropicStream::start(
                    &format!("msg_{}", billing.hold.hold_id), &billing.model_id, guard.usage.prompt_est);
                yield Ok::<Event, Infallible>(encode_event(start));
            }
        }
        while let Some(item) = es.next().await {
            let Ok(ev) = item else { break; };
            if ev.data.trim() == "[DONE]" {
                saw_done = true;
                break;
            }
            let Ok(value) = serde_json::from_str::<Value>(&ev.data) else { break; };
            if value.get("error").is_some() { break; }
            guard.observe(&value);
            match &mode {
                StreamMode::OpenAi { expose_usage } => {
                    if let Some(event) = openai_event(value, *expose_usage) {
                        yield Ok::<Event, Infallible>(event);
                    }
                }
                StreamMode::Anthropic => match translator.push(&value) {
                    Ok(events) => for event in events { yield Ok::<Event, Infallible>(encode_event(event)); },
                    Err(_) => {
                        failure = "unsupported or invalid Anthropic stream conversion";
                        break;
                    }
                },
            }
        }
        let usage = guard.usage.usage();
        let tail = if saw_done && matches!(mode, StreamMode::Anthropic) {
            match translator.finish(usage) {
                Ok(events) => events,
                Err(_) => {
                    saw_done = false;
                    failure = "invalid Anthropic stream completion";
                    Vec::new()
                }
            }
        } else { Vec::new() };
        let settled = guard.settle().await.is_ok();
        if saw_done && settled {
            match mode {
                StreamMode::OpenAi { .. } => yield Ok::<Event, Infallible>(Event::default().data("[DONE]")),
                StreamMode::Anthropic => for event in tail { yield Ok::<Event, Infallible>(encode_event(event)); },
            }
        } else {
            if !settled { failure = "stream billing settlement failed"; }
            yield Ok::<Event, Infallible>(stream_error(&mode, failure));
        }
    };
    let mut resp = Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert("x-accel-buffering", HeaderValue::from_static("no"));
    resp
}
