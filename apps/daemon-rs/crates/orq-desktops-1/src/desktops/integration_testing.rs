//! Port of apps/daemon/src/desktops/integration-testing.ts
//!
//! What the desktop integration tests share, those of the VM desktops too: whether this host can run them, waiting for a manager's desktop, and
//! finding the processes it started.
use super::host_status::resolve_tool;
use super::manager::DesktopManager;
use orq_api_5::api_pkg::DesktopSummary;
use orq_root_5::tmux::{tmux_available, tmux_version_ok};
use rt::Deferred;
use rt::events::Emitter;
use rt::fs::sync;
use std::collections::HashSet;
use std::rc::Rc;

/// Why this host cannot run a desktop and `apps`, or `None`.
pub fn desktop_skip_reason(apps: &[&str]) -> Option<String> {
    let tools = ["Xvnc", "openbox", "dbus-daemon", "tmux"];
    let missing: Vec<&str> = tools.iter().chain(apps).copied().filter(|tool| resolve_tool(tool, None).is_none()).collect();
    if !missing.is_empty() {
        return Some(format!("missing {}", missing.join(", ")));
    }
    (!tmux_available() || !tmux_version_ok()).then(|| "tmux ≥ 3.2 unavailable".into())
}

/// Resolves with the first event matching `predicate`; `None` after `timeout_ms`.
pub async fn next_event<E: Clone + 'static>(events: &Emitter<E>, predicate: impl Fn(&E) -> bool + 'static, timeout_ms: i64) -> Option<E> {
    let found = Deferred::new();
    let promise = found.promise();
    let listener = events.on(move |event| {
        if predicate(event) {
            found.resolve(event.clone());
        }
    });
    let event = rt::time::timeout(timeout_ms, promise).await;
    listener.off();
    event
}

/// The desktop's summary once `predicate` holds: checked now, then on every update.
pub async fn until_desktop(manager: &Rc<DesktopManager>, id: &str, predicate: impl Fn(&DesktopSummary) -> bool + 'static) -> DesktopSummary {
    if let Some(current) = manager.get(id).filter(|current| predicate(current)) {
        return current;
    }
    let wanted = id.to_owned();
    let reached = next_event(&manager.events.updated, move |summary| summary.id == wanted && predicate(summary), 20_000).await;
    reached.unwrap_or_else(|| panic!("timed out waiting for an update, last: {:?}", manager.get(id)))
}

/// Live (non-zombie) processes whose process group is in `pgids`, from /proc.
pub fn live_members(pgids: &HashSet<i64>) -> Vec<String> {
    let mut found = Vec::new();
    for entry in sync::readdir("/proc").unwrap().into_iter().filter(|entry| entry.bytes().all(|byte| byte.is_ascii_digit())) {
        let Ok(stat) = sync::read_file_to_string(&format!("/proc/{entry}/stat")) else { continue };
        let Some(close) = stat.rfind(')') else { continue };
        let fields: Vec<&str> = stat[close + 2..].split(' ').collect();
        if pgids.contains(&fields[2].parse().unwrap()) && fields[0] != "Z" {
            found.push(format!("{entry} {} {}", &stat[..=close], fields[0]));
        }
    }
    found
}
