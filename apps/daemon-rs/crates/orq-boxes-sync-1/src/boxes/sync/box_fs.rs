//! Port of apps/daemon/src/boxes/sync/box-fs.ts
//!
//! Config and transcript sync, the box side, built only from the core `orq-agent` methods (`fs.stat`, `fs.readdir`, `fs.rm`, `exec`, file
//! channels): manifests come from `fs.readdir` walks, and file hashes from ONE `exec` per batch of `sha256sum` / `shasum -a 256` / `openssl`
//! (POSIX) or .NET's SHA-256 (Windows PowerShell). If no hash tool runs, the bytes are read over the file channel and hashed on the host.
//!
//! Every function takes HOST paths and maps them with `host_to_box_path` itself, so callers never build a box path (Windows boxes put host
//! paths under `C:\orq\`).
use super::host_fs::{MAX_SYNC_FILE_BYTES, is_absent_error};
use super::rules::is_safe_entry_name;
use super::tar::{TarFileEntry, pack_tar};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxFsKind, BoxFsRmParams, BoxFsStat, BoxFsStatParams, BoxOs, BoxPathParams, BoxTarCompression, box_methods, host_to_box_path};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxFileData, BoxProcessExt, BoxReadFileOptions, BoxRequestOptions, BoxWriteFileOptions,
    BoxWriteTarOptions,
};
use rt::abort::{AbortController, AbortSignal};
use rt::path::posix;
use rt::stream::{Bytes, Readable};
use rt::zlib::{ZlibOptions, create_gzip};
use rt::{Deferred, Error, LocalBoxFuture, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// Box entry of a walk, keyed by its HOST path.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxFile {
    pub path: String,
    pub size: i64,
    pub mtime_ms: f64,
}

/// What [`walk_box`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoxTree {
    pub files: IndexMap<String, BoxFile>,
    pub dirs: IndexSet<String>,
    /// Paths the box says are there but closed to its agent: what is at or below them is not known.
    pub closed: IndexSet<String>,
}

const READDIR_CONCURRENCY: usize = 32;
const STAT_READDIR_CONCURRENCY: usize = 32;
const HASH_BATCH_FILES: usize = 200;
const HASH_BATCH_ARG_BYTES: usize = 96 * 1024;
const HASH_TIMEOUT_MS: i64 = 120_000;
const MAX_DEPTH: usize = 24;

/// The box's path of a host path; fails on a relative one.
pub fn box_path_of(connection: &dyn BoxConnection, host_path: &str) -> Result<String> {
    host_to_box_path(&connection.paths(), host_path)
}

/// The box's stat of a host path, links followed; `None` when it is not there.
pub async fn box_stat(connection: &dyn BoxConnection, host_path: &str, signal: Option<&AbortSignal>) -> Result<Option<BoxFsStat>> {
    let params = BoxFsStatParams { path: box_path_of(connection, host_path)?, follow_symlinks: Some(true) };
    connection.request(box_methods::FsStat, params, request_options(signal)).await
}

fn request_options(signal: Option<&AbortSignal>) -> BoxRequestOptions {
    BoxRequestOptions { signal: signal.cloned(), ..Default::default() }
}

/// One listed entry. TS only casts a listing, so an odd entry must not lose the others: they are read one by one.
struct Listed {
    name: String,
    kind: String,
    size: i64,
    mtime_ms: f64,
    closed: bool,
}

/// What the box says about a path.
enum BoxAnswer<T> {
    Found(T),
    Absent,
    /// Its agent may not read it.
    Closed,
}

/// The box's agent may not read or change the path (any other failure says nothing about it).
pub fn is_closed_error(error: &Error) -> bool {
    matches!(error.code(), Some("EACCES" | "EPERM"))
}

/// The box's answer. A failure that says nothing about the path (a lost link, a timeout) is returned.
fn or_closed<T>(answer: Result<Option<T>>) -> Result<BoxAnswer<T>> {
    match answer {
        Ok(Some(answer)) => Ok(BoxAnswer::Found(answer)),
        Ok(None) => Ok(BoxAnswer::Absent),
        Err(error) if is_absent_error(&error) => Ok(BoxAnswer::Absent),
        Err(error) if is_closed_error(&error) => Ok(BoxAnswer::Closed),
        Err(error) => Err(error),
    }
}

/// The entries of a box dir whose name is text (none when it is gone); `None` when it is closed to the box's agent.
async fn list_box_dir(connection: &dyn BoxConnection, host_path: &str, signal: Option<&AbortSignal>) -> Result<Option<Vec<Listed>>> {
    let params = rt::json::to_value(&BoxPathParams { path: box_path_of(connection, host_path)? });
    let entries = match or_closed(connection.request_value("fs.readdir", params, request_options(signal)).await.map(Some))? {
        BoxAnswer::Found(Value::Array(entries)) => entries,
        BoxAnswer::Found(_) => return Err(Error::type_error("entries is not iterable")),
        BoxAnswer::Absent => Vec::new(),
        BoxAnswer::Closed => return Ok(None),
    };
    let listed = |entry: &Value| {
        Some(Listed {
            name: entry.get("name")?.as_str()?.to_owned(),
            kind: entry.get("kind").and_then(Value::as_str).unwrap_or_default().to_owned(),
            size: entry.get("size").and_then(Value::as_f64).unwrap_or_default() as i64,
            mtime_ms: entry.get("mtimeMs").and_then(Value::as_f64).unwrap_or_default(),
            closed: entry.get("closed").and_then(Value::as_bool).unwrap_or_default(),
        })
    };
    Ok(Some(entries.iter().filter_map(listed).collect()))
}

/// Walk box dirs below each of `starts` (host paths). `accept(host_path, is_dir)` decides what is entered or reported. Box-side symlinks to
/// files are reported with their target's size; symlinked dirs below a start are not entered (the only links sync makes in a box are
/// mirrored top-level entries, which callers leave out of `starts`). A listed name that cannot be one path segment (empty, `.`, `..`, a
/// separator, NUL) is dropped: only a hostile or broken box lists one, and every reported path may become a host path.
pub async fn walk_box(
    connection: &dyn BoxConnection,
    starts: &[String],
    accept: &dyn Fn(&str, bool) -> bool,
    signal: Option<&AbortSignal>,
) -> Result<BoxTree> {
    let tree = RefCell::new(BoxTree::default());
    let queue: RefCell<VecDeque<(String, usize)>> = RefCell::default();
    for start in starts {
        let info = match or_closed(box_stat(connection, start, signal).await)? {
            BoxAnswer::Found(info) => info,
            BoxAnswer::Absent => continue,
            BoxAnswer::Closed => {
                tree.borrow_mut().closed.insert(start.clone());
                continue;
            }
        };
        if info.kind == BoxFsKind::Dir {
            if accept(start, true) {
                tree.borrow_mut().dirs.insert(start.clone());
                queue.borrow_mut().push_back((start.clone(), 0));
            }
        } else if info.kind == BoxFsKind::File && accept(start, false) {
            let file = BoxFile { path: start.clone(), size: info.size, mtime_ms: info.mtime_ms };
            tree.borrow_mut().files.insert(start.clone(), file);
        }
    }
    let visit = |(path, depth): (String, usize)| {
        let (tree, queue) = (&tree, &queue);
        async move {
            signal.map_or(Ok(()), AbortSignal::throw_if_aborted)?;
            let Some(entries) = list_box_dir(connection, &path, signal).await? else {
                tree.borrow_mut().closed.insert(path);
                return Ok(());
            };
            for entry in entries {
                if !is_safe_entry_name(&entry.name) {
                    continue;
                }
                let child = format!("{path}/{}", entry.name);
                match entry.kind.as_str() {
                    "dir" => {
                        if depth < MAX_DEPTH && accept(&child, true) {
                            tree.borrow_mut().dirs.insert(child.clone());
                            queue.borrow_mut().push_back((child, depth + 1));
                        }
                    }
                    "file" => {
                        if !accept(&child, false) {
                            continue;
                        }
                        if entry.closed {
                            tree.borrow_mut().closed.insert(child);
                        } else {
                            let file = BoxFile { path: child.clone(), size: entry.size, mtime_ms: entry.mtime_ms };
                            tree.borrow_mut().files.insert(child, file);
                        }
                    }
                    "symlink" if accept(&child, false) => match or_closed(box_stat(connection, &child, signal).await)? {
                        BoxAnswer::Found(target) if target.kind == BoxFsKind::File => {
                            let file = BoxFile { path: child.clone(), size: target.size, mtime_ms: target.mtime_ms };
                            tree.borrow_mut().files.insert(child, file);
                        }
                        BoxAnswer::Closed => {
                            tree.borrow_mut().closed.insert(child);
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            Ok(())
        }
    };
    // A pool, not levels: up to `READDIR_CONCURRENCY` listings in flight whatever the tree's shape.
    let mut active = FuturesUnordered::new();
    let mut failure: Option<Error> = None;
    loop {
        while failure.is_none() && active.len() < READDIR_CONCURRENCY {
            let Some(next) = queue.borrow_mut().pop_front() else { break };
            active.push(visit(next));
        }
        match active.next().await {
            None => break,
            Some(Ok(())) => {}
            Some(Err(error)) => {
                failure.get_or_insert(error);
            }
        }
    }
    drop(active);
    failure.map_or_else(|| Ok(tree.take()), Err)
}

async fn collect(stream: Readable, max_bytes: i64) -> Result<Bytes> {
    let mut chunks = Vec::new();
    let mut iter = stream.iter();
    while let Some(chunk) = iter.next().await {
        let chunk = chunk?;
        if (chunks.len() + chunk.len()) as i64 > max_bytes {
            stream.destroy();
            return Err(larger_than(max_bytes));
        }
        chunks.extend_from_slice(&chunk);
    }
    Ok(chunks.into())
}

fn larger_than(max_bytes: i64) -> Error {
    Error::new(format!("box file larger than {max_bytes} bytes"))
}

/// Options of [`read_box_file`].
#[derive(Clone, Default)]
pub struct ReadBoxFileOptions {
    /// Default [`MAX_SYNC_FILE_BYTES`].
    pub max_bytes: Option<i64>,
    pub signal: Option<AbortSignal>,
}

/// A whole box file; `None` when it does not exist. At most `max_bytes` are accepted, whatever size the box claims: a file the stat already
/// shows past it fails before any byte is read. The read names the stat's size as its `length`, so a file that grew since the stat is read up
/// to that size.
pub async fn read_box_file(connection: &dyn BoxConnection, host_path: &str, options: ReadBoxFileOptions) -> Result<Option<Bytes>> {
    let max_bytes = options.max_bytes.unwrap_or(MAX_SYNC_FILE_BYTES);
    let info = match box_stat(connection, host_path, options.signal.as_ref()).await? {
        Some(info) if info.kind == BoxFsKind::File => info,
        _ => return Ok(None),
    };
    if info.size > max_bytes {
        return Err(larger_than(max_bytes));
    }
    if info.size <= 0 {
        return Ok(Some(Bytes::new()));
    }
    let read = BoxReadFileOptions { length: Some(info.size), signal: options.signal, ..Default::default() };
    let stream = connection.read_file(&box_path_of(connection, host_path)?, read).await?;
    collect(stream, max_bytes).await.map(Some)
}

/// Writes one box file, making its parent dirs.
pub async fn write_box_file(connection: &dyn BoxConnection, host_path: &str, data: BoxFileData, mode: i64) -> Result<()> {
    let options = BoxWriteFileOptions { mode: Some(mode), mkdirs: Some(true) };
    connection.write_file(&box_path_of(connection, host_path)?, data, options).await
}

/// Run `run` over `items`, at most `limit` at once; the first failure stops new starts and is returned once all running ones end.
pub async fn for_each_limited<T>(items: &[T], limit: usize, run: impl AsyncFn(&T) -> Result<()>) -> Result<()> {
    let mut items = items.iter();
    let mut active = FuturesUnordered::new();
    let mut failure: Option<Error> = None;
    loop {
        while failure.is_none() && active.len() < limit {
            let Some(item) = items.next() else { break };
            active.push(run(item));
        }
        match active.next().await {
            None => break,
            Some(Ok(())) => {}
            Some(Err(error)) => {
                failure.get_or_insert(error);
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

/// The box's size and mtime of each of `paths` (host paths) that is a regular file there: one `fs.readdir` per distinct parent dir, 32 at a
/// time (the same numbers a later [`walk_box`] reports, so a baseline made from them matches it exactly).
pub async fn stat_box_files(connection: &dyn BoxConnection, paths: &[String], signal: Option<&AbortSignal>) -> Result<IndexMap<String, BoxFile>> {
    let mut by_dir: IndexMap<String, IndexSet<String>> = IndexMap::new();
    for path in paths {
        by_dir.entry(posix::dirname(path)).or_default().insert(posix::basename(path));
    }
    let out = RefCell::new(IndexMap::new());
    let by_dir: Vec<(String, IndexSet<String>)> = by_dir.into_iter().collect();
    for_each_limited(&by_dir, STAT_READDIR_CONCURRENCY, async |(dir, names)| {
        signal.map_or(Ok(()), AbortSignal::throw_if_aborted)?;
        for entry in list_box_dir(connection, dir, signal).await?.unwrap_or_default() {
            if entry.kind != "file" || entry.closed || !names.contains(&entry.name) {
                continue;
            }
            let path = format!("{dir}/{}", entry.name);
            let file = BoxFile { path: path.clone(), size: entry.size, mtime_ms: entry.mtime_ms };
            out.borrow_mut().insert(path, file);
        }
        Ok(())
    })
    .await?;
    Ok(out.into_inner())
}

/// One file of a bulk push: its host path below the push's dir, where its bytes are, its mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxTarFile {
    pub path: String,
    pub source: String,
    pub mode: i64,
}

/// Options of [`write_box_tar`].
#[derive(Clone, Default)]
pub struct WriteBoxTarOptions {
    /// False sends a plain tar (an older `orq-agent` that ignores `compression`).
    pub gzip: bool,
    pub signal: Option<AbortSignal>,
    /// Runs after each file was handed on.
    pub on_file: Option<Rc<dyn Fn()>>,
}

/// Push many files at once: ONE tar stream (`tar-write`) extracted into `host_dir` in the box, every file below it. Answers each archived
/// file's byte count by host path (a file that vanished before the packer reached it is missing). Fails when the box could not extract it;
/// the box may then hold part of it.
pub async fn write_box_tar(
    connection: &dyn BoxConnection,
    host_dir: &str,
    files: &[BoxTarFile],
    options: WriteBoxTarOptions,
) -> Result<IndexMap<String, i64>> {
    let prefix = if host_dir == "/" { "/".to_owned() } else { format!("{host_dir}/") };
    let entries = files.iter().map(|file| match file.path.strip_prefix(&prefix) {
        Some(name) => Ok(TarFileEntry { name: name.to_owned(), source: file.source.clone(), mode: file.mode }),
        None => Err(Error::new(format!("{} is not below {host_dir}", file.path))),
    });
    let entries = entries.collect::<Result<Vec<_>>>()?;
    let written: Rc<RefCell<IndexMap<String, i64>>> = Rc::default();
    let on_entry = options.on_file.map(|on_file| Rc::new(move |_: &str| on_file()) as Rc<dyn Fn(&str)>);
    let tar = pack_tar(entries, written.clone(), on_entry);
    let gzip = options.gzip;
    let stream = if gzip { Readable::from_stream(create_gzip(ZlibOptions::level(4))?.pipe(tar)) } else { Readable::from_stream(tar) };
    let aborting = stream.clone();
    let listener = options.signal.as_ref().map(|signal| signal.on_abort(move |reason| aborting.destroy_with(reason.clone())));
    let sent = async {
        let compression = gzip.then_some(BoxTarCompression::Gzip);
        connection.write_tar(&box_path_of(connection, host_dir)?, stream.clone(), BoxWriteTarOptions { compression }).await
    }
    .await;
    if let (Some(signal), Some(listener)) = (&options.signal, listener) {
        signal.off(listener);
    }
    // Stops the packer (it closes its file) when the box did not take it all.
    stream.destroy();
    sent?;
    Ok(written.borrow().iter().map(|(name, bytes)| (format!("{prefix}{name}"), *bytes)).collect())
}

/// `fs.rm` with `force`: a missing path is fine.
pub async fn remove_box_path(connection: &dyn BoxConnection, host_path: &str, recursive: bool) -> Result<()> {
    let params = BoxFsRmParams { path: box_path_of(connection, host_path)?, recursive: Some(recursive), force: Some(true) };
    connection.request(box_methods::FsRm, params, BoxRequestOptions::default()).await
}

// Hashing in the box

/// One file to hash: its HOST path and, for a prefix hash, the byte count (else the whole file).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxHashItem {
    pub path: String,
    pub length: Option<i64>,
}

/// SHA-256 hex per item, in order; `None` = missing (or not a regular file). The default is `Rc::new(exec_box_hasher)`.
pub type BoxHasher =
    Rc<dyn Fn(Rc<dyn BoxConnection>, Vec<BoxHashItem>, Option<AbortSignal>) -> LocalBoxFuture<'static, Result<Vec<Option<String>>>>>;

/// POSIX: `sh -c <script> orq-sync-hash <len|-> <path> …` prints one hash (or `-`) per pair. Paths travel as arguments (never through a
/// shell parse); nothing secret is in them.
pub const POSIX_HASH_SCRIPT: &str = r#"if command -v sha256sum >/dev/null 2>&1; then h() { sha256sum | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then h() { shasum -a 256 | cut -d' ' -f1; }
elif command -v openssl >/dev/null 2>&1; then h() { openssl dgst -sha256 | sed 's/^.*= *//'; }
else echo 'no sha256 tool' >&2; exit 3; fi
while [ "$#" -ge 2 ]; do
  n=$1; p=$2; shift 2
  if [ -f "$p" ]; then
    if [ "$n" = "-" ]; then d=$(h < "$p"); else d=$(head -c "$n" < "$p" | h); fi
    printf '%s\n' "$d"
  else printf '%s\n' '-'; fi
done"#;

/// Windows: the list arrives on stdin as `<len|->\t<path>` lines (UTF-8); one hash (or `-`) per line on stdout.
pub const POWERSHELL_HASH_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.Encoding]::UTF8
$buf = New-Object byte[] 65536
foreach ($line in ([Console]::In.ReadToEnd() -split "`n")) {
  $line = $line.TrimEnd("`r")
  if ($line.Length -eq 0) { continue }
  $tab = $line.IndexOf("`t")
  $n = $line.Substring(0, $tab)
  $p = $line.Substring($tab + 1)
  if (-not [System.IO.File]::Exists($p)) { [Console]::Out.WriteLine('-'); continue }
  $sha = [System.Security.Cryptography.SHA256]::Create()
  $fs = [System.IO.File]::OpenRead($p)
  try {
    if ($n -eq '-') { $left = [long]::MaxValue } else { $left = [long]$n }
    while ($left -gt 0) {
      $want = [int][Math]::Min([long]$buf.Length, $left)
      $got = $fs.Read($buf, 0, $want)
      if ($got -le 0) { break }
      [void]$sha.TransformBlock($buf, 0, $got, $null, 0)
      $left -= $got
    }
    [void]$sha.TransformFinalBlock($buf, 0, 0)
    [Console]::Out.WriteLine(([BitConverter]::ToString($sha.Hash) -replace '-', '').ToLowerInvariant())
  } finally { $fs.Dispose(); $sha.Dispose() }
}"#;

/// `powershell.exe -EncodedCommand` takes base64 of UTF-16LE.
pub fn encode_power_shell(script: &str) -> String {
    rt::base64::encode(rt::buffer::from_utf16le(script))
}

/// What [`run_box_process`] runs.
#[derive(Clone, Default)]
pub struct RunBoxProcessOptions {
    pub command: String,
    pub args: Vec<String>,
    /// Written whole, then the end; `None` = the end alone.
    pub stdin: Option<Bytes>,
    /// Box path.
    pub cwd: Option<String>,
    pub timeout_ms: i64,
}

/// A box process that ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxProcessResult {
    pub code: Option<i64>,
    pub stdout: Bytes,
}

/// Run one box process to completion with a deadline. An abort or the deadline fails with its own reason.
pub async fn run_box_process(connection: &dyn BoxConnection, options: RunBoxProcessOptions, signal: Option<&AbortSignal>) -> Result<BoxProcessResult> {
    signal.map_or(Ok(()), AbortSignal::throw_if_aborted)?;
    let controller = AbortController::new();
    let (expired, timeout_ms) = (controller.clone(), options.timeout_ms);
    let timer = rt::time::set_timeout(timeout_ms, move || expired.abort_with(Error::new(format!("box process timed out after {timeout_ms} ms")))).unref();
    let cancelled = controller.clone();
    let listener = signal.map(|signal| signal.on_abort(move |reason| cancelled.abort_with(reason.clone())));
    let result = box_process(connection, options, controller.signal()).await;
    timer.clear();
    if let (Some(signal), Some(listener)) = (signal, listener) {
        signal.off(listener);
    }
    // The process only says "The operation was aborted".
    result.map_err(|error| controller.signal().reason().unwrap_or(error))
}

async fn box_process(connection: &dyn BoxConnection, options: RunBoxProcessOptions, signal: AbortSignal) -> Result<BoxProcessResult> {
    let child = connection.exec(BoxExecOptions {
        command: options.command,
        args: options.args,
        cwd: options.cwd,
        signal: Some(signal),
        ..Default::default()
    })?;
    let out: Rc<RefCell<Vec<u8>>> = Rc::default();
    let (stdout, stderr) = (child.stdout(), child.stderr());
    let to = out.clone();
    stdout.on_data(move |chunk| to.borrow_mut().extend_from_slice(chunk));
    stderr.resume();
    let exited: Deferred<Result<Option<i64>>> = Deferred::new();
    let failed = exited.clone();
    child.once_error(move |error| {
        failed.reject(error.clone());
    });
    let ended = exited.clone();
    child.once_exit(move |code, _| {
        ended.resolve(Ok(code));
    });
    let stdin = child.stdin();
    stdin.on_error(|_| {});
    match options.stdin {
        Some(text) => stdin.end_with(text),
        None => stdin.end(),
    }
    let code = exited.promise().await?;
    // Output streams may still hold their last chunks after the exit event.
    rt::promise::all_settled([finished(&stdout), finished(&stderr)]).await;
    Ok(BoxProcessResult { code, stdout: out.take().into() })
}

fn finished(stream: &Readable) -> rt::Promise<()> {
    let over = Deferred::new();
    if stream.readable_ended() || stream.destroyed() {
        over.resolve(());
        return over.promise();
    }
    let done = over.clone();
    stream.once_end(move || {
        done.resolve(());
    });
    let done = over.clone();
    stream.once_close(move || {
        done.resolve(());
    });
    let done = over.clone();
    stream.once_error(move |_| {
        done.resolve(());
    });
    over.promise()
}

fn parse_hash_lines(stdout: &str, count: usize) -> Option<Vec<Option<String>>> {
    let lines: Vec<&str> = rt::re!(r"\r?\n").split(stdout).into_iter().filter(|line| !line.is_empty()).collect();
    if lines.len() != count {
        return None;
    }
    let read = |line: &&str| {
        let value = rt::str16::trim(line).to_lowercase();
        if value == "-" {
            return Some(None);
        }
        rt::re!(r"^[0-9a-f]{64}$").test(&value).then_some(Some(value))
    };
    lines.iter().map(read).collect()
}

/// `None`: no hash tool answered for the whole batch.
async fn exec_hash_batch(connection: &dyn BoxConnection, items: &[BoxHashItem], signal: Option<&AbortSignal>) -> Result<Option<Vec<Option<String>>>> {
    let box_paths = items.iter().map(|item| box_path_of(connection, &item.path)).collect::<Result<Vec<_>>>()?;
    let listed = items.iter().zip(box_paths).map(|(item, path)| (item.length.map_or_else(|| "-".to_owned(), |length| length.to_string()), path));
    let options = if connection.sys().os == BoxOs::Win32 {
        let args = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"].map(str::to_owned);
        RunBoxProcessOptions {
            command: "powershell.exe".to_owned(),
            args: args.into_iter().chain([encode_power_shell(POWERSHELL_HASH_SCRIPT)]).collect(),
            stdin: Some(listed.map(|(length, path)| format!("{length}\t{path}\n")).collect::<String>().into()),
            timeout_ms: HASH_TIMEOUT_MS,
            ..Default::default()
        }
    } else {
        let args = ["-c", POSIX_HASH_SCRIPT, "orq-sync-hash"].map(str::to_owned);
        RunBoxProcessOptions {
            command: "/bin/sh".to_owned(),
            args: args.into_iter().chain(listed.flat_map(|(length, path)| [length, path])).collect(),
            timeout_ms: HASH_TIMEOUT_MS,
            ..Default::default()
        }
    };
    let result = run_box_process(connection, options, signal).await?;
    if result.code != Some(0) {
        return Ok(None);
    }
    Ok(parse_hash_lines(&rt::buffer::to_utf8(&result.stdout), items.len()))
}

/// Hash by reading the bytes over the file channel (no hash tool in the box).
async fn read_hash_batch(connection: &dyn BoxConnection, items: &[BoxHashItem], signal: Option<&AbortSignal>) -> Result<Vec<Option<String>>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let info = match box_stat(connection, &item.path, signal).await? {
            Some(info) if info.kind == BoxFsKind::File => info,
            _ => {
                out.push(None);
                continue;
            }
        };
        let mut hash = rt::crypto::sha256();
        // Always a bounded read: the stat's size (or the prefix asked for), never "until the box stops".
        let length = item.length.map_or(info.size, |length| length.min(info.size));
        if length != 0 {
            let options = BoxReadFileOptions { length: Some(length), signal: signal.cloned(), ..Default::default() };
            let stream = connection.read_file(&box_path_of(connection, &item.path)?, options).await?;
            let mut chunks = stream.iter();
            while let Some(chunk) = chunks.next().await {
                hash.push(chunk?);
            }
        }
        out.push(Some(hash.digest_hex()));
    }
    Ok(out)
}

fn batches(items: &[BoxHashItem]) -> Vec<&[BoxHashItem]> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (index, item) in items.iter().enumerate() {
        let size = item.path.len() + 24;
        if index > start && (index - start >= HASH_BATCH_FILES || bytes + size > HASH_BATCH_ARG_BYTES) {
            out.extend(items.get(start..index));
            (start, bytes) = (index, 0);
        }
        bytes += size;
    }
    out.extend(items.get(start..).filter(|rest| !rest.is_empty()));
    out
}

/// The default [`BoxHasher`]: one exec per batch, falling back to reading the files.
pub fn exec_box_hasher(
    connection: Rc<dyn BoxConnection>,
    items: Vec<BoxHashItem>,
    signal: Option<AbortSignal>,
) -> LocalBoxFuture<'static, Result<Vec<Option<String>>>> {
    Box::pin(async move {
        let mut out = Vec::with_capacity(items.len());
        for batch in batches(&items) {
            let hashed = exec_hash_batch(&*connection, batch, signal.as_ref()).await.ok().flatten();
            out.extend(match hashed {
                Some(hashed) => hashed,
                None => read_hash_batch(&*connection, batch, signal.as_ref()).await?,
            });
        }
        Ok(out)
    })
}

#[cfg(test)]
#[path = "box_fs_test.rs"]
mod box_fs_test;
