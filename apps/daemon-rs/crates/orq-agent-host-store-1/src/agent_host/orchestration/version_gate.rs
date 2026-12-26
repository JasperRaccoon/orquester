//! Port of apps/daemon/src/agent-host/orchestration/version-gate.ts
//!
//! Agent host: the minimum-CLI-version gate (spec §3.2).
//!
//! An out-of-range CLI is refused **with the required version in the message** at session start, rather than started and allowed to fail on
//! the first unrecognised frame. A version the probe could not read is never a refusal: we cannot tell, and refusing on "unknown" would
//! make a working install unusable.
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use rt::{num, str16};
use std::cmp::Ordering;

/// The host-side floor: OpenCode and Antigravity have a pinned one, the other adapters declare their validated range themselves (§10).
const fn minimum_cli_version(adapter: AgentAdapterId) -> Option<&'static str> {
    match adapter {
        AgentAdapterId::Opencode => Some("1.14.19"),
        AgentAdapterId::Antigravity => Some("1.5.1"),
        AgentAdapterId::Claude | AgentAdapterId::Codex | AgentAdapterId::Grok | AgentAdapterId::Unknown(_) => None,
    }
}

/// Numeric-dotted comparison; a trailing pre-release tag is ignored, a part that is no number counts as 0.
fn compare_versions(left: &str, right: &str) -> Ordering {
    fn parts(value: &str) -> Vec<f64> {
        let value = str16::trim(value);
        let value = value.strip_prefix(['v', 'V']).unwrap_or(value);
        let value = value.split(['-', '+']).next().unwrap_or_default();
        value.split('.').map(|part| num::parse_int(part, 10)).map(|part| if part.is_finite() { part } else { 0.0 }).collect()
    }
    let (a, b) = (parts(left), parts(right));
    let part = |version: &[f64], index: usize| version.get(index).copied().unwrap_or(0.0);
    (0..a.len().max(b.len()))
        .map(|index| part(&a, index).total_cmp(&part(&b, index)))
        .find(|order| order.is_ne())
        .unwrap_or(Ordering::Equal)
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
    if compare_versions(version, minimum).is_ge() {
        return ok;
    }
    VersionGateResult {
        ok: false,
        message: Some(format!(
            "{adapter} {version} is too old for chat: version {minimum} or newer is required. Update it from Settings → Agents."
        )),
    }
}
