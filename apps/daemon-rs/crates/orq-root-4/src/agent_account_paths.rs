//! Port of apps/daemon/src/agent-account-paths.ts
use orq_config_3::config_pkg::AgentAccountAgent;
use rt::path::join;
use rt::{ErrorClass, Regex, Result, fs, re, str16};
use std::borrow::Cow;
use std::sync::LazyLock;

/// The file in an account home that holds the account's id.
pub const ACCOUNT_MARKER: &str = ".orq-account";

/// What a managed account's id looks like (`randomUUID`): one safe path segment, its home's directory name.
pub static ACCOUNT_ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| re!(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").clone());

/// The file each CLI keeps its login in, inside the account home: TS `CREDENTIAL_FILENAME[agent]`.
pub const fn credential_filename(agent: AgentAccountAgent) -> &'static str {
    match agent {
        AgentAccountAgent::Claude => ".credentials.json",
        AgentAccountAgent::Codex | AgentAccountAgent::Grok => "auth.json",
    }
}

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
    // The home must not itself be a symlink (a swapped link could redirect writes).
    let Ok(st) = fs::lstat(home).await else {
        return Err(AgentAccountError::new(format!("Account home is missing: {agent}/{id}")).into());
    };
    if st.is_symbolic_link() {
        return Err(AgentAccountError::new(format!("Account home is a symlink: {agent}/{id}")).into());
    }
    // Canonicalize both sides so /var vs /private/var and any parent symlink can't fool us.
    let real_root = fs::realpath(accounts_dir).await?;
    let expected = join(&[&real_root, agent, id, "home"]);
    let real_home = fs::realpath(home).await?;
    if real_home != expected {
        return Err(AgentAccountError::new(format!("Account home is outside the accounts dir: {agent}/{id}")).into());
    }
    let Ok(marker) = fs::read_file_to_string(&join(&[home, ACCOUNT_MARKER])).await else {
        return Err(AgentAccountError::new(format!("Account marker missing: {agent}/{id}")).into());
    };
    if str16::trim(&marker) != id {
        return Err(AgentAccountError::new(format!("Account marker mismatch: {agent}/{id}")).into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "agent_account_paths_test.rs"]
mod agent_account_paths_test;
