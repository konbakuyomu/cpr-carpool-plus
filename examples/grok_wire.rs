//! Offline JSON-lines test driver. Stdin: one {"request":...}, followed by
//! {"event":...} (WS/JSON) or {"sse":"..."} payloads. Never opens a socket.
use cpr_carpool_plus::grok::{Decoder, adapt};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut decoder = Decoder::default();
    for line in io::stdin().lock().lines() {
        let mut value: Value = serde_json::from_str(&line?)?;
        let out = if let Some(body) = value.get_mut("request") {
            decoder = adapt(body)?;
            body.take()
        } else if let Some(data) = value["sse"].as_str() {
            json!(
                decoder
                    .wire(data.as_bytes(), true)?
                    .map(String::from_utf8)
                    .transpose()?
            )
        } else {
            let event = &mut value["event"];
            if decoder.event(event)? {
                event.take()
            } else {
                Value::Null
            }
        };
        println!("{out}");
        io::stdout().flush()?;
    }
    Ok(())
}
