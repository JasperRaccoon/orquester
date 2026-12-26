//! Port of apps/daemon/src/plugins/errors.ts
use rt::ErrorClass;
use serde_json::{Map, Value};
use std::borrow::Cow;

rt::string_enum! {
    /// A [`PluginsError`]'s `code`.
    pub enum PluginsErrorCode {
        InvalidRequest = "INVALID_REQUEST",
        PluginsUnreadable = "PLUGINS_UNREADABLE",
        PluginUnsupported = "PLUGIN_UNSUPPORTED",
        PluginBusy = "PLUGIN_BUSY",
        PluginEnabled = "PLUGIN_ENABLED",
        NoPreviousVersion = "NO_PREVIOUS_VERSION",
        PluginBundled = "PLUGIN_BUNDLED",
    }
}

/// A refusal the routes answer verbatim: `status` with `{ code, message }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginsError {
    /// 400, 404, 409 or 500.
    pub status: u16,
    pub code: PluginsErrorCode,
    pub message: String,
}
impl PluginsError {
    /// `new PluginsError(status, code, message)`.
    pub fn new(status: u16, code: PluginsErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for PluginsError {
    fn name(&self) -> Cow<'static, str> {
        "PluginsError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}
