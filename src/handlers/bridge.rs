//! The selected attempt sees the provider and the real request. Restore output
//! *after* CPR has encoded the Responses frames so WS, JSON and SSE use the
//! same decoder without changing provider events or settlement.
use cpr_carpool_plus::grok::{self, Decoder};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::middleware::{MiddlewareBodyFraming, MiddlewareRequestHead},
    client::{MiddlewareResponse, RequestCall},
};
use std::{collections::HashMap, sync::Mutex};

#[derive(Hash, Eq, PartialEq)]
struct Key(String, String);
impl From<&MiddlewareRequestHead> for Key {
    fn from(head: &MiddlewareRequestHead) -> Self {
        Self(head.request_id.clone(), head.client_key_id.clone())
    }
}

#[derive(Default)]
pub struct Bridge(Mutex<HashMap<Key, Option<Decoder>>>);
struct Guard<'a>(&'a Bridge, Key);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().remove(&self.1);
    }
}

fn invalid(message: &'static str) -> PluginFault {
    PluginFault::new(ErrorCode::InvalidInput, message)
}

impl Bridge {
    fn open(&self, head: &MiddlewareRequestHead) -> Result<Guard<'_>, PluginFault> {
        let key = Key::from(head);
        let mut active = self.0.lock().unwrap();
        if active.contains_key(&key) {
            return Err(invalid("重复的请求标识"));
        }
        active.insert(Key::from(head), None);
        Ok(Guard(self, key))
    }

    pub async fn attempt(&self, mut call: RequestCall) -> Result<MiddlewareResponse, PluginFault> {
        let head = &call.request.head;
        let eligible = grok::supported(
            head.provider.as_deref().unwrap_or_default(),
            &head.protocol,
            &head.endpoint,
            head.model.as_deref().unwrap_or_default(),
        );
        let key = Key::from(head);
        let decoder = if eligible {
            if head.body_omitted {
                return Err(invalid("Grok 转换需要 attempt 正文"));
            }
            let mut body = serde_json::from_slice(call.request.body.as_slice())
                .map_err(|_| invalid("Grok 请求格式无效"))?;
            let decoder = grok::adapt(&mut body).map_err(invalid)?;
            call.request
                .replace_body(serde_json::to_vec(&body).map_err(|_| invalid("Grok 转换失败"))?);
            Some(decoder)
        } else {
            None
        };
        {
            let mut active = self.0.lock().unwrap();
            if let Some(slot) = active.get_mut(&key) {
                // Any retry replaces the entire plan before the host delivers a response.
                *slot = decoder;
            } else if eligible {
                return Err(invalid("请在同一插件实例同时启用 request 和 attempt"));
            }
        }
        call.next.run(call.request).await
    }

    pub async fn request(&self, call: RequestCall) -> Result<MiddlewareResponse, PluginFault> {
        let head = &call.request.head;
        if head.protocol != "openai" || head.endpoint != "/v1/responses" {
            return call.next.run(call.request).await;
        }
        let guard = self.open(head)?;
        let mut response = call.next.run(call.request).await?;
        let decoder = self
            .0
            .lock()
            .unwrap()
            .get_mut(&guard.1)
            .and_then(Option::take);
        drop(guard);
        if decoder.as_ref().is_some_and(|d| d.cached_web_unavailable) {
            response.append_header(
                "x-carpool-tool-limit",
                b"cached-web-search-unavailable".to_vec(),
            );
        }
        if let Some(mut decoder) = decoder.filter(Decoder::active)
            && response.status == 200
        {
            let sse = match response.body.framing() {
                Some(MiddlewareBodyFraming::SseEvent) => true,
                Some(MiddlewareBodyFraming::JsonDocument) => false,
                None => return Ok(response),
                _ => return Err(invalid("Grok 响应不是结构化事件")),
            };
            response.body = response.body.map_frames(move |mut frame| {
                match decoder.wire(&frame.payload, sse).map_err(invalid)? {
                    Some(data) => {
                        frame.payload = data;
                        Ok(vec![frame])
                    }
                    None if !frame.terminal => Ok(vec![]),
                    None => Err(invalid("不能丢弃终态事件")),
                }
            })?;
        }
        Ok(response)
    }
}
