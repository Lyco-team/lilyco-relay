//! Shared streamed billing lifecycle and downstream protocol encoding.
use std::convert::Infallible;
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response, sse::{Event, KeepAlive, Sse}};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use relay_core::{PricingRate, RelayError, TokenUsage, UserRolePolicy};
use relay_engine::{HoldReceipt, RelayLedger, RequestMetrics, RouteIdentity, RequestOutcome, RequestTiming, UsageObservation};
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
    // Native Anthropic reports cumulative cache-excluded input and output in separate events.
    native_usage: serde_json::Map<String,Value>,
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

struct StreamObservation {
    started: std::time::Instant,
    metrics: RequestMetrics,
}

pub(super) struct BillingGuard {
    ledger: RelayLedger,
    billing: Option<StreamBilling>,
    usage: StreamUsage,
    observation: StreamObservation,
}

impl BillingGuard {
    pub fn new(ledger: RelayLedger, billing: StreamBilling, prompt_est: u64) -> Self {
        Self { ledger, billing: Some(billing), usage: StreamUsage {
            prompt_est, upstream: None, chars: 0, observed: false, native_usage: serde_json::Map::new(),
        }, observation: StreamObservation { started: std::time::Instant::now(), metrics: RequestMetrics {
            route: None, usage: UsageObservation::default(), timing: RequestTiming::default(), outcome: RequestOutcome::Cancelled,
        }}}
    }

    pub(super) fn set_outcome(&mut self, outcome: RequestOutcome) {
        self.observation.metrics.outcome = outcome;
    }

    fn set_route(&mut self, upstream: &reqwest::Response) {
        self.observation.metrics.route = upstream.extensions().get::<RouteIdentity>().cloned();
    }

    pub(super) fn observe(&mut self, value: &Value) {
        self.usage.observed = true;
        let chars = stream_output_chars(value);
        self.usage.chars = self.usage.chars.saturating_add(chars);
        if chars > 0 && self.observation.metrics.timing.first_token_ms.is_none() {
            self.observation.metrics.timing.first_token_ms = Some(self.observation.started.elapsed().as_millis() as u64);
        }
        let new = UsageObservation::from_response(value, self.observation.metrics.route.as_ref().map(|v|v.provider.as_str()));
        let stored = &mut self.observation.metrics.usage;
        if new.cache_read.is_some() { stored.cache_read = new.cache_read; }
        if new.cache_write.is_some() { stored.cache_write = new.cache_write; }
        if new.cost_usd_micros.is_some() { stored.cost_usd_micros = new.cost_usd_micros; }
        stored.reported |= new.reported;
        if let Some(usage) = relay_protocol::cc_switch::parse_usage(value) {
            self.usage.upstream = Some(usage.billing_usage());
        }
    }

    fn observe_native_anthropic(&mut self,value:&Value) {
        if value["type"]=="ping" {return;}
        self.observe(value);
        let usage=match value["type"].as_str() {
            Some("message_start")=>value.pointer("/message/usage"),
            Some("message_delta")=>value.get("usage"),
            _=>None,
        };
        if let Some(usage)=usage.and_then(Value::as_object) {
            // Merge cumulative snapshots, not sums. Accept only actual numeric counts.
            for key in ["input_tokens","output_tokens","cache_read_input_tokens","cache_creation_input_tokens"] {
                if let Some(n)=usage.get(key).and_then(Value::as_u64) {self.usage.native_usage.insert(key.into(),n.into());}
            }
        }
        let merged=json!({"type":"message","usage":self.usage.native_usage});
        if let Some(counts)=relay_protocol::cc_switch::parse_usage(&merged) {
            let observation=UsageObservation::from_response(&merged,Some("anthropic_native"));
            self.observation.metrics.usage.cache_read=observation.cache_read;
            self.observation.metrics.usage.cache_write=observation.cache_write;
            let final_usage=value["type"]=="message_delta" && value.pointer("/usage/output_tokens").and_then(Value::as_u64).is_some();
            if final_usage {self.observation.metrics.usage.reported=true;}
            let mut tokens=counts.billing_usage();
            if !self.observation.metrics.usage.reported {
                tokens.completion_tokens=tokens.completion_tokens.max(self.usage.chars/3);
            }
            self.usage.upstream=Some(tokens);
        }
    }

    fn start_settlement(&mut self) -> Option<tokio::task::JoinHandle<Result<(), RelayError>>> {
        let billing = self.billing.take()?;
        let ledger = self.ledger.clone();
        let usage = self.usage.usage();
        let actual = if self.usage.observed {
            billing.policy.apply_discount(billing.rate.calculate_credits(usage))
        } else { 0 };
        let mut metrics = self.observation.metrics.clone();
        metrics.timing.latency_ms = Some(self.observation.started.elapsed().as_millis() as u64);
        Some(tokio::spawn(async move {
            let result = ledger.settle_hold_with_metrics(&billing.hold, (&billing.model_id, usage, actual), Some(metrics)).await;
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

/// Shared Responses non-streaming path, including raw upstream usage and cancellation.
pub(super) async fn responses_json(upstream:reqwest::Response,mut guard:BillingGuard)->Result<Value,RelayError>{
    guard.set_route(&upstream);
    let bridge=upstream.extensions().get::<relay_protocol::CodexChatBridge>().cloned();
    let anthropic=upstream.extensions().get::<relay_protocol::CodexAnthropicBridge>().cloned();
    let raw:Value=match upstream.json().await {
        Ok(value)=>value,
        Err(_)=>{
            guard.set_outcome(RequestOutcome::Failed);
            guard.settle().await?;
            return Err(RelayError::UpstreamFailed("invalid upstream responses JSON".into()));
        }
    };
    guard.observe(&raw);
    if guard.usage.upstream.is_none() {
        let content=raw.get("output").or_else(||raw.get("choices")).or_else(||raw.get("content"));
        guard.usage.chars=content.map_or(0,|v|v.to_string().len() as u64);
    }
    let result=if raw.get("error").is_some() || raw["status"]=="failed" {
        Err(RelayError::UpstreamFailed("upstream response failed".into()))
    } else if let Some(bridge)=bridge {bridge.finish_json(raw)} else if let Some(bridge)=anthropic {bridge.finish_json(raw)} else {Ok(raw)};
    match result {
        Ok(mut value)=>{
            guard.set_outcome(if value["status"]=="incomplete" {RequestOutcome::Incomplete} else {RequestOutcome::Success});
            guard.settle().await?;
            strip_upstream_cost(&mut value);
            Ok(value)
        }
        Err(e)=>{
            guard.set_outcome(RequestOutcome::Failed);
            guard.settle().await?;
            Err(e)
        }
    }
}

/// Convert the raw Chat SSE through CC Switch's state machine. Billing always
/// observes the raw upstream frames, never converted or synthesized usage.
enum ResponsesConverter {
    Chat(relay_protocol::CodexChatStream),
    Anthropic(relay_protocol::CodexAnthropicStream),
}
fn responses_converted_stream(upstream:reqwest::Response,mut guard:BillingGuard,mut converter:ResponsesConverter)->Response{
    let stream=async_stream::stream!{
        let mut es=upstream.bytes_stream().eventsource();
        let mut terminal=false;
        while let Some(item)=es.next().await {
            let Ok(ev)=item else {break;};
            let done=ev.data.trim()=="[DONE]";
            let events=match &mut converter {
                ResponsesConverter::Chat(c) if done => c.finish(),
                ResponsesConverter::Anthropic(_) if done => break,
                _=>{
                    let Ok(value)=serde_json::from_str::<Value>(&ev.data) else {break;};
                    if value.get("error").is_some(){break;}
                    match &mut converter {
                        ResponsesConverter::Chat(c)=>{guard.observe(&value);c.push(&value)}
                        ResponsesConverter::Anthropic(c)=>{
                            guard.observe_native_anthropic(&value);
                            c.push(&value)
                        }
                    }
                }
            };
            let Ok(events)=events else {break;};
            for mut value in events {
                let Some(kind)=value["type"].as_str().map(str::to_owned) else {break;};
                strip_upstream_cost(&mut value);
                if matches!(kind.as_str(),"response.completed"|"response.incomplete") {
                    terminal=true;
                    if !guard.observation.metrics.usage.reported {value["response"]["usage"]=Value::Null;}
                    guard.set_outcome(if kind=="response.completed"{RequestOutcome::Success}else{RequestOutcome::Incomplete});
                    if guard.settle().await.is_ok(){
                        yield Ok::<Event,Infallible>(Event::default().event(kind).data(value.to_string()));
                    } else {
                        yield Ok::<Event,Infallible>(Event::default().event("error").data(json!({"type":"error","code":"server_error","message":"stream settlement failed"}).to_string()));
                    }
                    break;
                }
                yield Ok::<Event,Infallible>(Event::default().event(kind).data(value.to_string()));
            }
            if done||terminal {break;}
        }
        if !terminal {
            guard.set_outcome(RequestOutcome::Failed);
            let _=guard.settle().await;
            yield Ok::<Event,Infallible>(Event::default().event("error").data(json!({"type":"error","code":"upstream_error","message":"converted Responses stream failed or truncated"}).to_string()));
        }
    };
    let mut resp=Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert("x-accel-buffering",HeaderValue::from_static("no"));
    resp
}

/// Explicit Responses-only upstream, translated into Anthropic Messages.
pub(super) async fn claude_responses_json(upstream:reqwest::Response,mut guard:BillingGuard)->Result<Value,RelayError>{
    guard.set_route(&upstream);
    let result=match upstream.json::<Value>().await{
        Ok(raw)=>{
            guard.observe(&raw);
            if guard.usage.upstream.is_none(){
                guard.usage.chars=raw.get("output").map_or(0,|v|v.to_string().len() as u64);
            }
            let status=raw["status"].as_str().map(str::to_owned);
            let converted=relay_protocol::ClaudeResponsesBridge::finish_json(raw);
            guard.set_outcome(match (&converted,status.as_deref()){
                (Ok(_),Some("completed"))=>RequestOutcome::Success,
                (Ok(_),Some("incomplete"))=>RequestOutcome::Incomplete,
                _=>RequestOutcome::Failed,
            });
            converted
        }
        Err(_)=>{
            guard.set_outcome(RequestOutcome::Failed);
            Err(RelayError::UpstreamFailed("invalid Responses upstream JSON".into()))
        }
    };
    guard.settle().await?;
    result
}

pub(super) fn claude_responses_stream(upstream:reqwest::Response,mut guard:BillingGuard)->Response{
    guard.set_route(&upstream);
    let stream=async_stream::stream!{
        let mut es=upstream.bytes_stream().eventsource();
        let mut converter=relay_protocol::ClaudeResponsesBridge::stream();
        let mut repair=relay_protocol::ResponseToolRepair::default();
        let mut terminal=false;
        'upstream: while let Some(item)=es.next().await{
            let Ok(ev)=item else{break;};
            let Ok(value)=serde_json::from_str::<Value>(&ev.data) else{break;};
            guard.observe(&value);
            let Ok(events)=repair.push(value) else{break;};
            for value in events{
                let ending=matches!(value["type"].as_str(),Some("response.completed"|"response.incomplete"));
                let outcome=if value["response"]["status"]=="incomplete"{RequestOutcome::Incomplete}else{RequestOutcome::Success};
                let Ok(frames)=converter.push(&value) else{break 'upstream;};
                if ending{
                    if relay_protocol::cc_switch::parse_usage(&value).is_none(){
                        // A provisional response.created usage snapshot is not final billing evidence.
                        guard.observation.metrics.usage.reported=false;
                        guard.usage.upstream=None;
                    }
                    // Commit before any final usage or message_stop is observable.
                    guard.set_outcome(outcome);
                    terminal=true;
                    if guard.settle().await.is_err(){
                        yield Ok::<Event,Infallible>(Event::default().event("error").data(json!({"type":"error","error":{"type":"api_error","message":"stream settlement failed"}}).to_string()));
                        break 'upstream;
                    }
                }
                for frame in frames{
                    let Some(kind)=frame["type"].as_str() else{break 'upstream;};
                    yield Ok::<Event,Infallible>(Event::default().event(kind).data(frame.to_string()));
                }
                if ending{break 'upstream;}
            }
        }
        if !terminal{
            guard.set_outcome(RequestOutcome::Failed);
            let _=guard.settle().await;
            yield Ok::<Event,Infallible>(Event::default().event("error").data(json!({"type":"error","error":{"type":"api_error","message":"Responses stream failed or truncated"}}).to_string()));
        }
    };
    let mut resp=Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert("x-accel-buffering",HeaderValue::from_static("no"));
    resp
}

/// Native Responses uses typed event names and terminal response objects, not [DONE].
pub(super) fn responses_stream(upstream: reqwest::Response, mut guard: BillingGuard) -> Response {
    guard.set_route(&upstream);
    if let Some(bridge)=upstream.extensions().get::<relay_protocol::CodexChatBridge>().cloned() {
        return responses_converted_stream(upstream,guard,ResponsesConverter::Chat(bridge.stream()));
    }
    if let Some(bridge)=upstream.extensions().get::<relay_protocol::CodexAnthropicBridge>().cloned() {
        return responses_converted_stream(upstream,guard,ResponsesConverter::Anthropic(bridge.stream()));
    }
    let stream = async_stream::stream! {
        let mut es = upstream.bytes_stream().eventsource();
        let mut terminal = false;
        let mut repair = relay_protocol::ResponseToolRepair::default();
        while let Some(item) = es.next().await {
            let Ok(ev) = item else { break; };
            let Ok(value) = serde_json::from_str::<Value>(&ev.data) else { break; };
            let Some(kind) = value["type"].as_str().map(str::to_owned) else { break; };
            if !kind.starts_with("response.") && kind != "error" { break; }
            if kind == "error" || kind == "response.failed" {
                // Never expose upstream credentials or error payloads.
                break;
            }
            guard.observe(&value);
            let Ok(events) = repair.push(value) else { break; };
            for mut value in events {
                let Some(kind) = value["type"].as_str().map(str::to_owned) else { break; };
                strip_upstream_cost(&mut value);
                if matches!(kind.as_str(), "response.completed" | "response.incomplete") {
                    terminal = true;
                    guard.set_outcome(if kind == "response.completed" { RequestOutcome::Success } else { RequestOutcome::Incomplete });
                    if guard.settle().await.is_ok() {
                        yield Ok::<Event, Infallible>(Event::default().event(kind).data(value.to_string()));
                    } else {
                        yield Ok::<Event, Infallible>(Event::default().event("error").data(json!({"type":"error","code":"server_error","message":"stream settlement failed"}).to_string()));
                    }
                    break;
                }
                yield Ok::<Event, Infallible>(Event::default().event(kind).data(value.to_string()));
            }
            if terminal { break; }
        }
        if !terminal {
            guard.set_outcome(RequestOutcome::Failed);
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
    if value["type"]=="content_block_delta" {
        return ["text","thinking","partial_json"].iter()
            .filter_map(|k|value["delta"][*k].as_str()).map(|s|s.len() as u64).sum();
    }
    if value["type"]=="content_block_start" {
        return value.pointer("/content_block/text").and_then(Value::as_str).map_or(0,|s|s.len() as u64);
    }
    if matches!(value["type"].as_str(), Some("response.output_text.delta" | "response.function_call_arguments.delta" | "response.reasoning_summary_text.delta" | "response.reasoning_text.delta")) {
        return value["delta"].as_str().map_or(0,str::len) as u64;
    }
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

pub(super) fn strip_upstream_cost(value: &mut Value) {
    // Only protocol metadata, never recursively rewrite user tool arguments/content.
    for path in ["/usage", "/response/usage", "/data/usage"] {
        if let Some(usage) = value.pointer_mut(path).and_then(Value::as_object_mut) {
            for key in ["cost", "cost_details", "upstream_inference_cost", "total_cost", "cost_usd"] { usage.remove(key); }
        }
    }
}

fn openai_event(mut value: Value, expose_usage: bool) -> Option<Event> {
    strip_upstream_cost(&mut value);
    if !expose_usage {
        let usage_only = value["usage"].is_object() && value["choices"].as_array().is_some_and(|c| c.is_empty());
        if usage_only { return None; }
        if let Some(object) = value.as_object_mut() { object.remove("usage"); }
    }
    Some(Event::default().data(value.to_string()))
}

pub(super) fn stream_response(upstream: reqwest::Response, mut guard: BillingGuard, mode: StreamMode) -> Response {
    guard.set_route(&upstream);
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
        guard.set_outcome(if saw_done { RequestOutcome::Success } else { RequestOutcome::Failed });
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
