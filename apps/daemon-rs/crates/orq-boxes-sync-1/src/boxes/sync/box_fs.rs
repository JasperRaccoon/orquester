//! Port of apps/daemon/src/boxes/sync/box-fs.ts
//!
//! Config and transcript sync, the box side, built only from the core `orq-agent` methods (`fs.stat`, `fs.readdir`, `fs.rm`, `exec`, file
//! channels): manifests come from `fs.readdir` walks, and file hashes from ONE `exec` per batch of `sha256sum` / `shasum -a 256` / `openssl`
//! (POSIX) or .NET's SHA-256 (Windows PowerShell). If no hash tool runs, the bytes are read over the file channel and hashed on the host.
//!
//! Every function takes HOST paths and maps them with `host_to_box_path` itself, so callers never build a box path (Windows boxes put host
//! paths under `C:\orq\`).
use super::host_fs::MAX_SYNC_FILE_BYTES;
use super::rules::is_safe_entry_name;
use super::tar::{TarFileEntry, pack_tar};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxFsStat, host_to_box_path};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxFileData};
use rt::abort::AbortSignal;
use rt::stream::Bytes;
use rt::{LocalBoxFuture, Result};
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
    todo!()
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
    todo!()
}

/// Options of [`read_box_file`].
#[derive(Clone, Default)]
pub struct ReadBoxFileOptions {
    pub offset: Option<i64>,
    pub length: Option<i64>,
    /// Default [`MAX_SYNC_FILE_BYTES`]. Anything but a safe non-negative integer is a `RangeError`.
    pub max_bytes: Option<f64>,
    pub signal: Option<AbortSignal>,
}

/// A whole box file (or `length` bytes from `offset`); `None` when it does not exist. At most `max_bytes` are accepted, whatever size the box
/// claims: a file the stat already shows past it fails before any byte is read. The read always names its `length` (the stat's size from
/// `offset` when the caller gave none), so the box sends no more than that: a file that grew since the stat is read up to the stat's size.
pub async fn read_box_file(connection: &dyn BoxConnection, host_path: &str, options: ReadBoxFileOptions) -> Result<Option<Bytes>> {
    todo!()
}

/// Writes one box file, making its parent dirs.
pub async fn write_box_file(connection: &dyn BoxConnection, host_path: &str, data: BoxFileData, mode: i64) -> Result<()> {
    todo!()
}

/// Run `run` over `items`, at most `limit` at once; the first failure stops new starts and is returned once all running ones end.
pub async fn for_each_limited<T>(items: &[T], limit: usize, run: impl AsyncFn(&T) -> Result<()>) -> Result<()> {
    todo!()
}

/// The box's size and mtime of each of `paths` (host paths) that is a regular file there: one `fs.readdir` per distinct parent dir, 32 at a
/// time (the same numbers a later [`walk_box`] reports, so a baseline made from them matches it exactly).
pub async fn stat_box_files(connection: &dyn BoxConnection, paths: &[String], signal: Option<&AbortSignal>) -> Result<IndexMap<String, BoxFile>> {
    todo!()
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
    todo!()
}

/// `fs.rm` with `force`: a missing path is fine.
pub async fn remove_box_path(connection: &dyn BoxConnection, host_path: &str, recursive: bool) -> Result<()> {
    todo!()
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
    pub env: Option<IndexMap<String, String>>,
    pub timeout_ms: i64,
}

/// A box process that ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxProcessResult {
    pub code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_bytes: Bytes,
}

/// Run one box process to completion with a deadline.
pub async fn run_box_process(connection: &dyn BoxConnection, options: RunBoxProcessOptions, signal: Option<&AbortSignal>) -> Result<BoxProcessResult> {
    todo!()
}

/// The default [`BoxHasher`]: one exec per batch, falling back to reading the files.
pub fn exec_box_hasher(
    connection: Rc<dyn BoxConnection>,
    items: Vec<BoxHashItem>,
    signal: Option<AbortSignal>,
) -> LocalBoxFuture<'static, Result<Vec<Option<String>>>> {
    todo!()
}
