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

    pub(super) fn replay_principal(&self) -> Option<relay_protocol::ReplayPrincipal<'_>> {
        self.billing.as_ref().map(|b|relay_protocol::ReplayPrincipal{owner:&b.hold.username,key_id:&b.hold.key_id})
    }

    pub(super) fn set_resolved_model(&mut self, model_id: String) {
        if let Some(billing) = self.billing.as_mut() {
            billing.model_id = model_id;
        }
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
    let gemini=upstream.extensions().get::<relay_protocol::ClaudeGeminiBridge>().cloned();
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
        let content=raw.get("output").or_else(||raw.get("choices")).or_else(||raw.get("content")).or_else(||raw.get("candidates"));
        guard.usage.chars=content.map_or(0,|v|v.to_string().len() as u64);
    }
    let result=if raw.get("error").is_some() || raw["status"]=="failed" {
        Err(RelayError::UpstreamFailed("upstream response failed".into()))
    } else if let Some(bridge)=bridge {bridge.finish_json(raw)} else if let Some(bridge)=anthropic {
        if let Some(gemini)=gemini{gemini.finish_json(raw).and_then(|value|bridge.finish_json(value))}
        else{bridge.finish_json(raw)}
    } else {Ok(raw)};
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
pub(super) async fn claude_native_json(upstream:reqwest::Response,mut guard:BillingGuard)->Result<Value,RelayError>{
    guard.set_route(&upstream);
    let gemini=upstream.extensions().get::<relay_protocol::ClaudeGeminiBridge>().cloned();
    let result=match upstream.json::<Value>().await{
        Ok(raw)=>{
            guard.observe(&raw);
            if guard.usage.upstream.is_none(){
                guard.usage.chars=raw.get("output").or_else(||raw.get("candidates")).map_or(0,|v|v.to_string().len() as u64);
            }
            let status=if gemini.is_some(){Some(if raw.pointer("/candidates/0/finishReason").and_then(Value::as_str)==Some("MAX_TOKENS"){"incomplete"}else{"completed"}.to_string())}else{raw["status"].as_str().map(str::to_owned)};
            let converted=if let Some(bridge)=gemini{bridge.finish_json(raw)}else{relay_protocol::ClaudeResponsesBridge::finish_json(raw)};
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

pub(super) fn claude_gemini_stream(upstream:reqwest::Response,guard:BillingGuard)->Response{
    gemini_translated_stream(upstream,guard,None)
}
fn gemini_translated_stream(upstream:reqwest::Response,mut guard:BillingGuard,mut codex:Option<relay_protocol::CodexAnthropicStream>)->Response{
    guard.set_route(&upstream);
    let bridge=upstream.extensions().get::<relay_protocol::ClaudeGeminiBridge>().cloned();
    let stream=async_stream::stream!{
        let responses=codex.is_some();
        let mut end=None;
        let mut stopped=false;
        let mut failed=false;
        // The raw source borrows the guard; every upstream usage snapshot is
        // accounted before conversion. Scope ends before terminal settlement.
        if let Some(bridge)=bridge{
            let billing=&mut guard;
            let usage_snapshot=std::sync::Mutex::new(Value::Null);
            let usage_ref=&usage_snapshot;
            let raw=async_stream::stream!{
                let mut es=upstream.bytes_stream().eventsource();
                let mut bytes=0usize;
                let mut terminal=false;
                let mut usage=serde_json::Map::new();
                let mut text=String::new();
                let mut tool_chars=0u64;
                while let Some(item)=es.next().await{
                    let Ok(ev)=item else{yield Err(std::io::Error::other("Gemini SSE transport"));return;};
                    if ev.data.trim()=="[DONE]"{break;}
                    bytes=bytes.saturating_add(ev.data.len());
                    let Ok(mut value)=serde_json::from_str::<Value>(&ev.data) else{yield Err(std::io::Error::other("Gemini SSE JSON"));return;};
                    let Ok(finished)=relay_protocol::ClaudeGeminiBridge::validate_chunk(&value) else{yield Err(std::io::Error::other("Gemini SSE event"));return;};
                    if bytes>16*1024*1024{yield Err(std::io::Error::other("Gemini SSE budget"));return;}
                    // The native stream may emit one trailing usage-only frame.
                    if terminal&&value["candidates"].as_array().is_some_and(|a|!a.is_empty()){
                        yield Err(std::io::Error::other("Gemini event after terminal"));return;
                    }
                    terminal|=finished;
                    if let Some(metadata)=value["usageMetadata"].as_object(){
                        for name in ["promptTokenCount","totalTokenCount","cachedContentTokenCount","candidatesTokenCount","thoughtsTokenCount"]{
                            if let Some(n)=metadata.get(name).and_then(|v|v.as_u64().or_else(||v.as_str()?.parse::<u64>().ok())){
                                usage.insert(name.into(),n.into());
                            }
                        }
                        value["usageMetadata"]=Value::Object(usage.clone());
                    }
                    let measured=relay_protocol::ClaudeGeminiBridge::anthropic_usage(&value);
                    if !measured.is_null(){
                        if let Ok(mut snapshot)=usage_ref.lock(){*snapshot=measured;}
                    }
                    billing.observe(&value);
                    // The original converter handles cumulative snapshots. Match
                    // its text delta heuristic for estimated billing, and use a
                    // maximum tool snapshot rather than charging duplicates.
                    if let Some(parts)=value.pointer("/candidates/0/content/parts").and_then(Value::as_array){
                        let incoming=parts.iter().filter_map(|p|p["text"].as_str()).collect::<String>();
                        let incoming_tools=parts.iter().filter_map(|p|p.get("functionCall")).map(|f|f.to_string().len() as u64).sum::<u64>();
                        if incoming.starts_with(&text){text=incoming;}else{text.push_str(&incoming);}
                        tool_chars=tool_chars.max(incoming_tools);
                        billing.usage.chars=(text.len() as u64).saturating_add(tool_chars);
                        if billing.usage.chars>0 && billing.observation.metrics.timing.first_token_ms.is_none(){billing.observation.metrics.timing.first_token_ms=Some(billing.observation.started.elapsed().as_millis() as u64);}
                    }
                    yield Ok::<_,std::io::Error>(axum::body::Bytes::from(format!("data: {value}\n\n")));
                }
                if !terminal{yield Err(std::io::Error::other("Gemini SSE truncated"));}
            };
            let converted=bridge.stream(raw);
            futures_util::pin_mut!(converted);
            while let Some(item)=converted.next().await{
                let Ok(frame)=item else{failed=true;break;};
                let Ok(text)=std::str::from_utf8(&frame) else{failed=true;break;};
                let Some(data)=text.lines().find_map(|s|s.strip_prefix("data: ")) else{failed=true;break;};
                let Ok(mut value)=serde_json::from_str::<Value>(data) else{failed=true;break;};
                match value["type"].as_str(){
                    Some("message_delta")=>{
                        value["usage"]=usage_snapshot.lock().map(|v|v.clone()).unwrap_or(Value::Null);
                        end=Some(value);
                    },
                    Some("message_stop")=>{stopped=true;break;},
                    Some("error")|None=>{failed=true;break;},
                    Some(kind)=>{
                        let kind=kind.to_owned();
                        if kind=="message_start"{
                            value["message"]["usage"]=usage_snapshot.lock().map(|v|v.clone()).unwrap_or(Value::Null);
                            value["message"]["content"]=json!([]);
                            value["message"]["stop_reason"]=Value::Null;
                            value["message"]["stop_sequence"]=Value::Null;
                        }
                        if let Some(converter)=codex.as_mut(){
                            if kind=="content_block_start" && value["content_block"]["type"]=="tool_use"{
                                // Gemini's converter emits arguments in a later delta.
                                value["content_block"]["input"]=json!({});
                            }
                            let Ok(frames)=converter.push(&value) else{failed=true;break;};
                            for frame in frames{
                                let Some(kind)=frame["type"].as_str() else{failed=true;break;};
                                yield Ok::<Event,Infallible>(Event::default().event(kind).data(frame.to_string()));
                            }
                            if failed{break;}
                        }else{
                            yield Ok::<Event,Infallible>(Event::default().event(kind).data(value.to_string()));
                        }
                    }
                }
            }
        }
        if stopped&&!failed{
            if let Some(mut value)=end{
                if !guard.observation.metrics.usage.reported{value["usage"]=Value::Null;}
                let mut terminal_frames=vec![];
                let valid=if let Some(converter)=codex.as_mut(){
                    match converter.push(&value).and_then(|mut frames|{
                        frames.extend(converter.push(&json!({"type":"message_stop"}))?);
                        Ok(frames)
                    }){
                        Ok(frames)=>{
                            terminal_frames=frames;
                            terminal_frames.iter().any(|v|matches!(v["type"].as_str(),Some("response.completed"|"response.incomplete")))
                        }
                        Err(_)=>false
                    }
                }else{
                    terminal_frames.push(value.clone());
                    terminal_frames.push(json!({"type":"message_stop"}));
                    true
                };
                if valid{
                    guard.set_outcome(if value["delta"]["stop_reason"]=="max_tokens"{RequestOutcome::Incomplete}else{RequestOutcome::Success});
                    if guard.settle().await.is_ok(){
                        for mut frame in terminal_frames{
                            let kind=frame["type"].as_str().unwrap_or("error").to_owned();
                            if responses && matches!(kind.as_str(),"response.completed"|"response.incomplete") && !guard.observation.metrics.usage.reported{
                                frame["response"]["usage"]=Value::Null;
                            }
                            strip_upstream_cost(&mut frame);
                            yield Ok::<Event,Infallible>(Event::default().event(kind).data(frame.to_string()));
                        }
                        return;
                    }
                }
            }
        }
        guard.set_outcome(RequestOutcome::Failed);
        let _=guard.settle().await;
        let error=if responses{json!({"type":"error","code":"upstream_error","message":"Gemini stream failed or truncated"})}
            else{json!({"type":"error","error":{"type":"api_error","message":"Gemini stream failed or truncated"}})};
        yield Ok::<Event,Infallible>(Event::default().event("error").data(error.to_string()));
    };
    let mut resp=Sse::new(stream).keep_alive(KeepAlive::default()).into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL,HeaderValue::from_static("no-cache"));
    resp.headers_mut().insert("x-accel-buffering",HeaderValue::from_static("no"));
    resp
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
        if upstream.extensions().get::<relay_protocol::ClaudeGeminiBridge>().is_some(){
            return gemini_translated_stream(upstream,guard,Some(bridge.stream()));
        }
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
            for key in ["cost", "cost_details", "upstream_inference_cost", "total_cost", "cost_usd", "estimated_cost_usd"] { usage.remove(key); }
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
    let mut shape = guard.observation.metrics.route.as_ref()
        .filter(|route| route.provider == "gemini_openai")
        .map(|_| relay_protocol::GeminiChatShape::default());
    let mut repair = shape.as_ref().map(|_| relay_protocol::GeminiChatRepair::default());
    let replay = upstream.extensions().get::<relay_protocol::GeminiChatReplay>().cloned();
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
            let Ok(mut value) = serde_json::from_str::<Value>(&ev.data) else { break; };
            if value.get("error").is_some() { break; }
            guard.observe(&value);
            if let Some(shape) = shape.as_mut() {
                shape.observe(&value);
                if shape.empty_normal_stop() {
                    // Do not emit a successful stop to CC Switch for an empty
                    // response. Still consume the trailing raw usage snapshot.
                    failure = "Gemini stream returned no text or tool calls";
                    continue;
                }
            }
            if let Some(repair) = repair.as_mut() {
                if repair.repair(&mut value).is_err() {
                    failure = "invalid Gemini tool stream";
                    break;
                }
            }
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
        if let Some(shape) = shape.as_ref() {
            if shape.empty_normal_stop() {
                saw_done = false;
                failure = "Gemini stream returned no text or tool calls";
            }
            if shape.needs_diagnostic() {
                eprintln!("relay Gemini chat SSE shape: {shape:?}; done={saw_done}");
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
        if saw_done {
            if let (Some(repair),Some(replay))=(&repair,&replay) {
                if repair.save_signatures(replay).is_err() {
                    saw_done=false;
                    failure="Gemini signature provenance unavailable";
                }
            }
        }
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
