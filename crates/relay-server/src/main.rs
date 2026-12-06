use std::net::SocketAddr;
use std::path::Path;

use relay_server::{build_app, init_state, shutdown_signal};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cfg_path = std::env::var("RELAY_CONFIG").unwrap_or_else(|_| "./config/gateway.toml".into());
    let state = init_state(Path::new(&cfg_path)).await?;
    let bind = state.runtime.cfg.server.bind.clone();
    let app = build_app(state);
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    println!("lilyco-relay (MIT · Zero-Trust Rust AI Gateway) listening on http://{bind}");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use axum::Router;
    use axum::routing::post;
    use axum::response::IntoResponse;
    use relay_core::config::{
        ChannelConfig, ModelConfig, RiskSection, SecuritySection, ServerSection, StorageSection,
    };
    use relay_core::{GatewayConfig, I18nBundle, KeyIssueReq, KeyScope, ModelsCatalog};
    use relay_engine::{RelayLedger, UpstreamRouter};
    use relay_risk::RiskEngine;
    use relay_server::state::{AppState, RuntimeBundle};

    async fn spawn_mock_upstream() -> String {
        let mock = Router::new().route(
            "/chat/completions",
            post(|axum::Json(request): axum::Json<serde_json::Value>| async move {
                if request["messages"].as_array().is_some_and(|m|m.iter().any(|v|v["role"]=="user" && v["content"].to_string().contains("codex-cli-local-smoke"))) {
                    assert_eq!(request["model"],"gemini-2.5-flash");
                    assert!(request.get("client_metadata").is_none());
                    assert!(request["tools"].as_array().is_some_and(|t|!t.is_empty()));
                    let frames=[serde_json::json!({"id":"chatcmpl-fixture-cli","model":"gemini-2.5-flash","choices":[{"index":0,"delta":{"role":"assistant","content":"LOCAL_RELAY_OK"},"finish_reason":"stop"}]}),
                        serde_json::json!({"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":4}})];
                    let body=frames.iter().map(|v|format!("data: {v}\n\n")).collect::<String>()+"data: [DONE]\n\n";
                    return ([("content-type","text/event-stream")],body).into_response();
                }
                if request["messages"].as_array().is_some_and(|m|m.iter().any(|v|v["content"]=="codex-gemini-fixture")) {
                    assert_eq!(request["model"],"gemini-2.5-flash");
                    assert_eq!(request["tools"][0]["function"]["name"],"fixture__read");
                    assert!(request.get("include").is_none());
                    let frames=[serde_json::json!({"id":"fixture","model":"gemini-2.5-flash","choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":"stop"}]}),
                        serde_json::json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}})];
                    let body=frames.iter().map(|v|format!("data: {v}\n\n")).collect::<String>()+"data: [DONE]\n\n";
                    return ([("content-type","text/event-stream")],body).into_response();
                }
                if request["messages"][0]["content"] == "structured-output-fixture" {
                    assert_eq!(request["response_format"], serde_json::json!({
                        "type": "json_schema",
                        "json_schema": {
                            "name": "anthropic_output",
                            "strict": true,
                            "schema": {
                                "type": "object",
                                "properties": {"value": {"type": "boolean"}},
                                "required": ["value"],
                                "additionalProperties": false
                            }
                        }
                    }));
                    if request["stream"] == true {
                        let frames = [
                            serde_json::json!({"id":"structured-fixture","model":"gemini-2.5-flash","choices":[{"index":0,"delta":{"role":"assistant","content":"{\"value\":"}}]}),
                            serde_json::json!({"id":"structured-fixture","model":"gemini-2.5-flash","choices":[{"index":0,"delta":{"content":"true}"},"finish_reason":"stop"}]}),
                            serde_json::json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}}),
                        ];
                        let body = frames.iter().map(|v| format!("data: {v}\n\n")).collect::<String>() + "data: [DONE]\n\n";
                        return ([( "content-type", "text/event-stream")], body).into_response();
                    }
                    return axum::Json(serde_json::json!({
                        "id": "structured-fixture",
                        "choices": [{"message": {"role": "assistant", "content": "{\"value\":true}"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 12, "completion_tokens": 8}
                    })).into_response();
                }
                if request["stream"]==true && request["messages"][0]["content"]=="gemini-signed-fixture" {
                    let frames=if request["messages"].as_array().unwrap().len()>1{
                        let call=&request["messages"][1]["tool_calls"][0];
                        assert_eq!(call["id"],"call_signed");
                        assert_eq!(call["extra_content"]["google"]["thought_signature"],"fixture-upstream-signature");
                        assert_eq!(request["messages"][2]["tool_call_id"],"call_signed");
                        vec![serde_json::json!({"choices":[{"index":0,"delta":{"content":"Read complete"},"finish_reason":"stop"}]})]
                    }else{
                        vec![serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"id":"call_signed","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"fixture.txt\"}"},"extra_content":{"google":{"thought_signature":"fixture-upstream-signature"}}}]}}]}),
                            serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})]
                    };
                    let body=frames.iter().chain(std::iter::once(&serde_json::json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}}))).map(|v|format!("data: {v}\n\n")).collect::<String>()+"data: [DONE]\n\n";
                    return ([("content-type","text/event-stream")],body).into_response();
                }
                if request["stream"]==true && request["messages"][0]["content"]=="gemini-unindexed-fixture" {
                    let frames=[
                        serde_json::json!({"id":"fixture","model":"gemini-2.5-flash","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"id":"call_a","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"fixture.txt\"}"}}]},"finish_reason":"stop"}]}),
                        serde_json::json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}}),
                    ];
                    let body=frames.iter().map(|v|format!("data: {v}\n\n")).collect::<String>()+"data: [DONE]\n\n";
                    return ([("content-type","text/event-stream")],body).into_response();
                }
                if request["stream"]==true && request["messages"][0]["content"]=="gemini-empty-fixture" {
                    let frames=[
                        serde_json::json!({"id":"fixture","model":"gemini-2.5-flash","choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}),
                        serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                        serde_json::json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}}),
                    ];
                    let body=frames.iter().map(|v|format!("data: {v}\n\n")).collect::<String>()+"data: [DONE]\n\n";
                    return ([("content-type","text/event-stream")],body).into_response();
                }
                if request["stream"] == true {
                    if request["model"].as_str().is_some_and(|model| model.starts_with("gpt-")) {
                        assert_eq!(request["reasoning_effort"], "high");
                    } else {
                        assert!(request.get("reasoning_effort").is_none());
                    }
                    assert_eq!(request["stream_options"]["include_usage"], true);
                    assert_eq!(request["tools"][0]["function"]["name"], "read_file");
                    if request["messages"].as_array().unwrap().iter().any(|m| m["content"] == "disconnect") {
                        let body = axum::body::Body::from_stream(async_stream::stream! {
                            yield Ok::<_, std::convert::Infallible>("data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n");
                            std::future::pending::<()>().await;
                        });
                        return ([("content-type","text/event-stream")],body).into_response();
                    }
                    let mut frames = vec![
                        serde_json::json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_stream","type":"function","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}),
                        serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"src/lib.rs\"}"}}]},"finish_reason":"tool_calls"}]}),
                        serde_json::json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}}),
                    ].into_iter().map(|frame| format!("data: {frame}\n\n")).collect::<Vec<_>>();
                    if request["messages"][0]["content"] != "truncate" {
                        frames.push("data: [DONE]\n\n".into());
                    }
                    return ([("content-type", "text/event-stream")], frames.concat()).into_response();
                }
                if request["tools"][0]["function"]["name"] == "read_file" {
                    if request["model"].as_str().is_some_and(|model| model.starts_with("gpt-")) {
                        assert_eq!(request["reasoning_effort"], "high");
                    } else {
                        assert!(request.get("reasoning_effort").is_none());
                    }
                    let is_result = request["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool");
                    let message = if is_result {
                        let result = request["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool").unwrap();
                        assert_eq!(result["tool_call_id"], "call_mock_1");
                        assert_eq!(result["content"], "fixture contents");
                        serde_json::json!({"role":"assistant","content":"Read complete"})
                    } else {
                        serde_json::json!({"role":"assistant","content":null,"tool_calls":[{
                            "id":"call_mock_1","type":"function",
                            "function":{"name":"read_file","arguments":"{\"path\":\"src/lib.rs\"}"}
                        }]})
                    };
                    return axum::Json(serde_json::json!({
                        "id":"chatcmpl-tool-mock",
                        "choices":[{"message":message,"finish_reason":if is_result {"stop"} else {"tool_calls"}}],
                        "usage":{"prompt_tokens":12,"completion_tokens":8}
                    })).into_response();
                }
                let content = if request["messages"][0]["content"] == ysm_web::DESIGN_PROMPT
                    && request["messages"][1]["content"] != "broken design"
                {
                    serde_json::json!({
                        "name": "Smoke test",
                        "hair": "braids",
                        "outfit": "ranger",
                        "palette": {"skin":"#E9BC9F","hair":"#332326","eyes":"#478D7B","primary":"#314D42","secondary":"#50786C","accent":"#D7AD63","boots":"#43302D"},
                        "details": []
                    }).to_string()
                } else {
                    "Hello from MIT lilyco-relay!".to_string()
                };
                axum::Json(serde_json::json!({
                    "id": "chatcmpl-mock-1",
                    "choices": [{ "message": { "role": "assistant", "content": content } }],
                    "usage": { "prompt_tokens": 12, "completion_tokens": 8 }
                })).into_response()
            }),
        );
        let mock = mock.route("/responses", post(|axum::Json(request): axum::Json<serde_json::Value>| async move {
            assert_eq!(request["model"], "gemini-2.5-flash");
            if request["input"].to_string().contains("native-schema-fixture") {
                use serde_json::json;
                assert_eq!(request["text"]["format"],json!({"type":"json_schema","name":"anthropic_output","strict":true,
                    "schema":{"type":"object","properties":{"label":{"type":"string"}},"required":["label"],"additionalProperties":false}}));
                assert_eq!(request["store"],false);
                return axum::Json(json!({"id":"resp_schema","model":"gemini-2.5-flash","object":"response","status":"completed",
                    "output":[{"id":"msg_schema","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"{\"label\":\"fixture\"}","annotations":[]}]}],
                    "usage":{"input_tokens":12,"output_tokens":8}})).into_response();
            }
            if request["input"].is_array() && request["input"].to_string().contains("claude-reverse-fixture") {
                use serde_json::json;
                assert_eq!(request["store"],false);
                assert_eq!(request["max_output_tokens"],512);
                assert_eq!(request["tools"][0]["name"],"read_file");
                assert_eq!(request["parallel_tool_calls"],false);
                assert!(request.get("metadata").is_none());
                let args=r#"{"path":"fixture.txt"}"#;
                let tool=json!({"type":"function_call","id":"fc_reverse","call_id":"call_reverse","name":"read_file","arguments":args,"status":"completed"});
                let usage=json!({"input_tokens":20,"output_tokens":8,"input_tokens_details":{"cached_tokens":5,"cache_write_tokens":3}});
                let followup=request["input"].as_array().unwrap().iter().any(|i|i["type"]=="function_call_output" && i["call_id"]=="call_reverse");
                let response=json!({"id":"resp_reverse","object":"response","model":"gemini-2.5-flash","status":"completed","error":null,
                    "output":if followup{json!([{"id":"msg_reverse","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Read complete","annotations":[]}]}])}else{json!([tool])},"usage":usage});
                if request["stream"]!=true{
                    return axum::Json(response).into_response();
                }
                let mut frames=vec![
                    json!({"type":"response.created","sequence_number":0,"response":{"id":"resp_reverse","model":"gemini-2.5-flash","status":"in_progress","output":[]}}),
                    json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"function_call","id":"fc_reverse","name":"read_file","call_id":"call_reverse","arguments":"","status":"in_progress"}}),
                    json!({"type":"response.function_call_arguments.delta","sequence_number":2,"item_id":"fc_reverse","output_index":0,"delta":"{\"path\":"}),
                    json!({"type":"response.function_call_arguments.delta","sequence_number":3,"item_id":"fc_reverse","output_index":0,"delta":"\"fixture.txt\"}"}),
                    json!({"type":"response.function_call_arguments.done","sequence_number":4,"item_id":"fc_reverse","output_index":0,"arguments":args}),
                    json!({"type":"response.output_item.done","sequence_number":5,"output_index":0,"item":tool}),
                ];
                if !request["input"].to_string().contains("truncate") {
                    frames.push(json!({"type":"response.completed","sequence_number":6,"response":response}));
                }
                let body=frames.iter().map(|v|format!("event: {}\ndata: {v}\n\n",v["type"].as_str().unwrap())).collect::<String>();
                return ([("content-type","text/event-stream")],body).into_response();
            }
            if request["stream"] != true {
                return axum::Json(serde_json::json!({
                    "id":"resp_mock","object":"response","status":"completed",
                    "usage":{"input_tokens":12,"output_tokens":8},"output":[]
                })).into_response();
            }
            if request["input"] == "late-tools" {
                let added = serde_json::json!({"type":"function_call","id":"fc_1","name":"read_file","call_id":"call_1","arguments":""});
                let empty = serde_json::json!({"type":"function_call","id":"fc_1","name":"","call_id":"","arguments":""});
                let args = r#"{"path":"fixture.txt"}"#;
                let frames = [
                    serde_json::json!({"type":"response.created","sequence_number":0,"response":{"id":"resp_late","status":"in_progress"}}),
                    serde_json::json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":added}),
                    serde_json::json!({"type":"response.function_call_arguments.done","sequence_number":2,"output_index":0,"item_id":"fc_1","name":"","arguments":""}),
                    serde_json::json!({"type":"response.output_item.done","sequence_number":3,"output_index":0,"item":empty}),
                    serde_json::json!({"type":"response.function_call_arguments.delta","sequence_number":4,"output_index":0,"item_id":"fc_1","delta":args}),
                    serde_json::json!({"type":"response.completed","sequence_number":5,"response":{"id":"resp_late","status":"completed","output":[{"type":"function_call","id":"fc_1","name":"","call_id":"","arguments":args}],"usage":{"input_tokens":12,"output_tokens":8,"cost":0.01}}})
                ];
                let body = frames.iter().map(|v|format!("event: {}\ndata: {v}\n\n",v["type"].as_str().unwrap())).collect::<String>();
                return ([("content-type","text/event-stream")],body).into_response();
            }
            let start = serde_json::json!({"type":"response.created","sequence_number":0,"response":{"id":"resp_mock","status":"in_progress"}});
            let delta = serde_json::json!({"type":"response.output_text.delta","sequence_number":1,"item_id":"msg_mock","output_index":0,"content_index":0,"delta":"Hello"});
            let start = format!("event: response.created\ndata: {start}\n\n");
            let delta = format!("event: response.output_text.delta\ndata: {delta}\n\n");
            if request["input"] == "disconnect" {
                let body = axum::body::Body::from_stream(async_stream::stream! {
                    yield Ok::<_,std::convert::Infallible>(start);
                    yield Ok::<_,std::convert::Infallible>(delta);
                    std::future::pending::<()>().await;
                });
                return ([("content-type","text/event-stream")],body).into_response();
            }
            let mut body = start + &delta;
            if request["input"] != "truncate" {
                let end = serde_json::json!({"type":"response.completed","sequence_number":2,"response":{"id":"resp_mock","status":"completed","usage":{"input_tokens":12,"output_tokens":8,"input_tokens_details":{"cached_tokens":5}}}});
                body.push_str(&format!("event: response.completed\ndata: {end}\n\n"));
            }
            ([("content-type","text/event-stream")],body).into_response()
        }));
        let mock = mock.route("/messages",post(|headers:axum::http::HeaderMap,axum::Json(req):axum::Json<serde_json::Value>|async move{
            use serde_json::json;
            assert_eq!(headers["x-api-key"],"test-only-upstream");
            assert_eq!(headers["anthropic-version"],"2023-06-01");
            assert!(headers.get("authorization").is_none());
            assert_eq!(req["model"],"claude-sonnet-4-6");
            assert_eq!(req["max_tokens"],512);
            assert!(req.get("client_metadata").is_none());
            let usage=json!({"input_tokens":12,"output_tokens":8,"cache_read_input_tokens":5,"cache_creation_input_tokens":3});
            if req["stream"]!=true {
                return axum::Json(json!({"id":"msg_fixture","type":"message","role":"assistant",
                    "model":"claude-sonnet-4-6","content":[{"type":"tool_use","id":"toolu_1","name":"read_file","input":{"path":"src/lib.rs"}}],
                    "stop_reason":"tool_use","usage":usage})).into_response();
            }
            let mut frames=vec![
                json!({"type":"message_start","message":{"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[],"usage":{"input_tokens":12,"output_tokens":0,"cache_read_input_tokens":5,"cache_creation_input_tokens":3}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"src/lib.rs\"}"}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":8}})
            ];
            if !req["messages"].to_string().contains("native-truncate"){
                frames.push(json!({"type":"message_stop"}));
            }
            let body=frames.iter().map(|v|format!("event: {}\ndata: {v}\n\n",v["type"].as_str().unwrap())).collect::<String>();
            ([( "content-type","text/event-stream")],body).into_response()
        }));
        let mock=mock.route("/v1beta/models/{method}",post(|axum::extract::Path(method):axum::extract::Path<String>,headers:axum::http::HeaderMap,axum::Json(req):axum::Json<serde_json::Value>|async move{
            use serde_json::json;
            assert_eq!(headers["x-goog-api-key"],"test-only-upstream");
            assert!(headers.get("authorization").is_none());
            if req["contents"].to_string().contains("native-schema-fixture") {
                assert_eq!(req["generationConfig"]["responseMimeType"],"application/json");
                assert_eq!(req["generationConfig"]["responseJsonSchema"],json!({"type":"object","properties":{"label":{"type":"string"}},"required":["label"],"additionalProperties":false}));
                assert_eq!(method,"gemini-2.5-flash:generateContent");
                return axum::Json(json!({"responseId":"gemini_schema","modelVersion":"gemini-2.5-flash","candidates":[{"content":{"role":"model","parts":[{"text":"{\"label\":\"fixture\"}"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"totalTokenCount":20,"candidatesTokenCount":8}})).into_response();
            }
            assert_eq!(req["generationConfig"]["maxOutputTokens"],512);
            let name=req["tools"][0]["functionDeclarations"][0]["name"].as_str().unwrap();
            assert!(matches!(name,"read_file"|"fixture__read_file"));
            assert!(req.get("metadata").is_none());
            let parts=req["contents"].as_array().unwrap().iter().filter_map(|c|c["parts"].as_array()).flatten().collect::<Vec<_>>();
            let replay=parts.iter().any(|p|p["functionResponse"]["name"]==name);
            let output=if replay{json!([{"text":"Read complete"}])}else{json!([{"functionCall":{"name":name,"args":{"path":"fixture.txt"}}}])};
            let usage=json!({"promptTokenCount":20,"totalTokenCount":28,"candidatesTokenCount":8,"cachedContentTokenCount":5});
            let final_frame=json!({"responseId":"gemini_fixture","modelVersion":"gemini-2.5-flash","candidates":[{"content":{"role":"model","parts":output},"finishReason":"STOP"}],"usageMetadata":usage});
            if method=="gemini-2.5-flash:generateContent"{return axum::Json(final_frame).into_response();}
            assert_eq!(method,"gemini-2.5-flash:streamGenerateContent");
            let mut first=final_frame.clone();
            first["candidates"][0].as_object_mut().unwrap().remove("finishReason");
            first["usageMetadata"]=json!({"promptTokenCount":20,"totalTokenCount":20});
            let mut body=format!("data: {first}\n\n");
            if !req["contents"].to_string().contains("truncate"){
                let mut finished=final_frame.clone();
                finished["usageMetadata"]=json!({"totalTokenCount":28});
                body.push_str(&format!("data: {finished}\n\n"));
                let trailing=json!({"candidates":[],"usageMetadata":{"cachedContentTokenCount":5}});
                body.push_str(&format!("data: {trailing}\n\n"));
            }
            ([("content-type","text/event-stream")],body).into_response()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });
        format!("http://{addr}")
    }

    async fn spawn_test_relay() -> (SocketAddr, RelayLedger, String) {
        spawn_test_relay_with_provider("openai_compat","gemini-2.5-flash").await
    }

    fn fixture_gateway_config() -> GatewayConfig {
        GatewayConfig {
            server: ServerSection {
                bind: "127.0.0.1:0".into(),
                public_url: "http://127.0.0.1".into(),
                portal_verify_url: "http://127.0.0.1:1".into(),
                admin_key_env: "TEST_ADM".into(),
            },
            storage: StorageSection {
                db_path: ":memory:".into(),
                i18n_dir: "./config/i18n".into(),
                models_file: "./config/models.toml".into(),
                default_lang: "zh".into(),
            },
            risk: RiskSection {
                max_rpm_per_ip: 20,
                max_auth_fail_per_ip: 2,
                lockout_secs: 300,
                max_credits_per_req: 500,
            },
            security: SecuritySection {
                trusted_proxies: vec!["127.0.0.1".into()],
                blocked_ips: vec![],
                require_paid_wallet: true,
                affiliate_rate_bps: 1500,
            },
        }
    }

    async fn spawn_test_relay_with_provider(provider:&str,upstream_model:&str) -> (SocketAddr,RelayLedger,String) {
        let up_url = spawn_mock_upstream().await;
        let cfg = fixture_gateway_config();
        let catalog = ModelsCatalog {
            channels: vec![ChannelConfig {
                id: "mock-gemini".into(),
                provider: provider.into(),
                base_url: up_url.clone(),
                api_key_env: "TEST_UP_KEY_UNUSED".into(),
                weight: 100,
                enabled: true,
            }],
            models: vec![ModelConfig {
                id: "gemini-2.5-flash".into(),
                channel_id: "mock-gemini".into(),
                upstream_model: upstream_model.into(),
                input_per_m: 10,
                output_per_m: 40,
                allow_free: false,
                billing_mode: relay_core::BillingMode::Token,
                unit_credits: 0,
            }],
        };

        let ledger = RelayLedger::open(":memory:").await.unwrap();
        // Use an isolated DB-backed mock channel instead of mutating process-wide environment.
        ledger.upsert_channel(&relay_core::ChannelUpsertReq {
            id: "mock-gemini".into(),
            provider: provider.into(),
            endpoint: relay_core::ChannelEndpoint {
                name: "mock".into(),
                base_url: up_url,
                api_key: "test-only-upstream".into(),
                policy: Default::default(),
            },
            routing: relay_core::ChannelRouting {
                models: vec!["gemini-2.5-flash".into()],
                priority: 100,
                weight: 100,
                enabled: true,
            },
        }).await.unwrap();
        ledger.sync_portal_wallet("alice", 100).await.unwrap();
        let (api_key, _) = ledger
            .issue_key(
                "alice",
                &KeyIssueReq {
                    name: "prod".into(),
                    quota_limit: 100,
                    rpm_limit: 60,
                    scope: KeyScope {
                        allowed_models: vec!["gemini-2.5-flash".into()],
                        allowed_ips: String::new(),
                        expired_unix: 0,
                        group_name: "default".into(),
                    },
                },
            )
            .await
            .unwrap();

        let state = AppState {
            runtime: Arc::new(RuntimeBundle {
                cfg: cfg.clone(),
                i18n: I18nBundle::default(),
                admin_key: "adm123".into(),
                portal_client: reqwest::Client::new(),
            }),
            risk: Arc::new(RiskEngine::new(&cfg.risk, &cfg.security)),
            ledger: ledger.clone(),
            router: Arc::new(UpstreamRouter::new(catalog).unwrap()),
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                build_app(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        (addr, ledger, api_key)
    }

    #[tokio::test]
    async fn claude_tool_roundtrip_preserves_ids_and_billing() {
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        let endpoint = format!("http://{addr}/v1/messages");
        let mut request = serde_json::json!({
            "model":"gemini-2.5-flash","max_tokens":1024,
            "system":"Coding assistant","reasoning_effort":"high",
            "metadata":{"user_id":"test"},
            "tools":[{"name":"read_file","input_schema":{"type":"object","properties":{"path":{"type":"string"}}}}],
            "messages":[{"role":"user","content":"read src/lib.rs"}]
        });
        let response = client.post(&endpoint).header("x-api-key",&api_key)
            .json(&request).send().await.unwrap();
        assert_eq!(response.status(),200);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["stop_reason"],"tool_use");
        assert_eq!(body["content"][0]["id"],"call_mock_1");
        assert_eq!(body["content"][0]["input"]["path"],"src/lib.rs");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        request["messages"] = serde_json::json!([
            {"role":"user","content":"read src/lib.rs"},
            {"role":"assistant","content":body["content"]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_mock_1","content":"fixture contents"}]}
        ]);
        let response = client.post(&endpoint).header("x-api-key",&api_key)
            .json(&request).send().await.unwrap();
        assert_eq!(response.status(),200);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["content"][0]["text"],"Read complete");
        assert_eq!(body["stop_reason"],"end_turn");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
        request["injected_field"] = serde_json::json!(true);
        let response = client.post(&endpoint).header("x-api-key",&api_key)
            .json(&request).send().await.unwrap();
        assert!(response.status().is_client_error());
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
    }

    #[tokio::test]
    async fn openai_stream_tool_chunks_usage_and_truncation() {
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        let endpoint = format!("http://{addr}/v1/chat/completions");
        let mut request = serde_json::json!({
            "model":"gemini-2.5-flash","stream":true,"reasoning_effort":"high",
            "stream_options":{"include_usage":true},
            "tools":[{"type":"function","function":{"name":"read_file","parameters":{"type":"object"}}}],
            "messages":[{"role":"user","content":"read"}]
        });
        let response = client.post(&endpoint).bearer_auth(&api_key).json(&request).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert!(response.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
        let body = response.text().await.unwrap();
        assert!(body.contains("call_stream"));
        assert!(body.contains("tool_calls"));
        assert!(body.contains("prompt_tokens"));
        assert!(body.contains("[DONE]"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        request["stream_options"]["include_usage"] = serde_json::json!(false);
        let response = client.post(&endpoint).bearer_auth(&api_key).json(&request).send().await.unwrap();
        assert_eq!(response.status(),200);
        let body = response.text().await.unwrap();
        assert!(body.contains("[DONE]"));
        assert!(!body.contains("prompt_tokens"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
        request["messages"][0]["content"] = serde_json::json!("truncate");
        let response = client.post(&endpoint).bearer_auth(&api_key).json(&request).send().await.unwrap();
        assert_eq!(response.status(),200);
        let body = response.text().await.unwrap();
        assert!(body.contains("upstream stream ended before completion"));
        assert!(!body.contains("[DONE]"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,97);
        let stats = ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_requests,3);
        assert_eq!(stats.total_credits_charged,3);
    }

    #[tokio::test]
    async fn native_structured_output_reaches_upstream_and_settles_once() {
        use serde_json::json;
        for provider in ["gemini_native","openai_responses"] {
            let (addr,ledger,key)=spawn_test_relay_with_provider(provider,"gemini-2.5-flash").await;
            let response=reqwest::Client::new().post(format!("http://{addr}/v1/messages"))
                .header("x-api-key",&key).json(&json!({
                    "model":"gemini-2.5-flash","max_tokens":128,
                    "messages":[{"role":"user","content":"native-schema-fixture"}],
                    "output_config":{"format":{"type":"json_schema","schema":{
                        "type":"object","properties":{"label":{"type":"string"}},"required":["label"],"additionalProperties":false
                    }}}
                })).send().await.unwrap();
            assert_eq!(response.status(),200,"{provider}");
            let body:serde_json::Value=response.json().await.unwrap();
            let text=body["content"][0]["text"].as_str().unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(text).unwrap(),json!({"label":"fixture"}));
            assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,1);
            assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        }
    }

    #[tokio::test]
    async fn anthropic_structured_output_reaches_chat_upstream() {
        let (addr, ledger, key) =
            spawn_test_relay_with_provider("gemini_openai", "gemini-2.5-flash").await;
        let response = reqwest::Client::new()
            .post(format!("http://{addr}/v1/messages"))
            .header("x-api-key", &key)
            .json(&serde_json::json!({
                "model": "gemini-2.5-flash",
                "max_tokens": 128,
                "messages": [{"role": "user", "content": "structured-output-fixture"}],
                "output_config": {"format": {"type": "json_schema", "schema": {
                    "type": "object",
                    "properties": {"value": {"type": "boolean"}},
                    "required": ["value"],
                    "additionalProperties": false
                }}}
            }))
            .send().await.unwrap();
        assert_eq!(response.status(), 200);
        let result: serde_json::Value = response.json().await.unwrap();
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(text).unwrap(),
            serde_json::json!({"value": true}));
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests, 1);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 99);
    }

    #[tokio::test]
    async fn anthropic_structured_output_sse_preserves_schema_and_text() {
        let (addr, ledger, key) =
            spawn_test_relay_with_provider("gemini_openai", "gemini-2.5-flash").await;
        let response = reqwest::Client::new()
            .post(format!("http://{addr}/v1/messages"))
            .header("x-api-key", &key)
            .json(&serde_json::json!({
                "model": "gemini-2.5-flash", "max_tokens": 128, "stream": true,
                "messages": [{"role": "user", "content": "structured-output-fixture"}],
                "output_config": {"format": {"type": "json_schema", "schema": {
                    "type": "object",
                    "properties": {"value": {"type": "boolean"}},
                    "required": ["value"],
                    "additionalProperties": false
                }}}
            }))
            .send().await.unwrap();
        assert_eq!(response.status(), 200);
        let body = response.text().await.unwrap();
        let events = body.lines().filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        let text = events.iter()
            .filter(|e| e["type"] == "content_block_delta" && e["delta"]["type"] == "text_delta")
            .filter_map(|e| e["delta"]["text"].as_str())
            .collect::<String>();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            serde_json::json!({"value": true}));
        assert_eq!(events.iter().filter(|e| e["type"] == "message_stop").count(), 1);
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests, 1);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 99);
    }

    // Independent mock channels, zero-rate models and a synthetic scoped key.
    async fn free_fallback_fixture() -> (SocketAddr, RelayLedger, String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use serde_json::json;
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mock = Router::new()
            .route("/fixture-portal", axum::routing::get(|headers: axum::http::HeaderMap| async move {
                match headers.get("authorization").and_then(|v| v.to_str().ok()) {
                    Some("Bearer fixture-alice") => axum::Json(json!({"username":"alice","points_balance":100})).into_response(),
                    Some("Bearer fixture-bob") => axum::Json(json!({"username":"bob","points_balance":0})).into_response(),
                    _ => (axum::http::StatusCode::UNAUTHORIZED, axum::Json(json!({"ok":false}))).into_response(),
                }
            }))
            .route("/primary/chat/completions", post(|| async {
                (axum::http::StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")])
            }))
            .route("/backup/chat/completions", post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let count = count.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(body["model"], "backup-upstream");
                    if body["stream"] == true {
                        let frames = [
                            json!({"id":"fixture","model":"backup-upstream","choices":[{"index":0,"delta":{"role":"assistant","content":"fallback works"},"finish_reason":"stop"}]}),
                            json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":8}}),
                        ];
                        let wire = frames.iter().map(|v|format!("data: {v}\n\n")).collect::<String>()+"data: [DONE]\n\n";
                        return ([("content-type","text/event-stream")],wire).into_response();
                    }
                    axum::Json(json!({"id":"fixture","model":"backup-upstream","choices":[{"message":{"role":"assistant","content":"fallback works"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":8}})).into_response()
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap(); });
        let ledger = RelayLedger::open(":memory:").await.unwrap();
        let mut models = Vec::new();
        for (id, upstream) in [("primary","primary-upstream"),("backup","backup-upstream")] {
            let model = format!("free:{id}");
            ledger.upsert_channel(&relay_core::ChannelUpsertReq {
                id:id.into(),provider:"openai_compat".into(),
                endpoint:relay_core::ChannelEndpoint{name:id.into(),base_url:format!("{base}/{id}"),
                    api_key:"fixture-only".into(),policy:Default::default()},
                routing:relay_core::ChannelRouting{models:vec![model.clone()],priority:100,weight:100,enabled:true}
            }).await.unwrap();
            models.push(ModelConfig{id:model,channel_id:id.into(),upstream_model:upstream.into(),
                input_per_m:0,output_per_m:0,allow_free:true,billing_mode:relay_core::BillingMode::Token,unit_credits:0});
        }
        ledger.sync_portal_wallet("alice",100).await.unwrap();
        let (key, _) = ledger.issue_key("alice",&KeyIssueReq{name:"fallback-fixture".into(),quota_limit:100,rpm_limit:60,
            scope:KeyScope{allowed_models:vec!["free:primary".into(),"free:backup".into()],..Default::default()}}).await.unwrap();
        let mut cfg=fixture_gateway_config();
        cfg.server.portal_verify_url=format!("{base}/fixture-portal");
        let state=AppState {
            runtime:Arc::new(RuntimeBundle{cfg:cfg.clone(),i18n:I18nBundle::default(),admin_key:"fixture-admin".into(),portal_client:reqwest::Client::new()}),
            risk:Arc::new(RiskEngine::new(&cfg.risk,&cfg.security)),ledger:ledger.clone(),
            router:Arc::new(UpstreamRouter::new(ModelsCatalog{channels:vec![],models}).unwrap()),
        };
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener,build_app(state).into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });
        (addr,ledger,key,calls)
    }

    #[tokio::test]
    async fn upstream_backoff_reports_remaining_delay_without_charging() {
        for first_stream in [false, true] {
            let (addr,ledger,key,calls)=free_fallback_fixture().await;
            let url=format!("http://{addr}/v1/chat/completions");
            let client=reqwest::Client::new();
            for stream in [first_stream,!first_stream,first_stream] {
                let request=serde_json::json!({"model":"free:primary","stream":stream,"messages":[{"role":"user","content":"fixture"}]});
                let resp=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap();
                assert_eq!(resp.status(),429);
                let delay=resp.headers()["retry-after"].to_str().unwrap().parse::<u64>().unwrap();
                assert!((115..=120).contains(&delay),"{delay}");
                let body:serde_json::Value=resp.json().await.unwrap();
                assert_eq!(body["code"],"upstream_rate_limited");
            }
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),0);
            assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,3);
            assert_eq!(ledger.dashboard_stats().await.unwrap().total_credits_charged,0);
            assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,100);
        }
    }

    #[tokio::test]
    async fn model_scoped_429_passthrough_does_not_block_sibling_model_on_same_channel() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use serde_json::json;
        let hits_a = Arc::new(AtomicUsize::new(0));
        let hits_b = Arc::new(AtomicUsize::new(0));
        let count_a = hits_a.clone();
        let count_b = hits_b.clone();
        let mock = Router::new()
            .route("/shared/chat/completions", post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                let count_a = count_a.clone();
                let count_b = count_b.clone();
                async move {
                    if body["model"] == "upstream-a" {
                        count_a.fetch_add(1, Ordering::SeqCst);
                        return (axum::http::StatusCode::TOO_MANY_REQUESTS, [("retry-after", "5")]).into_response();
                    }
                    assert_eq!(body["model"], "upstream-b");
                    count_b.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({
                        "id": "fixture-b",
                        "model": "upstream-b",
                        "choices": [{"message": {"role": "assistant", "content": "sibling ok"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 4}
                    })).into_response()
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap(); });

        let ledger = RelayLedger::open(":memory:").await.unwrap();
        ledger.upsert_channel(&relay_core::ChannelUpsertReq {
            id: "shared-free".into(),
            provider: "gemini_openai".into(),
            endpoint: relay_core::ChannelEndpoint {
                name: "shared-free".into(),
                base_url: format!("{base}/shared"),
                api_key: "fixture-only".into(),
                policy: Default::default(),
            },
            routing: relay_core::ChannelRouting {
                models: vec!["free:model-a".into(), "free:model-b".into()],
                priority: 100,
                weight: 100,
                enabled: true,
            },
        }).await.unwrap();
        let models = vec![
            ModelConfig {
                id: "free:model-a".into(),
                channel_id: "shared-free".into(),
                upstream_model: "upstream-a".into(),
                input_per_m: 0,
                output_per_m: 0,
                allow_free: true,
                billing_mode: relay_core::BillingMode::Token,
                unit_credits: 0,
            },
            ModelConfig {
                id: "free:model-b".into(),
                channel_id: "shared-free".into(),
                upstream_model: "upstream-b".into(),
                input_per_m: 0,
                output_per_m: 0,
                allow_free: true,
                billing_mode: relay_core::BillingMode::Token,
                unit_credits: 0,
            },
        ];
        ledger.sync_portal_wallet("alice", 100).await.unwrap();
        let (key, _) = ledger.issue_key("alice", &KeyIssueReq {
            name: "scoped-cooldown-fixture".into(),
            quota_limit: 100,
            rpm_limit: 60,
            scope: KeyScope {
                allowed_models: vec!["free:model-a".into(), "free:model-b".into()],
                ..Default::default()
            },
        }).await.unwrap();
        let cfg = fixture_gateway_config();
        let state = AppState {
            runtime: Arc::new(RuntimeBundle {
                cfg: cfg.clone(),
                i18n: I18nBundle::default(),
                admin_key: "fixture-admin".into(),
                portal_client: reqwest::Client::new(),
            }),
            risk: Arc::new(RiskEngine::new(&cfg.risk, &cfg.security)),
            ledger: ledger.clone(),
            router: Arc::new(UpstreamRouter::new(ModelsCatalog { channels: vec![], models }).unwrap()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, build_app(state).into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}/v1/chat/completions");

        // 1. First request to free:model-a hits upstream 429 with Retry-After: 5
        let req_a = json!({"model": "free:model-a", "stream": true, "messages": [{"role": "user", "content": "hi"}]});
        let resp1 = client.post(&url).bearer_auth(&key).json(&req_a).send().await.unwrap();
        assert_eq!(resp1.status(), 429);
        let delay1 = resp1.headers()["retry-after"].to_str().unwrap().parse::<u64>().unwrap();
        assert!((4..=5).contains(&delay1), "unexpected delay1={delay1}");
        let body1: serde_json::Value = resp1.json().await.unwrap();
        assert_eq!(body1["code"], "upstream_rate_limited");
        assert_eq!(hits_a.load(Ordering::SeqCst), 1);

        // 2. Second request to free:model-a is short-circuited locally without re-hitting upstream
        let resp2 = client.post(&url).bearer_auth(&key).json(&req_a).send().await.unwrap();
        assert_eq!(resp2.status(), 429);
        let delay2 = resp2.headers()["retry-after"].to_str().unwrap().parse::<u64>().unwrap();
        assert!((1..=5).contains(&delay2), "unexpected delay2={delay2}");
        assert_eq!(hits_a.load(Ordering::SeqCst), 1);

        // 3. Sibling model free:model-b on the SAME channel still succeeds with 200 OK
        let req_b = json!({"model": "free:model-b", "messages": [{"role": "user", "content": "hi"}]});
        let resp3 = client.post(&url).bearer_auth(&key).json(&req_b).send().await.unwrap();
        assert_eq!(resp3.status(), 200);
        let body3: serde_json::Value = resp3.json().await.unwrap();
        assert_eq!(body3["choices"][0]["message"]["content"], "sibling ok");
        assert_eq!(hits_b.load(Ordering::SeqCst), 1);

        assert_eq!(ledger.dashboard_stats().await.unwrap().total_credits_charged, 0);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 100);
    }

    #[tokio::test]
    async fn free_fallback_default_disabled_then_explicit_opt_in() {
        use std::sync::atomic::Ordering;
        use serde_json::json;
        let (addr,ledger,key,calls)=free_fallback_fixture().await;
        let url=format!("http://{addr}/v1/chat/completions");
        let client=reqwest::Client::new();
        let request=json!({"model":"free:primary","messages":[{"role":"user","content":"fixture"}]});
        let record=ledger.verify_api_key(&key,"free:primary").await.unwrap().record;
        assert!(record.fallback_models.is_empty());
        let resp=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap();
        assert_eq!(resp.status(),429);
        assert!(resp.headers().contains_key("retry-after"));
        assert_eq!(calls.load(Ordering::SeqCst),0);
        let policy=relay_core::KeyFallbackReq{models:vec!["free:backup".into()]};
        assert!(ledger.set_key_fallback("bob",&record.id,&policy).await.is_err());
        assert!(ledger.set_key_fallback("alice",&record.id,&relay_core::KeyFallbackReq{models:vec!["free:outside-scope".into()]}).await.is_err());
        assert!(ledger.set_key_fallback("alice",&record.id,&relay_core::KeyFallbackReq{models:vec!["paid-model".into()]}).await.is_err());
        ledger.set_key_fallback("alice",&record.id,&policy).await.unwrap();
        assert_eq!(ledger.list_keys("alice").await.unwrap()[0].fallback_models,policy.models);
        let resp=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap();
        assert_eq!(resp.status(),200);
        let body:serde_json::Value=resp.json().await.unwrap();
        assert_eq!(body["model"],"free:backup");
        assert_eq!(body["choices"][0]["message"]["content"],"fallback works");
        assert_eq!(calls.load(Ordering::SeqCst),1);
        let stats=ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_requests,2);
        assert_eq!(stats.total_credits_charged,0);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,100);
        let logs=ledger.list_usage("alice").await.unwrap();
        assert!(logs.iter().any(|row|row.model=="free:backup" && row.completion_tokens==8));
        ledger.set_key_fallback("alice",&record.id,&relay_core::KeyFallbackReq::default()).await.unwrap();
        assert!(ledger.verify_api_key(&key,"free:primary").await.unwrap().record.fallback_models.is_empty());
    }

    #[tokio::test]
    async fn free_fallback_stream_and_structured_request_boundary() {
        use std::sync::atomic::Ordering;
        use serde_json::json;
        let (addr,ledger,key,calls)=free_fallback_fixture().await;
        let record=ledger.verify_api_key(&key,"free:primary").await.unwrap().record;
        ledger.set_key_fallback("alice",&record.id,&relay_core::KeyFallbackReq{models:vec!["free:backup".into()]}).await.unwrap();
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/chat/completions");
        let mut request=json!({"model":"free:primary","stream":true,"messages":[{"role":"user","content":"fixture"}]});
        request["response_format"]=json!({"type":"json_schema","json_schema":{"name":"fixture","schema":{"type":"object"},"strict":true}});
        let resp=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap();
        assert_eq!(resp.status(),429);
        assert!(resp.headers().contains_key("retry-after"));
        assert_eq!(calls.load(Ordering::SeqCst),0);
        request.as_object_mut().unwrap().remove("response_format");
        let resp=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap();
        assert_eq!(resp.status(),200);
        let wire=resp.text().await.unwrap();
        assert!(wire.contains("fallback works"),"{wire}");
        assert!(wire.contains("data: [DONE]"),"{wire}");
        assert_eq!(calls.load(Ordering::SeqCst),1);
        let stats=ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_requests,2);
        assert_eq!(stats.total_credits_charged,0);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,100);
        assert!(ledger.list_usage("alice").await.unwrap().iter().any(|row|row.model=="free:backup" && row.completion_tokens==8));
    }

    #[tokio::test]
    async fn free_fallback_http_policy_save_and_direct_429() {
        use serde_json::json;
        use std::sync::atomic::Ordering;
        let (addr,ledger,key,calls)=free_fallback_fixture().await;
        let record=ledger.verify_api_key(&key,"free:primary").await.unwrap().record;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/api/v1/keys/{}/fallback",record.id);
        let policy=json!({"models":["free:backup"]});
        let response=client.put(&url).bearer_auth("fixture-bob").json(&policy).send().await.unwrap();
        assert_eq!(response.status(),404);
        let response=client.put(&url).bearer_auth("fixture-alice").json(&json!({"models":["free:unknown"]})).send().await.unwrap();
        assert_eq!(response.status(),400);
        let response=client.put(&url).bearer_auth("fixture-alice").json(&policy).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert_eq!(response.json::<serde_json::Value>().await.unwrap()["fallback_models"],policy["models"]);
        let response=client.post(format!("http://{addr}/v1/chat/completions")).bearer_auth(&key)
            .json(&json!({"model":"free:primary","messages":[{"role":"user","content":"fixture"}]})).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert_eq!(response.json::<serde_json::Value>().await.unwrap()["model"],"free:backup");
        assert_eq!(calls.load(Ordering::SeqCst),1);
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,1);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,100);
        let response=client.put(&url).bearer_auth("fixture-alice").json(&json!({"models":[]})).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert!(ledger.list_keys("alice").await.unwrap()[0].fallback_models.is_empty());
    }

    #[tokio::test]
    async fn free_alias_owner_payment_error_never_uses_paid_pool() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let owner_calls=Arc::new(AtomicUsize::new(0));
        let paid_calls=Arc::new(AtomicUsize::new(0));
        let owner_count=owner_calls.clone();
        let paid_count=paid_calls.clone();
        let mock=Router::new()
            .route("/owner/chat/completions",post(move ||{
                let count=owner_count.clone();
                async move {count.fetch_add(1,Ordering::SeqCst);axum::http::StatusCode::PAYMENT_REQUIRED}
            }))
            .route("/paid/chat/completions",post(move ||{
                let count=paid_count.clone();
                async move {count.fetch_add(1,Ordering::SeqCst);axum::http::StatusCode::OK}
            }));
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url=format!("http://{}",listener.local_addr().unwrap());
        tokio::spawn(async move {axum::serve(listener,mock).await.unwrap();});
        let db=RelayLedger::open(":memory:").await.unwrap();
        for (id,provider,path) in [("owner","gemini_openai","owner"),("paid","openrouter","paid")] {
            db.upsert_channel(&relay_core::ChannelUpsertReq {
                id:id.into(),provider:provider.into(),
                endpoint:relay_core::ChannelEndpoint{name:id.into(),base_url:format!("{url}/{path}"),
                    api_key:"fixture-only".into(),policy:Default::default()},
                routing:relay_core::ChannelRouting{models:vec!["*".into()],priority:100,weight:100,enabled:true}
            }).await.unwrap();
        }
        // Deliberately use the broader lookup to verify router defense in depth.
        let pool=db.find_live_channels("free:fixture").await.unwrap();
        assert_eq!(pool.len(),2);
        let model=ModelConfig{id:"free:fixture".into(),channel_id:"owner".into(),upstream_model:"fixture".into(),
            input_per_m:0,output_per_m:0,allow_free:true,billing_mode:relay_core::BillingMode::Token,unit_credits:0};
        let router=UpstreamRouter::new(ModelsCatalog{channels:vec![],models:vec![model.clone()]}).unwrap();
        let req:relay_core::ChatReq=serde_json::from_value(serde_json::json!({"model":"free:fixture","stream":true,
            "messages":[{"role":"user","content":"fixture"}]})).unwrap();
        let err=router.open_chat_stream_with_pool(&model,&req,&pool).await.unwrap_err();
        assert!(err.to_string().contains("owner stream HTTP 402"),"{err}");
        let err=router.open_chat_stream_with_pool(&model,&req,&pool).await.unwrap_err();
        assert!(err.to_string().contains("cooling down"),"{err}");
        assert_eq!(owner_calls.load(Ordering::SeqCst),1);
        assert_eq!(paid_calls.load(Ordering::SeqCst),0);
    }

    #[tokio::test]
    async fn gemini_chat_signature_replays_through_authenticated_http() {
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_openai","gemini-2.5-flash").await;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/chat/completions");
        let mut request=serde_json::json!({"model":"gemini-2.5-flash","stream":true,
            "tools":[{"type":"function","function":{"name":"read_file","parameters":{"type":"object"}}}],
            "messages":[{"role":"user","content":"gemini-signed-fixture"}]});
        let first=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap().text().await.unwrap();
        assert!(first.contains("call_signed")&&first.contains("\"finish_reason\":\"tool_calls\"")&&first.contains("[DONE]"),"{first}");
        request["messages"].as_array_mut().unwrap().extend([
            serde_json::json!({"role":"assistant","tool_calls":[{"id":"call_signed","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"fixture.txt\"}"}}]}),
            serde_json::json!({"role":"tool","tool_call_id":"call_signed","content":"fixture result"})
        ]);
        let second=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap().text().await.unwrap();
        assert!(second.contains("Read complete")&&second.contains("[DONE]"),"{second}");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
        request["messages"][1]["tool_calls"][0]["function"]["arguments"]="{\"path\":\"tampered.txt\"}".into();
        let bad=client.post(&url).bearer_auth(&key).json(&request).send().await.unwrap();
        assert_eq!(bad.status(),400);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
    }

    #[tokio::test]
    async fn gemini_unindexed_tool_stop_is_repaired_for_both_clients() {
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_openai","gemini-2.5-flash").await;
        let client=reqwest::Client::new();
        let chat=client.post(format!("http://{addr}/v1/chat/completions"))
            .bearer_auth(&key).json(&serde_json::json!({"model":"gemini-2.5-flash","stream":true,
            "messages":[{"role":"user","content":"gemini-unindexed-fixture"}]})).send().await.unwrap();
        let body=chat.text().await.unwrap();
        let first=body.lines().filter_map(|l|l.strip_prefix("data: ")).next().unwrap();
        let v:serde_json::Value=serde_json::from_str(first).unwrap();
        assert_eq!(v["choices"][0]["delta"]["tool_calls"][0]["index"],0);
        assert_eq!(v["choices"][0]["finish_reason"],"tool_calls");
        assert!(body.contains("[DONE]"));
        let claude=client.post(format!("http://{addr}/v1/messages"))
            .header("x-api-key",&key).json(&serde_json::json!({"model":"gemini-2.5-flash","max_tokens":512,"stream":true,
            "messages":[{"role":"user","content":"gemini-unindexed-fixture"}]})).send().await.unwrap();
        let body=claude.text().await.unwrap();
        assert!(body.contains("event: content_block_start"),"{body}");
        assert!(body.contains("call_a"),"{body}");
        assert!(body.contains("\"stop_reason\":\"tool_use\""),"{body}");
        assert!(body.contains("event: message_stop"),"{body}");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
    }

    #[tokio::test]
    async fn gemini_empty_chat_stop_is_not_a_successful_completion() {
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_openai","gemini-2.5-flash").await;
        let response=reqwest::Client::new().post(format!("http://{addr}/v1/chat/completions"))
            .bearer_auth(&key).json(&serde_json::json!({"model":"gemini-2.5-flash","stream":true,
                "messages":[{"role":"user","content":"gemini-empty-fixture"}]})).send().await.unwrap();
        assert_eq!(response.status(),200);
        let body=response.text().await.unwrap();
        assert!(body.contains("Gemini stream returned no text or tool calls"),"{body}");
        assert!(!body.contains("[DONE]"),"{body}");
        assert!(!body.contains("\"finish_reason\":\"stop\""),"{body}");
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["failed"],1);
        assert_eq!(stats["summary"]["input"],12);
        assert_eq!(stats["summary"]["output"],8);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
    }

    #[tokio::test]
    async fn anthropic_sse_tool_blocks_and_billing() {
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        let response = client.post(format!("http://{addr}/v1/messages"))
            .header("x-api-key",&api_key)
            .json(&serde_json::json!({
                "model":"gemini-2.5-flash","max_tokens":512,"stream":true,
                "reasoning_effort":"high",
                "tools":[{"name":"read_file","input_schema":{"type":"object"}}],
                "messages":[{"role":"user","content":"read"}]
            })).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert!(response.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
        let body = response.text().await.unwrap();
        let names = body.lines().filter_map(|s| s.strip_prefix("event: ")).collect::<Vec<_>>();
        assert_eq!(names, ["message_start","content_block_start","content_block_delta","content_block_stop","message_delta","message_stop"]);
        let values = body.lines().filter_map(|s| s.strip_prefix("data: "))
            .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        assert_eq!(values[1]["content_block"]["id"],"call_stream");
        assert_eq!(values[2]["delta"]["partial_json"],r#"{"path":"src/lib.rs"}"#);
        assert_eq!(values[4]["delta"]["stop_reason"],"tool_use");
        assert_eq!(values[4]["usage"]["output_tokens"],8);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,1);
    }

    #[tokio::test]
    async fn disconnected_stream_settles_once() {
        use futures_util::StreamExt;
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        let response = client.post(format!("http://{addr}/v1/chat/completions"))
            .bearer_auth(&api_key)
            .json(&serde_json::json!({
                "model":"gemini-2.5-flash","stream":true,"reasoning_effort":"high",
                "tools":[{"type":"function","function":{"name":"read_file","parameters":{"type":"object"}}}],
                "messages":[{"role":"user","content":"disconnect"}]
            })).send().await.unwrap();
        assert_eq!(response.status(),200);
        let mut stream = response.bytes_stream();
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(2),stream.next())
            .await.unwrap().unwrap().unwrap();
        assert!(String::from_utf8_lossy(&chunk).contains("partial"));
        drop(stream);
        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(5),async {
            loop {
                if ledger.dashboard_stats().await.unwrap().total_requests == 1 { break; }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }).await.expect("disconnect must settle independently");
        let stats = ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_requests,1);
        assert_eq!(stats.total_credits_charged,1);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
    }

    #[tokio::test]
    async fn native_responses_repairs_late_tool_arguments_and_identity() {
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let response = reqwest::Client::new().post(format!("http://{addr}/v1/responses"))
            .bearer_auth(&api_key)
            .json(&serde_json::json!({"model":"gemini-2.5-flash","input":"late-tools","stream":true}))
            .send().await.unwrap();
        assert_eq!(response.status(),200);
        let body = response.text().await.unwrap();
        let frames = body.lines().filter_map(|s|s.strip_prefix("data: "))
            .map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        assert_eq!(frames.len(),6);
        assert_eq!(frames[2]["type"],"response.function_call_arguments.delta");
        assert_eq!(frames[3]["arguments"],r#"{"path":"fixture.txt"}"#);
        assert_eq!(frames[3]["name"],"read_file");
        assert_eq!(frames[4]["item"]["name"],"read_file");
        assert_eq!(frames[4]["item"]["call_id"],"call_1");
        assert_eq!(frames[4]["item"]["arguments"],r#"{"path":"fixture.txt"}"#);
        assert_eq!(frames[5]["response"]["output"][0]["call_id"],"call_1");
        assert!(frames[5]["response"]["usage"].get("cost").is_none());
        for (i,frame) in frames.iter().enumerate() {
            assert_eq!(frame["sequence_number"],i);
        }
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        let stats=ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_requests,1);
        assert_eq!(stats.total_prompt_tokens,12);
        assert_eq!(stats.total_completion_tokens,8);
    }

    // Optional real CLI smoke test. Isolated fake upstream and ephemeral test account.
    // Never reads the user's Codex or CC Switch login/configuration.
    #[tokio::test]
    #[ignore = "requires a locally installed Codex CLI"]
    async fn codex_cli_real_client_local_smoke() {
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_openai","gemini-2.5-flash").await;
        let root=std::env::temp_dir().join(format!("relay-codex-smoke-{}",std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let home=root.join("codex");
        std::fs::create_dir(&home).unwrap();
        let config=format!(r#"
model = "gemini-2.5-flash"
model_provider = "relay_fixture"
web_search = "disabled"
model_supports_reasoning_summaries = false
model_reasoning_summary = "none"
[model_providers.relay_fixture]
name = "Local Relay test fixture"
base_url = "http://{addr}/v1"
wire_api = "responses"
env_key = "RELAY_FIXTURE_KEY"
request_max_retries = 0
stream_max_retries = 0
"#);
        std::fs::write(home.join("config.toml"),config).unwrap();
        let mut cmd=tokio::process::Command::new("codex");
        cmd.current_dir(&root).env_clear()
            .env("PATH",std::env::var_os("PATH").unwrap())
            .env("HOME",&root).env("CODEX_HOME",&home)
            .env("RELAY_FIXTURE_KEY",key).env("LANG","C.UTF-8")
            .env("NO_PROXY","127.0.0.1,localhost")
            .kill_on_drop(true)
            .args(["exec","--skip-git-repo-check","--ephemeral","--sandbox","read-only","--color","never","codex-cli-local-smoke: reply with LOCAL_RELAY_OK"]);
        let result=tokio::time::timeout(std::time::Duration::from_secs(40),cmd.output()).await;
        std::fs::remove_dir_all(&root).unwrap();
        let output=result.expect("CLI timeout").expect("CLI execution");
        assert!(output.status.success(),"CLI failed: {}",String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("LOCAL_RELAY_OK"));
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,1);
    }

    #[tokio::test]
    async fn codex_native_gemini_namespace_replay_cache_and_truncation(){
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_native","gemini-2.5-flash").await;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/responses");
        let mut body=serde_json::json!({"model":"gemini-2.5-flash","input":"read","store":false,
            "tools":[{"type":"namespace","name":"fixture","tools":[{"type":"function","name":"read_file","parameters":{"type":"object"},"strict":false}]}]});
        let res=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap();
        let status=res.status();let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        let call=reply["output"][0].clone();
        assert_eq!(call["type"],"function_call");
        assert_eq!(call["name"],"read_file");
        assert_eq!(call["namespace"],"fixture");
        assert_eq!(serde_json::from_str::<serde_json::Value>(call["arguments"].as_str().unwrap()).unwrap()["path"],"fixture.txt");
        assert_eq!(reply["usage"]["input_tokens"],20);
        assert_eq!(reply["usage"]["input_tokens_details"]["cached_tokens"],5);
        body["input"]=serde_json::json!([{"role":"user","content":"read"},
            {"type":"function_call","call_id":call["call_id"],"name":call["name"],"namespace":call["namespace"],"arguments":call["arguments"]},
            {"type":"function_call_output","call_id":call["call_id"],"output":"fixture result"}]);
        let res=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap();
        let status=res.status();let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        assert_eq!(reply["output"][0]["content"][0]["text"],"Read complete");
        body["input"]="read".into();
        body["stream"]=true.into();
        let res=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap();
        let status=res.status();let text=res.text().await.unwrap();
        assert_eq!(status,200,"{text}");
        let frames=text.lines().filter_map(|s|s.strip_prefix("data: ")).map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        let end=frames.last().unwrap();
        assert_eq!(end["type"],"response.completed","{text}");
        assert_eq!(end["response"]["output"][0]["namespace"],"fixture");
        assert_eq!(end["response"]["usage"]["input_tokens"],20);
        assert_eq!(end["response"]["usage"]["output_tokens"],8);
        assert_eq!(end["response"]["usage"]["input_tokens_details"]["cached_tokens"],5);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,97);
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["input"],60);
        assert_eq!(stats["summary"]["output"],24);
        assert_eq!(stats["summary"]["cache_read"],15);
        body["input"]="truncate".into();
        let text=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap().text().await.unwrap();
        assert!(text.contains("event: error"),"{text}");
        assert!(!text.contains("event: response.completed"),"{text}");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
        body["stream"]=false.into();
        body["reasoning"]=serde_json::json!({"effort":"high"});
        let res=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap();
        assert_eq!(res.status(),400);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
        let res=client.post(&url).json(&body).send().await.unwrap();
        assert_eq!(res.status(),401);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
    }

    #[tokio::test]
    async fn claude_native_gemini_tools_replay_cache_and_truncation(){
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_native","gemini-2.5-flash").await;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/messages");
        let mut body=serde_json::json!({"model":"gemini-2.5-flash","max_tokens":512,"messages":[{"role":"user","content":"gemini fixture"}],
            "tools":[{"name":"read_file","input_schema":{"type":"object"}}]});
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        let status=res.status();let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        assert_eq!(reply["content"][0]["type"],"tool_use");
        assert_eq!(reply["content"][0]["input"]["path"],"fixture.txt");
        assert_eq!(reply["usage"]["input_tokens"],15);
        assert_eq!(reply["usage"]["cache_read_input_tokens"],5);
        let id=reply["content"][0]["id"].clone();
        body["messages"].as_array_mut().unwrap().extend([
            serde_json::json!({"role":"assistant","content":reply["content"]}),
            serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"fixture result"}]})
        ]);
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        let status=res.status();let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        assert_eq!(reply["content"][0]["text"],"Read complete");
        body["messages"]=serde_json::json!([{"role":"user","content":"gemini fixture"}]);
        body["stream"]=true.into();
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        let status=res.status();let text=res.text().await.unwrap();
        assert_eq!(status,200,"{text}");
        let frames=text.lines().filter_map(|s|s.strip_prefix("data: ")).map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        assert_eq!(frames.last().unwrap()["type"],"message_stop","{text}");
        let args=frames.iter().filter_map(|v|v["delta"]["partial_json"].as_str()).collect::<String>();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&args).unwrap()["path"],"fixture.txt");
        let end=frames.iter().find(|v|v["type"]=="message_delta").unwrap();
        assert_eq!(end["usage"]["input_tokens"],15);
        assert_eq!(end["usage"]["output_tokens"],8);
        assert_eq!(end["usage"]["cache_read_input_tokens"],5);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,97);
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["input"],60);
        assert_eq!(stats["summary"]["output"],24);
        assert_eq!(stats["summary"]["cache_read"],15);
        body["messages"][0]["content"]="truncate".into();
        let text=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap().text().await.unwrap();
        assert!(text.contains("event: error"),"{text}");
        assert!(!text.contains("event: message_stop"),"{text}");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
    }

    #[tokio::test]
    async fn claude_responses_only_tools_replay_cache_and_truncation(){
        let (addr,ledger,key)=spawn_test_relay_with_provider("openai_responses","gemini-2.5-flash").await;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/messages");
        let mut body=serde_json::json!({"model":"gemini-2.5-flash","max_tokens":512,"messages":[{"role":"user","content":"claude-reverse-fixture"}],
            "tools":[{"name":"read_file","input_schema":{"type":"object"}}],"tool_choice":{"type":"auto","disable_parallel_tool_use":true}});
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        let status=res.status();let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        assert_eq!(reply["content"][0]["type"],"tool_use");
        assert_eq!(reply["content"][0]["id"],"call_reverse");
        assert_eq!(reply["content"][0]["input"]["path"],"fixture.txt");
        assert_eq!(reply["usage"]["input_tokens"],12);
        assert_eq!(reply["usage"]["cache_read_input_tokens"],5);
        assert_eq!(reply["usage"]["cache_creation_input_tokens"],3);
        assert_eq!(reply["stop_reason"],"tool_use");
        body["messages"].as_array_mut().unwrap().extend([
            serde_json::json!({"role":"assistant","content":reply["content"]}),
            serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"call_reverse","content":"fixture result"}]})
        ]);
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        let status=res.status();let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        assert_eq!(reply["content"][0]["text"],"Read complete");
        body["messages"]=serde_json::json!([{"role":"user","content":"claude-reverse-fixture"}]);
        body["stream"]=true.into();
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        let status=res.status();let text=res.text().await.unwrap();
        assert_eq!(status,200,"{text}");
        let frames=text.lines().filter_map(|s|s.strip_prefix("data: ")).map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        assert_eq!(frames.last().unwrap()["type"],"message_stop","{text}");
        let args=frames.iter().filter_map(|v|v["delta"]["partial_json"].as_str()).collect::<String>();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&args).unwrap()["path"],"fixture.txt");
        let end=frames.iter().find(|v|v["type"]=="message_delta").unwrap();
        assert_eq!(end["usage"]["input_tokens"],12);
        assert_eq!(end["usage"]["output_tokens"],8);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,97);
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["input"],60);
        assert_eq!(stats["summary"]["output"],24);
        assert_eq!(stats["summary"]["cache_read"],15);
        assert_eq!(stats["summary"]["cache_write"],9);
        body["messages"][0]["content"]="claude-reverse-fixture truncate".into();
        let text=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap().text().await.unwrap();
        assert!(text.contains("event: error"),"{text}");
        assert!(!text.contains("event: message_stop"),"{text}");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["failed"],1);
        body["stream"]=false.into();
        body["stop_sequences"]=serde_json::json!(["stop"]);
        let res=client.post(&url).header("x-api-key",&key).json(&body).send().await.unwrap();
        assert_eq!(res.status(),400);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
        let res=client.post(&url).json(&body).send().await.unwrap();
        assert_eq!(res.status(),401);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
    }

    #[tokio::test]
    async fn native_anthropic_responses_tools_cache_and_truncation(){
        let (addr,ledger,key)=spawn_test_relay_with_provider("anthropic_native","claude-sonnet-4-6").await;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/responses");
        let mut body=serde_json::json!({"model":"gemini-2.5-flash","input":"read",
            "store":false,"tools":[{"type":"function","name":"read_file","parameters":{"type":"object"}}]});
        let res=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap();
        let status=res.status();
        let data:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{data}");
        assert_eq!(data["output"][0]["call_id"],"toolu_1");
        assert_eq!(data["usage"]["input_tokens"],20);
        assert_eq!(data["usage"]["input_tokens_details"]["cached_tokens"],5);
        body["stream"]=true.into();
        let res=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap();
        let status=res.status();
        let text=res.text().await.unwrap();
        assert_eq!(status,200,"{text}");
        let frames=text.lines().filter_map(|s|s.strip_prefix("data: ")).map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        assert!(frames.iter().any(|v|v["type"]=="response.function_call_arguments.delta"));
        let last=frames.last().unwrap();
        assert_eq!(last["type"],"response.completed","{text}");
        assert_eq!(last["response"]["output"][0]["arguments"],r#"{"path":"src/lib.rs"}"#);
        assert_eq!(last["response"]["usage"]["input_tokens"],20);
        assert_eq!(last["response"]["usage"]["output_tokens"],8);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["input"],40);
        assert_eq!(stats["summary"]["output"],16);
        assert_eq!(stats["summary"]["cache_read"],10);
        assert_eq!(stats["summary"]["cache_write"],6);
        assert_eq!(stats["summary"]["successful"],2);
        body["input"]="native-truncate".into();
        let text=client.post(&url).bearer_auth(&key).json(&body).send().await.unwrap().text().await.unwrap();
        assert!(text.contains("event: error"));
        assert!(!text.contains("event: response.completed"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,97);
        let stats=ledger.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(stats["summary"]["failed"],1);
    }

    #[tokio::test]
    async fn gemini_openai_responses_uses_chat_converter() {
        let (addr,ledger,key)=spawn_test_relay_with_provider("gemini_openai","gemini-2.5-flash").await;
        let res=reqwest::Client::new().post(format!("http://{addr}/v1/responses")).bearer_auth(&key)
            .json(&serde_json::json!({"model":"gemini-2.5-flash","input":"codex-gemini-fixture","stream":true,
                "store":false,"reasoning":{},"include":["reasoning.encrypted_content"],"prompt_cache_key":"fixture",
                "client_metadata":{"session_id":"fixture"},"tools":[{"type":"namespace","name":"fixture",
                "tools":[{"type":"function","name":"read","parameters":{"type":"object"},"strict":false}]}]}))
            .send().await.unwrap();
        let status=res.status();
        let text=res.text().await.unwrap();
        assert_eq!(status,200,"{text}");
        assert!(text.contains("event: response.completed"),"{text}");
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,1);
    }

    #[tokio::test]
    async fn chat_only_responses_tools_and_billing() {
        let (addr,ledger,api_key)=spawn_test_relay_with_provider("openai_chat","gpt-5").await;
        let client=reqwest::Client::new();
        let url=format!("http://{addr}/v1/responses");
        let mut body=serde_json::json!({
            "model":"gemini-2.5-flash","input":"read src/lib.rs","store":false,
            "reasoning":{"effort":"high"},
            "tools":[{"type":"function","name":"read_file","parameters":{"type":"object"}}]
        });
        let res=client.post(&url).bearer_auth(&api_key).json(&body).send().await.unwrap();
        let status=res.status();
        let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        let call=&reply["output"][0];
        assert_eq!(call["type"],"function_call");
        assert_eq!(call["call_id"],"call_mock_1");
        assert_eq!(call["name"],"read_file");
        assert_eq!(reply["usage"]["input_tokens"],12);
        body["input"]=serde_json::json!([
            {"type":"message","role":"user","content":"read src/lib.rs"},
            call,
            {"type":"function_call_output","call_id":"call_mock_1","output":"fixture contents"}
        ]);
        let res=client.post(&url).bearer_auth(&api_key).json(&body).send().await.unwrap();
        let status=res.status();
        let reply:serde_json::Value=res.json().await.unwrap();
        assert_eq!(status,200,"{reply}");
        assert_eq!(reply["output"][0]["content"][0]["text"],"Read complete");
        body["input"]="read".into();
        body["stream"]=true.into();
        let res=client.post(&url).bearer_auth(&api_key).json(&body).send().await.unwrap();
        assert_eq!(res.status(),200);
        let text=res.text().await.unwrap();
        let frames=text.lines().filter_map(|s|s.strip_prefix("data: ")).map(|s|serde_json::from_str::<serde_json::Value>(s).unwrap()).collect::<Vec<_>>();
        assert!(frames.iter().any(|v|v["type"]=="response.function_call_arguments.delta"));
        let last=frames.last().unwrap();
        assert_eq!(last["type"],"response.completed");
        assert_eq!(last["response"]["output"][0]["call_id"],"call_stream");
        assert_eq!(last["response"]["output"][0]["arguments"],r#"{"path":"src/lib.rs"}"#);
        assert_eq!(last["response"]["usage"]["input_tokens"],12);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,97);
        let stats=ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_requests,3);
        assert_eq!(stats.total_prompt_tokens,36);
        assert_eq!(stats.total_completion_tokens,24);
        body["input"]="truncate".into();
        let res=client.post(&url).bearer_auth(&api_key).json(&body).send().await.unwrap();
        let text=res.text().await.unwrap();
        assert!(text.contains("event: error"));
        assert!(!text.contains("event: response.completed"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,96);
    }

    #[tokio::test]
    async fn native_responses_stream_terminal_and_truncation() {
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        let endpoint = format!("http://{addr}/v1/responses");
        let mut req = serde_json::json!({"model":"gemini-2.5-flash","input":"hello","stream":true});
        let response = client.post(&endpoint).bearer_auth(&api_key).json(&req).send().await.unwrap();
        assert_eq!(response.status(),200);
        assert!(response.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
        let body = response.text().await.unwrap();
        assert!(body.contains("event: response.created"));
        assert!(body.contains("event: response.output_text.delta"));
        assert!(body.contains("event: response.completed"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        let stats = ledger.dashboard_stats().await.unwrap();
        assert_eq!(stats.total_prompt_tokens,12);
        assert_eq!(stats.total_completion_tokens,8);
        req["input"] = serde_json::json!("truncate");
        let response = client.post(&endpoint).bearer_auth(&api_key).json(&req).send().await.unwrap();
        let body = response.text().await.unwrap();
        assert!(body.contains("event: error"));
        assert!(!body.contains("event: response.completed"));
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,98);
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,2);
    }

    #[tokio::test]
    async fn native_responses_disconnect_settles_once() {
        use futures_util::StreamExt;
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        let response = client.post(format!("http://{addr}/v1/responses")).bearer_auth(&api_key)
            .json(&serde_json::json!({"model":"gemini-2.5-flash","input":"disconnect","stream":true}))
            .send().await.unwrap();
        assert_eq!(response.status(),200);
        let mut stream = response.bytes_stream();
        tokio::time::timeout(std::time::Duration::from_secs(2),async {
            let mut output = String::new();
            while let Some(chunk) = stream.next().await {
                output.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
                if output.contains("response.output_text.delta") { return; }
            }
            panic!("missing Responses delta");
        }).await.unwrap();
        drop(stream);
        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(5),async {
            loop {
                if ledger.dashboard_stats().await.unwrap().total_requests == 1 { break; }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }).await.unwrap();
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits,99);
        assert_eq!(ledger.dashboard_stats().await.unwrap().total_requests,1);
    }

    #[tokio::test]
    async fn full_e2e_openai_anthropic_risk_and_zero_trust() {
        let (addr, ledger, api_key) = spawn_test_relay().await;
        let client = reqwest::Client::new();
        // 1. OpenAI chat completion succeeds & charges exactly 1 credit
        let r1 = client
            .post(format!("http://{addr}/v1/chat/completions"))
            .bearer_auth(&api_key)
            .json(&serde_json::json!({
                "model": "gemini-2.5-flash",
                "messages": [{"role": "user", "content": "ping"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), 200);
        let j1: serde_json::Value = r1.json().await.unwrap();
        assert_eq!(j1["choices"][0]["message"]["content"], "Hello from MIT lilyco-relay!");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 99);

        // 2. Anthropic /v1/messages (Claude Code) succeeds & charges 1 credit
        let r2 = client
            .post(format!("http://{addr}/v1/messages"))
            .header("x-api-key", &api_key)
            .json(&serde_json::json!({
                "model": "gemini-2.5-flash",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": "ping"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), 200);
        let j2: serde_json::Value = r2.json().await.unwrap();
        assert_eq!(j2["content"][0]["text"], "Hello from MIT lilyco-relay!");
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 98);

        let generated = client
            .post(format!("http://{addr}/v1/ysm/generations"))
            .bearer_auth(&api_key)
            .json(&serde_json::json!({"model":"gemini-2.5-flash","prompt":"A blocky forest traveller"}))
            .send()
            .await
            .unwrap();
        let generated_status = generated.status();
        let generated_headers = generated.headers().clone();
        let bytes = generated.bytes().await.unwrap();
        assert_eq!(generated_status, 200, "YSM response body: {}", String::from_utf8_lossy(&bytes));
        assert_eq!(generated_headers["content-type"], "application/zip");
        assert!(bytes.starts_with(b"PK\x03\x04"));
        assert!(bytes.windows(b"textures/default.png".len()).any(|w| w == b"textures/default.png"));
        assert!(bytes.windows(b"renders/turnaround.png".len()).any(|w| w == b"renders/turnaround.png"));

        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 97);
        let invalid_design = client
            .post(format!("http://{addr}/v1/ysm/generations"))
            .bearer_auth(&api_key)
            .json(&serde_json::json!({"model":"gemini-2.5-flash","prompt":"broken design"}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid_design.status(), 502);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 97);

        // 3. Zero-trust unknown field injection rejected with 422/400
        let r_bad = client
            .post(format!("http://{addr}/v1/chat/completions"))
            .bearer_auth(&api_key)
            .json(&serde_json::json!({
                "model": "gemini-2.5-flash",
                "messages": [{"role": "user", "content": "hi"}],
                "injected_field": true
            }))
            .send()
            .await
            .unwrap();
        assert!(r_bad.status().is_client_error());

        // 4. Brute-force invalid auth from spoofed-free client IP locks out attacker IP!
        for _ in 0..2 {
            let rf = client
                .post(format!("http://{addr}/v1/chat/completions"))
                .header("x-forwarded-for", "203.0.113.99")
                .bearer_auth("sk-l42-wrong")
                .json(&serde_json::json!({
                    "model": "gemini-2.5-flash",
                    "messages": [{"role": "user", "content": "hi"}]
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(rf.status(), 401);
        }
        let r_locked = client
            .post(format!("http://{addr}/v1/chat/completions"))
            .header("x-forwarded-for", "203.0.113.99")
            .bearer_auth(&api_key)
            .json(&serde_json::json!({
                "model": "gemini-2.5-flash",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_locked.status(), 403);
    }

    #[tokio::test]
    async fn gemini_decisions_passthrough_billing_validation_and_scoped_429() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use axum::response::IntoResponse;
        use serde_json::json;

        let paid_hits = Arc::new(AtomicUsize::new(0));
        let free_hits = Arc::new(AtomicUsize::new(0));
        let sibling_hits = Arc::new(AtomicUsize::new(0));
        let ph = paid_hits.clone();
        let fh = free_hits.clone();
        let sh = sibling_hits.clone();

        let mock = axum::Router::new()
            .route(
                "/v1beta/decisions",
                axum::routing::post(
                    move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<serde_json::Value>| {
                        let ph = ph.clone();
                        let fh = fh.clone();
                        async move {
                            assert_eq!(body["model"], "gemini-decision-1");
                            let key = headers
                                .get("x-goog-api-key")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("");
                            if key == "free-upstream-key" {
                                fh.fetch_add(1, Ordering::SeqCst);
                                return axum::Json(json!({
                                    "answers": {
                                        "angry": { "type": "noul", "noul": 0.914, "confidence": 0.914 }
                                    },
                                    "usage": {
                                        "total_tokens": 208,
                                        "total_input_tokens": 208,
                                        "total_output_tokens": 0
                                    }
                                }))
                                .into_response();
                            }
                            assert_eq!(key, "paid-upstream-key");
                            let hit = ph.fetch_add(1, Ordering::SeqCst);
                            if hit == 1 {
                                return (
                                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                                    [("retry-after", "7")],
                                    axum::Json(json!({"error": {"code": 429, "message": "rate limited"}})),
                                )
                                    .into_response();
                            }
                            axum::Json(json!({
                                "answers": {
                                    "dept": {
                                        "type": "choice",
                                        "choice": "billing",
                                        "confidence": 0.992,
                                        "probabilities": { "billing": 0.992, "other": 0.008 }
                                    },
                                    "angry": { "type": "noul", "noul": 0.914, "confidence": 0.914 },
                                    "urgency": {
                                        "type": "score",
                                        "score": 1.503,
                                        "confidence": 0.553,
                                        "legend": { "0": "low", "1": "medium", "2": "high" }
                                    }
                                },
                                "usage": {
                                    "total_tokens": 400000,
                                    "total_input_tokens": 400000,
                                    "total_output_tokens": 0,
                                    "estimated_cost_usd": 0.04
                                }
                            }))
                            .into_response()
                        }
                    },
                ),
            )
            .route(
                "/v1beta/models/gemini-2.5-flash:generateContent",
                axum::routing::post(move || {
                    let sh = sh.clone();
                    async move {
                        sh.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "candidates": [{"content": {"parts": [{"text": "sibling ok"}]}}],
                            "usageMetadata": {"promptTokenCount": 10, "totalTokenCount": 15}
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap(); });

        let ledger = RelayLedger::open(":memory:").await.unwrap();
        ledger
            .upsert_channel(&relay_core::ChannelUpsertReq {
                id: "gemini-aistudio".into(),
                provider: "gemini_openai".into(),
                endpoint: relay_core::ChannelEndpoint {
                    name: "Gemini Paid".into(),
                    base_url: format!("{base}/v1beta/openai"),
                    api_key: "paid-upstream-key".into(),
                    policy: Default::default(),
                },
                routing: relay_core::ChannelRouting {
                    models: vec!["gemini-decision-1".into(), "gemini-2.5-flash".into()],
                    priority: 100,
                    weight: 100,
                    enabled: true,
                },
            })
            .await
            .unwrap();
        ledger
            .upsert_channel(&relay_core::ChannelUpsertReq {
                id: "gemini-aistudio-free".into(),
                provider: "gemini_openai".into(),
                endpoint: relay_core::ChannelEndpoint {
                    name: "Gemini Free".into(),
                    base_url: format!("{base}/v1beta/openai"),
                    api_key: "free-upstream-key".into(),
                    policy: Default::default(),
                },
                routing: relay_core::ChannelRouting {
                    models: vec!["free:gemini-decision-1".into()],
                    priority: 95,
                    weight: 95,
                    enabled: true,
                },
            })
            .await
            .unwrap();

        let models = vec![
            ModelConfig {
                id: "gemini-decision-1".into(),
                channel_id: "gemini-aistudio".into(),
                upstream_model: "gemini-decision-1".into(),
                input_per_m: 5,
                output_per_m: 0,
                allow_free: false,
                billing_mode: relay_core::BillingMode::Token,
                unit_credits: 0,
            },
            ModelConfig {
                id: "free:gemini-decision-1".into(),
                channel_id: "gemini-aistudio-free".into(),
                upstream_model: "gemini-decision-1".into(),
                input_per_m: 0,
                output_per_m: 0,
                allow_free: true,
                billing_mode: relay_core::BillingMode::Token,
                unit_credits: 0,
            },
            ModelConfig {
                id: "gemini-2.5-flash".into(),
                channel_id: "gemini-aistudio".into(),
                upstream_model: "gemini-2.5-flash".into(),
                input_per_m: 10,
                output_per_m: 40,
                allow_free: false,
                billing_mode: relay_core::BillingMode::Token,
                unit_credits: 0,
            },
        ];

        ledger.sync_portal_wallet("alice", 100).await.unwrap();
        let (key, _) = ledger
            .issue_key(
                "alice",
                &KeyIssueReq {
                    name: "decisions-fixture".into(),
                    quota_limit: 500,
                    rpm_limit: 60,
                    scope: KeyScope {
                        allowed_models: vec![
                            "gemini-decision-1".into(),
                            "free:gemini-decision-1".into(),
                            "gemini-2.5-flash".into(),
                        ],
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap();

        let cfg = fixture_gateway_config();
        let state = AppState {
            runtime: Arc::new(RuntimeBundle {
                cfg: cfg.clone(),
                i18n: I18nBundle::default(),
                admin_key: "fixture-admin".into(),
                portal_client: reqwest::Client::new(),
            }),
            risk: Arc::new(RiskEngine::new(&cfg.risk, &cfg.security)),
            ledger: ledger.clone(),
            router: Arc::new(UpstreamRouter::new(ModelsCatalog { channels: vec![], models }).unwrap()),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                build_app(state).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}/v1beta/decisions");

        // 1. Paid decision request with x-goog-api-key bills input-only tokens and strips upstream cost
        let paid_body = json!({
            "model": "gemini-decision-1",
            "input": "My card was charged twice for the same order.",
            "questions": {
                "dept": {
                    "type": "choice",
                    "instructions": "Which team should handle this ticket?",
                    "criteria": { "billing": "Payments/refunds", "other": "" }
                },
                "angry": { "type": "noul", "instructions": "Is the customer upset?" },
                "urgency": {
                    "type": "score",
                    "instructions": "How urgent?",
                    "criteria": ["low", "medium", "high"]
                }
            }
        });
        let r1 = client
            .post(&url)
            .header("x-goog-api-key", &key)
            .json(&paid_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), 200);
        let j1: serde_json::Value = r1.json().await.unwrap();
        assert_eq!(j1["answers"]["dept"]["choice"], "billing");
        assert!(j1["usage"].get("estimated_cost_usd").is_none());
        assert_eq!(paid_hits.load(Ordering::SeqCst), 1);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 98);
        let usage_logs = ledger.list_usage("alice").await.unwrap();
        assert_eq!(usage_logs[0].prompt_tokens, 400_000);
        assert_eq!(usage_logs[0].completion_tokens, 0);
        assert_eq!(usage_logs[0].credits_charged, 2);

        // 2. Free alias rewrites upstream model to gemini-decision-1 and stays on free channel at 0 credits
        let free_body = json!({
            "model": "free:gemini-decision-1",
            "input": "Package looks damaged.",
            "questions": { "angry": { "type": "noul", "instructions": "Is the customer upset?" } }
        });
        let r2 = client
            .post(&url)
            .bearer_auth(&key)
            .json(&free_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), 200);
        assert_eq!(free_hits.load(Ordering::SeqCst), 1);
        assert_eq!(paid_hits.load(Ordering::SeqCst), 1);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 98);

        // 3. Zero-trust validation rejects unknown fields and bad score criteria before upstream
        let r_unknown = client
            .post(&url)
            .header("x-goog-api-key", &key)
            .json(&json!({
                "model": "gemini-decision-1",
                "input": "hello",
                "questions": { "ok": { "type": "noul", "instructions": "Valid?" } },
                "injected_field": true
            }))
            .send()
            .await
            .unwrap();
        assert!(r_unknown.status().is_client_error());

        let r_bad_score = client
            .post(&url)
            .header("x-goog-api-key", &key)
            .json(&json!({
                "model": "gemini-decision-1",
                "input": "hello",
                "questions": {
                    "urgency": {
                        "type": "score",
                        "instructions": "How urgent?",
                        "criteria": { "0": "low", "1": "high" }
                    }
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad_score.status(), 400);
        assert_eq!(paid_hits.load(Ordering::SeqCst), 1);

        // 4. Upstream 429 passes through Retry-After, refunds pre-hold, and cools only gemini-decision-1
        let r_429 = client
            .post(&url)
            .header("x-goog-api-key", &key)
            .json(&paid_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r_429.status(), 429);
        let delay = r_429.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!((6..=7).contains(&delay), "unexpected delay={delay}");
        let j_429: serde_json::Value = r_429.json().await.unwrap();
        assert_eq!(j_429["code"], "upstream_rate_limited");
        assert_eq!(paid_hits.load(Ordering::SeqCst), 2);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 98);

        // Cooled request short-circuits without hitting upstream again
        let r_cooled = client
            .post(&url)
            .header("x-goog-api-key", &key)
            .json(&paid_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r_cooled.status(), 429);
        assert_eq!(paid_hits.load(Ordering::SeqCst), 2);
        assert_eq!(ledger.get_wallet("alice").await.unwrap().paid_credits, 98);

        // Sibling model on the SAME gemini-aistudio channel still succeeds
        let r_sibling = client
            .post(format!("http://{addr}/v1beta/models/gemini-2.5-flash:generateContent"))
            .header("x-goog-api-key", &key)
            .json(&json!({"contents": [{"parts": [{"text": "hi"}]}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_sibling.status(), 200);
        assert_eq!(sibling_hits.load(Ordering::SeqCst), 1);
    }
}
