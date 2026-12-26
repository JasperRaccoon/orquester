//! Port of apps/daemon/src/boxes/agent-ssh/ssh-files.ts
//!
//! Agent SSH (spec 2026-11-22 §4.3): the text of the files Orquester writes for an `orq-<name>` alias (its `~/.ssh/orquester/<name>.conf`, the pinned
//! `known_hosts` lines) and the opt-in `Include` line in the owner's `~/.ssh/config`. Pure; the service does the I/O.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentSshKeyTag, agent_ssh_key_comment, parse_agent_ssh_key_comment};
use orq_config_3::config_pkg::SSH_CONFIG_INCLUDE_LINE;
use rt::{Error, Result, re, str16};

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

fn assert_plain<'v>(value: &'v str, what: &str) -> Result<&'v str> {
    if value.contains(['"', '\r', '\n', '\0']) {
        return Err(Error::new(format!("The {what} holds a character an ssh config cannot carry.")));
    }
    Ok(value)
}

/// An ssh_config argument: `%` doubled (ssh's token escape), quoted when it holds whitespace.
fn config_arg(value: &str, what: &str) -> Result<String> {
    let escaped = assert_plain(value, what)?.replace('%', "%%");
    Ok(if escaped.contains(str16::is_whitespace) { format!("\"{escaped}\"") } else { escaped })
}

/// One POSIX shell word (ssh runs a ProxyCommand with `/bin/sh -c`), `%` doubled for ssh.
fn shell_word(value: &str) -> Result<String> {
    let value = assert_plain(value, "ProxyCommand")?;
    Ok(format!("'{}'", value.replace('\'', r"'\''")).replace('%', "%%"))
}

/// The whole `<name>.conf`: one `Host orq-<name>` block, every path absolute. Fails when a value holds a character an ssh config cannot carry.
pub fn render_alias_config(config: &AliasConfig) -> Result<String> {
    let alias = assert_plain(&config.alias, "alias")?;
    let mut lines = vec![MANAGED_CONF_MARKER.to_owned(), format!("# {}", agent_ssh_key_comment(&config.tag)?), format!("Host {alias}")];
    match &config.transport {
        AliasTransport::Forward { port } => lines.extend(["  HostName 127.0.0.1".to_owned(), format!("  Port {port}")]),
        AliasTransport::Proxy { .. } => lines.push(format!("  HostName {alias}")),
    }
    lines.extend([
        format!("  User {}", config_arg(&config.user, "user name")?),
        format!("  IdentityFile {}", config_arg(&config.identity_file, "key path")?),
        "  IdentitiesOnly yes".to_owned(),
        format!("  UserKnownHostsFile {}", config_arg(&config.known_hosts_file, "known_hosts path")?),
        format!("  HostKeyAlias {alias}"),
        "  StrictHostKeyChecking yes".to_owned(),
        "  UpdateHostKeys no".to_owned(),
        "  ServerAliveInterval 30".to_owned(),
    ]);
    if let AliasTransport::Proxy { command } = &config.transport {
        let words = command.iter().map(|word| shell_word(word)).collect::<Result<Vec<String>>>()?;
        lines.push(format!("  ProxyCommand {}", words.join(" ")));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// A managed config's alias, tag and `User`; `None` when it is not ours.
pub fn parse_managed_config(content: &str) -> Option<ManagedConfig> {
    let lines: Vec<&str> = content.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    if lines.first() != Some(&MANAGED_CONF_MARKER) {
        return None;
    }
    let tag = parse_agent_ssh_key_comment(&re!(r"^#\s*").replace(lines.get(1).copied().unwrap_or_default(), ""));
    let host = lines.iter().find_map(|line| re!(r"^Host\s+(\S+)\s*$").exec(line)?.get(1));
    let (Some(tag), Some(host)) = (tag, host) else { return None };
    let user = lines.iter().find_map(|line| re!(r#"^\s+User\s+"?([^"]+?)"?\s*$"#).exec(line)?.get(1));
    Some(ManagedConfig { alias: host.to_owned(), tag, user: user.map(|user| user.replace("%%", "%")) })
}

/// A host public key (`<type> <base64>[ comment]`) as `<type> <base64>`; `None` when it is not one.
pub fn normalize_host_key(text: &str) -> Option<String> {
    let parts = re!(r"\s+").split(str16::trim(text));
    let (kind, key) = (parts.first()?, parts.get(1)?);
    let readable = re!(r"^[a-z0-9@.-]+$", "i").test(kind) && re!(r"^[A-Za-z0-9+/]+={0,3}$").test(key);
    readable.then(|| format!("{kind} {key}"))
}

/// The pinned `known_hosts` file: one line per host key of every alias, sorted by alias.
pub fn render_known_hosts(pins: &IndexMap<String, Vec<String>>) -> String {
    let mut aliases: Vec<&String> = pins.keys().collect();
    aliases.sort_by(|a, b| str16::compare(a, b));
    let mut content = String::new();
    for alias in aliases {
        for key in pins.get(alias).into_iter().flatten() {
            content.push_str(&format!("{alias} {key}\n"));
        }
    }
    content
}

/// The pins of a `known_hosts` file written by [`render_known_hosts`]: alias → its keys.
pub fn parse_known_hosts(content: &str) -> IndexMap<String, Vec<String>> {
    let mut pins: IndexMap<String, Vec<String>> = IndexMap::new();
    for line in content.split('\n') {
        let parts = re!(r"\s+").split(str16::trim(line));
        let Some((alias, rest)) = parts.split_first() else { continue };
        let Some(key) = normalize_host_key(&rest.join(" ")) else { continue };
        if alias.is_empty() || alias.starts_with('#') {
            continue;
        }
        pins.entry((*alias).to_owned()).or_default().push(key);
    }
    pins
}

fn is_include_line(line: &str) -> bool {
    str16::trim(line) == SSH_CONFIG_INCLUDE_LINE
}

/// `~/.ssh/config` with `SSH_CONFIG_INCLUDE_LINE` as its first line (an `Include` after a `Host` block would apply only inside it). Nothing else
/// changes; an occurrence lower down moves up.
pub fn with_include_line(content: &str) -> String {
    let mut lines = content.split('\n');
    if lines.next().is_some_and(is_include_line) && !lines.any(is_include_line) {
        return content.to_owned();
    }
    let newline = if content.contains("\r\n") { "\r\n" } else { "\n" };
    format!("{SSH_CONFIG_INCLUDE_LINE}{newline}{}", without_include_line(content))
}

/// `~/.ssh/config` without `SSH_CONFIG_INCLUDE_LINE`; every other byte stays.
pub fn without_include_line(content: &str) -> String {
    let kept: Vec<&str> = content.split('\n').filter(|line| !is_include_line(line)).collect();
    kept.join("\n")
}

#[cfg(test)]
#[path = "ssh_files_test.rs"]
mod ssh_files_test;
