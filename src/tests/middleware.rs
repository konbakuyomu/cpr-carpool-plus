mod bridge;

use super::{
    Config, Manifest, PROTOCOL_VERSION, Stage, Value, json, lines, member, plugin, pool,
    schedule_request,
};
use gateway_plugin_sdk::{
    CallContext, ErrorCode, Frame, Handshake, Message, PluginFault, RequestContext,
    call::{
        data::CLIENT_VERIFY,
        host::{AFFINITY_LOOKUP, STATE_GET},
        middleware::{HANDLE_METHOD, MiddlewareHeader, NEXT_METHOD},
    },
    client::{PluginSession, SessionConfig, read_frame, write_frame},
};
use std::sync::Arc;
use tokio::io::DuplexStream;

fn h(name: &str, value: &str) -> MiddlewareHeader {
    MiddlewareHeader {
        name: name.into(),
        value: value.as_bytes().to_vec(),
    }
}

fn http(uri: &str, headers: &[MiddlewareHeader]) -> Value {
    json!({"request_id":"r","settings_sources":null,"call_id":"http",
        "request":{"method":"POST","uri":uri,"version":"HTTP/1.1","settings":null,
        "headers":headers,"body":{"kind":"handle","handle":"untouched"}}})
}

fn request(headers: &[MiddlewareHeader]) -> Value {
    json!({"body_omitted":true,"request_id":"r","settings_sources":null,"settings":{"fast_mode":null},
        "client_key_id":"k","account_group_ids":["a","b","c"],"mount":"request","operation":"responses",
        "protocol":"openai","endpoint":"/v1/responses","transport":"web_socket","account_relation":"unknown","headers":headers})
}

// 通过 SDK 的双向帧观察实际 next 与回调，未声明的正文读取会直接使测试失败。
struct Host {
    io: DuplexStream,
    id: u64,
    member: Value,
    keys: Vec<Value>,
    accounts: Vec<Value>,
    fail_second_page: bool,
    index_conflicts: u8,
    fail_page_write: bool,
    journal_writes: usize,
    catalog_rows: Option<Value>,
    lines: Value,
    offline: bool,
    verified: usize,
    next: Option<Value>,
    source: Option<String>,
    records: std::collections::BTreeMap<(String, String), (Value, u64)>,
    response: Vec<u8>,
    scans: Vec<Value>,
    identity: String,
    at: i64,
}

impl Host {
    async fn start() -> Self {
        Self::configured(json!({})).await
    }
    async fn configured(extra: Value) -> Self {
        let (mut io, peer) = tokio::io::duplex(65536);
        let (reader, writer) = tokio::io::split(peer);
        let manifest = Manifest::from_author_slice(include_bytes!("../../plugin.json")).unwrap();
        let mut handshake = Handshake {
            protocol_version: PROTOCOL_VERSION,
            artifact_sha256: "0".repeat(64),
            plugin_id: manifest.plugin_id().unwrap(),
            instance_id: "i".into(),
            generation: 1,
            incarnation: "test".into(),
            configuration: json!({"edgeAuthSecret":"fixture","trustedInternalSources":["local"]}),
            contributes: manifest.contributes,
        };
        handshake
            .configuration
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        write_frame(&mut io, &Frame::control(Message::Hello { handshake }))
            .await
            .unwrap();
        let session = PluginSession::accept(reader, writer, SessionConfig::default())
            .await
            .unwrap();
        let config: Config =
            serde_json::from_value(session.handshake().configuration.clone()).unwrap();
        tokio::spawn(session.run(plugin(config).unwrap()));
        assert!(matches!(
            read_frame(&mut io).await.unwrap().message,
            Message::Ready { .. }
        ));
        Self {
            io,
            records: Default::default(),
            response: vec![],
            scans: vec![],
            identity: "first".into(),
            at: crate::handlers::now_ms() - 1000,
            id: 1,
            member: member(),
            keys: vec![
                json!({"id":"k","name":"已登记","enabled":true}),
                json!({"id":"new","name":"待登记","enabled":true}),
            ],
            accounts: vec![
                json!({"account_id":"one","name":"甲","provider_id":"p","group_ids":["a","z"],"enabled":true,"updated_at_ms":1}),
                json!({"account_id":"two","name":"乙","provider_id":"p","group_ids":["b","d"],"enabled":true,"updated_at_ms":1}),
            ],
            fail_second_page: false,
            index_conflicts: 0,
            fail_page_write: false,
            journal_writes: 0,
            catalog_rows: None,
            lines: lines(),
            offline: false,
            verified: 0,
            next: None,
            source: Some("local".into()),
        }
    }

    async fn call(&mut self, stage: Stage, params: Value, original: &[MiddlewareHeader]) -> Value {
        let id = self.id;
        self.id += 2;
        self.next = None;
        let mut catalog = None;
        let context = CallContext {
            request: Some(Arc::new(RequestContext {
                method: "POST".into(),
                uri: "/v1/responses".into(),
                http_version: "HTTP/1.1".into(),
                headers: original.to_vec(),
                peer_addr: None,
                client_ip: self.source.clone(),
            })),
            call_id: id,
            instance_id: "i".into(),
            generation: 1,
            incarnation: "test".into(),
            stage,
            timeout_ms: 1500,
            resource_stream: false,
            resource_scope_id: format!("scope-{id}"),
            request_id: Some("r".into()),
            attempt_id: None,
            account_id: None,
            credential_revision: None,
        };
        let method = if stage == Stage::Management {
            "management.handle"
        } else if stage == Stage::Registration {
            "management.register"
        } else if stage == Stage::Maintenance {
            "plugin.reconcile"
        } else if stage == Stage::Observation {
            "observer.observe"
        } else if stage == Stage::Scheduling {
            "policy.schedule_account"
        } else {
            HANDLE_METHOD
        };
        let (params, payload) = if stage == Stage::Management {
            (
                params["request"].clone(),
                serde_json::to_vec(&params["edit"]).unwrap(),
            )
        } else {
            (params, vec![])
        };
        write_frame(
            &mut self.io,
            &Frame {
                message: Message::Call {
                    id,
                    method: method.into(),
                    context,
                    params,
                },
                payload,
            },
        )
        .await
        .unwrap();
        if matches!(stage, Stage::Request | Stage::Http) {
            write_frame(
                &mut self.io,
                &Frame::control(Message::Credit {
                    id,
                    bytes: 65536,
                    frames: 1,
                }),
            )
            .await
            .unwrap();
        }
        loop {
            let frame = read_frame(&mut self.io).await.unwrap();
            let reply = match frame.message {
                Message::Result {
                    id: response_id,
                    result,
                } => {
                    assert_eq!(id, response_id);
                    self.response = frame.payload;
                    return result;
                }
                Message::Suspend { .. }
                | Message::CallbackConsumed { .. }
                | Message::End { error: None, .. } => continue,
                Message::Resume { id, epoch } => Frame::control(Message::Resumed { id, epoch }),
                Message::Callback {
                    id, method, params, ..
                } => {
                    assert_ne!(params["namespace"], "pricing");
                    let result = match method.as_str() {
                        STATE_GET if self.offline => {
                            write_frame(
                                &mut self.io,
                                &Frame::control(Message::Error {
                                    id,
                                    error: PluginFault::new(ErrorCode::Fault, "offline"),
                                }),
                            )
                            .await
                            .unwrap();
                            continue;
                        }
                        "host.state.delete" => {
                            let k = (
                                params["namespace"].as_str().unwrap().to_string(),
                                params["key"].as_str().unwrap().to_string(),
                            );
                            let (_, rev) = self.records.remove(&k).unwrap();
                            assert_eq!(params["expected_version"], rev);
                            if k.0 == "members" && k.1 == "k" {
                                self.member = Value::Null;
                            }
                            json!({"deleted":true})
                        }
                        "host.state.put" => {
                            let k = (
                                params["namespace"].as_str().unwrap().to_string(),
                                params["key"].as_str().unwrap().to_string(),
                            );
                            if k.0 == "ledgers" && k.1.starts_with("usage.") {
                                assert!(
                                    serde_json::to_vec(&params["value"]).unwrap().len() <= 262144
                                );
                                assert_eq!(
                                    params["expected_version"].as_u64(),
                                    self.records.get(&k).map(|(_, v)| *v)
                                );
                                if self.fail_page_write && k.1.matches('.').count() > 4 {
                                    write_frame(
                                        &mut self.io,
                                        &Frame::control(Message::Error {
                                            id,
                                            error: PluginFault::new(
                                                ErrorCode::Capacity,
                                                "capacity",
                                            ),
                                        }),
                                    )
                                    .await
                                    .unwrap();
                                    continue;
                                }
                                self.journal_writes += 1;
                            }
                            if k.0 == "ledgers" && k.1 == "index" && self.index_conflicts > 0 {
                                let (_, version) = self.records.get_mut(&k).unwrap();
                                assert_eq!(params["expected_version"], *version);
                                *version += 1;
                                self.index_conflicts -= 1;
                                write_frame(
                                    &mut self.io,
                                    &Frame::control(Message::Error {
                                        id,
                                        error: PluginFault::new(
                                            ErrorCode::Conflict,
                                            "index changed",
                                        ),
                                    }),
                                )
                                .await
                                .unwrap();
                                continue;
                            }
                            let ver = params["expected_version"].as_u64().unwrap_or(0) + 1;
                            self.records.insert(k, (params["value"].clone(), ver));
                            json!({"version":ver})
                        }
                        "host.auth.list" => {
                            assert_eq!(params, json!({}));
                            let _query: Value = serde_json::from_slice(&frame.payload).unwrap();
                            let data = json!({"accounts":[{"account_id":"one","provider_id":if self.catalog_rows.is_some(){"xai"}else{"p"},"name":"test","upstream_user_id":self.identity,
                            "credential_revision":1,"plan_type":"pro","authentication_kind":"oauth","enabled":true,
                            "credential_state":"valid","has_refresh_token":true}]});
                            write_frame(
                                &mut self.io,
                                &Frame {
                                    message: Message::Result {
                                        id,
                                        result: json!({}),
                                    },
                                    payload: serde_json::to_vec(&data).unwrap(),
                                },
                            )
                            .await
                            .unwrap();
                            continue;
                        }
                        "host.keys.list" => json!({"keys":self.keys}),
                        "host.data.accounts.list"
                        | "host.data.keys.get"
                        | "host.data.quota.details"
                        | "host.data.quota.history" => {
                            let reset = self.at + crate::ledger::WEEK;
                            let query: Value = serde_json::from_slice(&frame.payload).unwrap();
                            let data = if method.ends_with("accounts.list") {
                                if query["cursor"].is_null() && self.accounts.len() > 1 {
                                    json!({"schema_version":1,"accounts":self.accounts[..1],"next_cursor":"second"})
                                } else if query["cursor"] == "second" {
                                    if self.fail_second_page {
                                        write_frame(
                                            &mut self.io,
                                            &Frame::control(Message::Error {
                                                id,
                                                error: PluginFault::new(
                                                    ErrorCode::Fault,
                                                    "account page unavailable",
                                                ),
                                            }),
                                        )
                                        .await
                                        .unwrap();
                                        continue;
                                    }
                                    json!({"schema_version":1,"accounts":self.accounts[1..]})
                                } else {
                                    json!({"schema_version":1,"accounts":self.accounts})
                                }
                            } else if method.ends_with("keys.get") {
                                let Some(key) =
                                    self.keys.iter().find(|k| k["id"] == query["client_key_id"])
                                else {
                                    write_frame(
                                        &mut self.io,
                                        &Frame::control(Message::Error {
                                            id,
                                            error: PluginFault::new(
                                                ErrorCode::Rejected,
                                                "key not found",
                                            ),
                                        }),
                                    )
                                    .await
                                    .unwrap();
                                    continue;
                                };
                                json!({"schema_version":1,"client_key_id":key["id"],"enabled":key["enabled"],"group_ids":["a"]})
                            } else if method.ends_with("details") && query["account_id"] != "one" {
                                Value::Null
                            } else if method.ends_with("details") {
                                json!({"schema_version":1,"account_id":"one","observed_at_ms":self.at,"limit_reached":false,
                                    "windows":[{"key":"week","group":"test","label":"test","window_seconds":604800,"used_percent":2.,
                                    "reset_at_ms":reset,"limit_reached":false}]})
                            } else {
                                let mut samples = vec![];
                                if query["start_ms"].as_i64().unwrap() <= self.at - 10 {
                                    samples.push(json!({"observed_at_ms":self.at-10,"reset_at_ms":reset,"used_percent":0.}));
                                }
                                json!({"schema_version":1,"samples":samples})
                            };
                            write_frame(
                                &mut self.io,
                                &Frame {
                                    message: Message::Result {
                                        id,
                                        result: json!({}),
                                    },
                                    payload: serde_json::to_vec(&data).unwrap(),
                                },
                            )
                            .await
                            .unwrap();
                            continue;
                        }
                        "host.usage.records.scan" => {
                            let query: gateway_plugin_sdk::call::services::usage::ScanUsageRecords =
                                serde_json::from_slice(&frame.payload).unwrap();
                            let f = query.filter.records;
                            let items: Vec<_> = self
                                .scans
                                .iter()
                                .filter(|item| {
                                    let d = &item["value"]["data"];
                                    let at = d["started_at_ms"].as_i64().unwrap();
                                    (f.start_ms..f.end_ms).contains(&at)
                                        && f.client_key_ref
                                            .as_deref()
                                            .is_none_or(|key| d["client_key_ref"] == key)
                                        && f.model
                                            .as_deref()
                                            .is_none_or(|model| d["model"] == model)
                                })
                                .collect();
                            let batch = json!({"reader":null,"batch":{"observation":{"generated_at_ms":1,"analytics":null,"total_groups":null},"items":items,"complete":true}});
                            write_frame(
                                &mut self.io,
                                &Frame {
                                    message: Message::Result {
                                        id,
                                        result: json!({}),
                                    },
                                    payload: serde_json::to_vec(&batch).unwrap(),
                                },
                            )
                            .await
                            .unwrap();
                            continue;
                        }
                        STATE_GET => {
                            let key = (
                                params["namespace"].as_str().unwrap().to_string(),
                                params["key"].as_str().unwrap().to_string(),
                            );
                            if let Some((value, version)) = self.records.get(&key) {
                                json!({"record":{"value":value,"version":version,"schema_version":1}})
                            } else {
                                let value = match (
                                    params["namespace"].as_str().unwrap(),
                                    params["key"].as_str().unwrap(),
                                ) {
                                    ("members", "k") => self.member.clone(),
                                    ("lines", "registry") => self.lines.clone(),
                                    ("pools", "a") => pool("one"),
                                    ("pools", "b") => pool("two"),
                                    ("pools", "c") => pool("three"),
                                    _ => Value::Null,
                                };
                                if value.is_null() {
                                    json!({"record":null})
                                } else {
                                    json!({"record":{"value":value,"version":1,"schema_version":1}})
                                }
                            }
                        }
                        CLIENT_VERIFY => {
                            self.verified += 1;
                            let verify: Value = serde_json::from_slice(&frame.payload).unwrap();
                            let key_id = if verify["authorization"] == "Bearer other" {
                                "other"
                            } else {
                                "k"
                            };
                            write_frame(
                                &mut self.io,
                                &Frame {
                                    message: Message::Result {
                                        id,
                                        result: json!({}),
                                    },
                                    payload: serde_json::to_vec(&json!({"client_key_id":key_id}))
                                        .unwrap(),
                                },
                            )
                            .await
                            .unwrap();
                            continue;
                        }
                        AFFINITY_LOOKUP => {
                            assert_eq!(params["key"], "session");
                            json!({"account_id":null})
                        }
                        NEXT_METHOD
                            if stage == Stage::Http
                                && params["uri"] == "/v1/models?client_version=0.180.0" =>
                        {
                            assert!(frame.payload.is_empty());
                            self.next = Some(params);
                            catalog = Some(self.catalog_rows.clone().unwrap_or_else(||json!({"models":[
                                {"slug":"test-code","display_name":"Test Code","visibility":"list","supported_in_api":true,
                                 "base_instructions":"private","supported_reasoning_levels":[{"effort":"high"},{"effort":"ultra"},{"effort":"persistent"}],
                                 "default_reasoning_level":"high","context_window":272000,"input_modalities":["text","image"],"supports_parallel_tool_calls":true},
                                {"slug":"test-code","visibility":"list","supported_in_api":true},
                                {"slug":"ccs-internal","visibility":"list","supported_in_api":true},
                                {"slug":"hidden","visibility":"hide","supported_in_api":true},
                                {"slug":"disabled","visibility":"list","supported_in_api":false}
                            ]})));
                            json!({"status":200,"version":"HTTP/1.1","headers":[],
                                "body":{"kind":"handle","handle":"catalog"},"session":false})
                        }
                        "host.http.body_read" if params["handle"] == "catalog" => {
                            if let Some(data) = catalog.take() {
                                write_frame(
                                    &mut self.io,
                                    &Frame {
                                        message: Message::Result {
                                            id,
                                            result: json!({"eof":false}),
                                        },
                                        payload: serde_json::to_vec(&data).unwrap(),
                                    },
                                )
                                .await
                                .unwrap();
                                continue;
                            }
                            json!({"eof":true})
                        }
                        NEXT_METHOD => {
                            assert!(frame.payload.is_empty());
                            self.next = Some(params);
                            if stage == Stage::Http {
                                json!({"status":200,"version":"HTTP/1.1","headers":[],"body":{"kind":"empty"},"session":false})
                            } else {
                                json!({"status":200,"protocol":"openai","response":"passed"})
                            }
                        }
                        _ => panic!("unexpected callback {method}"),
                    };
                    Frame::control(Message::Result { id, result })
                }
                Message::Error {
                    id: response_id,
                    error,
                } if stage == Stage::Request => {
                    assert_eq!(id, response_id);
                    assert!(self.next.is_none());
                    return json!({"fault":error});
                }
                Message::Error { error, .. } if self.fail_second_page || self.fail_page_write => {
                    return json!({"error":error.message});
                }
                Message::Error { error, .. } => panic!("SDK error {error:?}"),
                other => panic!("unexpected frame {other:?}"),
            };
            write_frame(&mut self.io, &reply).await.unwrap();
        }
    }
}

#[tokio::test]
async fn fleet_headers_removed_twice_without_reading_body() {
    let mut host = Host::start().await;
    let headers = [
        h("X-Fleet-Line", "route"),
        h("x-fleet-edge-secret", "fixture"),
        h("X-Fleet-Custom", "a"),
        h("x-fLEET-custom", "b"),
        h("accept", "ok"),
    ];
    host.call(Stage::Http, http("/v1/responses", &headers), &headers)
        .await;
    let next = host.next.as_ref().unwrap();
    assert_eq!(next["headers"], json!([h("accept", "ok")]));
    assert_eq!(next["body"], json!({"kind":"handle","handle":"untouched"}));
    host.call(Stage::Request, request(&headers), &headers).await;
    let next = host.next.as_ref().unwrap();
    assert_eq!(next["body"], "preserve");
    assert_eq!(next["settings"]["fast_mode"], "disabled");
    let mutations = next["header_mutations"].as_array().unwrap();
    assert_eq!(mutations.len(), 3);
    for name in ["X-Fleet-Line", "x-fleet-edge-secret", "X-Fleet-Custom"] {
        assert!(mutations.contains(&json!({"operation":"remove","name":name})));
    }
}

#[tokio::test]
async fn websocket_rechecks_original_line_each_round() {
    let mut host = Host::start().await;
    let original = [h("X-Fleet-Line", "route")];
    for _ in 0..2 {
        let result = host.call(Stage::Request, request(&[]), &original).await;
        assert_eq!(result["response"], "passed");
    }
    host.member["line_grants"]["route"]["enabled"] = json!(false);
    let result = host.call(Stage::Request, request(&[]), &original).await;
    assert_eq!(result["fault"]["code"], json!(ErrorCode::Rejected));
    assert!(host.next.is_none());
}

#[tokio::test]
async fn request_faults_across_protocols_and_transports() {
    let mut host = Host::start().await;
    for protocol in ["openai", "xai"] {
        for transport in ["http_json", "http_sse", "web_socket"] {
            let mut req = request(&[]);
            req["protocol"] = json!(protocol);
            req["transport"] = json!(transport);
            host.member["enabled"] = json!(false);
            host.offline = false;
            let denied = host.call(Stage::Request, req.clone(), &[]).await;
            assert_eq!(denied["fault"]["code"], json!(ErrorCode::Rejected));
            host.member["enabled"] = json!(true);
            host.offline = true;
            let offline = host.call(Stage::Request, req, &[]).await;
            assert_eq!(offline["fault"]["code"], json!(ErrorCode::Capacity));
        }
    }
}

#[tokio::test]
async fn group_member_and_header_gates() {
    let mut host = Host::start().await;
    let mut empty = request(&[]);
    empty["account_group_ids"] = json!([]);
    assert_eq!(
        host.call(Stage::Request, empty, &[]).await["fault"]["code"],
        "rejected"
    );
    let mut unknown = request(&[]);
    unknown["client_key_id"] = json!("unknown");
    assert_eq!(
        host.call(Stage::Request, unknown, &[]).await["fault"]["code"],
        "rejected"
    );
    for name in ["x-fleet-line", "session_id", "conversation_id"] {
        let headers = [h(name, "a"), h(name, "b")];
        let result = host.call(Stage::Request, request(&[]), &headers).await;
        assert_eq!(result["fault"]["code"], "rejected");
    }
}

#[tokio::test]
async fn edge_rejects_before_verify() {
    let mut host = Host::start().await;
    let uri = "/internal/edge-auth?line=route";
    for bad in [
        "",
        " Basic a",
        "Basic a",
        " Bearer a",
        "Bearer a ",
        "Bearer  a",
        "Bearer a\tb",
        "Bearer a,b",
        "Bearer ",
    ] {
        let headers = [h("x-fleet-edge-secret", "fixture"), h("Authorization", bad)];
        assert_eq!(
            host.call(Stage::Http, http(uri, &headers), &[]).await["status"],
            401
        );
    }
    let secret = h("x-fleet-edge-secret", "fixture");
    let auth = h("Authorization", "Bearer test");
    for headers in [
        vec![secret.clone()],
        vec![secret, auth.clone(), h("authorization", "Bearer test")],
        vec![h("x-fleet-edge-secret", "wrong"), auth],
    ] {
        assert_eq!(
            host.call(Stage::Http, http(uri, &headers), &[]).await["status"],
            401
        );
    }
    assert_eq!(host.verified, 0);
}

#[tokio::test]
async fn edge_ready_identity_and_dynamic_lines_and_members() {
    let mut host = Host::start().await;
    let headers = [
        h("x-fleet-edge-secret", "fixture"),
        h("Authorization", "Bearer test"),
    ];
    let ready = http("/internal/edge-auth?mode=public-ready", &headers[..1]);
    let verified = h("X-Fleet-Edge-Verified", "1");
    let result = host.call(Stage::Http, ready.clone(), &[]).await;
    assert_eq!(result["status"], 204);
    assert_eq!(result["headers"], json!([verified]));
    assert_eq!(host.verified, 0);
    let auth = http("/internal/edge-auth?line=route", &headers);
    let result = host.call(Stage::Http, auth.clone(), &[]).await;
    assert_eq!(result["status"], 204);
    assert_eq!(
        result["headers"],
        json!([verified, h("X-Fleet-Edge-User", "k")])
    );
    host.lines["lines"]["route"]["maintenance"] = json!(true);
    assert_eq!(
        host.call(Stage::Http, auth.clone(), &[]).await["status"],
        403
    );
    host.lines["lines"] = json!({});
    assert_eq!(
        host.call(Stage::Http, auth.clone(), &[]).await["status"],
        403
    );
    host.lines = lines();
    host.member = Value::Null;
    assert_eq!(
        host.call(Stage::Http, auth.clone(), &[]).await["status"],
        403
    );
    host.member = member();
    assert_eq!(
        host.call(Stage::Http, auth.clone(), &[]).await["status"],
        204
    );
    host.source = None;
    assert_eq!(
        host.call(Stage::Http, auth.clone(), &[]).await["status"],
        403
    );
    host.source = Some("local".into());
    host.offline = true;
    assert_eq!(host.call(Stage::Http, auth, &[]).await["status"], 503);
    assert_eq!(host.call(Stage::Http, ready, &[]).await["status"], 503);
}

#[tokio::test]
async fn edge_line_header_and_expired_grant() {
    let mut host = Host::start().await;
    let auth = http(
        "/internal/edge-auth",
        &[
            h("x-fleet-edge-secret", "fixture"),
            h("Authorization", "Bearer test"),
            h("X-Fleet-Line", "route"),
        ],
    );
    assert_eq!(
        host.call(Stage::Http, auth.clone(), &[]).await["status"],
        204
    );
    host.member["line_grants"]["route"]["expires_at_ms"] = json!(0);
    assert_eq!(host.call(Stage::Http, auth, &[]).await["status"], 403);
}

#[tokio::test]
async fn usage_assets_are_local() {
    let mut host = Host::start().await;
    for path in [
        "/carpool-usage",
        "/carpool-usage/app.css",
        "/carpool-usage/app.js",
        "/carpool-usage/history.js",
    ] {
        let mut req = http(path, &[]);
        req["request"]["method"] = json!("GET");
        let result = host.call(Stage::Http, req, &[]).await;
        assert!(!host.response.is_empty());
        assert_eq!(result["status"], 200);
        assert!(host.next.is_none());
    }
}

#[tokio::test]
async fn portal_history_endpoints_and_isolation() {
    use crate::ledger::DAY;

    fn get(path: &str, headers: &[MiddlewareHeader]) -> Value {
        let mut req = http(&format!("/carpool-usage/api/{path}"), headers);
        req["request"]["method"] = json!("GET");
        req
    }
    async fn read(host: &mut Host, cookie: &str, path: &str) -> Value {
        let result = host
            .call(Stage::Http, get(path, &[h("cookie", cookie)]), &[])
            .await;
        assert_eq!(result["status"], 200, "{path}");
        let body = std::str::from_utf8(&host.response).unwrap();
        for denied in [
            "account_ref",
            "routing_group_refs",
            "routing_scope",
            "user_agent",
            "other_member",
            "private-data",
        ] {
            assert!(!body.contains(denied), "{path}: {denied}");
        }
        serde_json::from_str(body).unwrap()
    }

    let mut host = Host::configured(json!({"sessionCookieSecret":"test-signature"})).await;
    for path in ["stats", "ledger", "heatmap", "records"] {
        assert_eq!(
            host.call(Stage::Http, get(path, &[]), &[]).await["status"],
            401
        );
    }
    let login = http(
        "/carpool-usage/api/login",
        &[h("Authorization", "Bearer test")],
    );
    let result = host.call(Stage::Http, login, &[]).await;
    assert_eq!(result["status"], 204);
    let header: MiddlewareHeader = serde_json::from_value(result["headers"][0].clone()).unwrap();
    let raw = String::from_utf8(header.value).unwrap();
    let cookie = raw.split(';').next().unwrap();
    let at = host.at;
    // 让样本落在当地中午，避免测试跨过当地零点。
    let offset = at.rem_euclid(DAY) / 60_000 - 720;
    let tz = format!("tz_offset={offset}&client_key_ref=other_member");
    for (id, age, outcome, model) in [
        ("older", 12, "succeeded", "old"),
        ("yesterday", 1, "succeeded", "m"),
        ("a", 0, "succeeded", "m"),
        ("b", 0, "failed", "m/+"),
        ("c", 0, "cancelled", "m"),
        ("d", 0, "incomplete", "m"),
        ("other_member", 0, "succeeded", "hidden"),
        ("prewarm", 0, "succeeded", "hidden"),
        ("recovered", 0, "succeeded", "hidden"),
        ("running", 0, "running", "hidden"),
    ] {
        let start = at - age * DAY;
        let cost = if id == "b" || id == "c" {
            json!({"kind":"unavailable"})
        } else {
            json!({"kind":"known","source":"calculated","amount":"2","currency":"USD"})
        };
        host.scans.push(json!({"kind":"record","value":{
            "id":id,"routing_group_refs":["private-data"],"routing_scope":"private-data","user_agent":"private-data",
            "recovered":id=="recovered","request_counted":true,"usage_counted":id!="c",
            "request_kind":if id=="prewarm" {"prewarm"} else {"normal"},"reasoning_effort":"high",
            "data":{"client_key_ref":if id=="other_member" {id} else {"k"},"account_ref":"private-data",
                "provider":"p","model":model,"requested_model":model,"service_tier":"priority",
                "operation":"responses","protocol":"openai","endpoint":"responses","client_transport":"http",
                "started_at_ms":start,"completed_at_ms":start+10,"outcome":outcome,"cost":cost,
                "tokens":{"input_tokens":"100","cached_input_tokens":"60","cache_write_input_tokens":"10",
                    "output_tokens":"25","reasoning_output_tokens":"5","total_tokens":"125"}
            }
        }}));
    }

    let today = read(&mut host, cookie, &format!("stats?range=today&{tz}")).await;
    let s = &today["summary"];
    assert_eq!(s["calls"], 4);
    assert_eq!(s["cost"], 4.);
    assert_eq!(s["succeeded"], 1);
    assert_eq!(s["failed"], 2);
    assert_eq!(s["cancelled"], 1);
    assert_eq!(s["billing_pending"], 1);
    assert_eq!(s["uncached_input"], 120);
    assert_eq!(s["total_tokens"], 500);
    assert_eq!(s["reasoning_tokens"], 20);
    assert_eq!(s["cache_hit_rate"], 0.6);
    assert_eq!(s["success_rate"], 1. / 3.);
    assert_eq!(today["trend"]["bucket_seconds"], 3600);
    assert_eq!(today["models"][0]["model"], "m");
    assert_eq!(today["models"][0]["cost_share"], 1.);
    let week = read(&mut host, cookie, &format!("stats?range=7d&{tz}")).await;
    assert_eq!(week["summary"]["calls"], 5);
    assert_eq!(week["trend"]["bucket_seconds"], 86400);
    let buckets = week["trend"]["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 7);
    assert_eq!(buckets[5]["calls"], 1);
    assert_eq!(buckets[6]["calls"], 4);

    let ledger = read(&mut host, cookie, &format!("ledger?{tz}")).await;
    assert_eq!(ledger["days"].as_array().unwrap().len(), 13);
    assert_eq!(ledger["days"][0]["calls"], 4);
    assert_eq!(ledger["days"][1]["cost"], 2.);
    let day = ledger["days"][0]["day"].as_str().unwrap();
    let detail = read(&mut host, cookie, &format!("ledger?day={day}&{tz}")).await;
    assert_eq!(detail["day"], day);
    assert_eq!(detail["models"], today["models"]);
    let previous = read(
        &mut host,
        cookie,
        &format!("ledger?before={day}&limit=1&{tz}"),
    )
    .await;
    assert_eq!(previous["days"][0], ledger["days"][1]);
    assert_eq!(previous["next_before"], ledger["days"][1]["day"]);
    let heat = read(&mut host, cookie, &format!("heatmap?{tz}")).await;
    let hours = heat["hours"].as_array().unwrap();
    let days = heat["days"].as_array().unwrap();
    assert_eq!(hours.len(), 168);
    assert!((85..=91).contains(&days.len()));
    assert_eq!(hours[156], 4.);
    assert_eq!(days.last().unwrap(), 4.);
    assert_eq!(days.iter().map(|n| n.as_f64().unwrap()).sum::<f64>(), 8.);

    let page = read(
        &mut host,
        cookie,
        "records?limit=2&client_key_ref=other_member",
    )
    .await;
    assert_eq!(page["scanned_days"], 7);
    assert_eq!(page["items"][0]["id"], "d");
    assert_eq!(page["items"][1]["outcome"], "cancelled");
    assert_eq!(page["items"][1]["failed"], false);
    assert_eq!(page["items"][1]["billing_pending"], false);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["next_before_ms"], at);
    assert_eq!(page["next_before_id"], "c");
    let rest = read(
        &mut host,
        cookie,
        &format!("records?before_ms={at}&before_id=c"),
    )
    .await;
    assert_eq!(rest["items"].as_array().unwrap().len(), 4);
    assert_eq!(rest["items"][0]["id"], "b");
    assert_eq!(rest["items"][0]["billing_pending"], true);
    assert_eq!(rest["items"][1]["id"], "a");
    assert_eq!(rest["items"][2]["id"], "yesterday");
    assert_eq!(rest["items"][3]["id"], "older");
    assert_eq!(rest["has_more"], false);
    assert_eq!(rest["scanned_days"], 180);
    let failures = read(&mut host, cookie, "records?filter=failed").await;
    assert_eq!(failures["items"].as_array().unwrap().len(), 2);
    assert_eq!(failures["items"][0]["id"], "d");
    assert_eq!(failures["items"][1]["id"], "b");
    let filtered = read(&mut host, cookie, "records?model=m%2F%2B").await;
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["id"], "b");
    assert_eq!(filtered["items"][0]["usage"]["total_tokens"], 125);
}

#[tokio::test]
async fn timed_fast_and_turn_state_reach_scheduler() {
    let mut host = Host::start().await;
    for (until, mode) in [(i64::MAX, "enabled"), (0, "default")] {
        host.member["fast_policy"] = json!({"allowed":true,"mode":"timed","until_ms":until});
        host.call(
            Stage::Request,
            request(&[]),
            &[h("conversation_id", "session"), h("x-codex-turn-state", "")],
        )
        .await;
        assert_eq!(host.next.as_ref().unwrap()["settings"]["fast_mode"], mode);
        let result = host
            .call(Stage::Scheduling, json!(schedule_request()), &[])
            .await;
        assert_eq!(result["decision"], "delegate_filtered");
    }
    host.call(Stage::Request, request(&[h("session_id", "session")]), &[])
        .await;
    let result = host
        .call(Stage::Scheduling, json!(schedule_request()), &[])
        .await;
    assert_eq!(result["decision"], "delegate_filtered");
    assert_eq!(
        result["exclude_account_ids"],
        json!(["one", "three", "other"])
    );
}

#[tokio::test]
async fn settings_must_be_an_object() {
    let mut host = Host::start().await;
    for v in [Value::Null, json!(1), json!([])] {
        let mut req = request(&[]);
        req["settings"] = v;
        assert_eq!(
            host.call(Stage::Request, req, &[]).await["fault"]["code"],
            "capacity"
        );
        assert!(host.next.is_none());
    }
}

#[tokio::test]
async fn portal_catalog_is_scoped_and_minimal() {
    let mut host = Host::configured(json!({"sessionCookieSecret":"signature"})).await;
    let auth = h("Authorization", "Bearer test");
    let login = http("/carpool-usage/api/login", std::slice::from_ref(&auth));
    let result = host.call(Stage::Http, login, &[]).await;
    let cookie: MiddlewareHeader = serde_json::from_value(result["headers"][0].clone()).unwrap();
    let raw = String::from_utf8(cookie.value).unwrap();
    let session = h("cookie", raw.split(';').next().unwrap());
    let path = "/carpool-usage/api/codex-models";
    for headers in [vec![auth.clone()], vec![session.clone()]] {
        let mut req = http(path, &headers);
        req["request"]["method"] = json!("GET");
        assert_eq!(host.call(Stage::Http, req, &[]).await["status"], 401);
        assert!(host.next.is_none());
    }
    let mut mismatched = http(path, &[session.clone(), h("Authorization", "Bearer other")]);
    mismatched["request"]["method"] = json!("GET");
    assert_eq!(host.call(Stage::Http, mismatched, &[]).await["status"], 403);
    assert!(host.next.is_none());
    let mut req = http(
        path,
        &[session, auth.clone(), h("X-Fleet-Edge-Verified", "1")],
    );
    req["request"]["method"] = json!("GET");
    let response = host.call(Stage::Http, req, &[]).await;
    assert_eq!(response["status"], 200);
    let upstream = host.next.unwrap();
    let headers: Vec<MiddlewareHeader> =
        serde_json::from_value(upstream["headers"].clone()).unwrap();
    assert_eq!(headers.len(), 2);
    assert_eq!(headers[0].value, auth.value);
    assert_eq!(headers[1].name, "user-agent");
    assert!(headers[1].value.starts_with(b"codex-app-server/0.180.0 "));
    assert_eq!(upstream["body"]["kind"], "empty");
    let data: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(
        data["models"],
        json!([{"model":"test-code","displayName":"Test Code",
            "reasoningLevels":["high","ultra"],"defaultReasoningLevel":"high","contextWindow":272000,
            "inputModalities":["text","image"],"supportsParallelToolCalls":true}])
    );
    assert_eq!(data["capabilities"]["test-code"]["status"], "unverified");
    assert_eq!(data["capabilities"]["test-code"]["autoImport"], false);
    assert!(!data.to_string().contains("private"));
}

#[tokio::test]
async fn portal_session_csrf_and_rate() {
    let login = http(
        "/carpool-usage/api/login",
        &[h("Authorization", "Bearer test")],
    );
    let mut unconfigured = Host::start().await;
    assert_eq!(
        unconfigured.call(Stage::Http, login.clone(), &[]).await["status"],
        503
    );
    let mut host = Host::configured(json!({"sessionCookieSecret":"test-signature"})).await;
    let result = host.call(Stage::Http, login.clone(), &[]).await;
    assert_eq!(result["status"], 204);
    let cookie: MiddlewareHeader = serde_json::from_value(result["headers"][0].clone()).unwrap();
    let raw = String::from_utf8(cookie.value).unwrap();
    assert!(raw.contains("HttpOnly; Secure; SameSite=Lax"));
    let value = raw.split(';').next().unwrap();
    host.lines["free_base_url"] = json!("https://local/free");
    host.lines["lines"]["route"]["public_base_url"] = json!("https://local/line");
    let mut me = http("/carpool-usage/api/me", &[h("cookie", value)]);
    me["request"]["method"] = json!("GET");
    assert_eq!(host.call(Stage::Http, me.clone(), &[]).await["status"], 200);
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(body["providers"]["p"][0]["remaining_usd"], 50.);
    assert_eq!(body["display_name"], "test");
    assert_eq!(body["providers"]["p"][0]["pool_name"], "甲");
    assert_eq!(body["providers"]["p"][1]["pool_name"], "乙");
    assert_eq!(body["providers"]["p"][1]["allocated_usd"], 25.);
    assert_eq!(body["providers"]["p"][1]["consumed_usd"], 0.);
    for pool in body["providers"]["p"].as_array().unwrap() {
        assert!(pool.get("is_backup").is_none());
        assert!(pool.get("outside_usd").is_none());
        assert!(pool.get("pool_id").is_none());
    }
    assert_eq!(body["providers"]["p"][0]["remaining_percent"], 100.);
    assert_eq!(
        body["providers"]["p"][0]["weekly_used_percent"],
        json!([2.])
    );
    assert_eq!(
        body["providers"]["p"][1]["weekly_used_percent"],
        json!([null])
    );
    assert_eq!(body["providers"]["p"][0]["held_usd"], 0.);
    assert_eq!(body["providers"]["p"][0]["ledger_stale"], true);
    assert!(!body.to_string().contains("account_id"));
    assert_eq!(
        body["providers"]["p"][0]["reset_at_ms"],
        host.at + crate::ledger::WEEK
    );
    assert_eq!(body["free_base_url"], "https://local/free");
    assert_eq!(
        body["lines"]["route"]["public_base_url"],
        "https://local/line"
    );
    assert_eq!(
        body["fast_policy"],
        json!({"allowed":false,"mode":"disabled","effective":"disabled","until_ms":null})
    );
    assert!(!body.to_string().contains("client_key_id"));
    let mut invalid = me.clone();
    invalid["request"]["headers"] = json!([h("cookie", &format!("{value}a"))]);
    assert_eq!(host.call(Stage::Http, invalid, &[]).await["status"], 401);
    host.keys[0]["enabled"] = json!(false);
    assert_eq!(host.call(Stage::Http, me.clone(), &[]).await["status"], 401);
    host.keys.remove(0);
    assert_eq!(host.call(Stage::Http, me, &[]).await["status"], 401);
    let logout = "/carpool-usage/api/logout";
    for (origin, site, status) in [
        ("https://wrong", "same-origin", 403),
        ("https://local", "cross-site", 403),
        ("https://local", "same-origin", 204),
    ] {
        let req = http(
            logout,
            &[
                h("host", "local"),
                h("origin", origin),
                h("Sec-Fetch-Site", site),
            ],
        );
        let result = host.call(Stage::Http, req, &[]).await;
        assert_eq!(result["status"], status);
        if status == 204 {
            let cleared: MiddlewareHeader =
                serde_json::from_value(result["headers"][0].clone()).unwrap();
            assert!(
                String::from_utf8(cleared.value)
                    .unwrap()
                    .contains("Max-Age=0")
            );
        }
    }
    for _ in 0..4 {
        assert_eq!(
            host.call(Stage::Http, login.clone(), &[]).await["status"],
            204
        );
    }
    assert_eq!(host.call(Stage::Http, login, &[]).await["status"], 429);
}

#[tokio::test]
async fn maintenance_recovers_missing_event_without_double_charging() {
    let mut host = Host::start().await;
    let at = crate::handlers::now_ms() - 600;
    let event = json!({"event":"request_completed","data":{"event_id":"event","request_id":"r","config_revision":1,"operation":"responses",
        "client_key_id":"k","account_id":"one","provider":"p","completed_at_ms":at,
        "terminal":{"outcome":"succeeded","send_state":"sent","attempt_count":1},
        "usage":{"cost":{"source":"calculated","status":"known","total":{"amount":"3","currency":"USD"}}}}});
    for _ in 0..2 {
        host.call(Stage::Observation, event.clone(), &[]).await;
    }
    for id in ["r", "lost"] {
        host.scans.push(json!({"kind":"record","value":{"id":id,"routing_group_refs":[],"recovered":false,"request_counted":true,"usage_counted":true,
            "data":{"client_key_ref":"k","account_ref":"one","provider":"p","operation":"responses","protocol":"openai","endpoint":"responses",
            "client_transport":"http","started_at_ms":at-10,"completed_at_ms":at,"outcome":"succeeded","tokens":{},
            "cost":{"kind":"known","source":"calculated","amount":"3","currency":"USD"}}}}));
    }
    for _ in 0..2 {
        host.call(Stage::Maintenance, json!({}), &[]).await;
    }
    let (journal, _) = &host
        .records
        .iter()
        .find(|((_, key), _)| key.starts_with("usage."))
        .unwrap()
        .1;
    assert_eq!(journal["entries"].as_object().unwrap().len(), 2);
    assert_eq!(journal["entries"]["lost"]["usd"], 3.);
    assert_eq!(journal["entries"]["r"]["event"], "event");
}

#[tokio::test]
async fn failed_page_retries_from_checkpoint_without_double_spend() {
    let mut host = Host::start().await;
    let at = host.at;
    let scan = ("ledgers".to_string(), "scan".to_string());
    let holds = ("ledgers".to_string(), "holds".to_string());
    host.records
        .insert(scan.clone(), (json!({"at":at-900_000}), 1));
    host.records.insert(holds.clone(),(json!({"req-1":{"member":"k","provider":"p","pool":"a","expires":at+300_000,"usd":0.25}}),1));
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"members":["k"],"pools":["a"]}), 1),
    );
    for i in 0..1000 {
        host.scans.push(json!({"kind":"record","value":{"id":format!("req-{i}"),"routing_group_refs":[],"recovered":false,"request_counted":true,"usage_counted":true,
            "data":{"client_key_ref":"k","account_ref":"one","provider":"p","operation":"responses","protocol":"openai","endpoint":"responses",
            "client_transport":"http","started_at_ms":at-6,"completed_at_ms":at-5,"outcome":"succeeded","tokens":{},
            "cost":{"kind":"known","source":"calculated","amount":"0.01","currency":"USD"}}}}));
    }
    host.fail_page_write = true;
    let error = host.call(Stage::Maintenance, json!({}), &[]).await;
    assert!(error.get("error").is_some());
    assert_eq!(host.records[&scan].0, json!({"at":at-900_000}));
    assert_eq!(host.records[&holds].0, json!({}));
    assert_eq!(host.journal_writes, 1);
    host.fail_page_write = false;
    for _ in 0..2 {
        host.call(Stage::Maintenance, json!({}), &[]).await;
        assert!(host.records[&scan].0["reconciled_at"].as_i64().unwrap() >= at);
        let cycle = &host.records[&("ledgers".into(), "active.one.epoch".into())].0;
        assert!((cycle["attributed"]["k"].as_f64().unwrap() - 2.).abs() < 1e-8);
        assert_eq!(host.journal_writes, 2);
        let count: usize = host
            .records
            .iter()
            .filter(|((ns, k), _)| ns == "ledgers" && k.starts_with("usage."))
            .map(|(_, (v, _))| {
                v["entries"].as_object().map_or(0, |rows| rows.len())
                    + v["groups"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|g| g["rows"].as_object().unwrap().len())
                        .sum::<usize>()
            })
            .sum();
        assert_eq!(count, 1000);
    }
}

#[tokio::test]
async fn reconciliation_preserves_samples_when_their_earlier_ticks_are_out_of_range() {
    let mut host = Host::start().await;
    let at = host.at - 6 * crate::ledger::DAY;
    let mut values = json!({});
    for t in at..at + 13 {
        values[t.to_string()] = json!({"at":t,"usd":150.});
    }
    host.records.insert(
        (
            "samples".into(),
            format!("one.{}", (at / crate::ledger::DAY).rem_euclid(60)),
        ),
        (json!({"epoch":"epoch","values":values}), 1),
    );
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"members":["k"],"pools":["a"]}), 1),
    );
    host.call(Stage::Maintenance, json!({}), &[]).await;
    let c = &host.records[&("ledgers".into(), "active.one.epoch".into())].0;
    assert_eq!(c["capacity"], 150.);
}

#[tokio::test]
async fn reconcile_quota_and_oauth_rotation() {
    let mut host = Host::start().await;
    let mut policy = pool("one");
    policy["account_epochs"]["one"] = json!("1");
    policy["default_account_prior_usd"] = json!(0.);
    host.records
        .insert(("pools".into(), "a".into()), (policy, 1));
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"members":["k"],"pools":["a"]}), 1),
    );
    host.call(Stage::Maintenance, json!({}), &[]).await;
    let c = &host.records[&("ledgers".into(), "active.one.1".into())].0;
    assert_eq!(c["capacity"], 1766.);
    assert_eq!(c["unattributed_external"], 2.);
    host.identity = "changed".into();
    host.call(Stage::Maintenance, json!({}), &[]).await;
    assert_eq!(
        host.records[&("pools".into(), "a".into())].0["account_epochs"]["one"],
        "2"
    );
    assert!(
        !host
            .records
            .contains_key(&("ledgers".into(), "active.one.2".into()))
    );
}

#[tokio::test]
async fn management_registration_and_version_conflict() {
    let mut host = Host::start().await;
    host.call(Stage::Registration, json!({}), &[]).await;
    let registration: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(registration["pages"][0]["entry"], "web/admin/index.html");
    assert_eq!(registration["routes"].as_array().unwrap().len(), 13);
    assert!(!registration.to_string().contains("settings.js"));
    assert!(
        !registration["routes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["path"] == "api/billing" && r["method"] == "GET")
    );
    let edit = json!({"request":{"method":"POST","path":"api/lines","query":"","content_type":"application/json"},
        "edit":{"id":"registry","version":1,"value":lines()}});
    assert_eq!(
        host.call(Stage::Management, edit.clone(), &[]).await["status"],
        200
    );
    assert_eq!(host.call(Stage::Management, edit, &[]).await["status"], 409);
    let log = &host
        .records
        .iter()
        .find(|((ns, _), _)| ns == "audit")
        .unwrap()
        .1;
    assert_eq!(log.0["entries"].as_array().unwrap().len(), 1);
    let req = json!({"request":{"method":"GET","path":"api/audit","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    let entry = &body["entries"][0];
    assert_eq!(entry["route"], "lines");
    assert_eq!(entry["id"], "registry");
    assert_eq!(entry["version"], 2);
    assert_eq!(entry["action"], "更新线路配置");
    assert_eq!(entry["target_name"], "线路配置");
    let log = host
        .records
        .iter_mut()
        .find(|((ns, _), _)| ns == "audit")
        .unwrap()
        .1;
    log.0["entries"][0] = json!({"route":"billing","id":"matrix","version":1});
    let req = json!({"request":{"method":"GET","path":"api/audit","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(body["entries"][0]["action"], "更新价格覆盖");
    assert_eq!(body["entries"][0]["target_name"], "价格矩阵");
}

#[tokio::test]
async fn portal_fast_permissions_timer_and_audit() {
    let mut host = Host::configured(json!({"sessionCookieSecret":"test-signature"})).await;
    let login = http(
        "/carpool-usage/api/login",
        &[h("Authorization", "Bearer test")],
    );
    let result = host.call(Stage::Http, login, &[]).await;
    let cookie: MiddlewareHeader = serde_json::from_value(result["headers"][0].clone()).unwrap();
    let raw = String::from_utf8(cookie.value).unwrap();
    let value = raw.split(';').next().unwrap();
    let timed = "/carpool-usage/api/fast?mode=timed&minutes=60";
    let headers = [
        h("host", "local"),
        h("origin", "https://local"),
        h("sec-fetch-site", "same-origin"),
        h("cookie", value),
    ];
    assert_eq!(
        host.call(Stage::Http, http(timed, &headers[..3]), &[])
            .await["status"],
        401
    );
    for (i, bad, status) in [
        (3, h("cookie", &format!("{value}x")), 401),
        (1, h("origin", "https://wrong"), 403),
        (2, h("sec-fetch-site", "cross-site"), 403),
    ] {
        let mut changed = headers.clone();
        changed[i] = bad;
        assert_eq!(
            host.call(Stage::Http, http(timed, &changed), &[]).await["status"],
            status
        );
    }
    for (enabled, allowed, mode) in [
        (false, true, "default"),
        (true, false, "disabled"),
        (true, true, "disabled"),
        (true, true, "timed"),
        (true, true, "enabled"),
    ] {
        host.member["enabled"] = json!(enabled);
        host.member["fast_policy"] = json!({"allowed":allowed,"mode":mode});
        assert_eq!(
            host.call(Stage::Http, http(timed, &headers), &[]).await["status"],
            403
        );
    }
    host.member["fast_policy"] = json!({"allowed":true,"mode":"default"});
    host.member
        .as_object_mut()
        .unwrap()
        .remove("pool_allocations");
    host.member["provider_policies"] = json!({"p":{"primary_pool_id":"a","share_percent":30}});
    let bad = http("/carpool-usage/api/fast?mode=timed&minutes=10", &headers);
    assert_eq!(host.call(Stage::Http, bad, &[]).await["status"], 400);
    assert!(host.records.is_empty());
    let start = crate::handlers::now_ms();
    assert_eq!(
        host.call(Stage::Http, http(timed, &headers), &[]).await["status"],
        200
    );
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(body["providers"]["p"][0]["allocated_usd"], 30.);
    let fast = &body["fast_policy"];
    assert_eq!(fast["mode"], "timed");
    assert_eq!(fast["effective"], "enabled");
    let until = fast["until_ms"].as_i64().unwrap();
    assert!((start..=crate::handlers::now_ms()).contains(&(until - 3_600_000)));
    let standard = http("/carpool-usage/api/fast?mode=default", &headers);
    assert_eq!(host.call(Stage::Http, standard, &[]).await["status"], 200);
    let restored: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(restored["providers"], body["providers"]);
    assert_eq!(
        restored["fast_policy"],
        json!({"allowed":true,"mode":"default","effective":"default","until_ms":null})
    );
    assert_eq!(
        host.records[&("members".into(), "k".into())].0["version"],
        3
    );
    let req = json!({"request":{"method":"GET","path":"api/audit","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let log: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(log["entries"].as_array().unwrap().len(), 2);
    for entry in log["entries"].as_array().unwrap() {
        assert_eq!(entry["route"], "portal_fast");
        assert_eq!(entry["action"], "自助调整 Fast");
        assert_eq!(entry["target_name"], "test");
    }
}

#[tokio::test]
async fn reconcile_group_accounts_only_after_complete_read() {
    let mut host = Host::start().await;
    let key = ("pools".into(), "a".into());
    let mut policy = pool("one");
    policy["account_epochs"] = json!({"one":"7","left":"4"});
    host.records.insert(key.clone(), (policy, 3));
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"pools":["a"],"members":[]}), 1),
    );
    host.accounts[1]["group_ids"] = json!(["a"]);
    host.accounts
        .push(json!({"account_id":"other","name":"丙","provider_id":"q",
        "group_ids":["a"],"enabled":true,"updated_at_ms":1}));
    host.fail_second_page = true;
    let failure = host.call(Stage::Maintenance, json!({}), &[]).await;
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .contains("account page unavailable")
    );
    assert_eq!(
        host.records[&key].0["account_epochs"],
        json!({"one":"7","left":"4"})
    );
    assert_eq!(host.records[&key].1, 3);
    host.fail_second_page = false;
    for _ in 0..2 {
        host.call(Stage::Maintenance, json!({}), &[]).await;
        assert_eq!(
            host.records[&key].0["account_epochs"],
            json!({"one":"7","two":"1"})
        );
        assert_eq!(host.records[&key].0["version"], 2);
        assert_eq!(host.records[&key].1, 4);
    }
}

#[tokio::test]
async fn pool_save_uses_live_group() {
    let mut host = Host::start().await;
    host.accounts[1]["group_ids"] = json!(["a"]);
    host.accounts
        .push(json!({"account_id":"other","name":"丙","provider_id":"q",
        "group_ids":["a"],"enabled":true,"updated_at_ms":1}));
    let mut policy = pool("one");
    policy["account_epochs"] = json!({"one":"9","left":"2","other":"3"});
    let edit = json!({"request":{"method":"POST","path":"api/pools","query":"","content_type":"application/json"},
        "edit":{"id":"a","version":1,"value":policy}});
    assert_eq!(host.call(Stage::Management, edit, &[]).await["status"], 200);
    let saved = &host.records[&("pools".into(), "a".into())].0;
    assert_eq!(saved["account_epochs"], json!({"one":"9","two":"1"}));
    assert_eq!(saved["version"], 2);
    assert_eq!(
        host.records[&("ledgers".into(), "epoch.one".into())].0["epoch"],
        "9"
    );
}

#[tokio::test]
async fn member_delete_checks_version_and_preserves_audit_names() {
    let mut host = Host::start().await;
    let key = ("members".into(), "old".into());
    let index = ("ledgers".into(), "index".into());
    host.records.insert(key.clone(), (member(), 7));
    host.records.insert(
        index.clone(),
        (json!({"members":["k","old"],"pools":["a"]}), 3),
    );
    let now = crate::handlers::now_ms();
    host.records.insert(
        ("audit".into(), (now / crate::ledger::DAY).to_string()),
        (
            json!({"entries":[
                {"at":now,"route":"members","id":"old","version":1},
                {"at":now,"route":"pools","id":"gone","version":1}
            ]}),
            1,
        ),
    );
    let mut edit = json!({"request":{"method":"POST","path":"api/members","query":"","content_type":"application/json"},
        "edit":{"id":"old","version":0,"value":{"delete":true}}});
    assert_eq!(
        host.call(Stage::Management, edit.clone(), &[]).await["status"],
        409
    );
    assert_eq!(host.records[&key].1, 7);
    assert_eq!(host.records[&index].1, 3);
    host.index_conflicts = 3;
    edit["edit"]["version"] = json!(1);
    assert_eq!(
        host.call(Stage::Management, edit.clone(), &[]).await["status"],
        200
    );
    let result: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(result, json!({"deleted":true,"id":"old"}));
    assert!(!host.records.contains_key(&key));
    assert_eq!(host.records[&index].1, 7);
    assert_eq!(
        host.records[&index].0,
        json!({"members":["k"],"pools":["a"]})
    );
    assert_eq!(host.call(Stage::Management, edit, &[]).await["status"], 400);
    let req = json!({"request":{"method":"GET","path":"api/audit","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let log: Value = serde_json::from_slice(&host.response).unwrap();
    let entries = log["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["target_name"], "已删除成员");
    assert_eq!(entries[1]["target_name"], "已删除拼车池");
    assert_eq!(entries[2]["route"], "member_delete");
    assert_eq!(entries[2]["version"], 2);
    assert_eq!(entries[2]["action"], "清理已删除成员");
    assert_eq!(entries[2]["target_name"], "test");
}

#[tokio::test]
async fn management_overview_shares_live_pending_costs_across_members() {
    let mut host = Host::start().await;
    host.records
        .insert(("members".into(), "peer".into()), (member(), 1));
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"pools":["a","b","c"],"members":["k","peer"]}), 1),
    );
    let at = host.at;
    let day = at / crate::ledger::DAY;
    for (id, cost) in [("k", 3.), ("peer", 4.)] {
        let key = format!("usage.{}.{id}.p.{}", id.len(), day.rem_euclid(9));
        host.records.insert(("ledgers".into(), key),
            (json!({"day":day,"entries":{"r":{"at":at,"account":"one","pool":"a","epoch":"epoch","usd":cost}}}), 1));
    }
    let req = json!({"request":{"method":"GET","path":"api/overview","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    for (id, cost) in [("k", 3.), ("peer", 4.)] {
        let row = &body["member_balances"][id]["pools"][0];
        assert_eq!(row["pool_remaining_usd"], 93.);
        assert_eq!(row["remaining_usd"], 50. - cost);
    }
}

#[tokio::test]
async fn deleted_key_keeps_recent_history_out_of_its_namesakes_balance_and_alerts() {
    let mut host = Host::start().await;
    host.records
        .insert(("members".into(), "old".into()), (member(), 1));
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"pools":["a","b","c"],"members":["k","old"]}), 1),
    );
    let at = host.at;
    let day = at / crate::ledger::DAY;
    let key = format!("usage.3.old.p.{}", day.rem_euclid(9));
    host.records.insert(
        ("ledgers".into(), key),
        (json!({"day":day,"entries":{
            "paid":{"at":at,"account":"one","pool":"a","epoch":"epoch","usd":4.25},
            "missing":{"at":at,"account":"one","pool":"a","epoch":"epoch","usd":null,"model":"custom"},
            "other":{"at":at,"account":"two","pool":"b","epoch":"prior","usd":2.},
            "expired":{"at":at-crate::ledger::WEEK,"account":"one","pool":"a","epoch":"epoch","usd":8.}
        }}), 1),
    );
    let before = host.records.clone();
    let req = json!({"request":{"method":"GET","path":"api/overview","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    let old = &body["member_balances"]["old"];
    let new = &body["member_balances"]["k"];
    assert_eq!(old["display_name"], new["display_name"]);
    assert_eq!(old["host_exists"], false);
    assert_eq!(body["alerts"]["deleted_member_count"], 1);
    assert_eq!(body["alerts"]["billing_pending_count"], 0);
    assert_eq!(body["unpriced_alerts"], json!([]));
    assert_eq!(body["pool_stats"]["a"]["allocated_share_percent"], 50.);
    assert_eq!(new["unpriced_count"], 0);
    assert_eq!(new["pools"][0]["remaining_usd"], 50.);
    assert!(new["pools"][0].get("recent_usage").is_none());
    assert_eq!(old["unpriced_count"], 1);
    let history = &old["pools"][0]["recent_usage"];
    assert_eq!(history["count"], 2);
    assert_eq!(history["priced_usd"], 4.25);
    assert_eq!(history["last_at_ms"], at);
    assert_eq!(history["unpriced"][0]["sample_request_id"], "missing");
    assert_eq!(old["pools"][1]["recent_usage"]["priced_usd"], 2.);
    assert_eq!(old["pools"][2]["recent_usage"]["count"], 0);
    assert_eq!(host.records, before);
}

#[tokio::test]
async fn management_overview() {
    let mut host = Host::start().await;
    host.keys
        .push(json!({"id":"off","name":"停用","enabled":true}));
    let mut disabled = member();
    disabled["enabled"] = json!(false);
    disabled["pool_allocations"][0]["share_percent"] = json!(0.);
    host.records
        .insert(("members".into(), "off".into()), (disabled, 1));
    host.records
        .insert(("members".into(), "removed".into()), (member(), 1));
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (
            json!({"pools":["a","b","c"],"members":["k","removed","off","new","owner"]}),
            1,
        ),
    );
    let mut owner = member();
    owner["is_owner"] = json!(true);
    host.keys
        .push(json!({"id":"owner","name":"车主","enabled":true}));
    host.records
        .insert(("members".into(), "owner".into()), (owner, 1));
    let mut unlimited = pool("three");
    unlimited["metering_mode"] = json!("unlimited");
    host.records
        .insert(("pools".into(), "c".into()), (unlimited, 1));
    host.member["billing_pending"] = json!([{"pool_id":"a"}]);
    let req = json!({"request":{"method":"GET","path":"api/overview","query":""}});
    assert_eq!(host.call(Stage::Management, req, &[]).await["status"], 200);
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    let pool = &body["pool_stats"]["a"];
    assert_eq!(pool["display_name"], "甲");
    assert_eq!(pool["member_count"], 2);
    assert_eq!(pool["has_owner"], true);
    assert_eq!(body["pool_stats"]["b"]["allocated_share_percent"], 25.);
    assert_eq!(body["pool_stats"]["c"]["allocated_share_percent"], 0.);
    assert_eq!(pool["allocated_share_percent"], 50.);
    assert_eq!(pool["accounts"][0]["used_percent"], 2.);
    assert_eq!(
        body["pool_stats"]["b"]["accounts"][0]["used_percent"],
        Value::Null
    );
    let members = &body["member_balances"];
    assert_eq!(members["k"]["host_exists"], true);
    assert_eq!(members["k"]["host_name"], "已登记");
    assert_eq!(members["k"]["host_enabled"], true);
    assert_eq!(members["k"]["host_groups"], json!(["a"]));
    assert_eq!(members["off"]["host_exists"], true);
    assert_eq!(members["off"]["pools"][0]["remaining_usd"], 0.);
    assert_eq!(members["off"]["pools"][0]["remaining_percent"], 0.);
    assert!(members.get("new").is_none());
    assert_eq!(members["removed"]["host_exists"], false);
    let balance = &members["k"]["pools"][0];
    assert_eq!(balance["remaining_percent"], 100.);
    assert_eq!(balance["remaining_usd"], 50.);
    assert_eq!(balance["pool_remaining_usd"], 100.);
    assert_eq!(balance["priced_usd"], 0.);
    assert_eq!(balance["pending_usd"], 0.);
    assert_eq!(balance["pool_id"], "a");
    assert_eq!(members["k"]["pools"][1]["pool_name"], "乙");
    assert_eq!(members["k"]["pools"][1]["allocated_usd"], 25.);
    assert_eq!(members["k"]["pools"][2]["remaining_usd"], Value::Null);
    assert_eq!(
        members["owner"]["pools"][0]["effective_share_percent"],
        100.
    );
    assert_eq!(
        body["unbound_groups"],
        json!([
            {"group_id":"d","provider_id":"p","account_names":["乙"]},
            {"group_id":"z","provider_id":"p","account_names":["甲"]}
        ])
    );
    assert_eq!(
        body["unmanaged_keys"],
        json!([{"id":"new","name":"待登记","groups":["a"],"enabled":true}])
    );
    assert_eq!(
        body["alerts"],
        json!({"unmanaged_key_count":1,"unbound_group_count":2,"billing_pending_count":0,"deleted_member_count":1})
    );
}

#[tokio::test]
async fn legacy_policy_is_read_without_mutation_and_normalized_on_save() {
    let mut host = Host::start().await;
    host.member = json!({
        "enabled":true,"display_name":"legacy","version":4,"budget_subject":"keep",
        "provider_policies":{
            "p":{"primary_pool_id":"a","share_percent":17,"is_owner":true,
                "backup_pools":[{"pool_id":"b"}],"outside_pool_rolling_7d_usd_limit":2,
                "temporary_relax_until_ms":9999999999999_i64},
            "q":{"primary_pool_id":"a","share_percent":22}
        },
        "fast_policy":{"allowed":true,"mode":"default"},"line_grants":{"route":{"enabled":true}}
    });
    let legacy = host.member.clone();
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"members":["k"],"pools":["a","b"]}), 1),
    );
    let get = json!({"request":{"method":"GET","path":"api/members","query":""}});
    assert_eq!(host.call(Stage::Management, get, &[]).await["status"], 200);
    let members: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(members["k"]["is_owner"], true);
    assert_eq!(
        members["k"]["pool_allocations"],
        json!([{"pool_id":"a","share_percent":17.}])
    );
    assert!(members["k"].get("provider_policies").is_none());
    assert!(!host.records.contains_key(&("members".into(), "k".into())));
    let edit = json!({"request":{"method":"POST","path":"api/members","query":"","content_type":"application/json"},
        "edit":{"id":"k","version":4,"value":legacy}});
    assert_eq!(host.call(Stage::Management, edit, &[]).await["status"], 200);
    let saved = &host.records[&("members".into(), "k".into())].0;
    assert_eq!(saved["version"], 5);
    assert_eq!(saved["budget_subject"], "keep");
    assert_eq!(saved["line_grants"]["route"]["enabled"], true);
    assert_eq!(saved["pool_allocations"], members["k"]["pool_allocations"]);
    assert_eq!(saved["is_owner"], true);
    assert!(saved.get("provider_policies").is_none());
}

#[tokio::test]
async fn unpriced_successes_are_nonblocking_and_clear_after_pricing() {
    let mut host = Host::start().await;
    host.records.insert(
        ("ledgers".into(), "index".into()),
        (json!({"pools":["a","b","c"],"members":["k"]}), 1),
    );
    let at = crate::handlers::now_ms() - 600;
    for (id, time) in [("first", at - 2), ("second", at - 1)] {
        let event = json!({"event":"request_completed","data":{"event_id":id,"request_id":id,
            "config_revision":1,"operation":"responses","client_key_id":"k","account_id":"one",
            "provider":"p","completed_at_ms":time,"requested_model":"main","upstream_model":"codex-auto-review",
            "terminal":{"outcome":"succeeded","send_state":"sent","attempt_count":1},
            "usage":{"cost":{"source":"unavailable","status":"unknown"}}}});
        host.call(Stage::Observation, event, &[]).await;
    }
    host.scans.push(json!({"kind":"record","value":{"id":"unknown","routing_group_refs":[],"recovered":false,"request_counted":true,"usage_counted":true,
        "data":{"client_key_ref":"k","account_ref":"two","provider":"p","operation":"responses","protocol":"openai","endpoint":"responses",
        "client_transport":"http","started_at_ms":at-10,"completed_at_ms":at,"outcome":"succeeded","tokens":{},
        "requested_model":"new","cost":{"kind":"unavailable"}}}}));
    host.call(Stage::Maintenance, json!({}), &[]).await;
    assert_eq!(
        host.call(Stage::Request, request(&[]), &[]).await["response"],
        "passed"
    );
    assert_eq!(
        host.call(Stage::Scheduling, json!(schedule_request()), &[])
            .await["decision"],
        "delegate_filtered"
    );
    let req = json!({"request":{"method":"GET","path":"api/overview","query":""}});
    host.call(Stage::Management, req.clone(), &[]).await;
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(body["alerts"]["billing_pending_count"], 3);
    assert_eq!(body["member_balances"]["k"]["unpriced_count"], 3);
    assert_eq!(
        body["unpriced_alerts"],
        json!([
            {"member_id":"k","member_name":"test","pool_id":"b","pool_name":"乙","model":"new",
                "count":1,"last_at_ms":at,"sample_request_id":"unknown"},
            {"member_id":"k","member_name":"test","pool_id":"a","pool_name":"甲","model":"codex-auto-review",
                "count":2,"last_at_ms":at-1,"sample_request_id":"second"}
        ])
    );
    host.scans[0]["value"]["data"]["cost"] =
        json!({"kind":"known","source":"calculated","amount":"3","currency":"USD"});
    host.call(Stage::Maintenance, json!({}), &[]).await;
    host.call(Stage::Management, req, &[]).await;
    let body: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(body["alerts"]["billing_pending_count"], 2);
    assert_eq!(body["member_balances"]["k"]["unpriced_count"], 2);
    assert_eq!(body["unpriced_alerts"].as_array().unwrap().len(), 1);
    assert_eq!(body["unpriced_alerts"][0]["pool_id"], "a");
    assert!(!host.records.contains_key(&("members".into(), "k".into())));
    assert_eq!(host.member["version"], 1);
}

#[tokio::test]
async fn unsuccessful_requests_only_record_known_costs() {
    let mut host = Host::start().await;
    for outcome in ["cancelled", "incomplete", "failed"] {
        let mut event = json!({"event":"request_completed","data":{"event_id":outcome,"request_id":outcome,
            "config_revision":1,"operation":"responses","client_key_id":"k","account_id":"one",
            "provider":"p","completed_at_ms":host.at,"upstream_model":"main",
            "terminal":{"outcome":outcome,"send_state":"sent","attempt_count":1},
            "usage":{"total_tokens":42,"cost":{"source":"unavailable","status":"unknown"}}}});
        host.call(Stage::Observation, event.clone(), &[]).await;
        assert!(
            host.records
                .values()
                .all(|(v, _)| v["entries"].get(outcome).is_none())
        );
        event["data"]["usage"]["cost"] =
            json!({"source":"calculated","status":"known","total":{"amount":"2","currency":"USD"}});
        host.call(Stage::Observation, event, &[]).await;
        let entry = &host.records.values().next().unwrap().0["entries"][outcome];
        assert_eq!(entry["usd"], 2.);
        assert!(entry.get("model").is_none());
    }
}

#[tokio::test]
async fn legacy_billing_is_nonblocking_and_only_matching_releases_write() {
    let mut host = Host::start().await;
    host.member["pool_allocations"] = json!([]);
    host.member["provider_policies"] =
        json!({"p":{"primary_pool_id":"b","share_percent":0,"is_owner":true}});
    host.member["budget_subject"] = json!("legacy-budget");
    let hold = json!({"pool_id":"b","request_id":"unknown"});
    host.member["billing_pending"] = json!([hold]);
    assert_eq!(
        host.call(Stage::Request, request(&[]), &[]).await["response"],
        "passed"
    );
    assert_eq!(
        host.call(Stage::Scheduling, json!(schedule_request()), &[])
            .await["decision"],
        "delegate_filtered"
    );
    let mut edit = json!({"request":{"method":"POST","path":"api/billing","query":"","content_type":"application/json"},
        "edit":{"id":"k","version":1,"value":{"rows":[]}}});
    assert_eq!(
        host.call(Stage::Management, edit.clone(), &[]).await["status"],
        400
    );
    edit["edit"]["value"] = json!({"release":{"pool_id":"b","request_id":"other"}});
    assert_eq!(
        host.call(Stage::Management, edit.clone(), &[]).await["status"],
        400
    );
    assert!(
        !host
            .records
            .keys()
            .any(|(ns, _)| ns == "members" || ns == "audit")
    );
    edit["edit"]["value"] = json!({"release":hold});
    assert_eq!(host.call(Stage::Management, edit, &[]).await["status"], 200);
    let released = &host.records[&("members".into(), "k".into())].0;
    assert_eq!(released["version"], 2);
    assert_eq!(released["is_owner"], true);
    assert_eq!(
        released["pool_allocations"],
        json!([{"pool_id":"b","share_percent":0.}])
    );
    assert!(released.get("provider_policies").is_none());
    assert_eq!(released["budget_subject"], "legacy-budget");
    assert_eq!(released["billing_pending"], json!([]));
}

#[tokio::test]
async fn authenticated_grok_catalog_intersects_import_and_current_key_and_line() {
    let mut host = Host::configured(json!({"sessionCookieSecret":"signature"})).await;
    let mut paid = pool("one");
    paid["provider_id"] = json!("xai");
    host.records.insert(("pools".into(), "a".into()), (paid, 1));
    let model = "grok-4.7-build-fast";
    host.catalog_rows = Some(json!({"models":[
        {"slug":model,"visibility":"list","supported_in_api":true,
         "context_window":256000,"max_context_window":500000,"effective_context_window_percent":95,
         "input_modalities":["text"],"apply_patch_tool_type":"freeform","supports_search_tool":true,"base_instructions":"private",
         "default_reasoning_level":"high","supported_reasoning_levels":[{"effort":"high"},{"effort":"xhigh"}]},
        {"slug":"grok-4.5","visibility":"list","supported_in_api":true},
        {"slug":"gpt-6.2-sol","visibility":"list","supported_in_api":true},
        {"slug":"hidden","visibility":"hide","supported_in_api":true}
    ]}));
    let auth = h("Authorization", "Bearer test");
    let login = http("/carpool-usage/api/login", std::slice::from_ref(&auth));
    let result = host.call(Stage::Http, login, &[]).await;
    let cookie: MiddlewareHeader = serde_json::from_value(result["headers"][0].clone()).unwrap();
    let raw = String::from_utf8(cookie.value).unwrap();
    let session = h("cookie", raw.split(';').next().unwrap());
    let get = |uri: &str, headers: &[MiddlewareHeader]| {
        let mut req = http(uri, headers);
        req["request"]["method"] = json!("GET");
        req
    };
    host.lines["lines"]["route"]["public_base_url"] = json!("https://edge.example");
    let native = get(
        "/carpool-usage/api/grok-route",
        &[session.clone(), auth.clone(), h("X-Carpool-Line", "route")],
    );
    assert_eq!(
        host.call(Stage::Http, native.clone(), &[]).await["status"],
        200
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&host.response).unwrap(),
        json!({"public_base_url":"https://edge.example"})
    );
    host.lines["lines"]["route"]["public_base_url"] = json!("https://second.example");
    let portal = get(
        "/carpool-usage/api/codex-models",
        &[session, auth.clone(), h("X-Carpool-Line", "route")],
    );
    assert_eq!(
        host.call(Stage::Http, portal.clone(), &[]).await["status"],
        200
    );
    let page: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(page["public_base_url"], "https://second.example");
    assert!(!page.to_string().contains("private"));
    assert_eq!(page["models"].as_array().unwrap().len(), 2);
    assert_eq!(page["capabilities"][model]["status"], "verified");
    let scope = "xai/oauth/codex-responses/grok-4.7-build-fast";
    let edit = json!({"request":{"method":"POST","path":"api/capabilities","query":"","content_type":"application/json"},
        "edit":{"id":scope,"version":0,"value":{"line":"route","policy":{"effort":"xhigh","maxContextWindow":400000}}}});
    assert_eq!(host.call(Stage::Management, edit, &[]).await["status"], 200);
    assert_eq!(
        host.call(Stage::Http, portal.clone(), &[]).await["status"],
        200
    );
    let page: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(page["models"][0]["defaultReasoningLevel"], "xhigh");
    let url = "/v1/models?carpool_models=grok-4.7-build-fast,gpt-6.2-sol,hidden,not-declared&client_version=0.180.0";
    let remote = get(
        url,
        &[
            auth.clone(),
            h("x-fleet-line", "route"),
            h("if-none-match", "stale"),
        ],
    );
    assert_eq!(
        host.call(Stage::Http, remote.clone(), &[]).await["status"],
        200
    );
    let raw: Value = serde_json::from_slice(&host.response).unwrap();
    assert_eq!(raw["models"].as_array().unwrap().len(), 1);
    let row = &raw["models"][0];
    assert_eq!(row["slug"], model);
    assert_eq!(row["max_context_window"], 400000);
    assert_eq!(
        row["max_context_window"],
        page["capabilities"][model]["effective"]["maxContextWindow"]
    );
    assert_eq!(row["apply_patch_tool_type"], "freeform");
    assert_eq!(
        row["default_reasoning_level"],
        page["models"][0]["defaultReasoningLevel"]
    );
    assert_eq!(
        host.next.as_ref().unwrap()["headers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    host.member["line_grants"] = json!({});
    assert_eq!(host.call(Stage::Http, native, &[]).await["status"], 403);
    assert_eq!(host.call(Stage::Http, remote, &[]).await["status"], 403);
    assert_eq!(host.call(Stage::Http, portal, &[]).await["status"], 403);
    host.catalog_rows = Some(json!({"models":[]}));
    assert_eq!(
        host.call(Stage::Http, get(url, &[auth]), &[]).await["status"],
        200
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&host.response).unwrap()["models"],
        json!([])
    );
}
