use super::{fleet, header, now_ms};
use crate::domain::{Config, EdgeLineRegistry, MemberPolicy, PolicyStore};
use gateway_plugin_sdk::{
    PluginFault,
    call::{data::VerifyClientRequest, middleware::MiddlewareHeader},
    client::{HostClient, HttpBody, HttpCall, HttpResponse},
};
use subtle::ConstantTimeEq;

pub async fn handle(
    mut call: HttpCall,
    config: &Config,
    limits: &super::portal::Logins,
) -> Result<HttpResponse, PluginFault> {
    let (path, query) = call
        .request
        .uri
        .split_once('?')
        .unwrap_or((&call.request.uri, ""));
    if path.starts_with("/v1/") {
        let catalog = path == "/v1/models"
            && call.request.method == "GET"
            && query
                .split('&')
                .any(|p| p.starts_with("client_version=") || p.starts_with("carpool_models="));
        let line = super::capabilities::line(&call.request.headers, "x-fleet-line");
        call.request.headers.retain(|h| !fleet(&h.name));
        if catalog {
            let result = match line {
                Ok(line) => super::capabilities::remote(call, &line).await,
                Err(status) => Err(status),
            };
            return Ok(result.unwrap_or_else(|status| HttpResponse::new(status, HttpBody::empty())));
        }
        return call.next.run(call.request).await;
    }
    if path == "/internal/edge-auth" {
        let source = call
            .context
            .request
            .as_ref()
            .and_then(|r| r.client_ip.as_ref());
        let user = match edge_auth(&call.host, &call.request.headers, source, config, query).await {
            Ok(user) => user,
            Err(status) => return Ok(HttpResponse::new(status, HttpBody::empty())),
        };
        let mut response = HttpResponse::new(204, HttpBody::empty());
        response.headers.push(MiddlewareHeader {
            name: "X-Fleet-Edge-Verified".into(),
            value: b"1".to_vec(),
        });
        if let Some(id) = user {
            response.headers.push(MiddlewareHeader {
                name: "X-Fleet-Edge-User".into(),
                value: id.into_bytes(),
            });
        }
        return Ok(response);
    }
    if matches!(
        path,
        "/carpool-usage/api/codex-models" | "/carpool-usage/api/grok-route"
    ) && call.request.method == "GET"
        && query.is_empty()
    {
        let native = path.ends_with("/grok-route");
        return Ok(
            match super::portal::import_data(call, config, native).await {
                Ok(response) => response,
                Err(status) => HttpResponse::new(status, HttpBody::empty()),
            },
        );
    }
    let source = call
        .context
        .request
        .as_ref()
        .and_then(|r| r.client_ip.as_deref());
    Ok(
        match super::portal::handle(
            &call.host,
            config,
            limits,
            &call.request.method,
            (path, query),
            &call.request.headers,
            source,
        )
        .await
        {
            Ok(r) => r,
            Err(status) => HttpResponse::new(status, HttpBody::empty()),
        },
    )
}

async fn edge_auth(
    host: &HostClient,
    headers: &[MiddlewareHeader],
    source: Option<&String>,
    config: &Config,
    query: &str,
) -> Result<Option<String>, u16> {
    let secret = config
        .edge_auth_secret
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or(403u16)?;
    let provided = header(headers, "x-fleet-edge-secret")
        .map_err(|_| 401u16)?
        .ok_or(401u16)?;
    // 固定比较长度，避免切片长度不同时提前返回。
    let mut supplied = vec![0; secret.len()];
    let n = supplied.len().min(provided.len());
    supplied[..n].copy_from_slice(&provided.as_bytes()[..n]);
    if !bool::from(secret.as_bytes().ct_eq(&supplied) & secret.len().ct_eq(&provided.len())) {
        return Err(401);
    }
    if !config.trusted_internal_sources.is_empty()
        && !source.is_some_and(|ip| config.trusted_internal_sources.contains(ip))
    {
        return Err(403);
    }
    let param = |name: &str| {
        query
            .split('&')
            .filter_map(|s| s.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
    };
    if param("mode") == Some("public-ready") {
        host.get::<EdgeLineRegistry>("lines", "registry")
            .await
            .map_err(|_| 503u16)?;
        return Ok(None);
    }
    let auth = bearer(headers)?;
    let client = host
        .verify_client(VerifyClientRequest {
            authorization: auth.into(),
        })
        .await
        .map_err(|_| 401u16)?;
    let line = header(headers, "x-fleet-line")
        .map_err(|_| 403u16)?
        .or_else(|| param("line"))
        .ok_or(403u16)?;
    let member = host
        .get::<MemberPolicy>("members", &client.client_key_id)
        .await
        .map_err(|_| 503u16)?
        .filter(|m| m.enabled)
        .ok_or(403u16)?;
    let lines = host
        .get::<EdgeLineRegistry>("lines", "registry")
        .await
        .map_err(|_| 503u16)?
        .ok_or(403u16)?;
    if !lines.permits(&member, line, now_ms()) {
        return Err(403);
    }
    Ok(Some(client.client_key_id))
}

pub(super) fn bearer(headers: &[MiddlewareHeader]) -> Result<&str, u16> {
    let auth = header(headers, "authorization")
        .map_err(|_| 401u16)?
        .ok_or(401u16)?;
    let token = auth.strip_prefix("Bearer ").ok_or(401u16)?;
    let data = token.trim_end_matches('=');
    if data.is_empty()
        || !data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
    {
        return Err(401);
    }
    Ok(auth)
}
