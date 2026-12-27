//! Port of apps/daemon/src/devices/action-log.ts: each lease's action log (devices spec §9): the last [`DEVICE_ACTION_LOG_LIMIT`]
//! agent and user actions, in memory only (a restart starts it empty), oldest first. The service appends a row for every action and
//! broadcasts it; the panel draws taps and swipes from it.
//!
//! [`DEVICE_ACTION_LOG_LIMIT`]: orq_api_5::api_pkg::DEVICE_ACTION_LOG_LIMIT
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DEVICE_ACTION_LOG_LIMIT, DeviceActionEntry, DeviceActionKind, DeviceActor, DevicePoint};
use rt::str16;
use std::cell::RefCell;
use std::rc::Rc;

const SUMMARY_MAX_CHARS: usize = 200;

/// A row before the log stamps it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceActionDraft {
    /// ISO time; `None`: now.
    pub at: Option<String>,
    pub actor: DeviceActor,
    pub kind: DeviceActionKind,
    pub summary: String,
    pub point: Option<DevicePoint>,
    pub from: Option<DevicePoint>,
    pub to: Option<DevicePoint>,
    pub target: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
}
impl DeviceActionDraft {
    /// `{ actor, kind, summary, ok }`.
    pub fn new(actor: DeviceActor, kind: DeviceActionKind, summary: impl Into<String>, ok: bool) -> Self {
        Self { at: None, actor, kind, summary: summary.into(), point: None, from: None, to: None, target: None, ok, error: None }
    }
}

/// The constructor argument of [`DeviceActionLog`].
#[derive(Clone, Default)]
pub struct DeviceActionLogOptions {
    /// The clock, epoch ms; the wall clock when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// The rows of every lease.
#[derive(Default)]
pub struct DeviceActionLog {
    options: DeviceActionLogOptions,
    logs: RefCell<IndexMap<String, Vec<DeviceActionEntry>>>,
}
impl DeviceActionLog {
    pub fn new(options: DeviceActionLogOptions) -> Self {
        Self { options, logs: RefCell::default() }
    }

    /// Append a row (stamped with an id and time; the summary cut to one short line); returns it.
    pub fn append(&self, lease_id: &str, draft: DeviceActionDraft) -> DeviceActionEntry {
        let summary = rt::re!(r"\s+", "g").replace(&draft.summary, " ");
        let summary = str16::trim(&summary);
        let summary = if str16::len(summary) > SUMMARY_MAX_CHARS {
            format!("{}…", str16::slice(summary, 0, SUMMARY_MAX_CHARS as i64 - 1))
        } else {
            summary.to_owned()
        };
        let entry = DeviceActionEntry {
            id: rt::crypto::random_uuid(),
            lease_id: lease_id.to_owned(),
            at: draft.at.unwrap_or_else(|| rt::date::iso(self.options.now.as_ref().map_or_else(rt::time::now_ms, |now| now()))),
            actor: draft.actor,
            kind: draft.kind,
            summary,
            point: draft.point,
            from: draft.from,
            to: draft.to,
            target: draft.target,
            ok: draft.ok,
            error: draft.error,
        };
        let mut logs = self.logs.borrow_mut();
        let log = logs.entry(lease_id.to_owned()).or_default();
        log.push(entry.clone());
        if log.len() > DEVICE_ACTION_LOG_LIMIT {
            log.drain(..log.len() - DEVICE_ACTION_LOG_LIMIT);
        }
        entry
    }

    /// The lease's rows, oldest first (a copy).
    pub fn list(&self, lease_id: &str) -> Vec<DeviceActionEntry> {
        self.logs.borrow().get(lease_id).cloned().unwrap_or_default()
    }

    /// The lease ended: its log goes.
    pub fn forget(&self, lease_id: &str) {
        self.logs.borrow_mut().shift_remove(lease_id);
    }
}

#[cfg(test)]
#[path = "action_log_test.rs"]
mod action_log_test;
