//! Port of apps/daemon/src/agent-host/orchestration/version-gate.ts
//!
//! Agent host: the minimum-CLI-version gate.
//!
//! An out-of-range CLI is refused **with the required version in the message** at session start, rather than started and allowed to fail on
//! the first unrecognised frame. A version the probe could not read is never a refusal: we cannot tell, and refusing on "unknown" would
//! make a working install unusable.
use orq_agent_host_support_2::agent_host::support::minimum_version::meets_minimum_version;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::str16;

/// The host-side floor: OpenCode and Antigravity have a pinned one, the other adapters declare their validated range themselves.
const fn minimum_cli_version(adapter: AgentAdapterId) -> Option<&'static str> {
    match adapter {
        AgentAdapterId::Opencode => Some("1.14.19"),
        AgentAdapterId::Antigravity => Some("1.5.1"),
        AgentAdapterId::Claude | AgentAdapterId::Codex | AgentAdapterId::Grok | AgentAdapterId::Unknown(_) => None,
    }
}

/// [`check_minimum_version`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionGateResult {
    pub ok: bool,
    /// Why not, for the user. Present exactly when `ok` is false.
    pub message: Option<String>,
}

/// Whether `version` of the adapter's CLI may be used. `None`, like a blank one, is unknown, and passes.
pub fn check_minimum_version(adapter: AgentAdapterId, version: Option<&str>) -> VersionGateResult {
    let ok = VersionGateResult { ok: true, message: None };
    let Some(minimum) = minimum_cli_version(adapter) else { return ok };
    // Unknown is not out-of-range.
    let Some(version) = version.filter(|version| !str16::trim(version).is_empty()) else { return ok };
    // A leading `v` and a pre-release or build tag do not count.
    let release = str16::trim(version);
    let release = release.strip_prefix(['v', 'V']).unwrap_or(release).split(['-', '+']).next();
    if meets_minimum_version(release, minimum) {
        return ok;
    }
    VersionGateResult {
        ok: false,
        message: Some(format!(
            "{adapter} {version} is too old for chat: version {minimum} or newer is required. Update it from Settings → Agents."
        )),
    }
}
