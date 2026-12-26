//! Port of apps/daemon/src/agent-host/store/raw-log.ts
//!
//! `raw.ndjson`: the untranslated provider-frame log (spec §3.1). Ported in spirit from T3 Code (MIT):
//! `apps/server/src/provider/Layers/EventNdjsonLogger.ts`.
//!
//! What this writer owes, all of it from §3.1:
//! - **one writer per thread.** Two writers rotating the same file race, so the store hands out exactly one.
//! - **best-effort, never blocking.** `write()` is synchronous bookkeeping into a bounded buffer; the flush is what touches
//!   the disk, and a writer that cannot open its file degrades to a no-op.
//! - **bounded.** 10 MiB per file, 10 files and 14 days per thread, plus per-record caps on string length, field count and
//!   nesting depth. The total-bytes ceiling is host-wide and lives in [`prune_raw_log_directory`].
//! - **redacted.** Every record is scrubbed structurally (env-shaped maps, credential-named keys) and then textually
//!   ([`redact_stderr`](crate::agent_host::support::stderr::redact_stderr)) before a byte reaches the file.
use crate::agent_host::support::stderr::{RedactOptions, redact_stderr};
use indexmap::IndexSet;
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions, sync as fs};
use rt::time::Timer;
use rt::{json, path, str16};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// 10 MiB per file.
const RAW_LOG_MAX_FILE_BYTES: i64 = 10 * 1024 * 1024;
/// 10 files kept.
const RAW_LOG_MAX_FILES: usize = 10;
/// 14 days.
const RAW_LOG_MAX_AGE_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// The ceiling across every raw log in the directory, on top of rotation.
const RAW_LOG_TOTAL_BYTES_CEILING: i64 = 512 * 1024 * 1024;
/// Batch window: a flush happens at most this often.
const RAW_LOG_BATCH_MS: i64 = 1_000;
/// …or earlier, on either of these.
const RAW_LOG_FLUSH_BYTES: usize = 1024 * 1024;
const RAW_LOG_FLUSH_RECORDS: usize = 512;
/// Per-record caps.
const RAW_LOG_MAX_STRING_CHARS: usize = 64 * 1024;
const RAW_LOG_MAX_FIELDS: usize = 1024;
const RAW_LOG_MAX_DEPTH: usize = 16;

/// High-rate delta frames are DROPPED: the decoded frame that follows carries the same information. Both the canonical runtime
/// names and the per-provider raw spellings are listed, because an adapter logs the provider's frame, not ours.
const RAW_LOG_DROPPED_FRAME_TYPES: [&str; 18] = [
    // Canonical (§4.2 `TRANSIENT_RUNTIME_EVENT_TYPES`).
    "content.delta",
    "item.updated",
    "tool.progress",
    "task.progress",
    "turn.proposed.delta",
    // Claude SDK.
    "content_block_delta",
    "input_json_delta",
    "system/status",
    "system/thinking_tokens",
    "stream_event",
    // Codex app-server.
    "item/updated",
    "turn/proposedResponse/delta",
    "thread/tokenUsage/updated",
    // OpenCode.
    "message.part.delta",
    "message.part.updated",
    "server.heartbeat",
    // ACP / Grok.
    "session/update",
    "_x.ai/session/update",
];

/// Keys whose VALUE is an environment (or header) map: every value of one is a credential until proven otherwise.
const ENV_MAP_KEYS: [&str; 6] = ["env", "environment", "envVars", "headers", "http_headers", "httpHeaders"];
/// A key's last word that makes its value a credential (`accessToken`, `GITHUB_TOKEN`, `client-secret`).
const SECRET_LAST_WORDS: [&str; 8] = ["token", "secret", "password", "passwd", "passphrase", "credential", "authorization", "cookie"];
/// …or its last two words, run together (`apiKey`, `x-api-key`, `PRIVATE_KEY`, `secretAccessKey`).
const SECRET_LAST_PAIRS: [&str; 5] = ["apikey", "privatekey", "accesskey", "secretkey", "signingkey"];

const REDACTED: &str = "[redacted]";

/// Whether a key names a credential, in any spelling: the key is split into words at separators AND camelCase humps
/// (`chatgptAccessToken`, `refresh_token`, `X-Api-Key`, `APIKey`), and the last word (or the last two) decides.
pub fn is_secret_key(key: &str) -> bool {
    let spaced = rt::re!("([a-z0-9])([A-Z])", "g").replace(key, "$1 $2");
    let spaced = rt::re!("([A-Z]+)([A-Z][a-z])", "g").replace(&spaced, "$1 $2").to_lowercase();
    let mut words = spaced
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        .filter(|word| !word.is_empty())
        .map(|word| if word.len() > 3 { word.strip_suffix('s').unwrap_or(word) } else { word })
        .rev();
    let Some(last) = words.next() else { return false };
    if SECRET_LAST_WORDS.contains(&last) || SECRET_LAST_PAIRS.contains(&last) {
        return true;
    }
    words.next().is_some_and(|previous| SECRET_LAST_PAIRS.contains(&format!("{previous}{last}").as_str()))
}

/// The structural scrub, with the textual redaction applied **per string value** rather than to the finished line:
/// - a textual pass alone cannot save an MCP `env` map, whose values match no token shape;
/// - `redact_stderr`'s credential-header rule masks to END OF LINE, so over a whole NDJSON record it would swallow the rest of
///   the JSON.
struct Scrubber<'a> {
    home_dirs: &'a [String],
    /// Fields left to write in this record.
    fields: usize,
}

impl Scrubber<'_> {
    /// `secret` is set under a credential-named key: every string is redacted, while numbers and booleans stay, since
    /// `input_tokens: 812` or OpenCode's `tokens: {input, output}` are usage counts.
    fn scrub(&mut self, value: &Value, depth: usize, secret: bool) -> Value {
        match value {
            Value::String(_) if secret => REDACTED.into(),
            Value::String(text) => {
                let redacted = redact_stderr(text, RedactOptions { home_dirs: self.home_dirs, ..Default::default() });
                if redacted.len() > RAW_LOG_MAX_STRING_CHARS && str16::len(&redacted) > RAW_LOG_MAX_STRING_CHARS {
                    format!("{}…[truncated]", str16::slice(&redacted, 0, RAW_LOG_MAX_STRING_CHARS as i64)).into()
                } else {
                    redacted.into()
                }
            }
            Value::Array(_) | Value::Object(_) if depth >= RAW_LOG_MAX_DEPTH => "[depth]".into(),
            Value::Array(list) => {
                let mut out = Vec::new();
                for entry in list {
                    if !self.take_field() {
                        out.push("[fields]".into());
                        break;
                    }
                    out.push(self.scrub(entry, depth + 1, secret));
                }
                out.into()
            }
            Value::Object(map) => {
                let mut out = Map::new();
                for (key, entry) in map {
                    if !self.take_field() {
                        out.insert("[fields]".to_owned(), true.into());
                        break;
                    }
                    let scrubbed = if secret || is_secret_key(key) {
                        self.scrub(entry, depth + 1, true)
                    } else if ENV_MAP_KEYS.contains(&key.as_str()) && let Some(masked) = mask_env_map(entry) {
                        masked
                    } else {
                        self.scrub(entry, depth + 1, false)
                    };
                    // Assigned to a JS object, this one name sets the prototype and is never written.
                    if key != "__proto__" {
                        out.insert(key.clone(), scrubbed);
                    }
                }
                out.into()
            }
            _ => value.clone(),
        }
    }

    fn take_field(&mut self) -> bool {
        let left = self.fields > 0;
        self.fields = self.fields.saturating_sub(1);
        left
    }
}

/// An env map with every value redacted (a list becomes an object by index); `None` when `entry` is neither.
fn mask_env_map(entry: &Value) -> Option<Value> {
    let mask = |name: String| (name, REDACTED.into());
    let masked: Map<String, Value> = match entry {
        Value::Array(list) => (0..list.len()).map(|index| mask(index.to_string())).collect(),
        Value::Object(map) => map.keys().cloned().map(mask).collect(),
        _ => return None,
    };
    Some(masked.into())
}

/// Whether any type name `frame` could be filed under is on the drop list. A runtime-event envelope carries its own `type` AND
/// nests the provider frame under `raw`: an envelope around `message.part.delta` is just as transient as the bare frame.
fn is_dropped(frame: &Value) -> bool {
    std::iter::successors(Some(frame), |frame| frame.get("raw")).take(3).any(|frame| {
        ["method", "messageType", "type", "eventType", "t"]
            .iter()
            .any(|key| frame.get(key).and_then(Value::as_str).is_some_and(|name| RAW_LOG_DROPPED_FRAME_TYPES.contains(&name)))
    })
}

/// What a [`RawFrameLog`] is made with.
#[derive(Clone, Default)]
pub struct RawLogOptions {
    /// Absolute path of the thread's `raw.ndjson`.
    pub file_path: String,
    /// Home dirs collapsed to `~` in the textual redaction pass.
    pub home_dirs: Vec<String>,
    /// The host clock used by rotation and the age sweep. Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// One thread's raw log. The store owns exactly one per thread and closes it when the thread is deleted or the host drains.
pub struct RawFrameLog {
    options: RawLogOptions,
    /// The whole pending payload: the lines, each with its newline.
    pending: RefCell<String>,
    pending_records: Cell<usize>,
    timer: RefCell<Option<Timer>>,
    disabled: Cell<bool>,
    closed: Cell<bool>,
}

impl RawFrameLog {
    pub fn new(options: RawLogOptions) -> Rc<Self> {
        Rc::new(RawFrameLog {
            options,
            pending: RefCell::default(),
            pending_records: Cell::new(0),
            timer: RefCell::default(),
            disabled: Cell::new(false),
            closed: Cell::new(false),
        })
    }

    /// Append one frame. Never fails, never blocks.
    pub fn write(self: &Rc<Self>, frame: &Value) {
        if self.closed.get() || self.disabled.get() || is_dropped(frame) {
            return;
        }
        let scrubbed = Scrubber { home_dirs: &self.options.home_dirs, fields: RAW_LOG_MAX_FIELDS }.scrub(frame, 0, false);
        let pending_bytes = {
            let mut pending = self.pending.borrow_mut();
            pending.push_str(&json::stringify(&scrubbed));
            pending.push('\n');
            pending.len()
        };
        self.pending_records.set(self.pending_records.get() + 1);

        if self.pending_records.get() >= RAW_LOG_FLUSH_RECORDS || pending_bytes >= RAW_LOG_FLUSH_BYTES {
            self.flush();
            return;
        }
        if self.timer.borrow().is_none() {
            let log = self.clone();
            let flush = move || {
                log.timer.take();
                log.flush();
            };
            self.timer.replace(Some(rt::time::set_timeout(RAW_LOG_BATCH_MS, flush).unref()));
        }
    }

    /// Write everything buffered. Synchronous by design: it runs off a timer.
    pub fn flush(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        let payload = self.pending.take();
        self.pending_records.set(0);
        if payload.is_empty() || self.disabled.get() {
            return;
        }
        if self.append(&payload).is_err() {
            // Degrade to a no-op: diagnostics never block a turn.
            self.disabled.set(true);
        }
    }

    /// Flush, then ignore every later frame.
    pub fn close(&self) {
        self.flush();
        self.closed.set(true);
    }

    fn append(&self, payload: &str) -> rt::Result<()> {
        self.rotate_if_needed(payload.len() as i64);
        let file = &self.options.file_path;
        fs::mkdir(&path::dirname(file), MkdirOptions::RECURSIVE)?;
        fs::append_file_with(file, payload, WriteFileOptions::new().mode(0o600))
    }

    fn rotate_if_needed(&self, incoming_bytes: i64) {
        let file = &self.options.file_path;
        // No file yet: nothing to rotate.
        let Ok(stat) = fs::stat(file) else { return };
        if stat.size + incoming_bytes <= RAW_LOG_MAX_FILE_BYTES {
            return;
        }
        // Drop the last suffix and shift every other one up.
        for index in (1..RAW_LOG_MAX_FILES).rev() {
            let from = if index == 1 { file.clone() } else { format!("{file}.{}", index - 1) };
            let to = format!("{file}.{index}");
            if index == RAW_LOG_MAX_FILES - 1 && fs::rm(&to, RmOptions::FORCE).is_err() {
                continue;
            }
            // A missing rung is normal early on.
            let _ = fs::rename(&from, &to);
        }
        self.prune_aged_rungs();
    }

    /// The 14-day age bound, over THIS thread's rotated rungs. Called only from the rotation path: a directory scan on every flush
    /// would run on the host's event loop once a second per live thread.
    fn prune_aged_rungs(&self) {
        let file = &self.options.file_path;
        let dir = path::dirname(file);
        let rung = format!("{}.", path::basename(file));
        let Ok(entries) = fs::readdir(&dir) else { return };
        let now = self.options.now.as_ref().map_or_else(rt::time::now_ms, |now| now());
        let cutoff = (now - RAW_LOG_MAX_AGE_MS) as f64;
        for entry in entries.iter().filter(|entry| entry.starts_with(&rung)) {
            let file = path::join(&[&dir, entry]);
            if fs::stat(&file).is_ok_and(|stat| stat.mtime_ms() < cutoff) {
                let _ = fs::rm(&file, RmOptions::FORCE);
            }
        }
    }
}

/// Input of [`prune_raw_log_directory`].
#[derive(Clone, Copy, Default)]
pub struct PruneRawLogInput<'a> {
    /// `<rootDir>/threads`: the parent of every per-thread directory.
    pub threads_root: &'a str,
    /// Threads with an open writer: their LIVE file is never unlinked.
    pub live_thread_ids: Option<&'a IndexSet<String>>,
    /// Host updates (spec 2026-11-01 P2.3 R16): threads another host serves: not counted, never pruned (that host may be
    /// appending to them).
    pub skip: Option<&'a dyn Fn(&str) -> bool>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<&'a dyn Fn() -> i64>,
}

/// What [`prune_raw_log_directory`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneRawLogResult {
    /// Files deleted.
    pub deleted: i64,
    /// Bytes the logs still take.
    pub total_bytes: i64,
}

/// §3.1's **total-bytes ceiling across the directory**, on top of the per-file rotation, and the age bound of every rotated
/// file. Deletes oldest-mtime first: every rotated file across every thread, and only then a live `raw.ndjson` whose thread
/// has no open writer in this process. Best-effort: any error stops the sweep rather than failing.
pub fn prune_raw_log_directory(input: PruneRawLogInput<'_>) -> PruneRawLogResult {
    let now = input.now.map_or_else(rt::time::now_ms, |now| now());
    let cutoff = (now - RAW_LOG_MAX_AGE_MS) as f64;
    let Ok(thread_dirs) = fs::readdir_types(input.threads_root) else { return PruneRawLogResult::default() };

    struct Entry {
        file: String,
        mtime_ms: f64,
        size: i64,
        live: bool,
    }
    let mut files = Vec::new();
    let mut deleted = 0;
    let mut total_bytes = 0;

    for dirent in thread_dirs.iter().filter(|dirent| dirent.is_directory()) {
        let thread_id = &dirent.name;
        if input.skip.is_some_and(|skip| skip(thread_id)) {
            continue;
        }
        let dir = path::join(&[input.threads_root, thread_id]);
        let Ok(entries) = fs::readdir(&dir) else { continue };
        for entry in &entries {
            let live = entry == "raw.ndjson";
            if !live && !entry.starts_with("raw.ndjson.") {
                continue;
            }
            let file = path::join(&[&dir, entry]);
            let Ok(stat) = fs::stat(&file) else { continue };
            // The age bound applies host-wide too, and a rung old enough to drop never counts towards the ceiling.
            if !live && stat.mtime_ms() < cutoff {
                if fs::rm(&file, RmOptions::FORCE).is_ok() {
                    deleted += 1;
                }
                continue;
            }
            total_bytes += stat.size;
            let live = live && input.live_thread_ids.is_some_and(|ids| ids.contains(thread_id));
            files.push(Entry { file, mtime_ms: stat.mtime_ms(), size: stat.size, live });
        }
    }

    // Oldest first: rotated rungs, and a live file of a thread nobody is writing to.
    rt::sort::sort_by(&mut files, |left, right| left.live.cmp(&right.live).then_with(|| left.mtime_ms.total_cmp(&right.mtime_ms)));
    for entry in files.iter().filter(|entry| !entry.live) {
        if total_bytes <= RAW_LOG_TOTAL_BYTES_CEILING || fs::rm(&entry.file, RmOptions::FORCE).is_err() {
            break;
        }
        total_bytes -= entry.size;
        deleted += 1;
    }
    PruneRawLogResult { deleted, total_bytes }
}

#[cfg(test)]
#[path = "raw_log_test.rs"]
mod raw_log_test;
