//! Port of apps/daemon/src/workflows/sandbox/log-reader.ts
//!
//! Automated workflows, reading a sandbox attempt's stdout.log / stderr.log for the run view and the chunked log route (spec §5.6,
//! §5.7, §7.3).
//!
//! Windows are cut in BYTES (offsets carry across requests and restarts) at UTF-8 character boundaries, and redacted before they are
//! served. A secret must never leak in two halves across two windows, so a window reads a little past both of its ends (the longest
//! secret minus one byte) and moves an end that falls inside a secret to the secret's end: the secret is then served whole, as its
//! placeholder, by exactly one window. While the file may still grow (`hold_tail`), the last `max_secret_bytes - 1` bytes at its end
//! (possibly the first half of a secret still being written) and an incomplete trailing UTF-8 sequence are held back for the next
//! read.
use super::redact::{SecretMatch, SecretRedactor, secret_placeholder};
use futures::stream::LocalBoxStream;
use orq_workflows_1::workflows::contracts::Redactor;
use futures::StreamExt;
use futures::future::{Either, select};
use rt::abort::AbortSignal;
use rt::fs::FileHandle;
use rt::{Result, buffer};
use std::rc::Rc;

/// What a log is redacted with. TS takes any `Redactor` and looks for `byteMatches` on it; here the caller says which it has.
#[derive(Clone)]
pub enum LogRedactor {
    /// Byte-aware: no secret is split across windows.
    Secret(Rc<dyn SecretRedactor>),
    /// Applied to each window's text on its own.
    Text(Rc<dyn Redactor>),
}
impl From<Rc<dyn SecretRedactor>> for LogRedactor {
    fn from(redactor: Rc<dyn SecretRedactor>) -> Self {
        Self::Secret(redactor)
    }
}
impl From<Rc<dyn Redactor>> for LogRedactor {
    fn from(redactor: Rc<dyn Redactor>) -> Self {
        Self::Text(redactor)
    }
}

/// One window of a log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogWindow {
    /// The redacted text of the window.
    pub text: String,
    /// Where the next window starts (a byte offset, at a character boundary).
    pub next_offset: i64,
    /// The window reached the end of what the file holds now.
    pub eof: bool,
    /// The file's size when read.
    pub size: i64,
}

/// [`read_log_window`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadLogWindowOptions {
    /// The file may still grow: hold back a possible secret prefix / partial character at its end.
    pub hold_tail: bool,
}

const DEFAULT_WINDOW_BYTES: i64 = 256 * 1024;

fn is_continuation(byte: Option<&u8>) -> bool {
    byte.is_some_and(|byte| byte & 0xc0 == 0x80)
}

/// The length of the UTF-8 sequence a lead byte starts (1 for anything else).
fn sequence_length(byte: u8) -> usize {
    match byte {
        0xf0..=0xf7 => 4,
        0xe0..=0xef => 3,
        0xc0..=0xdf => 2,
        _ => 1,
    }
}

/// `end`, moved back so a trailing incomplete UTF-8 sequence of `buf[0..end)` is excluded.
fn trim_incomplete_tail(buf: &[u8], from: usize, end: usize) -> usize {
    // One past the lead byte, so that it never goes below zero.
    let mut lead = end;
    let mut seen = 0;
    while lead > from && is_continuation(buf.get(lead - 1)) && seen < 3 {
        lead -= 1;
        seen += 1;
    }
    if lead <= from {
        return end;
    }
    let need = sequence_length(buf[lead - 1]);
    if need > 1 && end - (lead - 1) < need { lead - 1 } else { end }
}

/// The nearest character boundary at or before `at` (never before `floor`).
fn boundary_back(buf: &[u8], at: usize, floor: usize) -> usize {
    let mut pos = at;
    while pos > floor && is_continuation(buf.get(pos)) {
        pos -= 1;
    }
    pos
}

/// The nearest character boundary at or after `at`.
fn boundary_forward(buf: &[u8], at: usize, limit: usize) -> usize {
    let mut pos = at;
    while pos < limit && is_continuation(buf.get(pos)) {
        pos += 1;
    }
    pos
}

/// Moves `end` past the secrets it falls inside of.
fn extend_across(found: &[SecretMatch], mut end: usize) -> usize {
    for matched in found {
        if matched.start < end && matched.end > end {
            end = matched.end;
        }
    }
    end
}

/// Read `[offset, offset + max_bytes)` of a log file (cut to character boundaries, and moved past a secret that straddles either
/// end), redacted. A missing file reads as empty. `max_bytes`: 256 KiB when `None`.
pub async fn read_log_window(
    path: &str,
    offset: i64,
    max_bytes: Option<i64>,
    redactor: Option<&LogRedactor>,
    options: ReadLogWindowOptions,
) -> Result<LogWindow> {
    let start = offset.max(0);
    let wanted = max_bytes.unwrap_or(DEFAULT_WINDOW_BYTES).max(1);
    let handle = match rt::fs::open(path, "r").await {
        Ok(handle) => handle,
        Err(error) if error.code() == Some("ENOENT") => {
            return Ok(LogWindow { text: String::new(), next_offset: start, eof: true, size: 0 });
        }
        Err(error) => return Err(error),
    };
    let window = read_window(&handle, start, wanted, redactor, options).await;
    handle.close().await?;
    window
}

async fn read_window(
    handle: &FileHandle,
    start: i64,
    wanted: i64,
    redactor: Option<&LogRedactor>,
    options: ReadLogWindowOptions,
) -> Result<LogWindow> {
    let size = handle.stat().await?.size;
    if start >= size {
        return Ok(LogWindow { text: String::new(), next_offset: start.min(size), eof: true, size });
    }
    let byte_aware = match redactor {
        Some(LogRedactor::Secret(redactor)) if redactor.max_secret_bytes() > 0 => Some(redactor),
        _ => None,
    };
    let margin = byte_aware.map_or(0, |redactor| redactor.max_secret_bytes() - 1);
    // 3 extra bytes on each side are enough to find a character boundary.
    let lookback = start.min(margin as i64 + 3);
    let read_start = start - lookback;
    let read_end = size.min(start.saturating_add(wanted).saturating_add(margin as i64 + 3));
    let length = (read_end - read_start) as usize;
    let mut data: Vec<u8> = Vec::with_capacity(length);
    while data.len() < length {
        let chunk = handle.read_up_to(length - data.len(), Some(read_start + data.len() as i64)).await?;
        if chunk.is_empty() {
            break;
        }
        data.extend_from_slice(&chunk);
    }
    let lookback = lookback as usize;
    let at_file_end = read_start + data.len() as i64 >= size;
    let hold = options.hold_tail;

    // The bytes that exist to be served: at the growing end of a live file, a partial character
    // (and, below, a possible secret prefix) waits for the next read.
    let mut limit = data.len();
    if at_file_end && hold {
        limit = trim_incomplete_tail(&data, lookback, limit);
    }

    let mut win_start = boundary_forward(&data, lookback, limit);
    let mut win_end = lookback.saturating_add(usize::try_from(wanted).unwrap_or(usize::MAX)).min(limit);
    if win_end < limit {
        win_end = boundary_back(&data, win_end, win_start);
        if win_end <= win_start {
            // A window narrower than one character still serves that character.
            win_end = boundary_forward(&data, (win_start + 1).min(limit), limit);
        }
    }
    // Nothing servable yet (a live file's end held back from the very offset asked for).
    win_end = win_end.max(win_start);

    let mut text = String::new();
    let mut found = Vec::new();
    if let Some(redactor) = byte_aware {
        found = redactor.byte_matches(&data[..limit]);
        for matched in &found {
            // A secret the previous window ended inside of (a caller-picked offset): serve its
            // placeholder, never its tail.
            if matched.start < win_start && matched.end > win_start {
                text = secret_placeholder(&matched.name);
                win_start = matched.end;
                win_end = win_end.max(win_start);
            }
        }
        win_end = extend_across(&found, win_end);
        if at_file_end && hold {
            let hold_from = limit.saturating_sub(margin);
            // Compared before the clamp at 0, as `limit - margin` may be negative: `win_end` is then above it as well.
            if win_end + margin > limit {
                win_end = win_start.max(boundary_back(&data, hold_from, win_start));
                win_end = extend_across(&found, win_end);
            }
        }
    }

    let mut at = win_start;
    for matched in &found {
        if matched.start < win_start || matched.end > win_end {
            continue;
        }
        text += &buffer::to_utf8_range(&data, at, matched.start);
        text += &secret_placeholder(&matched.name);
        at = matched.end;
    }
    text += &buffer::to_utf8_range(&data, at, win_end);
    if byte_aware.is_none() {
        match redactor {
            Some(LogRedactor::Secret(redactor)) => text = redactor.text(&text),
            Some(LogRedactor::Text(redactor)) => text = redactor.text(&text),
            None => {}
        }
    }
    let next_offset = read_start + win_end as i64;
    Ok(LogWindow { text, next_offset, eof: next_offset >= size, size })
}

/// [`follow_log`]'s options.
#[derive(Clone)]
pub struct FollowLogOptions {
    /// 0 when `None`.
    pub offset: Option<i64>,
    /// Whether the log may still grow; the follow ends once it is false and everything was read.
    pub is_live: Rc<dyn Fn() -> bool>,
    pub signal: Option<AbortSignal>,
    pub redactor: Option<LogRedactor>,
}

async fn pause(ms: i64, signal: Option<&AbortSignal>) {
    let Some(signal) = signal else { return rt::time::sleep(ms).await };
    if signal.aborted() {
        return;
    }
    let (timer, aborted) = (std::pin::pin!(rt::time::sleep(ms)), std::pin::pin!(signal.wait()));
    match select(timer, aborted).await {
        Either::Left(_) | Either::Right(_) => {}
    }
}

/// Follow a log for a chunked "follow" route: yields redacted text as the file grows, and ends once the log is no longer live and
/// has been read to its end (or the signal aborts). An error is the last item. Reads only while it is polled.
pub fn follow_log(path: &str, options: FollowLogOptions) -> LocalBoxStream<'static, Result<String>> {
    let path = path.to_owned();
    rt::stream::generator(move |out| async move {
        let mut offset = options.offset.unwrap_or(0).max(0);
        let signal = options.signal.as_ref();
        while !signal.is_some_and(AbortSignal::aborted) {
            // Decide liveness BEFORE reading, so a writer that finished just after the read is caught by
            // one more read rather than lost.
            let live = (options.is_live)();
            let window = read_log_window(&path, offset, None, options.redactor.as_ref(), ReadLogWindowOptions { hold_tail: live }).await?;
            let advanced = window.next_offset != offset;
            offset = window.next_offset;
            if !window.text.is_empty() {
                out.put(window.text).await;
                continue;
            }
            if advanced && !window.eof {
                continue;
            }
            if !live {
                return Ok(());
            }
            // At the end of a live file, or holding back its last bytes: wait for more.
            pause(250, signal).await;
        }
        Ok(())
    })
    .boxed_local()
}

#[cfg(test)]
#[path = "log_reader_test.rs"]
mod log_reader_test;
