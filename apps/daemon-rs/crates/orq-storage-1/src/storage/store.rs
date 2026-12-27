//! Port of apps/daemon/src/storage/store.ts
//!
//! One file per volume in `storage_scans_dir(appdir)`: `scan-<encoded mount point>.json`, rewritten whole (temp + fsync + rename) after
//! each scan or action, so a full disk or a crash leaves the previous scan. Nodes are packed as arrays to keep a few hundred thousand of
//! them in a small file:
//!
//! ```text
//! file → [name, size, apparent]
//! dir  → [name, size, apparent, items, flags, [children…], smaller?]
//!        flags: 1 = unreadable; smaller = [size, apparent, items]
//! ```
//!
//! Anything that does not validate (another format, a newer version, a torn file) loads as "no scan".
use super::export_parser::{JsonHandler, JsonTokenizer};
use super::tree::{SavedScan, ScanNode, ScanNodeRef, SmallerEntries};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{StorageScanSummary, StorageScanTrigger};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::fs::{self, RmOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::{Error, LocalBoxFuture, Result};
use serde::de::IgnoredAny;
use std::fmt::Write;

const FORMAT: &str = "orquester.storage-scan";
const VERSION: i64 = 1;
const PREFIX: &str = "scan-";
const SUFFIX: &str = ".json";
/// gdu's export while a scan runs.
pub const EXPORT_SUFFIX: &str = ".export.json";
/// The running gdu's process group while a scan runs (`gdu::kill_leftover_scan`).
pub const SCAN_PID_FILE: &str = "gdu.pid";

/// The file name of `volume`'s saved scan.
pub fn scan_file_name(volume: &str) -> String {
    format!("{PREFIX}{}{SUFFIX}", rt::uri::encode_uri_component(volume))
}

/// The packed text of a tree. Without recursion, as in the reader below: directories nest deeper than `rt::json` goes.
fn pack(root: &ScanNodeRef, out: &mut String) {
    enum Step {
        Node(ScanNodeRef),
        Comma,
        CloseDir(Option<SmallerEntries>),
    }
    let mut pending = vec![Step::Node(root.clone())];
    while let Some(step) = pending.pop() {
        let node = match step {
            Step::Node(node) => node,
            Step::Comma => {
                out.push(',');
                continue;
            }
            Step::CloseDir(smaller) => {
                out.push(']');
                if let Some(SmallerEntries { size, apparent, items }) = smaller.filter(|smaller| smaller.items > 0) {
                    let _ = write!(out, ",[{size},{apparent},{items}]");
                }
                out.push(']');
                continue;
            }
        };
        let node = node.borrow();
        let _ = write!(out, "[{},{},{}", json::quote(&node.name), node.size, node.apparent);
        if !node.dir {
            out.push(']');
            continue;
        }
        let _ = write!(out, ",{},{},[", node.items, i32::from(node.unreadable));
        pending.push(Step::CloseDir(node.smaller));
        for (index, child) in node.children.as_deref().unwrap_or_default().iter().enumerate().rev() {
            pending.push(Step::Node(child.clone()));
            if index > 0 {
                pending.push(Step::Comma);
            }
        }
    }
}

fn invalid<T>() -> Result<T> {
    Err(Error::new("Not a saved scan."))
}

/// A packed node being read, element by element.
#[derive(Default)]
struct Packed {
    /// Elements read so far.
    length: usize,
    name: String,
    /// `size, apparent, items, flags`.
    counts: [f64; 4],
    children: Vec<ScanNodeRef>,
    smaller: SmallerEntries,
}
impl Packed {
    fn unpack(self) -> Result<ScanNodeRef> {
        let [size, apparent, items, flags] = self.counts;
        let node = ScanNode { name: self.name, size: size as i64, apparent: apparent as i64, items: 1, ..ScanNode::default() };
        Ok(ScanNodeRef::new(match self.length {
            3 => node,
            6 | 7 => ScanNode {
                items: items as i64,
                dir: true,
                unreadable: rt::num::to_int32(flags) & 1 == 1,
                children: Some(self.children),
                smaller: (self.length == 7).then_some(self.smaller),
                ..node
            },
            _ => return invalid(),
        }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// The file's object.
    File,
    Summary,
    Node,
    /// A node's list of children.
    Children,
    /// A node's `[size, apparent, items]`, with how many were read.
    Smaller(usize),
}

/// Reads a saved scan's text. What is no scan (a value of another kind where one is due) is an error.
#[derive(Default)]
struct SavedScanReader {
    frames: Vec<Frame>,
    /// Depth inside a value nobody needs.
    skip_depth: usize,
    /// The last key of the file's object, and of the summary.
    key: String,
    file: Map<String, Value>,
    summary: Map<String, Value>,
    nodes: Vec<Packed>,
    root: Option<ScanNodeRef>,
}
impl SavedScanReader {
    fn scalar(&mut self, value: Value) -> Result<()> {
        if self.skip_depth > 0 {
            return Ok(());
        }
        let key = std::mem::take(&mut self.key);
        match self.frames.last_mut() {
            Some(Frame::File) => {
                match &*key {
                    "root" => self.root = None,
                    "summary" => self.summary.clear(),
                    _ => {}
                }
                self.file.insert(key, value);
            }
            Some(Frame::Summary) => _ = self.summary.insert(key, value),
            Some(Frame::Node) => {
                let Some(node) = self.nodes.last_mut() else { return invalid() };
                match (node.length, value) {
                    (0, Value::String(name)) => node.name = name,
                    (at @ 1..=4, value) => node.counts[at - 1] = count(Some(&value)).ok_or_else(|| Error::new("Not a count."))?,
                    _ => return invalid(),
                }
                node.length += 1;
            }
            Some(Frame::Smaller(length)) => {
                let (Some(node), Some(count)) = (self.nodes.last_mut(), count(Some(&value))) else { return invalid() };
                match *length {
                    0 => node.smaller.size = count as i64,
                    1 => node.smaller.apparent = count as i64,
                    2 => node.smaller.items = count as i64,
                    _ => return invalid(),
                }
                *length += 1;
            }
            Some(Frame::Children) | None => return invalid(),
        }
        Ok(())
    }

    /// Passes over a container nobody reads: under a key that is read it counts as one of another kind.
    fn skip(&mut self) -> Result<()> {
        self.scalar(Value::Array(Vec::new()))?;
        self.skip_depth = 1;
        Ok(())
    }
}
impl JsonHandler for SavedScanReader {
    fn start_array(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth += 1;
            return Ok(());
        }
        let frame = match self.frames.last() {
            Some(Frame::File) if self.key == "root" => Frame::Node,
            Some(Frame::Children) => Frame::Node,
            Some(Frame::Node) => match self.nodes.last().map(|node| node.length) {
                Some(5) => Frame::Children,
                Some(6) => Frame::Smaller(0),
                _ => return invalid(),
            },
            _ => return self.skip(),
        };
        if frame == Frame::Node {
            self.nodes.push(Packed::default());
        }
        self.frames.push(frame);
        Ok(())
    }
    fn end_array(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth -= 1;
            return Ok(());
        }
        match self.frames.pop() {
            Some(Frame::Node) => {
                let Some(node) = self.nodes.pop() else { return invalid() };
                let node = node.unpack()?;
                match self.nodes.last_mut() {
                    Some(parent) => parent.children.push(node),
                    None => self.root = Some(node),
                }
                return Ok(());
            }
            Some(Frame::Smaller(length)) if length != 3 => return invalid(),
            _ => {}
        }
        if let Some(node) = self.nodes.last_mut() {
            node.length += 1;
        }
        Ok(())
    }
    fn start_object(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth += 1;
            return Ok(());
        }
        match self.frames.last() {
            None => self.frames.push(Frame::File),
            Some(Frame::File) if self.key == "summary" => {
                self.summary.clear();
                self.frames.push(Frame::Summary);
            }
            _ => return self.skip(),
        }
        Ok(())
    }
    fn end_object(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth -= 1;
        } else {
            self.frames.pop();
        }
        Ok(())
    }
    fn key(&mut self, key: &str) -> Result<()> {
        if self.skip_depth == 0 {
            key.clone_into(&mut self.key);
        }
        Ok(())
    }
    fn string(&mut self, value: &str) -> Result<()> {
        self.scalar(value.into())
    }
    fn number(&mut self, value: f64) -> Result<()> {
        self.scalar(json::number(value))
    }
    fn literal(&mut self, value: Option<bool>) -> Result<()> {
        self.scalar(value.into())
    }
}

/// A finite number that is not negative.
fn count(value: Option<&Value>) -> Option<f64> {
    value.and_then(json::num).filter(|n| n.is_finite() && *n >= 0.0)
}

/// The summary's own fields, or `None` when one is missing or of another kind.
fn read_summary(summary: &Map<String, Value>) -> Option<StorageScanSummary> {
    let text = |key: &str| summary.get(key).and_then(Value::as_str).map(str::to_owned);
    let count = |key: &str| count(summary.get(key)).map(|n| n as i64);
    Some(StorageScanSummary {
        started_at: text("startedAt")?,
        finished_at: text("finishedAt")?,
        duration_ms: count("durationMs")?,
        trigger: match summary.get("trigger")?.as_str()? {
            "manual" => StorageScanTrigger::Manual,
            "schedule" => StorageScanTrigger::Schedule,
            _ => return None,
        },
        scanner_version: text("scannerVersion")?,
        scanned_bytes: count("scannedBytes")?,
        apparent_bytes: count("apparentBytes")?,
        items: count("items")?,
        unreadable_dirs: count("unreadableDirs")?,
        used_bytes_at_scan: match summary.get("usedBytesAtScan")? {
            Value::Null => None,
            _ => Some(count("usedBytesAtScan")?),
        },
        unaccounted_bytes: count("unaccountedBytes")?,
    })
}

/// Parse a saved scan file's text; `None` for anything not a valid current-format scan.
pub fn decode_saved_scan(text: &str) -> Option<SavedScan> {
    // The tokenizer lets through what `JSON.parse` refuses (a raw control character in a name, `01`); this check does not recurse either.
    serde_json::from_str::<IgnoredAny>(text).ok()?;
    let mut reader = SavedScanReader::default();
    let mut tokenizer = JsonTokenizer::new(&mut reader);
    tokenizer.write(text.as_bytes()).and_then(|()| tokenizer.end()).ok()?;
    let SavedScanReader { file, summary, root, .. } = reader;
    if file.get("format").and_then(Value::as_str) != Some(FORMAT) || file.get("version").and_then(json::int) != Some(VERSION) {
        return None;
    }
    let volume = file.get("volume").and_then(Value::as_str).filter(|volume| volume.starts_with('/'))?.to_owned();
    let summary = read_summary(&summary)?;
    let root = root.filter(|root| root.borrow().dir)?;
    Some(SavedScan { volume, summary, root })
}

/// A saved scan file's text.
pub fn encode_saved_scan(scan: &SavedScan) -> String {
    let mut text = format!(
        "{{\"format\":{},\"version\":{VERSION},\"volume\":{},\"summary\":{},\"root\":",
        json::quote(FORMAT),
        json::quote(&scan.volume),
        json::stringify(&scan.summary)
    );
    pack(&scan.root, &mut text);
    text.push('}');
    text
}

/// Writes `scan` in `dir`. The scan is encoded now; the future owns the text, so no borrow of the scan is held across its await.
pub fn write_saved_scan(dir: &str, scan: &SavedScan) -> LocalBoxFuture<'static, Result<()>> {
    let file = join(&[dir, &scan_file_name(&scan.volume)]);
    let text = encode_saved_scan(scan);
    Box::pin(async move { write_file_atomic(&file, &text, 0o600, false, WriteFileAtomicOptions { durable: true }).await })
}

/// Every readable saved scan in `dir`, keyed by volume. Removes what a previous daemon left behind mid-write: gdu exports and atomic-write
/// temp files.
pub async fn load_saved_scans(dir: &str) -> IndexMap<String, SavedScan> {
    let mut scans = IndexMap::new();
    let Ok(names) = fs::readdir(dir).await else { return scans };
    for name in names {
        let file = join(&[dir, &name]);
        if name.ends_with(EXPORT_SUFFIX) || name.ends_with(".tmp") {
            let _ = fs::rm(&file, RmOptions::FORCE).await;
            continue;
        }
        if !name.starts_with(PREFIX) || !name.ends_with(SUFFIX) {
            continue;
        }
        let Ok(text) = fs::read_file_to_string(&file).await else { continue };
        if let Some(scan) = decode_saved_scan(&text).filter(|scan| scan_file_name(&scan.volume) == name) {
            scans.insert(scan.volume.clone(), scan);
        }
    }
    scans
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
