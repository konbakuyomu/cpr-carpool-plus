//! Convert only the selected xAI Responses attempt. No tokens, prompts or session
//! state are retained by the decoder.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod response;
pub use response::Decoder;
pub const MODELS: [&str; 4] = ["grok-4.5", "grok-4.6", "grok-4.7", "grok-4.7-build-fast"];

pub fn supported(provider: &str, protocol: &str, endpoint: &str, model: &str) -> bool {
    provider == "xai"
        && protocol == "openai"
        && endpoint == "/v1/responses"
        && MODELS.contains(&model)
}

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tool {
    Custom(String),
    Group(String, String),
    Search,
    Plain(String),
}
impl Tool {
    fn alias(&self) -> String {
        let (prefix, identity) = match self {
            Self::Search => return "cpr_tool_search".into(),
            Self::Custom(name) => (format!("cpr_custom_{name}"), json!(["custom", name])),
            Self::Group(ns, name) => (format!("cpr_{ns}__{name}"), json!(["function", ns, name])),
            Self::Plain(name) => return name.clone(),
        };
        let slug: String = prefix
            .chars()
            .take(43)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!(
            "{slug}_{}",
            &hex::encode(Sha256::digest(identity.to_string()))[..20]
        )
    }
}

fn name(v: &Value) -> Result<&str> {
    v["name"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or("无效的工具名")
}

#[derive(Default)]
struct Tools {
    wire: Vec<Value>,
    names: BTreeMap<String, (Tool, usize)>,
    cached_web: bool,
}
impl Tools {
    fn add(
        &mut self,
        value: &Value,
        namespace: Option<&str>,
        discovered: bool,
    ) -> Result<Vec<String>> {
        let mut wire = value.clone();
        let obj = wire.as_object_mut().ok_or("工具声明格式错误")?;
        let kind = value["type"].as_str().ok_or("缺少工具类型")?;
        let identity = match kind {
            "web_search" if namespace.is_none() && !discovered => {
                match obj.remove("external_web_access") {
                    Some(Value::Bool(false)) => self.cached_web = true,
                    Some(Value::Bool(true)) | None => self.wire.push(wire),
                    _ => return Err("网页搜索权限格式无效"),
                }
                return Ok(vec![]);
            }
            "namespace" if namespace.is_none() => {
                let group = name(value)?;
                let members = value["tools"]
                    .as_array()
                    .filter(|s| !s.is_empty())
                    .ok_or("空工具分组")?;
                let mut result = vec![];
                for member in members {
                    result.extend(self.add(member, Some(group), discovered)?);
                }
                return Ok(result);
            }
            "function" => {
                let tool = name(value)?;
                if let Some(ns) = namespace.or_else(|| value["namespace"].as_str()) {
                    obj.remove("namespace");
                    let desc = value["description"].as_str().unwrap_or_default();
                    obj.insert("description".into(), format!("[{ns}.{tool}] {desc}").into());
                    Tool::Group(ns.into(), tool.into())
                } else {
                    Tool::Plain(tool.into())
                }
            }
            "custom" if namespace.is_none() => {
                let tool = name(value)?;
                let desc = if tool == "apply_patch" {
                    "Edit files. Put the complete literal patch in the input string. Example:\n*** Begin Patch\n*** Update File: file.txt\n@@\n-old\n+new\n*** End Patch\nUse *** Add File: path with +lines for new files."
                } else {
                    value["description"].as_str().unwrap_or_default()
                };
                let grammar = value["format"]["definition"].as_str().unwrap_or_default();
                *obj=json!({"type":"function","description":format!("{desc}\nInput grammar:\n{grammar}"),
                     "parameters":{"type":"object","properties":{"input":{"type":"string"}},"required":["input"],"additionalProperties":false},"strict":true}).as_object().unwrap().clone();
                Tool::Custom(tool.into())
            }
            "tool_search" if value["execution"] == "client" && namespace.is_none() => {
                obj.remove("execution");
                obj.insert("type".into(), "function".into());
                if !obj.contains_key("parameters") {
                    obj.insert("parameters".into(),json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}));
                }
                Tool::Search
            }
            "custom" | "namespace" => return Err("不支持嵌套的自由格式工具或分组"),
            _ if namespace.is_some() || discovered => return Err("不支持的分组或搜索结果类型"),
            _ => {
                self.wire.push(wire);
                return Ok(vec![]);
            }
        };
        obj.remove("defer_loading");
        let alias = identity.alias();
        obj.insert("name".into(), alias.clone().into());
        if let Some((old, index)) = self.names.get(&alias) {
            if old != &identity || (!discovered && self.wire[*index] != wire) {
                return Err("工具别名冲突");
            }
            // The current declaration wins over stale search history.
        } else {
            self.names
                .insert(alias.clone(), (identity, self.wire.len()));
            self.wire.push(wire);
        }
        Ok(vec![alias])
    }

    fn history(&mut self, item: &mut Value) -> Result<()> {
        let kind = item["type"].as_str().unwrap_or_default();
        let mut replacement = match kind {
            // During full history replay Codex serializes absent reasoning
            // content as null. xAI expects an array whenever the key is present.
            "reasoning" if item.get("content") == Some(&Value::Null) => {
                item["content"] = Value::Array(Vec::new());
                return Ok(());
            }
            "custom_tool_call" => {
                let text = item["input"].as_str().ok_or("补丁历史缺少原文")?;
                json!({"type":"function_call","name":Tool::Custom(name(item)?.into()).alias(),
                    "arguments":json!({"input":text}).to_string()})
            }
            "custom_tool_call_output" => {
                json!({"type":"function_call_output","output":item["output"]})
            }
            "tool_search_call" if item["execution"] == "client" => {
                let args = &item["arguments"];
                if !args.is_object() {
                    return Err("工具搜索历史参数无效");
                }
                json!({"type":"function_call","name":Tool::Search.alias(),"arguments":args.to_string()})
            }
            "tool_search_output" if item["execution"] == "client" => {
                let mut aliases = vec![];
                // A historical result cannot re-enable tools after the client
                // withdrew discovery (or switched to an empty tool list).
                let mut archived = Self::default();
                let target = if self
                    .names
                    .get("cpr_tool_search")
                    .is_some_and(|(t, _)| *t == Tool::Search)
                {
                    self
                } else {
                    &mut archived
                };
                for t in item["tools"].as_array().ok_or("工具搜索结果无效")? {
                    aliases.extend(target.add(t, None, true)?);
                }
                json!({"type":"function_call_output","output":json!({"available_functions":aliases}).to_string()})
            }
            "function_call" if item["namespace"].is_string() => {
                let alias = Tool::Group(
                    item["namespace"].as_str().unwrap().into(),
                    name(item)?.into(),
                )
                .alias();
                item.as_object_mut().unwrap().remove("namespace");
                item["name"] = alias.into();
                return Ok(());
            }
            _ => return Ok(()),
        };
        replacement["call_id"] = item["call_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("历史工具缺少调用 ID")?
            .into();
        *item = replacement;
        Ok(())
    }

    fn choice(&self, choice: &mut Value) -> Result<()> {
        if !choice.is_object() {
            return Ok(());
        }
        let identity = match choice["type"].as_str() {
            Some("web_search") if self.cached_web => {
                return Err("当前 Grok 线路不提供缓存网页搜索");
            }
            Some("function") if choice["namespace"].is_string() => Tool::Group(
                choice["namespace"].as_str().unwrap().into(),
                name(choice)?.into(),
            ),
            Some("custom") => Tool::Custom(name(choice)?.into()),
            Some("tool_search") if self.names.contains_key(&Tool::Search.alias()) => Tool::Search,
            Some("allowed_tools") => {
                for c in choice["tools"].as_array_mut().ok_or("工具选择列表无效")? {
                    self.choice(c)?
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        let alias = identity.alias();
        if !self.names.get(&alias).is_some_and(|(t, _)| t == &identity) {
            return Err("未声明的工具选择");
        }
        *choice = json!({"type":"function","name":alias});
        Ok(())
    }
}

pub fn adapt(body: &mut Value) -> Result<Decoder> {
    // Codex output token replay is an optional response projection. xAI
    // rejects it, but accepts reasoning.encrypted_content. Keep history intact.
    if let Some(include) = body.get_mut("include").and_then(Value::as_array_mut)
        && include.iter().any(|v| v == "output.encrypted_content")
    {
        include.retain(|v| v != "output.encrypted_content");
        if include.is_empty() {
            body.as_object_mut().unwrap().remove("include");
        }
    }
    let mut tools = Tools::default();
    if let Some(defs) = body["tools"].as_array() {
        for tool in defs {
            tools.add(tool, None, false)?;
        }
    }
    if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
        for item in items.iter_mut().rev() {
            tools.history(item)?;
        }
    }
    if let Some(choice) = body.get_mut("tool_choice") {
        tools.choice(choice)?;
    }
    if tools.cached_web
        && (tools.wire.is_empty()
            || body["tool_choice"] == "required"
                && !body["tools"]
                    .as_array()
                    .is_some_and(|t| t.iter().any(|v| v["type"] != "web_search")))
    {
        return Err("当前 Grok 线路不提供缓存网页搜索，请停用网页搜索后重试");
    }
    if !tools.wire.is_empty() {
        body["tools"] = Value::Array(tools.wire);
    }
    let names = tools
        .names
        .into_iter()
        .filter_map(|(k, (t, _))| (!matches!(t, Tool::Plain(_))).then_some((k, t)))
        .collect();
    Ok(Decoder {
        names,
        cached_web_unavailable: tools.cached_web,
        ..Default::default()
    })
}
