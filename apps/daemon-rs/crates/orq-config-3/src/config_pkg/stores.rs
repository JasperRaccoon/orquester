//! Port of packages/config/src/index.ts: `browsers.json`, `desktops.json`, `todos.json`, `composer-drafts.json`,
//! `recent-projects.json`, `saved-prompts.json` and `push.json`.
use orq_config_1::config_pkg::records::{iso_datetime, read_record_store, read_records, with_canonical_repo_keys};
use indexmap::IndexMap;
use rt::json::{self, Value};
use rt::{Error, num, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use zod::{Schema, Val, z};

type Map = json::Map<String, Value>;

// browsers.json

string_enum! {
    /// `BrowserRecord["viewportMode"]`.
    #[derive(Default)]
    pub enum BrowserViewportMode {
        #[default]
        Desktop = "desktop",
        Mobile = "mobile",
    }
}

zod::schema! {
    pub static BROWSER_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("projectPath", z::string()),
        ("url", z::string()),
        ("title", z::string().default("")),
        ("viewportMode", z::enum_(["desktop", "mobile"]).default("desktop")),
        ("order", z::number()),
        ("createdAt", z::string()),
    ])
    .passthrough();
}

/// One persisted browser tab. The Chromium PROCESS does not survive a daemon restart, only the tab record does; the first
/// subscribe after boot relaunches and re-navigates.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserRecord {
    pub id: String,
    pub project_path: String,
    pub url: String,
    pub title: String,
    pub viewport_mode: BrowserViewportMode,
    pub order: f64,
    pub created_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `browsers.json`: the tabs, plus what this build cannot use, kept verbatim so every rewrite puts it back.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct BrowsersFile {
    /// Always 1.
    pub version: i64,
    pub browsers: Vec<BrowserRecord>,
    /// The `browsers` entries that fail the record schema or repeat an earlier id, exactly as found, in file order.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `browsers`, exactly as found.
    pub extra: Map,
}

/// Entry-wise tolerant, like [`parse_saved_prompts_config`]: only the OUTER shape is an error, and the daemon then moves the file aside.
pub fn parse_browsers_file(raw: &Value) -> rt::Result<BrowsersFile> {
    let mut ids = HashSet::new();
    let (browsers, rejected, extra) =
        read_record_store(raw, "browsers", "browsers", &BROWSER_RECORD_SCHEMA, |record: &BrowserRecord| ids.insert(record.id.clone()))?;
    Ok(BrowsersFile { version: 1, browsers, rejected, extra })
}

// desktops.json

// Desktop display size bounds (Xvnc geometry).
pub const DESKTOP_MIN_WIDTH: i64 = 320;
pub const DESKTOP_MAX_WIDTH: i64 = 7680;
pub const DESKTOP_MIN_HEIGHT: i64 = 240;
pub const DESKTOP_MAX_HEIGHT: i64 = 4320;
pub const DESKTOP_DEFAULT_SIZE: DesktopSize = DesktopSize { width: 1280, height: 800 };
pub const DESKTOP_DEFAULT_RENDER_THREADS: i64 = 4;
/// Exited apps kept per desktop.
pub const DESKTOP_MAX_EXITED_APPS: usize = 20;
/// Recent launches kept per project.
pub const DESKTOP_MAX_RECENT_LAUNCHES: usize = 20;

/// A desktop's display size, within the bounds above once read.
#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSize {
    #[serde(with = "rt::serde_ext::int")]
    pub width: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub height: i64,
}

fn clamp_int(value: f64, min: i64, max: i64) -> i64 {
    num::min(max as f64, num::max(min as f64, num::round(value))) as i64
}

string_enum! {
    /// `DesktopAppRecord["status"]`: a hint for boot reconciliation only.
    #[derive(Default)]
    pub enum DesktopAppStatus {
        Starting = "starting",
        Running = "running",
        #[default]
        Exited = "exited",
    }
}

/// Entry-wise tolerant apps: one entry this build cannot read must not wipe the list; it is kept verbatim in `rejectedApps`
/// and written back by `serialize_desktops_file`.
fn split_desktop_apps(record: Val) -> Map {
    let mut record = record.as_object().cloned().unwrap_or_default();
    let mut rejected = record.get("rejectedApps").and_then(Value::as_array).cloned().unwrap_or_default();
    let (apps, unread) = read_records::<Value>(record.get("apps"), &DESKTOP_APP_RECORD_SCHEMA, |_| true);
    rejected.extend(unread);
    record.insert("apps".into(), apps.into());
    record.insert("rejectedApps".into(), rejected.into());
    record
}

zod::schema! {
    pub static DESKTOP_SIZE_SCHEMA = z::object([("width", z::number()), ("height", z::number())]).transform(|size| {
        json!({
            "width": clamp_int(size["width"].as_f64().unwrap_or(f64::NAN), DESKTOP_MIN_WIDTH, DESKTOP_MAX_WIDTH),
            "height": clamp_int(size["height"].as_f64().unwrap_or(f64::NAN), DESKTOP_MIN_HEIGHT, DESKTOP_MAX_HEIGHT),
        })
    });

    pub static DESKTOP_APP_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("desktopId", z::string().min(1)),
        ("command", z::string()),
        ("cwd", z::string()),
        ("env", z::record_of(z::string()).default(json!({}))),
        ("status", z::enum_(["starting", "running", "exited"]).catch("exited")),
        ("exitCode", z::number().int().nullable().default(Value::Null)),
        ("pgid", z::number().int().nullable().default(Value::Null)),
        ("startedAt", z::string()),
        ("exitedAt", z::string().nullable().default(Value::Null)),
    ])
    .passthrough();

    pub static DESKTOP_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("projectPath", z::string().min(1)),
        ("projectRealPath", z::string().nullable().default(Value::Null)),
        ("title", z::string().default("Desktop")),
        ("order", z::number().default(0)),
        ("createdAt", z::string()),
        ("display", z::number().int().nullable().default(Value::Null)),
        ("size", DESKTOP_SIZE_SCHEMA.default(json!({ "width": DESKTOP_DEFAULT_SIZE.width, "height": DESKTOP_DEFAULT_SIZE.height }))),
        ("renderThreads", z::number().int().min(1).default(DESKTOP_DEFAULT_RENDER_THREADS)),
        ("socketDir", z::string().nullable().default(Value::Null)),
        ("audio", z::boolean().optional()),
        ("video", z::unknown().optional()),
        (
            "box",
            z::object([("id", z::string().min(1)), ("dir", z::string().min(1))]).passthrough().nullable().default(Value::Null),
        ),
        ("apps", z::array(z::unknown()).catch(json!([])).default(json!([]))),
    ])
    .passthrough()
    .transform(split_desktop_apps);

    pub static RECENT_LAUNCH_SCHEMA = z::object([
        ("command", z::string()),
        ("cwd", z::string()),
        ("env", z::record_of(z::string()).default(json!({}))),
        ("lastUsedAt", z::string()),
    ])
    .passthrough();
}

/// One app launched into a desktop. `status` and `pgid` are hints for boot reconciliation only: the live state comes from tmux
/// and the exit files.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopAppRecord {
    pub id: String,
    pub desktop_id: String,
    /// Shell command line, run as `sh -c 'exec <command>'`.
    pub command: String,
    pub cwd: String,
    /// User-entered variables only (not the desktop wiring).
    pub env: IndexMap<String, String>,
    pub status: DesktopAppStatus,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub exit_code: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub pgid: Option<i64>,
    pub started_at: String,
    pub exited_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `DesktopRecord["box"]`: the Linux box a desktop runs in, with the desktop's directory there.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopBoxRecord {
    pub id: String,
    pub dir: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One desktop (the output of `DESKTOP_RECORD_SCHEMA`; `serialize_desktops_file` writes it back).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct DesktopRecord {
    pub id: String,
    /// The project path as the client spells it (the UI's project key, like sessions and browsers).
    pub project_path: String,
    /// Its realpath inside the fs root: cascades and recent launches match on this.
    pub project_real_path: Option<String>,
    pub title: String,
    pub order: f64,
    pub created_at: String,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    pub display: Option<i64>,
    pub size: DesktopSize,
    #[serde(with = "rt::serde_ext::int")]
    pub render_threads: i64,
    /// Set only when sockets live in the short tmp fallback dir (path length).
    pub socket_dir: Option<String>,
    /// The host was started with PulseAudio (decided at create time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<bool>,
    /// The video backend: `rfb` or `voxl`. Kept as written; read it with `desktop_record_video`.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub video: Option<Value>,
    /// Where the desktop runs when it is not this machine. A malformed value rejects the record (kept verbatim) rather than
    /// reading it as a host desktop.
    pub r#box: Option<DesktopBoxRecord>,
    pub apps: Vec<DesktopAppRecord>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// The `apps` entries this build cannot read, as found; written back among `apps`.
    #[serde(default)]
    pub rejected_apps: Vec<Value>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(DesktopRecord: [
    "id", "projectPath", "projectRealPath", "title", "order", "createdAt", "display", "size", "renderThreads", "socketDir", "audio", "video",
    "box", "apps",
]);

/// One entry of a project's recent launches.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentLaunchRecord {
    pub command: String,
    pub cwd: String,
    pub env: IndexMap<String, String>,
    pub last_used_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

string_enum! {
    /// A desktop's video backend.
    pub enum DesktopRecordVideo {
        Rfb = "rfb",
        Voxl = "voxl",
    }
}

/// A record's video backend: `Voxl` only when it says so, else `Rfb` (absent, unknown, malformed).
pub fn desktop_record_video(record: &DesktopRecord) -> DesktopRecordVideo {
    if record.video.as_ref().and_then(Value::as_str) == Some("voxl") { DesktopRecordVideo::Voxl } else { DesktopRecordVideo::Rfb }
}

/// A read `desktops.json`, plus everything this build cannot use kept VERBATIM so every rewrite puts it back unchanged. Not
/// serialised as is: `serialize_desktops_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopsFile {
    /// Always 1.
    pub version: i64,
    pub desktops: Vec<DesktopRecord>,
    /// projectPath → launches, newest first.
    pub recent: IndexMap<String, Vec<RecentLaunchRecord>>,
    /// projectPath → launch entries this build cannot read, kept verbatim and written back.
    pub recent_rejected: Option<IndexMap<String, Vec<Value>>>,
    /// `desktops` entries that failed the schema or duplicated an id, as found.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version`, `desktops` and `recent`, as found.
    pub extra: Map,
}

/// No desktops.
pub fn create_default_desktops_file() -> DesktopsFile {
    DesktopsFile { version: 1, desktops: vec![], recent: IndexMap::new(), recent_rejected: Some(IndexMap::new()), rejected: vec![], extra: Map::new() }
}

/// Entry-wise tolerant. The OUTER shape is still an error (a `version` other than 1 included): the daemon reads one as "not
/// mine to rewrite" and quarantines the file instead of writing an empty list over it.
pub fn parse_desktops_file(raw: &Value) -> rt::Result<DesktopsFile> {
    let mut ids = HashSet::new();
    let (desktops, rejected, mut extra) =
        read_record_store(raw, "desktops", "desktops", &DESKTOP_RECORD_SCHEMA, |record: &DesktopRecord| ids.insert(record.id.clone()))?;
    let launch_lists = json::delete(&mut extra, "recent");
    // `recent` is a convenience list: one that is not an object at all is dropped, but unreadable entries in it are kept.
    let mut recent = IndexMap::new();
    let mut recent_rejected: IndexMap<String, Vec<Value>> = IndexMap::new();
    for (project_path, list) in launch_lists.as_ref().and_then(Value::as_object).into_iter().flatten() {
        if !list.is_array() {
            recent_rejected.insert(project_path.clone(), vec![list.clone()]);
            continue;
        }
        let (mut launches, rejected) = read_records::<RecentLaunchRecord>(Some(list), &RECENT_LAUNCH_SCHEMA, |_| true);
        if !rejected.is_empty() {
            recent_rejected.insert(project_path.clone(), rejected);
        }
        if !launches.is_empty() {
            launches.truncate(DESKTOP_MAX_RECENT_LAUNCHES);
            recent.insert(project_path.clone(), launches);
        }
    }
    Ok(DesktopsFile { version: 1, desktops, recent, recent_rejected: Some(recent_rejected), rejected, extra })
}

/// The on-disk JSON for a `DesktopsFile`: live records first, then rejected ones.
pub fn serialize_desktops_file(file: &DesktopsFile) -> Map {
    let mut recent: IndexMap<&String, Vec<Value>> =
        file.recent.iter().map(|(project_path, launches)| (project_path, launches.iter().map(json::to_value).collect())).collect();
    for (project_path, entries) in file.recent_rejected.iter().flatten() {
        recent.entry(project_path).or_default().extend(entries.iter().cloned());
    }
    let live = file.desktops.iter().map(|desktop| {
        let mut record = json::to_value(desktop);
        if let Some(fields) = record.as_object_mut() {
            json::delete(fields, "rejectedApps");
            let apps = desktop.apps.iter().map(json::to_value).chain(desktop.rejected_apps.iter().cloned());
            fields.insert("apps".into(), apps.collect::<Vec<_>>().into());
        }
        record
    });
    let mut document = file.extra.clone();
    document.insert("version".into(), 1.into());
    document.insert("desktops".into(), live.chain(file.rejected.iter().cloned()).collect::<Vec<_>>().into());
    document.insert("recent".into(), json::to_value(&recent));
    document
}

// todos.json: one record per list; the checklist body is GitHub task-list markdown.

string_enum! {
    /// What a list belongs to: a workspace (`ref_key` = its name) or a project (`ref_key` = its path).
    pub enum TodoScope {
        Workspace = "workspace",
        Project = "project",
    }
}

zod::schema! {
    pub static TODO_SCOPE_SCHEMA = z::enum_(["workspace", "project"]);

    pub static TODO_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("name", z::string()),
        ("scope", TODO_SCOPE_SCHEMA.clone()),
        ("refKey", z::string().min(1)),
        ("body", z::string().default("")),
        ("createdAt", z::string()),
        ("updatedAt", z::string()),
    ])
    .passthrough();
}

/// One to-do list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoRecord {
    pub id: String,
    pub name: String,
    pub scope: TodoScope,
    pub ref_key: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `todos.json`: the lists, plus what this build cannot use, kept verbatim so every rewrite puts it back.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TodosFile {
    /// Always 1.
    pub version: i64,
    pub todos: Vec<TodoRecord>,
    /// The `todos` entries that fail the record schema or repeat an earlier id, exactly as found, in file order.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `todos`, exactly as found.
    pub extra: Map,
}

/// Entry-wise tolerant, like [`parse_saved_prompts_config`]: only the OUTER shape is an error, and the daemon then moves the file aside.
pub fn parse_todos_config(raw: &Value) -> rt::Result<TodosFile> {
    let mut ids = HashSet::new();
    let (todos, rejected, extra) =
        read_record_store(raw, "todos", "todos", &TODO_RECORD_SCHEMA, |record: &TodoRecord| ids.insert(record.id.clone()))?;
    Ok(TodosFile { version: 1, todos, rejected, extra })
}

// composer-drafts.json: what each chat's composer holds unsent, one record per chat.

zod::schema! {
    pub static COMPOSER_DRAFT_RECORD_SCHEMA = z::object([
        ("sessionId", z::string().min(1)),
        ("revision", z::number().int().positive()),
        ("text", z::string()),
        ("attachments", z::array(z::object([("type", z::string()), ("id", z::string()), ("name", z::string())]).passthrough()).default(json!([]))),
        ("quotes", z::array(z::object([("id", z::string()), ("text", z::string())]).passthrough()).default(json!([]))),
        ("updatedAt", z::string()),
        ("clientId", z::string().default("")),
    ])
    .passthrough();
}

/// A passage quoted from the agent's replies.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct ComposerDraftQuote {
    pub id: String,
    pub text: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One chat's draft.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredComposerDraft {
    pub session_id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub revision: i64,
    pub text: String,
    /// Each at least `{ type, id, name }`, as written.
    pub attachments: Vec<Value>,
    pub quotes: Vec<ComposerDraftQuote>,
    pub updated_at: String,
    pub client_id: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `composer-drafts.json`: the drafts, plus what this build cannot use, kept verbatim so every rewrite puts it back.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ComposerDraftsFile {
    /// Always 1.
    pub version: i64,
    pub drafts: Vec<StoredComposerDraft>,
    pub rejected: Vec<Value>,
    pub extra: Map,
}

/// Entry-wise tolerant, like [`parse_todos_config`].
pub fn parse_composer_drafts_file(raw: &Value) -> rt::Result<ComposerDraftsFile> {
    let mut ids = HashSet::new();
    let (drafts, rejected, extra) = read_record_store(raw, "composer-drafts", "drafts", &COMPOSER_DRAFT_RECORD_SCHEMA, |record: &StoredComposerDraft| {
        ids.insert(record.session_id.clone())
    })?;
    Ok(ComposerDraftsFile { version: 1, drafts, rejected, extra })
}

// recent-projects.json: the daemon-owned "recently interacted with" list. The filesystem stays the source of truth for which
// projects exist; a stale entry is dropped when the list is read.

zod::schema! {
    pub static RECENT_PROJECT_SCHEMA = z::object([
        ("name", z::string().min(1)),
        ("workspace", z::string().min(1)),
        ("path", z::string().min(1)),
        ("lastInteractedAt", iso_datetime()),
        ("interactionCount", z::number().int().nonnegative().default(1)),
    ]);
}

/// One recently used project.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct RecentProject {
    /// Owning workspace directory name.
    pub workspace: String,
    /// Project directory name.
    pub name: String,
    /// Absolute project path: the identity of the entry.
    pub path: String,
    /// ISO-8601 instant; a malformed stamp drops just this entry.
    pub last_interacted_at: String,
    #[serde(with = "rt::serde_ext::int")]
    pub interaction_count: i64,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(RecentProject: ["workspace", "name", "path", "lastInteractedAt", "interactionCount"]);

/// `recent-projects.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentProjectsConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub projects: Vec<RecentProject>,
}

/// Newest first, capped: the list only ever grows by re-marking a project.
pub const MAX_RECENT_PROJECTS: usize = 30;

zod::schema! {
    static RECENT_PROJECTS_OUTER_SCHEMA =
        z::object([("version", z::literal(1).default(1)), ("projects", z::array(z::unknown()).default(json!([])))]);
}

/// Entry-wise tolerant: an entry that does not read is dropped alone. The OUTER shape is an error, so the daemon moves the file aside
/// instead of writing over it.
pub fn parse_recent_projects_config(raw: &Value) -> rt::Result<RecentProjectsConfig> {
    let outer = RECENT_PROJECTS_OUTER_SCHEMA.parse(raw)?;
    let entries = outer["projects"].as_array().into_iter().flatten();
    Ok(RecentProjectsConfig { version: 1, projects: entries.filter_map(|entry| RECENT_PROJECT_SCHEMA.safe_parse_as(entry).ok()).collect() })
}

// saved-prompts.json: the right rail's prompt library (`SavedPrompt` in @orquester/api), global and per project. The file's
// mere EXISTENCE is the "starter prompts were seeded" marker.
//
// Any change to an existing field's TYPE or MEANING must bump the file `version`: an older build then quarantines the file
// instead of serving a record under the old meaning.

zod::schema! {
    /// Open on purpose (`kind` any string, unknown fields passed through) so a newer build's value survives this build's
    /// rewrite.
    pub static SAVED_PROMPT_CREATED_BY_SCHEMA = z::object([
        ("kind", z::string().min(1)),
        ("threadId", z::string().optional()),
        ("agent", z::string().optional()),
        ("title", z::string().optional()),
    ])
    .passthrough();

    /// Checks SHAPE, never the editor's limits: a read that re-applied them would hide a prompt a build with other limits
    /// stored.
    pub static SAVED_PROMPT_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("title", z::string()),
        ("description", z::string().default("")),
        ("body", z::string()),
        ("tags", z::array(z::string()).default(json!([]))),
        ("projectPath", z::string().min(1).nullable().default(Value::Null)),
        ("repoKey", z::string().min(1).nullable().optional()),
        ("pinned", z::boolean().default(false)),
        ("createdAt", iso_datetime()),
        ("updatedAt", iso_datetime()),
        ("lastUsedAt", iso_datetime().nullable().default(Value::Null)),
        ("useCount", z::number().int().nonnegative().default(0)),
        // A `null` reads, and is rewritten, as absent.
        ("createdBy", z::preprocess(Val::non_null, SAVED_PROMPT_CREATED_BY_SCHEMA.optional())),
    ])
    .passthrough();
}

/// `SavedPrompt.createdBy` in `@orquester/api`. A kind other than `agent` reads as the user's (fail closed: an agent's edit of
/// it needs approval).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPromptCreatedByRecord {
    pub kind: String,
    /// The chat whose agent created it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// That chat's agent (`AgentAdapterId`), for the "by <agent>" badge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// That chat's title when it created the prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One stored prompt.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SavedPromptRecord {
    pub id: String,
    pub title: String,
    pub description: String,
    pub body: String,
    pub tags: Vec<String>,
    /// `None` = global; else the project directory's path as the client spells it.
    pub project_path: Option<String>,
    /// Repository scope added without replacing the original project path.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub repo_key: Option<Option<String>>,
    pub pinned: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_used_at: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    pub use_count: i64,
    /// Who created the prompt; absent: the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<SavedPromptCreatedByRecord>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(SavedPromptRecord: [
    "id", "title", "description", "body", "tags", "projectPath", "repoKey", "pinned", "createdAt", "updatedAt", "lastUsedAt", "useCount",
    "createdBy",
]);

/// A read `saved-prompts.json`: the library, plus everything in the file this build cannot use, kept VERBATIM so every rewrite
/// puts it back unchanged.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SavedPromptsFile {
    /// Always 1.
    pub version: i64,
    pub prompts: Vec<SavedPromptRecord>,
    /// The `prompts` entries not in `prompts`, exactly as found, in file order: each one that fails the record schema, and each
    /// record whose id an earlier one already has.
    pub rejected: Vec<Value>,
    /// Every top-level key but `version` and `prompts`, exactly as found.
    pub extra: Map,
}

/// Entry-wise tolerant: a record that fails its schema is set aside in `rejected`. The OUTER shape is still an error, a
/// `version` other than 1 included: the daemon then moves the file aside rather than writing an empty library over it.
pub fn parse_saved_prompts_config(raw: &Value) -> rt::Result<SavedPromptsFile> {
    let raw = with_canonical_repo_keys(raw, "prompts", &["id"]);
    let mut ids = HashSet::new();
    let (prompts, rejected, extra) =
        read_record_store(&raw, "saved prompts", "prompts", &SAVED_PROMPT_RECORD_SCHEMA, |record: &SavedPromptRecord| ids.insert(record.id.clone()))?;
    Ok(SavedPromptsFile { version: 1, prompts, rejected, extra })
}

// push.json: Web Push state for the PWA. Written 0600: `vapid.privateKey` is secret and is NEVER returned by any API.

zod::schema! {
    static PUSH_SUBSCRIPTION_RECORD_SCHEMA = z::object([
        ("endpoint", z::string()),
        ("keys", z::object([("p256dh", z::string()), ("auth", z::string())])),
        ("createdAt", z::string()),
        ("userAgent", z::string().optional()),
    ]);
    pub static PUSH_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1)),
        ("vapid", z::object([("publicKey", z::string()), ("privateKey", z::string()), ("subject", z::string())]).nullable()),
        ("subscriptions", z::array(PUSH_SUBSCRIPTION_RECORD_SCHEMA.clone())),
    ]);
    static PUSH_CONFIG_OUTER_SCHEMA = PUSH_CONFIG_SCHEMA.clone().extend([("subscriptions", z::array(z::unknown()))]);
}

/// `PushConfig["vapid"]`: the daemon's VAPID keypair.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushVapidKeys {
    pub public_key: String,
    pub private_key: String,
    pub subject: String,
}
/// `PushSubscriptionRecord["keys"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSubscriptionKeys {
    pub p256dh: String,
    pub auth: String,
}
/// One browser subscribed to attention pushes.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushSubscriptionRecord {
    pub endpoint: String,
    pub keys: PushSubscriptionKeys,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
}
/// `push.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// Generated on first need.
    pub vapid: Option<PushVapidKeys>,
    pub subscriptions: Vec<PushSubscriptionRecord>,
}

/// No keys, no subscriptions.
pub fn create_default_push_config() -> PushConfig {
    PushConfig { version: 1, vapid: None, subscriptions: vec![] }
}

/// Entry-wise tolerant: a subscription that does not read is dropped alone. The OUTER shape is still an error.
pub fn parse_push_config(raw: &Value) -> rt::Result<PushConfig> {
    let mut outer = PUSH_CONFIG_OUTER_SCHEMA.parse(raw)?;
    if let Some(entries) = outer["subscriptions"].as_array_mut() {
        entries.retain(|entry| PUSH_SUBSCRIPTION_RECORD_SCHEMA.safe_parse(entry).is_ok());
    }
    PUSH_CONFIG_SCHEMA.parse_as(&outer)
}
