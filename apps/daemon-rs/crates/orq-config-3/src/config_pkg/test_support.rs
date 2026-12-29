//! What the tests of the barrel's records share.
use rt::json::{self, Value};
use serde::Serialize;
pub use rt::json::with;

/// `assert.deepEqual(actual, expected)`, on what `actual` serialises to.
#[track_caller]
pub fn same<T: Serialize + ?Sized>(actual: &T, expected: Value) {
    let actual = json::to_value(actual);
    assert!(json::deep_equal(&actual, &expected), "{actual}\nis not\n{expected}");
}
/// `{ ...value, [key]: undefined }`, as JSON has it.
pub fn without(mut value: Value, key: &str) -> Value {
    json::delete(value.as_object_mut().unwrap(), key);
    value
}
/// `JSON.parse(JSON.stringify(value))`.
pub fn plain<T: Serialize + ?Sized>(value: &T) -> Value {
    json::parse(&json::stringify(value)).unwrap()
}
