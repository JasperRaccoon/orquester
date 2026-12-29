//! Port of apps/daemon/src/agent-profile/adapters/opencode/index.test.ts
use super::jsonc::parse_jsonc_object;
use super::{OpenCodeProfileAdapter, OpenCodeProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    PortableItem, PortableMcpServer, ProfileAdapter, ProfileAdapterContext, ProfileLogger,
};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_agent_profile_infra_2::agent_profile::infra::{
    PathKind, ProfileBackups, ProfileBackupsOptions, ProfileStash, ProfileStashOptions, frontmatter_from_json, path_kind,
};
use orq_api_5::api_pkg::AgentProfileErrorCode::{
    self as Code, ConfigUnreadable, InvalidItem, InvalidName, InvalidRequest, ItemExists, ItemLocked, ItemNotFound, NotDeletable, NotEditable,
    NotToggleable, ProfileConflict, StashConflict,
};
use orq_api_5::api_pkg::ProfileConflictPolicy::{Fail, KeepBoth, Replace};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, McpTransport, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind, ProfileItemSourceType,
};
use orq_config_3::config_pkg::{agent_profile_backups_dir, agent_profile_imports_dir, agent_profile_stash_dir};
use rt::date::{self, Date};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Value};
use rt::path;
use rt::testing::{TempDir, temp_dir, write as put};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

/// Shaped like this host's `~/.config/opencode/opencode.jsonc` (secrets replaced), plus comments and trailing commas.
const HOST_CONFIG: &str = r#"{
  "$schema": "https://opencode.ai/config.json",
  // MCP servers every session gets
  "mcp": {
    "agent-browser": {
      "type": "local",
      "command": [
        "agent-browser",
        "mcp"
      ],
      "environment": {
        "AGENT_BROWSER_ARGS": "--fake-browser-args"
      },
      "enabled": true,
      "timeout": 60000
    },
    "centur": {
      "type": "local",
      "command": ["/usr/bin/node", "/srv/centur-mcp/dist/index.js"],
      "environment": {
        "CENTUR_API_URL": "https://centur.invalid/api",
        "CENTUR_PASSWORD": "fake-centur-password" // rotated monthly
      },
      "enabled": true,
      "timeout": 60000,
    },
    "jira-cloud": {
      "type": "local",
      "command": [
        "/usr/bin/node",
        "/srv/jira/build/index.js",
      ],
      "environment": {
        "JIRA_API_TOKEN": "fake-jira-token",
        "JIRA_EMAIL": "owner@example.invalid",
      },
      "enabled": true,
      "timeout": 60000,
    },
  },
  /* language servers */
  "lsp": {
    "rust": {
      "disabled": true,
    },
  },
}
"#;

const SECRETS: &[&str] = &["--fake-browser-args", "fake-centur-password", "fake-jira-token", "owner@example.invalid", "https://centur.invalid/api"];

const STATUS_PLUGIN: &str = "// orquester-managed status plugin v2 — do not edit (rewritten by the daemon)\nexport default {};\n";

struct NoLogger;
impl ProfileLogger for NoLogger {
    fn info(&self, _: &str) {}
    fn warn(&self, _: &str) {}
}

struct Env {
    root: TempDir,
    home: String,
    dir: String,
    appdir: String,
    adapter: OpenCodeProfileAdapter,
    config: String,
}
impl Env {
    fn at(&self, relative: &str) -> String {
        path::join(&[&self.dir, relative])
    }
    fn in_home(&self, relative: &str) -> String {
        path::join(&[&self.home, relative])
    }
    async fn items(&self) -> Vec<ProfileItem> {
        self.adapter.snapshot().await.unwrap().items
    }
    async fn item(&self, id: &str) -> ProfileItem {
        find(&self.items().await, id).clone()
    }
    async fn config_text(&self) -> String {
        read(&self.config).await
    }
    async fn config_value(&self) -> Value {
        jsonc(&self.config_text().await)
    }
    async fn create(&self, draft: Value) -> rt::Result<Vec<String>> {
        self.create_with(draft, Fail).await
    }
    async fn create_with(&self, draft: Value, policy: super::ProfileConflictPolicy) -> rt::Result<Vec<String>> {
        Ok(self.adapter.create(to_draft(draft), policy).await?.item_ids)
    }
    async fn update(&self, item: &ProfileItem, draft: Value) -> rt::Result<Vec<String>> {
        Ok(self.adapter.update(&item.id, &item.revision, to_draft(draft)).await?.item_ids)
    }
    async fn set(&self, item: &ProfileItem, enabled: bool) -> rt::Result<Vec<String>> {
        Ok(self.adapter.set_enabled(&item.id, &item.revision, enabled).await?.item_ids)
    }
    async fn remove(&self, item: &ProfileItem) -> rt::Result<Vec<String>> {
        Ok(self.adapter.remove(&item.id, &item.revision).await?.item_ids)
    }
    /// Reads the item, then turns it on or off.
    async fn toggle(&self, id: &str, enabled: bool) {
        self.set(&self.item(id).await, enabled).await.unwrap();
    }
}

#[track_caller]
fn find<'a>(items: &'a [ProfileItem], id: &str) -> &'a ProfileItem {
    items.iter().find(|item| item.id == id).unwrap_or_else(|| panic!("no item {id}"))
}

fn to_draft(draft: Value) -> ProfileItemDraft {
    json::from_value(draft).unwrap()
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}

async fn kind_at(path: &str) -> Option<PathKind> {
    path_kind(path).await.unwrap()
}

/// `config: None` leaves the config file out.
async fn setup_with(config_text: Option<&str>) -> Env {
    let root = temp_dir("orquester-profile-opencode-");
    let real = fs::realpath(&root).await.unwrap();
    let home = path::join(&[&real, "home"]);
    let dir = path::join(&[&home, ".config", "opencode"]);
    let appdir = path::join(&[&real, "appdir"]);
    let config = path::join(&[&dir, "opencode.jsonc"]);
    fs::mkdir(&dir, MkdirOptions::RECURSIVE).await.unwrap();
    if let Some(text) = config_text {
        put(&config, text);
        fs::chmod(&config, 0o600).await.unwrap();
    }
    let in_home = |relative: &str| path::join(&[&home, relative]);
    let in_dir = |relative: &str| path::join(&[&dir, relative]);
    put(&in_dir("AGENTS.md"), "# Global rules\n\nBe brief.\n");
    put(&in_dir("plugin/orquester-status.js"), STATUS_PLUGIN);
    fs::mkdir(&in_dir("commands"), MkdirOptions::RECURSIVE).await.unwrap();
    put(&in_home(".claude/skills/handoff/SKILL.md"), "---\nname: handoff\ndescription: Write a handoff\n---\nBody\n");
    put(&in_home(".claude/skills/synced/abc/pdf/SKILL.md"), "---\nname: pdf\ndescription: Work with PDFs\n---\nBody\n");
    put(&in_home(".agents/skills/shared-one/SKILL.md"), "---\nname: shared-one\ndescription: Shared\n---\n");
    let homes = resolve_agent_homes(&rt::Env::new(), Some(&home));
    let tick = Cell::new(0);
    let now: Rc<dyn Fn() -> Date> = Rc::new(move || Date::from_ms(date::utc(2026, 8, 28, 12, 0, tick.replace(tick.get() + 1), 0)));
    let adapter = OpenCodeProfileAdapter::new(
        ProfileAdapterContext {
            homes,
            appdir: appdir.clone(),
            bin: Some("/usr/bin/opencode".to_owned()),
            account_homes: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
            logger: Rc::new(NoLogger),
            now: now.clone(),
        },
        OpenCodeProfileAdapterDeps {
            backups: Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(&appdir), now: Some(now.clone()) })),
            stash: Rc::new(ProfileStash::new(ProfileStashOptions { dir: agent_profile_stash_dir(&appdir), now: Some(now), logger: None })),
        },
    );
    Env { root, home, dir, appdir, adapter, config }
}

async fn setup() -> Env {
    setup_with(Some(HOST_CONFIG)).await
}

#[track_caller]
fn rejects_with<T: std::fmt::Debug>(result: rt::Result<T>, code: Code) {
    let error = result.unwrap_err();
    let Some(profile) = error.downcast_ref::<AgentProfileError>() else { panic!("expected an AgentProfileError, got {error}") };
    assert_eq!(profile.code, code, "{}", profile.message);
}

#[track_caller]
fn jsonc(text: &str) -> Value {
    Value::Object(parse_jsonc_object(text).unwrap())
}

fn codes(item: &ProfileItem) -> Vec<&str> {
    item.warnings.iter().map(|warning| warning.code.as_str()).collect()
}
fn has_code(item: &ProfileItem, code: &str) -> bool {
    codes(item).contains(&code)
}

/// `HOST_CONFIG`-style exact replacement of what must be there.
#[track_caller]
fn replaced(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from));
    text.replacen(from, to, 1)
}

// Snapshot

/// the snapshot lists the host's MCP servers, inherited skills and the locked status plugin
#[rt::test]
async fn the_snapshot_lists_mcp_servers_inherited_skills_and_the_locked_status_plugin() {
    let env = setup().await;
    let snapshot = env.adapter.snapshot().await.unwrap();
    assert_eq!(snapshot.file_errors, []);
    let mut ids: Vec<_> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    rt::sort::sort(&mut ids);
    assert_eq!(
        ids,
        [
            "mcp:agent-browser",
            "mcp:centur",
            "mcp:jira-cloud",
            "plugin:plugin/orquester-status.js",
            "skill:handoff",
            "skill:pdf",
            "skill:shared-one"
        ]
    );
    let centur = find(&snapshot.items, "mcp:centur");
    assert!(centur.enabled);
    assert!(centur.editable);
    assert_eq!(json::to_value(&centur.meta), json!({ "transport": "stdio", "command": "/usr/bin/node" }));
    assert_eq!(centur.path.as_ref(), Some(&env.config));

    let handoff = find(&snapshot.items, "skill:handoff");
    assert_eq!((handoff.source.r#type, handoff.source.owner_agent), (ProfileItemSourceType::Inherited, Some(AgentProfileAgentId::Claude)));
    assert!(handoff.toggleable);
    assert!(!handoff.editable);
    assert!(!handoff.deletable);

    let status = find(&snapshot.items, "plugin:plugin/orquester-status.js");
    assert!(status.locked);
    assert!(!status.toggleable);
    assert!(!status.deletable);
    assert_eq!(status.source.r#type, ProfileItemSourceType::Orquester);

    assert_eq!(snapshot.instructions.path, env.at("AGENTS.md"));
    assert!(snapshot.instructions.exists);
    assert_eq!(snapshot.instructions.lines, 3);
    assert_eq!(snapshot.instructions.warnings, []);

    let text = format!("{}{}{}", json::stringify(&snapshot.instructions), json::stringify(&snapshot.items), json::stringify(&snapshot.file_errors));
    for secret in SECRETS.iter().filter(|secret| !secret.starts_with("https")) {
        assert!(!text.contains(secret), "snapshot leaks {secret}");
    }
}

// MCP

/// an MCP server's detail masks environment values
#[rt::test]
async fn an_mcp_servers_detail_masks_environment_values() {
    let env = setup().await;
    let detail = env.adapter.read_item("mcp:centur").await.unwrap();
    let ProfileItemDetail::Mcp { mcp, .. } = &detail else { panic!("not an mcp detail") };
    assert_eq!(
        json::to_value(mcp),
        json!({
            "name": "centur",
            "transport": "stdio",
            "command": "/usr/bin/node",
            "args": ["/srv/centur-mcp/dist/index.js"],
            "env": [{ "key": "CENTUR_API_URL", "set": true }, { "key": "CENTUR_PASSWORD", "set": true }],
            "advanced": { "timeout": 60000 }
        })
    );
    let text = json::stringify(&detail);
    for secret in SECRETS {
        assert!(!text.contains(secret), "detail leaks {secret}");
    }
}

/// turning an MCP server off and on edits only its enabled flag, byte for byte
#[rt::test]
async fn turning_an_mcp_server_off_and_on_edits_only_its_enabled_flag_byte_for_byte() {
    let env = setup().await;
    let item = env.item("mcp:centur").await;
    assert_eq!(env.set(&item, false).await.unwrap(), ["mcp:centur"]);
    let expected_off = replaced(
        HOST_CONFIG,
        "\"CENTUR_PASSWORD\": \"fake-centur-password\" // rotated monthly\n      },\n      \"enabled\": true,",
        "\"CENTUR_PASSWORD\": \"fake-centur-password\" // rotated monthly\n      },\n      \"enabled\": false,",
    );
    assert_eq!(env.config_text().await, expected_off);
    let turned_off = env.item("mcp:centur").await;
    assert!(!turned_off.enabled);
    assert_ne!(turned_off.revision, item.revision);

    env.set(&turned_off, true).await.unwrap();
    assert_eq!(env.config_text().await, HOST_CONFIG);
    assert_eq!(fs::stat(&env.config).await.unwrap().mode & 0o777, 0o600, "the file keeps its mode");
}

/// a stale revision is a conflict and changes nothing
#[rt::test]
async fn a_stale_revision_is_a_conflict_and_changes_nothing() {
    let env = setup().await;
    rejects_with(env.adapter.set_enabled("mcp:centur", "0000000000000000", false).await, ProfileConflict);
    rejects_with(env.adapter.remove("mcp:nope", "x").await, ItemNotFound);
    assert_eq!(env.config_text().await, HOST_CONFIG);
}

/// creating, editing (secrets kept, renamed, removed) and deleting an MCP server keeps the rest of the file
#[rt::test]
async fn creating_editing_and_deleting_an_mcp_server_keeps_the_rest_of_the_file() {
    let env = setup().await;
    let created = env.create(json!({
        "kind": "mcp",
        "mcp": {
            "name": "docs",
            "transport": "http",
            "url": "https://docs.invalid/mcp",
            "headers": [{ "key": "Authorization", "value": "Bearer fake-docs-token" }],
            "advanced": { "timeout": 30000 }
        }
    }));
    assert_eq!(created.await.unwrap(), ["mcp:docs"]);
    let text = env.config_text().await;
    let head = HOST_CONFIG.split("    \"jira-cloud\"").next().unwrap();
    assert!(text.starts_with(head), "earlier entries untouched");
    assert!(text.contains("// rotated monthly") && text.contains("/* language servers */"));
    assert_eq!(
        jsonc(&text)["mcp"]["docs"],
        json!({
            "type": "remote",
            "url": "https://docs.invalid/mcp",
            "headers": { "Authorization": "Bearer fake-docs-token" },
            "timeout": 30000
        })
    );
    let docs_detail = env.adapter.read_item("mcp:docs").await.unwrap();
    assert!(!json::stringify(&docs_detail).contains("fake-docs-token"));

    rejects_with(
        env.create(json!({ "kind": "mcp", "mcp": { "name": "docs", "transport": "http", "url": "https://x.invalid" } })).await,
        ItemExists,
    );
    let both = env.create_with(json!({ "kind": "mcp", "mcp": { "name": "docs", "transport": "stdio", "command": "docs-mcp" } }), KeepBoth);
    assert_eq!(both.await.unwrap(), ["mcp:docs-2"]);

    // Edit centur: keep one secret, replace nothing else, drop the other, rename.
    let centur = env.item("mcp:centur").await;
    let edit = json!({
        "kind": "mcp",
        "mcp": {
            "name": "centur",
            "transport": "stdio",
            "command": "/usr/bin/node",
            "args": ["/srv/centur-mcp/dist/index.js", "--verbose"],
            "env": [{ "key": "CENTUR_PASSWORD", "keep": true }, { "key": "NEW_KEY", "value": "fake-new" }],
            "advanced": { "timeout": 60000 }
        }
    });
    env.update(&centur, edit).await.unwrap();
    let text = env.config_text().await;
    assert_eq!(
        jsonc(&text)["mcp"]["centur"],
        json!({
            "type": "local",
            "command": ["/usr/bin/node", "/srv/centur-mcp/dist/index.js", "--verbose"],
            "environment": { "CENTUR_PASSWORD": "fake-centur-password", "NEW_KEY": "fake-new" },
            "enabled": true,
            "timeout": 60000
        })
    );
    assert!(
        text.contains("\"CENTUR_PASSWORD\": \"fake-centur-password\", // rotated monthly\n        \"NEW_KEY\": \"fake-new\"\n"),
        "a kept key keeps its comment, the new key goes after it:\n{text}"
    );
    assert!(!text.contains("CENTUR_API_URL"));
    assert!(text.contains("\"agent-browser\": {\n      \"type\": \"local\",\n      \"command\": [\n        \"agent-browser\","));

    let jira = env.item("mcp:jira-cloud").await;
    for mcp in [
        json!({ "name": "jira-cloud", "transport": "stdio", "command": "x", "env": [{ "key": "NOT_THERE", "keep": true }] }),
        json!({ "name": "jira-cloud", "transport": "sse", "url": "https://x.invalid" }),
        json!({ "name": "jira-cloud", "transport": "stdio", "command": "x", "advanced": { "startup_timeout_sec": 5 } }),
    ] {
        rejects_with(env.update(&jira, json!({ "kind": "mcp", "mcp": mcp })).await, InvalidItem);
    }
    rejects_with(
        env.create(json!({ "kind": "mcp", "mcp": { "name": "bad name", "transport": "stdio", "command": "x" } })).await,
        InvalidName,
    );

    let rename = json!({
        "kind": "mcp",
        "mcp": {
            "name": "jira",
            "transport": "stdio",
            "command": "/usr/bin/node",
            "args": ["/srv/jira/build/index.js"],
            "env": [{ "key": "JIRA_API_TOKEN", "keep": true }, { "key": "JIRA_EMAIL", "keep": true }],
            "advanced": { "timeout": 60000 }
        }
    });
    env.update(&jira, rename).await.unwrap();
    let renamed = env.config_value().await["mcp"].clone();
    assert_eq!(renamed.get("jira-cloud"), None);
    assert_eq!(renamed["jira"]["environment"], json!({ "JIRA_API_TOKEN": "fake-jira-token", "JIRA_EMAIL": "owner@example.invalid" }));
    assert_eq!(renamed["jira"]["enabled"], true);

    env.remove(&env.item("mcp:docs").await).await.unwrap();
    assert_eq!(env.config_value().await["mcp"].get("docs"), None);
    assert!(env.config_text().await.contains("/* language servers */"));
}

/// a missing config is created as opencode.jsonc with $schema, 0600
#[rt::test]
async fn a_missing_config_is_created_as_opencode_jsonc_with_schema_0600() {
    let env = setup_with(None).await;
    assert_eq!(env.adapter.snapshot().await.unwrap().file_errors, []);
    let draft = json!({ "kind": "mcp", "mcp": { "name": "local", "transport": "stdio", "command": "run-it", "args": ["--mcp"] } });
    env.create(draft).await.unwrap();
    assert_eq!(
        env.config_value().await,
        json!({
            "$schema": "https://opencode.ai/config.json",
            "mcp": { "local": { "type": "local", "command": ["run-it", "--mcp"] } }
        })
    );
    assert_eq!(fs::stat(&env.config).await.unwrap().mode & 0o777, 0o600);
}

/// several config files: the edit goes to opencode.jsonc, overrides are honoured, a warning names them
#[rt::test]
async fn several_config_files_the_edit_goes_to_opencode_jsonc_overrides_are_honoured_a_warning_names_them() {
    let target = r#"{
  "mcp": {
    // only an override for a server defined in opencode.json
    "shared": { "enabled": false },
  },
}
"#;
    let env = setup_with(Some(target)).await;
    let file = env.at("opencode.json");
    let other = json!({ "mcp": { "shared": { "type": "remote", "url": "https://shared.invalid/mcp" }, "orphan": { "enabled": false } } });
    put(&file, &json::stringify_pretty(&other, 2));
    let snapshot = env.adapter.snapshot().await.unwrap();
    assert_eq!(snapshot.instructions.warnings.first().map(|warning| warning.code.as_str()), Some("opencode-several-config-files"));
    let shared = find(&snapshot.items, "mcp:shared");
    assert!(!shared.enabled);
    assert!(!shared.editable, "its definition lives in another file");
    assert!(!shared.deletable);
    assert!(shared.toggleable);
    assert!(has_code(shared, "opencode-defined-in-other-file"));
    assert!(has_code(find(&snapshot.items, "mcp:orphan"), "opencode-mcp-override-only"));

    // On: the override-only entry in the target goes away, opencode.json is untouched.
    let before = read(&file).await;
    env.set(shared, true).await.unwrap();
    assert_eq!(env.config_value().await["mcp"].get("shared"), None);
    assert_eq!(read(&file).await, before);
    assert!(env.item("mcp:shared").await.enabled);

    // Orphan is off in opencode.json: turning it on needs an explicit override in the target.
    env.toggle("mcp:orphan", true).await;
    assert_eq!(env.config_value().await["mcp"]["orphan"], json!({ "enabled": true }));
    assert!(env.item("mcp:orphan").await.enabled);
}

/// a config file that does not parse is reported and no config write is attempted
#[rt::test]
async fn a_config_file_that_does_not_parse_is_reported_and_no_config_write_is_attempted() {
    let broken = r#"{ "mcp": { "x": } }"#;
    let env = setup_with(Some(broken)).await;
    let snapshot = env.adapter.snapshot().await.unwrap();
    assert_eq!(snapshot.file_errors.iter().map(|error| &error.path).collect::<Vec<_>>(), [&env.config]);
    rejects_with(env.create(json!({ "kind": "mcp", "mcp": { "name": "a", "transport": "stdio", "command": "a" } })).await, ConfigUnreadable);
    let handoff = find(&snapshot.items, "skill:handoff");
    assert!(!handoff.toggleable, "skill switches write the config");
    rejects_with(env.set(handoff, false).await, NotToggleable);
    assert_eq!(env.config_text().await, broken);
    // File-backed items still work.
    let command = json!({ "name": "hello", "frontmatter": { "description": "Say hello" }, "body": "Say hello.\n" });
    env.create(json!({ "kind": "command", "document": command })).await.unwrap();
    assert!(env.item("command:hello").await.enabled);
}

// Skills

/// own skills: create, edit, rename, delete
#[rt::test]
async fn own_skills_create_edit_rename_delete() {
    let env = setup().await;
    let skill = |document: Value| json!({ "kind": "skill", "document": document });
    rejects_with(env.create(skill(json!({ "name": "review", "frontmatter": {}, "body": "x" }))).await, InvalidItem);
    rejects_with(env.create(skill(json!({ "name": "Review", "frontmatter": { "description": "d" }, "body": "x" }))).await, InvalidName);
    let draft = json!({ "name": "review", "frontmatter": { "description": "Review a diff", "license": "MIT" }, "body": "Steps\n" });
    assert_eq!(env.create(skill(draft)).await.unwrap(), ["skill:review"]);
    let file = env.at("skills/review/SKILL.md");
    assert_eq!(read(&file).await, "---\nname: review\ndescription: Review a diff\nlicense: MIT\n---\nSteps\n");
    put(&env.at("skills/review/notes.md"), "extra");
    let item = env.item("skill:review").await;
    assert!(item.editable);
    assert!(item.enabled);
    assert_eq!(item.source.r#type, ProfileItemSourceType::User);
    let detail = env.adapter.read_item(&item.id).await.unwrap();
    let ProfileItemDetail::Skill { files, .. } = detail else { panic!("not a skill detail") };
    assert_eq!(files, Some(vec!["notes.md".to_owned()]));

    let edit = json!({
        "name": "review",
        "frontmatter": { "description": "Review the current diff", "license": null },
        "body": "New steps\n"
    });
    env.update(&item, skill(edit)).await.unwrap();
    assert_eq!(read(&file).await, "---\nname: review\ndescription: Review the current diff\n---\nNew steps\n");

    let edited = env.item("skill:review").await;
    env.update(&edited, skill(json!({ "name": "code-review", "frontmatter": {}, "body": "New steps\n" }))).await.unwrap();
    assert_eq!(kind_at(&env.at("skills/review")).await, None);
    assert_eq!(
        read(&env.at("skills/code-review/SKILL.md")).await,
        "---\nname: code-review\ndescription: Review the current diff\n---\nNew steps\n"
    );
    assert_eq!(read(&env.at("skills/code-review/notes.md")).await, "extra");

    // An inherited skill cannot be edited or deleted here.
    let handoff = env.item("skill:handoff").await;
    rejects_with(env.update(&handoff, skill(json!({ "name": "handoff", "frontmatter": {}, "body": "" }))).await, NotEditable);
    rejects_with(env.remove(&handoff).await, NotDeletable);

    env.remove(&env.item("skill:code-review").await).await.unwrap();
    assert_eq!(kind_at(&env.at("skills/code-review")).await, None);
}

/// renaming a skill keeps it off and moves its permission rule
#[rt::test]
async fn renaming_a_skill_keeps_it_off_and_moves_its_permission_rule() {
    let env = setup_with(Some(r#"{ "permission": { "skill": { "review": "deny", "ask-first": "ask", "draft": "ask" } } }"#)).await;
    let rename = async |from: &str, to: &str| {
        let item = env.item(&format!("skill:{from}")).await;
        let draft = json!({ "kind": "skill", "document": { "name": to, "frontmatter": {}, "body": "" } });
        env.adapter.update(&item.id, &item.revision, to_draft(draft)).await
    };
    for name in ["review", "ask-first", "draft"] {
        put(&env.at(&format!("skills/{name}/SKILL.md")), &format!("---\nname: {name}\ndescription: d\n---\n"));
    }
    // Another skill of the same name still needs the rule.
    put(&env.in_home(".claude/skills/draft/SKILL.md"), "---\nname: draft\ndescription: d\n---\n");
    rename("review", "code-review").await.unwrap();
    rename("ask-first", "ask-later").await.unwrap();
    rename("draft", "final").await.unwrap();
    assert_eq!(
        env.config_value().await["permission"],
        json!({ "skill": { "draft": "ask", "code-review": "deny", "ask-later": "ask", "final": "ask" } })
    );
    assert!(!env.item("skill:code-review").await.enabled);

    // Off through a wildcard that does not cover the new name.
    put(&env.config, r#"{ "permission": { "skill": { "code-*": "deny" } } }"#);
    rename("code-review", "review").await.unwrap();
    assert!(!env.item("skill:review").await.enabled);

    // Deleting it leaves the other skill of that name off.
    put(&env.in_home(".claude/skills/review/SKILL.md"), "---\nname: review\ndescription: d\n---\n");
    env.remove(&env.item("skill:review").await).await.unwrap();
    assert!(!env.item("skill:review").await.enabled);

    // On against a blanket deny: it stays on, and nothing says otherwise.
    put(&env.config, r#"{ "permission": { "skill": { "*": "deny", "final": "allow" } } }"#);
    let renamed = rename("final", "last").await.unwrap();
    assert!(!renamed.notes.iter().any(|note| note.contains("turned off")), "{:?}", renamed.notes);
    assert!(env.item("skill:last").await.enabled);

    put(&env.config, "{ broken");
    rejects_with(rename("last", "again").await, ConfigUnreadable);
}

/// renaming a skill whose config write fails leaves the old one off under its own name
#[rt::test]
async fn renaming_a_skill_whose_config_write_fails_leaves_the_old_one_off_under_its_own_name() {
    let env = setup_with(None).await;
    // No room for a temp file's name beside it: every write of the config is refused.
    let real = env.in_home(&format!("{}.jsonc", "c".repeat(240)));
    let text = r#"{ "permission": { "skill": { "review": "deny" } } }"#;
    put(&real, text);
    fs::symlink(&real, &env.config).await.unwrap();
    put(&env.at("skills/review/SKILL.md"), "---\nname: review\ndescription: d\n---\n");
    let draft = json!({ "kind": "skill", "document": { "name": "code-review", "frontmatter": {}, "body": "" } });
    let refused = env.update(&env.item("skill:review").await, draft).await.unwrap_err();
    assert_eq!(refused.code(), Some("ENAMETOOLONG"));
    let items = env.items().await;
    assert!(!find(&items, "skill:review").enabled);
    assert!(!items.iter().any(|item| item.id == "skill:code-review"));
    assert_eq!(env.config_text().await, text);
}

/// skill switches write permission.skill (absent permission)
#[rt::test]
async fn skill_switches_write_permission_skill_absent_permission() {
    let env = setup().await;
    env.toggle("skill:handoff", false).await;
    let text = env.config_text().await;
    assert_eq!(jsonc(&text)["permission"], json!({ "skill": { "handoff": "deny" } }));
    let head = HOST_CONFIG.trim_end();
    assert!(text.starts_with(&head[..head.len() - 2]), "everything before the new key is untouched");
    let off = env.item("skill:handoff").await;
    assert!(!off.enabled);
    env.set(&off, true).await.unwrap();
    assert_eq!(env.config_text().await, HOST_CONFIG, "the emptied rules go away again, byte for byte");
    assert!(env.item("skill:handoff").await.enabled);
}

/// a permission action string is rewritten to the object it means before a skill is turned off
#[rt::test]
async fn a_permission_action_string_is_rewritten_to_the_object_it_means_before_a_skill_is_turned_off() {
    let env = setup_with(Some("{\n  // ask for everything\n  \"permission\": \"ask\"\n}\n")).await;
    let pdf = env.item("skill:pdf").await;
    assert!(pdf.enabled, "ask is not deny");
    env.set(&pdf, false).await.unwrap();
    let text = env.config_text().await;
    assert!(text.contains("// ask for everything"));
    assert_eq!(jsonc(&text)["permission"], json!({ "*": "ask", "skill": { "pdf": "deny" } }));
    assert!(!env.item("skill:pdf").await.enabled);
    assert!(env.item("skill:handoff").await.enabled);
}

/// a permission.skill action string keeps its meaning as the wildcard rule
#[rt::test]
async fn a_permission_skill_action_string_keeps_its_meaning_as_the_wildcard_rule() {
    let env = setup_with(Some(r#"{ "permission": { "bash": "ask", "skill": "allow" } }"#)).await;
    env.toggle("skill:pdf", false).await;
    assert_eq!(env.config_value().await["permission"], json!({ "bash": "ask", "skill": { "*": "allow", "pdf": "deny" } }));
}

/// turning a skill on past a wildcard deny adds an allow rule; a later catch-all is refused
#[rt::test]
async fn turning_a_skill_on_past_a_wildcard_deny_adds_an_allow_rule_a_later_catch_all_is_refused() {
    let env = setup_with(Some(r#"{ "permission": { "skill": { "*": "allow", "shared-*": "deny" } } }"#)).await;
    let shared = env.item("skill:shared-one").await;
    assert!(!shared.enabled);
    env.set(&shared, true).await.unwrap();
    assert_eq!(
        env.config_value().await["permission"],
        json!({ "skill": { "*": "allow", "shared-*": "deny", "shared-one": "allow" } })
    );
    assert!(env.item("skill:shared-one").await.enabled);

    // A catch-all after the skill rules wins in OpenCode: refuse rather than write a no-op.
    let trap = r#"{ "permission": { "skill": { "pdf": "allow" }, "*": "allow" } }"#;
    fs::write_file(&env.config, trap).await.unwrap();
    rejects_with(env.set(&env.item("skill:pdf").await, false).await, InvalidItem);
    assert_eq!(env.config_text().await, trap);
}

/// an own skill shadows an inherited one; other copies make one warning; skill/ and bad skills are listed
#[rt::test]
async fn an_own_skill_shadows_an_inherited_one_other_copies_make_one_warning_bad_skills_are_listed() {
    let env = setup().await;
    put(&env.at("skill/handoff/SKILL.md"), "---\nname: handoff\ndescription: Mine\n---\n");
    put(&env.in_home(".claude/skills/synced/def/pdf/SKILL.md"), "---\nname: pdf\ndescription: Again\n---\n");
    put(&env.in_home(".agents/skills/pdf/SKILL.md"), "---\nname: pdf\ndescription: Third\n---\n");
    put(&env.at("skills/nameless/SKILL.md"), "---\ndescription: No name\n---\n");
    put(&env.at("skills/quiet/SKILL.md"), "---\nname: quiet\n---\n");
    let items = env.items().await;
    let handoff = find(&items, "skill:handoff");
    assert_eq!(handoff.description.as_deref(), Some("Mine"));
    assert_eq!(handoff.source.r#type, ProfileItemSourceType::User);
    assert!(handoff.editable);
    assert_eq!(codes(handoff), ["opencode-skill-duplicate"]);
    assert!(handoff.warnings[0].message.contains(".claude/skills/handoff"));
    let pdf = find(&items, "skill:pdf");
    assert_eq!(codes(pdf).iter().filter(|code| **code == "opencode-skill-duplicate").count(), 1);
    let nameless = find(&items, "skill:nameless");
    assert!(!nameless.toggleable);
    assert!(nameless.editable, "saving it writes the missing name");
    assert!(nameless.deletable);
    assert!(has_code(nameless, "opencode-skill-no-name"));
    assert!(has_code(find(&items, "skill:quiet"), "opencode-skill-no-description"));
}

/// deleting an own skill drops its permission rule
#[rt::test]
async fn deleting_an_own_skill_drops_its_permission_rule() {
    let env = setup().await;
    let document = json!({ "name": "temp", "frontmatter": { "description": "Temp" }, "body": "" });
    env.create(json!({ "kind": "skill", "document": document })).await.unwrap();
    env.toggle("skill:temp", false).await;
    env.remove(&env.item("skill:temp").await).await.unwrap();
    assert_eq!(env.config_text().await, HOST_CONFIG);
}

// Commands

fn command(document: Value) -> Value {
    json!({ "kind": "command", "document": document })
}

/// a server, a command and an env key named like an Object.prototype member are there only when the config has them
#[rt::test]
async fn a_server_a_command_and_an_env_key_named_like_an_object_prototype_member_are_there_only_when_the_config_has_them() {
    let env =
        setup_with(Some(r#"{ "command": { "constructor": { "template": "x" }, "other": { "template": "y" } }, "mcp": {} }"#)).await;
    let server = |entries: Value| json!({ "kind": "mcp", "mcp": { "name": "constructor", "transport": "stdio", "command": "x", "env": entries } });
    put(&env.at("opencode.json"), r#"{ "mcp": {}, "command": {} }"#);
    rejects_with(env.create(server(json!([{ "key": "toString", "keep": true }]))).await, InvalidItem);
    env.create(server(json!([{ "key": "toString", "value": "1" }]))).await.unwrap();
    let created = env.item("mcp:constructor").await;
    assert_eq!(created.warnings, []);
    env.update(&created, server(json!([{ "key": "A", "value": "2" }]))).await.unwrap();
    let expected = json!({ "type": "local", "command": ["x"], "environment": { "A": "2" } });
    assert_eq!(env.config_value().await["mcp"]["constructor"], expected);

    for enabled in [false, true] {
        let command = env.item("command:constructor").await;
        assert_eq!(command.warnings, []);
        env.set(&command, enabled).await.unwrap();
    }
    assert_eq!(json::keys(env.config_value().await["command"].as_object().unwrap()), ["constructor", "other"]);
}

/// command frontmatter is validated strictly before anything is written
#[rt::test]
async fn command_frontmatter_is_validated_strictly_before_anything_is_written() {
    let env = setup().await;
    for frontmatter in [json!({ "argument-hint": "[x]" }), json!({ "subtask": "yes" }), json!({ "description": 3 }), json!({ "model": "sonnet" })] {
        rejects_with(env.create(command(json!({ "name": "c", "frontmatter": frontmatter, "body": "b" }))).await, InvalidItem);
    }
    rejects_with(env.create(command(json!({ "name": "a/b/c", "frontmatter": {}, "body": "" }))).await, InvalidName);
    assert_eq!(fs::readdir(&env.at("commands")).await.unwrap(), Vec::<String>::new());

    // A file already on disk that OpenCode would choke on is flagged.
    put(&env.at("commands/broken.md"), "---\nsubtask: maybe\n---\nx\n");
    assert!(has_code(&env.item("command:broken").await, "opencode-command-invalid"));
}

/// command files: create nested, edit, stash off and restore byte for byte, delete
#[rt::test]
async fn command_files_create_nested_edit_stash_off_and_restore_byte_for_byte_delete() {
    let env = setup().await;
    let draft = json!({
        "name": "git/pr",
        "frontmatter": { "description": "Open a PR", "agent": "build", "model": "anthropic/claude-sonnet-4", "subtask": true },
        "body": "Open a pull request for $ARGUMENTS\n"
    });
    env.create(command(draft)).await.unwrap();
    let id = "command:git/pr";
    let file = env.at("commands/git/pr.md");
    let original = read(&file).await;
    assert_eq!(
        original,
        "---\ndescription: Open a PR\nagent: build\nmodel: anthropic/claude-sonnet-4\nsubtask: true\n---\nOpen a pull request for $ARGUMENTS\n"
    );
    let pr = env.item(id).await;
    assert_eq!(pr.description.as_deref(), Some("Open a PR"));
    assert!(pr.editable);

    env.set(&pr, false).await.unwrap();
    assert_eq!(kind_at(&file).await, None, "moved aside");
    let off = env.item(id).await;
    assert!(!off.enabled);
    assert_eq!(off.stashed, Some(true));
    assert_eq!(off.description.as_deref(), Some("Open a PR"));
    let ProfileItemDetail::Command { document, .. } = env.adapter.read_item(id).await.unwrap() else { panic!("not a command detail") };
    assert_eq!(document.body, "Open a pull request for $ARGUMENTS\n");

    env.set(&off, true).await.unwrap();
    assert_eq!(read(&file).await, original);

    // A restore onto a path taken again is refused.
    env.toggle(id, false).await;
    put(&file, "someone else\n");
    let again = env.item(id).await;
    assert_eq!(again.stashed, None, "the live file wins the listing");
    assert!(has_code(&again, "opencode-stashed-copy"));
    // The copy is listed beside it, so it can be read and deleted without losing the live file.
    let copy = env.item("command:git/pr//off").await;
    assert_eq!((copy.name.as_str(), copy.enabled, copy.stashed), ("git/pr", false, Some(true)));
    rejects_with(env.set(&copy, true).await, StashConflict);
    env.remove(&copy).await.unwrap();
    assert_eq!(read(&file).await, "someone else\n");
    assert_eq!(codes(&env.item(id).await), Vec::<&str>::new());
    fs::rm(&file, RmOptions::default()).await.unwrap();
    put(&file, &original);
    env.toggle(id, false).await;
    let stashed = env.item(id).await;
    put(&file, "raced in\n");
    rejects_with(env.set(&stashed, true).await, ProfileConflict);
    fs::rm(&file, RmOptions::default()).await.unwrap();
    env.toggle(id, true).await;

    let edit = json!({ "name": "git/pr", "frontmatter": { "subtask": null, "variant": "high" }, "body": "Changed\n" });
    env.update(&env.item(id).await, command(edit)).await.unwrap();
    assert_eq!(
        read(&file).await,
        "---\ndescription: Open a PR\nagent: build\nmodel: anthropic/claude-sonnet-4\nvariant: high\n---\nChanged\n"
    );

    env.toggle(id, false).await;
    env.remove(&env.item(id).await).await.unwrap();
    assert!(!env.items().await.iter().any(|item| item.id == id));
}

/// config commands: listed, edited in place, stashed off and restored, deleted
#[rt::test]
async fn config_commands_listed_edited_in_place_stashed_off_and_restored_deleted() {
    let config = r#"{
  "$schema": "https://opencode.ai/config.json",
  "command": {
    // quick review
    "review": {
      "template": "Review $ARGUMENTS",
      "description": "Review something",
    },
  },
  "lsp": { "rust": { "disabled": true } },
}
"#;
    let env = setup_with(Some(config)).await;
    let id = "command:review";
    let review = env.item(id).await;
    assert_eq!(review.description.as_deref(), Some("Review something"));
    assert!(review.editable);
    let ProfileItemDetail::Command { document, .. } = env.adapter.read_item(id).await.unwrap() else { panic!("not a command detail") };
    assert_eq!(
        json::to_value(&document),
        json!({ "frontmatter": { "description": "Review something" }, "body": "Review $ARGUMENTS" })
    );

    let edit = json!({ "name": "review", "frontmatter": { "agent": "plan" }, "body": "Review $ARGUMENTS" });
    env.update(&review, command(edit)).await.unwrap();
    let text = env.config_text().await;
    assert!(text.contains("// quick review"));
    let edited = json!({ "template": "Review $ARGUMENTS", "description": "Review something", "agent": "plan" });
    assert_eq!(jsonc(&text)["command"]["review"], edited);

    env.toggle(id, false).await;
    assert_eq!(env.config_value().await["command"].get("review"), None);
    let off = env.item(id).await;
    assert!(!off.enabled);
    assert_eq!(off.stashed, Some(true));

    env.set(&off, true).await.unwrap();
    assert_eq!(env.config_value().await["command"]["review"], edited);
    assert_eq!(env.config_value().await["lsp"], json!({ "rust": { "disabled": true } }));

    env.remove(&env.item(id).await).await.unwrap();
    assert!(!env.items().await.iter().any(|item| item.id == id));
}

// Plugins

fn plugin(spec: &str) -> Value {
    json!({ "kind": "plugin", "plugin": { "spec": spec } })
}

/// plugins: install npm and file specs, stash off and restore in place, delete; the status plugin is locked
#[rt::test]
async fn plugins_install_stash_off_and_restore_in_place_delete_the_status_plugin_is_locked() {
    let env = setup().await;
    env.create(plugin("opencode-wakatime@1.2.3")).await.unwrap();
    let local_plugin = env.in_home("plugins/mine.js");
    put(&local_plugin, "export default {};\n");
    env.create(plugin(&local_plugin)).await.unwrap();
    assert_eq!(env.config_value().await["plugin"], json!(["opencode-wakatime@1.2.3", local_plugin]));

    let outside = env.root.write("elsewhere.js", "export default {};\n");
    rejects_with(env.create(plugin(&outside)).await, InvalidRequest);
    rejects_with(env.create(plugin("./rel.js")).await, InvalidItem);
    rejects_with(env.create(plugin("Not A Package")).await, InvalidItem);
    rejects_with(env.create(plugin("opencode-wakatime@2.0.0")).await, ItemExists);
    rejects_with(env.create(json!({ "kind": "plugin", "plugin": { "plugin": "x", "marketplace": "y" } })).await, InvalidItem);

    let waka = env.item("plugin:opencode-wakatime@1.2.3").await;
    assert_eq!(json::to_value(&waka.meta), json!({ "source": "npm", "version": "1.2.3" }));
    env.set(&waka, false).await.unwrap();
    assert_eq!(env.config_value().await["plugin"], json!([local_plugin]));
    let off = env.item(&waka.id).await;
    assert!(!off.enabled);
    env.set(&off, true).await.unwrap();
    assert_eq!(env.config_value().await["plugin"], json!(["opencode-wakatime@1.2.3", local_plugin]), "back at its index");

    env.remove(&env.item(&format!("plugin:{local_plugin}")).await).await.unwrap();
    assert_eq!(env.config_value().await["plugin"], json!(["opencode-wakatime@1.2.3"]));

    let status = env.item("plugin:plugin/orquester-status.js").await;
    rejects_with(env.set(&status, false).await, ItemLocked);
    rejects_with(env.remove(&status).await, ItemLocked);
    assert_eq!(read(&env.at("plugin/orquester-status.js")).await, STATUS_PLUGIN);
}

/// plugin files are stashed off and restored
#[rt::test]
async fn plugin_files_are_stashed_off_and_restored() {
    let env = setup().await;
    let file = env.at("plugins/notify.ts");
    let text = "export default async () => ({});\n";
    put(&file, text);
    let item = env.item("plugin:plugins/notify.ts").await;
    assert!(item.toggleable);
    env.set(&item, false).await.unwrap();
    assert_eq!(kind_at(&file).await, None);
    let off = env.item(&item.id).await;
    assert_eq!(off.stashed, Some(true));
    env.set(&off, true).await.unwrap();
    assert_eq!(read(&file).await, text);
    env.remove(&env.item(&item.id).await).await.unwrap();
    assert_eq!(kind_at(&file).await, None);
}

// Instructions, copy

/// instructions read and write against their revision
#[rt::test]
async fn instructions_read_and_write_against_their_revision() {
    let env = setup().await;
    let file = env.at("AGENTS.md");
    let current = env.adapter.read_instructions().await.unwrap();
    assert_eq!(current.text, "# Global rules\n\nBe brief.\n");
    rejects_with(env.adapter.write_instructions("x", "stale").await, ProfileConflict);
    env.adapter.write_instructions("# Rules\n", &current.info.revision).await.unwrap();
    assert_eq!(read(&file).await, "# Rules\n");

    fs::rm(&file, RmOptions::default()).await.unwrap();
    let missing = env.adapter.read_instructions().await.unwrap();
    assert!(!missing.info.exists);
    assert_eq!(missing.info.revision, "");
    env.adapter.write_instructions("new\n", "").await.unwrap();
    assert_eq!(read(&file).await, "new\n");
}

/// export carries real MCP values and a skill copy; import honours the conflict policy
#[rt::test]
async fn export_carries_real_mcp_values_and_a_skill_copy_import_honours_the_conflict_policy() {
    let env = setup().await;
    let strings = |pairs: &[(&str, &str)]| pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
    let exported = env.adapter.export_item("mcp:centur").await.unwrap();
    let server = PortableMcpServer {
        name: "centur".to_owned(),
        transport: McpTransport::Stdio,
        command: Some("/usr/bin/node".to_owned()),
        args: Some(vec!["/srv/centur-mcp/dist/index.js".to_owned()]),
        env: Some(strings(&[("CENTUR_API_URL", "https://centur.invalid/api"), ("CENTUR_PASSWORD", "fake-centur-password")])),
        advanced: json!({ "timeout": 60000 }).as_object().cloned(),
        ..Default::default()
    };
    assert_eq!(exported, PortableItem::Mcp { server });
    let imported = env.adapter.import_item(exported, KeepBoth).await.unwrap();
    assert_eq!(imported.item_ids, ["mcp:centur-2"]);
    assert_eq!(
        env.config_value().await["mcp"]["centur-2"],
        json!({
            "type": "local",
            "command": ["/usr/bin/node", "/srv/centur-mcp/dist/index.js"],
            "environment": { "CENTUR_API_URL": "https://centur.invalid/api", "CENTUR_PASSWORD": "fake-centur-password" },
            "timeout": 60000
        })
    );

    let skill = env.adapter.export_item("skill:handoff").await.unwrap();
    let PortableItem::Skill { dir, .. } = &skill else { panic!("not a skill") };
    let dir = dir.clone();
    assert_ne!(dir, env.in_home(".claude/skills/handoff"), "a copy the caller owns");
    let result = env.adapter.import_item(skill, KeepBoth).await.unwrap();
    assert_eq!(result.item_ids, ["skill:handoff-2"]);
    assert_eq!(
        read(&env.at("skills/handoff-2/SKILL.md")).await,
        "---\nname: handoff-2\ndescription: Write a handoff\n---\nBody\n"
    );
    fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await.unwrap();
    assert_eq!(fs::readdir(&agent_profile_imports_dir(&env.appdir)).await.unwrap(), Vec::<String>::new(), "nothing left behind");

    let portable = |name: &str, frontmatter: Value, body: &str| PortableItem::Command {
        name: name.to_owned(),
        frontmatter: frontmatter_from_json(frontmatter.as_object().unwrap()),
        body: body.to_owned(),
    };
    env.adapter.import_item(portable("hi", json!({ "description": "Hi" }), "Hi\n"), Fail).await.unwrap();
    assert_eq!(read(&env.at("commands/hi.md")).await, "---\ndescription: Hi\n---\nHi\n");
    rejects_with(env.adapter.import_item(portable("hi2", json!({ "allowed-tools": "Bash" }), ""), Fail).await, InvalidItem);
}

// Behaviour checked against the real OpenCode 1.18.32

/// frontmatter is written for OpenCode's YAML 1.1 reader: values it would retype are quoted, also on a body-only edit
#[rt::test]
async fn frontmatter_is_written_for_the_yaml_1_1_reader_values_it_would_retype_are_quoted_also_on_a_body_only_edit() {
    let env = setup().await;
    let draft = json!({ "name": "c1", "frontmatter": { "description": "2024-01-01", "agent": "1_000" }, "body": "Do it" });
    env.create(command(draft)).await.unwrap();
    assert_eq!(read(&env.at("commands/c1.md")).await, "---\ndescription: \"2024-01-01\"\nagent: \"1_000\"\n---\nDo it");

    // A valid, quoted file keeps its quotes when only the body changes.
    put(&env.at("commands/rel.md"), "---\ndescription: \"1:30\"\n---\nOld\n");
    let rel = env.item("command:rel").await;
    assert_eq!(rel.warnings, []);
    env.update(&rel, command(json!({ "name": "rel", "frontmatter": {}, "body": "New\n" }))).await.unwrap();
    assert_eq!(read(&env.at("commands/rel.md")).await, "---\ndescription: \"1:30\"\n---\nNew\n");

    // Unquoted, OpenCode reads a date: the whole config fails to load. Flagged.
    put(&env.at("commands/bad.md"), "---\ndescription: 2024-01-01\n---\nX\n");
    assert_eq!(codes(&env.item("command:bad").await), ["opencode-command-invalid"]);

    let dated = json!({ "name": "dated", "frontmatter": { "description": "2024-01-01" }, "body": "b" });
    env.create(json!({ "kind": "skill", "document": dated })).await.unwrap();
    assert_eq!(read(&env.at("skills/dated/SKILL.md")).await, "---\nname: dated\ndescription: \"2024-01-01\"\n---\nb");
    put(&env.at("skills/undated/SKILL.md"), "---\nname: undated\ndescription: 2024-01-01\n---\nb\n");
    assert_eq!(codes(&env.item("skill:undated").await), ["opencode-skill-invalid"]);
}

/// a `key: value: more` line loads through OpenCode's own fallback, so it is neither skipped nor unreadable
#[rt::test]
async fn a_key_value_more_line_loads_through_opencodes_own_fallback_so_it_is_neither_skipped_nor_unreadable() {
    let env = setup().await;
    put(&env.in_home(".claude/skills/colon/SKILL.md"), "---\nname: colon\ndescription: Use when: the user asks\n---\nbody\n");
    put(&env.at("commands/colcmd.md"), "---\ndescription: Review: the current diff\n---\nDo it\n");
    let skill = env.item("skill:colon").await;
    assert_eq!(skill.description.as_deref(), Some("Use when: the user asks"));
    assert_eq!((skill.enabled, skill.toggleable, codes(&skill)), (true, true, vec![]));
    env.set(&skill, false).await.unwrap();
    assert!(!env.item("skill:colon").await.enabled);

    let colcmd = env.item("command:colcmd").await;
    assert_eq!((colcmd.editable, codes(&colcmd), colcmd.description.as_deref()), (true, vec![], Some("Review: the current diff")));
    env.update(&colcmd, command(json!({ "name": "colcmd", "frontmatter": {}, "body": "Again\n" }))).await.unwrap();
    assert_eq!(read(&env.at("commands/colcmd.md")).await, "---\ndescription: \"Review: the current diff\"\n---\nAgain\n");
}

/// a skill that loads only through OpenCode's own fallback is exported with frontmatter every agent reads
#[rt::test]
async fn a_skill_that_loads_only_through_opencodes_own_fallback_is_exported_with_frontmatter_every_agent_reads() {
    let env = setup().await;
    put(&env.at("skills/colon/SKILL.md"), "---\nname: colon\ndescription: Use when: the user asks\n---\nbody\n");
    let PortableItem::Skill { dir, .. } = env.adapter.export_item("skill:colon").await.unwrap() else { panic!("not a skill") };
    assert_eq!(
        read(&path::join(&[&dir, "SKILL.md"])).await,
        "---\nname: colon\ndescription: \"Use when: the user asks\"\n---\nbody\n"
    );
}

/// a skill switch carries a blanket deny from tools or another file instead of dropping it
#[rt::test]
async fn a_skill_switch_carries_a_blanket_deny_from_tools_or_another_file_instead_of_dropping_it() {
    for (target, other) in [
        ("{\n  \"tools\": { \"skill\": false }\n}\n", None),
        ("{}\n", Some(r#"{ "permission": { "skill": "deny" } }"#)),
        ("{}\n", Some(r#"{ "tools": { "skill": false } }"#)),
    ] {
        let env = setup_with(Some(target)).await;
        if let Some(other) = other {
            put(&env.at("config.json"), other);
        }
        let before = env.items().await;
        assert!(before.iter().filter(|i| i.kind == ProfileItemKind::Skill).all(|i| !i.enabled), "a blanket deny turns every skill off");
        env.toggle("skill:handoff", true).await;
        let after = env.items().await;
        let on: Vec<_> = after.iter().filter(|i| i.kind == ProfileItemKind::Skill && i.enabled).map(|i| i.id.as_str()).collect();
        assert_eq!(on, ["skill:handoff"], "no other skill turned on ({target} / {other:?})");
        assert_eq!(env.config_value().await["permission"]["skill"], json!({ "*": "deny", "handoff": "allow" }));
    }
}

/// an MCP server switched off with the newer `disabled` key is off, and an edit keeps it off
#[rt::test]
async fn an_mcp_server_switched_off_with_the_newer_disabled_key_is_off_and_an_edit_keeps_it_off() {
    let config = "{\n  \"mcp\": {\n    \"v2\": { \"type\": \"remote\", \"url\": \"https://a.invalid/\", \"disabled\": true }\n  }\n}\n";
    let env = setup_with(Some(config)).await;
    let v2 = env.item("mcp:v2").await;
    assert!(!v2.enabled);
    env.update(&v2, json!({ "kind": "mcp", "mcp": { "name": "v2", "transport": "http", "url": "https://b.invalid/" } })).await.unwrap();
    assert_eq!(env.config_value().await["mcp"]["v2"], json!({ "type": "remote", "url": "https://b.invalid/", "enabled": false }));
    assert!(!env.item("mcp:v2").await.enabled);

    put(&env.config, config);
    env.toggle("mcp:v2", true).await;
    assert_eq!(env.config_value().await["mcp"]["v2"], json!({ "type": "remote", "url": "https://a.invalid/" }));
    assert!(env.item("mcp:v2").await.enabled);
}

/// a config key set twice refuses the edit instead of changing the copy OpenCode ignores
#[rt::test]
async fn a_config_key_set_twice_refuses_the_edit_instead_of_changing_the_copy_opencode_ignores() {
    let text = r#"{
  "mcp": { "x": { "type": "remote", "url": "https://a.invalid/" } },
  "lsp": {},
  "mcp": { "x": { "type": "remote", "url": "https://b.invalid/" } }
}
"#;
    let env = setup_with(Some(text)).await;
    rejects_with(env.set(&env.item("mcp:x").await, false).await, ConfigUnreadable);
    assert_eq!(env.config_text().await, text);
}

/// replacing a skill never deletes a folder that holds a skill of another name
#[rt::test]
async fn replacing_a_skill_never_deletes_a_folder_that_holds_a_skill_of_another_name() {
    let env = setup().await;
    let file = env.at("skills/report/SKILL.md");
    let text = "---\nname: zzz\ndescription: Z\n---\nz\n";
    put(&file, text);
    let document = json!({ "name": "report", "frontmatter": { "description": "P" }, "body": "p" });
    rejects_with(env.create_with(json!({ "kind": "skill", "document": document }), Replace).await, InvalidItem);
    assert_eq!(read(&file).await, text);
}

/// a command's frontmatter name is the one OpenCode uses: warned, and a create under it is a clash
#[rt::test]
async fn a_commands_frontmatter_name_is_the_one_opencode_uses_warned_and_a_create_under_it_is_a_clash() {
    let env = setup().await;
    put(&env.at("commands/named.md"), "---\nname: other\ndescription: d\n---\nX\n");
    assert_eq!(codes(&env.item("command:named").await), ["opencode-command-renamed"]);
    let other = || command(json!({ "name": "other", "frontmatter": {}, "body": "Y" }));
    rejects_with(env.create(other()).await, ItemExists);
    rejects_with(env.create_with(other(), Replace).await, InvalidItem);
}

/// a command is not renamed onto the frontmatter name of another file
#[rt::test]
async fn a_command_is_not_renamed_onto_the_frontmatter_name_of_another_file() {
    let env = setup_with(Some(r#"{ "command": { "configured": { "template": "x" } } }"#)).await;
    put(&env.at("commands/named.md"), "---\nname: other\n---\nX\n");
    put(&env.at("commands/foo.md"), "Y\n");
    let rename = async |id: &str| {
        let item = env.item(id).await;
        env.update(&item, command(json!({ "name": "other", "frontmatter": {}, "body": "Z\n" }))).await
    };
    rejects_with(rename("command:foo").await, ItemExists);
    rejects_with(rename("command:configured").await, ItemExists);
    assert_eq!(rename("command:named").await.unwrap(), ["command:other"], "the file itself may take that name");
}

/// plugins and config commands turned off and on keep their order and their own text
#[rt::test]
async fn plugins_and_config_commands_turned_off_and_on_keep_their_order_and_their_own_text() {
    let config = r#"{
  "plugin": [
    "p1",
    ["p2", { "o": 1 }], // tuned
    "p3"
  ],
  "command": {
    // review things
    "review": {
      "template": "Review", // the prompt
      "description": "Review"
    },
    "other": { "template": "x" }
  }
}
"#;
    let env = setup_with(Some(config)).await;
    for (id, enabled) in [
        ("plugin:p1", false),
        ("plugin:p3", false),
        ("plugin:p1", true),
        ("plugin:p3", true),
        ("plugin:p2", false),
        ("plugin:p2", true),
        ("command:review", false),
        ("command:review", true),
    ] {
        env.toggle(id, enabled).await;
    }
    let text = env.config_text().await;
    let value = jsonc(&text);
    assert_eq!(value["plugin"], json!(["p1", ["p2", { "o": 1 }], "p3"]));
    assert!(text.contains(r#"["p2", { "o": 1 }]"#), "the tuple keeps its own layout");
    assert!(text.contains("    // review things\n    \"review\": {\n      \"template\": \"Review\", // the prompt"), "{text}");
    assert_eq!(value["command"].as_object().unwrap().keys().collect::<Vec<_>>(), ["review", "other"]);
}

/// a config with a byte-order mark is edited and keeps it
#[rt::test]
async fn a_config_with_a_byte_order_mark_is_edited_and_keeps_it() {
    let env = setup_with(Some("\u{feff}{\n  \"mcp\": { \"x\": { \"type\": \"remote\", \"url\": \"https://a.invalid/\" } }\n}\n")).await;
    env.toggle("mcp:x", false).await;
    let text = env.config_text().await;
    assert!(text.starts_with("\u{feff}{"));
    assert_eq!(jsonc(&text)["mcp"]["x"]["enabled"], false);
}

/// an agent's own permission rules that override a skill are warned about
#[rt::test]
async fn an_agents_own_permission_rules_that_override_a_skill_are_warned_about() {
    let env = setup_with(Some("{\n  \"agent\": { \"build\": { \"permission\": { \"skill\": { \"handoff\": \"deny\" } } } }\n}\n")).await;
    let handoff = env.item("skill:handoff").await;
    assert!(handoff.enabled);
    assert_eq!(codes(&handoff), ["opencode-skill-agent-override"]);
    assert!(handoff.warnings[0].message.contains("build"));
}

/// Orquester's status plugin cannot be listed again as a plugin spec
#[rt::test]
async fn orquesters_status_plugin_cannot_be_listed_again_as_a_plugin_spec() {
    let env = setup().await;
    rejects_with(env.create(plugin(&env.at("plugin/orquester-status.js"))).await, ItemLocked);
}
