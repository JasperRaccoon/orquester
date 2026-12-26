//! Port of apps/daemon/src/account-error.ts
//!
//! In its own module so provider modules can fail with route-mapped errors without importing the accounts, which import them back.
use rt::ErrorClass;
use rt::json::{Map, Value};
use std::borrow::Cow;

/// Error carrying the HTTP status the route should reply with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountError {
    pub status: i64,
    pub message: String,
}
impl AccountError {
    pub fn new(status: i64, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}
impl ErrorClass for AccountError {
    fn name(&self) -> Cow<'static, str> {
        "AccountError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}
