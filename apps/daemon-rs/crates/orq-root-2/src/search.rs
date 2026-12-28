//! Port of apps/daemon/src/search.ts: quick-open file listing (`/api/fs/files`) and content search (`/api/fs/search`), on
//! ripgrep where it is on PATH and on a bounded, deterministic Node engine where it is not.
//!
//! boxes: `boxes/remote/fs/search` runs the same listers, ripgrep arguments, output parsing and node engine against a box project
//! through the seams here ([`SearchSpawn`], [`NodeSearchSource`]); `None` is this host's own spawn and file system.
//!
//! "Characters", columns and match offsets are UTF-16 units.
use crate::archive::on_path;
use futures::stream::{LocalBoxStream, StreamExt};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{FsFilesResponse, FsProjectFile, FsSearchFileResult, FsSearchMatch, FsSearchResponse, FsSearchTool};
use orq_config_1::config_pkg::glob::{CompiledGlobList, CompiledPattern, GlobError, GlobField, matches_glob_list, merge_glob_lists, parse_glob_list};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::fs::{self, Dirent, sync};
use rt::json::{self, Map, Value};
use rt::process::{ChildProcess, SIGTERM, SpawnOptions, Stdio, StdioOptions, spawn};
use rt::stream::{Readable, Yielder, generator};
use rt::{Deferred, Error, ErrorClass, Promise, num, path, sort, str16};
use serde::Deserialize;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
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
    fn class_name(&self) -> Cow<'static, str> {
        "FsSearchError".into()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "field"]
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
    let use_rg = resolve_rg();
    let include_ignored = options.include_ignored;
    let SearchDeadline { signal, make_abort_error } = search_deadline(options.signal.as_ref());
    let check_abort = check_abort(&signal, &make_abort_error);
    check_abort()?;

    let root_path = path::resolve(&[root]);
    if !fs::stat(&root_path).await?.is_directory() {
        return Err(FsSearchError::new(400, "FS_ERROR", "Not a directory.", None).into());
    }
    let max_files = clamp_int(options.max_files.as_ref(), 1, FILE_LIST_LIMIT, FILE_LIST_LIMIT);

    let mut candidates = None;
    // With `include_ignored`, the non-ignored files, which win a capped selection.
    let mut preferred = None;
    let mut parents = None;
    if use_rg {
        let visible = async { if include_ignored { Ok(list_with_ripgrep(&root_path, false, &signal, None).await.ok()) } else { Ok(None) } };
        match rt::promise::finish2(list_with_ripgrep(&root_path, include_ignored, &signal, None), visible).await {
            Ok((all, visible)) => (candidates, preferred) = (Some(all), visible),
            Err(error) if error.is::<FsSearchError>() => return Err(error),
            // A spawn or walk failure falls through to the slower sources.
            Err(_) => {}
        }
    }
    check_abort()?;
    let mut candidates = match candidates {
        Some(candidates) => candidates,
        None => {
            let visible = list_git_visible(&root_path, &signal, None).await;
            check_abort()?;
            parents = visible.as_ref().map(|_| ParentCheck::new(&root_path));
            match visible {
                Some(visible) if !include_ignored => visible,
                visible => {
                    preferred = visible;
                    walk_candidates(&root_path, max_files, &check_abort).await?
                }
            }
        }
    };

    let preferred: Option<HashSet<String>> = preferred.map(|visible| {
        if candidates.truncated {
            // A gather that stopped early (walk depth, scan ceiling) may have missed some.
            let gathered: HashSet<&String> = candidates.paths.iter().collect();
            let missing: Vec<String> = visible.paths.iter().filter(|path| !gathered.contains(path)).cloned().collect();
            candidates.paths.extend(missing);
        }
        visible.paths.into_iter().collect()
    });
    let truncated = candidates.truncated || candidates.paths.len() as i64 > max_files;
    let selected = select_listing(&candidates.paths, max_files, preferred.as_ref());
    let mut files = stat_candidates(&root_path, selected, parents.as_ref(), &check_abort).await?;
    check_abort()?;
    sort::sort_by(&mut files, |a, b| rt::intl::locale_compare(&a.path, &b.path));
    Ok(FsFilesResponse { root: root_path, files, truncated })
}

fn check_abort(signal: &AbortSignal, make_abort_error: &MakeAbortError) -> CheckAbort {
    let (signal, make_abort_error) = (signal.clone(), make_abort_error.clone());
    Rc::new(move || if signal.aborted() { Err(make_abort_error().into()) } else { Ok(()) })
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
    let SearchProjectFilesOptions { query, case_sensitive, whole_word, regex, include, exclude, max_results, include_ignored, signal } = options;
    let refuse = |message: String| Err(FsSearchError::new(400, "INVALID_REQUEST", message, Some(FsSearchField::Query)).into());
    if query.is_empty() {
        return refuse("q required.".into());
    }
    if str16::len(&query) > SEARCH_QUERY_LIMIT {
        return refuse(format!("q must be {SEARCH_QUERY_LIMIT} characters or fewer."));
    }
    // Short-circuit an already-cancelled request before spawning any work.
    if signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Err(FsSearchError::new(499, "REQUEST_ABORTED", "Request aborted.", None).into());
    }

    let max_results = clamp_int(max_results.as_ref(), 1, SEARCH_MATCH_MAX_LIMIT, SEARCH_MATCH_DEFAULT_LIMIT);
    let globs = parse_globs(include.as_deref(), exclude.as_deref())?;
    let root_path = path::resolve(&[root]);
    let SearchDeadline { signal, make_abort_error } = search_deadline(signal.as_ref());

    if resolve_rg() {
        let opts = RipgrepOpts {
            query: query.clone(),
            case_sensitive,
            whole_word,
            regex,
            max_results,
            globs: globs.clone(),
            include_ignored,
            signal: signal.clone(),
            make_abort_error: make_abort_error.clone(),
        };
        match search_with_ripgrep(fs_root, &root_path, &opts).await {
            // An rg that could not be started (it vanished after the probe) is any other error: on to the node engine.
            Err(error) if !error.is::<FsSearchError>() => {}
            answer => return answer,
        }
    }

    // Regex requires ripgrep's non-backtracking engine.
    if regex {
        let message = "Regex search requires ripgrep (rg) installed on the server. Turn off regex mode or install rg.";
        return Err(FsSearchError::new(400, "REGEX_UNSUPPORTED", message, Some(FsSearchField::Query)).into());
    }
    let matcher = create_matcher(&query, case_sensitive, whole_word);
    search_with_node(&root_path, NodeSearchOpts { matcher, max_results, globs, include_ignored, signal, make_abort_error, source: None }).await
}

/// What [`search_deadline`] gives.
#[derive(Clone)]
pub struct SearchDeadline {
    pub signal: AbortSignal,
    pub make_abort_error: MakeAbortError,
}

/// Compose the 10 s search backstop with the caller's signal.
pub fn search_deadline(signal: Option<&AbortSignal>) -> SearchDeadline {
    let backstop = AbortSignal::timeout(SEARCH_TIMEOUT_MS);
    let signals: Vec<AbortSignal> = signal.into_iter().chain([&backstop]).cloned().collect();
    let make_abort_error = move || {
        if backstop.aborted() {
            FsSearchError::new(504, "SEARCH_TIMEOUT", "Search timed out.", None)
        } else {
            FsSearchError::new(499, "REQUEST_ABORTED", "Request aborted.", None)
        }
    };
    SearchDeadline { signal: AbortSignal::any(&signals), make_abort_error: Rc::new(make_abort_error) }
}

/// Parse the raw include/exclude fields into one matchable list (`None` when both are empty). A bad glob is an
/// [`FsSearchError`] on its field.
pub fn parse_globs(include: Option<&str>, exclude: Option<&str>) -> rt::Result<Option<CompiledGlobList>> {
    let parse = |raw: Option<&str>, kind: GlobField, field: FsSearchField| {
        let Some(raw) = raw.map(str16::trim).filter(|raw| !raw.is_empty()) else { return Ok(None) };
        parse_glob_list(raw, kind).map(Some).map_err(|error| match error.downcast_ref::<GlobError>() {
            Some(GlobError { message, pattern }) => FsSearchError::new(400, "INVALID_GLOB", format!("{message}: {pattern}"), Some(field)).into(),
            None => error,
        })
    };
    let include = parse(include, GlobField::Include, FsSearchField::Include)?;
    let exclude = parse(exclude, GlobField::Exclude, FsSearchField::Exclude)?;
    Ok((include.is_some() || exclude.is_some()).then(|| merge_glob_lists(include.into_iter().chain(exclude))))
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

/// Scans under way or parked behind an earlier one: past this, discovery waits. A slow head-of-line scan then holds it up
/// instead of buffering the whole tree.
const MAX_BUFFERED: usize = SEARCH_CONCURRENCY * 2;

struct NodeSearch {
    root: String,
    opts: NodeSearchOpts,
    check_abort: CheckAbort,
    results: RefCell<Vec<FsSearchFileResult>>,
    total_matches: Cell<i64>,
    limit_hit: Cell<bool>,
    source_partial: Cell<bool>,
    stop: Cell<bool>,
    first_error: RefCell<Option<Error>>,
    permits: Semaphore,
    /// Scans not settled yet, by sequence number.
    active: RefCell<IndexMap<usize, Promise<()>>>,
    /// The reorder buffer: completed scans wait here until every earlier one has committed.
    pending: RefCell<HashMap<usize, Option<FsSearchFileResult>>>,
    /// The next sequence number to commit.
    commit_seq: Cell<usize>,
    /// Scans launched and not settled.
    in_flight: Cell<usize>,
    /// Discovery, waiting for room in the buffer.
    buffer_waiter: RefCell<Option<Deferred<()>>>,
}
impl NodeSearch {
    fn buffer_full(&self) -> bool {
        self.pending.borrow().len() + self.in_flight.get() >= MAX_BUFFERED
    }
    async fn wait_for_buffer(&self) {
        if self.stop.get() || !self.buffer_full() {
            return;
        }
        let room = Deferred::new();
        self.buffer_waiter.replace(Some(room.clone()));
        room.promise().await;
    }
    fn release_buffer(&self) {
        if !self.stop.get() && self.buffer_full() {
            return;
        }
        if let Some(waiter) = self.buffer_waiter.take() {
            waiter.resolve(());
        }
    }

    fn fail(&self, error: Error) {
        self.first_error.borrow_mut().get_or_insert(error);
        self.stop.set(true);
    }

    /// Commit every contiguous finished scan. Synchronous, so the budget is spent atomically and in discovery order.
    fn drain_commits(&self) {
        loop {
            let seq = self.commit_seq.get();
            let Some(result) = self.pending.borrow_mut().remove(&seq) else { return };
            self.commit_seq.set(seq + 1);
            // No matches, or the budget is already spent.
            let Some(mut result) = result.filter(|_| !self.stop.get()) else { continue };
            let max = self.opts.max_results;
            let budget = max - self.total_matches.get();
            if budget <= 0 {
                self.limit_hit.set(true);
                self.stop.set(true);
                continue;
            }
            if result.matches.len() as i64 > budget {
                result.matches.truncate(budget as usize);
                result.truncated = true;
            }
            self.total_matches.set(self.total_matches.get() + result.matches.len() as i64);
            let spent = self.total_matches.get() >= max;
            if result.truncated || spent {
                self.limit_hit.set(true);
            }
            if spent {
                self.stop.set(true);
            }
            self.results.borrow_mut().push(result);
        }
    }

    async fn scan_entry(&self, entry: &NodeFileEntry) -> rt::Result<Option<FsSearchFileResult>> {
        if self.stop.get() {
            return Ok(None);
        }
        (self.check_abort)()?;
        let result = match &self.opts.source {
            Some(source) => source.scan(entry, &*self.opts.matcher, &self.check_abort).await?,
            None => scan_one_file(entry, &*self.opts.matcher, &self.check_abort).await?,
        };
        // A request aborted or timed out during the read must not fold into a success payload.
        (self.check_abort)()?;
        Ok(result)
    }
    async fn scan(&self, seq: usize, entry: NodeFileEntry) {
        let result = self.scan_entry(&entry).await.unwrap_or_else(|error| {
            // An abort or timeout must surface; a single vanished or unreadable file is skipped (as rg does).
            if error.is::<FsSearchError>() {
                self.fail(error);
            }
            None
        });
        // Always recorded, so the reorder buffer can advance past it.
        self.pending.borrow_mut().insert(seq, result);
        self.in_flight.set(self.in_flight.get() - 1);
        self.permits.release();
        self.drain_commits();
        self.release_buffer();
        self.active.borrow_mut().shift_remove(&seq);
    }

    async fn discover(self: &Rc<Self>) -> rt::Result<()> {
        (self.check_abort)()?;
        let mut source = match &self.opts.source {
            Some(source) => source.entries(self.check_abort.clone()).await?,
            None => node_file_entries(&self.root, self.opts.include_ignored, &self.opts.signal, &self.check_abort).await?,
        };
        // A listing cut at its ceiling leaves files unsearched: report the limit.
        self.source_partial.set(source.partial);
        let mut seq = 0;
        while let Some(entry) = source.entries.next().await {
            let entry = entry?;
            if self.stop.get() {
                return Ok(());
            }
            (self.check_abort)()?;
            if entry.size > SEARCH_FILE_SIZE_LIMIT || self.opts.globs.as_ref().is_some_and(|globs| !matches_glob_list(globs, &entry.rel_posix)) {
                continue;
            }
            // Before a permit is taken.
            self.wait_for_buffer().await;
            if self.stop.get() {
                return Ok(());
            }
            self.permits.acquire().await;
            if self.stop.get() {
                self.permits.release();
                return Ok(());
            }
            self.in_flight.set(self.in_flight.get() + 1);
            let this = self.clone();
            let scan = rt::spawn(async move { this.scan(seq, entry).await });
            if !scan.is_settled() {
                self.active.borrow_mut().insert(seq, scan);
            }
            seq += 1;
        }
        Ok(())
    }
}

/// Minimal FIFO semaphore bounding the number of concurrent file scans.
struct Semaphore {
    permits: Cell<usize>,
    waiters: RefCell<VecDeque<Deferred<()>>>,
}
impl Semaphore {
    fn new(permits: usize) -> Self {
        Self { permits: Cell::new(permits), waiters: RefCell::default() }
    }
    async fn acquire(&self) {
        if self.permits.get() > 0 {
            self.permits.set(self.permits.get() - 1);
            return;
        }
        let turn = Deferred::new();
        self.waiters.borrow_mut().push_back(turn.clone());
        turn.promise().await;
    }
    fn release(&self) {
        let next = self.waiters.borrow_mut().pop_front();
        match next {
            Some(next) => _ = next.resolve(()),
            None => self.permits.set(self.permits.get() + 1),
        }
    }
}

/// Read one file, sniffing for binary content before decoding the remainder.
async fn scan_one_file(entry: &NodeFileEntry, matcher: &dyn Matcher, check_abort: &CheckAbort) -> rt::Result<Option<FsSearchFileResult>> {
    if entry.size == 0 {
        return Ok(None);
    }
    let fh = fs::open(&entry.safe_path, "r").await?;
    let content = read_text(&fh, entry.size as usize, check_abort).await;
    fh.close().await?;
    Ok(content?.and_then(|content| search_text_file(&content, &entry.rel_posix, entry.size, matcher)))
}
/// `None` when the first 8 KiB look binary (the rest is then not read).
async fn read_text(fh: &fs::FileHandle, size: usize, check_abort: &CheckAbort) -> rt::Result<Option<String>> {
    let mut buffer = vec![0; size];
    let mut filled = fh.read(&mut buffer[..size.min(8192)], Some(0)).await?;
    if buffer[..filled].contains(&0) {
        return Ok(None);
    }
    while filled < size {
        // Bail out of a large multi-chunk read the moment the request is cancelled.
        check_abort()?;
        let read = fh.read(&mut buffer[filled..], Some(filled as i64)).await?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(Some(String::from_utf8_lossy(&buffer[..filled]).into_owned()))
}

/// Pure-Node search: file discovery interleaved with a bounded pool of per-file scans, stopped as soon as the budget is spent.
/// Files come from `git ls-files` (byte path order) when gitignored files are hidden and the root is in a git work tree, else
/// from a sorted depth-first walk.
///
/// Deterministic: every scan carries a sequence number in discovery order, and completed scans are committed strictly in that
/// order, so two identical searches that truncate at the same boundary return the same files.
pub async fn search_with_node(root: &str, opts: NodeSearchOpts) -> rt::Result<FsSearchResponse> {
    let check_abort = check_abort(&opts.signal, &opts.make_abort_error);
    let search = Rc::new(NodeSearch {
        root: root.to_owned(),
        opts,
        check_abort: check_abort.clone(),
        results: RefCell::default(),
        total_matches: Cell::new(0),
        limit_hit: Cell::new(false),
        source_partial: Cell::new(false),
        stop: Cell::new(false),
        first_error: RefCell::default(),
        permits: Semaphore::new(SEARCH_CONCURRENCY),
        active: RefCell::default(),
        pending: RefCell::default(),
        commit_seq: Cell::new(0),
        in_flight: Cell::new(0),
        buffer_waiter: RefCell::default(),
    });
    if let Err(error) = search.discover().await {
        search.fail(error);
    }
    let active: Vec<Promise<()>> = search.active.borrow().values().cloned().collect();
    rt::promise::all_settled(active).await;
    search.drain_commits();
    if let Some(error) = search.first_error.take() {
        return Err(error);
    }
    // A request that aborted or timed out just as the last scans settled must never be a success payload.
    check_abort()?;

    let mut files = search.results.take();
    sort::sort_by(&mut files, |a, b| rt::intl::locale_compare(&a.path, &b.path));
    let limit_hit = search.limit_hit.get() || search.source_partial.get();
    Ok(FsSearchResponse { files, total_matches: search.total_matches.get(), limit_hit, tool: FsSearchTool::Node })
}

// --- ripgrep fast path ---------------------------------------------------------

thread_local! {
    /// The `rg` probe: `None` before the first one. (The TS tests load a second module instance to have a second cache; here the
    /// tests reset it.)
    static RESOLVED_RG: Cell<Option<bool>> = const { Cell::new(None) };
    static RESOLVED_RG_AT: Cell<i64> = const { Cell::new(0) };
}

/// Probe for `rg` on PATH, caching a hit forever and a miss for [`RG_NEGATIVE_TTL_MS`].
fn resolve_rg() -> bool {
    let now = rt::date::now();
    match RESOLVED_RG.get() {
        Some(true) => return true,
        Some(false) if now - RESOLVED_RG_AT.get() < RG_NEGATIVE_TTL_MS => return false,
        _ => {}
    }
    let found = on_path("rg");
    RESOLVED_RG.set(Some(found));
    RESOLVED_RG_AT.set(now);
    found
}

/// ripgrep's `{text}` or `{bytes}` (base64).
#[derive(Default, Deserialize)]
#[serde(default)]
struct RgTextField {
    text: Option<String>,
    bytes: Option<String>,
}
impl RgTextField {
    fn into_text(self) -> String {
        match self {
            Self { text: Some(text), .. } => text,
            field => String::from_utf8_lossy(&field.into_bytes()).into_owned(),
        }
    }
    /// The raw bytes, so byte submatch offsets can be sliced.
    fn into_bytes(self) -> Vec<u8> {
        match self {
            Self { bytes: Some(bytes), .. } => rt::base64::decode(&bytes),
            Self { text, .. } => text.unwrap_or_default().into_bytes(),
        }
    }
}
/// Byte offsets into the line, end exclusive.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RgSubmatch {
    start: usize,
    end: usize,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct RgMatchData {
    path: RgTextField,
    lines: RgTextField,
    line_number: Option<i64>,
    submatches: Vec<RgSubmatch>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct RgMessage {
    #[serde(rename = "type")]
    kind: String,
    data: Option<RgMatchData>,
}

/// Escape `[` and `]` for ripgrep's glob parser so they match literally: our glob grammar has no `[]` character classes, but rg
/// treats `[...]` as one. rg escapes a bracket as a single-char class: `[` → `[[]`, `]` → `[]]`.
fn escape_rg_brackets(source: &str) -> String {
    rt::re!(r"[[\]]", "g").replace_with(source, |m| if m.text() == "[" { "[[]" } else { "[]]" })
}

/// ripgrep-backed search: its `--json` event stream, with each submatch's byte offsets converted to UTF-16 ones so the output
/// matches the node engine's.
async fn search_with_ripgrep(fs_root: &str, root: &str, opts: &RipgrepOpts) -> rt::Result<FsSearchResponse> {
    // A positive rg glob overrides ignore rules (`-g '*.ts'` also searches a gitignored `x.ts`). While ignored files are hidden, an
    // include glob therefore needs the set of visible files (`rg --files` with the same ignore rules, cheap next to the search) to
    // drop such matches before they count. Without that set (lister failed or hit its ceiling) the includes are matched here
    // instead: correct, but rg then reads every visible file.
    let throw_if_aborted = || if opts.signal.aborted() { Err(Error::from((opts.make_abort_error)())) } else { Ok(()) };
    let mut visible = None;
    let mut includes_in_node = false;
    if !opts.include_ignored && opts.globs.as_ref().is_some_and(|globs| !globs.include.is_empty()) {
        let listing = list_with_ripgrep(root, false, &opts.signal, None).await.ok();
        throw_if_aborted()?;
        visible = listing.filter(|listing| !listing.truncated).map(|listing| listing.paths.into_iter().collect());
        includes_in_node = visible.is_none();
    }
    let mut collected = run_ripgrep(root, opts, visible, includes_in_node, None).await?;

    // ripgrep's match events carry no file size. Files live under `root` (already sandboxed); guard anyway.
    for file in &mut collected.files {
        throw_if_aborted()?;
        match assert_inside_fs_root(fs_root, &path::join(&[root, &file.path])).await {
            Ok(safe) => file.size = fs::stat(&safe).await.map_or(0, |info| info.size),
            Err(error) if error.is::<FsSandboxError>() => file.size = 0,
            Err(error) => return Err(error),
        }
    }
    throw_if_aborted()?;

    // rg streams files in traversal order; sorted, both engines produce identical, stable output.
    sort::sort_by(&mut collected.files, |a, b| rt::intl::locale_compare(&a.path, &b.path));
    let RipgrepMatches { files, total_matches, limit_hit } = collected;
    Ok(FsSearchResponse { files, total_matches, limit_hit, tool: FsSearchTool::Rg })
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

/// Which files' matches count (see [`search_with_ripgrep`]).
enum RgFilter {
    All,
    Visible(HashSet<String>),
    Globs(CompiledGlobList),
}

/// A `rg --json` stream as read so far.
struct RgRun {
    max_results: i64,
    filter: RgFilter,
    /// The last path checked against `filter`.
    checked: Option<(String, bool)>,
    found: RipgrepMatches,
    current: Option<FsSearchFileResult>,
    /// An unterminated line.
    stdout: String,
    stderr: String,
    /// rg printed its closing summary.
    searched: bool,
    settled: bool,
}
impl RgRun {
    fn allowed(&mut self, path: &str) -> bool {
        if let Some((_, allowed)) = self.checked.as_ref().filter(|(checked, _)| checked == path) {
            return *allowed;
        }
        let allowed = match &self.filter {
            RgFilter::All => return true,
            RgFilter::Visible(visible) => visible.contains(path),
            RgFilter::Globs(globs) => matches_glob_list(globs, path),
        };
        self.checked = Some((path.to_owned(), allowed));
        allowed
    }

    /// True when a match past the global cap arrived: rg can stop.
    fn read_line(&mut self, line: &str) -> bool {
        // A stray partial line is ignored.
        let Ok(RgMessage { kind, data }) = json::parse_as::<RgMessage>(line) else { return false };
        // rg ends every search it ran with a summary, and prints none for a bad glob or regex.
        self.searched |= kind == "summary";
        let Some(data) = data else { return false };
        if kind != "match" {
            return false;
        }
        let path = data.path.into_text();
        let path = path.strip_prefix("./").unwrap_or(&path);
        if !self.allowed(path) {
            return false;
        }
        if self.current.as_ref().is_none_or(|current| current.path != path) {
            let next = FsSearchFileResult { path: path.to_owned(), ..Default::default() };
            self.found.files.extend(self.current.replace(next));
        }
        let Some(current) = self.current.as_mut().filter(|current| !current.truncated) else { return false };

        let bytes = data.lines.into_bytes();
        let text = String::from_utf8_lossy(&bytes);
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let offset = |byte: usize| str16::len(&String::from_utf8_lossy(&bytes[..byte.min(bytes.len())])) as i64;
        for submatch in &data.submatches {
            if self.found.total_matches >= self.max_results {
                self.found.limit_hit = true;
                // Matches already kept of this file: a real one is being dropped, so it is truncated. Without any it is the file just
                // past the boundary, which neither engine returns.
                current.truncated = true;
                if current.matches.is_empty() {
                    self.current = None;
                }
                return true;
            }
            if current.matches.len() >= SEARCH_MATCHES_PER_FILE_LIMIT {
                current.truncated = true;
                self.found.limit_hit = true;
                break;
            }
            let line = data.line_number.unwrap_or(0);
            current.matches.push(line_match(line, text, MatchSpan { start: offset(submatch.start), end: offset(submatch.end) }));
            self.found.total_matches += 1;
        }
        false
    }
}

/// Run `rg --json` in `root` and read its event stream. With `visible`, matches in other files are dropped before they count;
/// with `includes_in_node`, the include globs are matched here instead of handed to rg. An rg that can't be started is a plain
/// error (the caller falls back); a bad glob or regex, an abort and any other failure are [`FsSearchError`]s.
pub async fn run_ripgrep(
    root: &str,
    opts: &RipgrepOpts,
    visible: Option<HashSet<String>>,
    includes_in_node: bool,
    spawn_in: Option<&SearchSpawn>,
) -> rt::Result<RipgrepMatches> {
    if opts.signal.aborted() {
        return Err((opts.make_abort_error)().into());
    }
    let size_limit = SEARCH_FILE_SIZE_LIMIT.to_string();
    // No `--sort path`: it forces a single-threaded walk (several times slower). rg still writes each file's matches contiguously, and
    // the result is sorted later; only which files make it under a reached cap can vary run to run.
    let mut args: Vec<String> = ["--json", "--hidden", "--no-config", "--crlf", "--max-filesize", &size_limit].map(str::to_owned).into();
    let mut arg = |arg: &str| args.push(arg.to_owned());
    arg(if opts.case_sensitive { "--case-sensitive" } else { "--ignore-case" });
    // Without it rg honors .gitignore/.ignore: a gitignored build or worktree directory would otherwise dominate the search.
    if opts.include_ignored {
        arg("--no-ignore");
    }
    if opts.whole_word {
        arg("-w");
    }
    // Each emitted `-g` argument, exactly as rg gets it, and the raw field it came from: rg's complaint about a glob echoes it.
    let mut field_by_glob: HashMap<String, FsSearchField> = HashMap::new();
    // Glob ORDER: user includes, then user excludes, then the built-in `!.git`/`!node_modules` LAST. rg applies "later glob wins", so
    // the built-ins always override any user glob (parity with the node walker, which cannot descend into SKIP_DIRS).
    if let Some(globs) = &opts.globs {
        let mut emit = |pattern: &CompiledPattern, negate: bool| {
            // The root anchor `source` drops: a slash-less rg glob matches the basename at any depth.
            let glob = format!("{}{}{}", if negate { "!" } else { "" }, if pattern.anchored { "/" } else { "" }, escape_rg_brackets(&pattern.source));
            arg("-g");
            arg(&glob);
            field_by_glob.insert(glob, if pattern.field == Some(GlobField::Exclude) { FsSearchField::Exclude } else { FsSearchField::Include });
        };
        if !includes_in_node {
            globs.include.iter().for_each(|pattern| emit(pattern, false));
        }
        // Exclusions only remove files, so they always go to rg.
        globs.exclude.iter().for_each(|pattern| emit(pattern, true));
    }
    ["-g", "!.git", "-g", "!node_modules"].into_iter().for_each(&mut arg);
    // Both forms are safe for a leading '-': the pattern bound to its flag, or after the end of the options.
    if opts.regex {
        arg("--regexp");
    } else {
        arg("--fixed-strings");
        arg("--");
    }
    arg(&opts.query);
    arg(".");

    let child: Rc<dyn SearchProcess> = match spawn_in {
        Some(spawn_in) => spawn_in("rg", args, root)?,
        None => Rc::new(spawn("rg", &args, SpawnOptions { cwd: Some(root.to_owned()), ..Default::default() })?),
    };
    let filter = match (visible, &opts.globs) {
        (Some(visible), _) => RgFilter::Visible(visible),
        (None, Some(globs)) if includes_in_node => RgFilter::Globs(globs.clone()),
        _ => RgFilter::All,
    };
    let run = Rc::new(RefCell::new(RgRun {
        max_results: opts.max_results,
        filter,
        checked: None,
        found: RipgrepMatches::default(),
        current: None,
        stdout: String::new(),
        stderr: String::new(),
        searched: false,
        settled: false,
    }));
    let done: Deferred<rt::Result<()>> = Deferred::new();
    let finish = {
        let (run, done) = (run.clone(), done.clone());
        Rc::new(move |result: rt::Result<()>| {
            if !std::mem::replace(&mut run.borrow_mut().settled, true) {
                done.resolve(result);
            }
        })
    };

    let on_abort = opts.signal.on_abort({
        let (child, finish, make_abort_error) = (child.clone(), finish.clone(), opts.make_abort_error.clone());
        move |_| {
            child.kill();
            finish(Err(make_abort_error().into()));
        }
    });
    child.stdout().on_text({
        // Weak: the child owns this listener.
        let (child, run, finish) = (Rc::downgrade(&child), run.clone(), finish.clone());
        move |chunk| {
            let mut state = run.borrow_mut();
            if state.settled {
                return;
            }
            let mut buffer = std::mem::take(&mut state.stdout) + chunk;
            let mut read = 0;
            while let Some(newline) = buffer[read..].find('\n') {
                let line = &buffer[read..read + newline];
                read += newline + 1;
                if state.read_line(line) {
                    drop(state);
                    if let Some(child) = child.upgrade() {
                        child.kill();
                    }
                    finish(Ok(()));
                    return;
                }
            }
            buffer.drain(..read);
            state.stdout = buffer;
        }
    });
    child.stderr().on_text({
        let run = run.clone();
        move |chunk| {
            let stderr = &mut run.borrow_mut().stderr;
            if str16::len(stderr) < 8192 {
                stderr.push_str(chunk);
            }
        }
    });
    // It could not be started (rg vanished after the probe): a plain error, so the caller falls back to the node engine.
    child.on_error({
        let finish = finish.clone();
        Box::new(move |error| finish(Err(error.clone())))
    });
    child.on_close({
        let run = run.clone();
        Box::new(move |code| {
            let (full, searched, stderr) = {
                let mut state = run.borrow_mut();
                if state.settled {
                    return;
                }
                let rest = std::mem::take(&mut state.stdout);
                (state.read_line(&rest), state.searched, state.stderr.clone())
            };
            // 0 = matches, 1 = no matches (both success); 2 = error. An unreadable file or directory also exits 2, after the rest was
            // searched: it is skipped, like in the node engine.
            if full || matches!(code, Some(0 | 1)) || (code == Some(2) && searched) {
                return finish(Ok(()));
            }
            finish(Err(ripgrep_failure(code, &stderr, &field_by_glob).into()));
        })
    });

    let result = done.promise().await;
    opts.signal.off(on_abort);
    result?;
    let mut run = run.borrow_mut();
    let mut found = std::mem::take(&mut run.found);
    found.files.extend(run.current.take());
    found.limit_hit |= found.total_matches >= opts.max_results;
    Ok(found)
}

/// The answer for an rg that failed: a bad `-g` glob and a bad regex both exit 2, and its stderr says which.
fn ripgrep_failure(code: Option<i64>, stderr: &str, field_by_glob: &HashMap<String, FsSearchField>) -> FsSearchError {
    let lines: Vec<&str> = str16::trim(stderr).split('\n').collect();
    let tail = lines[lines.len().saturating_sub(4)..].join(" ");
    let tail = match str16::slice(&tail, 0, 500).into_owned() {
        tail if tail.is_empty() => format!("ripgrep exited with code {}.", code.map_or("null".to_owned(), |code| code.to_string())),
        tail => tail,
    };
    // Checked first: rg's glob error text ("error parsing glob '…'") also matches the regex pattern below.
    if rt::re!("glob", "i").test(stderr) {
        let offending = rt::re!(r"error parsing glob '(.+?)':").exec(stderr).and_then(|m| m.get(1));
        let field = offending.and_then(|glob| field_by_glob.get(glob)).copied().unwrap_or(FsSearchField::Include);
        return FsSearchError::new(400, "INVALID_GLOB", tail, Some(field));
    }
    let is_regex_error = rt::re!("regex parse error|error parsing", "i").test(stderr);
    FsSearchError::new(400, if is_regex_error { "INVALID_REQUEST" } else { "FS_ERROR" }, tail, None)
}

// --- file listing sources --------------------------------------------------------

/// Root-relative POSIX paths gathered for the listing, before selection and sizing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidatePaths {
    pub paths: Vec<String>,
    /// True when gathering stopped at [`FILE_LIST_SCAN_CEILING`].
    pub truncated: bool,
}

/// The node engine's files: git's visible files when ignored ones are hidden, else a depth-first walk.
async fn node_file_entries(root: &str, include_ignored: bool, signal: &AbortSignal, check_abort: &CheckAbort) -> rt::Result<NodeFileEntries> {
    let (root, check_abort) = (root.to_owned(), check_abort.clone());
    if !include_ignored {
        let listed = list_git_visible(&root, signal, None).await;
        check_abort()?;
        if let Some(CandidatePaths { paths, truncated }) = listed {
            let entries = generator(|out| listed_file_entries(root, paths, check_abort, out)).boxed_local();
            return Ok(NodeFileEntries { entries, partial: truncated });
        }
    }
    let entries = generator(|out| walk_file_entries(root, check_abort, out)).boxed_local();
    Ok(NodeFileEntries { entries, partial: false })
}

/// The listed paths that are still regular files, in byte path order.
async fn listed_file_entries(root: String, mut paths: Vec<String>, check_abort: CheckAbort, out: Yielder<NodeFileEntry>) -> rt::Result<()> {
    let parents = ParentCheck::new(&root);
    sort::sort_by(&mut paths, |a, b| compare_bytes(a, b));
    for rel_posix in paths {
        check_abort()?;
        if !parents.check(&rel_posix).await {
            continue;
        }
        let safe_path = path::join(&[&root, &rel_posix]);
        if let Some(info) = fs::lstat(&safe_path).await.ok().filter(fs::Stats::is_file) {
            out.put(NodeFileEntry { rel_posix, safe_path, size: info.size }).await;
        }
    }
    Ok(())
}

/// Depth-first walk of every regular file under `root`, siblings in byte order.
///
/// Symlinks are skipped entirely, files and directories alike, as ripgrep does by default. It is also the sandbox guarantee (a
/// symlink is the only entry that could point outside the root; the realpath of any other child of an inside-root directory is
/// still under it) and the cycle guard.
async fn walk_file_entries(root: String, check_abort: CheckAbort, out: Yielder<NodeFileEntry>) -> rt::Result<()> {
    // The directories being walked, each with the entries left to visit.
    let mut open: Vec<(String, std::vec::IntoIter<Dirent>)> = Vec::new();
    let mut enter = Some(root.clone());
    loop {
        if let Some(dir) = enter.take() {
            check_abort()?;
            // An unreadable directory: its subtree is skipped.
            let mut entries = fs::readdir_types(&dir).await.unwrap_or_default();
            // Byte order, like the git listing, so a capped search keeps a stable path-order prefix.
            sort::sort_by(&mut entries, |a, b| compare_bytes(&a.name, &b.name));
            open.push((dir, entries.into_iter()));
        }
        let Some((dir, entries)) = open.last_mut() else { return Ok(()) };
        let Some(entry) = entries.next() else {
            open.pop();
            continue;
        };
        check_abort()?;
        if entry.is_symbolic_link() {
            continue;
        }
        let candidate = path::join(&[dir, &entry.name]);
        if entry.is_directory() {
            if !SKIP_DIRS.contains(&entry.name.as_str()) {
                enter = Some(candidate);
            }
            continue;
        }
        if !entry.is_file() {
            continue;
        }
        let Ok(info) = fs::stat(&candidate).await else { continue };
        let rel_posix = path::relative(&root, &candidate);
        if rel_posix.is_empty() || rel_posix == ".." || rel_posix.starts_with("../") {
            continue;
        }
        out.put(NodeFileEntry { rel_posix, safe_path: candidate, size: info.size }).await;
    }
}

/// `a < b ? -1 : a > b ? 1 : 0`: the order of the strings' UTF-16 units.
pub fn compare_bytes(a: &str, b: &str) -> Ordering {
    str16::compare(a, b)
}

/// Normalize one path printed by rg or git relative to the root; `None` when it must not be listed: anything escaping the root,
/// and anything under `.git`/`node_modules`.
fn normalize_listed_path(raw: &str) -> Option<&str> {
    let rel = raw.strip_prefix("./").unwrap_or(raw);
    // git prints an untracked nested repository as `dir/`; lstat later drops it.
    let rel = rel.strip_suffix('/').unwrap_or(rel);
    // An empty, `.` or `..` segment could escape the root or alias a path.
    let listable = |segment: &str| !matches!(segment, "" | "." | "..") && !SKIP_DIRS.contains(&segment);
    rel.split('/').all(listable).then_some(rel)
}

/// What a lister printed so far.
struct ListerRun {
    paths: Vec<String>,
    seen: Option<HashSet<String>>,
    /// An unterminated path.
    pending: Vec<u8>,
    stderr: String,
    settled: bool,
}
impl ListerRun {
    /// True when [`FILE_LIST_SCAN_CEILING`] was reached.
    fn read(&mut self, chunk: &[u8]) -> bool {
        // Decoded up to the last terminator: a multi-byte character can't straddle it.
        let Some(end) = chunk.iter().rposition(|b| *b == 0) else {
            self.pending.extend_from_slice(chunk);
            return false;
        };
        self.pending.extend_from_slice(&chunk[..end]);
        let complete = std::mem::replace(&mut self.pending, chunk[end + 1..].to_vec());
        for raw in String::from_utf8_lossy(&complete).split('\0') {
            let Some(rel) = normalize_listed_path(raw) else { continue };
            if self.seen.as_mut().is_some_and(|seen| !seen.insert(rel.to_owned())) {
                continue;
            }
            self.paths.push(rel.to_owned());
            if self.paths.len() >= FILE_LIST_SCAN_CEILING {
                return true;
            }
        }
        false
    }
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
    if signal.aborted() {
        return Ok(PathListerRun::default());
    }
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let child: Rc<dyn SearchProcess> = match spawn_in {
        Some(spawn_in) => spawn_in(command, args, root)?,
        None => {
            let stdio = StdioOptions::from([Stdio::Ignore, Stdio::Pipe, Stdio::Pipe]);
            Rc::new(spawn(command, &args, SpawnOptions { cwd: Some(root.to_owned()), stdio, ..Default::default() })?)
        }
    };
    let seen = dedupe.then(HashSet::new);
    let run = Rc::new(RefCell::new(ListerRun { paths: Vec::new(), seen, pending: Vec::new(), stderr: String::new(), settled: false }));
    let done: Deferred<rt::Result<(Option<i64>, bool)>> = Deferred::new();
    let finish = {
        let (run, done) = (run.clone(), done.clone());
        Rc::new(move |result: rt::Result<(Option<i64>, bool)>| {
            if !std::mem::replace(&mut run.borrow_mut().settled, true) {
                done.resolve(result);
            }
        })
    };

    let on_abort = signal.on_abort({
        let (child, finish) = (child.clone(), finish.clone());
        move |_| {
            child.kill();
            finish(Ok((None, false)));
        }
    });
    child.stdout().on_data({
        // Weak: the child owns this listener.
        let (child, run, finish) = (Rc::downgrade(&child), run.clone(), finish.clone());
        move |chunk| {
            let full = {
                let mut state = run.borrow_mut();
                !state.settled && state.read(chunk)
            };
            if full {
                if let Some(child) = child.upgrade() {
                    child.kill();
                }
                finish(Ok((Some(0), true)));
            }
        }
    });
    child.stderr().on_text({
        let run = run.clone();
        move |chunk| {
            let stderr = &mut run.borrow_mut().stderr;
            if str16::len(stderr) < 8192 {
                stderr.push_str(chunk);
            }
        }
    });
    child.on_error({
        let finish = finish.clone();
        Box::new(move |error| finish(Err(error.clone())))
    });
    child.on_close(Box::new(move |code| finish(Ok((code, false)))));

    let result = done.promise().await;
    signal.off(on_abort);
    let (code, truncated) = result?;
    let mut run = run.borrow_mut();
    Ok(PathListerRun { paths: std::mem::take(&mut run.paths), truncated, code, stderr: std::mem::take(&mut run.stderr) })
}

/// `rg --files`: honors .gitignore/.ignore unless `include_ignored`, never follows symlinks. Exit 2 with some output means a
/// subtree was unreadable, and is kept. Any other failure is a plain error so the caller falls back.
pub async fn list_with_ripgrep(
    root: &str,
    include_ignored: bool,
    signal: &AbortSignal,
    spawn_in: Option<&SearchSpawn>,
) -> rt::Result<CandidatePaths> {
    let mut args = vec!["--files", "--null", "--hidden", "--no-config"];
    if include_ignored {
        args.push("--no-ignore");
    }
    args.extend(["-g", "!.git", "-g", "!node_modules", "."]);
    let PathListerRun { paths, truncated, code, stderr } = run_path_lister("rg", &args, root, signal, false, spawn_in).await?;
    match code {
        // Our own abort (callers check the signal again) or an outside kill.
        None if !signal.aborted() => Err(Error::new("ripgrep was terminated.")),
        None | Some(0 | 1) => Ok(CandidatePaths { paths, truncated }),
        Some(2) if !paths.is_empty() => Ok(CandidatePaths { paths, truncated }),
        Some(code) => {
            let stderr = str16::trim(&stderr);
            Err(Error::new(if stderr.is_empty() { format!("ripgrep exited with code {code}.") } else { stderr.to_owned() }))
        }
    }
}

/// Tracked plus untracked-but-not-ignored files under `root` (`git ls-files`). `None` when git is missing, `root` is not in a
/// work tree, or nothing is listed: the caller then walks.
pub async fn list_git_visible(root: &str, signal: &AbortSignal, spawn_in: Option<&SearchSpawn>) -> Option<CandidatePaths> {
    let args = ["ls-files", "-z", "--cached", "--others", "--exclude-standard"];
    let run = run_path_lister("git", &args, root, signal, true, spawn_in).await.ok()?;
    (run.code == Some(0) && !run.paths.is_empty()).then_some(CandidatePaths { paths: run.paths, truncated: run.truncated })
}

/// Breadth-first walk for hosts without rg (or git), stopping after the level that passes `max_files`.
async fn walk_candidates(root: &str, max_files: i64, check_abort: &CheckAbort) -> rt::Result<CandidatePaths> {
    let mut paths = Vec::new();
    let mut level = vec![root.to_owned()];
    while !level.is_empty() {
        let mut next = Vec::new();
        for batch in level.chunks(WALK_READDIR_CONCURRENCY) {
            check_abort()?;
            let listed = futures::future::try_join_all(batch.iter().map(|dir| async move {
                match fs::readdir_types(dir).await {
                    Err(error) if dir == root => Err(error),
                    // An unreadable directory: its subtree is skipped.
                    listed => Ok(listed.unwrap_or_default()),
                }
            }))
            .await?;
            for (dir, entries) in batch.iter().zip(listed) {
                for entry in entries {
                    // Never followed (parity with rg, sandbox, cycles).
                    if entry.is_symbolic_link() {
                        continue;
                    }
                    let abs = path::join(&[dir, &entry.name]);
                    if entry.is_directory() {
                        if !SKIP_DIRS.contains(&entry.name.as_str()) {
                            next.push(abs);
                        }
                        continue;
                    }
                    if !entry.is_file() {
                        continue;
                    }
                    paths.push(path::relative(root, &abs));
                    if paths.len() >= FILE_LIST_SCAN_CEILING {
                        return Ok(CandidatePaths { paths, truncated: true });
                    }
                }
            }
        }
        // Every file at this depth is in, so the shallowest-first selection is exact.
        if paths.len() as i64 > max_files {
            return Ok(CandidatePaths { paths, truncated: true });
        }
        level = next;
    }
    Ok(CandidatePaths { paths, truncated: false })
}

/// Keep every path when they fit. Otherwise keep `preferred` paths first, then fill the remaining room shallowest-first (byte
/// order within the boundary depth).
pub fn select_listing(paths: &[String], max_files: i64, preferred: Option<&HashSet<String>>) -> Vec<String> {
    let max_files = usize::try_from(max_files).unwrap_or(0);
    if paths.len() <= max_files {
        return paths.to_vec();
    }
    let (first, rest): (Vec<&String>, Vec<&String>) = paths.iter().partition(|path| preferred.is_some_and(|preferred| preferred.contains(*path)));
    let mut selected = Vec::with_capacity(max_files);
    append_shallowest(&mut selected, &first, max_files);
    let room = max_files - selected.len();
    append_shallowest(&mut selected, &rest, room);
    selected
}

/// Append up to `room` paths of `paths` to `out`, shallowest first.
fn append_shallowest(out: &mut Vec<String>, paths: &[&String], mut room: usize) {
    let mut by_depth: BTreeMap<usize, Vec<&String>> = BTreeMap::new();
    for path in paths {
        by_depth.entry(path.matches('/').count()).or_default().push(path);
    }
    for mut bucket in by_depth.into_values() {
        if room == 0 {
            return;
        }
        if bucket.len() > room {
            // Only the boundary depth needs a stable order to pick its members.
            sort::sort_by(&mut bucket, |a, b| compare_bytes(a, b));
            bucket.truncate(room);
        }
        room -= bucket.len();
        out.extend(bucket.into_iter().cloned());
    }
}

/// Checks that every directory between the root and a listed path is a real directory (lstat, so a symlinked one fails), which
/// keeps the path inside the root: git lists index entries, so a tracked directory that later became a symlink could lead
/// outside. (rg and the walker never descend through symlinks.) Verdicts are cached per directory.
struct ParentCheck {
    root: String,
    verdicts: RefCell<HashMap<String, Promise<bool>>>,
}
impl ParentCheck {
    fn new(root: &str) -> Self {
        Self { root: root.to_owned(), verdicts: RefCell::default() }
    }
    async fn check(&self, rel_posix: &str) -> bool {
        match rel_posix.rsplit_once('/') {
            Some((dir, _)) => self.directory_ok(dir).await,
            None => true,
        }
    }
    fn directory_ok(&self, dir: &str) -> Promise<bool> {
        if let Some(verdict) = self.verdicts.borrow().get(dir) {
            return verdict.clone();
        }
        let parent = dir.rsplit_once('/').map(|(parent, _)| self.directory_ok(parent));
        let abs = path::join(&[&self.root, dir]);
        let verdict = rt::spawn(async move {
            if let Some(parent) = parent {
                if !parent.await {
                    return false;
                }
            }
            fs::lstat(&abs).await.is_ok_and(|info| info.is_directory())
        });
        self.verdicts.borrow_mut().insert(dir.to_owned(), verdict.clone());
        verdict
    }
}

/// Size the selected paths, dropping any that are no longer regular files.
async fn stat_candidates(root: &str, paths: Vec<String>, parents: Option<&ParentCheck>, check_abort: &CheckAbort) -> rt::Result<Vec<FsProjectFile>> {
    let mut files = Vec::with_capacity(paths.len());
    for (i, path) in paths.into_iter().enumerate() {
        if i % FILE_STAT_BATCH == 0 {
            if i > 0 {
                rt::promise::tick().await;
            }
            check_abort()?;
        }
        if let Some(parents) = parents {
            if !parents.check(&path).await {
                continue;
            }
        }
        // `Err`: e.g. a parent replaced by a file mid-listing.
        if let Ok(Some(info)) = sync::lstat_opt(&path::join(&[root, &path])) {
            if info.is_file() {
                files.push(FsProjectFile { path, size: info.size });
            }
        }
    }
    Ok(files)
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

/// A match is a whole word when neither adjacent character is a word character. (`start` and `end` are bytes.)
fn is_word_boundary(line: &str, start: usize, end: usize) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| rt::re!(r"[\p{L}\p{M}\p{N}_]", "u").test(c.encode_utf8(&mut [0; 4])));
    !word(line[..start].chars().next_back()) && !word(line[end..].chars().next())
}

/// Turns ascending byte offsets of a line into UTF-16 ones, reading the line once.
struct Units<'l> {
    line: &'l str,
    byte: usize,
    unit: i64,
}
impl<'l> Units<'l> {
    fn new(line: &'l str) -> Self {
        Self { line, byte: 0, unit: 0 }
    }
    fn span(&mut self, start: usize, end: usize) -> MatchSpan {
        self.unit += str16::len(&self.line[self.byte..start]) as i64;
        self.byte = start;
        MatchSpan { start: self.unit, end: self.unit + str16::len(&self.line[start..end]) as i64 }
    }
}

struct CaseSensitive {
    query: String,
    whole_word: bool,
}
impl Matcher for CaseSensitive {
    fn find(&self, line: &str) -> Vec<MatchSpan> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let mut units = Units::new(line);
        let hits = line.match_indices(&self.query).map(|(start, hit)| (start, start + hit.len()));
        hits.filter(|(start, end)| !self.whole_word || is_word_boundary(line, *start, *end)).map(|(start, end)| units.span(start, end)).collect()
    }
}

/// Case-folded character by character, so folded lengths line up between the needle and the haystack.
fn fold_string(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}
/// A case-folded line and, for each byte of it, the original start and end of the character it came from. Lowercasing can change
/// length (İ → i̇), so a hit in the folded line is mapped back through these: its end is the END of the last matched character, so
/// a boundary inside an expansion snaps to the end of that character instead of collapsing to zero.
fn fold_line(line: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::with_capacity(line.len());
    let mut origins = Vec::with_capacity(line.len());
    for (start, c) in line.char_indices() {
        folded.extend(c.to_lowercase());
        origins.resize(folded.len(), (start, start + c.len_utf8()));
    }
    (folded, origins)
}
struct CaseInsensitive {
    /// Folded.
    needle: String,
    whole_word: bool,
}
impl Matcher for CaseInsensitive {
    fn find(&self, line: &str) -> Vec<MatchSpan> {
        if self.needle.is_empty() {
            return Vec::new();
        }
        let mut units = Units::new(line);
        let (folded, origins) = fold_line(line);
        let hits = folded.match_indices(&self.needle).filter_map(|(at, hit)| Some((origins.get(at)?.0, origins.get(at + hit.len() - 1)?.1)));
        hits.filter(|(start, end)| !self.whole_word || is_word_boundary(line, *start, *end)).map(|(start, end)| units.span(start, end)).collect()
    }
}

/// The literal matcher of the node engine. Regex mode is served only by ripgrep's non-backtracking engine.
pub fn create_matcher(query: &str, case_sensitive: bool, whole_word: bool) -> Rc<dyn Matcher> {
    if case_sensitive {
        return Rc::new(CaseSensitive { query: query.to_owned(), whole_word });
    }
    Rc::new(CaseInsensitive { needle: fold_string(query), whole_word })
}

/// The matches of one file's text, at most 20 (then `truncated`); `None` without a match.
pub fn search_text_file(content: &str, path: &str, size: i64, matcher: &dyn Matcher) -> Option<FsSearchFileResult> {
    let mut matches = Vec::new();
    let result = |matches, truncated| FsSearchFileResult { path: path.to_owned(), size, matches, truncated };
    // Up to the per-file cap only: the global budget is applied at commit time, so a file's match count never depends on how many
    // sibling scans happened to finish first.
    for (index, line) in content.split('\n').enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        for span in matcher.find(line) {
            if matches.len() >= SEARCH_MATCHES_PER_FILE_LIMIT {
                return Some(result(matches, true));
            }
            matches.push(line_match(index as i64 + 1, line, span));
        }
    }
    (!matches.is_empty()).then(|| result(matches, false))
}

/// A match as shown: `column` and `match_length` index the full line (for editor jumps), `start` and `end` its `text`, which is a
/// window of a long line.
fn line_match(line: i64, text: &str, MatchSpan { start, end }: MatchSpan) -> FsSearchMatch {
    let (length, match_length) = (str16::len(text) as i64, end - start);
    if length <= SEARCH_LINE_TEXT_LIMIT {
        return FsSearchMatch { line, text: text.to_owned(), start, end, column: start, match_length };
    }
    let window_start = (start - 80).min(length - SEARCH_LINE_TEXT_LIMIT).max(0);
    let adjusted_start = (start - window_start).max(0);
    FsSearchMatch {
        line,
        text: str16::slice(text, window_start, window_start + SEARCH_LINE_TEXT_LIMIT).into_owned(),
        start: adjusted_start,
        end: SEARCH_LINE_TEXT_LIMIT.min(adjusted_start + match_length),
        column: start,
        match_length,
    }
}

/// A number, or a string read by `parseInt`, held between `min` and `max`; `fallback` for anything else.
pub fn clamp_int(value: Option<&Value>, min: i64, max: i64, fallback: i64) -> i64 {
    let parsed = match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => num::parse_int(text, 10),
        _ => f64::NAN,
    };
    if !parsed.is_finite() {
        return fallback;
    }
    (parsed as i64).clamp(min, max)
}

#[cfg(test)]
#[path = "search_test.rs"]
mod search_test;
