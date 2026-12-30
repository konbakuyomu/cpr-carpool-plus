use super::*;
use gateway_plugin_sdk::call::middleware::{BODY_READ_METHOD, MiddlewareBodyFrame};

async fn send(
    host: &mut Host,
    id: u64,
    stage: Stage,
    transport: &str,
    model: &str,
    provider: &str,
) {
    let attempt = stage == Stage::Attempt;
    let account = attempt.then(|| "account".to_string());
    let context = CallContext {
        request: None,
        call_id: id,
        instance_id: "i".into(),
        generation: 1,
        incarnation: "test".into(),
        stage,
        timeout_ms: 3000,
        resource_stream: false,
        resource_scope_id: format!("scope-{id}"),
        request_id: Some("r".into()),
        attempt_id: attempt.then(|| format!("a{id}")),
        account_id: account.clone(),
        credential_revision: attempt.then_some(1),
    };
    let mut params = request(&[]);
    params["model"] = json!(model);
    params["operation"] = json!("generate");
    params["transport"] = json!(transport);
    let mut payload = vec![];
    if attempt {
        params["body_omitted"] = json!(false);
        params["mount"] = json!("attempt");
        params["attempt_index"] = json!(id / 2);
        params["provider"] = json!(provider);
        params["account_id"] = json!(account);
        params["settings"] = Value::Null;
        payload=serde_json::to_vec(&json!({"model":model,
            "input":[{"type":"reasoning","content":null,"encrypted_content":"opaque"}],
            "include":["reasoning.encrypted_content","output.encrypted_content"],
            "tools":[{"type":"custom","name":"apply_patch"},{"type":"web_search","external_web_access":false}]})).unwrap();
    }
    write_frame(
        &mut host.io,
        &Frame {
            message: Message::Call {
                id,
                method: HANDLE_METHOD.into(),
                context,
                params,
            },
            payload,
        },
    )
    .await
    .unwrap();
    write_frame(
        &mut host.io,
        &Frame::control(Message::Credit {
            id,
            bytes: 65536,
            frames: 10,
        }),
    )
    .await
    .unwrap();
}

async fn result(host: &mut Host, id: u64, result: Value, payload: Vec<u8>) {
    write_frame(
        &mut host.io,
        &Frame {
            message: Message::Result { id, result },
            payload,
        },
    )
    .await
    .unwrap();
}

// The same registered SDK process receives a nested attempt while request.next
// is suspended. Simulate one discarded attempt, then a successful one.
async fn round(transport: &str, model: &str, provider: &str) {
    let mut host = Host::start().await;
    let grok = provider == "xai" && model.starts_with("grok-");
    let framing = if transport == "http_sse" {
        "sse_event"
    } else {
        "json_document"
    };
    let mut outer = None;
    let mut alias = Value::Null;
    let mut count = 0;
    let mut frames = 0;
    let mut authorized = 0;
    send(&mut host, 1, Stage::Request, transport, model, provider).await;
    loop {
        let frame = read_frame(&mut host.io).await.unwrap();
        match frame.message {
            Message::Suspend { .. } | Message::CallbackConsumed { .. } => {}
            Message::Resume { id, epoch } => write_frame(
                &mut host.io,
                &Frame::control(Message::Resumed { id, epoch }),
            )
            .await
            .unwrap(),
            Message::Callback {
                id, method, params, ..
            } if method == STATE_GET => {
                authorized += 1;
                assert_eq!(params["namespace"], "members");
                let member = host.member.clone();
                result(
                    &mut host,
                    id,
                    json!({"record":{"value":member,"version":1,"schema_version":1}}),
                    vec![],
                )
                .await;
            }
            Message::Callback {
                id, method, params, ..
            } if method == NEXT_METHOD && outer.is_none() => {
                assert_eq!(params["body"], "preserve");
                assert_eq!(params["settings"]["fast_mode"], "disabled");
                outer = Some(id);
                send(&mut host, 3, Stage::Attempt, transport, model, provider).await;
            }
            Message::Callback {
                id, method, params, ..
            } if method == NEXT_METHOD => {
                count += 1;
                assert!(params["settings"].is_null());
                if grok {
                    assert_eq!(params["body"], "replace");
                    let body: Value = serde_json::from_slice(&frame.payload).unwrap();
                    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
                    assert_eq!(
                        body["input"][0],
                        json!({"type":"reasoning","content":[],"encrypted_content":"opaque"})
                    );
                    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
                    assert_eq!(body["tools"][0]["type"], "function");
                    alias = body["tools"][0]["name"].clone();
                } else {
                    assert_eq!(params["body"], "preserve");
                    assert!(frame.payload.is_empty());
                }
                result(&mut host,id,json!({"status":200,"protocol":"openai","response":"raw","body":{"handle":"provider","framing":framing}}),vec![]).await;
            }
            Message::Result {
                id: 3 | 5,
                result: res,
            } => {
                assert_eq!(res["body"]["kind"], "pass_through");
                if count == 1 {
                    send(&mut host, 5, Stage::Attempt, transport, model, provider).await;
                } else {
                    result(&mut host,outer.unwrap(),json!({"status":200,"protocol":"openai","response":"encoded","body":{"handle":"client","framing":framing}}),vec![]).await;
                }
            }
            Message::Result { id: 1, result: res } => {
                if !grok {
                    assert_eq!(res["body"]["kind"], "pass_through");
                    assert!(res["header_mutations"].as_array().is_none_or(Vec::is_empty));
                    break;
                }
                assert_eq!(res["body"]["kind"], "stream");
                assert_eq!(res["body"]["framing"], framing);
                assert_eq!(res["header_mutations"][0]["name"], "x-carpool-tool-limit");
            }
            Message::Callback {
                id, method, params, ..
            } if method == BODY_READ_METHOD => {
                assert_eq!(params["handle"], "client");
                let eof = frames > 0;
                let item = json!({"type":"function_call","name":alias,"arguments":"{\"input\":\"fixture\"}","call_id":"call","id":"item"});
                let resp = json!({"id":"resp","output":[item],"usage":{"total_tokens":42}});
                let event = json!({"type":"response.completed","response":resp});
                let payload = if eof {
                    vec![]
                } else {
                    match transport {
                        "http_json" => resp.to_string().into_bytes(),
                        "http_sse" => {
                            format!("event: response.completed\ndata: {event}\n\n").into_bytes()
                        }
                        _ => event.to_string().into_bytes(),
                    }
                };
                frames += 1;
                result(&mut host,id,json!({"eof":eof,"source_id":if eof{0}else{1},"framing":framing,"terminal":!eof}),payload).await;
            }
            Message::Stream { id: 1, .. } => {
                let mapped = MiddlewareBodyFrame::decode(&frame.payload).unwrap();
                assert_eq!(mapped.source_id(), 1);
                let body = String::from_utf8(mapped.payload).unwrap();
                assert!(
                    body.contains("custom_tool_call") && body.contains("\"input\":\"fixture\"")
                );
                assert!(
                    body.contains("\"call_id\":\"call\"") && body.contains("\"total_tokens\":42")
                );
                assert!(!body.contains("cpr_custom_"));
            }
            Message::End { id: 1, error: None } => {
                assert_eq!(frames, 2);
                break;
            }
            Message::End { error: None, .. } => {}
            other => panic!("unexpected frame {other:?}"),
        }
    }
    assert_eq!(count, 2);
    assert_eq!(authorized, 1);
}

#[tokio::test]
async fn sdk_real_mounts_preserve_gpt_restore_grok_and_do_not_reauthorize_retries() {
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        for transport in ["http_sse", "web_socket", "http_json"] {
            for model in cpr_carpool_plus::grok::MODELS {
                round(transport, model, "xai").await;
            }
            round(transport, "gpt-6.2-sol", "openai").await;
            round(transport, "grok-4.7", "openai").await;
        }
    })
    .await
    .unwrap();
}
