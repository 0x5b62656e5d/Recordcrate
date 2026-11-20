use crate::Error;
use serde_json::{Value, json};

pub async fn handle(method: String, _params: Option<Value>) -> Option<Result<Value, Error>> {
    match method.as_str() {
        "ping" => Some(Ok(ping())),
        _ => None,
    }
}

fn ping() -> Value {
    json!({ "name": "recordcrate-drivers", "version": env!("CARGO_PKG_VERSION") })
}
