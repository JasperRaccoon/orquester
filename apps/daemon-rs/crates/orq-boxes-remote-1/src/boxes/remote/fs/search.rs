//! Port of apps/daemon/src/boxes/remote/fs/search.ts
//!
//! Quick-open listing and content search for a box project (`/api/fs/files`, `/api/fs/search`), run IN the box: the same
//! `rg --files` / `git ls-files` listers and the same ripgrep argument building and `--json` parsing as the host (`search.rs`),
//! spawned through the box link. Cancellation kills the box process (the request's signal, composed with the 10 s backstop).
//!
//! What differs from the host is only how the daemon learns about files it did not get from rg: sizes and the "no symlinked parent"
//! check come from one `fs.readdir` per directory (a box answers a directory's entries with their kinds and sizes in one round
//! trip), never one `lstat` per file.
//!
//! Without rg in the box: listing falls back to `git ls-files`, then a breadth-first walk over `fs.readdir`. Literal search falls
//! back to the node engine over box reads, its files pre-filtered by `git grep -l` where git can answer (so only files that contain
//! the text are read over the link), else a walk. Regex search needs rg, as on the host. `git grep -i` folds ASCII case only, so a
//! case-insensitive query with non-ASCII letters skips the pre-filter.
use super::exec::{box_search_spawn, box_tools};
use super::paths::host_join;
use super::project_fs::{BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsDirEntry, ProjectFsEntryKind, ProjectFsStatOptions};
use async_trait::async_trait;
use futures::StreamExt;
use futures::future::join_all;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{FsFilesResponse, FsProjectFile, FsSearchFileResult, FsSearchResponse, FsSearchTool};
use orq_root_2::search::{
    CandidatePaths, CheckAbort, FILE_LIST_LIMIT, FILE_LIST_SCAN_CEILING, FsSearchError, FsSearchField, ListProjectFilesOptions, Matcher, NodeFileEntries,
    NodeFileEntry, NodeSearchOpts, NodeSearchSource, RipgrepOpts, SEARCH_FILE_SIZE_LIMIT, SEARCH_MATCH_DEFAULT_LIMIT, SEARCH_MATCH_MAX_LIMIT,
    SEARCH_QUERY_LIMIT, SKIP_DIRS, SearchDeadline, SearchProjectFilesOptions, SearchSpawn, WALK_READDIR_CONCURRENCY, clamp_int, compare_bytes,
    create_matcher, list_git_visible, list_with_ripgrep, parse_globs, run_path_lister, run_ripgrep, search_deadline, search_text_file, search_with_node,
    select_listing,
};
use rt::abort::AbortSignal;
use rt::intl::locale_compare;
use rt::sort::sort_by;
use rt::stream::{Yielder, generator};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, str16};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

// Directory listings, one request per directory

/// A directory's entries by name.
type Listing = Rc<IndexMap<String, ProjectFsDirEntry>>;

/// Directory entries under one root, fetched at most once per directory and at most [`WALK_READDIR_CONCURRENCY`] at a time. A
/// directory that cannot be read answers `None` (its subtree is skipped, like the host walker does).
struct DirListings {
    fs: BoxProjectFs,
    root: String,
    listings: RefCell<HashMap<String, Promise<Result<Option<Listing>>>>>,
    active: Cell<usize>,
    waiting: RefCell<VecDeque<Deferred<()>>>,
}
impl DirListings {
    fn new(fs: &BoxProjectFs, root: &str) -> Rc<Self> {
        Rc::new(Self { fs: fs.clone(), root: root.to_owned(), listings: RefCell::default(), active: Cell::new(0), waiting: RefCell::default() })
    }

    /// Entries of `rel_dir` ("" = the root) by name; the root's own failure is an `Err`.
    fn get(self: &Rc<Self>, rel_dir: &str) -> Promise<Result<Option<Listing>>> {
        if let Some(listing) = self.listings.borrow().get(rel_dir) {
            return listing.clone();
        }
        let (this, dir) = (self.clone(), rel_dir.to_owned());
        let listing = rt::spawn(async move { this.fetch(&dir).await });
        self.listings.borrow_mut().insert(rel_dir.to_owned(), listing.clone());
        listing
    }

    async fn fetch(&self, rel_dir: &str) -> Result<Option<Listing>> {
        self.acquire().await;
        let segments: Vec<&str> = if rel_dir.is_empty() { Vec::new() } else { rel_dir.split('/').collect() };
        let entries = self.fs.readdir(&host_join(&self.root, &segments)).await;
        self.release();
        match entries {
            Ok(entries) => Ok(Some(Rc::new(entries.into_iter().map(|entry| (entry.name.clone(), entry)).collect()))),
            Err(error) if rel_dir.is_empty() => Err(error),
            Err(_) => Ok(None),
        }
    }

    async fn acquire(&self) {
        if self.active.get() < WALK_READDIR_CONCURRENCY {
            self.active.set(self.active.get() + 1);
            return;
        }
        let turn = Deferred::new();
        self.waiting.borrow_mut().push_back(turn.clone());
        turn.promise().await;
    }

    fn release(&self) {
        let next = self.waiting.borrow_mut().pop_front();
        match next {
            Some(turn) => _ = turn.resolve(()),
            None => self.active.set(self.active.get() - 1),
        }
    }

    /// The entry for `rel_posix`, when every directory from the root down to its parent is a real directory (no symlink, which
    /// could lead outside the root); `None` when either is not so.
    async fn entry(self: &Rc<Self>, rel_posix: &str) -> Result<Option<ProjectFsDirEntry>> {
        let (dir, name) = rel_posix.rsplit_once('/').unwrap_or(("", rel_posix));
        let mut rel_dir = String::new();
        for segment in dir.split('/').filter(|_| rel_posix.contains('/')) {
            let listing = self.get(&rel_dir).await?;
            if listing.and_then(|listing| listing.get(segment).map(|child| child.kind)) != Some(ProjectFsEntryKind::Dir) {
                return Ok(None);
            }
            rel_dir = join_rel(&rel_dir, segment);
        }
        let listing = self.get(&rel_dir).await?;
        Ok(listing.and_then(|listing| listing.get(name).cloned()))
    }
}

/// `name` below `rel_dir` ("" = the root).
fn join_rel(rel_dir: &str, name: &str) -> String {
    if rel_dir.is_empty() { name.to_owned() } else { format!("{rel_dir}/{name}") }
}

/// Size the selected paths, dropping any that are not regular files reachable without symlinks.
async fn size_listed(dirs: &Rc<DirListings>, paths: Vec<String>, check_abort: &CheckAbort) -> Result<Vec<FsProjectFile>> {
    const BATCH: usize = 512;
    let mut files = Vec::new();
    for batch in paths.chunks(BATCH) {
        check_abort()?;
        let entries = join_all(batch.iter().map(|path| dirs.entry(path))).await;
        for (path, entry) in batch.iter().zip(entries) {
            if let Ok(Some(entry)) = entry
                && entry.kind == ProjectFsEntryKind::File
            {
                files.push(FsProjectFile { path: path.clone(), size: entry.size });
            }
        }
    }
    Ok(files)
}

/// Breadth-first walk (no rg, no git in the box), stopping after the level that passes `max_files`.
async fn walk_candidates(dirs: &Rc<DirListings>, max_files: i64, check_abort: &CheckAbort) -> Result<CandidatePaths> {
    let mut paths = Vec::new();
    let mut level = vec![String::new()];
    while !level.is_empty() {
        check_abort()?;
        let mut next = Vec::new();
        let reading: Vec<_> = level.iter().map(|rel_dir| dirs.get(rel_dir)).collect();
        let listings = rt::promise::all(reading).await?;
        for (rel_dir, listing) in level.iter().zip(listings) {
            let Some(listing) = listing else { continue };
            for entry in listing.values() {
                let rel = join_rel(rel_dir, &entry.name);
                if entry.kind == ProjectFsEntryKind::Dir {
                    if !SKIP_DIRS.contains(&entry.name.as_str()) {
                        next.push(rel);
                    }
                    continue;
                }
                if entry.kind != ProjectFsEntryKind::File {
                    continue; // symlinks are never followed (parity with rg)
                }
                paths.push(rel);
                if paths.len() >= FILE_LIST_SCAN_CEILING {
                    return Ok(CandidatePaths { paths, truncated: true });
                }
            }
        }
        if paths.len() as i64 > max_files {
            return Ok(CandidatePaths { paths, truncated: true });
        }
        level = next;
    }
    Ok(CandidatePaths { paths, truncated: false })
}

/// `if (signal.aborted) throw makeAbortError()`.
fn abort_check(deadline: &SearchDeadline) -> CheckAbort {
    let SearchDeadline { signal, make_abort_error } = deadline.clone();
    Rc::new(move || if signal.aborted() { Err(make_abort_error().into()) } else { Ok(()) })
}

// Quick-open listing

/// `list_project_files` for a box project; `root` is the contained host path of the listed directory.
pub async fn list_box_project_files(fs: &BoxProjectFs, root: &str, options: ListProjectFilesOptions) -> Result<FsFilesResponse> {
    let include_ignored = options.include_ignored;
    let deadline = search_deadline(options.signal.as_ref());
    let check_abort = abort_check(&deadline);
    let signal = deadline.signal;
    check_abort()?;
    let tools = box_tools(fs).await?;
    check_abort()?;

    match fs.stat(root, ProjectFsStatOptions::default()).await? {
        None => return Err(Error::new(format!("ENOENT: no such file or directory, stat '{root}'")).with_code("ENOENT")),
        Some(info) if info.kind != ProjectFsEntryKind::Dir => return Err(FsSearchError::new(400, "FS_ERROR", "Not a directory.", None).into()),
        Some(_) => {}
    }
    let max_files = clamp_int(options.max_files.as_ref(), 1, FILE_LIST_LIMIT, FILE_LIST_LIMIT);
    let spawn = box_search_spawn(fs);
    let dirs = DirListings::new(fs, root);

    let mut candidates: Option<CandidatePaths> = None;
    let mut preferred: Option<CandidatePaths> = None;
    if tools.rg {
        let list = |include_ignored| {
            let (root, signal, spawn) = (root.to_owned(), signal.clone(), spawn.clone());
            rt::spawn(async move { list_with_ripgrep(&root, include_ignored, &signal, Some(&spawn)).await })
        };
        let all = list(include_ignored);
        let visible = include_ignored.then(|| list(false));
        match all.await {
            Ok(listed) => {
                candidates = Some(listed);
                if let Some(visible) = visible {
                    preferred = visible.await.ok();
                }
            }
            Err(error) if error.is::<FsSearchError>() => return Err(error),
            Err(_) => {}
        }
    }
    check_abort()?;
    let mut candidates = match candidates {
        Some(candidates) => candidates,
        None => {
            preferred = if tools.git { list_git_visible(root, &signal, Some(&spawn)).await } else { None };
            check_abort()?;
            match &preferred {
                Some(preferred) if !include_ignored => preferred.clone(),
                _ => walk_candidates(&dirs, max_files, &check_abort).await?,
            }
        }
    };

    let mut preferred_set: Option<HashSet<String>> = None;
    if let Some(preferred) = preferred.filter(|_| include_ignored) {
        preferred_set = Some(preferred.paths.iter().cloned().collect());
        if candidates.truncated {
            let gathered: HashSet<&String> = candidates.paths.iter().collect();
            let missing: Vec<String> = preferred.paths.iter().filter(|path| !gathered.contains(path)).cloned().collect();
            candidates.paths.extend(missing);
        }
    }
    let selected = select_listing(&candidates.paths, max_files, preferred_set.as_ref());
    let mut files = size_listed(&dirs, selected, &check_abort).await?;
    check_abort()?;
    sort_by(&mut files, |a, b| locale_compare(&a.path, &b.path));
    Ok(FsFilesResponse { root: root.to_owned(), files, truncated: candidates.truncated || candidates.paths.len() as i64 > max_files })
}

// Content search

/// The options of [`search_box_project_files`]: the host engine's.
pub type BoxSearchOptions = SearchProjectFilesOptions;

/// `search_project_files` for a box project; `root` is the contained host path of the searched directory.
pub async fn search_box_project_files(fs: &BoxProjectFs, root: &str, options: BoxSearchOptions) -> Result<FsSearchResponse> {
    if options.query.is_empty() {
        return Err(FsSearchError::new(400, "INVALID_REQUEST", "q required.", Some(FsSearchField::Query)).into());
    }
    if str16::len(&options.query) > SEARCH_QUERY_LIMIT {
        let message = format!("q must be {SEARCH_QUERY_LIMIT} characters or fewer.");
        return Err(FsSearchError::new(400, "INVALID_REQUEST", message, Some(FsSearchField::Query)).into());
    }
    if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Err(FsSearchError::new(499, "REQUEST_ABORTED", "Request aborted.", None).into());
    }

    let max_results = clamp_int(options.max_results.as_ref(), 1, SEARCH_MATCH_MAX_LIMIT, SEARCH_MATCH_DEFAULT_LIMIT);
    let globs = parse_globs(options.include.as_deref(), options.exclude.as_deref())?;
    let include_ignored = options.include_ignored;
    let deadline = search_deadline(options.signal.as_ref());
    let throw_if_aborted = abort_check(&deadline);
    let SearchDeadline { signal, make_abort_error } = deadline;
    let tools = box_tools(fs).await?;
    throw_if_aborted()?;
    let spawn = box_search_spawn(fs);
    let dirs = DirListings::new(fs, root);

    if tools.rg {
        let opts = RipgrepOpts {
            query: options.query.clone(),
            case_sensitive: options.case_sensitive,
            whole_word: options.whole_word,
            regex: options.regex,
            max_results,
            globs: globs.clone(),
            include_ignored,
            signal: signal.clone(),
            make_abort_error: make_abort_error.clone(),
        };
        match search_with_box_ripgrep(root, &spawn, &dirs, &opts, &throw_if_aborted).await {
            // As on the host: a spawn failure falls through to the node engine; rg's own errors surface.
            Err(error) if !error.is::<FsSearchError>() => {}
            answer => return answer,
        }
    }

    if options.regex {
        return Err(FsSearchError::new(
            400,
            "REGEX_UNSUPPORTED",
            "Regex search requires ripgrep (rg) installed in the project's box. Turn off regex mode or install rg there.",
            Some(FsSearchField::Query),
        )
        .into());
    }

    let source = BoxNodeSource {
        fs: fs.clone(),
        root: root.to_owned(),
        dirs,
        spawn,
        signal: signal.clone(),
        git: tools.git && !include_ignored,
        query: options.query.clone(),
        case_sensitive: options.case_sensitive,
    };
    search_with_node(
        root,
        NodeSearchOpts {
            matcher: create_matcher(&options.query, options.case_sensitive, options.whole_word),
            max_results,
            globs,
            include_ignored,
            signal,
            make_abort_error,
            source: Some(Rc::new(source)),
        },
    )
    .await
}

async fn search_with_box_ripgrep(
    root: &str,
    spawn: &SearchSpawn,
    dirs: &Rc<DirListings>,
    opts: &RipgrepOpts,
    throw_if_aborted: &CheckAbort,
) -> Result<FsSearchResponse> {
    // Same rule as the host engine: an include glob while ignored files are hidden needs the visible-file set (or matches the
    // includes in Node when that set is unavailable).
    let mut visible: Option<HashSet<String>> = None;
    let mut includes_in_node = false;
    if !opts.include_ignored && opts.globs.as_ref().is_some_and(|globs| !globs.include.is_empty()) {
        let listing = list_with_ripgrep(root, false, &opts.signal, Some(spawn)).await.ok();
        throw_if_aborted()?;
        match listing.filter(|listing| !listing.truncated) {
            Some(listing) => visible = Some(listing.paths.into_iter().collect()),
            None => includes_in_node = true,
        }
    }
    let mut collected = run_ripgrep(root, opts, visible, includes_in_node, Some(spawn)).await?;
    throw_if_aborted()?;
    // rg reports no sizes: the directory listings give them (0 behind a symlinked folder, as the host's sandbox guard does).
    let entries = join_all(collected.files.iter().map(|file| dirs.entry(&file.path))).await;
    for (file, entry) in collected.files.iter_mut().zip(entries) {
        file.size = entry.ok().flatten().filter(|entry| entry.kind == ProjectFsEntryKind::File).map_or(0, |entry| entry.size);
    }
    throw_if_aborted()?;
    sort_by(&mut collected.files, |a, b| locale_compare(&a.path, &b.path));
    Ok(FsSearchResponse { files: collected.files, total_matches: collected.total_matches, limit_hit: collected.limit_hit, tool: FsSearchTool::Rg })
}

/// The node engine's files in a box: `git grep -l` candidates (byte path order) when git can answer and ignored files are hidden,
/// else a depth-first walk over the directory listings (siblings in byte order, like the host walker).
struct BoxNodeSource {
    fs: BoxProjectFs,
    root: String,
    dirs: Rc<DirListings>,
    spawn: SearchSpawn,
    signal: AbortSignal,
    /// Pre-filter with `git grep`.
    git: bool,
    query: String,
    case_sensitive: bool,
}
#[async_trait(?Send)]
impl NodeSearchSource for BoxNodeSource {
    async fn entries(&self, check_abort: CheckAbort) -> Result<NodeFileEntries> {
        if self.git && (self.case_sensitive || self.query.is_ascii()) {
            let mut args = vec!["grep", "-l", "-z", "-I", "--untracked", "--no-color", "-F"];
            if !self.case_sensitive {
                args.push("-i");
            }
            args.extend(["-e", &self.query, "--", "."]);
            let run = run_path_lister("git", &args, &self.root, &self.signal, true, Some(&self.spawn)).await.ok();
            check_abort()?;
            // 0 = files listed, 1 = no file contains the text; anything else (not a work tree) walks.
            if let Some(run) = run.filter(|run| matches!(run.code, Some(0 | 1))) {
                let (root, dirs) = (self.root.clone(), self.dirs.clone());
                let entries = generator(move |out| listed_entries(out, root, dirs, run.paths, check_abort)).boxed_local();
                return Ok(NodeFileEntries { entries, partial: run.truncated });
            }
        }
        let (root, dirs) = (Rc::from(self.root.as_str()), self.dirs.clone());
        let entries = generator(move |out| walk_entries(out, root, dirs, String::new(), check_abort)).boxed_local();
        Ok(NodeFileEntries { entries, partial: false })
    }
    async fn scan(&self, entry: &NodeFileEntry, matcher: &dyn Matcher, check_abort: &CheckAbort) -> Result<Option<FsSearchFileResult>> {
        if entry.size == 0 {
            return Ok(None);
        }
        check_abort()?;
        let options = ProjectFsBoundedReadOptions { offset: None, length: entry.size.min(SEARCH_FILE_SIZE_LIMIT), signal: Some(self.signal.clone()) };
        let bytes = self.fs.read(&entry.safe_path, options).await?;
        if bytes[..bytes.len().min(8192)].contains(&0) {
            return Ok(None);
        }
        Ok(search_text_file(&rt::stream::text(&bytes), &entry.rel_posix, entry.size, matcher))
    }
}

fn file_entry(root: &str, rel_posix: String, size: i64) -> NodeFileEntry {
    let safe_path = host_join(root, &rel_posix.split('/').collect::<Vec<_>>());
    NodeFileEntry { rel_posix, safe_path, size }
}

async fn listed_entries(out: Yielder<NodeFileEntry>, root: String, dirs: Rc<DirListings>, mut paths: Vec<String>, check_abort: CheckAbort) -> Result<()> {
    sort_by(&mut paths, |a, b| compare_bytes(a, b));
    for rel_posix in paths {
        check_abort()?;
        if let Ok(Some(entry)) = dirs.entry(&rel_posix).await
            && entry.kind == ProjectFsEntryKind::File
        {
            out.put(file_entry(&root, rel_posix, entry.size)).await;
        }
    }
    Ok(())
}

fn walk_entries(
    out: Yielder<NodeFileEntry>,
    root: Rc<str>,
    dirs: Rc<DirListings>,
    rel_dir: String,
    check_abort: CheckAbort,
) -> LocalBoxFuture<'static, Result<()>> {
    Box::pin(async move {
        check_abort()?;
        let Ok(Some(listing)) = dirs.get(&rel_dir).await else { return Ok(()) };
        let mut entries: Vec<&ProjectFsDirEntry> = listing.values().collect();
        sort_by(&mut entries, |a, b| compare_bytes(&a.name, &b.name));
        for entry in entries {
            check_abort()?;
            let rel = join_rel(&rel_dir, &entry.name);
            if entry.kind == ProjectFsEntryKind::Dir {
                if !SKIP_DIRS.contains(&entry.name.as_str()) {
                    walk_entries(out.clone(), root.clone(), dirs.clone(), rel, check_abort.clone()).await?;
                }
                continue;
            }
            if entry.kind == ProjectFsEntryKind::File {
                out.put(file_entry(&root, rel, entry.size)).await;
            }
        }
        Ok(())
    })
}
