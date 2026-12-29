//! Port of apps/daemon/src/session-profiles/imports.test.ts
//!
//! Filling an Agent Profile end to end at the service level, over temp homes: Import from Global through the REAL Claude adapter (Global left
//! byte for byte as it was), git / zip / md scans through the real import store (a fake `git clone`), copy from another profile, marketplace and Global
//! plugins into the profile's own cache per agent, and export / import of a whole profile. No secret value may appear in any answer or export.
use AgentProfileAgentId::{Claude, Codex, Grok, Opencode};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_1::agent_profile::convert::{ProfileConverterOptions, create_profile_converter};
use orq_agent_profile_1::agent_profile::import::{ProfileImportStore, ProfileImportStoreOptions};
use orq_agent_profile_2::agent_profile::service::{AgentInstallInfo, AgentProfileService, AgentProfileServiceOptions};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::{ClaudeProfileAdapter, ClaudeProfileAdapterDeps};
use orq_agent_profile_import_1::agent_profile::import::git_clone::GitCloneFn;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    PluginFetchSource, PluginSource, PluginSourceLocation, PortableItem, ProfileAdapter, ProfileAdapterContext, ProfileLogger,
};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_agent_profile_infra_1::agent_profile::infra::backups::{ProfileBackups, ProfileBackupsOptions};
use orq_agent_profile_infra_2::agent_profile::infra::stash::{ProfileStash, ProfileStashOptions};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, AgentProfileSnapshot, CreateSessionProfileRequest, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemKind,
    SessionProfileAgentId, SessionProfileAgentScope, SessionProfileDetail, SessionProfileImportResponse, SessionProfileItem, SessionProfileItemDetail,
    SessionProfilePluginSourceType, SessionProfilePluginView,
};
use orq_config_3::config_pkg::{agent_profile_backups_dir, agent_profile_imports_dir, agent_profile_stash_dir, session_profile_dir};
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_3::session_profiles::files::{ZipEntry, build_zip};
use orq_root_3::session_profiles::layout::{ProfileLayout, profile_layout};
use orq_session_profiles_1::session_profiles::store::{ManagedProfileSpec, SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_2::session_profiles::imports::{SessionProfileGlobalConfig, SessionProfileImports, SessionProfileImportsOptions};
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use rt::date::Date;
use rt::fs::{self, CpOptions, MkdirOptions};
use rt::json::{self, Value};
use rt::path::join;
use rt::testing::{TempDir, temp_dir, write};
use rt::{Env, Error, Result, crypto, re};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

const SECRET: &str = "ghp-THE-GLOBAL-SECRET-VALUE";
const HEADER_SECRET: &str = "Bearer HEADER-SECRET-VALUE";

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}
impl rt::console::Logger for Quiet {}

fn now() -> Rc<dyn Fn() -> Date> {
    Rc::new(|| Date::parse("2026-10-18T12:00:00.000Z"))
}

async fn write_json(path: &str, value: Value) {
    write(path, format!("{}\n", json::stringify_pretty(&value, 2)));
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}

async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

async fn assert_file(parts: &[&str]) {
    assert!(fs::stat(&join(parts)).await.unwrap().is_file(), "{parts:?}");
}

/// Every file under `dir` → its sha256 (a Global must come out of an import untouched).
async fn digest_tree(dir: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut pending = vec![String::new()];
    while let Some(rel) = pending.pop() {
        for name in fs::readdir(&join(&[dir, &rel])).await.unwrap() {
            let key = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let path = join(&[dir, &key]);
            let st = fs::lstat(&path).await.unwrap();
            if st.is_directory() {
                pending.push(key);
            } else if st.is_file() {
                out.insert(key, crypto::sha256_hex(fs::read_file(&path).await.unwrap()));
            } else if st.is_symbolic_link() {
                out.insert(key, "symlink".into());
            }
        }
    }
    out
}

fn no_secrets_in(text: &str) {
    assert!(!text.contains(SECRET), "a secret value leaked");
    assert!(!text.contains(HEADER_SECRET), "a header secret leaked");
}
fn no_secrets(value: &impl Serialize) {
    no_secrets_in(&json::stringify(value));
}

/// The refusal, checked against its `code` and what its message says.
#[track_caller]
fn refused<T>(result: Result<T>, code: Option<&str>, says: Option<&rt::Regex>) {
    let Err(error) = result else { panic!("expected {code:?}") };
    let own = error.downcast_ref::<SessionProfileError>().map(|refusal| refusal.code.as_str());
    let theirs = error.downcast_ref::<AgentProfileError>().map(|refusal| refusal.code.as_str());
    if let Some(code) = code {
        assert_eq!(own.or(theirs).or(error.code()), Some(code), "{error}");
    }
    if let Some(says) = says {
        assert!(says.test(&error.message()), "{error}");
    }
}

/// A request as the wire sends it.
fn req<T: DeserializeOwned>(value: Value) -> T {
    json::from_value(value).unwrap()
}

/// Remote repositories the fake clone copies: `url` → a directory.
type Remotes = Rc<RefCell<HashMap<String, String>>>;
/// `(url, ref)` of each clone.
type Clones = Rc<RefCell<Vec<(String, Option<String>)>>>;

fn fake_clone(remotes: Remotes, clones: Clones) -> GitCloneFn {
    Rc::new(move |url, r#ref, dest, _| {
        clones.borrow_mut().push((url.clone(), r#ref));
        let source = remotes.borrow().get(&url).cloned();
        Box::pin(async move {
            let source = source.ok_or_else(|| Error::new(format!("no such repository {url}")))?;
            fs::cp(&source, &dest, CpOptions::new().recursive(true).verbatim_symlinks(true)).await?;
            fs::mkdir(&join(&[&dest, ".git"]), MkdirOptions::new().recursive(true)).await?;
            fs::write_file(&join(&[&dest, ".git", "HEAD"]), "0123456789abcdef0123456789abcdef01234567\n").await
        })
    })
}

struct Harness {
    /// Its real path.
    root: String,
    _dir: TempDir,
    appdir: String,
    home: String,
    claude_dir: String,
    service: Rc<SessionProfileService>,
    store: Rc<SessionProfileStore>,
    remotes: Remotes,
    clones: Clones,
    global: Rc<dyn SessionProfileGlobalConfig>,
    /// Run (once) when the store next mints an id.
    on_new_id: Rc<RefCell<Option<Box<dyn FnOnce()>>>>,
}

type MakeGlobal = Box<dyn FnOnce(Rc<AgentProfileService>) -> Rc<dyn SessionProfileGlobalConfig>>;

async fn harness() -> Harness {
    harness_with(Box::new(|agent_profile| agent_profile)).await
}
async fn harness_with(make_global: MakeGlobal) -> Harness {
    let dir = temp_dir("orq-sp-imports-");
    let root = fs::realpath(dir.path()).await.unwrap();
    let home = join(&[&root, "home"]);
    let claude_dir = join(&[&home, ".claude"]);
    let appdir = join(&[&root, "appdir"]);
    let claude_file = |parts: &[&str]| join(&[&[claude_dir.as_str()], parts].concat());

    // A small Claude Global: a skill with a reference file, commands, an MCP server with a secret, a user hook, instructions, an installed plugin and a
    // local marketplace.
    let review = "---\nname: review\ndescription: Review the diff\nwhen_to_use: On PRs\nallowed-tools: Read\n---\nReview carefully.\n";
    write(&claude_file(&["skills", "review", "SKILL.md"]), review);
    write(&claude_file(&["skills", "review", "references", "checklist.md"]), "- tests\n");
    let pr = "---\ndescription: Open a PR\nargument-hint: <title>\n---\nOpen a PR titled $ARGUMENTS\n";
    write(&claude_file(&["commands", "git", "pr.md"]), pr);
    write(&claude_file(&["CLAUDE.md"]), "# Global rules\n\nBe brief.\n");
    let servers = json!({ "mcpServers": {
        "github": { "type": "stdio", "command": "gh-mcp", "args": ["--stdio"], "env": { "GITHUB_TOKEN": SECRET } },
        "remote": { "type": "http", "url": "https://mcp.example.com/mcp", "headers": { "Authorization": HEADER_SECRET } },
    } });
    write_json(&join(&[&home, ".claude.json"]), servers).await;
    let hook = json!({ "type": "command", "command": "notify-send done", "timeout": 5 });
    write_json(&claude_file(&["settings.json"]), json!({ "hooks": { "Stop": [{ "matcher": "", "hooks": [hook] }] } })).await;
    let installed = claude_file(&["plugins", "cache", "acme", "superpowers", "2.0.0"]);
    let manifest = json!({ "name": "superpowers", "version": "2.0.0", "description": "Core skills" });
    write_json(&join(&[&installed, ".claude-plugin", "plugin.json"]), manifest).await;
    write(&join(&[&installed, "skills", "brainstorm", "SKILL.md"]), "---\nname: brainstorm\ndescription: Think\n---\nBody\n");
    write(&join(&[&installed, "hooks", "start.sh"]), "#!/bin/sh\necho hi\n");
    let plugins = json!({ "superpowers@acme": [{ "scope": "user", "installPath": installed, "version": "2.0.0" }] });
    write_json(&claude_file(&["plugins", "installed_plugins.json"]), json!({ "version": 2, "plugins": plugins })).await;
    let market = claude_file(&["plugins", "marketplaces", "acme"]);
    let catalogue = json!([
        { "name": "local-plug", "description": "Local", "version": "1.1.0", "source": "./plugins/local-plug" },
        { "name": "loose-plug", "source": "./plugins/loose-plug" },
        { "name": "remote-plug", "source": { "source": "github", "repo": "acme/remote-plug" } },
        { "name": "npm-plug", "source": { "source": "npm", "package": "x" } },
        { "name": "root-plug", "version": "", "source": "./" },
    ]);
    write_json(&join(&[&market, ".claude-plugin", "marketplace.json"]), json!({ "name": "acme", "plugins": catalogue })).await;
    let local_plug = json!({ "name": "local-plug", "version": "1.1.0" });
    write_json(&join(&[&market, "plugins", "local-plug", ".claude-plugin", "plugin.json"]), local_plug).await;
    write(&join(&[&market, "plugins", "local-plug", "commands", "go.md"]), "Go.\n");
    write(&join(&[&market, "plugins", "loose-plug", "skills", "s", "SKILL.md"]), "---\nname: s\ndescription: d\n---\n");
    write(&join(&[&market, ".git", "HEAD"]), "fedcba9876543210fedcba9876543210fedcba98\n");
    let known = json!({ "acme": { "source": { "source": "github", "repo": "acme/marketplace" }, "installLocation": market } });
    write_json(&claude_file(&["plugins", "known_marketplaces.json"]), known).await;

    let remote_plug = join(&[&root, "remotes", "remote-plug"]);
    write_json(&join(&[&remote_plug, ".claude-plugin", "plugin.json"]), json!({ "name": "remote-plug", "version": "0.3.0" })).await;
    write(&join(&[&remote_plug, "skills", "r", "SKILL.md"]), "---\nname: r\ndescription: remote\n---\n");
    let remotes: Remotes = Rc::default();
    remotes.borrow_mut().insert("https://github.com/acme/remote-plug.git".into(), remote_plug);

    let context = ProfileAdapterContext {
        homes: resolve_agent_homes(&Env::new(), Some(&home)),
        appdir: appdir.clone(),
        bin: None,
        account_homes: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
        logger: Rc::new(Quiet),
        now: now(),
    };
    let backups = ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(&appdir), now: None });
    let stash = ProfileStash::new(ProfileStashOptions { dir: agent_profile_stash_dir(&appdir), now: None, logger: None });
    let claude: Rc<dyn ProfileAdapter> = Rc::new(ClaudeProfileAdapter::new(context, ClaudeProfileAdapterDeps::new(Rc::new(backups), Rc::new(stash))));
    let work_dir = agent_profile_imports_dir(&appdir);
    let agent_profile = AgentProfileService::new(AgentProfileServiceOptions {
        logger: Some(Rc::new(Quiet)),
        ..AgentProfileServiceOptions::new(
            IndexMap::from([(Claude, claude)]),
            Rc::new(|agent| AgentInstallInfo { installed: agent == Claude, version: None }),
            create_profile_converter(ProfileConverterOptions { temp_root: work_dir.clone() }),
        )
    });
    let clones = Clones::default();
    let clone = fake_clone(remotes.clone(), clones.clone());
    let existing = Rc::new(|_| -> rt::LocalBoxFuture<'static, Result<IndexSet<String>>> { Box::pin(async { Ok(IndexSet::new()) }) });
    let scanner = ProfileImportStore::new(ProfileImportStoreOptions {
        clone: Some(clone.clone()),
        ..ProfileImportStoreOptions::new(work_dir.clone(), existing, Rc::new(Quiet))
    });
    let (n, on_new_id) = (Cell::new(0), Rc::new(RefCell::new(None::<Box<dyn FnOnce()>>)));
    let minted = on_new_id.clone();
    let store = SessionProfileStore::new(SessionProfileStoreOptions {
        appdir: appdir.clone(),
        new_id: Some(Rc::new(move || {
            let run = minted.borrow_mut().take();
            if let Some(run) = run {
                run();
            }
            n.set(n.get() + 1);
            format!("id-{}", n.get())
        })),
        now: Some(now()),
    });
    let global = make_global(agent_profile);
    let imports = SessionProfileImports::new(SessionProfileImportsOptions {
        clone: Some(clone),
        now: Some(now()),
        ..SessionProfileImportsOptions::new(store.clone(), global.clone(), scanner, work_dir)
    });
    let service = SessionProfileService::new(SessionProfileServiceOptions { imports: Some(imports), ..SessionProfileServiceOptions::new(store.clone()) });
    service.init().await.unwrap();
    Harness { root, _dir: dir, appdir, home, claude_dir, service, store, remotes, clones, global, on_new_id }
}

impl Harness {
    fn layout(&self, id: &str) -> ProfileLayout {
        profile_layout(&session_profile_dir(&self.appdir, id).unwrap())
    }
    fn path(&self, parts: &[&str]) -> String {
        join(&[&[self.root.as_str()], parts].concat())
    }
    async fn create(&self, name: &str) -> SessionProfileDetail {
        self.service.create(CreateSessionProfileRequest { name: name.into(), ..Default::default() }).await.unwrap()
    }
    async fn item_id_of(&self, kind: ProfileItemKind, name: &str) -> String {
        let snapshot = self.global.snapshot(Claude).await.unwrap();
        let versioned = format!("{name}@");
        let item = snapshot.items.into_iter().find(|item| item.kind == kind && (item.name == name || item.name.starts_with(&versioned)));
        item.unwrap_or_else(|| panic!("no Global {kind} {name}")).id
    }
    async fn global_hook_id(&self, profile_id: &str) -> String {
        let source = self.service.global_source(profile_id, Claude).await.unwrap();
        source.items.into_iter().find(|item| item.kind.as_str() == "hook").unwrap().id
    }
    async fn import_global(&self, profile_id: &str, request: Value) -> Result<SessionProfileImportResponse> {
        self.service.import_from_global(profile_id, req(request)).await
    }
    async fn take(&self, profile_id: &str, import_id: &str, request: Value) -> Result<SessionProfileImportResponse> {
        self.service.take_scan(profile_id, import_id, req(request)).await
    }
    async fn copy(&self, profile_id: &str, request: Value) -> Result<SessionProfileImportResponse> {
        self.service.copy_from(profile_id, req(request)).await
    }
    async fn add_plugin(&self, profile_id: &str, revision: &str, agent: SessionProfileAgentId, source: Value) -> Result<SessionProfileImportResponse> {
        self.service.add_plugin(profile_id, req(json!({ "revision": revision, "agent": agent, "source": source }))).await
    }
}

fn marketplace(marketplace: &str, plugin: &str) -> Value {
    json!({ "type": "marketplace", "marketplace": marketplace, "plugin": plugin })
}

fn find<'a>(profile: &'a SessionProfileDetail, kind: &str, name: &str) -> Option<&'a SessionProfileItem> {
    profile.items.iter().find(|item| item.kind.as_str() == kind && item.name == name)
}
#[track_caller]
fn by_name<'a>(profile: &'a SessionProfileDetail, kind: &str, name: &str) -> &'a SessionProfileItem {
    find(profile, kind, name).unwrap_or_else(|| panic!("no {kind} {name}"))
}
fn plugin_of(item: &SessionProfileItem) -> &SessionProfilePluginView {
    item.plugin.as_ref().unwrap()
}
fn agents(ids: &[SessionProfileAgentId]) -> SessionProfileAgentScope {
    SessionProfileAgentScope::Agents(ids.to_vec())
}

// Import from Global

/// "copies skills, commands, MCP servers (secrets host-only), hooks, plugins and instructions; Global is untouched"
#[rt::test]
async fn import_from_global_copies_everything_and_leaves_global_untouched() {
    let h = harness().await;
    let before = digest_tree(&h.home).await;
    let profile = h.create("Dev").await;

    let source = h.service.global_source(&profile.id, Claude).await.unwrap();
    no_secrets(&source);
    assert!(source.installed);
    assert!(source.instructions.exists);
    for kind in ["skill", "command", "mcp", "hook", "plugin"] {
        assert!(source.items.iter().any(|item| item.kind.as_str() == kind), "{kind}");
    }
    assert!(source.items.iter().any(|item| item.kind.as_str() == "plugin" && item.name == "superpowers"));

    let ids = [
        h.item_id_of(ProfileItemKind::Skill, "review").await,
        h.item_id_of(ProfileItemKind::Command, "git/pr").await,
        h.item_id_of(ProfileItemKind::Mcp, "github").await,
        h.item_id_of(ProfileItemKind::Mcp, "remote").await,
        source.items.iter().find(|item| item.kind.as_str() == "hook").unwrap().id.clone(),
        h.item_id_of(ProfileItemKind::Plugin, "superpowers").await,
    ];
    let request = json!({ "revision": profile.revision, "agent": "claude", "itemIds": ids, "instructions": "replace" });
    let result = h.import_global(&profile.id, request).await.unwrap();
    no_secrets(&result);
    assert_eq!(result.item_ids.len(), 6);
    assert_eq!(result.profile.revision, "2");
    assert!(result.profile.has_instructions);

    let skill = by_name(&result.profile, "skill", "review");
    assert_eq!(skill.agents, SessionProfileAgentScope::All);
    assert_eq!(by_name(&result.profile, "command", "git/pr").agents, SessionProfileAgentScope::All);
    let mcp = by_name(&result.profile, "mcp", "github");
    assert_eq!(mcp.mcp.as_ref().unwrap().env.as_ref().unwrap()[0].key, "GITHUB_TOKEN");
    let hook = result.profile.items.iter().find(|item| item.kind.as_str() == "hook").unwrap();
    assert_eq!(hook.agents, agents(&[Claude]));
    assert_eq!(hook.hook.as_ref().unwrap().command, "notify-send done");
    let plugin = by_name(&result.profile, "plugin", "superpowers");
    assert_eq!(plugin.agents, agents(&[Claude]));
    let view = plugin_of(plugin);
    assert!(view.cached);
    assert_eq!((view.marketplace.as_deref(), view.version.as_deref()), (Some("acme"), Some("2.0.0")));
    assert_eq!(view.source.as_ref().unwrap().r#type, SessionProfilePluginSourceType::Global);

    // On disk: the skill's other file, the plugin root, the secrets file holding the values (0600).
    let layout = h.layout(&profile.id);
    assert_eq!(read(&join(&[&layout.skill_dir(&skill.id), "references", "checklist.md"])).await, "- tests\n");
    assert!(read(&layout.skill_file(&skill.id)).await.contains("when_to_use: On PRs"));
    let cache = layout.plugin_cache_dir(&plugin.id);
    assert_file(&[&cache, ".claude-plugin", "plugin.json"]).await;
    assert_eq!(mode(&join(&[&cache, "hooks", "start.sh"])).await, 0o600);
    let secrets = read(&layout.secrets).await;
    assert!(secrets.contains(SECRET) && secrets.contains(HEADER_SECRET));
    assert_eq!(mode(&layout.secrets).await, 0o600);
    assert_eq!(read(&layout.instructions).await, "# Global rules\n\nBe brief.\n");
    let resolved = h.service.resolve_for_agent(&profile.id, Claude).await.unwrap();
    let github = resolved.mcp_servers.iter().find(|server| server.name == "github").unwrap();
    assert_eq!(github.env.get("GITHUB_TOKEN").map(String::as_str), Some(SECRET));
    assert_eq!(resolved.plugins[0].cache_dir, cache);

    // Read back through every wire path: no value.
    no_secrets(&h.service.get(&profile.id).await.unwrap());
    no_secrets(&h.service.read_item(&profile.id, &mcp.id).await.unwrap());

    // Global is byte for byte what it was.
    assert_eq!(digest_tree(&h.home).await, before);
}

/// "maps frontmatter for a single other agent, appends instructions, and follows the conflict policy"
#[rt::test]
async fn import_from_global_maps_frontmatter_and_follows_the_conflict_policy() {
    let h = harness().await;
    let profile = h.create("Codex only").await;
    let id = profile.id.as_str();
    h.service.write_instructions(id, &profile.revision, "Profile rules.").await.unwrap();
    let skill_id = h.item_id_of(ProfileItemKind::Skill, "review").await;
    let github = h.item_id_of(ProfileItemKind::Mcp, "github").await;
    let request = json!({ "revision": "2", "agent": "claude", "itemIds": [skill_id, github], "agents": ["codex"], "instructions": "append" });
    let first = h.import_global(id, request).await.unwrap();
    assert_eq!(by_name(&first.profile, "skill", "review").agents, agents(&[Codex]));
    let dropped = "review: Dropped frontmatter keys Codex does not use: when_to_use, allowed-tools";
    assert!(first.notes.iter().any(|note| note.contains(dropped)), "{}", first.notes.join(" | "));
    let layout = h.layout(id);
    let text = read(&layout.skill_file(&by_name(&first.profile, "skill", "review").id)).await;
    assert!(!text.contains("when_to_use") && text.contains("description: Review the diff"));
    assert_eq!(read(&layout.instructions).await, "Profile rules.\n\n# Global rules\n\nBe brief.\n");

    // fail → 409, nothing written; skip; keep-both → `-2`; replace keeps one.
    let skill = |revision: &str, extra: Value| {
        let mut request = json!({ "revision": revision, "agent": "claude", "itemIds": [skill_id] });
        json::spread(request.as_object_mut().unwrap(), &extra);
        request
    };
    refused(h.import_global(id, skill(&first.profile.revision, json!({ "agents": ["codex"] }))).await, Some("ITEM_EXISTS"), None);
    let skipped = h.import_global(id, skill(&first.profile.revision, json!({ "agents": "all", "onConflict": "skip" }))).await.unwrap();
    assert!(skipped.notes.join(" ").contains("Skipped the skill \"review\""));
    assert_eq!(skipped.item_ids.len(), 0);
    let both = h.import_global(id, skill(&skipped.profile.revision, json!({ "onConflict": "keep-both" }))).await.unwrap();
    let text2 = read(&layout.skill_file(&by_name(&both.profile, "skill", "review-2").id)).await;
    assert!(text2.starts_with("---\nname: review-2\n"), "{text2}");
    // An identical hook is never kept twice: keep-both skips it.
    let hook_id = h.global_hook_id(id).await;
    let request = json!({ "revision": both.profile.revision, "agent": "claude", "itemIds": [hook_id] });
    let hook1 = h.import_global(id, request).await.unwrap();
    let request = json!({ "revision": hook1.profile.revision, "agent": "claude", "itemIds": [hook_id], "onConflict": "keep-both" });
    let hook2 = h.import_global(id, request).await.unwrap();
    assert_eq!(hook2.profile.items.iter().filter(|item| item.kind.as_str() == "hook").count(), 1);
    assert!(hook2.notes.join(" ").contains("Skipped the hook"));
    let replaced = h.import_global(id, skill(&hook2.profile.revision, json!({ "agents": ["codex"], "onConflict": "replace" }))).await.unwrap();
    assert_eq!(replaced.profile.items.iter().filter(|item| item.name == "review").count(), 1);
    assert!(replaced.notes.join(" ").contains("Replaced the profile's skill \"review\""));

    // A stale revision is a conflict.
    refused(h.import_global(id, skill("1", json!({}))).await, Some("PROFILE_CONFLICT"), None);
}

/// "refuses an agent that is not installed and items that cannot be imported"
#[rt::test]
async fn import_from_global_refuses_a_missing_agent_and_unavailable_items() {
    let h = harness().await;
    let profile = h.create("P").await;
    assert!(!h.service.global_source(&profile.id, Grok).await.unwrap().installed);
    let request = |agent: &str, item: &str| json!({ "revision": "1", "agent": agent, "itemIds": [item] });
    refused(h.import_global(&profile.id, request("grok", "skill:x")).await, Some("AGENT_NOT_INSTALLED"), None);
    refused(h.import_global(&profile.id, request("claude", "skill:nope")).await, Some("INVALID_ITEM"), None);
    let source = h.service.global_source(&profile.id, Claude).await.unwrap();
    let plugin_skill = source.items.iter().find(|item| item.id == "skill:superpowers:brainstorm").unwrap();
    assert!(plugin_skill.unavailable.is_some(), "the installed plugin's skill is shown as unavailable for individual import");
    refused(h.import_global(&profile.id, request("claude", &plugin_skill.id)).await, Some("INVALID_ITEM"), None);
}

// Git / .zip / .md imports

/// "scans a repository: commands stay commands, exists is the profile's, picks land with the chosen scope"
#[rt::test]
async fn a_repository_scan_belongs_to_its_profile_and_is_taken_once() {
    let h = harness().await;
    let repo = h.path(&["remotes", "skills-repo"]);
    write(&join(&[&repo, "skills", "lint", "SKILL.md"]), "---\nname: lint\ndescription: Lint it\n---\nLint.\n");
    write(&join(&[&repo, "skills", "lint", "rules.md"]), "rules\n");
    write(&join(&[&repo, "commands", "git", "ship.md"]), "---\ndescription: Ship\n---\nShip it.\n");
    h.remotes.borrow_mut().insert("https://github.com/acme/skills-repo".into(), repo);
    let profile = h.create("Git").await;
    let mine = json!({ "kind": "skill", "document": { "name": "lint", "frontmatter": { "description": "Mine" }, "body": "" } });
    let added = h.service.create_item(&profile.id, "1", req(mine)).await.unwrap();

    let scan = h.service.scan_git(&profile.id, "https://github.com/acme/skills-repo").await.unwrap();
    let candidate = |name: &str| scan.candidates.iter().find(|candidate| candidate.name == name).unwrap();
    let (lint, ship) = (candidate("lint"), candidate("git/ship"));
    assert!(lint.exists);
    assert_eq!(ship.kind.as_str(), "command");
    assert!(!ship.exists);

    // Another profile cannot take this scan.
    let other = h.create("Other").await;
    let picks = |revision: &str| json!({ "revision": revision, "picks": [ship.r#ref] });
    refused(h.take(&other.id, &scan.import_id, picks("1")).await, Some("IMPORT_NOT_FOUND"), None);

    // A stale revision is refused without using up the scan.
    refused(h.take(&profile.id, &scan.import_id, picks("1")).await, Some("PROFILE_CONFLICT"), None);
    let request = json!({
        "revision": added.profile.revision,
        "picks": [lint.r#ref, ship.r#ref],
        "agents": ["claude", "codex"],
        "onConflict": "keep-both",
    });
    let taken = h.take(&profile.id, &scan.import_id, request).await.unwrap();
    assert_eq!(by_name(&taken.profile, "command", "git/ship").agents, agents(&[Claude, Codex]));
    let lint2 = by_name(&taken.profile, "skill", "lint-2");
    assert_eq!(read(&join(&[&h.layout(&profile.id).skill_dir(&lint2.id), "rules.md"])).await, "rules\n");
    // Single use.
    refused(h.take(&profile.id, &scan.import_id, picks(&taken.profile.revision)).await, Some("IMPORT_NOT_FOUND"), None);
}

fn zip_entry(path: &str, data: impl AsRef<[u8]>, mode: i64) -> ZipEntry {
    ZipEntry { path: path.into(), data: data.as_ref().to_vec(), mode }
}

/// "scans an uploaded .zip and .md; refuses an archive that escapes or carries a symlink"
#[rt::test]
async fn an_upload_is_scanned_and_a_hostile_archive_refused() {
    let h = harness().await;
    let profile = h.create("Zip").await;
    let zip = h.path(&["upload.zip"]);
    let entries = [
        zip_entry("pack/SKILL.md", "---\nname: pack\ndescription: Packed\n---\nBody\n", 0o644),
        zip_entry("commands/hello.md", "Hello\n", 0o644),
    ];
    write(&zip, build_zip(&entries, None).unwrap());
    let scan = h.service.scan_upload(&profile.id, "upload.zip", &zip).await.unwrap();
    let mut found: Vec<_> = scan.candidates.iter().map(|candidate| format!("{}:{}", candidate.kind, candidate.name)).collect();
    found.sort();
    assert_eq!(found, ["command:hello", "skill:pack"]);
    let picks: Vec<_> = scan.candidates.iter().map(|candidate| candidate.r#ref.clone()).collect();
    let taken = h.take(&profile.id, &scan.import_id, json!({ "revision": "1", "picks": picks })).await.unwrap();
    assert_eq!(taken.item_ids.len(), 2);

    let md = h.path(&["deploy.md"]);
    write(&md, "---\ndescription: Deploy\n---\nDeploy.\n");
    let md_scan = h.service.scan_upload(&profile.id, "deploy.md", &md).await.unwrap();
    let found: Vec<_> = md_scan.candidates.iter().map(|candidate| format!("{}:{}", candidate.kind, candidate.name)).collect();
    assert_eq!(found, ["command:deploy"]);

    let evil = h.path(&["evil.zip"]);
    write(&evil, build_zip(&[zip_entry("../evil/SKILL.md", "x", 0o644)], None).unwrap());
    let escapes = re!("leaves the archive|invalid relative path");
    refused(h.service.scan_upload(&profile.id, "evil.zip", &evil).await, Some("IMPORT_FAILED"), Some(escapes));
    let mut link = build_zip(&[zip_entry("s/SKILL.md", "/etc/passwd", 0o777)], None).unwrap();
    // Mark the entry a symlink in its central-directory external attributes.
    let central = link.windows(4).position(|bytes| bytes == [0x50, 0x4b, 0x01, 0x02]).unwrap();
    let attributes = (0o120_777_u32 << 16).to_le_bytes();
    link[central + 38..central + 42].copy_from_slice(&attributes);
    write(&evil, link);
    refused(h.service.scan_upload(&profile.id, "evil.zip", &evil).await, None, Some(re!("symlink")));
}

// Copy from profile

/// "copies items with their files, plugin cache, secret values and scope"
#[rt::test]
async fn copy_from_a_profile_brings_files_caches_secrets_and_scope() {
    let h = harness().await;
    let from = h.create("From").await;
    let ids = [
        h.item_id_of(ProfileItemKind::Skill, "review").await,
        h.item_id_of(ProfileItemKind::Mcp, "github").await,
        h.item_id_of(ProfileItemKind::Plugin, "superpowers").await,
    ];
    let request = json!({ "revision": "1", "agent": "claude", "itemIds": ids, "agents": ["claude", "grok"] });
    let filled = h.import_global(&from.id, request).await.unwrap();
    let boxed = json!({ "kind": "mcp", "mcp": { "name": "boxed", "transport": "stdio", "command": "srv", "runInBox": true } });
    let boxed = h.service.create_item(&from.id, &filled.profile.revision, req(boxed)).await.unwrap();
    let to = h.create("To").await;
    let item_ids: Vec<_> = filled.item_ids.iter().cloned().chain(boxed.item_id).collect();
    let copied = h.copy(&to.id, json!({ "revision": "1", "fromProfileId": from.id, "itemIds": item_ids })).await.unwrap();
    no_secrets(&copied);
    assert_eq!(copied.item_ids.len(), 4);
    let runs_in_box = |name: &str| by_name(&copied.profile, "mcp", name).mcp.as_ref().unwrap().run_in_box;
    assert_eq!([runs_in_box("boxed"), runs_in_box("github")], [Some(true), None]);
    assert_eq!(by_name(&copied.profile, "skill", "review").agents, agents(&[Claude, Grok]));
    let resolved = h.service.resolve_for_agent(&to.id, Claude).await.unwrap();
    assert_eq!(resolved.mcp_servers[0].env.get("GITHUB_TOKEN").map(String::as_str), Some(SECRET));
    assert_file(&[&resolved.plugins[0].cache_dir, ".claude-plugin", "plugin.json"]).await;
    assert_file(&[&resolved.skills[0].dir, "references", "checklist.md"]).await;
    let itself = json!({ "revision": copied.profile.revision, "fromProfileId": to.id, "itemIds": [], "instructions": "append" });
    refused(h.copy(&to.id, itself).await, Some("INVALID_REQUEST"), None);
}

/// "copies one consistent snapshot of the source: an edit of the source during the copy does not tear it"
#[rt::test]
async fn an_edit_of_the_source_during_the_copy_does_not_tear_it() {
    let h = harness().await;
    let from = h.create("From").await;
    let ids = [h.item_id_of(ProfileItemKind::Skill, "review").await, h.item_id_of(ProfileItemKind::Plugin, "superpowers").await];
    let filled = h.import_global(&from.id, json!({ "revision": "1", "agent": "claude", "itemIds": ids })).await.unwrap();
    let to = h.create("To").await;
    // The source's skill and plugin are deleted while the target's import runs (as it mints its first item's id, before it copies any file): the copy
    // must still carry the files as they were when the copy read the source.
    let deleted = Rc::new(Cell::new(false));
    let (done, appdir, from_id) = (deleted.clone(), h.appdir.clone(), from.id.clone());
    let (item_ids, first_revision) = (filled.item_ids.clone(), filled.profile.revision.clone());
    h.on_new_id.replace(Some(Box::new(move || {
        let edit = move || async move {
            let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir, ..Default::default() });
            let mut revision = first_revision;
            for item_id in &item_ids {
                revision = store.delete_item(&from_id, item_id, &revision).await.unwrap().manifest.revision.to_string();
            }
        };
        std::thread::spawn(move || rt::runtime::run(edit())).join().unwrap();
        done.set(true);
    })));
    let copied = h.copy(&to.id, json!({ "revision": "1", "fromProfileId": from.id, "itemIds": filled.item_ids })).await.unwrap();
    assert!(deleted.get());
    assert!(h.service.get(&from.id).await.unwrap().items.is_empty());
    assert_eq!(copied.item_ids.len(), 2);
    let resolved = h.service.resolve_for_agent(&to.id, Claude).await.unwrap();
    assert_eq!(read(&join(&[&resolved.skills[0].dir, "references", "checklist.md"])).await, "- tests\n");
    assert!(read(&join(&[&resolved.skills[0].dir, "SKILL.md"])).await.contains("Review carefully"));
    assert_file(&[&resolved.plugins[0].cache_dir, ".claude-plugin", "plugin.json"]).await;
    // The snapshot is temporary: nothing of it is left in the work dir.
    let left = fs::readdir(&agent_profile_imports_dir(&h.appdir)).await.unwrap_or_default();
    assert!(!left.iter().any(|name| name.starts_with("session-profile-copy")), "{left:?}");
}

// Plugins into the profile's own cache

/// "Claude: a marketplace folder, a catalogue-only plugin given a manifest, and a remote source cloned"
#[rt::test]
async fn claude_plugins_land_in_the_profiles_own_cache() {
    let h = harness().await;
    let profile = h.create("Plugins").await;
    let id = profile.id.as_str();
    let local = h.add_plugin(id, "1", Claude, marketplace("acme", "local-plug")).await.unwrap();
    let item = by_name(&local.profile, "plugin", "local-plug");
    assert_eq!(item.agents, agents(&[Claude]));
    assert_eq!(plugin_of(item).version.as_deref(), Some("1.1.0"));
    let commit = plugin_of(item).source.as_ref().unwrap().commit.as_deref();
    assert_eq!(commit, Some("fedcba9876543210fedcba9876543210fedcba98"));
    let layout = h.layout(id);
    assert_eq!(read(&join(&[&layout.plugin_cache_dir(&item.id), "commands", "go.md"])).await, "Go.\n");

    let loose = h.add_plugin(id, &local.profile.revision, Claude, marketplace("acme", "loose-plug")).await.unwrap();
    let loose_dir = layout.plugin_cache_dir(&by_name(&loose.profile, "plugin", "loose-plug").id);
    let manifest = json::parse(&read(&join(&[&loose_dir, ".claude-plugin", "plugin.json"])).await).unwrap();
    assert_eq!(manifest["name"], "loose-plug");

    let remote = h.add_plugin(id, &loose.profile.revision, Claude, marketplace("acme", "remote-plug")).await.unwrap();
    let remote_item = by_name(&remote.profile, "plugin", "remote-plug");
    assert_eq!(plugin_of(remote_item).version.as_deref(), Some("0.3.0"));
    let url = "https://github.com/acme/remote-plug.git";
    assert_eq!(plugin_of(remote_item).source.as_ref().unwrap().url.as_deref(), Some(url));
    assert_eq!(h.clones.borrow().last(), Some(&(url.to_owned(), None)));
    let files = fs::readdir(&layout.plugin_cache_dir(&remote_item.id)).await.unwrap();
    assert!(!files.iter().any(|name| name == ".git"));

    let revision = remote.profile.revision.as_str();
    let npm = h.add_plugin(id, revision, Claude, marketplace("acme", "npm-plug")).await;
    refused(npm, Some("IMPORT_FAILED"), Some(re!("Install it in Agent config")));
    refused(h.add_plugin(id, revision, Claude, marketplace("acme", "local-plug")).await, Some("ITEM_EXISTS"), None);
    // Claude's account `plugins/` (the Global one) is untouched.
    let cache = join(&[&h.claude_dir, "plugins", "cache"]);
    assert_eq!(fs::readdir(&cache).await.unwrap(), ["acme"]);
    assert_eq!(fs::readdir(&join(&[&cache, "acme"])).await.unwrap(), ["superpowers"]);
}

/// "Claude: what the catalogue entry declares of a plugin is in the manifest of the profile's copy, from its marketplace or from Global"
#[rt::test]
async fn a_catalogue_entrys_own_declarations_are_kept_in_the_copy() {
    let h = harness().await;
    let plugins = join(&[&h.claude_dir, "plugins"]);
    let market = join(&[&plugins, "marketplaces", "acme"]);
    let hook = |command: &str| json!([{ "hooks": [{ "type": "command", "command": command }] }]);
    let with = |base: &Value, patch: Value| {
        let mut all = base.as_object().unwrap().clone();
        all.extend(patch.as_object().unwrap().clone());
        Value::Object(all)
    };
    let declared = json!({ "hooks": { "Stop": hook("entry") }, "mcpServers": { "db": { "command": "db-mcp" } }, "skills": ["./packs/"] });
    let entry = |name: &str, patch: Value| with(&with(&declared, json!({ "name": name, "source": format!("./plugins/{name}") })), patch);
    let catalogue = json!([
        entry("loose-plug", json!({ "strict": false })),
        entry("local-plug", json!({ "commands": "./extra/x.md", "agents": "./more.md" })),
        entry("own-plug", json!({ "strict": false })),
        entry("superpowers", json!({})),
    ]);
    write_json(&join(&[&market, ".claude-plugin", "marketplace.json"]), json!({ "plugins": catalogue })).await;
    let own = json!({ "name": "local-plug", "skills": "./own/", "hooks": { "Stop": hook("own"), "Start": hook("own") } });
    write_json(&join(&[&market, "plugins", "local-plug", ".claude-plugin", "plugin.json"]), own.clone()).await;
    write(&join(&[&market, "plugins", "local-plug", "agents", "lead.md"]), "x");
    let own_plug = with(&own, json!({ "name": "own-plug" }));
    write_json(&join(&[&market, "plugins", "own-plug", ".claude-plugin", "plugin.json"]), own_plug.clone()).await;
    fs::rm(&join(&[&plugins, "cache", "acme", "superpowers", "2.0.0", ".claude-plugin"]), fs::RmOptions::RECURSIVE_FORCE).await.unwrap();

    let profile = h.create("Declared").await;
    let global = json!({ "type": "global", "itemId": h.item_id_of(ProfileItemKind::Plugin, "superpowers").await });
    // With a manifest of its own the entry's paths are added and its hooks replace the same event's; its MCP servers do not apply.
    let merged = json!({
        "name": "local-plug", "version": "fedcba987654", "skills": ["./own/", "./packs/"], "hooks": { "Stop": hook("entry"), "Start": hook("own") },
        "commands": ["./commands/", "./extra/x.md"], "agents": ["./agents/lead.md", "./more.md"]
    });
    let mut revision = "1".to_owned();
    for (name, source, expected) in [
        ("loose-plug", marketplace("acme", "loose-plug"), with(&declared, json!({ "name": "loose-plug", "version": "fedcba987654" }))),
        ("local-plug", marketplace("acme", "local-plug"), merged),
        // A strict: false entry adds nothing to a manifest.
        ("own-plug", marketplace("acme", "own-plug"), own_plug),
        ("superpowers", global, with(&declared, json!({ "name": "superpowers", "version": "2.0.0" }))),
    ] {
        let added = h.add_plugin(&profile.id, &revision, Claude, source).await.unwrap();
        revision.clone_from(&added.profile.revision);
        let cache = h.layout(&profile.id).plugin_cache_dir(&by_name(&added.profile, "plugin", name).id);
        assert_eq!(json::parse(&read(&join(&[&cache, ".claude-plugin", "plugin.json"])).await).unwrap(), expected, "{name}");
    }
}

/// "Claude: of a plugin at its marketplace's root a profile's copy has only the skills the catalogue entry lists"
#[rt::test]
async fn a_root_plugins_copy_has_only_its_listed_skills() {
    let h = harness().await;
    let market = join(&[&h.claude_dir, "plugins", "marketplaces", "acme"]);
    let some = json!({ "name": "some", "source": "./", "strict": false, "skills": ["./skills/a"] });
    write_json(&join(&[&market, ".claude-plugin", "marketplace.json"]), json!({ "plugins": [some] })).await;
    for path in ["skills/a/SKILL.md", "skills/b/SKILL.md", "skills/b/shared.md"] {
        write(&join(&[&market, path]), "x");
    }
    let profile = h.create("Listed").await;
    let added = h.add_plugin(&profile.id, "1", Claude, marketplace("acme", "some")).await.unwrap();
    let cache = h.layout(&profile.id).plugin_cache_dir(&by_name(&added.profile, "plugin", "some").id);
    assert_eq!(fs::readdir(&join(&[&cache, "skills", "a"])).await.unwrap(), ["SKILL.md"]);
    assert_eq!(fs::readdir(&join(&[&cache, "skills", "b"])).await.unwrap(), ["shared.md"]);
    let manifest = json::parse(&read(&join(&[&cache, ".claude-plugin", "plugin.json"])).await).unwrap();
    assert_eq!(manifest["skills"], json!(["./skills/a"]));
    assert_eq!(read(&join(&[&market, "skills", "b", "SKILL.md"])).await, "x", "the marketplace's own files stay");
}

/// "Claude: an event the catalogue entry declares hooks for runs none of the plugin's own hook files in a profile's copy"
#[rt::test]
async fn an_entrys_hooks_replace_those_of_the_plugins_hook_files() {
    let h = harness().await;
    let market = join(&[&h.claude_dir, "plugins", "marketplaces", "acme"]);
    let plugin = join(&[&market, "plugins", "hooked"]);
    let hook = |command: &str| json!([{ "hooks": [{ "type": "command", "command": command }] }]);
    let entry_hooks = json!({ "Stop": hook("entry") });
    let own_hooks = json!({ "Stop": hook("own"), "Start": hook("own") });
    let entry = json!({ "name": "hooked", "source": "./plugins/hooked", "hooks": entry_hooks });
    write_json(&join(&[&market, ".claude-plugin", "marketplace.json"]), json!({ "plugins": [entry] })).await;
    write_json(&join(&[&plugin, ".claude-plugin", "plugin.json"]), json!({ "name": "hooked", "hooks": ["./extra.json", own_hooks] })).await;
    let files = ["hooks/hooks.json", "extra.json"];
    for file in files {
        write_json(&join(&[&plugin, file]), json!({ "description": file, "hooks": own_hooks })).await;
    }
    let profile = h.create("Hooked").await;
    let added = h.add_plugin(&profile.id, "1", Claude, marketplace("acme", "hooked")).await.unwrap();
    let cache = h.layout(&profile.id).plugin_cache_dir(&by_name(&added.profile, "plugin", "hooked").id);
    let read = async |path: String| json::parse(&read(&path).await).unwrap();
    let kept = json!({ "Start": hook("own") });
    let manifest = read(join(&[&cache, ".claude-plugin", "plugin.json"])).await;
    assert_eq!(manifest["hooks"], json!(["./extra.json", kept, entry_hooks]));
    for file in files {
        assert_eq!(read(join(&[&cache, file])).await, json!({ "description": file, "hooks": kept }));
        assert_eq!(read(join(&[&plugin, file])).await["hooks"], own_hooks, "the marketplace's own files stay");
    }
}

/// "a plugin at the root of its marketplace's checkout comes without the checkout's .git, nor does an export hold one"
#[rt::test]
async fn a_checkouts_git_directory_never_enters_a_profile() {
    let h = harness().await;
    let market = join(&[&h.claude_dir, "plugins", "marketplaces", "acme"]);
    write(&join(&[&market, ".git", "config"]), "[remote]\n");
    fs::symlink("HEAD", &join(&[&market, ".git", "ORIG_HEAD"])).await.unwrap();
    // The catalogue alone describes it, then a manifest of its own does.
    for manifest in [false, true] {
        if manifest {
            write_json(&join(&[&market, ".claude-plugin", "plugin.json"]), json!({ "name": "root-plug" })).await;
        }
        let profile = h.create(&format!("Root {manifest}")).await;
        let added = h.add_plugin(&profile.id, "1", Claude, marketplace("acme", "root-plug")).await.unwrap();
        let item = by_name(&added.profile, "plugin", "root-plug");
        let commit = plugin_of(item).source.as_ref().unwrap().commit.as_deref();
        assert_eq!(commit, Some("fedcba9876543210fedcba9876543210fedcba98"));
        let cache = h.layout(&profile.id).plugin_cache_dir(&item.id);
        let mut names = fs::readdir(&cache).await.unwrap();
        names.sort();
        assert_eq!(names, [".claude-plugin", "plugins"]);

        write(&join(&[&cache, ".git", "config"]), "[remote]\n");
        let exported = h.service.export_profile(&profile.id).await.unwrap();
        let zip_path = h.path(&[&exported.file_name]);
        write(&zip_path, &exported.data);
        let entries = read_zip_entries(&zip_path).await;
        assert!(!entries.iter().any(|entry| entry.path.contains(".git/")));
    }
}

/// "a plugin whose catalogue or manifest has a blank version or description is added without it"
#[rt::test]
async fn a_plugin_with_a_blank_version_or_description_is_added_without_it() {
    let h = harness().await;
    let plugins = join(&[&h.claude_dir, "plugins"]);
    let blank = json!({ "name": "root-plug", "version": " ", "description": "" });
    write_json(&join(&[&plugins, "marketplaces", "acme", ".claude-plugin", "plugin.json"]), blank).await;
    let blank = json!({ "name": "superpowers", "description": "" });
    write_json(&join(&[&plugins, "cache", "acme", "superpowers", "2.0.0", ".claude-plugin", "plugin.json"]), blank).await;
    let profile = h.create("Blank").await;
    let added = h.add_plugin(&profile.id, "1", Claude, marketplace("acme", "root-plug")).await.unwrap();
    let item = by_name(&added.profile, "plugin", "root-plug");
    assert_eq!(plugin_of(item).version.as_deref(), Some("fedcba987654"), "the checkout's commit stands in for the version");
    assert_eq!(item.description, None);
    let global = json!({ "type": "global", "itemId": h.item_id_of(ProfileItemKind::Plugin, "superpowers").await });
    let both = h.add_plugin(&profile.id, &added.profile.revision, Claude, global).await.unwrap();
    assert_eq!(by_name(&both.profile, "plugin", "superpowers").description, None);
}

#[derive(Default)]
struct Fixtures {
    codex_cache: String,
    opencode_file: String,
    link_plug: String,
}
/// Claude's real Global, and a fake one for each other agent.
struct OtherAgents {
    claude: Rc<AgentProfileService>,
    fixtures: Rc<RefCell<Fixtures>>,
}
#[async_trait(?Send)]
impl SessionProfileGlobalConfig for OtherAgents {
    async fn snapshot(&self, agent: SessionProfileAgentId) -> Result<AgentProfileSnapshot> {
        let fixtures = self.fixtures.borrow();
        let item = |changes: Value| -> ProfileItem {
            let mut item = json!({
                "kind": "plugin",
                "enabled": true,
                "toggleable": true,
                "deletable": true,
                "source": { "type": "user", "label": "User" },
                "revision": "r",
            });
            json::spread(item.as_object_mut().unwrap(), &changes);
            req(item)
        };
        let items = match agent {
            Claude => {
                drop(fixtures);
                return self.claude.snapshot(agent).await;
            }
            Codex => vec![item(json!({
                "id": "plugin:tools@openai",
                "name": "tools",
                "path": fixtures.codex_cache,
                "meta": { "marketplace": "openai", "version": "1.2.0" },
            }))],
            Opencode => vec![
                item(json!({ "id": "plugin:plugin/notify.js", "name": "notify.js", "path": fixtures.opencode_file, "meta": { "source": "file" } })),
                item(json!({ "id": "plugin:npm-thing", "name": "npm-thing", "meta": { "source": "npm" } })),
            ],
            Grok => Vec::new(),
        };
        Ok(AgentProfileSnapshot { agent, installed: true, revision: "r".into(), items, read_at: "t".into(), ..Default::default() })
    }
    async fn read_item(&self, agent: SessionProfileAgentId, id: &str) -> Result<ProfileItemDetail> {
        self.claude.read_item(agent, id).await
    }
    async fn read_instructions(&self, agent: SessionProfileAgentId) -> Result<ProfileInstructionsResponse> {
        self.claude.read_instructions(agent).await
    }
    async fn export_item(&self, agent: SessionProfileAgentId, id: &str) -> Result<PortableItem> {
        self.claude.export_item(agent, id).await
    }
    async fn plugin_source(&self, agent: SessionProfileAgentId, marketplace: &str, plugin: &str) -> Result<PluginSourceLocation> {
        let found = |source| Ok(PluginSourceLocation { marketplace_dir: None, version: None, entry: None, source });
        if agent == Grok {
            let url = "https://github.com/acme/grok-market.git".to_owned();
            let fetch = PluginFetchSource { url, ref_: Some("main".into()), path: None, catalog_plugin: Some(plugin.into()) };
            return found(PluginSource::Remote { description: "marketplace".into(), fetch: Some(fetch) });
        }
        if agent == Codex && plugin == "linked" {
            return found(PluginSource::Local { dir: self.fixtures.borrow().link_plug.clone() });
        }
        self.claude.plugin_source(agent, marketplace, plugin).await
    }
}

/// "Codex, Grok and OpenCode: version root, a remote marketplace's catalogue, a Global plugin file; symlinks refused"
#[rt::test]
async fn codex_grok_and_opencode_plugins_land_in_the_profiles_own_cache() {
    let fixtures = Rc::new(RefCell::new(Fixtures::default()));
    let shared = fixtures.clone();
    let h = harness_with(Box::new(move |claude| Rc::new(OtherAgents { claude, fixtures: shared }))).await;
    let codex_cache = h.path(&["codex-home", "plugins", "cache", "openai", "tools"]);
    write_json(&join(&[&codex_cache, "1.2.0", ".codex-plugin", "plugin.json"]), json!({ "name": "tools", "version": "1.2.0" })).await;
    write(&join(&[&codex_cache, "1.2.0", "skills", "t", "SKILL.md"]), "---\nname: t\ndescription: d\n---\n");
    write_json(&join(&[&codex_cache, "0.9.0", ".codex-plugin", "plugin.json"]), json!({ "name": "tools", "version": "0.9.0" })).await;
    let grok_repo = h.path(&["remotes", "grok-market"]);
    let catalogue = json!({ "plugins": [{ "name": "gp", "source": "./plugins/gp" }] });
    write_json(&join(&[&grok_repo, ".claude-plugin", "marketplace.json"]), catalogue).await;
    let manifest = json!({ "name": "gp", "version": "4.0.0", "description": "Grok plugin" });
    write_json(&join(&[&grok_repo, "plugins", "gp", ".grok-plugin", "plugin.json"]), manifest).await;
    write(&join(&[&grok_repo, "plugins", "gp", "skills", "g", "SKILL.md"]), "---\nname: g\ndescription: d\n---\n");
    h.remotes.borrow_mut().insert("https://github.com/acme/grok-market.git".into(), grok_repo);
    let opencode_file = h.path(&["oc", "plugin", "notify.js"]);
    write(&opencode_file, "export const Notify = async () => ({});\n");
    let link_plug = h.path(&["linked"]);
    write(&join(&[&link_plug, "real.md"]), "x");
    fs::symlink("/etc/passwd", &join(&[&link_plug, "leak"])).await.unwrap();
    fixtures.replace(Fixtures { codex_cache, opencode_file, link_plug });

    let profile = h.create("Agents").await;
    let id = profile.id.as_str();
    let layout = h.layout(id);
    let global = |item_id: &str| json!({ "type": "global", "itemId": item_id });
    let codex = h.add_plugin(id, "1", Codex, global("plugin:tools@openai")).await.unwrap();
    let tools = by_name(&codex.profile, "plugin", "tools");
    let view = plugin_of(tools);
    assert_eq!((view.marketplace.as_deref(), view.version.as_deref()), (Some("openai"), Some("1.2.0")));
    assert_eq!(tools.agents, agents(&[Codex]));
    let tools_dir = layout.plugin_cache_dir(&tools.id);
    assert_file(&[&tools_dir, ".codex-plugin", "plugin.json"]).await;
    assert_file(&[&tools_dir, "skills", "t", "SKILL.md"]).await;

    let grok = h.add_plugin(id, &codex.profile.revision, Grok, marketplace("grok-market", "gp")).await.unwrap();
    let gp = by_name(&grok.profile, "plugin", "gp");
    assert_eq!(plugin_of(gp).version.as_deref(), Some("4.0.0"));
    assert_eq!(plugin_of(gp).source.as_ref().unwrap().r#ref.as_deref(), Some("main"));
    assert_file(&[&layout.plugin_cache_dir(&gp.id), ".grok-plugin", "plugin.json"]).await;
    assert_eq!(gp.description.as_deref(), Some("Grok plugin"));

    let oc = h.add_plugin(id, &grok.profile.revision, Opencode, global("plugin:plugin/notify.js")).await.unwrap();
    let notify = by_name(&oc.profile, "plugin", "notify.js");
    assert_eq!(fs::readdir(&layout.plugin_cache_dir(&notify.id)).await.unwrap(), ["notify.js"]);
    let revision = oc.profile.revision.as_str();
    refused(h.add_plugin(id, revision, Opencode, global("plugin:npm-thing")).await, None, Some(re!("npm plugin")));
    refused(h.add_plugin(id, revision, Opencode, marketplace("m", "p")).await, None, Some(re!("no marketplaces")));
    refused(h.add_plugin(id, revision, Codex, marketplace("m", "linked")).await, None, Some(re!("symlink")));
    // A refused add leaves no cache slot behind.
    assert_eq!(fs::readdir(&layout.plugins_dir).await.unwrap().len(), 3);
}

// Export and import of a profile

/// "exports a zip without any secret value, and builds a new profile from it"
#[rt::test]
async fn an_export_holds_no_secret_and_builds_a_new_profile() {
    let h = harness().await;
    let request = CreateSessionProfileRequest { name: "Exported".into(), icon: Some("🚀".into()), description: Some("All of it".into()), settings: None };
    let profile = h.service.create(request).await.unwrap();
    let ids = [
        h.item_id_of(ProfileItemKind::Skill, "review").await,
        h.item_id_of(ProfileItemKind::Command, "git/pr").await,
        h.item_id_of(ProfileItemKind::Mcp, "github").await,
        h.item_id_of(ProfileItemKind::Mcp, "remote").await,
        h.global_hook_id(&profile.id).await,
        h.item_id_of(ProfileItemKind::Plugin, "superpowers").await,
    ];
    let request = json!({ "revision": "1", "agent": "claude", "itemIds": ids, "instructions": "replace" });
    let filled = h.import_global(&profile.id, request).await.unwrap();
    let exported = h.service.export_profile(&profile.id).await.unwrap();
    assert_eq!(exported.file_name, "exported.agent-profile.zip");
    let zip_path = h.path(&[&exported.file_name]);
    write(&zip_path, &exported.data);
    for entry in read_zip_entries(&zip_path).await {
        no_secrets_in(&String::from_utf8_lossy(&entry.data));
    }

    let imported = h.service.import_profile(&exported.file_name, &zip_path).await.unwrap();
    no_secrets(&imported);
    assert_ne!(imported.profile.id, profile.id);
    assert_eq!(imported.profile.name, "Exported copy");
    assert_eq!(imported.profile.icon.as_deref(), Some("🚀"));
    assert_eq!(imported.profile.revision, "1");
    assert!(imported.profile.has_instructions);
    let names = |detail: &SessionProfileDetail| {
        let mut names: Vec<_> = detail.items.iter().map(|item| format!("{}:{}:{}", item.kind, item.name, json::stringify(&item.agents))).collect();
        names.sort();
        names
    };
    assert_eq!(names(&imported.profile), names(&filled.profile));
    assert!(imported.notes.join(" ").contains("enter them again for \"github\", \"remote\""));
    let resolved = h.service.resolve_for_agent(&imported.profile.id, Claude).await.unwrap();
    assert_eq!(resolved.skills[0].name, "review");
    assert_file(&[&resolved.skills[0].dir, "references", "checklist.md"]).await;
    assert_file(&[&resolved.plugins[0].cache_dir, ".claude-plugin", "plugin.json"]).await;
    assert_eq!(resolved.mcp_servers, []);
    assert!(resolved.skipped.iter().any(|skip| skip.reason.contains("GITHUB_TOKEN is missing")));
    assert!(fs::stat(&h.layout(&imported.profile.id).secrets).await.is_err());
}

fn json_entry(entries: &[ZipEntry], path: &str) -> Value {
    let entry = entries.iter().find(|entry| entry.path == path).unwrap();
    json::parse(std::str::from_utf8(&entry.data).unwrap()).unwrap()
}

/// "redacts credential-looking URL parts, args and hook command values in an export, and says which"
#[rt::test]
async fn an_export_redacts_what_looks_like_a_credential_and_says_which() {
    let h = harness().await;
    let profile = h.create("Leaky").await;
    let mut revision = profile.revision.clone();
    let args = json!([
        "--token", "tok_ARG_SECRET", "--api-key=key_SECRET", "-e", "GITHUB_TOKEN=ghp_ENV_SECRET", "--env=API_TOKEN=tok2 SECRET", "--password=pw3 SECRET",
        "-e", "PASSWORD=pw4 SECRET", "--verbose", "plain", "--port", "8080",
    ]);
    let command = r#"curl -H "Authorization: Bearer bearer_SECRET" "https://hooks.example.com/x?token=hook_SECRET" --password=pw2_SECRET --retry 2"#;
    let quoted =
        r#"docker run -e "GITHUB_TOKEN=ghp2 SECRET" --env=API_KEY=key2_SECRET img && bash -c 'API_KEY=key3_SECRET run --fast'"#;
    for draft in [
        json!({ "kind": "mcp", "agents": "all", "mcp": { "name": "local", "transport": "stdio", "command": "mcp-server", "args": args } }),
        json!({
            "kind": "mcp",
            "agents": "all",
            "mcp": { "name": "web", "transport": "http", "url": "https://user:pw_SECRET@mcp.example.com/sse?api_key=q_SECRET&team=eng" },
        }),
        json!({ "kind": "hook", "agents": ["claude"], "name": "notify", "hook": { "event": "Stop", "command": command } }),
        json!({ "kind": "hook", "agents": ["claude"], "name": "quoted", "hook": { "event": "Stop", "command": quoted } }),
    ] {
        revision = h.service.create_item(&profile.id, &revision, req(draft)).await.unwrap().profile.revision.clone();
    }
    let exported = h.service.export_profile(&profile.id).await.unwrap();
    let zip_path = h.path(&[&exported.file_name]);
    write(&zip_path, &exported.data);
    let entries = read_zip_entries(&zip_path).await;
    let text = entries.iter().map(|entry| String::from_utf8_lossy(&entry.data)).collect::<Vec<_>>().join("\n");
    let secrets = [
        "tok_ARG_SECRET", "key_SECRET", "ghp_ENV_SECRET", "pw_SECRET", "q_SECRET", "bearer_SECRET", "hook_SECRET", "pw2_SECRET", " SECRET", "key2_SECRET",
        "key3_SECRET",
    ];
    for secret in secrets {
        assert!(!text.contains(secret), "{secret}");
    }
    let manifest = json_entry(&entries, "profile.json");
    let record = |name: &str| manifest["items"].as_array().unwrap().iter().find(|item| item["name"] == name).unwrap();
    let args = json!([
        "--token", "REDACTED", "--api-key=REDACTED", "-e", "GITHUB_TOKEN=REDACTED", "--env=API_TOKEN=REDACTED", "--password=REDACTED", "-e",
        "PASSWORD=REDACTED", "--verbose", "plain", "--port", "8080",
    ]);
    assert_eq!(record("local")["mcp"]["args"], args);
    assert_eq!(record("web")["mcp"]["url"], "https://REDACTED@mcp.example.com/sse?api_key=REDACTED&team=eng");
    let command = r#"curl -H "Authorization: Bearer REDACTED" "https://hooks.example.com/x?token=REDACTED" --password=REDACTED --retry 2"#;
    assert_eq!(record("notify")["hook"]["command"], command);
    let quoted = r#"docker run -e "GITHUB_TOKEN=REDACTED" --env=API_KEY=REDACTED img && bash -c 'API_KEY=REDACTED run --fast'"#;
    assert_eq!(record("quoted")["hook"]["command"], quoted);
    let redacted = json!([
        r#"MCP server "local": its arguments"#,
        r#"MCP server "web": its URL"#,
        r#"hook "notify": its command"#,
        r#"hook "quoted": its command"#,
    ]);
    assert_eq!(json_entry(&entries, "orquester-export.json")["redacted"], redacted);
    // The profile itself is untouched.
    let kept = h.service.get(&profile.id).await.unwrap();
    let web = &by_name(&kept, "mcp", "web").id;
    let SessionProfileItemDetail::Mcp { item, .. } = h.service.read_item(&profile.id, web).await.unwrap() else { panic!("not an MCP server") };
    assert!(item.mcp.unwrap().url.unwrap().contains("q_SECRET"));

    let imported = h.service.import_profile(&exported.file_name, &zip_path).await.unwrap();
    let says = re!(r#"replaced with REDACTED.*MCP server "local": its arguments.*hook "notify": its command"#);
    assert!(says.test(&imported.notes.join(" ")), "{:?}", imported.notes);
}

/// "redacts a credential in every shape a command line or an advanced setting gives it"
#[rt::test]
async fn an_export_redacts_every_shape_of_a_credential() {
    let h = harness().await;
    let profile = h.create("Shapes").await;
    let mut revision = profile.revision.clone();
    let commands = [
        ("(TOKEN=s3cret run)", "(TOKEN=REDACTED run)"),
        ("cd x;TOKEN=s3cret run", "cd x;TOKEN=REDACTED run"),
        (r#"export TOKEN="s3cret"; (run --token s3cret)"#, "export TOKEN=REDACTED; (run --token REDACTED)"),
        ("docker run --env FOO=1,TOKEN=s3cret img", "docker run --env FOO=1,TOKEN=REDACTED img"),
        (r#"TOKEN=x"y s3cret" run "a b""#, r#"TOKEN=REDACTED run "a b""#),
        (r#"run --token x's3cret z' "a b""#, r#"run --token REDACTED "a b""#),
        ("run --token \\\n  s3cret --fast", "run --token \\\n  REDACTED --fast"),
        (r#"curl -d '{"token":"s3cret","n":1}' x"#, r#"curl -d '{"token":"REDACTED","n":1}' x"#),
        (r#"curl -d "{\"token\": \"s3cret\"}" x"#, r#"curl -d "{\"token\": \"REDACTED\"}" x"#),
        (r#"curl -u "user:s3cret x" y"#, r#"curl -u "user:REDACTED" y"#),
        ("curl -su user:s3cret --proxy-user=me:s3cret y", "curl -su user:REDACTED --proxy-user=me:REDACTED y"),
        ("curl 'https://h.test/x?a=1&token=s3cret&team=eng' -u me", "curl 'https://h.test/x?a=1&token=REDACTED&team=eng' -u me"),
    ];
    let args = json!({ "args": ["--token", "s3cret", ["-u", "me:s3cret"], { "apiKey": "s3cret" }, "--port", "80"], "tokens": ["s3cret", ["s3cret"], 1] });
    let hook = |(index, (command, _)): (usize, &(&str, &str))| {
        json!({ "kind": "hook", "agents": ["claude"], "name": format!("h{index}"), "hook": { "event": "Stop", "command": command } })
    };
    let mut drafts: Vec<Value> = commands.iter().enumerate().map(hook).collect();
    let server = json!({ "name": "server", "transport": "stdio", "command": "run", "advanced": args });
    drafts.push(json!({ "kind": "mcp", "agents": "all", "mcp": server }));
    for draft in drafts {
        revision = h.service.create_item(&profile.id, &revision, req(draft)).await.unwrap().profile.revision.clone();
    }
    let exported = h.service.export_profile(&profile.id).await.unwrap();
    let zip_path = h.path(&[&exported.file_name]);
    write(&zip_path, &exported.data);
    let manifest = json_entry(&read_zip_entries(&zip_path).await, "profile.json");
    let record = |name: &str| manifest["items"].as_array().unwrap().iter().find(|item| item["name"] == name).unwrap();
    for (index, (_, redacted)) in commands.iter().enumerate() {
        assert_eq!(record(&format!("h{index}"))["hook"]["command"], *redacted);
    }
    let args = json!({
        "args": ["--token", "REDACTED", ["-u", "me:REDACTED"], { "apiKey": "REDACTED" }, "--port", "80"],
        "tokens": ["REDACTED", ["REDACTED"], 1]
    });
    assert_eq!(record("server")["mcp"]["advanced"], args);
}

/// "imports the export of a profile with thousands of files"
#[rt::test]
async fn an_export_with_thousands_of_files_imports() {
    let h = harness().await;
    let profile = h.create("Big").await;
    let plugin = h.item_id_of(ProfileItemKind::Plugin, "superpowers").await;
    let added = h.add_plugin(&profile.id, "1", Claude, json!({ "type": "global", "itemId": plugin })).await.unwrap();
    let files_of = |detail: &SessionProfileDetail| {
        let cache = h.layout(&detail.id).plugin_cache_dir(&by_name(detail, "plugin", "superpowers").id);
        join(&[&cache, "many"])
    };
    let many = files_of(&added.profile);
    for i in 0..5001 {
        write(&join(&[&many, &format!("{i}.txt")]), "");
    }
    let exported = h.service.export_profile(&profile.id).await.unwrap();
    let zip_path = h.path(&[&exported.file_name]);
    write(&zip_path, &exported.data);
    let imported = h.service.import_profile(&exported.file_name, &zip_path).await.unwrap();
    assert_eq!(fs::readdir(&files_of(&imported.profile)).await.unwrap().len(), 5001);
}

/// "an import never makes a managed profile nor carries the managed-only no-built-in-tools setting; a managed profile is never exported or copied from"
#[rt::test]
async fn an_import_never_makes_a_managed_profile_nor_exports_one() {
    let h = harness().await;
    let profile = h.create("Plain").await;
    let good = h.path(&["plain.zip"]);
    write(&good, h.service.export_profile(&profile.id).await.unwrap().data);
    let mut entries = read_zip_entries(&good).await;
    let mut forged = json_entry(&entries, "profile.json");
    forged["managed"] = "knowledge-indexer".into();
    if !forged["settings"].is_object() {
        forged["settings"] = json!({});
    }
    forged["settings"]["claudeBuiltinTools"] = false.into();
    entries.retain(|entry| entry.path != "profile.json");
    entries.push(zip_entry("profile.json", json::stringify(&forged), 0o644));
    let zip_path = h.path(&["forged.zip"]);
    write(&zip_path, build_zip(&entries, None).unwrap());
    let imported = h.service.import_profile("forged.zip", &zip_path).await.unwrap();
    let listed = h.service.list().await.unwrap().profiles;
    assert!(listed.iter().any(|listed| listed.id == imported.profile.id), "the imported profile is the user's: listed");
    let stored = h.store.read(&imported.profile.id).await.unwrap();
    assert_eq!(stored.manifest.managed, None);
    assert_eq!(json::to_value(&stored.manifest.settings).get("claudeBuiltinTools"), None);

    let managed = ManagedProfileSpec {
        id: "orquester-test-managed".into(),
        managed: "test".into(),
        name: "Indexer".into(),
        description: String::new(),
        settings: req(json!({ "claudeBuiltinTools": false })),
        instructions: "Only the two tools.".into(),
    };
    h.store.ensure_managed(&managed).await.unwrap();
    refused(h.service.export_profile("orquester-test-managed").await, Some("PROFILE_NOT_FOUND"), None);
    let request = json!({ "revision": profile.revision, "fromProfileId": "orquester-test-managed", "itemIds": [] });
    refused(h.copy(&profile.id, request).await, Some("PROFILE_NOT_FOUND"), None);
}

/// "refuses an export that is not exactly one"
#[rt::test]
async fn a_zip_that_is_not_exactly_an_export_is_refused() {
    let h = harness().await;
    let profile = h.create("Strict").await;
    let good = h.path(&["good.zip"]);
    write(&good, h.service.export_profile(&profile.id).await.unwrap().data);
    let manifest_with = |item: Value| {
        let manifest = json!({ "version": 1, "id": "x", "name": "N", "revision": 1, "createdAt": "t", "updatedAt": "t", "items": [item] });
        zip_entry("profile.json", json::stringify(&manifest), 0o644)
    };
    let refusals = [
        (Some(zip_entry("secrets.json", "{}", 0o600)), None, re!("secrets.json\" is not part")),
        (None, Some("orquester-export.json"), re!("orquester-export.json is missing")),
        (Some(zip_entry("skills/ghost/SKILL.md", "x", 0o644)), None, re!("belongs to no skill")),
        (Some(manifest_with(json!({ "id": "s", "kind": "skill", "name": "s" }))), Some("profile.json"), re!(r"skills\/s\/SKILL.md is missing")),
        (
            Some(manifest_with(json!({ "id": "p", "kind": "plugin", "name": "p", "agents": "all" }))),
            Some("profile.json"),
            re!("invalid agent scope"),
        ),
    ];
    for (n, (extra, drop, says)) in refusals.into_iter().enumerate() {
        let mut entries = read_zip_entries(&good).await;
        entries.retain(|entry| Some(entry.path.as_str()) != drop);
        entries.extend(extra);
        let path = h.path(&[&format!("bad-{n}.zip")]);
        write(&path, build_zip(&entries, None).unwrap());
        refused(h.service.import_profile("bad.zip", &path).await, Some("IMPORT_FAILED"), Some(says));
    }
    assert_eq!(h.service.list().await.unwrap().profiles.len(), 1);
}

/// The entries of a zip `build_zip` wrote (stored or deflated), for re-packing in tests.
async fn read_zip_entries(path: &str) -> Vec<ZipEntry> {
    let buffer = fs::read_file(path).await.unwrap();
    let u16_at = |at: usize| usize::from(u16::from_le_bytes(buffer[at..at + 2].try_into().unwrap()));
    let u32_at = |at: usize| u32::from_le_bytes(buffer[at..at + 4].try_into().unwrap());
    let mut out = Vec::new();
    let mut offset = 0;
    while u32_at(offset) == 0x0403_4b50 {
        let (method, size, name_length) = (u16_at(offset + 8), u32_at(offset + 18) as usize, u16_at(offset + 26));
        let name = std::str::from_utf8(&buffer[offset + 30..offset + 30 + name_length]).unwrap();
        let start = offset + 30 + name_length;
        let body = &buffer[start..start + size];
        let data = if method == 8 { rt::zlib::inflate_raw_sync(body, Default::default()).unwrap().to_vec() } else { body.to_vec() };
        out.push(zip_entry(name, data, 0o644));
        offset = start + size;
    }
    out
}
