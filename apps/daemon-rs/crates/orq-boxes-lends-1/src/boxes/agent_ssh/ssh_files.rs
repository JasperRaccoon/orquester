//! Port of apps/daemon/src/boxes/agent-ssh/ssh-files.ts
//!
//! Agent SSH (spec 2026-11-22 §4.3): the text of the files Orquester writes for an `orq-<name>` alias (its `~/.ssh/orquester/<name>.conf`, the pinned
//! `known_hosts` lines) and the opt-in `Include` line in the owner's `~/.ssh/config`. Pure; the service does the I/O.
use indexmap::IndexMap;
use orq_api_5::api_pkg::AgentSshKeyTag;
use rt::Result;

/// The first line of every config Orquester writes; a `.conf` without it is not touched.
pub const MANAGED_CONF_MARKER: &str = "# Managed by Orquester (agent SSH): rewritten or removed without notice.";

/// How the connection is made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AliasTransport {
    /// A ProxyCommand through the daemon (host): its argv.
    Proxy { command: Vec<String> },
    /// A forward in a project box.
    Forward { port: u16 },
}

/// What [`render_alias_config`] writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AliasConfig {
    /// `orq-<name>`.
    pub alias: String,
    pub tag: AgentSshKeyTag,
    pub user: String,
    pub identity_file: String,
    pub known_hosts_file: String,
    pub transport: AliasTransport,
}

/// What a managed config says about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedConfig {
    pub alias: String,
    pub tag: AgentSshKeyTag,
    pub user: Option<String>,
}

/// The whole `<name>.conf`: one `Host orq-<name>` block, every path absolute. Fails when a value holds a character an ssh config cannot carry.
pub fn render_alias_config(config: &AliasConfig) -> Result<String> {
    todo!()
}

/// A managed config's alias, tag and `User`; `None` when it is not ours.
pub fn parse_managed_config(content: &str) -> Option<ManagedConfig> {
    todo!()
}

/// A host public key (`<type> <base64>[ comment]`) as `<type> <base64>`; `None` when it is not one.
pub fn normalize_host_key(text: &str) -> Option<String> {
    todo!()
}

/// The pinned `known_hosts` file: one line per host key of every alias, sorted by alias.
pub fn render_known_hosts(pins: &IndexMap<String, Vec<String>>) -> String {
    todo!()
}

/// The pins of a `known_hosts` file written by [`render_known_hosts`]: alias → its keys.
pub fn parse_known_hosts(content: &str) -> IndexMap<String, Vec<String>> {
    todo!()
}

/// `~/.ssh/config` with `SSH_CONFIG_INCLUDE_LINE` as its first line (an `Include` after a `Host` block would apply only inside it). Nothing else
/// changes; an occurrence lower down moves up.
pub fn with_include_line(content: &str) -> String {
    todo!()
}

/// `~/.ssh/config` without `SSH_CONFIG_INCLUDE_LINE`; every other byte stays.
pub fn without_include_line(content: &str) -> String {
    todo!()
}
