//! What the original did, recorded by `tests/oracle/*.mjs`.
use rt::json::Value;

pub(crate) fn golden(name: &str) -> Value {
    let path = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
    rt::json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}
pub(crate) fn list(of: &Value) -> &Vec<Value> {
    of.as_array().unwrap()
}
/// `{ error }` as the generators write a rejection down.
pub(crate) fn problem(e: &rt::Error) -> Value {
    let mut error = serde_json::json!({ "name": e.name(), "message": e.message() });
    for (key, value) in e.props() {
        error[key] = value.clone();
    }
    serde_json::json!({ "error": error })
}
