//! Port of packages/api/src/agent-ssh.ts
//!
//! Direct SSH for agents (spec docs/superpowers/specs/2026-11-22-tailnet-machines-and-agent-ssh-design.md §4.3): `ssh orq-<name>` from
//! an agent's bash reaches a box or machine through the daemon's connection to `orq-agent`: Phase 1 tunnels to the machine's own sshd
//! (`openTcp(22)`), Phase 2 to `orq-agent`'s built-in server (the `ssh` channel, `box_protocol`).
//!
//! The alias scheme, the `authorized_keys` tag and the ProxyCommand helper's socket protocol are shared here. Paths (per-chat keys,
//! `~/.ssh/orquester/<name>.conf`, the proxy socket) are config-package helpers: `agent_chat_thread_ssh_dir`,
//! `managed_ssh_config_path`, `ssh_proxy_socket_path`.

use serde::{Deserialize, Serialize};

/// Every Orquester alias starts with this (`orq-jasper`).
pub const AGENT_SSH_ALIAS_PREFIX: &str = "orq-";

/// Longest `<name>` part of an alias.
pub const AGENT_SSH_ALIAS_NAME_MAX: usize = 40;

/// The alias name (`<name>` of `orq-<name>`) for a box or machine label: lowercase ASCII letters, digits and single dashes,
/// at most [`AGENT_SSH_ALIAS_NAME_MAX`] characters; null when nothing usable is left. Callers make it unique (`-2`, `-3`, …)
/// among the aliases they hold.
pub fn agent_ssh_alias_name(label: &str) -> Option<String> {
    let slug = rt::str16::nfkd(label);
    let slug = rt::re!(r"[\u0300-\u036f]", "g").replace(&slug, "").to_lowercase();
    let slug = rt::re!(r"[^a-z0-9]+", "g").replace(&slug, "-");
    // ASCII from here on: characters are bytes.
    let slug = slug.trim_matches('-');
    let slug = slug[..slug.len().min(AGENT_SSH_ALIAS_NAME_MAX)].trim_end_matches('-');
    (!slug.is_empty()).then(|| slug.to_owned())
}

/// `orq-<name>` for an alias name from [`agent_ssh_alias_name`].
pub fn agent_ssh_alias(name: &str) -> String {
    format!("{AGENT_SSH_ALIAS_PREFIX}{name}")
}

/// Who an Orquester key was added for: a chat's key (`threadId`), or a machine-level Free-use key (null).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSshKeyTag {
    pub thread_id: Option<String>,
    pub box_id: String,
}

const TAG_PREFIX: &str = "orquester";
fn tag_value() -> &'static rt::Regex {
    rt::re!(r"^[A-Za-z0-9._-]{1,128}$")
}

/// The comment on every public key Orquester authorizes (Phase 1 `authorized_keys` lines, Phase 2 `ssh.keys`): `orquester
/// chat=<threadId> box=<boxId>`, or `orquester box=<boxId>` for a machine-level key. Cleanup removes exactly the lines whose
/// comment parses to its tag.
///
/// An error when an id holds anything but letters, digits, `.`, `_` and `-`.
pub fn agent_ssh_key_comment(tag: &AgentSshKeyTag) -> rt::Result<String> {
    if !tag_value().test(&tag.box_id) || tag.thread_id.as_deref().is_some_and(|id| !tag_value().test(id)) {
        return Err(rt::Error::new("A key tag holds only ids of letters, digits, '.', '_' and '-'."));
    }
    Ok(match &tag.thread_id {
        None => format!("{TAG_PREFIX} box={}", tag.box_id),
        Some(thread_id) => format!("{TAG_PREFIX} chat={thread_id} box={}", tag.box_id),
    })
}

/// The tag of an Orquester key comment; null for any other comment (a key Orquester did not add).
pub fn parse_agent_ssh_key_comment(comment: &str) -> Option<AgentSshKeyTag> {
    let found = rt::re!(r"^orquester(?: chat=([^\s]+))? box=([^\s]+)$").exec(rt::str16::trim(comment))?;
    let (thread_id, box_id) = (found.get(1), found.get(2)?);
    if !tag_value().test(box_id) || thread_id.is_some_and(|id| !tag_value().test(id)) {
        return None;
    }
    Some(AgentSshKeyTag { thread_id: thread_id.map(str::to_owned), box_id: box_id.to_owned() })
}

// The ProxyCommand helper ↔ daemon socket (`sshProxySocketPath`)

pub const SSH_PROXY_PROTOCOL_VERSION: i64 = 1;

/// The helper's first write: this JSON and `\n`. The alias's config file passes `threadId` for a per-chat alias (absent for a
/// machine-level one); the daemon checks the alias is live for it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshProxyRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub v: i64,
    pub alias: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// The daemon's one-line JSON answer. After `ok: true` the socket carries raw SSH bytes both ways until either side closes;
/// `via` says which server answers (`ssh-server`: Phase 2's built-in one, `sshd`: Phase 1's tunnel to port 22). On `ok:
/// false` the daemon closes and the helper prints `message` (and `fix`) to stderr and exits 255, as ssh does for connection
/// failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshProxyResponse {
    /// `ok: true`
    Ok { via: SshProxyVia },
    /// `ok: false`
    Refused(SshProxyRefusal),
}

rt::string_enum! {
    /// Which server answers.
    pub enum SshProxyVia { SshServer = "ssh-server", Sshd = "sshd" }
}

/// [`SshProxyResponse::Refused`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshProxyRefusal {
    pub code: SshProxyErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

impl Serialize for SshProxyResponse {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Tagged<T> {
            ok: bool,
            #[serde(flatten)]
            rest: T,
        }
        #[derive(Serialize)]
        struct Via {
            via: SshProxyVia,
        }
        match self {
            SshProxyResponse::Ok { via } => Tagged { ok: true, rest: Via { via: *via } }.serialize(serializer),
            SshProxyResponse::Refused(refusal) => Tagged { ok: false, rest: refusal }.serialize(serializer),
        }
    }
}
impl<'de> Deserialize<'de> for SshProxyResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.get("ok").and_then(serde_json::Value::as_bool).ok_or_else(|| D::Error::missing_field("ok"))? {
            let via = value.get("via").cloned().ok_or_else(|| D::Error::missing_field("via"))?;
            return Ok(SshProxyResponse::Ok { via: serde_json::from_value(via).map_err(D::Error::custom)? });
        }
        serde_json::from_value(value).map(SshProxyResponse::Refused).map_err(D::Error::custom)
    }
}

rt::string_enum! {
    /// - `ALIAS_UNKNOWN`: no live alias of that name (revoked, box destroyed, lease ended);
    /// - `NOT_ALLOWED`: the alias exists but not for this chat, or the machine is no longer Free use with Commands and SSH on;
    /// - `MACHINE_OFFLINE`: `orq-agent` is not connected;
    /// - `SSH_UNAVAILABLE`: neither the built-in server nor a reachable sshd;
    /// - `BAD_REQUEST`: the first line was not a valid [`SshProxyRequest`].
    pub enum SshProxyErrorCode {
        AliasUnknown = "ALIAS_UNKNOWN",
        NotAllowed = "NOT_ALLOWED",
        MachineOffline = "MACHINE_OFFLINE",
        SshUnavailable = "SSH_UNAVAILABLE",
        BadRequest = "BAD_REQUEST",
    }
}
default_is!(SshProxyErrorCode::AliasUnknown);

#[cfg(test)]
#[path = "machines_test.rs"]
mod machines_test;
