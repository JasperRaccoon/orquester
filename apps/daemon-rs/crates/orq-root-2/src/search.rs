//! Port of apps/daemon/src/search.ts: quick-open file listing (`/api/fs/files`) and content search (`/api/fs/search`), on
//! ripgrep where it is on PATH and on a bounded, deterministic Node engine where it is not.
//!
//! boxes: `boxes/remote/fs/search` runs the same listers, ripgrep arguments, output parsing and node engine against a box project
//! through the seams here ([`SearchSpawn`], [`NodeSearchSource`]); `None` is this host's own spawn and file system.
//!
//! "Characters", columns and match offsets are UTF-16 units.
use futures::stream::LocalBoxStream;
use orq_api_5::api_pkg::{FsFilesResponse, FsSearchFileResult, FsSearchResponse};
use orq_config_1::config_pkg::glob::CompiledGlobList;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::json::{Map, Value};
use rt::process::{ChildProcess, SIGTERM};
use rt::stream::Readable;
use rt::{ErrorClass, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

pub const FILE_LIST_LIMIT: i64 = 20_000;
/// Upper bound on candidate paths gathered before the listing is selected, so a pathological tree stays bounded.
pub const FILE_LIST_SCAN_CEILING: usize = 200_000;
/// Paths sized per synchronous lstat batch before yielding to the event loop.
const FILE_STAT_BATCH: usize = 512;
/// Concurrent readdir calls per level of the fallback walker.
pub const WALK_READDIR_CONCURRENCY: usize = 32;
pub const SEARCH_MATCH_DEFAULT_LIMIT: i64 = 200;
pub const SEARCH_MATCH_MAX_LIMIT: i64 = 1000;
const SEARCH_MATCHES_PER_FILE_LIMIT: usize = 20;
/// Bytes; a larger file is not searched.
pub const SEARCH_FILE_SIZE_LIMIT: i64 = 1024 * 1024;
const SEARCH_LINE_TEXT_LIMIT: i64 = 300;
/// UTF-16 units.
pub const SEARCH_QUERY_LIMIT: usize = 256;
/// Bound the concurrent per-file scans of the node engine.
const SEARCH_CONCURRENCY: usize = 8;
/// Wall-clock backstop for a single search, composed with the request's own signal.
const SEARCH_TIMEOUT_MS: i64 = 10_000;
/// Directory names never listed or searched.
pub const SKIP_DIRS: &[&str] = &[".git", "node_modules"];
/// A negative `rg` probe is only trusted for this long, so one installed after boot is picked up; a hit is cached forever.
const RG_NEGATIVE_TTL_MS: i64 = 30_000;

rt::string_enum! {
    /// [`FsSearchError::field`].
    pub enum FsSearchField { Include = "include", Exclude = "exclude", Query = "query" }
}

/// A listing or search the daemon refuses, with the HTTP answer it gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsSearchError {
    pub status: i64,
    pub code: String,
    pub message: String,
    /// Which request field the error is attributable to (for inline UI hints).
    pub field: Option<FsSearchField>,
}
impl FsSearchError {
    pub fn new(status: i64, code: impl Into<String>, message: impl Into<String>, field: Option<FsSearchField>) -> Self {
        Self { status, code: code.into(), message: message.into(), field }
    }
}
impl ErrorClass for FsSearchError {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.clone())
    }
    fn props(&self) -> Map<String, Value> {
        let mut props = Map::from_iter([("status".to_owned(), Value::from(self.status))]);
        if let Some(field) = self.field {
            props.insert("field".into(), field.as_str().into());
        }
        props
    }
}

/// The parts of a spawned rg or git process the listers and the rg engine use (a [`ChildProcess`] fits).
pub trait SearchProcess {
    fn stdout(&self) -> Readable;
    fn stderr(&self) -> Readable;
    fn kill(&self) -> bool;
    /// `on("error", listener)`: it could not be started.
    fn on_error(&self, listener: Box<dyn Fn(&rt::Error)>) -> Subscription;
    /// `on("close", listener)`: it exited, with this code, and its output ended.
    fn on_close(&self, listener: Box<dyn Fn(Option<i64>)>) -> Subscription;
}
impl SearchProcess for ChildProcess {
    fn stdout(&self) -> Readable {
        ChildProcess::stdout(self)
    }
    fn stderr(&self) -> Readable {
        ChildProcess::stderr(self)
    }
    fn kill(&self) -> bool {
        ChildProcess::kill(self, SIGTERM)
    }
    fn on_error(&self, listener: Box<dyn Fn(&rt::Error)>) -> Subscription {
        ChildProcess::on_error(self, listener)
    }
    fn on_close(&self, listener: Box<dyn Fn(Option<i64>)>) -> Subscription {
        ChildProcess::on_close(self, move |code, _| listener(code))
    }
}

/// Start `command` with `args` in a cwd (rg prints paths relative to it): `(command, args, cwd)`. `Err` is a spawn that threw.
pub type SearchSpawn = Rc<dyn Fn(&str, Vec<String>, &str) -> rt::Result<Rc<dyn SearchProcess>>>;

/// Fails with the search's abort error once its signal has aborted.
pub type CheckAbort = Rc<dyn Fn() -> rt::Result<()>>;

/// Makes the error of an aborted search: 504 when the backstop ended it, else 499.
pub type MakeAbortError = Rc<dyn Fn() -> FsSearchError>;

/// One regular file offered to the node engine, in discovery order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeFileEntry {
    pub rel_posix: String,
    pub safe_path: String,
    pub size: i64,
}

/// What [`NodeSearchSource::entries`] gives.
pub struct NodeFileEntries {
    /// Pulled one at a time; it ends at the first `Err`.
    pub entries: LocalBoxStream<'static, rt::Result<NodeFileEntry>>,
    /// The listing was cut at its ceiling.
    pub partial: bool,
}

/// Where the node engine finds and reads files.
#[async_trait::async_trait(?Send)]
pub trait NodeSearchSource {
    /// The files to search, in the order results are committed.
    async fn entries(&self, check_abort: CheckAbort) -> rt::Result<NodeFileEntries>;
    /// Search one file; `None` without a match or for a binary file.
    async fn scan(&self, entry: &NodeFileEntry, matcher: &dyn Matcher, check_abort: &CheckAbort) -> rt::Result<Option<FsSearchFileResult>>;
}

/// The options of [`list_project_files`].
#[derive(Clone, Default)]
pub struct ListProjectFilesOptions {
    /// A number or a numeric string, as [`clamp_int`] reads it.
    pub max_files: Option<Value>,
    pub include_ignored: bool,
    pub signal: Option<AbortSignal>,
}

/// Recursive file listing for quick-open. Gitignored files are left out unless `include_ignored` is set; `.git` and
/// `node_modules` are always left out.
///
/// Sources, fastest first: `rg --files`, then (hiding ignored files) `git ls-files`, then a breadth-first walk. When more than
/// `max_files` files exist, non-ignored files are kept first and then the shallowest ones (byte order within a depth).
pub async fn list_project_files(_fs_root: &str, root: &str, options: ListProjectFilesOptions) -> rt::Result<FsFilesResponse> {
    todo!()
}

/// The options of [`search_project_files`].
#[derive(Clone, Default)]
pub struct SearchProjectFilesOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub include: Option<String>,
    pub exclude: Option<String>,
    /// A number or a numeric string, as [`clamp_int`] reads it.
    pub max_results: Option<Value>,
    /// Search gitignored files too. `.git` and `node_modules` stay excluded.
    pub include_ignored: bool,
    pub signal: Option<AbortSignal>,
}

/// Content search under `root`. What the request did wrong, an abort and a timeout are [`FsSearchError`]s.
pub async fn search_project_files(fs_root: &str, root: &str, options: SearchProjectFilesOptions) -> rt::Result<FsSearchResponse> {
    todo!()
}

/// What [`search_deadline`] gives.
#[derive(Clone)]
pub struct SearchDeadline {
    pub signal: AbortSignal,
    pub make_abort_error: MakeAbortError,
}

/// Compose the 10 s search backstop with the caller's signal.
pub fn search_deadline(signal: Option<&AbortSignal>) -> SearchDeadline {
    todo!()
}

/// Parse the raw include/exclude fields into one matchable list (`None` when both are empty). A bad glob is an
/// [`FsSearchError`] on its field.
pub fn parse_globs(include: Option<&str>, exclude: Option<&str>) -> rt::Result<Option<CompiledGlobList>> {
    todo!()
}

// --- node engine ---------------------------------------------------------------

/// The options of [`search_with_node`].
#[derive(Clone)]
pub struct NodeSearchOpts {
    pub matcher: Rc<dyn Matcher>,
    pub max_results: i64,
    pub globs: Option<CompiledGlobList>,
    pub include_ignored: bool,
    pub signal: AbortSignal,
    pub make_abort_error: MakeAbortError,
    /// boxes: files from somewhere other than this host's disk.
    pub source: Option<Rc<dyn NodeSearchSource>>,
}

/// Pure-Node search: file discovery interleaved with a bounded pool of per-file scans, stopped as soon as the budget is spent.
/// Files come from `git ls-files` (byte path order) when gitignored files are hidden and the root is in a git work tree, else
/// from a sorted depth-first walk.
///
/// Deterministic: every scan carries a sequence number in discovery order, and completed scans are committed strictly in that
/// order, so two identical searches that truncate at the same boundary return the same files.
pub async fn search_with_node(root: &str, opts: NodeSearchOpts) -> rt::Result<FsSearchResponse> {
    todo!()
}

// --- ripgrep fast path ---------------------------------------------------------

thread_local! {
    /// The `rg` probe: `None` before the first one. (The TS tests load a second module instance to have a second cache; here the
    /// tests reset it.)
    static RESOLVED_RG: Cell<Option<bool>> = const { Cell::new(None) };
    static RESOLVED_RG_AT: Cell<i64> = const { Cell::new(0) };
}

/// The options of [`run_ripgrep`].
#[derive(Clone)]
pub struct RipgrepOpts {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub max_results: i64,
    pub globs: Option<CompiledGlobList>,
    pub include_ignored: bool,
    pub signal: AbortSignal,
    pub make_abort_error: MakeAbortError,
}

/// What [`run_ripgrep`] collected, in rg's order. Its events carry no file size: `size` is 0 for the caller to fill in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RipgrepMatches {
    pub files: Vec<FsSearchFileResult>,
    pub total_matches: i64,
    pub limit_hit: bool,
}

/// Run `rg --json` in `root` and read its event stream. With `visible`, matches in other files are dropped before they count;
/// with `includes_in_node`, the include globs are matched here instead of handed to rg. An rg that can't be started is a plain
/// error (the caller falls back); a bad glob or regex, an abort and exit 2 are [`FsSearchError`]s.
pub async fn run_ripgrep(
    root: &str,
    opts: &RipgrepOpts,
    visible: Option<HashSet<String>>,
    includes_in_node: bool,
    spawn_in: Option<&SearchSpawn>,
) -> rt::Result<RipgrepMatches> {
    todo!()
}

// --- file listing sources --------------------------------------------------------

/// Root-relative POSIX paths gathered for the listing, before selection and sizing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidatePaths {
    pub paths: Vec<String>,
    /// True when gathering stopped at [`FILE_LIST_SCAN_CEILING`].
    pub truncated: bool,
}

/// `a < b ? -1 : a > b ? 1 : 0`: the order of the strings' UTF-16 units.
pub fn compare_bytes(a: &str, b: &str) -> Ordering {
    str16::compare(a, b)
}

/// What [`run_path_lister`] gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathListerRun {
    pub paths: Vec<String>,
    pub truncated: bool,
    /// `None`: aborted, or killed from outside.
    pub code: Option<i64>,
    pub stderr: String,
}

/// Run a lister that prints NUL-terminated paths relative to `root`, optionally deduplicating them (git prints an unmerged path
/// once per stage). Stops at [`FILE_LIST_SCAN_CEILING`] with `truncated`. An abort kills the child and gives `code: None`; callers
/// check their signal again. `Err` when the command can't be started.
pub async fn run_path_lister(
    command: &str,
    args: &[&str],
    root: &str,
    signal: &AbortSignal,
    dedupe: bool,
    spawn_in: Option<&SearchSpawn>,
) -> rt::Result<PathListerRun> {
    todo!()
}

/// `rg --files`: honors .gitignore/.ignore unless `include_ignored`, never follows symlinks. Exit 2 with some output means a
/// subtree was unreadable, and is kept. Any other failure is a plain error so the caller falls back.
pub async fn list_with_ripgrep(
    root: &str,
    include_ignored: bool,
    signal: &AbortSignal,
    spawn_in: Option<&SearchSpawn>,
) -> rt::Result<CandidatePaths> {
    todo!()
}

/// Tracked plus untracked-but-not-ignored files under `root` (`git ls-files`). `None` when git is missing, `root` is not in a
/// work tree, or nothing is listed: the caller then walks.
pub async fn list_git_visible(root: &str, signal: &AbortSignal, spawn_in: Option<&SearchSpawn>) -> Option<CandidatePaths> {
    todo!()
}

/// Keep every path when they fit. Otherwise keep `preferred` paths first, then fill the remaining room shallowest-first (byte
/// order within the boundary depth).
pub fn select_listing(paths: &[String], max_files: i64, preferred: Option<&HashSet<String>>) -> Vec<String> {
    todo!()
}

/// A match in a line, end exclusive, in UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchSpan {
    pub start: i64,
    pub end: i64,
}

/// Finds the query in one line.
pub trait Matcher {
    fn find(&self, line: &str) -> Vec<MatchSpan>;
}

/// The literal matcher of the node engine. Regex mode is served only by ripgrep's non-backtracking engine.
pub fn create_matcher(query: &str, case_sensitive: bool, whole_word: bool) -> Rc<dyn Matcher> {
    todo!()
}

/// The matches of one file's text, at most 20 (then `truncated`); `None` without a match.
pub fn search_text_file(content: &str, path: &str, size: i64, matcher: &dyn Matcher) -> Option<FsSearchFileResult> {
    todo!()
}

/// A number, or a string read by `parseInt`, held between `min` and `max`; `fallback` for anything else.
pub fn clamp_int(value: Option<&Value>, min: i64, max: i64, fallback: i64) -> i64 {
    todo!()
}
