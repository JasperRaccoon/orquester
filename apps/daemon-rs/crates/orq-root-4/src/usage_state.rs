//! Port of apps/daemon/src/usage-state.ts
//!
//! The Claude usage sources' persisted state (`<appdir>/daemon/usage-state.json`, 0600): per source, the last good reading and when
//! the rate-limited usage endpoint was last asked. A daemon restart then shows the last numbers at once and waits out the endpoint's
//! window instead of asking it again straight into a 429.
//!
//! A cache, never an authority: a file that cannot be read or parsed is started over (a corrupt one is moved aside), an entry that
//! does not parse is dropped, and a failed write only costs the next restart its head start.
use crate::usage_sources::{ClaudeUsageRecord, ClaudeUsageStateStore};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentUsage, ScopedUsageWindow, UsageWindow};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::Promise;
use rt::console::Logger;
use rt::time::{Timer, set_timeout};
use rt::{date, fs, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

const VERSION: i64 = 1;
/// Coalesce a burst of readings into one write.
const WRITE_DELAY_MS: i64 = 2_000;
/// Bounded: one entry per account home that ever had a source.
const MAX_ENTRIES: usize = 128;

fn finite_number(value: Option<&Value>) -> f64 {
    value.and_then(json::num).filter(|n| n.is_finite()).unwrap_or(0.0)
}

fn parse_window(value: Option<&Value>) -> Option<UsageWindow> {
    let row = value?;
    Some(UsageWindow {
        percent: json::get_num(row, &["percent"]).filter(|p| p.is_finite())?,
        resets_at: json::get_str(row, &["resetsAt"]).map(str::to_owned),
        window_minutes: json::get_num(row, &["windowMinutes"]).filter(|m| m.is_finite() && *m > 0.0),
        ..Default::default()
    })
}

fn parse_usage(value: Option<&Value>) -> Option<AgentUsage> {
    let row = value?;
    let as_of = json::get_str(row, &["asOf"]).filter(|at| date::parse(at).is_finite())?;
    if json::get_str(row, &["id"]) != Some("claude") {
        return None;
    }
    let scoped: Vec<_> = json::get_array(row, &["scopedWindows"])
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(ScopedUsageWindow { window: parse_window(Some(entry))?, label: json::get_str(entry, &["label"])?.to_owned() }))
        .collect();
    Some(AgentUsage {
        id: "claude".into(),
        available: true,
        stale: false,
        plan: json::get_str(row, &["plan"]).map(str::to_owned),
        session: parse_window(row.get("session")),
        weekly: parse_window(row.get("weekly")),
        scoped_windows: if scoped.is_empty() { None } else { Some(scoped) },
        as_of: Some(as_of.to_owned()),
        ..Default::default()
    })
}

/// One persisted entry, or `None` when it does not parse.
fn parse_usage_record(value: &Value) -> Option<ClaudeUsageRecord> {
    if !value.is_object() && !value.is_array() {
        return None;
    }
    Some(ClaudeUsageRecord {
        last_good: parse_usage(value.get("lastGood")),
        last_fetch_at: finite_number(value.get("lastFetchAt")) as i64,
        retry_at: finite_number(value.get("retryAt")),
        live_at: finite_number(value.get("liveAt")) as i64,
        failed: json::get_bool(value, &["failed"]) == Some(true),
        account: json::get_str(value, &["account"]).map(str::to_owned),
    })
}
/// `usage-state.json`.
pub struct UsageStateFile {
    /// For the delayed write.
    me: Weak<Self>,
    file: String,
    logger: Rc<dyn Logger>,
    /// Newest last.
    records: RefCell<IndexMap<String, ClaudeUsageRecord>>,
    timer: RefCell<Option<Timer>>,
    /// The tail of the writes. Never fails.
    writing: RefCell<Promise<()>>,
}

impl UsageStateFile {
    /// Empty until [`UsageStateFile::load`]. `logger`: the console when `None`.
    pub fn new(file: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            file: file.into(),
            logger: logger.unwrap_or_else(rt::console::console),
            records: RefCell::default(),
            timer: RefCell::default(),
            writing: RefCell::new(Promise::resolved(())),
        })
    }

    /// Read the file. Never fails: anything unreadable starts over.
    pub async fn load(&self) {
        // ENOENT (first run) or unreadable: start over.
        let Ok(text) = fs::read_file_to_string(&self.file).await else { return };
        let Ok(parsed) = json::parse(&text) else {
            let _ = fs::rename(&self.file, &format!("{}.corrupt-{}", self.file, date::now())).await;
            self.logger.warn(&format!("usage: {} did not parse; moved aside", self.file));
            return;
        };
        if json::get_num(&parsed, &["version"]) != Some(VERSION as f64) {
            return;
        }
        let Some(sources) = json::get_object(&parsed, &["sources"]) else { return };
        for (key, value) in sources.iter().take(MAX_ENTRIES) {
            if let Some(record) = parse_usage_record(value) {
                self.records.borrow_mut().insert(key.clone(), record);
            }
        }
    }

    /// Write now what is pending (the daemon's stop).
    pub async fn flush(&self) {
        let pending = self.timer.borrow_mut().take();
        if let Some(timer) = pending {
            timer.clear();
            self.write();
        }
        let writing = self.writing.borrow().clone();
        writing.await;
    }

    fn schedule(&self) {
        if self.timer.borrow().is_some() {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        let timer = set_timeout(WRITE_DELAY_MS, move || {
            me.timer.borrow_mut().take();
            me.write();
        });
        *self.timer.borrow_mut() = Some(timer.unref());
    }

    fn write(&self) {
        let body = json::stringify(&json!({ "version": VERSION, "sources": json::to_value(&*self.records.borrow()) }));
        let (previous, file, logger) = (self.writing.borrow().clone(), self.file.clone(), self.logger.clone());
        let written = rt::spawn(async move {
            previous.await;
            if let Err(error) = write_file_atomic(&file, &body, 0o600, false, WriteFileAtomicOptions::default()).await {
                logger.warn(&format!("usage: could not write {file}: {error}"));
            }
        });
        *self.writing.borrow_mut() = written;
    }
}

impl ClaudeUsageStateStore for UsageStateFile {
    fn get(&self, key: &str) -> Option<ClaudeUsageRecord> {
        self.records.borrow().get(key).cloned()
    }
    /// Kept as the newest, dropping the oldest past the cap, and written after a short delay.
    fn set(&self, key: &str, record: ClaudeUsageRecord) {
        {
            let mut records = self.records.borrow_mut();
            records.shift_remove(key); // re-insert: newest last, so the cap drops the oldest
            records.insert(key.to_owned(), record);
            while records.len() > MAX_ENTRIES {
                records.shift_remove_index(0);
            }
        }
        self.schedule();
    }
}

#[cfg(test)]
#[path = "usage_claude_state_test.rs"]
mod usage_claude_state_test;
