//! Port of apps/daemon/src/agent-host/boxes/launch-info.ts
//!
//! The box a thread's CLI runs in (spec 2026-10-19 §8.5): the field-wise validation of [`HostThreadBox`] as it arrives on a create,
//! fork or identity request and as `launch.json` keeps it, plus the path mapping every box launch goes through.
//!
//! Pure: the orchestrator's launch-config store and the daemon's tests use it without anything that talks to a box.
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_api_5::api_pkg::{BoxOs, BoxPathMap};
use serde_json::Value;

/// A [`BoxPathMap`], or `None` for anything else (a newer build's kind is not guessed at).
pub fn parse_box_path_map(value: &Value) -> Option<BoxPathMap> {
    todo!()
}

/// A [`HostThreadBox`], or `None` when the value is not one. Used for the requests that carry one and for `launch.json`; a box field
/// that does not read is reported by the caller (a box thread must never quietly run on this machine instead). Unknown fields are
/// dropped.
pub fn parse_host_thread_box(value: &Value) -> Option<HostThreadBox> {
    todo!()
}

/// What [`box_path_syntax`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxPathSyntax {
    /// `/` or `\`.
    pub sep: &'static str,
    /// `:` or `;`.
    pub delimiter: &'static str,
}

/// The path separator and PATH delimiter of a box's OS.
pub fn box_path_syntax(os: BoxOs) -> BoxPathSyntax {
    if os == BoxOs::Win32 { BoxPathSyntax { sep: "\\", delimiter: ";" } } else { BoxPathSyntax { sep: "/", delimiter: ":" } }
}

/// Join box path segments with the box's own separator (no normalisation beyond that).
pub fn join_box_path(os: BoxOs, base: &str, segments: &[&str]) -> String {
    todo!()
}

/// Map a host path into the box (`host_to_box_path`, identity on POSIX boxes). A value that is not an absolute POSIX path is
/// returned unchanged: env values and arguments are passed through this, and only paths move. A PATH-like list of absolute paths
/// maps entry by entry.
pub fn map_host_value(paths: &BoxPathMap, value: &str) -> String {
    todo!()
}
