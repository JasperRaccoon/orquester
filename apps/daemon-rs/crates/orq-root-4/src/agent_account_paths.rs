//! Port of apps/daemon/src/agent-account-paths.ts
use rt::{ErrorClass, Regex, Result, re};
use std::borrow::Cow;
use std::sync::LazyLock;

/// The file in an account home that holds the account's id.
pub const ACCOUNT_MARKER: &str = ".orq-account";

/// What a managed account's id looks like (`randomUUID`): one safe path segment, its home's directory name.
pub static ACCOUNT_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| re!(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").clone());

/// An account operation the daemon refuses; `message` is shown to the user as is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentAccountError {
    pub message: String,
}
impl AgentAccountError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for AgentAccountError {
    fn name(&self) -> Cow<'static, str> {
        "AgentAccountError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// Fails with an [`AgentAccountError`] unless `home` is `<accounts_dir>/<agent>/<id>/home`, a real directory (no symlink)
/// carrying this id's [`ACCOUNT_MARKER`].
pub async fn assert_owned_account_home(accounts_dir: &str, agent: &str, id: &str, home: &str) -> Result<()> {
    todo!()
}
