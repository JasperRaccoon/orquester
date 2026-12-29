//! Port of apps/daemon/src/session-profiles/store.test.ts (here, not beside the store: it needs the service).
use super::*;
use indexmap::IndexSet;
use orq_config_3::config_pkg::{SessionProfileManifestFile, session_profile_deleted_file, session_profile_dir, session_profile_sources_dir};
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_3::session_profiles::layout::{ProfileLayout, profile_layout};
use orq_session_profiles_1::session_profiles::store::{CreateStoredProfileInput, SessionProfileStoreOptions, UpdateStoredProfileInput};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Value, with};
use rt::path::join;
use rt::testing::{TempDir, read_json, temp_dir, write};
use serde_json::json;
use std::cell::{Cell, RefCell};

struct Harness {
    appdir: TempDir,
    store: Rc<SessionProfileStore>,
    service: Rc<SessionProfileService>,
}

async fn setup() -> Harness {
    let appdir = temp_dir("orq-session-profiles-");
    let n = Cell::new(0);
    let store = SessionProfileStore::new(SessionProfileStoreOptions {
        appdir: appdir.path().to_owned(),
        now: Some(Rc::new(|| rt::date::Date::parse("2026-10-18T12:00:00.000Z"))),
        new_id: Some(Rc::new(move || {
            n.set(n.get() + 1);
            format!("id-{}", n.get())
        })),
    });
    store.init().await.unwrap();
    let service = SessionProfileService::new(SessionProfileServiceOptions::new(store.clone()));
    Harness { appdir, store, service }
}

impl Harness {
    fn layout(&self, id: &str) -> ProfileLayout {
        profile_layout(&session_profile_dir(&self.appdir, id).unwrap())
    }
    async fn create(&self, name: &str) -> StoredSessionProfile {
        self.store.create(CreateStoredProfileInput { name: name.into(), ..Default::default() }).await.unwrap()
    }
    /// Adds an item to `id-1`; the item's id.
    async fn add(&self, revision: &str, item: Value) -> String {
        self.store.create_item("id-1", revision, draft(item)).await.unwrap().item_id
    }
    async fn refuses_item(&self, revision: &str, item: Value, code: &str) {
        refused(self.store.create_item("id-1", revision, draft(item)).await, code);
    }
}

fn draft(value: Value) -> SessionProfileItemDraft {
    json::from_value(value).unwrap()
}

fn skill() -> Value {
    json!({ "kind": "skill", "document": { "name": "review", "frontmatter": { "description": "Review the diff", "custom": 1 }, "body": "Do it.\n" } })
}

fn mcp() -> Value {
    json!({
        "kind": "mcp",
        "agents": ["claude", "codex"],
        "mcp": {
            "name": "github",
            "transport": "stdio",
            "command": "gh-mcp",
            "args": ["--stdio"],
            "env": [{ "key": "GITHUB_TOKEN", "value": "ghp_SECRET_VALUE" }, { "key": "OTHER", "value": "other-secret" }],
        },
    })
}

/// The `github` MCP server with one env entry.
fn mcp_with_env(entry: Value) -> Value {
    json!({ "kind": "mcp", "mcp": { "name": "github", "transport": "stdio", "command": "gh-mcp", "env": [entry] } })
}

fn patch(changes: Value) -> UpdateStoredProfileInput {
    json::from_value::<UpdateSessionProfileRequest>(changes).unwrap().into()
}

/// The refusal, checked against its `code`.
#[track_caller]
fn refused<T>(result: rt::Result<T>, code: &str) -> rt::Error {
    let Err(error) = result else { panic!("expected {code}") };
    let refusal = error.downcast_ref::<SessionProfileError>().map(|refusal| refusal.code.as_str());
    assert_eq!(refusal.or(error.code()), Some(code), "{error}");
    error
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}

async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

// SessionProfileStore, profiles

/// creates, lists, updates and deletes with optimistic revisions
#[rt::test]
async fn creates_lists_updates_and_deletes_with_optimistic_revisions() {
    let h = setup().await;
    let store = &h.store;
    let input = CreateStoredProfileInput { name: "Developer".into(), icon: Some("🛠".into()), description: Some("Coding".into()), settings: None };
    let created = store.create(input).await.unwrap().manifest;
    assert_eq!((created.id.as_str(), created.revision), ("id-1", 1));
    assert_eq!(store.list().await.unwrap().profiles.len(), 1);

    refused(store.create(CreateStoredProfileInput { name: "developer".into(), ..Default::default() }).await, "PROFILE_NAME_TAKEN");
    refused(store.update("id-1", "7", patch(json!({ "name": "X" }))).await, "PROFILE_CONFLICT");

    let settings = json!({ "hideBuiltinSkills": { "codex": false }, "claudeWorkflowTool": false });
    let update = patch(json!({ "name": "Dev", "icon": null, "settings": settings }));
    let updated = store.update("id-1", "1", update).await.unwrap().manifest;
    assert_eq!((updated.revision, updated.name.as_str(), &updated.icon), (2, "Dev", &None));
    assert_eq!(json::to_value(&updated.settings), settings);

    refused(store.delete("id-1", "1", Default::default()).await, "PROFILE_CONFLICT");
    store.delete("id-1", "2", Default::default()).await.unwrap();
    refused(store.read("id-1").await, "PROFILE_NOT_FOUND");
    assert!(fs::readdir(&session_profile_sources_dir(&h.appdir)).await.unwrap().is_empty());
}

/// keeps a deleted profile's last name on disk, read by a later store (a daemon restart)
#[rt::test]
async fn keeps_a_deleted_profiles_last_name_on_disk() {
    let h = setup().await;
    h.create("Developer").await;
    h.create("Video").await;
    h.store.update("id-1", "1", patch(json!({ "name": "Dev" }))).await.unwrap();
    assert_eq!(h.store.deleted_name("id-1").await, None, "a live profile is not deleted");
    h.store.delete("id-1", "2", Default::default()).await.unwrap();
    h.store.delete("id-2", "1", Default::default()).await.unwrap();
    let later = SessionProfileStore::new(SessionProfileStoreOptions {
        appdir: h.appdir.path().to_owned(),
        new_id: Some(Rc::new(|| "id-3".to_owned())),
        ..Default::default()
    });
    later.init().await.unwrap();
    assert_eq!(later.deleted_name("id-1").await.as_deref(), Some("Dev"));
    assert_eq!(later.deleted_name("id-2").await.as_deref(), Some("Video"));
    assert_eq!(later.deleted_name("id-3").await, None);
    // Unknown fields and entries of the file survive the next delete's rewrite.
    let file = session_profile_deleted_file(&h.appdir);
    assert_eq!(mode(&file).await, 0o600);
    let mut value = read_json(&file);
    value["future"] = 1.into();
    value["profiles"]["odd"] = json!({ "name": 5 });
    fs::write_file(&file, json::stringify(&value)).await.unwrap();
    later.create(CreateStoredProfileInput { name: "Third".into(), ..Default::default() }).await.unwrap();
    later.delete("id-3", "1", Default::default()).await.unwrap();
    let after = read_json(&file);
    assert_eq!(after["future"], 1);
    assert_eq!(after["profiles"]["odd"], json!({ "name": 5 }));
    assert_eq!(after["profiles"]["id-3"]["name"], "Third");
    assert_eq!(after["profiles"]["id-1"]["name"], "Dev");
}

/// refuses ids that are not one safe path segment as not found
#[rt::test]
async fn refuses_ids_that_are_not_one_safe_path_segment() {
    let h = setup().await;
    for id in ["../../etc", ".hidden"] {
        refused(h.store.read(id).await, "PROFILE_NOT_FOUND");
    }
}

/// serializes concurrent mutations: two edits from the same revision → one conflict
#[rt::test]
async fn serializes_concurrent_mutations() {
    let h = setup().await;
    h.create("P").await;
    let edits = ["a", "b"].map(|description| {
        let store = h.store.clone();
        async move { store.update("id-1", "1", patch(json!({ "description": description }))).await.map(drop) }
    });
    let [first, second] = rt::promise::all_settled(edits).await.try_into().unwrap();
    first.unwrap();
    refused(second, "PROFILE_CONFLICT");
}

/// lists an unreadable profile as an error and never rewrites it
#[rt::test]
async fn lists_an_unreadable_profile_as_an_error_and_never_rewrites_it() {
    let h = setup().await;
    h.create("Good").await;
    let bad = session_profile_dir(&h.appdir, "broken").unwrap();
    fs::mkdir(&bad, MkdirOptions::RECURSIVE).await.unwrap();
    let manifest = join(&[&bad, "profile.json"]);
    fs::write_file(&manifest, r#"{"version": 99}"#).await.unwrap();
    let StoredSessionProfileList { profiles, errors } = h.store.list().await.unwrap();
    assert_eq!(profiles.iter().map(|profile| profile.manifest.name.as_str()).collect::<Vec<_>>(), ["Good"]);
    assert_eq!(errors.iter().map(|error| error.profile_id.as_str()).collect::<Vec<_>>(), ["broken"]);
    refused(h.store.update("broken", "1", patch(json!({ "name": "x" }))).await, "PROFILE_UNREADABLE");
    assert_eq!(read(&manifest).await, r#"{"version": 99}"#);
}

/// keeps the store private: 0700 dirs, 0600 manifest and secrets
#[rt::test]
async fn keeps_the_store_private() {
    let h = setup().await;
    h.create("P").await;
    h.add("1", mcp()).await;
    let layout = h.layout("id-1");
    assert_eq!(mode(&session_profile_sources_dir(&h.appdir)).await, 0o700);
    assert_eq!(mode(&layout.dir).await, 0o700);
    assert_eq!(mode(&layout.manifest).await, 0o600);
    assert_eq!(mode(&layout.secrets).await, 0o600);
}

// SessionProfileStore, managed profiles

const MANAGED: &str = "orquester-test-managed";

fn managed_settings() -> Value {
    json!({ "hideBuiltinSkills": { "claude": true }, "claudeWorkflowTool": false, "claudeBuiltinTools": false })
}

fn managed_spec() -> ManagedProfileSpec {
    ManagedProfileSpec {
        id: MANAGED.into(),
        managed: "test".into(),
        name: "Indexer".into(),
        description: "Orquester's own.".into(),
        settings: json::from_value(managed_settings()).unwrap(),
        instructions: "Only use the two tools.".into(),
    }
}

/// ensureManaged creates once, is idempotent, and re-aligns a drifted profile with one bump
#[rt::test]
async fn ensure_managed_creates_once_and_re_aligns_a_drifted_profile() {
    let h = setup().await;
    let first = h.store.ensure_managed(&managed_spec()).await.unwrap();
    assert!(first.changed);
    let manifest = first.profile.manifest;
    assert_eq!((manifest.id.as_str(), manifest.managed.as_deref(), manifest.revision), (MANAGED, Some("test"), 1));
    assert_eq!(read(&h.layout(MANAGED).instructions).await, "Only use the two tools.\n");
    let again = h.store.ensure_managed(&managed_spec()).await.unwrap();
    assert_eq!((again.changed, again.profile.manifest.revision), (false, 1));
    let moved = h.store.ensure_managed(&ManagedProfileSpec { instructions: "New text.".into(), ..managed_spec() }).await.unwrap();
    assert_eq!((moved.changed, moved.profile.manifest.revision), (true, 2));
    assert_eq!(str16::trim(&h.store.read_source(MANAGED).await.unwrap().instructions), "New text.");
    let settings = json::to_value(&h.store.read(MANAGED).await.unwrap().manifest.settings);
    assert!(json::deep_equal(&settings, &managed_settings()), "the raw settings record, daemon-internal keys included: {settings}");
}

/// refuses user edits, deletes and copies of a managed profile, and frees its name
#[rt::test]
async fn refuses_user_edits_of_a_managed_profile_and_frees_its_name() {
    let Harness { store, service, .. } = &setup().await;
    store.ensure_managed(&managed_spec()).await.unwrap();
    refused(store.update(MANAGED, "1", patch(json!({ "description": "x" }))).await, "PROFILE_NOT_FOUND");
    refused(store.write_instructions(MANAGED, "1", "x").await, "PROFILE_NOT_FOUND");
    refused(store.create_item(MANAGED, "1", draft(skill())).await, "PROFILE_NOT_FOUND");
    refused(store.delete(MANAGED, "1", Default::default()).await, "PROFILE_NOT_FOUND");
    refused(store.duplicate(MANAGED, None).await, "PROFILE_NOT_FOUND");
    // The user may name a profile like it; the managed one is never listed nor shown.
    let mine = service.create(CreateSessionProfileRequest { name: "Indexer".into(), ..Default::default() }).await.unwrap();
    let listed = service.list().await.unwrap().profiles;
    assert_eq!(listed.iter().map(|profile| &profile.id).collect::<Vec<_>>(), [&mine.id]);
    refused(service.get(MANAGED).await, "PROFILE_NOT_FOUND");
    assert_eq!(store.list().await.unwrap().profiles.len(), 2, "the store itself still sees both (preparation)");
}

/// an imported profile keeps the name of a managed one
#[rt::test]
async fn an_imported_profile_keeps_the_name_of_a_managed_one() {
    let h = setup().await;
    h.store.ensure_managed(&managed_spec()).await.unwrap();
    let StoredSessionProfile { dir, manifest, .. } = h.create("Indexer").await;
    h.store.delete(&manifest.id, "1", Default::default()).await.unwrap();
    let source = SessionProfileManifestFile { manifest, items: vec![] };
    for name in ["Indexer", "Indexer copy"] {
        assert_eq!(h.store.create_from_export(&dir, &source).await.unwrap().manifest.name, name);
    }
}

/// an import leaves out a skill's and a plugin's .git, whose config can hold a token
#[rt::test]
async fn an_import_leaves_out_a_skills_and_a_plugins_git_directory() {
    let h = setup().await;
    h.create("P").await;
    let skill_id = h.add("1", skill()).await;
    let plugin_id = h.add("2", json!({ "kind": "plugin", "agents": ["claude"], "plugin": { "name": "p" } })).await;
    let StoredSessionProfile { dir, manifest, items, .. } = h.store.read("id-1").await.unwrap();
    let trees = |profile: &str| [profile_layout(profile).skill_dir(&skill_id), profile_layout(profile).plugin_cache_dir(&plugin_id)];
    for tree in trees(&dir) {
        write(&join(&[&tree, ".git/config"]), "url = https://token@example.invalid/x.git\n");
        write(&join(&[&tree, "notes.md"]), "n\n");
    }
    let imported = h.store.create_from_export(&dir, &SessionProfileManifestFile { manifest, items }).await.unwrap();
    let [skill_tree, plugin_tree] = trees(&imported.dir);
    let mut files = fs::readdir(&skill_tree).await.unwrap();
    files.sort();
    assert_eq!(files, ["SKILL.md", "notes.md"]);
    assert_eq!(fs::readdir(&plugin_tree).await.unwrap(), ["notes.md"]);
}

/// no user read of a managed profile answers anything but 404 (instructions, items, preparation)
#[rt::test]
async fn no_user_read_of_a_managed_profile_answers_anything_but_404() {
    let Harness { store, service, .. } = &setup().await;
    store.ensure_managed(&managed_spec()).await.unwrap();
    refused(service.read_instructions(MANAGED).await, "PROFILE_NOT_FOUND");
    refused(service.prepare_status(MANAGED).await, "PROFILE_NOT_FOUND");
    refused(service.read_item(MANAGED, "x").await, "PROFILE_NOT_FOUND");
    // The lifecycle still reads it to prepare it.
    let resolved = service.resolve_for_agent(MANAGED, SessionProfileAgentId::Claude).await.unwrap();
    assert_eq!(resolved.settings.claude_builtin_tools, Some(false));
}

/// the service announces a managed profile only when it changed
#[rt::test]
async fn announces_a_managed_profile_only_when_it_changed() {
    let Harness { service, .. } = &setup().await;
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    service.events.changed.on(move |payload| seen.borrow_mut().push(payload.clone()));
    assert!(service.ensure_managed(&managed_spec()).await.unwrap().changed);
    assert!(!service.ensure_managed(&managed_spec()).await.unwrap().changed);
    assert_eq!(json::to_value(&*events.borrow()), json!([{ "profileId": MANAGED, "revision": "1" }]));
}

/// refuses to take over a profile with that id that is not the managed one
#[rt::test]
async fn refuses_to_take_over_a_profile_that_is_not_the_managed_one() {
    let h = setup().await;
    h.store.ensure_managed(&managed_spec()).await.unwrap();
    refused(h.store.ensure_managed(&ManagedProfileSpec { managed: "other".into(), ..managed_spec() }).await, "PROFILE_CONFLICT");
}

// SessionProfileStore, items

/// stores MCP secret values only in secrets.json and masks them in every view
#[rt::test]
async fn stores_mcp_secret_values_only_in_the_secrets_file() {
    let h = setup().await;
    h.create("P").await;
    let item_id = h.add("1", mcp()).await;
    let layout = h.layout("id-1");
    let manifest = read(&layout.manifest).await;
    assert!(!manifest.contains("ghp_SECRET_VALUE"));
    assert!(manifest.contains("GITHUB_TOKEN"));
    assert!(read(&layout.secrets).await.contains("ghp_SECRET_VALUE"));

    let detail = json::to_value(&h.service.get("id-1").await.unwrap());
    let item = json::to_value(&h.service.read_item("id-1", &item_id).await.unwrap());
    let views = json::stringify(&json!([detail, item, h.service.list().await.unwrap()]));
    assert!(!views.contains("ghp_SECRET_VALUE") && !views.contains("other-secret"));
    assert_eq!(detail["items"][0]["mcp"]["env"], json!([{ "key": "GITHUB_TOKEN", "set": true }, { "key": "OTHER", "set": true }]));

    // keep one, replace none, drop OTHER (absent = removed).
    let keep = draft(mcp_with_env(json!({ "key": "GITHUB_TOKEN", "keep": true })));
    h.store.update_item("id-1", &item_id, "2", keep).await.unwrap();
    assert_eq!(read_json(&layout.secrets)["items"][&item_id], json!({ "env": { "GITHUB_TOKEN": "ghp_SECRET_VALUE" } }));
    let unknown = draft(mcp_with_env(json!({ "key": "NEW", "keep": true })));
    refused(h.store.update_item("id-1", &item_id, "3", unknown).await, "INVALID_ITEM");
    // A key every JavaScript object has a member for is like any other.
    let kept = draft(mcp_with_env(json!({ "key": "constructor", "keep": true })));
    refused(h.store.update_item("id-1", &item_id, "3", kept).await, "INVALID_ITEM");
    let set = draft(mcp_with_env(json!({ "key": "constructor", "value": "c" })));
    h.store.update_item("id-1", &item_id, "3", set).await.unwrap();
    assert_eq!(read_json(&layout.secrets)["items"][&item_id], json!({ "env": { "constructor": "c" } }));
    h.store.delete_item("id-1", &item_id, "4").await.unwrap();
    assert_eq!(read_json(&layout.secrets)["items"], json!({}));
}

/// marks an MCP key whose stored value is gone as missing, in the profile and the item
#[rt::test]
async fn marks_an_mcp_key_whose_stored_value_is_gone_as_missing() {
    let h = setup().await;
    h.create("P").await;
    let item_id = h.add("1", mcp()).await;
    let secrets = h.layout("id-1").secrets;
    let mut stored = read_json(&secrets);
    stored["items"][&item_id]["env"].as_object_mut().unwrap().remove("OTHER");
    fs::write_file(&secrets, json::stringify(&stored)).await.unwrap();
    let env = json!([{ "key": "GITHUB_TOKEN", "set": true }, { "key": "OTHER", "set": true, "missing": true }]);
    assert_eq!(json::to_value(&h.service.get("id-1").await.unwrap())["items"][0]["mcp"]["env"], env);
    assert_eq!(json::to_value(&h.service.read_item("id-1", &item_id).await.unwrap())["mcp"]["env"], env);
    // A secrets file that does not read never fails the view, and marks nothing.
    fs::write_file(&secrets, "{").await.unwrap();
    let unread = json::to_value(&h.service.get("id-1").await.unwrap());
    assert_eq!(unread["items"][0]["mcp"]["env"], json!([{ "key": "GITHUB_TOKEN", "set": true }, { "key": "OTHER", "set": true }]));
}

/// rolls a failed mutation back whole: secrets, rewritten documents and instructions keep their previous text
#[rt::test]
async fn rolls_a_failed_mutation_back_whole() {
    if rt::process::getuid() == 0 {
        // Root bypasses directory modes. Run this same regression without that privilege so the real failed manifest write still happens
        // after the other files have been rewritten.
        let name = "session_profiles::service::store_test::rolls_a_failed_mutation_back_whole";
        let path = rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned());
        let options = rt::process::ExecFileOptions {
            uid: Some(65534),
            gid: Some(65534),
            cwd: Some("/".to_owned()),
            env: Some(rt::Env::from([("PATH".to_owned(), path)])),
            ..Default::default()
        };
        let output = rt::process::exec_file("/proc/self/exe", &["--exact", name], options).await.unwrap();
        assert!(output.stdout.contains("test result: ok. 1 passed"), "the child must execute the rollback regression");
        return;
    }
    let h = setup().await;
    h.create("P").await;
    let mcp_id = h.add("1", mcp()).await;
    let skill_id = h.add("2", skill()).await;
    h.store.write_instructions("id-1", "3", "Old instructions\n").await.unwrap();
    let layout = h.layout("id-1");
    let files = [layout.secrets.clone(), layout.skill_file(&skill_id), layout.instructions.clone(), layout.manifest.clone()];
    let texts = async || {
        let mut texts = Vec::new();
        for file in &files {
            texts.push(read(file).await);
        }
        texts
    };
    let before = texts().await;
    // profile.json still reads, but its write (the commit) fails: it lives in a read-only dir.
    let locked = h.appdir.join("locked");
    fs::mkdir(&locked, MkdirOptions::new()).await.unwrap();
    fs::rename(&layout.manifest, &join(&[&locked, "profile.json"])).await.unwrap();
    fs::symlink(&join(&[&locked, "profile.json"]), &layout.manifest).await.unwrap();
    fs::chmod(&locked, 0o500).await.unwrap();
    let server = draft(mcp_with_env(json!({ "key": "GITHUB_TOKEN", "value": "ghp_NEW_VALUE" })));
    let rewritten = draft(json!({ "kind": "skill", "document": { "name": "review", "frontmatter": {}, "body": "Rewritten.\n" } }));
    let failed = [
        h.store.update_item("id-1", &mcp_id, "4", server).await.is_err(),
        h.store.update_item("id-1", &skill_id, "4", rewritten).await.is_err(),
        h.store.write_instructions("id-1", "4", "New instructions\n").await.is_err(),
        h.store.write_instructions("id-1", "4", "").await.is_err(),
    ];
    fs::chmod(&locked, 0o700).await.unwrap();
    assert_eq!(failed, [true; 4]);
    assert_eq!(texts().await, before, "secrets.json, SKILL.md, the instructions and the manifest are the committed ones");
}

/// writes skills as directories and commands as markdown, by item id
#[rt::test]
async fn writes_skills_as_directories_and_commands_as_markdown() {
    let h = setup().await;
    h.create("P").await;
    let skill_id = h.add("1", skill()).await;
    let command = json!({
        "kind": "command", "agents": ["claude", "grok"], "document": { "name": "git/pr", "frontmatter": {}, "body": "Open a PR" },
    });
    let command_id = h.add("2", command).await;
    let layout = h.layout("id-1");
    let skill_text = "---\nname: review\ndescription: Review the diff\ncustom: 1\n---\nDo it.\n";
    assert_eq!(read(&layout.skill_file(&skill_id)).await, skill_text);
    assert_eq!(read(&layout.command_file(&command_id)).await, "Open a PR");

    // An update merges the frontmatter (unknown keys survive, null removes) and keeps the id.
    let update = json!({ "kind": "skill", "document": { "name": "review-diff", "frontmatter": { "custom": null }, "body": "New." } });
    h.store.update_item("id-1", &skill_id, "3", draft(update)).await.unwrap();
    let detail = json::to_value(&h.service.read_item("id-1", &skill_id).await.unwrap());
    assert_eq!(detail["kind"], "skill");
    assert_eq!(detail["document"]["frontmatter"], json!({ "name": "review-diff", "description": "Review the diff" }));
    assert_eq!(detail["item"]["name"], "review-diff");
    assert_eq!(detail["item"]["description"], "Review the diff");

    let no_description = json!({ "kind": "skill", "document": { "name": "no-desc", "frontmatter": {}, "body": "" } });
    h.refuses_item("4", no_description, "INVALID_ITEM").await;
    let bad_name = json!({ "kind": "skill", "document": { "name": "Bad Name", "frontmatter": { "description": "d" }, "body": "" } });
    h.refuses_item("4", bad_name, "INVALID_NAME").await;
    // The refused creates left nothing behind.
    assert_eq!(fs::readdir(&layout.skills_dir).await.unwrap(), [skill_id]);
}

/// refuses a name twice for overlapping agents, allows it for disjoint ones
#[rt::test]
async fn refuses_a_name_twice_for_overlapping_agents() {
    let h = setup().await;
    h.create("P").await;
    h.add("1", mcp()).await; // claude + codex
    h.refuses_item("2", with(mcp(), json!({ "agents": ["codex"] })), "ITEM_EXISTS").await;
    h.refuses_item("2", with(mcp(), json!({ "agents": "all" })), "ITEM_EXISTS").await;
    let created = h.store.create_item("id-1", "2", draft(with(mcp(), json!({ "agents": ["grok"] })))).await.unwrap();
    assert_eq!(created.profile.items.len(), 2);
}

/// requires exactly one agent for hooks and plugins, and a hook event that agent fires
#[rt::test]
async fn requires_exactly_one_agent_for_hooks_and_plugins() {
    let h = setup().await;
    h.create("P").await;
    let hook = |changes: Value| with(json!({ "kind": "hook", "hook": { "event": "Stop", "command": "notify" } }), changes);
    h.refuses_item("1", hook(json!({})), "INVALID_ITEM").await;
    h.refuses_item("1", hook(json!({ "agents": ["claude", "codex"] })), "INVALID_ITEM").await;
    h.refuses_item("1", hook(json!({ "agents": ["opencode"] })), "INVALID_ITEM").await;
    let unfired = json!({ "agents": ["claude"], "hook": { "event": "Nope", "command": "x" } });
    h.refuses_item("1", hook(unfired), "INVALID_ITEM").await;
    let created = h.store.create_item("id-1", "1", draft(hook(json!({ "agents": ["claude"] })))).await.unwrap();
    let stored = created.profile.items.iter().any(|entry| {
        matches!(entry, SessionProfileItemEntry::Ok { record } if record.id == created.item_id && record.hook().is_some() && record.name == "Stop")
    });
    assert!(stored);

    let plugin = json!({ "kind": "plugin", "plugin": { "name": "superpowers", "marketplace": "official" } });
    h.refuses_item("2", plugin.clone(), "INVALID_ITEM").await;
    let created = h.store.create_item("id-1", "2", draft(with(plugin, json!({ "agents": ["claude"] })))).await.unwrap();
    assert!(created.profile.cached_plugins.is_empty());
    // The cache slot exists, empty, for the plugin flow to fill.
    assert!(fs::readdir(&h.layout("id-1").plugin_cache_dir(&created.item_id)).await.unwrap().is_empty());
}

/// keeps unknown fields and unreadable items through rewrites; an unreadable item can be deleted
#[rt::test]
async fn keeps_unknown_fields_and_unreadable_items_through_rewrites() {
    let h = setup().await;
    h.create("P").await;
    let item_id = h.add("1", skill()).await;
    let manifest = h.layout("id-1").manifest;
    let future_item = json!({ "id": "future-1", "kind": "workflow", "name": "newer build" });
    let mut raw = read_json(&manifest);
    raw["futureTop"] = json!({ "keep": true });
    raw["items"][0]["futureField"] = "kept".into();
    raw["items"].as_array_mut().unwrap().push(future_item.clone());
    fs::write_file(&manifest, json::stringify(&raw)).await.unwrap();

    let detail = h.service.get("id-1").await.unwrap();
    assert_eq!(detail.items.len(), 1);
    assert_eq!(detail.item_errors.iter().map(|error| error.item_id.as_deref()).collect::<Vec<_>>(), [Some("future-1")]);

    h.store.set_item_enabled("id-1", &item_id, "2", false).await.unwrap();
    let rewritten = read_json(&manifest);
    assert_eq!(rewritten["futureTop"], json!({ "keep": true }));
    assert_eq!(rewritten["items"][0]["futureField"], "kept");
    assert_eq!(rewritten["items"][0]["enabled"], false);
    assert_eq!(rewritten["items"][1], future_item);

    refused(h.store.update_item("id-1", "future-1", "3", draft(skill())).await, "INVALID_ITEM");
    h.store.delete_item("id-1", "future-1", "3").await.unwrap();
    assert_eq!(read_json(&manifest)["items"].as_array().unwrap().len(), 1);
}

/// keeps settings and a plugin source this build cannot read through a rewrite
#[rt::test]
async fn keeps_settings_and_a_plugin_source_this_build_cannot_read() {
    let h = setup().await;
    h.create("P").await;
    let manifest = h.layout("id-1").manifest;
    let settings = json!({ "hideBuiltinSkills": { "claude": "auto", "codex": false }, "claudeWorkflowTool": "ask" });
    let source = json!({ "type": "npm", "copiedAt": "t" });
    let mut raw = read_json(&manifest);
    raw["settings"] = settings.clone();
    let plugin = json!({ "id": "pl-1", "kind": "plugin", "name": "fut", "agents": ["claude"], "plugin": { "source": source } });
    raw["items"].as_array_mut().unwrap().push(plugin);
    fs::write_file(&manifest, json::stringify(&raw)).await.unwrap();

    h.store.set_item_enabled("id-1", "pl-1", "1", false).await.unwrap();
    let rewritten = read_json(&manifest);
    assert_eq!(rewritten["settings"], settings);
    assert_eq!(rewritten["items"][0]["plugin"]["source"], source);

    // Changing one setting keeps the others as they were.
    h.store.update("id-1", "2", patch(json!({ "settings": { "hideBuiltinSkills": { "grok": false } } }))).await.unwrap();
    let merged = json!({ "hideBuiltinSkills": { "claude": "auto", "codex": false, "grok": false }, "claudeWorkflowTool": "ask" });
    assert_eq!(read_json(&manifest)["settings"], merged);
}

/// writes and removes instructions under the profile's revision
#[rt::test]
async fn writes_and_removes_instructions_under_the_profiles_revision() {
    let h = setup().await;
    h.create("P").await;
    refused(h.store.write_instructions("id-1", "0", "x").await, "PROFILE_CONFLICT");
    for (revision, text, next) in [("1", "# Be brief\n", "2"), ("2", "", "3")] {
        let written = h.store.write_instructions("id-1", revision, text).await.unwrap();
        assert_eq!(written.has_instructions, !text.is_empty());
        let instructions = h.store.read_instructions("id-1").await.unwrap();
        assert_eq!((instructions.text.as_str(), instructions.revision.as_str()), (text, next));
    }
}

// SessionProfileStore, duplicate

/// copies items, instructions and secrets under a new id and a unique name
#[rt::test]
async fn copies_items_instructions_and_secrets_under_a_new_id() {
    let h = setup().await;
    h.create("Dev").await;
    h.add("1", skill()).await;
    h.add("2", mcp()).await;
    h.store.write_instructions("id-1", "3", "hello").await.unwrap();

    let copy = h.store.duplicate("id-1", None).await.unwrap().manifest;
    assert_eq!((copy.id.as_str(), copy.name.as_str(), copy.revision), ("id-4", "Dev copy", 1));
    assert_eq!(h.store.duplicate("id-1", None).await.unwrap().manifest.name, "Dev copy 2");
    refused(h.store.duplicate("id-1", Some("dev")).await, "PROFILE_NAME_TAKEN");

    let source = h.store.read_source("id-4").await.unwrap();
    assert_eq!(source.instructions, "hello");
    assert_eq!(source.items.len(), 2);
    let mcp = source.items.iter().find_map(|entry| match entry {
        SessionProfileItemEntry::Ok { record } if record.mcp().is_some() => Some(&record.id),
        _ => None,
    });
    assert_eq!(json::to_value(&source.secrets[mcp.unwrap()])["env"]["GITHUB_TOKEN"], "ghp_SECRET_VALUE");
    let layout = h.layout("id-4");
    assert_eq!(mode(&layout.secrets).await, 0o600);
    assert_eq!(mode(&layout.dir).await, 0o700);

    // Independent: editing the copy leaves the original alone.
    h.store.write_instructions("id-4", "1", "changed").await.unwrap();
    assert_eq!(h.store.read_instructions("id-1").await.unwrap().text, "hello");
}

// SessionProfileStore, readSource

/// refuses to resolve a profile whose secrets do not read, without quoting them
#[rt::test]
async fn refuses_to_resolve_a_profile_whose_secrets_do_not_read() {
    let h = setup().await;
    h.create("P").await;
    h.add("1", mcp()).await;
    fs::write_file(&h.layout("id-1").secrets, r#"{"version": 1, "items": "ghp_SECRET_VALUE""#).await.unwrap();
    let error = refused(h.store.read_source("id-1").await, "PROFILE_UNREADABLE");
    assert!(!error.message().contains("ghp_SECRET_VALUE"));
}

/// marks items whose content is missing
#[rt::test]
async fn marks_items_whose_content_is_missing() {
    let h = setup().await;
    h.create("P").await;
    let skill_id = h.add("1", skill()).await;
    let plugin_id = h.add("2", json!({ "kind": "plugin", "agents": ["claude"], "plugin": { "name": "p" } })).await;
    fs::rm(&h.layout("id-1").skill_dir(&skill_id), RmOptions::RECURSIVE_FORCE).await.unwrap();
    let missing = h.store.read_source("id-1").await.unwrap().missing_content;
    assert_eq!(missing, IndexSet::from([skill_id, plugin_id]));
}

// SessionProfileService, the composer's fallback catalog

fn names<'a>(entries: impl IntoIterator<Item = &'a String>) -> Vec<&'a str> {
    entries.into_iter().map(String::as_str).collect()
}

/// is the profile's own enabled, in-scope skills and commands (Codex: commands as skills) plus /compact, never anything else
#[rt::test]
async fn the_composer_catalog_is_the_profiles_own_enabled_in_scope_items() {
    let h = setup().await;
    h.create("P").await;
    h.add("1", skill()).await;
    let ship = json!({
        "kind": "command",
        "document": { "name": "ship", "frontmatter": { "description": "Ship it", "argument-hint": "<version>" }, "body": "Ship $ARGUMENTS\n" },
    });
    h.add("2", ship).await;
    let document = |name: &str, description: &str| json!({ "name": name, "frontmatter": { "description": description }, "body": "" });
    h.add("3", json!({ "kind": "skill", "agents": ["grok"], "document": document("grok-only", "G") })).await;
    h.add("4", json!({ "kind": "skill", "enabled": false, "document": document("off", "Off") })).await;

    let claude = h.service.composer_catalog("id-1", SessionProfileAgentId::Claude).await.unwrap();
    assert_eq!(names(claude.slash_commands.iter().map(|command| &command.name)), ["compact", "ship"]);
    let ship = json!({ "name": "ship", "description": "Ship it", "input": { "hint": "<version>" } });
    assert_eq!(json::to_value(&claude.slash_commands[1]), ship);
    let skills = json::to_value(&claude.skills);
    let review = &skills[0];
    assert_eq!(claude.skills.len(), 1);
    assert_eq!(
        json!([review["name"], review["scope"], review["enabled"], review["description"]]),
        json!(["review", "profile", true, "Review the diff"])
    );
    assert!(claude.skills[0].path.ends_with("/SKILL.md"));

    let codex = h.service.composer_catalog("id-1", SessionProfileAgentId::Codex).await.unwrap();
    assert_eq!(names(codex.slash_commands.iter().map(|command| &command.name)), ["compact"]);
    assert_eq!(names(codex.skills.iter().map(|skill| &skill.name)), ["review", "ship"], "Codex runs a command as a skill");

    let grok = h.service.composer_catalog("id-1", SessionProfileAgentId::Grok).await.unwrap();
    let mut skills = names(grok.skills.iter().map(|skill| &skill.name));
    skills.sort_unstable();
    assert_eq!(skills, ["grok-only", "review"]);
    refused(h.service.composer_catalog("nope", SessionProfileAgentId::Claude).await, "PROFILE_NOT_FOUND");
}

/// adds a Claude plugin's skills as plugin:skill, for Claude only
#[rt::test]
async fn adds_a_claude_plugins_skills_for_claude_only() {
    let h = setup().await;
    h.create("P").await;
    h.add("1", skill()).await;
    let item_id = h.add("2", json!({ "kind": "plugin", "agents": ["claude"], "plugin": { "name": "fmt" } })).await;
    let cache = h.layout("id-1").plugin_cache_dir(&item_id);
    fs::mkdir(&join(&[&cache, "skills", "tidy"]), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&join(&[&cache, "skills", "tidy", "SKILL.md"]), "---\ndescription: Tidy up\n---\nBody\n").await.unwrap();
    // The manifest does not read: the plugin goes by its directory, `plugins/<itemId>`, exactly as the CLI names the prepared copy the live
    // session lists (and the allow-list names).
    fs::mkdir(&join(&[&cache, ".claude-plugin"]), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&join(&[&cache, ".claude-plugin", "plugin.json"]), "{ nope").await.unwrap();

    let claude = h.service.composer_catalog("id-1", SessionProfileAgentId::Claude).await.unwrap();
    let skills: Vec<_> = claude.skills.iter().map(json::to_value).map(|skill| json!([skill["name"], skill["scope"], skill["description"]])).collect();
    assert_eq!(skills, [json!(["review", "profile", "Review the diff"]), json!([format!("{item_id}:tidy"), "plugin", "Tidy up"])]);
    let codex = h.service.composer_catalog("id-1", SessionProfileAgentId::Codex).await.unwrap();
    assert_eq!(names(codex.skills.iter().map(|skill| &skill.name)), ["review"]);
}
