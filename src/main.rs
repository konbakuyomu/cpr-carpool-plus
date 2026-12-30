mod domain;
mod handlers;
mod ledger;
#[cfg(test)]
mod tests;

use domain::{Config, DecisionCache};
use gateway_plugin_sdk::client::{
    AuthorError, ComposedPlugin, Empty, MiddlewareCall, PluginBuilder, PluginSession,
    SessionConfig, TypedReply, methods,
};
use handlers::{http, request, scheduler};
use std::sync::Arc;

fn plugin(config: Config) -> Result<ComposedPlugin, AuthorError> {
    let config = Arc::new(config);
    let maintenance = Arc::clone(&config);
    let logins = Arc::new(handlers::portal::Logins::default());
    let cache = Arc::new(DecisionCache::default());
    let requests = Arc::clone(&cache);
    let bridge = Arc::new(handlers::bridge::Bridge::default());
    PluginBuilder::from_json(include_bytes!("../plugin.json"))?
        .middleware(move |call: MiddlewareCall| {
            let config = Arc::clone(&config);
            let logins = Arc::clone(&logins);
            let requests = Arc::clone(&requests);
            let bridge = Arc::clone(&bridge);
            async move {
                match call {
                    MiddlewareCall::Http(call) => {
                        http::handle(*call, &config, &logins).await.map(Into::into)
                    }
                    MiddlewareCall::Request(call) => request::handle(*call, &requests, &bridge)
                        .await
                        .map(Into::into),
                    _ => unreachable!("only HTTP and model middleware are declared"),
                }
            }
        })?
        .on(methods::SCHEDULE_ACCOUNT, move |call| {
            let cache = Arc::clone(&cache);
            async move {
                let decision =
                    scheduler::schedule(&call.host, &cache, &call.request, handlers::now_ms())
                        .await?;
                Ok(TypedReply::new(decision))
            }
        })?
        .on(methods::OBSERVE, |call| async move {
            if let gateway_plugin_sdk::call::observation::Event::RequestCompleted(event) =
                call.request
            {
                ledger::observe(&call.host, &event).await?;
            }
            Ok(TypedReply::new(Empty {}))
        })?
        .management(
            handlers::management::registration(),
            handlers::management::handle,
        )?
        .on(methods::RECONCILE, move |call| {
            let config = Arc::clone(&maintenance);
            async move {
                ledger::reconcile::run(&call.host, &config, handlers::now_ms()).await?;
                Ok(TypedReply::new(Empty {}))
            }
        })?
        .build()
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let session = PluginSession::accept(
        tokio::io::stdin(),
        tokio::io::stdout(),
        SessionConfig::default(),
    )
    .await?;
    let config = serde_json::from_value(session.handshake().configuration.clone())?;
    session.run(plugin(config)?).await?;
    Ok(())
}
