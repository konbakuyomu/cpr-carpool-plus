pub mod bridge;
pub mod capabilities;
pub mod http;
pub mod management;
pub mod portal;
mod portal_history;
pub mod request;
pub mod scheduler;

use gateway_plugin_sdk::call::middleware::MiddlewareHeader;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn fleet(name: &str) -> bool {
    name.get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("x-fleet-"))
}

fn header<'a>(headers: &'a [MiddlewareHeader], name: &str) -> Result<Option<&'a str>, ()> {
    let mut matches = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(());
    }
    std::str::from_utf8(&first.value).map(Some).map_err(|_| ())
}
