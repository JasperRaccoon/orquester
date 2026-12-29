pub mod catalog;
pub mod devices;
#[cfg(test)]
mod direct_testing;
pub mod files;
pub mod git;
pub mod images;
pub mod machines;
pub mod notify;
pub mod requests;
pub mod secret_runs;
pub mod secrets;
pub mod tailnet;
pub mod todos;
pub mod usage;
pub mod visuals;
pub mod workflows;
pub mod workflows_guide;

use orq_contracts_1::mcp::daemon_api_contract::DaemonRequestOptions;
use orq_mcp_1::mcp::errors::unwrap;
use orq_mcp_catalog_1::mcp::catalog::contract::{chat_caller, own_chat_claim};
use rt::json::{self, Map, Value};
use serde::de::DeserializeOwned;
use serde_json::json;

// Objects

/// The object `json!({ … })` made.
fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}

/// Makes a body's list readable as `Vec<T>`, `T` a struct whose every field has a default. TS only casts the daemon's rows, so an odd
/// field costs itself and never the row, nor the list; an entry that is no object at all is dropped.
fn tolerate_rows<T: DeserializeOwned>(rows: Option<&mut Value>) {
    let Some(Value::Array(rows)) = rows else { return };
    rows.retain_mut(|row| {
        if json::from_ref::<T>(row).is_ok() {
            return true;
        }
        let Value::Object(fields) = row else { return false };
        fields.retain(|key, value| json::from_value::<T>(json!({ (key.as_str()): value })).is_ok());
        true
    });
}

// Daemon calls

/// `{ query: { … } }`.
fn with_query<const N: usize>(query: [(&str, &str); N]) -> DaemonRequestOptions {
    let query = query.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect();
    DaemonRequestOptions { query: Some(query), ..Default::default() }
}

/// `{ body }`.
fn with_body(body: Value) -> DaemonRequestOptions {
    DaemonRequestOptions { body: Some(body), ..Default::default() }
}

#[cfg(test)]
#[path = "odd_rows_test.rs"]
mod odd_rows_test;
