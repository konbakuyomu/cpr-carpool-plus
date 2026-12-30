use cpr_carpool_plus::grok::{adapt, supported};
use serde_json::{Value, json};

#[test]
fn codex_output_include_is_unsupported_by_xai() {
    let mut body = json!({"include":["output.encrypted_content"]});
    adapt(&mut body).unwrap();
    assert!(
        body.get("include").is_none(),
        "Argument not supported: \"output.encrypted_content\" in \"include\" field"
    );
}

#[test]
fn codex_output_include_filter_preserves_other_options_and_history() {
    let mut body = json!({
        "include":["output.encrypted_content","reasoning.encrypted_content","native.future","output.encrypted_content"],
        "input":[{"type":"reasoning","encrypted_content":"opaque"},{"type":"message","content":"output.encrypted_content"}],
        "store":false, "previous_response_id":"response", "tools":[patch()]
    });
    let original = body.clone();
    adapt(&mut body).unwrap();
    assert_eq!(
        body["include"],
        json!(["reasoning.encrypted_content", "native.future"])
    );
    for key in ["input", "store", "previous_response_id"] {
        assert_eq!(body[key], original[key]);
    }
    assert_eq!(body["tools"][0]["type"], "function");
    for input in [
        json!({}),
        json!({"include":[]}),
        json!({"include":null}),
        json!({"include":["reasoning.encrypted_content"]}),
        json!({"include":"output.encrypted_content"}),
    ] {
        let mut body = input.clone();
        adapt(&mut body).unwrap();
        assert_eq!(body, input);
    }
}

#[test]
fn cached_web_cannot_become_live_search() {
    let cached = json!({"type":"web_search","external_web_access":false});
    let mut only = json!({"tools":[cached]});
    assert!(adapt(&mut only).is_err());
    let mut forced = json!({"tools":[cached,patch()],"tool_choice":{"type":"web_search"}});
    assert!(adapt(&mut forced).is_err());
    let mut normal = json!({"tools":[cached,patch()]});
    assert!(adapt(&mut normal).unwrap().cached_web_unavailable);
    assert_eq!(normal["tools"].as_array().unwrap().len(), 1);
    assert_eq!(normal["tools"][0]["type"], "function");
    let mut live = json!({"tools":[{"type":"web_search","external_web_access":true}]});
    assert!(!adapt(&mut live).unwrap().cached_web_unavailable);
    assert_eq!(live["tools"], json!([{"type":"web_search"}]));
}

fn patch() -> Value {
    json!({"type":"custom","name":"apply_patch","format":{"type":"grammar","syntax":"lark","definition":"patch"},"description":"FREEFORM patch"})
}
fn group(name: &str) -> Value {
    json!({"type":"namespace","name":name,"tools":[{"type":"function","name":"lookup","defer_loading":true,"parameters":{"type":"object","properties":{}}}]})
}
fn search() -> Value {
    json!({"type":"tool_search","execution":"client","parameters":{"type":"object","properties":{"query":{"type":"string"}}}})
}
fn function(name: &str, args: &str) -> Value {
    json!({"type":"function_call","name":name,"arguments":args,"id":"item","call_id":"call"})
}

#[test]
fn only_selected_xai_responses_are_eligible() {
    for model in ["grok-4.5", "grok-4.6", "grok-4.7", "grok-4.7-build-fast"] {
        assert!(supported("xai", "openai", "/v1/responses", model));
        assert!(!supported("openai", "openai", "/v1/responses", model));
        assert!(!supported("xai", "openai", "/v1/chat/completions", model));
    }
    assert!(!supported("xai", "openai", "/v1/responses", "grok-next"));
    assert!(!supported("xai", "openai", "/v1/responses", "gpt-6.2-sol"));
}

#[test]
fn history_choice_and_discovered_tools_round_trip() {
    let mut body = json!({"tools":[patch(),group("one"),search(),{"type":"function","name":"lookup"}],
        "tool_choice":{"type":"custom","name":"apply_patch"},"parallel_tool_calls":true,
        "input":[{"type":"custom_tool_call","name":"apply_patch","input":"a\nb","call_id":"p"},
                 {"type":"custom_tool_call_output","call_id":"p","output":"done"},
                 {"type":"tool_search_call","execution":"client","arguments":{"query":"two"},"call_id":"s"},
                 {"type":"tool_search_output","execution":"client","call_id":"s","tools":[group("two")]},
                 {"type":"function_call","name":"lookup","namespace":"two","call_id":"t","arguments":"{}"},
                 {"type":"function_call_output","call_id":"t","output":"payload"}]});
    let mut decoder = adapt(&mut body).unwrap();
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    assert!(
        tools
            .iter()
            .all(|t| t["type"] == "function" && t.get("defer_loading").is_none())
    );
    assert_ne!(tools[1]["name"], tools[4]["name"]);
    assert_eq!(tools[3]["name"], "lookup");
    assert_eq!(
        body["tool_choice"],
        json!({"type":"function","name":tools[0]["name"]})
    );
    assert_eq!(body["input"][0]["name"], tools[0]["name"]);
    assert_eq!(
        body["input"][0]["arguments"],
        json!({"input":"a\nb"}).to_string()
    );
    assert_eq!(body["input"][1]["type"], "function_call_output");
    assert_eq!(body["input"][2]["name"], tools[2]["name"]);
    assert_eq!(body["input"][3]["type"], "function_call_output");
    assert_eq!(body["input"][4]["name"], tools[4]["name"]);
    assert_eq!(body["input"][5]["output"], "payload");
    assert!(!body.to_string().contains("namespace"));
    assert_eq!(body["parallel_tool_calls"], true);
    for (i, group) in [(1, "one"), (4, "two")] {
        let call = function(tools[i]["name"].as_str().unwrap(), "{}");
        let mut frame = json!({"output":[call],"usage":{"total_tokens":27}});
        decoder.event(&mut frame).unwrap();
        assert_eq!(frame["output"][0]["name"], "lookup");
        assert_eq!(frame["output"][0]["namespace"], group);
        assert_eq!(frame["output"][0]["call_id"], "call");
        assert_eq!(frame["usage"]["total_tokens"], 27);
    }
    let mut found =
        json!({"output":[function(tools[2]["name"].as_str().unwrap(),r#"{"query":"two"}"#)]});
    decoder.event(&mut found).unwrap();
    assert_eq!(found["output"][0]["type"], "tool_search_call");
    assert_eq!(found["output"][0]["arguments"]["query"], "two");
    assert_eq!(found["output"][0]["execution"], "client");
}

#[test]
fn streaming_patch_handles_escapes_terminal_and_sse_boundaries() {
    let mut body = json!({"tools":[patch()]});
    let mut decoder = adapt(&mut body).unwrap();
    let name = body["tools"][0]["name"].as_str().unwrap();
    let patch = "*** Begin Patch\n+你好 \"\\\"\n*** End Patch";
    let args = json!({"input":patch}).to_string();
    let added =
        json!({"type":"response.output_item.added","output_index":0,"item":function(name,"")});
    let sse = format!("id: 7\r\nevent: response.output_item.added\r\ndata: {added}\r\n\r\n");
    let restored = String::from_utf8(decoder.wire(sse.as_bytes(), true).unwrap().unwrap()).unwrap();
    assert!(restored.contains("custom_tool_call") && restored.contains("id: 7"));
    let mut text = String::new();
    for ch in args.chars() {
        let mut frame = json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"item","delta":ch.to_string()});
        if decoder.event(&mut frame).unwrap() {
            assert_eq!(frame["type"], "response.custom_tool_call_input.delta");
            text += frame["delta"].as_str().unwrap();
        }
    }
    assert_eq!(text, patch);
    let mut done = json!({"type":"response.function_call_arguments.done","output_index":0,"item_id":"item","arguments":args});
    decoder.event(&mut done).unwrap();
    assert_eq!(done["input"], patch);
    for mut frame in [
        json!({"type":"response.output_item.done","output_index":0,"item":function(name,&args)}),
        json!({"type":"response.completed","response":{"id":"resp","output":[function(name,&args)]}}),
    ] {
        decoder.event(&mut frame).unwrap();
        let item = if frame["item"].is_object() {
            &frame["item"]
        } else {
            &frame["response"]["output"][0]
        };
        assert_eq!(item["input"], patch);
        assert_eq!(item["call_id"], "call");
        assert_eq!(item["id"], "item");
        assert!(item.get("arguments").is_none());
    }
    let done = b"data: [DONE]\n\n";
    assert_eq!(decoder.wire(done, true).unwrap().unwrap(), done);
}

#[test]
fn ambiguous_names_or_invalid_arguments_never_become_a_call() {
    let mut body = json!({"tools":[patch()]});
    let mut decoder = adapt(&mut body).unwrap();
    let name = &body["tools"][0]["name"];
    let mut duplicate = json!({"tools":[patch(),{"type":"function","name":name}]});
    assert!(adapt(&mut duplicate).is_err());
    let mut frame = json!({"output":[function(name.as_str().unwrap(),r#"{"unexpected":"text"}"#)]});
    assert!(decoder.event(&mut frame).is_err());
}

#[test]
fn old_search_results_do_not_resurrect_removed_tools() {
    let mut body = json!({"tools":[],"input":[{"type":"tool_search_output","call_id":"old","execution":"client","tools":[group("old")]}]});
    assert!(!adapt(&mut body).unwrap().active());
    assert_eq!(body["tools"], json!([]));
    assert_eq!(body["input"][0]["type"], "function_call_output");
}

#[test]
fn event_only_sse_and_incomplete_terminal_preserve_identity_and_usage() {
    let mut body = json!({"tools":[patch()]});
    let mut decoder = adapt(&mut body).unwrap();
    let name = body["tools"][0]["name"].as_str().unwrap();
    let item = function(name, "{");
    let first = format!(
        "event: response.output_item.added\ndata: {}\n\n",
        json!({"output_index":0,"item":item})
    );
    let event = String::from_utf8(decoder.wire(first.as_bytes(), true).unwrap().unwrap()).unwrap();
    assert!(event.contains("custom_tool_call"));
    let mut end = json!({"type":"response.incomplete","response":{"id":"r","status":"incomplete","output":[item],"usage":{"total_tokens":17}}});
    assert!(decoder.event(&mut end).unwrap());
    assert_eq!(end["response"]["output"][0]["call_id"], "call");
    assert_eq!(end["response"]["output"][0]["input"], "");
    assert_eq!(end["response"]["usage"]["total_tokens"], 17);
}

#[test]
fn cpr_delivery_requires_content_indices_for_xai_reasoning_summaries() {
    for sse in [false, true] {
        let mut d = adapt(&mut json!({"tools":[patch(),search()]})).unwrap();
        for kind in [
            "response.reasoning_summary_part.added",
            "response.reasoning_summary_text.delta",
            "response.reasoning_summary_text.done",
            "response.reasoning_summary_part.done",
        ] {
            for existing in [None, Some(4)] {
                let mut event = json!({"type":kind,"item_id":"reasoning","output_index":2,"summary_index":1,"sequence_number":22});
                if let Some(i) = existing {
                    event["content_index"] = i.into();
                }
                let wire = if sse {
                    format!("event: {kind}\ndata: {event}\n\n")
                } else {
                    event.to_string()
                };
                let bytes = d.wire(wire.as_bytes(), sse).unwrap().unwrap();
                let text = std::str::from_utf8(&bytes).unwrap();
                let data = if sse {
                    text.split_once("data: ").unwrap().1.trim()
                } else {
                    text
                };
                let parsed: Value = serde_json::from_str(data).unwrap();
                event["content_index"] = existing.unwrap_or(1).into();
                assert_eq!(parsed, event);
            }
        }
    }
}
