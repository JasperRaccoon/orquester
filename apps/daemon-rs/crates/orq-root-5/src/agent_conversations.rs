//! Port of apps/daemon/src/agent-conversations.ts
//!
//! Past Claude, Codex and Grok conversations, scoped to one project. Each CLI keeps its own history in its own home dir and format, so
//! there is one lister per agent and a common [`AgentConversationSummary`] out. Everything here reads OTHER tools' private files: every
//! lister is best-effort, so a missing dir, a half-written JSON line or a permission error can only shrink the result, never fail the
//! request.
use indexmap::IndexSet;
use futures::StreamExt;
use orq_api_5::api_pkg::{AgentConversationHome, AgentConversationSummary};
use rt::fs::{self, Dirent, ReadStreamOptions};
use rt::json::{Map, Value};
use rt::path::{basename, join};
use rt::stream::ReadableIterator;
use rt::{Result, date, env, str16};
use std::future::Future;

/// Max chars (code points) of any title or preview we hand back.
const MAX_TITLE: usize = 80;
/// Lines of a claude transcript scanned for a title before giving up.
const CLAUDE_TITLE_LINES: usize = 40;
/// Transcripts opened per agent, newest first. Bounds a long-lived host.
const CLAUDE_MAX_FILES: usize = 500;
/// Longest transcript dir name the claude CLI writes verbatim; a longer one is cut to this and suffixed "-<hash of the path>".
const CLAUDE_DIR_NAME_MAX: usize = 200;
/// Codex organizes transcripts by DATE, not project, so listing one project means opening every file's first line: bounded to the most
/// recent N files (newest date dirs first).
const CODEX_MAX_FILES: usize = 500;
/// Lines of a matched codex transcript scanned for the first human message.
const CODEX_TITLE_LINES: usize = 400;
/// Session dirs read per grok project dir, newest first.
const GROK_MAX_SESSIONS: usize = 500;
/// Files opened at once while scanning transcripts.
const READ_CONCURRENCY: usize = 16;

/// [`list_agent_conversations`]'s options.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentConversationOptions {
    /// `<appdir>/daemon`: where the MANAGED agent homes are, scanned as well as the daemon's own HOME.
    pub daemon_dir: String,
    /// The managed account ids the daemon has registered. Only their homes are scanned: a home left behind by a deleted account
    /// (a CLI still running under it re-creates the path) is not an account, and a resume offered under it would name an id the
    /// daemon cannot launch.
    pub account_ids: IndexSet<String>,
}

/// Every agent's conversations for `project_path` (an absolute path), newest first. Listers run concurrently; a failing one contributes
/// nothing.
pub async fn list_agent_conversations(project_path: &str, opts: AgentConversationOptions) -> Vec<AgentConversationSummary> {
    let roots = agent_home_roots(&opts.daemon_dir, &opts.account_ids).await;
    let (claude, codex, grok) =
        futures::join!(list_claude(project_path, &roots.claude), list_codex(project_path, &roots.codex), list_grok(project_path, &roots.grok));
    let mut rows: Vec<AgentConversationSummary> = [claude, codex, grok].into_iter().flat_map(|listed| listed.unwrap_or_default()).collect();
    rt::sort::sort_by(&mut rows, |a, b| str16::compare(&b.updated_at, &a.updated_at));
    dedupe(rows)
}

/// The same conversation id can surface under two roots (a managed home seeded from the system one, an account home re-imported under a
/// new id). Keep the first occurrence: the list is already newest-first.
fn dedupe(mut rows: Vec<AgentConversationSummary>) -> Vec<AgentConversationSummary> {
    let mut seen = IndexSet::new();
    rows.retain(|row| seen.insert((row.agent_ref_id.clone(), row.id.clone())));
    rows
}

// --- home roots ---

/// One history home, plus who owns it. Every row a lister emits is stamped with its root's attribution: the same conversation id means
/// nothing outside the home that holds the transcript, so a client offering "resume" has to relaunch under that home (a managed account or
/// the daemon's own).
struct AgentHomeRoot {
    dir: String,
    home: AgentConversationHome,
    /// Managed agent-account id: "account" homes only.
    account_id: Option<String>,
}
impl AgentHomeRoot {
    /// A row of this home; the caller fills in the rest.
    fn attributed(&self, agent_ref_id: &str) -> AgentConversationSummary {
        AgentConversationSummary {
            agent_ref_id: agent_ref_id.into(),
            home: Some(self.home),
            account_id: self.account_id.clone().filter(|id| !id.is_empty()),
            ..Default::default()
        }
    }
}

struct AgentHomeRoots {
    claude: Vec<AgentHomeRoot>,
    codex: Vec<AgentHomeRoot>,
    grok: Vec<AgentHomeRoot>,
}

/// Every home dir an agent family may have written history into.
///
/// Scanning only the daemon's own HOME would hide most of it: a session launched under a MANAGED ACCOUNT runs with a relocated home
/// (`CLAUDE_CONFIG_DIR`/`CODEX_HOME`/`GROK_HOME` → `<daemon_dir>/agent-accounts/<family>/<id>/home`), the same set the agent hooks are
/// installed into. Best-effort throughout: an unreadable dir simply contributes no roots.
async fn agent_home_roots(daemon_dir: &str, account_ids: &IndexSet<String>) -> AgentHomeRoots {
    let (claude, codex, grok) = futures::join!(
        family_roots("CLAUDE_CONFIG_DIR", "claude", daemon_dir, account_ids),
        family_roots("CODEX_HOME", "codex", daemon_dir, account_ids),
        family_roots("GROK_HOME", "grok", daemon_dir, account_ids)
    );
    AgentHomeRoots { claude, codex, grok }
}

async fn family_roots(home_variable: &str, family: &str, daemon_dir: &str, account_ids: &IndexSet<String>) -> Vec<AgentHomeRoot> {
    let system = env::truthy(home_variable).unwrap_or_else(|| join(&[&rt::os::homedir(), &format!(".{family}")]));
    let mut roots = vec![AgentHomeRoot { dir: system, home: AgentConversationHome::System, account_id: None }];
    let family_dir = join(&[daemon_dir, "agent-accounts", family]);
    for id in subdir_names(&family_dir).await {
        if account_ids.contains(&id) {
            let dir = join(&[&family_dir, &id, "home"]);
            roots.push(AgentHomeRoot { dir, home: AgentConversationHome::Account, account_id: Some(id) });
        }
    }
    roots
}

// --- claude: <home>/projects/<slug>/<session-uuid>.jsonl ---

/// One `.jsonl` transcript per session, in a directory the CLI names after the project's absolute path ([`claude_project_dirs`]).
/// `updated_at` is the file's mtime: the format has no last-activity field.
async fn list_claude(project_path: &str, roots: &[AgentHomeRoot]) -> Result<Vec<AgentConversationSummary>> {
    let mut candidates = Vec::new();
    for root in roots {
        for path in claude_project_dirs(&join(&[&root.dir, "projects"]), project_path).await {
            candidates.push(RootedPath { path, root });
        }
    }
    let mut files = Vec::new();
    for dir in distinct_dirs(candidates).await {
        for entry in entries_of(&dir.path).await {
            if is_transcript(&entry) {
                files.push(RootedPath { path: join(&[&dir.path, &entry.name]), root: dir.root });
            }
        }
    }
    // Newest first, then capped: a years-old home can hold thousands of transcripts and each one costs an open + a 40-line parse.
    let newest = newest_first(files, CLAUDE_MAX_FILES).await;
    let rows = map_bounded(&newest, |file| async move {
        // Per file, not per directory: one unreadable transcript must not cost the whole listing.
        let Some(found) = claude_title(&file.path).await.ok().flatten() else { return Ok(None) };
        Ok(Some(AgentConversationSummary {
            id: basename(&file.path).strip_suffix(".jsonl").unwrap_or_default().into(),
            title: found.title,
            updated_at: iso_stamp([Some(Stamp::Ms(file.mtime_ms)), found.created_at.as_deref().map(Stamp::Text)])?,
            ..file.root.attributed("claude")
        }))
    });
    defined(rows.await)
}

/// The CLI's own name for a project's transcript dir (the Agent SDK's `sanitizePath`): every UTF-16 unit outside [A-Za-z0-9] becomes "-".
/// A space, a dot or an accent is a dash too: `…/VAS SAAS` is `…-VAS-SAAS`.
fn claude_dir_name(path: &str) -> String {
    let mut name = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_alphanumeric() { name.push(c) } else { name.push_str(&"--"[..c.len_utf16()]) }
    }
    name
}

/// The dirs under `projects_dir` that may hold `project_path`'s transcripts, found the way the SDK finds them. A name within
/// CLAUDE_DIR_NAME_MAX is exact. A longer one ends in a hash the Bun-compiled CLI computes differently from the Node SDK, so it is matched
/// on its prefix instead, and, since two long paths can share that prefix, kept only when one of its transcripts started here.
async fn claude_project_dirs(projects_dir: &str, project_path: &str) -> Vec<String> {
    let name = claude_dir_name(project_path);
    if name.len() <= CLAUDE_DIR_NAME_MAX {
        return vec![join(&[projects_dir, &name])];
    }
    let prefix = format!("{}-", &name[..CLAUDE_DIR_NAME_MAX]);
    let named = subdir_names(projects_dir).await.into_iter().filter(|entry| entry.starts_with(&prefix));
    let dirs: Vec<String> = named.map(|entry| join(&[projects_dir, &entry])).collect();
    let owned = map_bounded(&dirs, |dir| claude_dir_started_in(dir, &name)).await;
    dirs.into_iter().zip(owned).filter_map(|(dir, owned)| owned.then_some(dir)).collect()
}

/// Whether any transcript in `dir` started in a path the CLI also names `name`. A box may record the path below its own prefix (`C:\orq`,
/// macOS `/private`), so the end of the name decides.
async fn claude_dir_started_in(dir: &str, name: &str) -> bool {
    for entry in entries_of(dir).await {
        if !is_transcript(&entry) {
            continue;
        }
        let cwd = claude_transcript_cwd(&join(&[dir, &entry.name])).await.ok().flatten();
        if cwd.is_some_and(|cwd| claude_dir_name(&cwd).ends_with(name)) {
            return true;
        }
    }
    false
}

/// The first `cwd` within a transcript's title-scan head: where its session started.
async fn claude_transcript_cwd(path: &str) -> Result<Option<String>> {
    let mut lines = FileLines::open(path);
    let mut scanned = 0;
    while let Some(line) = lines.next().await {
        let line = line?;
        scanned += 1;
        if scanned > CLAUDE_TITLE_LINES {
            break;
        }
        if let Some(cwd) = parse_json(&line).as_ref().and_then(|value| as_string(value.get("cwd"))) {
            return Ok(Some(cwd.into()));
        }
    }
    Ok(None)
}

struct ClaudeTitle {
    title: String,
    created_at: Option<String>,
}

/// Scans the first 40 lines rather than stopping at the first `type:"user"`: Claude Code wraps slash-command output in a
/// `<local-command-caveat>` message ahead of the real first prompt, and its own auto-generated `slug` (a much nicer title) doesn't always
/// land on the first line either. `slug` wins wherever it is found. `None` when the file has no user line at all: an empty transcript is
/// not worth offering as a resume target.
async fn claude_title(path: &str) -> Result<Option<ClaudeTitle>> {
    let mut saw_user = false;
    let mut created_at: Option<String> = None;
    let mut clean: Option<String> = None;
    let mut scanned = 0;
    let mut lines = FileLines::open(path);
    while let Some(line) = lines.next().await {
        let line = line?;
        scanned += 1;
        if scanned > CLAUDE_TITLE_LINES {
            break;
        }
        let Some(value) = parse_json(&line).filter(|value| is_str(value.get("type"), "user")) else { continue };
        saw_user = true;
        // Earliest timestamp wins, but an untimestamped first user line must not latch a permanent "no timestamp": keep looking.
        if created_at.is_none() {
            created_at = as_string(value.get("timestamp")).map(str::to_owned);
        }
        if let Some(slug) = as_string(value.get("slug")) {
            return Ok(Some(ClaudeTitle { title: summarize(&slug.replace('-', " ")), created_at }));
        }
        if clean.is_some() {
            continue;
        }
        let Some(text) = claude_message_text(value.get("message")) else { continue };
        // An injected wrapper (`<local-command-caveat>`, `<system-reminder>`, a pasted attachment) or a giant paste is not what the human
        // typed.
        if text.is_empty() || text.starts_with('<') || str16::len(text) > 4000 {
            continue;
        }
        clean = Some(summarize(text));
    }
    if !saw_user {
        return Ok(None);
    }
    Ok(Some(ClaudeTitle { title: clean.unwrap_or_else(|| "Untitled session".into()), created_at }))
}

fn claude_message_text(message: Option<&Value>) -> Option<&str> {
    match message?.as_object()?.get("content")? {
        Value::String(content) => Some(content),
        Value::Array(content) => content.iter().find_map(|block| as_string(block.as_object()?.get("text"))),
        _ => None,
    }
}

// --- codex: <home>/sessions/YYYY/MM/DD/rollout-*.jsonl ---

/// Organized by date, not by project, so the only way to scope to a project is to read each file's first line (always the `session_meta`
/// record, which carries `payload.cwd`). Bounded by CODEX_MAX_FILES, newest dates first.
async fn list_codex(project_path: &str, roots: &[AgentHomeRoot]) -> Result<Vec<AgentConversationSummary>> {
    let mut files = Vec::new();
    for dir in distinct_dirs(roots.iter().map(|root| RootedPath { path: join(&[&root.dir, "sessions"]), root }).collect()).await {
        for path in codex_transcripts(&dir.path).await {
            files.push((basename(&path), RootedPath { path, root: dir.root }));
        }
    }
    // A transcript's filename starts with its ISO start time, so sorting by basename merges the per-root walks chronologically without a
    // stat() each.
    rt::sort::sort_by(&mut files, |(a, _), (b, _)| str16::compare(b, a));
    files.truncate(CODEX_MAX_FILES);
    let rows = map_bounded(&files, |(_, file)| async move { Ok(codex_conversation(file, project_path).await.ok().flatten()) });
    defined(rows.await)
}

/// Transcript paths under YYYY/MM/DD, newest first, capped.
async fn codex_transcripts(root: &str) -> Vec<String> {
    let mut out = Vec::new();
    for year in subdirs_desc(root).await {
        for month in subdirs_desc(&join(&[root, &year])).await {
            for day in subdirs_desc(&join(&[root, &year, &month])).await {
                let dir = join(&[root, &year, &month, &day]);
                // Newest first WITHIN the day as well, so a cap that lands mid-day keeps the newest transcripts rather than readdir's
                // arbitrary order.
                let mut names: Vec<String> = entries_of(&dir).await.into_iter().filter(is_transcript).map(|entry| entry.name).collect();
                rt::sort::sort(&mut names);
                for name in names.iter().rev() {
                    out.push(join(&[&dir, name]));
                    if out.len() >= CODEX_MAX_FILES {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// The given history dirs with symlink aliases collapsed (first spelling wins), and unreadable ones dropped. A managed account home seeds
/// itself by SYMLINKING `projects`/`sessions` back at the daemon's own agent home, so without this the same transcripts get scanned once
/// per account, spending the per-agent cap on duplicates and pushing real history out of the list. The surviving spelling also decides the
/// rows' attribution, and the system home is listed first: transcripts an account home merely symlinks to are reported (correctly) as
/// resumable under the system home.
async fn distinct_dirs(dirs: Vec<RootedPath<'_>>) -> Vec<RootedPath<'_>> {
    let mut seen = IndexSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        if let Ok(real) = fs::realpath(&dir.path).await
            && seen.insert(real)
        {
            out.push(dir);
        }
    }
    out
}

async fn subdirs_desc(dir: &str) -> Vec<String> {
    let mut names = subdir_names(dir).await;
    rt::sort::sort(&mut names);
    names.reverse();
    names
}

async fn subdir_names(dir: &str) -> Vec<String> {
    entries_of(dir).await.into_iter().filter(Dirent::is_directory).map(|entry| entry.name).collect()
}

/// What an unreadable dir has: nothing.
async fn entries_of(dir: &str) -> Vec<Dirent> {
    fs::readdir_types(dir).await.unwrap_or_default()
}

fn is_transcript(entry: &Dirent) -> bool {
    !entry.is_directory() && entry.name.ends_with(".jsonl")
}

async fn codex_conversation(file: &RootedPath<'_>, project_path: &str) -> Result<Option<AgentConversationSummary>> {
    let mut title = None;
    let mut id = None;
    let mut scanned = 0;
    let mut lines = FileLines::open(&file.path);
    while let Some(line) = lines.next().await {
        let line = line?;
        scanned += 1;
        let value = parse_json(&line);
        if scanned == 1 {
            // First line or nothing: a transcript whose head isn't session_meta for this project can be abandoned without reading the rest
            // of the file.
            let value = value.filter(|value| is_str(value.get("type"), "session_meta"));
            let payload = value.as_ref().and_then(|value| value.get("payload")?.as_object());
            let Some(payload) = payload.filter(|payload| is_str(payload.get("cwd"), project_path)) else { return Ok(None) };
            id = as_string(payload.get("session_id")).or_else(|| as_string(payload.get("id"))).map(str::to_owned);
            if id.is_none() {
                return Ok(None);
            }
            continue;
        }
        if scanned > CODEX_TITLE_LINES {
            break;
        }
        let Some(value) = value.filter(|value| is_str(value.get("type"), "response_item")) else { continue };
        let Some(item) = value.get("payload").and_then(Value::as_object).filter(|item| is_str(item.get("role"), "user")) else { continue };
        let Some(text) = codex_input_text(item.get("content")) else { continue };
        // Codex prepends injected context (AGENTS.md, skills, the plugin banner) as ordinary user turns; size plus a leading `#`/`<`
        // separates those from what the human actually typed. A heuristic, not exact.
        if str16::len(text) > 2000 || text.starts_with(['#', '<']) {
            continue;
        }
        title = Some(summarize(text));
        break;
    }
    drop(lines);
    let Some(id) = id else { return Ok(None) };
    Ok(Some(AgentConversationSummary {
        id,
        title: title.unwrap_or_else(|| "Untitled session".into()),
        updated_at: iso_stamp([Some(Stamp::Ms(mtime_ms(&file.path).await))])?,
        ..file.root.attributed("codex")
    }))
}

fn codex_input_text(content: Option<&Value>) -> Option<&str> {
    content?.as_array()?.iter().find_map(|block| {
        let record = block.as_object().filter(|record| is_str(record.get("type"), "input_text"))?;
        as_string(record.get("text"))
    })
}

// --- grok: <home>/sessions/<encoded project path>/<session-uuid>/summary.json ---

/// The richest metadata of any agent here (its own generated title, a summary blurb and a real last-activity timestamp), so this is a
/// near-direct field mapping. The directory name is the project's absolute path put through encodeURIComponent.
async fn list_grok(project_path: &str, roots: &[AgentHomeRoot]) -> Result<Vec<AgentConversationSummary>> {
    let encoded = rt::uri::encode_uri_component(project_path);
    let mut dirs = Vec::new();
    for dir in distinct_dirs(roots.iter().map(|root| RootedPath { path: join(&[&root.dir, "sessions", &encoded]), root }).collect()).await {
        for name in subdir_names(&dir.path).await {
            dirs.push(RootedPath { path: join(&[&dir.path, &name]), root: dir.root });
        }
    }
    let newest = newest_first(dirs, GROK_MAX_SESSIONS).await;
    let rows = map_bounded(&newest, |entry| async move {
        let raw = fs::read_file_to_string(&join(&[&entry.path, "summary.json"])).await.ok();
        let Some(value) = raw.as_deref().and_then(parse_json) else { return Ok(None) };
        let id = value.get("info").and_then(|info| as_string(info.as_object()?.get("id")));
        let blurb = as_string(value.get("session_summary"));
        let title = summarize(as_string(value.get("generated_title")).or(blurb).unwrap_or("Untitled session"));
        // Grok often stores the same string in both fields; a preview that just repeats the title is noise.
        let preview = blurb.map(summarize).filter(|preview| !preview.is_empty() && *preview != title);
        let stamps = [as_string(value.get("last_active_at")).map(Stamp::Text), as_string(value.get("updated_at")).map(Stamp::Text), Some(Stamp::Ms(entry.mtime_ms))];
        Ok(Some(AgentConversationSummary {
            id: id.map_or_else(|| basename(&entry.path), str::to_owned),
            title,
            preview,
            updated_at: iso_stamp(stamps)?,
            ..entry.root.attributed("grok")
        }))
    });
    defined(rows.await)
}

// --- shared helpers ---

/// A JSONL file's lines, read lazily: dropping it stops the read, which is the point, as most transcripts are only inspected for their first
/// line. Only `\n` ends one: JSON text may hold U+2028 and U+2029, where `rt::readline` breaks too.
struct FileLines {
    chunks: ReadableIterator,
    /// What is read and not yet given out, from `at` on.
    buffer: Vec<u8>,
    at: usize,
}
impl FileLines {
    fn open(path: &str) -> Self {
        Self { chunks: fs::create_read_stream(path, ReadStreamOptions::default()).iter(), buffer: Vec::new(), at: 0 }
    }
    async fn next(&mut self) -> Option<Result<String>> {
        let mut searched = self.at;
        loop {
            if let Some(end) = self.buffer[searched..].iter().position(|&byte| byte == b'\n') {
                let line = String::from_utf8_lossy(&self.buffer[self.at..searched + end]).into_owned();
                self.at = searched + end + 1;
                return Some(Ok(line));
            }
            self.buffer.drain(..std::mem::take(&mut self.at));
            searched = self.buffer.len();
            match self.chunks.next().await {
                Some(Ok(chunk)) => self.buffer.extend_from_slice(&chunk),
                Some(Err(error)) => return Some(Err(error)),
                None if self.buffer.is_empty() => return None,
                None => return Some(Ok(String::from_utf8_lossy(&std::mem::take(&mut self.buffer)).into_owned())),
            }
        }
    }
}

/// Runs `run` over `items` with at most READ_CONCURRENCY in flight, preserving order.
async fn map_bounded<'a, T, R, F: Future<Output = R>>(items: &'a [T], run: impl Fn(&'a T) -> F) -> Vec<R> {
    futures::stream::iter(items.iter().map(run)).buffered(READ_CONCURRENCY).collect().await
}

/// The rows there are; one that failed fails its whole listing.
fn defined(rows: Vec<Result<Option<AgentConversationSummary>>>) -> Result<Vec<AgentConversationSummary>> {
    rows.into_iter().filter_map(Result::transpose).collect()
}

/// A path plus the home root it was discovered under (carries attribution).
struct RootedPath<'r> {
    path: String,
    root: &'r AgentHomeRoot,
}

struct DatedPath<'r> {
    path: String,
    root: &'r AgentHomeRoot,
    /// 0 when the path could not be stat()ed: sorts last.
    mtime_ms: f64,
}

/// Paths newest-first and capped, so a huge history dir stays bounded.
async fn newest_first(paths: Vec<RootedPath<'_>>, cap: usize) -> Vec<DatedPath<'_>> {
    let times = map_bounded(&paths, |entry| mtime_ms(&entry.path)).await;
    let mut dated: Vec<_> = paths.into_iter().zip(times).map(|(RootedPath { path, root }, mtime_ms)| DatedPath { path, root, mtime_ms }).collect();
    rt::sort::sort_by_num(&mut dated, |a, b| b.mtime_ms - a.mtime_ms);
    dated.truncate(cap);
    dated
}

fn parse_json(line: &str) -> Option<Map<String, Value>> {
    if str16::trim(line).is_empty() {
        return None;
    }
    match rt::json::parse(line) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

fn as_string(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|text| !text.is_empty())
}

fn is_str(value: Option<&Value>, text: &str) -> bool {
    value.and_then(Value::as_str) == Some(text)
}

/// Collapse whitespace to single spaces and clip to MAX_TITLE chars.
fn summarize(text: &str) -> String {
    let collapsed = str16::one_line(text);
    match collapsed.char_indices().nth(MAX_TITLE) {
        Some((end, _)) => format!("{}…", str16::trim_end(&collapsed[..end])),
        None => collapsed,
    }
}

#[derive(Clone, Copy)]
enum Stamp<'a> {
    Ms(f64),
    Text(&'a str),
}

/// One canonical millisecond-precision UTC stamp per row, from the first parsable candidate. Agents disagree on precision (grok writes
/// NANOSECOND ISO stamps, claude millisecond ones) and mixed-precision ISO text does not compare correctly as a string, so without this
/// the cross-agent sort is lexicographic rather than chronological. Nothing parsable: "" (sorts last).
fn iso_stamp<'a>(candidates: impl IntoIterator<Item = Option<Stamp<'a>>>) -> Result<String> {
    for candidate in candidates.into_iter().flatten() {
        let ms = match candidate {
            Stamp::Ms(ms) => ms,
            Stamp::Text(text) => date::parse(text),
        };
        if ms.is_finite() && ms > 0.0 {
            return date::Date::new(ms).to_iso_string();
        }
    }
    Ok(String::new())
}

/// A file's mtime in epoch ms, or 0 when it cannot be read.
async fn mtime_ms(path: &str) -> f64 {
    fs::stat(path).await.map_or(0.0, |info| info.mtime_ms())
}

#[cfg(test)]
#[path = "agent_conversations_test.rs"]
mod agent_conversations_test;
