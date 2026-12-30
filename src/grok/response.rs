use super::{Result, Tool};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Decoder {
    pub cached_web_unavailable: bool,
    pub(super) names: BTreeMap<String, Tool>,
    pub(super) pending: BTreeMap<u64, Pending>,
    pub(super) buffered: usize,
    pub(super) reasoning_ids: BTreeSet<String>,
    pub(super) reasoning_by_index: BTreeMap<u64, (String, String)>,
}

pub(super) struct Pending {
    tool: Tool,
    id: Value,
    call_id: Value,
    args: String,
    quoted: bool,
    escaped: bool,
    delivered: bool,
}

fn decode(input: &str, tool: &Tool) -> Result<Value> {
    let v: Value = serde_json::from_str(input).map_err(|_| "上游工具参数不是完整 JSON")?;
    let obj = v.as_object().ok_or("上游工具参数必须为对象")?;
    match tool {
        Tool::Custom(_) if obj.len() == 1 && v["input"].is_string() => Ok(v["input"].clone()),
        Tool::Search if v["query"].is_string() => Ok(v),
        _ => Err("上游工具参数不符合声明"),
    }
}

// CPR 3.70 tracks both text and reasoning parts by (output_index, content_index)
// once any frame has changed. xAI numbers reasoning summaries with summary_index.
fn summary_event(kind: &str) -> bool {
    matches!(
        kind,
        "response.reasoning_summary_part.added"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_summary_part.done"
    )
}
impl Decoder {
    pub fn active(&self) -> bool {
        !self.names.is_empty()
    }

    // xAI sometimes resumes a reasoning item after a web search using its
    // earlier id at a new index. CPR requires a distinct id per output slot.
    // Remember only identities for this response, never the reasoning itself.
    fn reasoning_item(&mut self, index: u64, item: &mut Value) -> Result<()> {
        if item["type"] != "reasoning" {
            return Ok(());
        }
        let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(());
        };
        if let Some((source, target)) = self.reasoning_by_index.get(&index) {
            if id != source {
                return Err("推理条目标识变化");
            }
            if source != target {
                item["id"] = target.as_str().into();
            }
            return Ok(());
        }
        if self.reasoning_by_index.len() >= 4096 || id.len() > 1024 {
            return Err("推理条目标识过多或过长");
        }
        let source = id.to_owned();
        let mut target = source.clone();
        if !self.reasoning_ids.insert(target.clone()) {
            let digest = hex::encode(Sha256::digest(source.as_bytes()));
            target = format!("rs_cpr_{index}_{}", &digest[..24]);
            if !self.reasoning_ids.insert(target.clone()) {
                return Err("推理条目标识冲突");
            }
            item["id"] = target.as_str().into();
        }
        self.reasoning_by_index.insert(index, (source, target));
        Ok(())
    }

    fn restore(&self, item: &mut Value, added: bool, interrupted: bool) -> Result<Option<Tool>> {
        if item["type"] != "function_call" {
            return Ok(None);
        }
        let Some(tool) = item["name"].as_str().and_then(|n| self.names.get(n)) else {
            return Ok(None);
        };
        match tool {
            Tool::Group(namespace, name) => {
                item["namespace"] = namespace.as_str().into();
                item["name"] = name.as_str().into();
            }
            Tool::Custom(name) => {
                let args = item
                    .as_object_mut()
                    .unwrap()
                    .remove("arguments")
                    .unwrap_or_default();
                item["type"] = "custom_tool_call".into();
                item["name"] = name.as_str().into();
                item["input"] = if added {
                    "".into()
                } else if interrupted {
                    decode(args.as_str().unwrap_or_default(), tool).unwrap_or_else(|_| "".into())
                } else {
                    decode(args.as_str().unwrap_or_default(), tool)?
                };
            }
            Tool::Search => {
                item["type"] = "tool_search_call".into();
                item["execution"] = "client".into();
                item.as_object_mut().unwrap().remove("name");
                item["arguments"] = if added {
                    serde_json::json!({})
                } else if interrupted {
                    decode(item["arguments"].as_str().unwrap_or_default(), tool)
                        .unwrap_or_else(|_| serde_json::json!({}))
                } else {
                    decode(item["arguments"].as_str().unwrap_or_default(), tool)?
                };
            }
            Tool::Plain(_) => unreachable!(),
        }
        Ok(Some(tool.clone()))
    }

    /// false suppresses intermediate JSON wrapper fragments. A complete custom
    /// string is delivered as one delta, preserving escapes across chunk splits.
    pub fn event(&mut self, event: &mut Value) -> Result<bool> {
        if self.active()
            && let Some(index) = event["output_index"].as_u64()
        {
            if matches!(
                event["type"].as_str(),
                Some("response.output_item.added" | "response.output_item.done")
            ) {
                if let Some(item) = event.get_mut("item") {
                    self.reasoning_item(index, item)?;
                }
            } else if let Some((source, target)) = self.reasoning_by_index.get(&index)
                && source != target
                && event["item_id"] == source.as_str()
            {
                event["item_id"] = target.as_str().into();
            }
        }
        match event["type"].as_str() {
            Some(kind) if self.active() && summary_event(kind) => {
                if event.get("content_index").is_none()
                    && let Some(index) = event["summary_index"].as_u64()
                {
                    event["content_index"] = index.into();
                }
            }
            Some("response.output_item.added" | "response.output_item.done") => {
                let added = event["type"] == "response.output_item.added";
                let Some(tool) = self.restore(&mut event["item"], added, false)? else {
                    return Ok(true);
                };
                let Some(index) = event["output_index"].as_u64() else {
                    return Err("工具响应缺少索引");
                };
                let item = &event["item"];
                if added {
                    if self.pending.len() >= 1024 || self.pending.contains_key(&index) {
                        return Err("重复或过多的工具调用");
                    }
                    self.pending.insert(
                        index,
                        Pending {
                            tool,
                            id: item["id"].clone(),
                            call_id: item["call_id"].clone(),
                            args: String::new(),
                            quoted: false,
                            escaped: false,
                            delivered: false,
                        },
                    );
                } else if let Some(p) = self.pending.remove(&index) {
                    self.buffered -= p.args.len();
                    if p.tool != tool || p.id != item["id"] || p.call_id != item["call_id"] {
                        return Err("工具调用身份变化");
                    }
                }
            }
            Some(
                "response.function_call_arguments.delta" | "response.function_call_arguments.done",
            ) => {
                let Some(p) = event["output_index"]
                    .as_u64()
                    .and_then(|i| self.pending.get_mut(&i))
                else {
                    return Ok(true);
                };
                if event.get("item_id").is_some_and(|id| *id != p.id)
                    || event.get("call_id").is_some_and(|id| *id != p.call_id)
                {
                    return Err("工具参数调用 ID 不匹配");
                }
                if let Tool::Group(ns, name) = &p.tool {
                    if event.get("name").is_some() {
                        event["name"] = name.as_str().into();
                        event["namespace"] = ns.as_str().into();
                    }
                } else if p.tool == Tool::Search {
                    // Codex consumes tool_search_call.arguments on output_item.done.
                    return Ok(false);
                } else if event["type"] == "response.function_call_arguments.delta" {
                    let chunk = event["delta"].as_str().ok_or("工具增量格式无效")?;
                    self.buffered += chunk.len();
                    if self.buffered > 8 * 1024 * 1024 {
                        return Err("工具参数过大");
                    }
                    p.args.push_str(chunk);
                    for c in chunk.bytes() {
                        if p.escaped {
                            p.escaped = false;
                        } else if c == b'\\' && p.quoted {
                            p.escaped = true;
                        } else if c == b'"' {
                            p.quoted = !p.quoted;
                        }
                    }
                    if p.quoted || p.delivered || !chunk.trim_end().ends_with('}') {
                        return Ok(false);
                    }
                    let input = decode(&p.args, &p.tool)?;
                    p.delivered = true;
                    event["type"] = "response.custom_tool_call_input.delta".into();
                    event["delta"] = input;
                } else {
                    let args = event
                        .as_object_mut()
                        .unwrap()
                        .remove("arguments")
                        .unwrap_or_default();
                    event["type"] = "response.custom_tool_call_input.done".into();
                    event["input"] = decode(args.as_str().unwrap_or(&p.args), &p.tool)?;
                    if let Tool::Custom(name) = &p.tool
                        && event.get("name").is_some()
                    {
                        event["name"] = name.as_str().into();
                    }
                }
            }
            _ => {
                let interrupted = matches!(
                    event["type"].as_str(),
                    Some("response.incomplete" | "response.failed")
                );
                let response = if event["response"].is_object() {
                    &mut event["response"]
                } else {
                    event
                };
                let interrupted = interrupted
                    || matches!(response["status"].as_str(), Some("incomplete" | "failed"));
                if let Some(items) = response.get_mut("output").and_then(Value::as_array_mut) {
                    let streamed = !self.reasoning_by_index.is_empty();
                    for (index, item) in items.iter_mut().enumerate() {
                        // Partial/failed terminals may omit some earlier slots.
                        // Only apply a streamed alias to the matching source.
                        if self.active()
                            && (!streamed
                                || self
                                    .reasoning_by_index
                                    .get(&(index as u64))
                                    .is_some_and(|(source, _)| item["id"] == source.as_str()))
                        {
                            self.reasoning_item(index as u64, item)?;
                        }
                        self.restore(item, false, interrupted)?;
                    }
                }
            }
        }
        Ok(true)
    }

    /// Input is a complete SDK frame. Preserve comments, non-event frames,
    /// [DONE], unrelated bytes, ids and retry directives.
    pub fn wire(&mut self, bytes: &[u8], sse: bool) -> Result<Option<Vec<u8>>> {
        if bytes.is_empty() || !self.active() {
            return Ok(Some(bytes.to_vec()));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "响应不是 UTF-8")?;
        let mut other = String::new();
        let mut named = None;
        let data = if sse {
            let mut lines = vec![];
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("data:") {
                    lines.push(v.strip_prefix(' ').unwrap_or(v))
                } else if let Some(kind) = line.strip_prefix("event:") {
                    named = Some(kind.trim())
                } else if !line.is_empty() {
                    other.push_str(line);
                    other.push('\n')
                }
            }
            lines.join("\n")
        } else {
            text.into()
        };
        if data.trim().is_empty() || data.trim() == "[DONE]" {
            return Ok(Some(bytes.to_vec()));
        }
        let mut event: Value = serde_json::from_str(&data).map_err(|_| "工具响应 JSON 无效")?;
        if let Some(kind) = named
            && event.is_object()
            && event.get("type").is_none()
        {
            event["type"] = kind.into();
        }
        if !matches!(
            event["type"].as_str(),
            Some(
                "response.output_item.added"
                    | "response.output_item.done"
                    | "response.function_call_arguments.delta"
                    | "response.function_call_arguments.done"
            )
        ) && !event["type"].as_str().is_some_and(summary_event)
            && !event["output_index"]
                .as_u64()
                .and_then(|i| self.reasoning_by_index.get(&i))
                .is_some_and(|(source, target)| {
                    source != target && event["item_id"] == source.as_str()
                })
            && !event["response"]["output"].is_array()
            && !event["output"].is_array()
        {
            return Ok(Some(bytes.to_vec()));
        }
        if !self.event(&mut event)? {
            return Ok(None);
        }
        if sse {
            if named.is_some() {
                let kind = event["type"]
                    .as_str()
                    .filter(|s| !s.chars().any(char::is_control))
                    .ok_or("SSE 事件类型无效")?;
                other.push_str(&format!("event: {kind}\n"));
            }
            Ok(Some(format!("{other}data: {event}\n\n").into_bytes()))
        } else {
            Ok(Some(event.to_string().into_bytes()))
        }
    }
}
