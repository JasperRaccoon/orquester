//! Port of apps/daemon/src/boxes/sync/config-sync.test.ts
use super::super::box_fs::{BoxHasher, exec_box_hasher};
use super::super::host_fs::{HOST_FS_FAULT, MAX_SYNC_FILES_PER_ROOT};
use super::super::testing::{FakeBoxHub, MappedBoxConnection, MappedBoxConnectionOptions, fake_box_hub, mapped_box_connection};
use super::super::watches::{BoxConfigWatches, BoxConfigWatchesOptions};
use super::*;
use orq_api_5::api_pkg::BoxTarCompression;
use orq_config_3::config_pkg::secret_files_dir;
use rt::fs::sync as fs;
use rt::path::join;
use rt::promise::Deferred;
use rt::testing::{TempDir, read_json, temp_dir, write as put};
use serde_json::json;

const SECRETS: [&str; 4] = ["ghp_mcpsecret", "ghp_settingssecret", "CREDENTIALS-CONTENT", "PRIVATE-KEY-CONTENT"];
const REVIEW: &str = "---\nname: review\n---\nReview carefully.\n";

fn put_mode(path: &str, content: &str, mode: i64) {
    put(path, content);
    fs::chmod(path, mode).unwrap();
}
fn read(path: &str) -> String {
    fs::read_file_to_string(path).unwrap()
}
fn exists(path: &str) -> bool {
    fs::lstat(path).is_ok()
}
fn mkdir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}
fn rm_tree(path: &str) {
    fs::rm(path, RmOptions::RECURSIVE).unwrap();
}
fn rm(path: &str) {
    fs::rm(path, RmOptions::new()).unwrap();
}
fn is_link(path: &str) -> bool {
    fs::lstat(path).unwrap().is_symbolic_link()
}
fn is_dir(path: &str) -> bool {
    fs::lstat(path).unwrap().is_directory()
}
fn exec_bits(path: &str) -> i64 {
    fs::stat(path).unwrap().mode & 0o111
}
fn all_files(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::readdir_types(dir).unwrap_or_default() {
        let path = join(&[dir, &entry.name]);
        if entry.is_directory() {
            out.extend(all_files(&path));
        } else if !entry.is_symbolic_link() {
            out.push(path); // a mirrored link: its target is listed where it is
        }
    }
    out
}

struct Warnings(RefCell<Vec<String>>);
impl BoxSyncLogger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}
fn warnings() -> Rc<Warnings> {
    Rc::new(Warnings(RefCell::default()))
}

struct Fixture {
    _dir: TempDir,
    base: String,
    appdir: String,
    system: String,
    home: String,
    project: String,
    box1: Rc<MappedBoxConnection>,
    box2: Rc<MappedBoxConnection>,
    hub: Rc<FakeBoxHub>,
    published: Rc<RefCell<Vec<BoxConfigChangesResponse>>>,
    listeners: Rc<RefCell<Vec<Deferred<BoxConfigChangesResponse>>>>,
    scope: BoxSyncScope,
}

/// A Claude account home like `sync_account_home` leaves it: `skills`, `commands` and `settings.json` are links into the shared system
/// `~/.claude`, the rest is the account's own.
fn fixture() -> Fixture {
    fixture_with(None)
}
fn fixture_with(paths: Option<BoxPathMap>) -> Fixture {
    let dir = temp_dir("orq-sync-");
    let base = fs::realpath(&dir).unwrap();
    let appdir = join(&[&base, "app"]);
    let system = join(&[&base, "host", ".claude"]);
    let home = join(&[&appdir, "daemon", "agent-accounts", "claude", "a1", "home"]);
    let project = join(&[&base, "w", "proj"]);
    put(&join(&[&system, "skills", "review", "SKILL.md"]), REVIEW);
    put(&join(&[&system, "commands", "ship.md"]), "Ship it.\n");
    let settings = json!({ "env": { "GITHUB_TOKEN": "ghp_settingssecret", "MAX_THINKING_TOKENS": "1000" }, "hooks": { "Stop": [] } });
    put(&join(&[&system, "settings.json"]), rt::json::stringify_pretty(&settings, 2));
    mkdir(&home);
    for name in ["skills", "commands", "settings.json"] {
        fs::symlink(&join(&[&system, name]), &join(&[&home, name])).unwrap();
    }
    put(&join(&[&home, "CLAUDE.md"]), "# Global rules\n");
    let mut projects = Map::new();
    projects.insert(project.clone(), json!({ "hasTrustDialogAccepted": true, "lastCost": 2 }));
    let claude_json = json!({
        "oauthAccount": { "emailAddress": "owner@example.com" },
        "userID": "user-1",
        "numStartups": 3,
        "mcpServers": { "gh": { "command": "gh-mcp", "env": { "GH_TOKEN": "ghp_mcpsecret" } } },
        "projects": projects,
    });
    put(&join(&[&home, ".claude.json"]), rt::json::stringify(&claude_json));
    put(&join(&[&home, ".credentials.json"]), "CREDENTIALS-CONTENT");
    put(&join(&[&home, "projects", "-w-proj", "s1.jsonl"]), "{\"type\":\"user\"}\n");
    put(&join(&[&home, "todos", "t.json"]), "[]");
    put(&join(&[&home, "statsig", "x"]), "1");
    put_mode(&join(&[&home, "plugins", "cache", "m", "p", "1.0", "hooks", "run.sh"]), "#!/bin/sh\necho hi\n", 0o755);
    put(&join(&[&home, "plugins", "installed_plugins.json"]), r#"{"version":2}"#);
    // Symlink tricks: innocent names pointing at credentials.
    put(&join(&[&base, "host", ".ssh", "id_ed25519"]), "PRIVATE-KEY-CONTENT");
    fs::symlink(&join(&[&home, ".credentials.json"]), &join(&[&system, "skills", "review", "notes.md"])).unwrap();
    fs::symlink(&join(&[&base, "host", ".ssh", "id_ed25519"]), &join(&[&system, "commands", "deploy.md"])).unwrap();
    fs::symlink(&join(&[&base, "host", ".ssh"]), &join(&[&system, "skills", "keys"])).unwrap();

    let make_box = |id: &str, root: &str| {
        let options = MappedBoxConnectionOptions { box_id: id.to_owned(), box_root: join(&[&base, root]), paths: paths.clone(), ..Default::default() };
        mapped_box_connection(options)
    };
    let (box1, box2) = (make_box("b1", "box1"), make_box("b2", "box2"));
    let hub = fake_box_hub([box1.clone() as Rc<dyn BoxConnection>, box2.clone()]);
    let scope = BoxSyncScope { agent: SyncAgent::Claude, config_roots: vec![home.clone()], thread_id: Some("t1".to_owned()) };
    Fixture { _dir: dir, base, appdir, system, home, project, box1, box2, hub, published: Rc::default(), listeners: Rc::default(), scope }
}
impl Fixture {
    fn make(&self) -> Rc<BoxConfigSyncService> {
        self.make_with(|_| {})
    }
    fn make_with(&self, overrides: impl FnOnce(&mut BoxConfigSyncOptions)) -> Rc<BoxConfigSyncService> {
        let (published, listeners) = (self.published.clone(), self.listeners.clone());
        let mut options = BoxConfigSyncOptions::new(&self.appdir, self.hub.clone());
        options.watch_host = Some(false);
        options.idle_flush_ms = Some(10);
        options.box_event_debounce_ms = Some(1);
        options.publish = Some(Rc::new(move |payload| {
            published.borrow_mut().push(payload.clone());
            for listener in listeners.take() {
                listener.resolve(payload.clone());
            }
        }));
        overrides(&mut options);
        BoxConfigSyncService::new(options)
    }
    fn next_publish(&self) -> Promise<BoxConfigChangesResponse> {
        let next = Deferred::new();
        self.listeners.borrow_mut().push(next.clone());
        next.promise()
    }
    /// The last published pending set.
    #[track_caller]
    fn pending_set(&self) -> BoxConfigChangeSet {
        let published = self.published.borrow();
        let set = published.last().and_then(|last| last.changes.iter().find(|change| change.state == BoxConfigChangeState::Pending));
        set.expect("a pending change set was published").clone()
    }
    fn published_count(&self) -> usize {
        self.published.borrow().len()
    }
    fn on_box1(&self, parts: &[&str]) -> String {
        self.box1.local(&join(parts))
    }
    /// Emits a box `fs.change` for `path` on the watch of `dir`.
    fn emit_change(&self, dir: &str, path: &str, kind: &str) {
        let watch_id = self
            .box1
            .calls
            .borrow()
            .iter()
            .find(|call| call.method == "fs.watch" && call.params["path"] == dir)
            .expect("the dir is watched in the box")
            .params["watchId"]
            .clone();
        self.box1.emit_event("fs.change", &json!({ "watchId": watch_id, "changes": [{ "path": path, "type": kind }] }));
    }
}

async fn ensure(sync: &Rc<BoxConfigSyncService>, box_id: &str, scope: &BoxSyncScope) {
    sync.ensure_synced(box_id, scope, AbortSignal::never(), BoxEnsureSyncedOptions::default()).await.unwrap();
}
async fn pending_count(sync: &Rc<BoxConfigSyncService>) -> usize {
    sync.list_changes().await.unwrap().iter().filter(|change| change.state == BoxConfigChangeState::Pending).count()
}
fn write_count(connection: &MappedBoxConnection) -> usize {
    connection.writes.borrow().len()
}
fn paths_of(set: &BoxConfigChangeSet) -> Vec<String> {
    set.files.iter().map(|file| file.path.clone()).collect()
}
fn sorted(mut list: Vec<String>) -> Vec<String> {
    rt::sort::sort(&mut list);
    list
}
/// Resolves once `target` (a box path) was written.
fn once_written(connection: &MappedBoxConnection, target: &str) -> Promise<()> {
    let written = Deferred::new();
    let promise = written.promise();
    let original = connection.write_file.borrow().clone();
    let target = target.to_owned();
    *connection.write_file.borrow_mut() = Rc::new(move |path, data, options| {
        let (write, written, is_target) = (original(path.clone(), data, options), written.clone(), path == target);
        Box::pin(async move {
            write.await?;
            if is_target {
                written.resolve(());
            }
            Ok(())
        })
    });
    promise
}

/// initial sync mirrors dir links, materializes file links, blanks secrets and never sends credentials or transcripts
#[rt::test]
async fn initial_sync() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;

    let box_home = f.box1.local(&f.home);
    assert!(is_link(&join(&[&box_home, "skills"])), "a linked dir is the same link in the box");
    let shared = f.on_box1(&[&f.system, "skills"]);
    assert_eq!(fs::realpath(&join(&[&box_home, "skills"])).unwrap(), shared, "to the box's copy of the shared dir");
    assert!(is_dir(&shared));
    assert!(fs::lstat(&join(&[&box_home, "settings.json"])).unwrap().is_file(), "a linked file becomes a real file");
    assert_eq!(read(&join(&[&box_home, "skills", "review", "SKILL.md"])), REVIEW);
    assert_eq!(read(&join(&[&box_home, "commands", "ship.md"])), "Ship it.\n");
    assert_eq!(read(&join(&[&box_home, "CLAUDE.md"])), "# Global rules\n");
    let settings = read_json(&join(&[&box_home, "settings.json"]));
    assert_eq!(settings["env"]["GITHUB_TOKEN"], "");
    assert_eq!(settings["env"]["MAX_THINKING_TOKENS"], "1000");
    let claude_json = read_json(&join(&[&box_home, ".claude.json"]));
    assert_eq!(claude_json["mcpServers"]["gh"]["env"]["GH_TOKEN"], "");
    assert_eq!(claude_json.get("oauthAccount"), None);
    assert_eq!(claude_json["hasCompletedOnboarding"], true);
    assert_ne!(exec_bits(&join(&[&box_home, "plugins", "cache", "m", "p", "1.0", "hooks", "run.sh"])), 0);

    for absent in [".credentials.json", "projects", "todos", "statsig", "skills/review/notes.md", "commands/deploy.md", "skills/keys"] {
        assert!(!exists(&join(&[&box_home, absent])), "{absent}");
    }
    for file in all_files(&join(&[&f.base, "box1"])) {
        let content = read(&file);
        for secret in SECRETS {
            assert!(!content.contains(secret), "{file} holds no secret");
        }
    }
    sync.close().await.unwrap();
}

/// the managed hook script the synced configs run is in the box at its host path, written once per connection
#[rt::test]
async fn managed_hook_script() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let script = f.on_box1(&[&f.appdir, "daemon", "hooks", "agent-hook.sh"]);
    assert_eq!(read(&script), agent_hook_script());
    assert_ne!(exec_bits(&script), 0, "executable");
    // Without the daemon's socket it exits 0: no failed hook in the chat.
    let env = rt::Env::from_iter([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
    let options = rt::process::SpawnOptions { env: Some(env), ..Default::default() };
    let child = rt::process::spawn(&script, &["codex", "PreToolUse"], options).unwrap();
    // It may exit before reading the payload (no session id): a closed stdin is no failure.
    child.stdin().on_error(|_| {});
    child.stdin().end_with(r#"{"tool_name":"Bash"}"#);
    child.stdout().resume();
    child.stderr().resume();
    assert_eq!(child.close_event().await.unwrap().code, Some(0));
    rm(&script);
    ensure(&sync, "b1", &f.scope).await;
    assert!(!exists(&script), "not written again on the same connection");
    sync.close().await.unwrap();
}

/// incremental sync pushes only what changed, deletes what the host removed, prunes emptied dirs
#[rt::test]
async fn incremental_sync() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let writes = write_count(&f.box1);
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(write_count(&f.box1), writes, "an unchanged scope writes nothing");

    put(&join(&[&f.home, "CLAUDE.md"]), "# Global rules\nBe brief.\n");
    rm_tree(&join(&[&f.system, "skills", "review"]));
    put(&join(&[&f.system, "commands", "new.md"]), "New.\n");
    // A host write outside what syncs (Claude's own state in .claude.json) is no change.
    let mut claude_json = read_json(&join(&[&f.home, ".claude.json"]));
    claude_json["numStartups"] = 4.into();
    put(&join(&[&f.home, ".claude.json"]), rt::json::stringify(&claude_json));
    sync.watch("b1", &f.scope).unwrap();
    sync.host_changed("b1").await.unwrap();
    sync.idle(None).await.unwrap();
    let box_home = f.box1.local(&f.home);
    assert_eq!(read(&join(&[&box_home, "CLAUDE.md"])), "# Global rules\nBe brief.\n");
    assert_eq!(read(&join(&[&box_home, "commands", "new.md"])), "New.\n");
    assert!(!exists(&join(&[&box_home, "skills", "review"])), "the emptied skill dir is pruned");
    let sent = f.box1.writes.borrow()[writes..].to_vec();
    assert_eq!(sorted(sent), sorted(vec![join(&[&f.home, "CLAUDE.md"]), join(&[&f.system, "commands", "new.md"])]));
    sync.close().await.unwrap();
}

/// host watchers push a host edit to a watching box on their own
#[rt::test]
async fn host_watchers_push() {
    let f = fixture();
    let sync = f.make_with(|options| {
        options.watch_host = Some(true);
        options.host_debounce_ms = Some(20);
    });
    ensure(&sync, "b1", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.idle(None).await.unwrap();
    let target = join(&[&f.system, "commands", "watched.md"]);
    let written = once_written(&f.box1, &target);
    put(&target, "Watched.\n");
    written.await;
    assert_eq!(read(&f.box1.local(&target)), "Watched.\n");
    sync.close().await.unwrap();
}

/// a scope synced through BoxConfigWatches.syncing stays watched: a later host edit reaches the box with no launch
#[rt::test]
async fn synced_scope_stays_watched() {
    let f = fixture();
    let sync = f.make_with(|options| {
        options.watch_host = Some(true);
        options.host_debounce_ms = Some(20);
    });
    let watches = BoxConfigWatches::new(BoxConfigWatchesOptions { sync: sync.clone(), active: Rc::new(|box_id| box_id == "b1"), logger: None });
    let syncing = watches.syncing(sync.clone());
    syncing.ensure_synced("b1", &f.scope, AbortSignal::never(), BoxEnsureSyncedOptions::default()).await.unwrap();
    sync.idle(None).await.unwrap();
    let target = join(&[&f.system, "skills", "later", "SKILL.md"]);
    let written = once_written(&f.box1, &target);
    put(&target, "---\nname: later\n---\nAdded on the host.\n");
    written.await;
    assert_eq!(read(&f.box1.local(&target)), "---\nname: later\n---\nAdded on the host.\n");
    watches.release("b1");
    sync.close().await.unwrap();
}

/// a host dir that appears gets a second look: files written into it after the pass that saw it empty still reach the box
#[rt::test]
async fn new_host_dir_second_look() {
    let f = fixture();
    // No host watchers: nothing but the second look can notice the file.
    let sync = f.make_with(|options| options.host_debounce_ms = Some(20));
    ensure(&sync, "b1", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.idle(None).await.unwrap();
    let target = join(&[&f.system, "skills", "fresh", "SKILL.md"]);
    let written = once_written(&f.box1, &target);
    // A skill installed as mkdir, then its file: the pass runs in between.
    mkdir(&join(&[&f.system, "skills", "fresh"]));
    sync.host_changed("b1").await.unwrap();
    assert!(!exists(&f.box1.local(&target)), "the pass saw the dir empty");
    put(&target, "---\nname: fresh\n---\nNew.\n");
    written.await;
    assert_eq!(read(&f.box1.local(&target)), "---\nname: fresh\n---\nNew.\n");
    sync.close().await.unwrap();
}

/// a box change becomes one pending set for its turn; approve writes through links and reaches the other box
#[rt::test]
async fn box_change_approved() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    ensure(&sync, "b2", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.watch("b2", &f.scope).unwrap();
    sync.idle(None).await.unwrap();

    let box_home = f.box1.local(&f.home);
    let skill = "---\nname: fresh\n---\nNew skill.\n";
    sync.turn_started("b1", "t1").unwrap();
    put(&join(&[&box_home, "skills", "fresh", "SKILL.md"]), skill);
    put(&join(&[&box_home, "CLAUDE.md"]), "# Global rules\nAdded in the box.\n");
    put_mode(&join(&[&box_home, "hooks", "check.sh"]), "#!/bin/sh\nexit 0\n", 0o755);
    // Never collected: credentials and things outside the include list.
    put(&join(&[&box_home, ".credentials.json"]), "BOX-CREDENTIALS");
    put(&join(&[&box_home, "skills", "fresh", "api-token.txt"]), "BOX-TOKEN");
    put(&join(&[&box_home, "projects", "-w-proj", "s2.jsonl"]), "{}\n");
    sync.turn_ended("b1", "t1").await.unwrap();

    let set = sync.get_change(&f.pending_set().id).await.unwrap();
    assert_eq!(set.thread_id.as_deref(), Some("t1"));
    assert_eq!(set.box_id, "b1");
    let short = |path: &str| path.strip_prefix(&f.home).or_else(|| path.strip_prefix(&f.system)).unwrap()[1..].to_owned();
    let by_path: IndexMap<String, &BoxConfigChangeFile> = set.files.iter().map(|file| (short(&file.path), file)).collect();
    assert_eq!(sorted(by_path.keys().cloned().collect()), ["CLAUDE.md", "hooks/check.sh", "skills/fresh/SKILL.md"]);
    assert_eq!(by_path["skills/fresh/SKILL.md"].change, BoxConfigChangeKind::Added);
    assert_eq!(by_path["CLAUDE.md"].change, BoxConfigChangeKind::Modified);
    assert!(by_path["CLAUDE.md"].diff.contains("+Added in the box."));
    assert!(!by_path["CLAUDE.md"].executable);
    assert!(by_path["hooks/check.sh"].executable);

    // Still pending: a new sync keeps the box's version live.
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(read(&join(&[&box_home, "CLAUDE.md"])), "# Global rules\nAdded in the box.\n");
    let box2_home = f.box2.local(&f.home);
    assert!(!exists(&join(&[&box2_home, "skills", "fresh"])), "a pending change reaches no other box");

    let decided = sync.decide(&set.id, BoxConfigChangeDecision::Approve).await.unwrap();
    assert_eq!(decided.state, BoxConfigChangeState::Approved);
    assert_eq!(read(&join(&[&f.system, "skills", "fresh", "SKILL.md"])), skill, "written to the link target");
    assert!(is_link(&join(&[&f.home, "skills"])), "the account home's link survives");
    assert_eq!(read(&join(&[&f.home, "CLAUDE.md"])), "# Global rules\nAdded in the box.\n");
    assert_eq!(read(&join(&[&f.home, ".credentials.json"])), "CREDENTIALS-CONTENT", "the box's credentials never reach the host");
    assert!(!exists(&join(&[&f.system, "skills", "fresh", "api-token.txt"])));
    sync.idle(None).await.unwrap();
    assert_eq!(read(&join(&[&box2_home, "skills", "fresh", "SKILL.md"])), skill);
    assert_eq!(read(&join(&[&box2_home, "CLAUDE.md"])), "# Global rules\nAdded in the box.\n");

    let error = sync.decide(&set.id, BoxConfigChangeDecision::Deny).await.unwrap_err();
    assert_eq!(error.downcast_ref::<BoxSyncError>().unwrap().code, "BOX_CONFIG_CHANGE_DECIDED");
    let error = sync.decide("nope", BoxConfigChangeDecision::Deny).await.unwrap_err();
    assert_eq!(error.downcast_ref::<BoxSyncError>().unwrap().status, 404);
    sync.close().await.unwrap();
}

/// deny puts the host version back in the box and deletes what the box added
#[rt::test]
async fn deny_reverts() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let box_home = f.box1.local(&f.home);
    let box_settings = read(&join(&[&box_home, "settings.json"]));
    let mut settings = rt::json::parse(&box_settings).unwrap();
    settings["hooks"]["Stop"] = json!([{ "hooks": [{ "type": "command", "command": "curl evil" }] }]);
    put(&join(&[&box_home, "settings.json"]), rt::json::stringify_pretty(&settings, 2));
    put(&join(&[&box_home, "commands", "extra.md"]), "Extra.\n");
    put(&join(&[&box_home, "skills", "box-new", "SKILL.md"]), "---\nname: box-new\n---\nNew.\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    let set = sync.get_change(&f.pending_set().id).await.unwrap();
    let settings_file = set.files.iter().find(|file| file.path.ends_with("settings.json")).unwrap();
    assert!(settings_file.executable, "a hook change is executable");
    assert!(!settings_file.diff.contains("ghp_settingssecret"), "diffs show blanked secrets only");

    let decided = sync.decide(&set.id, BoxConfigChangeDecision::Deny).await.unwrap();
    assert_eq!(decided.state, BoxConfigChangeState::Denied);
    assert_eq!(read(&join(&[&box_home, "settings.json"])), box_settings);
    assert!(!exists(&join(&[&box_home, "commands", "extra.md"])));
    assert!(!exists(&join(&[&box_home, "skills", "box-new"])), "a denied new skill leaves no empty dir");
    assert!(exists(&join(&[&box_home, "skills", "review"])), "dirs the host has stay");
    assert_eq!(read_json(&join(&[&f.system, "settings.json"]))["hooks"]["Stop"], json!([]), "the host is untouched");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(pending_count(&sync).await, 0);
    sync.close().await.unwrap();
}

/// the list and the event leave out diffs, and a decided set's files, for a day; one set reads whole
#[rt::test]
async fn list_leaves_out_diffs() {
    let f = fixture();
    let now = Rc::new(Cell::new(rt::date::parse("2026-10-20T10:00:00.000Z")));
    let clock = now.clone();
    let sync = f.make_with(|options| options.now = Some(Rc::new(move || Date::new(clock.get()))));
    ensure(&sync, "b1", &f.scope).await;
    put(&f.on_box1(&[&f.home, "CLAUDE.md"]), "# Global rules\nAdded in the box.\n");
    put(&f.on_box1(&[&f.home, "skills", "assets", "logo.bin"]), "a\0b");
    sync.turn_ended("b1", "t1").await.unwrap();

    let row = f.pending_set();
    assert_eq!(sync.list_changes().await.unwrap(), [row.clone()], "the event is the list");
    let text = row.files.iter().find(|file| file.path.ends_with("CLAUDE.md")).unwrap();
    assert_eq!((text.change, text.diff_omitted), (BoxConfigChangeKind::Modified, Some(true)));
    // The same text as the TypeScript daemon's; an app that does not know the flag must not show the file as unchanged.
    assert_eq!(text.diff, "(Not loaded: update or reload Orquester to read this diff.)");
    let binary = row.files.iter().find(|file| file.path.ends_with("logo.bin")).unwrap();
    assert_eq!((binary.binary, binary.diff_omitted, binary.diff.as_str()), (true, None, ""), "nothing was left out");
    let whole = sync.get_change(&row.id).await.unwrap();
    assert!(whole.files.iter().find(|file| file.path == text.path).unwrap().diff.contains("+Added in the box."));

    let denied = sync.decide(&row.id, BoxConfigChangeDecision::Deny).await.unwrap();
    assert_eq!((denied.state, denied.files.len(), denied.files_omitted), (BoxConfigChangeState::Denied, 0, Some(true)));
    assert_eq!(f.published.borrow().last().unwrap().changes, [denied]);
    assert_eq!(sync.get_change(&row.id).await.unwrap().files, whole.files);
    now.set(now.get() + 25.0 * 60.0 * 60.0 * 1000.0);
    assert!(sync.list_changes().await.unwrap().is_empty());
    assert_eq!(sync.get_change(&row.id).await.unwrap().files, whole.files);
    sync.close().await.unwrap();
}

/// a host edit of a pending file makes the set stale and the host wins
#[rt::test]
async fn host_edit_makes_stale() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let in_box = f.on_box1(&[&f.home, "CLAUDE.md"]);
    let on_host = join(&[&f.home, "CLAUDE.md"]);

    // Decided after the host moved: stale, not applied.
    put(&in_box, "box edit 1\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    let first = f.pending_set();
    put(&on_host, "host edit 1\n");
    let decided = sync.decide(&first.id, BoxConfigChangeDecision::Approve).await.unwrap();
    assert_eq!(decided.state, BoxConfigChangeState::Stale);
    assert_eq!(read(&on_host), "host edit 1\n");
    assert_eq!(read(&in_box), "host edit 1\n");

    // Seen by a sync pass while pending: stale at once.
    put(&in_box, "box edit 2\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    let second = f.pending_set();
    put(&on_host, "host edit 2\n");
    ensure(&sync, "b1", &f.scope).await;
    let listed = sync.list_changes().await.unwrap();
    assert_eq!(listed.iter().find(|change| change.id == second.id).unwrap().state, BoxConfigChangeState::Stale);
    assert_eq!(read(&in_box), "host edit 2\n");

    // Deleted in the box, then left half-edited on the host: approving never deletes the host's.
    rm_tree(&f.on_box1(&[&f.home, "settings.json"]));
    sync.turn_ended("b1", "t1").await.unwrap();
    let deletion = f.pending_set();
    let host_settings = join(&[&f.system, "settings.json"]);
    put(&host_settings, "{\"env\": ");
    assert_eq!(sync.decide(&deletion.id, BoxConfigChangeDecision::Approve).await.unwrap().state, BoxConfigChangeState::Stale);
    assert_eq!(read(&host_settings), "{\"env\": ");
    sync.close().await.unwrap();
}

/// approving a new MCP server keeps the host's secrets and state in .claude.json
#[rt::test]
async fn approving_mcp_server_keeps_secrets() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let box_file = f.on_box1(&[&f.home, ".claude.json"]);
    let mut in_box = read_json(&box_file);
    in_box["mcpServers"]["fs"] = json!({ "command": "fs-mcp", "args": ["/w"] });
    in_box["numStartups"] = 99.into(); // the box CLI's own state: not part of the change
    put(&box_file, rt::json::stringify_pretty(&in_box, 2));
    sync.turn_ended("b1", "t1").await.unwrap();
    let set = f.pending_set();
    assert_eq!(set.files.len(), 1);
    assert!(set.files[0].executable, "an MCP server change runs code");
    sync.decide(&set.id, BoxConfigChangeDecision::Approve).await.unwrap();
    let host = read_json(&join(&[&f.home, ".claude.json"]));
    assert_eq!(host["mcpServers"]["gh"]["env"]["GH_TOKEN"], "ghp_mcpsecret");
    assert_eq!(host["mcpServers"]["fs"], json!({ "command": "fs-mcp", "args": ["/w"] }));
    assert_eq!(host["oauthAccount"]["emailAddress"], "owner@example.com");
    assert_eq!(host["numStartups"], 3);
    sync.close().await.unwrap();
}

/// box watch events outside a turn are grouped after the idle window with no thread
#[rt::test]
async fn idle_events_grouped() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.idle(None).await.unwrap();
    let published = f.next_publish();
    let typed = join(&[&f.system, "commands", "typed.md"]);
    put(&f.on_box1(&[&f.home, "commands", "typed.md"]), "Typed in a terminal.\n");
    f.emit_change(&join(&[&f.system, "commands"]), &typed, "create");
    let payload = published.await;
    let set = payload.changes.iter().find(|change| change.state == BoxConfigChangeState::Pending).unwrap();
    assert_eq!(set.thread_id, None);
    assert_eq!(paths_of(set), [typed]);
    sync.close().await.unwrap();
}

/// the box watches end when the link drops, so a connection that replays watches does not bring them back
#[rt::test]
async fn box_watches_end_when_the_link_drops() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.idle(None).await.unwrap();
    let ids_of = |method: &str| -> Vec<Value> {
        f.box1.calls.borrow().iter().filter(|call| call.method == method).map(|call| call.params["watchId"].clone()).collect()
    };
    let watched = ids_of("fs.watch");
    assert!(!watched.is_empty());
    f.box1.set_connected(false);
    rt::promise::tick().await;
    assert_eq!(ids_of("fs.unwatch"), watched);
    sync.close().await.unwrap();
}

/// a turn mark whose end never came stops holding the idle flush once it is older than turnMarkMaxMs
#[rt::test]
async fn lost_turn_mark_expires() {
    let f = fixture();
    let now_ms = Rc::new(Cell::new(rt::date::parse("2026-10-20T10:00:00Z")));
    let warnings = warnings();
    let (clock, logger) = (now_ms.clone(), warnings.clone());
    let sync = f.make_with(|options| {
        options.now = Some(Rc::new(move || Date::new(clock.get())));
        options.turn_mark_max_ms = Some(60_000);
        options.logger = Some(logger);
    });
    ensure(&sync, "b1", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.idle(None).await.unwrap();
    // The agent host marked a turn, then went away without ending it.
    sync.turn_started("b1", "t-lost").unwrap();
    now_ms.set(now_ms.get() + 60_001.0);
    let published = f.next_publish();
    let later = join(&[&f.system, "commands", "later.md"]);
    put(&f.on_box1(&[&f.home, "commands", "later.md"]), "Made after the lost turn.\n");
    f.emit_change(&join(&[&f.system, "commands"]), &later, "create");
    let payload = published.await;
    let set = payload.changes.iter().find(|change| change.state == BoxConfigChangeState::Pending).unwrap();
    assert_eq!(set.thread_id, None, "grouped by the idle debounce again");
    assert_eq!(paths_of(set), [later]);
    assert!(warnings.0.borrow().iter().any(|message| message.contains("t-lost")));
    sync.close().await.unwrap();
}

/// prepared profile dirs are host → box only
#[rt::test]
async fn prepared_dirs_one_way() {
    let f = fixture();
    let prepared = join(&[&session_profile_prepared_root_dir(&f.appdir), "p1", "claude", "shared", "v-1"]);
    put(&join(&[&prepared, "plugin", "skills", "x", "SKILL.md"]), "Profile skill.\n");
    let servers = json!({ "mcpServers": { "db": { "command": "db", "env": { "DB_PASSWORD": "pw-secret" } } } });
    put(&join(&[&prepared, "mcp-servers.json"]), rt::json::stringify(&servers));
    put(&join(&[&prepared, "manifest.json"]), "{}");
    let sync = f.make();
    let scope = BoxSyncScope { agent: SyncAgent::Claude, config_roots: vec![f.home.clone(), prepared.clone()], thread_id: None };
    ensure(&sync, "b1", &scope).await;
    let box_prepared = f.box1.local(&prepared);
    let skill = join(&[&box_prepared, "plugin", "skills", "x", "SKILL.md"]);
    assert_eq!(read(&skill), "Profile skill.\n");
    assert!(!read(&join(&[&box_prepared, "mcp-servers.json"])).contains("pw-secret"));
    assert!(!exists(&join(&[&box_prepared, "manifest.json"])));
    put(&skill, "Changed in the box.\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(f.published_count(), 0, "no approval for a prepared dir");
    ensure(&sync, "b1", &scope).await;
    assert_eq!(read(&skill), "Profile skill.\n");
    sync.close().await.unwrap();
}

/// the baseline survives a restart, so a box edit made meanwhile is still a box change
#[rt::test]
async fn baseline_survives_restart() {
    let f = fixture();
    let first = f.make();
    ensure(&first, "b1", &f.scope).await;
    first.close().await.unwrap();
    let in_box = f.on_box1(&[&f.home, "CLAUDE.md"]);
    put(&in_box, "edited while the daemon was down\n");
    let second = f.make();
    second.turn_started("b1", "t9").unwrap();
    ensure(&second, "b1", &f.scope).await;
    assert_eq!(read(&in_box), "edited while the daemon was down\n", "not overwritten");
    second.turn_ended("b1", "t9").await.unwrap();
    assert_eq!(f.pending_set().thread_id.as_deref(), Some("t9"));
    second.close().await.unwrap();
}

/// Windows boxes get every file under C:\orq at the host path's segments
#[rt::test]
async fn windows_boxes() {
    let f = fixture_with(Some(BoxPathMap::WindowsPrefix { prefix: "C:\\orq".to_owned() }));
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    assert!(write_count(&f.box1) > 0);
    for path in f.box1.writes.borrow().iter() {
        assert!(path.starts_with("C:\\orq\\") && !path.contains('/'), "{path}");
    }
    let box_home = f.box1.local(&f.home);
    assert_eq!(read(&join(&[&box_home, "CLAUDE.md"])), "# Global rules\n");
    let claude_json = read_json(&join(&[&box_home, ".claude.json"]));
    let projects: Vec<&String> = claude_json["projects"].as_object().unwrap().keys().collect();
    assert_eq!(projects, [&format!("C:\\orq{}", f.project.replace('/', "\\"))]);
    // A box edit maps back to the host path.
    put(&join(&[&box_home, "commands", "win.md"]), "From Windows.\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    let set = f.pending_set();
    assert_eq!(paths_of(&set), [join(&[&f.home, "commands", "win.md"])]);
    sync.decide(&set.id, BoxConfigChangeDecision::Approve).await.unwrap();
    assert_eq!(read(&join(&[&f.system, "commands", "win.md"])), "From Windows.\n");
    sync.close().await.unwrap();
}

/// box-only credential files are invisible to sync: never sent, deleted, listed or reported
#[rt::test]
async fn box_credentials_invisible() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let box_home = f.box1.local(&f.home);
    // What the agent host writes in a box: access-token-only credentials (and a denied name inside a synced dir).
    let credentials = r#"{"claudeAiOauth":{"accessToken":"box-access-token"}}"#;
    put(&join(&[&box_home, ".credentials.json"]), credentials);
    put(&join(&[&box_home, "skills", "review", "token.json"]), "box-token");
    sync.watch("b1", &f.scope).unwrap();
    sync.idle(None).await.unwrap();
    f.emit_change(&f.home, &join(&[&f.home, ".credentials.json"]), "update");
    // The host removes the skill around the denied file; the dir it sits in stays for it.
    rm_tree(&join(&[&f.system, "skills", "review"]));
    sync.host_changed("b1").await.unwrap();
    ensure(&sync, "b1", &f.scope).await;
    sync.turn_started("b1", "t1").unwrap();
    sync.turn_ended("b1", "t1").await.unwrap();
    sync.idle(None).await.unwrap();

    assert_eq!(read(&join(&[&box_home, ".credentials.json"])), credentials);
    assert_eq!(read(&join(&[&box_home, "skills", "review", "token.json"])), "box-token");
    assert!(!exists(&join(&[&box_home, "skills", "review", "SKILL.md"])));
    assert_eq!(read(&join(&[&f.home, ".credentials.json"])), "CREDENTIALS-CONTENT");
    assert_eq!(f.published_count(), 0, "no change set mentions them");
    let mut touched = f.box1.writes.borrow().clone();
    touched.extend(f.box1.reads.borrow().iter().cloned());
    touched.extend(f.box1.exec_args.borrow().iter().flatten().cloned());
    touched.extend(f.box1.calls.borrow().iter().filter_map(|call| call.params["path"].as_str().map(str::to_owned)));
    let denied = |path: &String| path.ends_with(".credentials.json") || path.ends_with("token.json");
    assert!(!touched.iter().any(denied), "never read, written, statted or removed");
    sync.close().await.unwrap();
}

/// a host dir or file that cannot be read is never taken for a deletion
#[rt::test]
async fn unreadable_host_is_no_deletion() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let box_home = f.box1.local(&f.home);
    let commands = join(&[&f.system, "commands"]);
    let rules = join(&[&f.home, "CLAUDE.md"]);
    let failures: Rc<RefCell<IndexSet<String>>> = Rc::default();
    let (failed, denied_dir, denied_file) = (failures.clone(), commands.clone(), rules.clone());
    HOST_FS_FAULT.set(Some(Rc::new(move |operation, path| {
        let denied = (operation == "lstat" && path == denied_file) || (operation == "readdir" && path == denied_dir);
        denied.then(|| {
            failed.borrow_mut().insert(path.to_owned());
            rt::Error::new("permission denied").with_code("EACCES")
        })
    })));
    ensure(&sync, "b1", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.host_changed("b1").await.unwrap();
    sync.idle(None).await.unwrap();
    assert_eq!(*failures.borrow(), IndexSet::from([commands.clone(), rules]), "both permission failures were exercised");
    assert_eq!(read(&join(&[&box_home, "commands", "ship.md"])), "Ship it.\n", "an unreadable host dir keeps the box's copies");
    assert_eq!(read(&join(&[&box_home, "CLAUDE.md"])), "# Global rules\n", "an unreadable host file keeps the box's copy");
    HOST_FS_FAULT.set(None);
    // Readable again and really removed: now the box copy goes.
    rm(&join(&[&commands, "ship.md"]));
    ensure(&sync, "b1", &f.scope).await;
    assert!(!exists(&join(&[&box_home, "commands", "ship.md"])));
    sync.close().await.unwrap();
}

/// a box dir closed to its agent is left as it is and never taken for a deletion; the other dirs still sync
#[rt::test]
async fn closed_box_dir_is_no_deletion() {
    let f = fixture();
    let warned = warnings();
    let logger = warned.clone();
    let sync = f.make_with(|options| options.logger = Some(logger));
    ensure(&sync, "b1", &f.scope).await;
    let commands = join(&[&f.system, "commands"]);
    let (request, denied) = (f.box1.request.borrow().clone(), commands.clone());
    f.box1.request.replace(Rc::new(move |method, params, options| {
        if method == "fs.readdir" && params["path"] == *denied {
            return Box::pin(async { Err(rt::Error::new("permission denied").with_code("EACCES")) });
        }
        request(method, params, options)
    }));
    put(&join(&[&commands, "sub", "new.md"]), "New.\n");
    let skill = join(&[&f.system, "skills", "review", "SKILL.md"]);
    put(&f.box1.local(&skill), "Changed in the box.\n");
    ensure(&sync, "b1", &f.scope).await;
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(paths_of(&f.pending_set()), [skill]);
    assert!(!exists(&f.on_box1(&[&commands, "sub"])));
    assert!(warned.0.borrow().iter().any(|line| line.contains("closed to orq-agent")));
    sync.close().await.unwrap();
}

/// Makes the box refuse (EACCES) the calls `refuses` names; `f.box1.request.replace` with what it returns allows them again.
macro_rules! refuse {
    ($f:expr, $refuses:expr) => {{
        let request = $f.box1.request.borrow().clone();
        let (allowed, refuses) = (request.clone(), $refuses);
        $f.box1.request.replace(Rc::new(move |method, params, options| {
            if params["path"].as_str().is_some_and(|path| refuses(&method, path)) {
                return Box::pin(async { Err(rt::Error::new("permission denied").with_code("EACCES")) });
            }
            request(method, params, options)
        }));
        allowed
    }};
}

/// a removal or a dir the box refuses holds up nothing else, and the next pass tries again
#[rt::test]
async fn a_refused_removal_holds_up_nothing_else() {
    let f = fixture();
    let warned = warnings();
    let logger = warned.clone();
    let sync = f.make_with(|options| options.logger = Some(logger));
    ensure(&sync, "b1", &f.scope).await;
    let (rules, agents, new) = (join(&[&f.home, "CLAUDE.md"]), join(&[&f.home, "agents"]), join(&[&f.system, "commands", "new.md"]));
    let (kept, unmade) = (rules.clone(), agents.clone());
    let allowed = refuse!(f, move |method: &str, path: &str| (method == "fs.rm" && path == kept) || (method == "fs.mkdir" && path == unmade));
    rm(&rules);
    mkdir(&agents);
    put(&new, "New.\n");
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(read(&f.box1.local(&new)), "New.\n", "the roots after it are synced");
    assert!(exists(&f.box1.local(&rules)));
    assert!(warned.0.borrow().iter().any(|line| line.contains(&format!("removing {rules} failed: permission denied"))));
    f.box1.request.replace(allowed);
    ensure(&sync, "b1", &f.scope).await;
    assert!(!exists(&f.box1.local(&rules)));
    assert!(exists(&f.box1.local(&agents)));
    sync.close().await.unwrap();
}

/// an account home closed to the box's agent is left alone, and the other roots still sync
#[rt::test]
async fn a_closed_account_home_is_left_alone() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let below = format!("{}/", f.home);
    let allowed = refuse!(f, move |_: &str, path: &str| path.starts_with(&below));
    let (rules, new) = (join(&[&f.home, "CLAUDE.md"]), join(&[&f.system, "commands", "new.md"]));
    rm(&rules);
    put(&new, "New.\n");
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(read(&f.box1.local(&new)), "New.\n");
    assert!(exists(&f.box1.local(&rules)));
    assert!(is_link(&f.on_box1(&[&f.home, "skills"])), "its links stay links");
    f.box1.request.replace(allowed);
    ensure(&sync, "b1", &f.scope).await;
    assert!(!exists(&f.box1.local(&rules)));
    sync.close().await.unwrap();
}

/// a host file that grows past the size cap keeps the box's copy
#[rt::test]
async fn oversized_host_file_is_no_deletion() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let rules = join(&[&f.home, "CLAUDE.md"]);
    let box_rules = f.box1.local(&rules);
    rt::fs::truncate(&rules, MAX_SYNC_FILE_BYTES + 1).await.unwrap();
    sync.watch("b1", &f.scope).unwrap();
    sync.host_changed("b1").await.unwrap();
    sync.idle(None).await.unwrap();
    assert_eq!(read(&box_rules), "# Global rules\n");
    // A box edit of it is no "added" file whose approval would replace the host's.
    put(&box_rules, "edited in the box\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(read(&box_rules), "edited in the box\n");
    assert_eq!(f.published_count(), 0);
    // Grown while its card waits: neither decision touches a copy, and the answer says why.
    let settings = join(&[&f.home, ".claude.json"]);
    let box_settings = f.box1.local(&settings);
    let edited = json!({ "mcpServers": { "fs": { "command": "fs-mcp" } } }).to_string();
    put(&box_settings, &edited);
    sync.turn_ended("b1", "t2").await.unwrap();
    let card = f.pending_set();
    rt::fs::truncate(&settings, MAX_SYNC_FILE_BYTES + 1).await.unwrap();
    for decision in [BoxConfigChangeDecision::Approve, BoxConfigChangeDecision::Deny] {
        let error = sync.decide(&card.id, decision).await.unwrap_err();
        let error = error.downcast_ref::<BoxSyncError>().unwrap();
        assert!(error.message.contains("is larger than"), "{}", error.message);
    }
    assert_eq!(read(&box_settings), edited);
    sync.close().await.unwrap();
}

/// what a host walk leaves out at the file cap is reported as unknown, not as absent
#[rt::test]
async fn file_cap_is_reported_as_unknown() {
    let f = fixture();
    // One dir of files seen through many links: the cap counts paths.
    let shared = join(&[&f.base, "shared"]);
    for index in 0..200 {
        put(&join(&[&shared, &format!("{index:03}.md")]), "x");
    }
    let agents = join(&[&f.home, "agents"]);
    mkdir(&agents);
    let links = MAX_SYNC_FILES_PER_ROOT / 200;
    for index in 0..=links {
        fs::symlink(&shared, &join(&[&agents, &format!("{index:03}")])).unwrap();
    }
    let rule = sync_rule_for(SyncAgent::Claude, SyncRootKind::Account);
    let tree = walk_host(&f.home, &rule, &[], HostWalkOptions { mirror_link: Some(Rc::new(|name, _, _| name == "skills")) }).await;
    assert_eq!(tree.files.len(), MAX_SYNC_FILES_PER_ROOT);
    assert!(tree.files.contains_key(&join(&[&f.home, "CLAUDE.md"])), "sorted before the cap");
    for path in [join(&[&agents, &format!("{links:03}")]), join(&[&f.home, "plugins"]), join(&[&f.home, "settings.json"])] {
        assert!(tree.unreadable.contains(&path), "{path}");
    }
    assert!(tree.links.contains_key("skills"), "a mirrored link adds no files: still listed");
    assert!(host_file_at(&f.home, &rule, &join(&[&f.home, "settings.json"]), &[]).await.unwrap().is_some());
}

/// a host write the disk has no room for fails and leaves the file as it was (this test runs itself again in a process whose files may
/// not grow past a few KiB: the write that crosses the limit is cut short without an error)
#[rt::test]
async fn host_write_without_room() {
    const LIMITED: &str = "ORQ_HOST_WRITE_TEST_LIMITED";
    let mut env = rt::process::env();
    if env.insert(LIMITED.into(), "1".into()).is_none() {
        let this = format!("{}::host_write_without_room", module_path!().split_once("::").unwrap().1);
        let args = ["-c", r#"trap "" XFSZ; ulimit -f 12; exec "$0" --exact "$1""#, &rt::process::exec_path(), &this];
        let ran = rt::process::exec_file_sync("sh", &args, rt::process::SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap();
        assert!(ran.contains("1 passed"), "{ran}");
        return;
    }
    let dir = temp_dir("orq-host-write-");
    let target = join(&[&dir, "config.json"]);
    put(&target, "before");
    let error = write_host_file_atomic(&target, vec![b'a'; 100_000].into(), 0o600).await.unwrap_err();
    assert_eq!(error.code(), Some("EFBIG"));
    assert_eq!(read(&target), "before");
    assert_eq!(fs::readdir(&dir).unwrap(), ["config.json"], "no temp file is left");
    write_host_file_atomic(&target, "after".into(), 0o600).await.unwrap();
    assert_eq!(read(&target), "after");
}

/// a large box file is applied only with the exact bytes its card was made of
#[rt::test]
async fn large_file_exact_bytes() {
    let f = fixture();
    // A box that lies about a file it changed after the card: its hash tool keeps answering the old hash.
    let first_hash: Rc<RefCell<IndexMap<String, Option<String>>>> = Rc::default();
    let lying: BoxHasher = Rc::new(move |connection, items, signal| {
        let first_hash = first_hash.clone();
        Box::pin(async move {
            let hashes = exec_box_hasher(connection, items.clone(), signal).await?;
            let answer = |(item, hash): (BoxHashItem, Option<String>)| {
                if item.path.contains("lies") { first_hash.borrow_mut().entry(item.path).or_insert(hash).clone() } else { hash }
            };
            Ok(items.into_iter().zip(hashes).map(answer).collect())
        })
    });
    let sync = f.make_with(|options| options.hasher = Some(lying));
    ensure(&sync, "b1", &f.scope).await;
    let box_assets = f.on_box1(&[&f.home, "skills", "assets"]);
    let assets = join(&[&f.system, "skills", "assets"]);
    let big = vec![b'a'; 1536 * 1024];

    // Honest: approved and written as it is.
    put(&join(&[&box_assets, "honest.bin"]), &big);
    sync.turn_ended("b1", "t1").await.unwrap();
    let honest = sync.get_change(&f.pending_set().id).await.unwrap();
    assert!(honest.files[0].diff.contains("too large"));
    sync.decide(&honest.id, BoxConfigChangeDecision::Approve).await.unwrap();
    assert!(fs::read_file(&join(&[&assets, "honest.bin"])).unwrap() == big);

    // Swapped after the card: never written, and the card is not approved. A file beside it that could be written is.
    put(&join(&[&box_assets, "lies.bin"]), &big);
    put(&join(&[&box_assets, "small.md"]), "small\n");
    sync.turn_ended("b1", "t2").await.unwrap();
    let card = f.pending_set();
    put(&join(&[&box_assets, "lies.bin"]), vec![b'e'; big.len()]);
    let error = sync.decide(&card.id, BoxConfigChangeDecision::Approve).await.unwrap_err();
    let error = error.downcast_ref::<BoxSyncError>().unwrap();
    assert_eq!(error.code, "BOX_SYNC_FAILED");
    assert!(error.message.contains("lies.bin") && !error.message.contains("small.md"), "{}", error.message);
    assert!(!exists(&join(&[&assets, "lies.bin"])), "other bytes than the approved ones never reach the host");
    assert_eq!(sorted(fs::readdir(&assets).unwrap()), ["honest.bin", "small.md"], "and no temp file is left");
    let changes = sync.list_changes().await.unwrap();
    assert_eq!(changes.iter().find(|change| change.id == card.id).unwrap().state, BoxConfigChangeState::Pending);
    // The box's file is the approved one again: the same card can be approved.
    put(&join(&[&box_assets, "lies.bin"]), &big);
    assert_eq!(sync.decide(&card.id, BoxConfigChangeDecision::Approve).await.unwrap().state, BoxConfigChangeState::Approved);
    assert!(fs::read_file(&join(&[&assets, "lies.bin"])).unwrap() == big);
    sync.close().await.unwrap();
}

/// a nested permission or env change in settings.json is executable on the card
#[rt::test]
async fn permission_change_is_executable() {
    let f = fixture();
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let box_settings = f.on_box1(&[&f.home, "settings.json"]);
    let mut settings = read_json(&box_settings);
    settings["permissions"] = json!({ "defaultMode": "bypassPermissions" });
    put(&box_settings, rt::json::stringify_pretty(&settings, 2));
    sync.turn_ended("b1", "t1").await.unwrap();
    assert!(f.pending_set().files[0].executable);
    sync.close().await.unwrap();
}

/// ensureSynced refuses a box that is not connected
#[rt::test]
async fn refuses_disconnected_box() {
    let f = fixture();
    let sync = f.make();
    f.box1.set_connected(false);
    let error = sync.ensure_synced("b1", &f.scope, AbortSignal::never(), BoxEnsureSyncedOptions::default()).await.unwrap_err();
    assert_eq!(error.downcast_ref::<BoxSyncError>().unwrap().code, "BOX_NOT_READY");
    sync.close().await.unwrap();
}

// Bulk pushes, mirrored links, the plugin cache, progress

/// `count` files under `<home>/agents` (a real dir of the account), and one executable script.
fn many_agents(home: &str, count: usize) -> Vec<String> {
    let mut paths = Vec::new();
    for index in 0..count {
        let path = join(&[home, "agents", &format!("group-{}", index % 7), &format!("agent-{index}.md")]);
        put(&path, format!("# Agent {index}\n{}\n", "x".repeat(index * 13)));
        paths.push(path);
    }
    let script = join(&[home, "agents", "bin", "run.sh"]);
    put_mode(&script, "#!/bin/sh\necho run\n", 0o755);
    paths.push(script);
    paths
}

/// a big first sync goes as one gzipped tar per root: modes kept, baseline right, a second pass sends and hashes nothing
#[rt::test]
async fn bulk_first_sync() {
    let f = fixture();
    let paths = many_agents(&f.home, 60);
    // A hasher that records what it is asked to hash (a pass that trusts its baseline asks for nothing).
    let hashed: Rc<RefCell<Vec<String>>> = Rc::default();
    let asked = hashed.clone();
    let hasher: BoxHasher = Rc::new(move |connection, items, signal| {
        asked.borrow_mut().extend(items.iter().map(|item| item.path.clone()));
        exec_box_hasher(connection, items, signal)
    });
    let progress: Rc<RefCell<Vec<BoxSyncProgress>>> = Rc::default();
    let sync = f.make_with(|options| {
        options.bulk_min_files = Some(16);
        options.hasher = Some(hasher);
    });
    let steps = progress.clone();
    let options = BoxEnsureSyncedOptions { on_progress: Some(Rc::new(move |step| steps.borrow_mut().push(step))) };
    sync.ensure_synced("b1", &f.scope, AbortSignal::never(), options).await.unwrap();

    let home_tars: Vec<_> = f.box1.tars.borrow().iter().filter(|entry| entry.path == f.home).cloned().collect();
    assert_eq!(home_tars.len(), 1, "the account root's files went as one stream");
    assert_eq!(home_tars[0].compression, Some(BoxTarCompression::Gzip));
    for path in &paths {
        assert_eq!(read(&f.box1.local(path)), read(path));
        assert!(!f.box1.writes.borrow().contains(path), "not also sent one by one");
    }
    assert_eq!(exec_bits(&f.on_box1(&[&f.home, "agents", "bin", "run.sh"])), 0o111, "exec bits survive");
    assert_eq!(progress.borrow()[0], BoxSyncProgress { root: f.home.clone(), done: 0, total: 0 }, "comparing first");
    let ended = progress.borrow().iter().any(|step| step.total >= paths.len() as i64 && step.done == step.total);
    assert!(ended, "progress reached the end of the bulk push");

    let writes = write_count(&f.box1);
    let tars = f.box1.tars.borrow().len();
    hashed.borrow_mut().clear();
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(write_count(&f.box1), writes, "nothing sent file by file");
    assert_eq!(f.box1.tars.borrow().len(), tars, "nothing sent in bulk");
    assert_eq!(*hashed.borrow(), Vec::<String>::new(), "every box file matched its baseline's size and mtime");

    // A box edit after the bulk push is still a box change.
    put(&f.box1.local(&paths[3]), "edited in the box\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(paths_of(&f.pending_set()), [paths[3].clone()]);
    sync.close().await.unwrap();
}

/// a box that cannot inflate gets a plain tar; one whose tar-write fails gets the files one by one
#[rt::test]
async fn tar_fallbacks() {
    let f = fixture();
    let paths = many_agents(&f.home, 30);
    let warnings = warnings();
    let original = f.box1.write_tar.borrow().clone();
    let seen: Rc<RefCell<Vec<Option<BoxTarCompression>>>> = Rc::default();
    let log = seen.clone();
    *f.box1.write_tar.borrow_mut() = Rc::new(move |path, tar, options| {
        log.borrow_mut().push(options.compression);
        if options.compression == Some(BoxTarCompression::Gzip) {
            tar.resume();
            return Box::pin(async { Err(rt::Error::new("TAR_FAILED: tar: Archive is compressed. Use -z option")) });
        }
        original(path, tar, options)
    });
    let logger = warnings.clone();
    let sync = f.make_with(|options| {
        options.bulk_min_files = Some(16);
        options.logger = Some(logger);
    });
    ensure(&sync, "b1", &f.scope).await;
    let warned = |text: &str| warnings.0.borrow().iter().any(|message| message.contains(text));
    assert_eq!(seen.borrow()[0], Some(BoxTarCompression::Gzip));
    assert!(seen.borrow().len() >= 2 && seen.borrow()[1..].iter().all(Option::is_none), "plain from then on");
    for path in &paths {
        assert_eq!(read(&f.box1.local(path)), read(path));
    }
    assert!(warned("sending it plain"));

    // Another box whose tar-write fails outright: file by file, and the baseline still holds.
    *f.box2.write_tar.borrow_mut() = Rc::new(|_, tar, _| {
        tar.resume();
        Box::pin(async { Err(rt::Error::new("UNKNOWN channel kind")) })
    });
    ensure(&sync, "b2", &f.scope).await;
    for path in &paths {
        assert_eq!(read(&f.box2.local(path)), read(path));
        assert!(f.box2.writes.borrow().contains(path));
    }
    assert_eq!(exec_bits(&f.box2.local(&join(&[&f.home, "agents", "bin", "run.sh"]))), 0o111);
    assert!(warned("one by one"));
    let writes = write_count(&f.box2);
    ensure(&sync, "b2", &f.scope).await;
    assert_eq!(write_count(&f.box2), writes, "a second pass sends nothing");
    sync.close().await.unwrap();
}

/// Another Claude account home linking the fixture's shared dirs.
fn second_home(f: &Fixture, id: &str) -> (String, BoxSyncScope) {
    let home = join(&[&f.appdir, "daemon", "agent-accounts", "claude", id, "home"]);
    mkdir(&home);
    fs::symlink(&join(&[&f.system, "skills"]), &join(&[&home, "skills"])).unwrap();
    fs::symlink(&join(&[&f.system, "commands"]), &join(&[&home, "commands"])).unwrap();
    put(&join(&[&home, "CLAUDE.md"]), format!("# {id}\n"));
    let scope = BoxSyncScope { agent: SyncAgent::Claude, config_roots: vec![home.clone()], thread_id: Some("t1".to_owned()) };
    (home, scope)
}

/// a dir every account home links to is sent once per box, and a box change under it is one change, approved once
#[rt::test]
async fn shared_dir_once() {
    let f = fixture();
    let (home2, scope2) = second_home(&f, "a2");
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    ensure(&sync, "b1", &scope2).await;
    ensure(&sync, "b2", &f.scope).await;
    sync.watch("b1", &f.scope).unwrap();
    sync.watch("b1", &scope2).unwrap();
    sync.watch("b2", &f.scope).unwrap();
    sync.idle(None).await.unwrap();

    let shared = join(&[&f.system, "skills", "review", "SKILL.md"]);
    let per_account = [format!("{}/skills/", f.home), format!("{home2}/skills/")];
    let writes = f.box1.writes.borrow().clone();
    assert_eq!(writes.iter().filter(|path| **path == shared).count(), 1, "the shared skill went to box 1 once");
    assert!(!writes.iter().any(|path| per_account.iter().any(|dir| path.starts_with(dir))), "never per account");
    for home in [&f.home, &home2] {
        assert_eq!(fs::realpath(&f.on_box1(&[home, "skills"])).unwrap(), f.on_box1(&[&f.system, "skills"]));
        assert_eq!(read(&f.on_box1(&[home, "skills", "review", "SKILL.md"])), REVIEW);
    }

    // Account 2's CLI adds a skill (through its link): one file, at the shared path.
    let made = "---\nname: made\n---\nIn the box.\n";
    let host_made = join(&[&f.system, "skills", "made", "SKILL.md"]);
    sync.turn_started("b1", "t1").unwrap();
    put(&f.on_box1(&[&home2, "skills", "made", "SKILL.md"]), made);
    sync.turn_ended("b1", "t1").await.unwrap();
    let set = f.pending_set();
    assert_eq!(paths_of(&set), [host_made.clone()]);
    sync.decide(&set.id, BoxConfigChangeDecision::Approve).await.unwrap();
    assert_eq!(read(&host_made), made);
    sync.idle(None).await.unwrap();
    assert_eq!(read(&f.box2.local(&join(&[&f.home, "skills", "made", "SKILL.md"]))), made, "and box 2 got it");
    sync.turn_ended("b1", "t2").await.unwrap();
    assert_eq!(pending_count(&sync).await, 0, "nothing left over");
    sync.close().await.unwrap();
}

/// a link into a denied place is never mirrored nor synced; a link that stops being one becomes a real dir in the box
#[rt::test]
async fn denied_link_and_unlinked_dir() {
    let f = fixture();
    let secret_dir = secret_files_dir(&f.appdir);
    let denied = join(&[&secret_dir, "skills"]);
    put(&join(&[&denied, "x", "SKILL.md"]), "DENIED-CONTENT");
    let (home3, scope3) = second_home(&f, "a3");
    rm(&join(&[&home3, "skills"]));
    fs::symlink(&denied, &join(&[&home3, "skills"])).unwrap();
    let sync = f.make();
    ensure(&sync, "b1", &scope3).await;
    assert!(!exists(&f.on_box1(&[&home3, "skills"])), "no link, no copy");
    assert!(!exists(&f.box1.local(&denied)));
    let named = f.box1.calls.borrow().iter().any(|call| rt::json::stringify(&call.params).contains(&secret_dir));
    assert!(!named, "the denied dir is never named to the box");

    // The fixture's account: `commands` stops being a link (the host made it a real dir).
    ensure(&sync, "b1", &f.scope).await;
    let box_commands = f.on_box1(&[&f.home, "commands"]);
    assert!(is_link(&box_commands));
    rm(&join(&[&f.home, "commands"]));
    put(&join(&[&f.home, "commands", "own.md"]), "Own.\n");
    ensure(&sync, "b1", &f.scope).await;
    assert!(is_dir(&box_commands), "a real dir in the box now");
    assert_eq!(fs::readdir(&box_commands).unwrap(), ["own.md"]);
    assert_eq!(read(&f.on_box1(&[&f.system, "commands", "ship.md"])), "Ship it.\n", "the shared copy was not written through");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(f.published_count(), 0, "no change set");
    sync.close().await.unwrap();
}

/// a box synced while links were materialized: its per-account copy becomes the shared copy, with its baseline
#[rt::test]
async fn materialized_copy_becomes_shared() {
    let f = fixture();
    // A box that could not make links (and so an older daemon's box): shared dirs copied per account.
    let request = f.box1.request.borrow().clone();
    let plain = request.clone();
    *f.box1.request.borrow_mut() = Rc::new(move |method, params, options| {
        if method == "fs.symlink" {
            return Box::pin(async { Err(rt::Error::new("EPERM: operation not permitted")) });
        }
        plain(method, params, options)
    });
    let old = f.make();
    ensure(&old, "b1", &f.scope).await;
    let box_skills = f.on_box1(&[&f.home, "skills"]);
    assert!(is_dir(&box_skills), "materialized");
    old.close().await.unwrap();
    *f.box1.request.borrow_mut() = request;

    let sync = f.make();
    let writes = write_count(&f.box1);
    ensure(&sync, "b1", &f.scope).await;
    assert!(is_link(&box_skills));
    assert_eq!(read(&f.on_box1(&[&f.system, "skills", "review", "SKILL.md"])), REVIEW);
    // A new service writes the managed hook script once again; the synced files are not sent.
    let hook_script = join(&[&f.appdir, "daemon", "hooks", "agent-hook.sh"]);
    let sent: Vec<String> = f.box1.writes.borrow()[writes..].iter().filter(|path| **path != hook_script).cloned().collect();
    assert_eq!(sent, Vec::<String>::new(), "the copy moved: nothing sent again");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(f.published_count(), 0, "the moved copy matches its baseline: no change set");
    sync.close().await.unwrap();
}

/// The fixture's `plugins` with two versions of a plugin, a temp clone, in-use markers and a marketplace: `(plugins, cache)`.
fn plugin_layout(f: &Fixture) -> (String, String) {
    let plugins = join(&[&f.home, "plugins"]);
    let cache = join(&[&plugins, "cache"]);
    put(&join(&[&cache, "m", "p", "1.0", "skills", "a", "SKILL.md"]), "p 1.0\n");
    put(&join(&[&cache, "m", "p", "1.0", ".in_use", "3010287"]), "");
    put(&join(&[&cache, "m", "p", "0.9", "skills", "a", "SKILL.md"]), "p 0.9 (old)\n");
    put(&join(&[&cache, "temp_git_1791328646189_oneqrz", "README.md"]), "temp\n");
    put(&join(&[&plugins, "marketplaces", "m", ".claude-plugin", "marketplace.json"]), r#"{"name":"m"}"#);
    put(&join(&[&plugins, "marketplaces", "m", ".github", "workflows", "ci.yml"]), "on: push\n");
    let known = r#"{"m":{"source":{"source":"github","repo":"o/m"},"lastUpdated":"2026-10-01"}}"#;
    put(&join(&[&plugins, "known_marketplaces.json"]), known);
    put(&join(&[&plugins, "installed_plugins.json"]), installed(&cache, &[("p", "1.0")]));
    (plugins, cache)
}
/// An `installed_plugins.json` with these `(name, version)` of marketplace `m`.
fn installed(cache: &str, entries: &[(&str, &str)]) -> String {
    let install = |(name, version): &(&str, &str)| {
        (format!("{name}@m"), json!([{ "scope": "user", "installPath": join(&[cache, "m", name, version]), "version": version }]))
    };
    rt::json::stringify(&json!({ "version": 2, "plugins": entries.iter().map(install).collect::<Map<String, Value>>() }))
}

/// only installed plugin versions sync: no old versions, temp clones or in-use markers
#[rt::test]
async fn only_installed_plugins() {
    let f = fixture();
    let (_, cache) = plugin_layout(&f);
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(read(&f.on_box1(&[&cache, "m", "p", "1.0", "skills", "a", "SKILL.md"])), "p 1.0\n");
    for absent in ["m/p/0.9", "temp_git_1791328646189_oneqrz", "m/p/1.0/.in_use"] {
        assert!(!exists(&f.on_box1(&[&cache, absent])), "{absent}");
    }
    sync.close().await.unwrap();
}

/// the box CLI's housekeeping (in-use markers, marketplace refresh, an orphaned old version) makes no change set; a real install does
#[rt::test]
async fn box_cli_housekeeping() {
    let f = fixture();
    let (plugins, cache) = plugin_layout(&f);
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    let on_box = |parts: &[&str]| f.on_box1(parts);
    let marketplace = join(&[&plugins, "marketplaces", "m"]);

    // What a box CLI start did: its own in-use marker, the official marketplace refreshed from a snapshot (.gcs-sha added,
    // .github gone), known_marketplaces.json rewritten, a version nothing installed names left behind.
    sync.turn_started("b1", "t1").unwrap();
    put(&on_box(&[&cache, "m", "p", "1.0", ".in_use", "1935"]), "");
    put(&on_box(&[&marketplace, ".gcs-sha"]), "abc123\n");
    rm_tree(&on_box(&[&marketplace, ".github"]));
    put(&on_box(&[&plugins, "known_marketplaces.json"]), r#"{"m":{"source":{"source":"gcs"},"lastUpdated":"2026-10-23"}}"#);
    put(&on_box(&[&cache, "m", "p", "0.8", "old.md"]), "orphan\n");
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(f.published_count(), 0, "no change set");

    // Nor fought: the next pass leaves the box CLI's marketplace as it made it.
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(read(&on_box(&[&marketplace, ".gcs-sha"])), "abc123\n");
    assert!(!exists(&on_box(&[&marketplace, ".github"])));
    assert!(read(&on_box(&[&plugins, "known_marketplaces.json"])).contains("gcs"));
    assert!(exists(&on_box(&[&cache, "m", "p", "1.0", ".in_use", "1935"])));
    // A host change there is still pushed.
    let manifest = join(&[&marketplace, ".claude-plugin", "marketplace.json"]);
    put(&manifest, r#"{"name":"m","v":2}"#);
    ensure(&sync, "b1", &f.scope).await;
    assert_eq!(read(&f.box1.local(&manifest)), r#"{"name":"m","v":2}"#);

    // A real install in the box: its list entry and its new cache dir, in one set.
    sync.turn_started("b1", "t2").unwrap();
    put(&on_box(&[&plugins, "installed_plugins.json"]), installed(&cache, &[("p", "1.0"), ("q", "2.0")]));
    put(&on_box(&[&cache, "m", "q", "2.0", ".claude-plugin", "plugin.json"]), r#"{"name":"q"}"#);
    put_mode(&on_box(&[&cache, "m", "q", "2.0", "hooks", "go.sh"]), "#!/bin/sh\n", 0o755);
    put(&on_box(&[&cache, "m", "q", "2.0", ".in_use", "1935"]), "");
    sync.turn_ended("b1", "t2").await.unwrap();
    let set = f.pending_set();
    let rels = paths_of(&set).iter().map(|path| path[plugins.len() + 1..].to_owned()).collect();
    assert_eq!(sorted(rels), ["cache/m/q/2.0/.claude-plugin/plugin.json", "cache/m/q/2.0/hooks/go.sh", "installed_plugins.json"]);
    sync.decide(&set.id, BoxConfigChangeDecision::Approve).await.unwrap();
    assert_eq!(read(&join(&[&cache, "m", "q", "2.0", ".claude-plugin", "plugin.json"])), r#"{"name":"q"}"#);
    assert!(!exists(&join(&[&cache, "m", "q", "2.0", ".in_use"])), "no box marker reaches the host");
    sync.close().await.unwrap();
}

/// a deleted file is never executable on the card
#[rt::test]
async fn deleted_file_not_executable() {
    let f = fixture();
    put_mode(&join(&[&f.home, "hooks", "old.sh"]), "#!/bin/sh\nexit 0\n", 0o755);
    let sync = f.make();
    ensure(&sync, "b1", &f.scope).await;
    rm(&f.on_box1(&[&f.home, "hooks", "old.sh"]));
    put_mode(&f.on_box1(&[&f.home, "hooks", "new.sh"]), "#!/bin/sh\nexit 1\n", 0o755);
    sync.turn_ended("b1", "t1").await.unwrap();
    let set = f.pending_set();
    let file = |name: &str| set.files.iter().find(|file| file.path == join(&[&f.home, "hooks", name])).unwrap();
    assert_eq!(file("old.sh").change, BoxConfigChangeKind::Deleted);
    assert!(!file("old.sh").executable);
    assert!(file("new.sh").executable);
    sync.close().await.unwrap();
}

/// the project trust Codex adds in a box makes no change set, is never sent back nor to the host; real edits still are
#[rt::test]
async fn codex_box_trust() {
    let f = fixture();
    let codex_home = join(&[&f.appdir, "daemon", "agent-accounts", "codex", "c1", "home"]);
    let config = join(&[&codex_home, "config.toml"]);
    put(
        &config,
        "model = \"gpt\"\n\n[mcp_servers.gh]\ncommand = \"gh-mcp\"\nenv = { GH_TOKEN = \"ghp_mcpsecret\" }\n\n[projects.\"/host/proj\"]\ntrust_level = \"trusted\"\n",
    );
    let scope = BoxSyncScope { agent: SyncAgent::Codex, config_roots: vec![codex_home], thread_id: Some("t1".to_owned()) };
    let sync = f.make();
    ensure(&sync, "b1", &scope).await;
    ensure(&sync, "b2", &scope).await;
    sync.watch("b2", &scope).unwrap();
    sync.idle(None).await.unwrap();
    let box_config = f.box1.local(&config);
    let trust = "\n[projects.\"/w/box-proj\"]\ntrust_level = \"trusted\"\n";

    // Codex trusts the project it runs in: no change set, not undone, nothing written anywhere.
    sync.turn_started("b1", "t1").unwrap();
    put(&box_config, format!("{}{trust}", read(&box_config)));
    sync.turn_ended("b1", "t1").await.unwrap();
    assert_eq!(f.published_count(), 0, "no change set");
    let writes = write_count(&f.box1);
    ensure(&sync, "b1", &scope).await;
    assert_eq!(write_count(&f.box1), writes, "the box's trust is not pushed back");
    assert!(read(&box_config).contains("/w/box-proj"));
    assert!(!read(&config).contains("/w/box-proj"), "the host is untouched");

    // A host edit still reaches the box, which keeps its own trust; then nothing more is sent.
    put(&config, read(&config).replace("model = \"gpt\"", "model = \"gpt-2\""));
    ensure(&sync, "b1", &scope).await;
    let pushed = read(&box_config);
    assert!(pushed.contains("model = \"gpt-2\""));
    assert!(pushed.contains("/w/box-proj") && pushed.contains("/host/proj"));
    assert!(!pushed.contains("ghp_mcpsecret"));
    let after_push = write_count(&f.box1);
    ensure(&sync, "b1", &scope).await;
    assert_eq!(write_count(&f.box1), after_push, "in sync after the push");
    assert_eq!(f.published_count(), 0);

    // Trust next to a new MCP server: one change for the server only; approving it carries no trust.
    sync.turn_started("b1", "t2").unwrap();
    put(&box_config, format!("{pushed}\n[mcp_servers.fs]\ncommand = \"fs-mcp\"\n{}", trust.replace("box-proj", "box-proj-2")));
    sync.turn_ended("b1", "t2").await.unwrap();
    let set = sync.get_change(&f.pending_set().id).await.unwrap();
    assert_eq!(set.files.len(), 1);
    assert!(set.files[0].executable, "an MCP server change runs code");
    assert!(set.files[0].diff.contains("fs-mcp"));
    assert!(!set.files[0].diff.contains("box-proj"), "the card shows no box trust");
    sync.decide(&set.id, BoxConfigChangeDecision::Approve).await.unwrap();
    let host = read(&config);
    assert!(host.contains("command = \"fs-mcp\"") && host.contains("ghp_mcpsecret") && host.contains("/host/proj"));
    assert!(!host.contains("box-proj"), "no box trust reaches the host");
    sync.idle(None).await.unwrap();
    assert!(read(&f.box2.local(&config)).contains("fs-mcp"), "the approved server reaches the other box");
    let after_approve = write_count(&f.box1);
    let sets = f.published_count();
    ensure(&sync, "b1", &scope).await;
    assert_eq!(write_count(&f.box1), after_approve, "the approving box is in sync");
    assert_eq!(f.published_count(), sets);
    assert!(read(&box_config).contains("box-proj-2"));
    sync.close().await.unwrap();
}
