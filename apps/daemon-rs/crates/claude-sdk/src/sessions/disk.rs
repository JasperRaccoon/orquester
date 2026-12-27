//! Where the transcripts are: `<config>/projects/<project key>/<session id>.jsonl`.
use rt::json::{self, Value};
use rt::path::join;
use rt::process::{ExecFileOptions, exec_file};
use rt::{fs, str16};

const KEY_UNITS: i64 = 200;
/// How much of each end of a file is looked at for what a session says about itself.
pub(super) const ENDS: usize = 64 * 1024;
/// A transcript larger than this is read from its last compaction on.
const WHOLE: usize = 5 * 1024 * 1024;

fn dashed(path: &str) -> String {
    rt::re!(r"[^a-zA-Z0-9]", "g").replace(path, "-")
}
pub(super) fn sanitize(path: &str) -> String {
    let dashed = dashed(path);
    if str16::len(&dashed) as i64 <= KEY_UNITS {
        return dashed;
    }
    let hash = str16::units(path).into_iter().fold(0i32, |h, unit| h.wrapping_mul(31).wrapping_add(unit.into()));
    let mut n = hash.unsigned_abs();
    let mut digits = vec![];
    while n > 0 || digits.is_empty() {
        digits.push(char::from_digit(n % 36, 36).unwrap_or('0'));
        n /= 36;
    }
    format!("{}-{}", str16::slice(&dashed, 0, KEY_UNITS), digits.iter().rev().collect::<String>())
}
fn projects() -> String {
    let config = rt::env::get("CLAUDE_CONFIG_DIR").unwrap_or_else(|| join(&[&rt::os::homedir(), ".claude"]));
    join(&[&str16::nfc(&config), "projects"])
}
async fn canonical(dir: &str) -> String {
    let resolved = rt::path::resolve(&[dir]);
    fs::realpath(&resolved).await.map_or(resolved, |real| str16::nfc(&real))
}
/// The project key of a directory, or of the working one.
pub(super) async fn key_of(dir: Option<&str>) -> String {
    sanitize(&canonical(dir.unwrap_or(".")).await)
}

/// A session's file that is there and not empty.
pub(super) struct Found {
    pub dir: String,
    file: String,
}
impl Found {
    pub(super) fn path(&self) -> String {
        join(&[&self.dir, &self.file])
    }
}
pub(super) async fn find(session_id: &str, dir: Option<&str>) -> Option<Found> {
    let file = format!("{session_id}.jsonl");
    let Some(dir) = dir.filter(|d| !d.is_empty()) else {
        let root = projects();
        return first_with(fs::readdir(&root).await.unwrap_or_default().iter().map(|name| join(&[&root, name])).collect(), &file).await;
    };
    let dir = canonical(dir).await;
    if let Some(found) = in_project(&dir, &file).await {
        return Some(found);
    }
    for worktree in worktrees(&dir).await {
        if worktree != dir
            && let Some(found) = in_project(&worktree, &file).await
        {
            return Some(found);
        }
    }
    None
}
async fn first_with(dirs: Vec<String>, file: &str) -> Option<Found> {
    for dir in dirs {
        if fs::stat(&join(&[&dir, file])).await.is_ok_and(|s| s.size > 0) {
            return Some(Found { dir, file: file.into() });
        }
    }
    None
}
pub(super) async fn read(session_id: &str, dir: Option<&str>) -> Option<String> {
    let found = find(session_id, dir).await?;
    fs::read_file_to_string(&found.path()).await.ok()
}
/// In the project's directory; for a long path also in one that another hash was made for, when its sessions say it is that
/// path's.
async fn in_project(path: &str, file: &str) -> Option<Found> {
    let (root, key) = (projects(), sanitize(path));
    if let Some(found) = first_with(vec![join(&[&root, &key])], file).await {
        return Some(found);
    }
    if str16::len(&key) as i64 <= KEY_UNITS {
        return None;
    }
    let prefix = format!("{}-", str16::slice(&key, 0, KEY_UNITS));
    let mut same: Vec<_> = fs::readdir(&root).await.ok()?.into_iter().filter(|name| *name != key && name.starts_with(&prefix)).collect();
    same.sort();
    for name in same {
        let dir = join(&[&root, &name]);
        if belongs(&dir, path).await
            && let Some(found) = first_with(vec![dir], file).await
        {
            return Some(found);
        }
    }
    None
}
async fn belongs(dir: &str, path: &str) -> bool {
    for name in fs::readdir(dir).await.unwrap_or_default().iter().filter(|n| n.ends_with(".jsonl")) {
        let Ok(bytes) = fs::read_file(&join(&[dir, name])).await else { continue };
        let (head, tail) = ends(&bytes);
        if recorded_path(&head, &tail).is_some_and(|cwd| dashed(&str16::nfc(&cwd)) == dashed(path)) {
            return true;
        }
    }
    false
}
/// Where the session moved to last, or else its first `cwd`.
fn recorded_path(head: &str, tail: &str) -> Option<String> {
    let text = |entry: &Value, key: &str| entry[key].as_str().map(String::from);
    let moved = tail.rsplit('\n').filter(|l| l.contains("\"relocatedCwd\"")).filter_map(|l| json::parse(l).ok()).find(|e| e["type"] == "relocated");
    moved.and_then(|e| text(&e, "relocatedCwd")).or_else(|| head.split('\n').filter(|l| l.contains("\"cwd\"")).filter_map(|l| json::parse(l).ok()).find_map(|e| text(&e, "cwd")))
}
/// The first and the last of a file.
pub(super) fn ends(bytes: &[u8]) -> (String, String) {
    let text = |part: &[u8]| String::from_utf8_lossy(part).into_owned();
    (text(&bytes[..bytes.len().min(ENDS)]), text(&bytes[bytes.len().saturating_sub(ENDS)..]))
}
async fn worktrees(dir: &str) -> Vec<String> {
    let options = ExecFileOptions { cwd: Some(dir.into()), timeout: 5000, ..Default::default() };
    let Ok(out) = exec_file("git", &["worktree", "list", "--porcelain"], options).await else { return vec![] };
    out.stdout.split('\n').filter_map(|l| l.strip_prefix("worktree ")).map(str16::nfc).collect()
}
/// Every `.jsonl` under a directory, each directory in name order.
pub(super) async fn transcripts_under(dir: &str) -> Vec<String> {
    let (mut found, mut left) = (vec![], vec![(dir.to_string(), true)]);
    while let Some((path, is_dir)) = left.pop() {
        if !is_dir {
            found.push(path);
            continue;
        }
        let mut inside = fs::readdir_types(&path).await.unwrap_or_default();
        inside.sort_by(|a, b| b.name.cmp(&a.name));
        left.extend(inside.iter().filter(|e| e.is_directory() || e.is_file() && e.name.ends_with(".jsonl")).map(|e| (join(&[&path, &e.name]), e.is_directory())));
    }
    found
}

/// Its lines that are JSON.
pub(super) fn parse(text: &str) -> Vec<Value> {
    text.split('\n').filter_map(|line| json::parse(line).ok()).collect()
}
/// What a large transcript is read from: its last compaction that kept no message, when it has one.
pub(super) fn after_compaction(text: &str) -> &str {
    if text.len() <= WHOLE {
        return text;
    }
    let (mut from, mut at) = (0, 0);
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        // Only where the CLI writes it: early in the line.
        let early = line.find("\"compact_boundary\"").is_some_and(|i| i < 256);
        if early && line.ends_with('\n') && json::parse(line).is_ok_and(|e| is_clean_boundary(&e)) {
            from = start;
        }
    }
    &text[from..]
}
fn is_clean_boundary(entry: &Value) -> bool {
    let kept = |key| json::truthy_opt(json::get(entry, &["compactMetadata", key]));
    entry["type"] == "system" && entry["subtype"] == "compact_boundary" && !kept("preservedSegment") && !kept("preservedMessages")
}
