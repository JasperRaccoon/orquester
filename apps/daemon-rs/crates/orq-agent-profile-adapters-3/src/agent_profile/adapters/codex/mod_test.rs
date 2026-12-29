//! Port of apps/daemon/src/agent-profile/adapters/codex/index.test.ts, but for its one case that drives the profile service, its routes and an
//! MCP call ("enabling an installed plugin reads its VERSION directory …"): that needs crates above this one and is `orq-adapter-codex-7`'s.
//!
//! The app-server client's deadlines never fire here (see [`MockTimers`]): this suite tests the adapter, not them.
use super::codex_config_client::{CodexAppServerClient, CodexConfigMethod};
use super::test_support::{MockTimers, fake_app_server};
use super::*;
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableMcpServer;
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_agent_profile_infra_2::agent_profile::infra::ProfileBackupsOptions;
use orq_api_5::api_pkg::AgentProfileErrorCode as Code;
use orq_config_3::config_pkg::agent_profile_backups_dir;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;

const SECRETS: [&str; 3] = ["hunter2-secret", "hdr-secret-value", "https://centur.invalid"];
const FAIL: ProfileConflictPolicy = ProfileConflictPolicy::Fail;

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

/// Runs before each call that reaches the app-server.
type OnCall = Rc<dyn Fn(CodexConfigMethod)>;

/// A client between the adapter and the real one.
struct Wrapped {
    client: Rc<CodexAppServerClient>,
    on_call: OnCall,
    closing: Rc<RefCell<Vec<Promise<Result<()>>>>>,
}
impl CodexConfigClient for Wrapped {
    fn call_raw(&self, method: CodexConfigMethod, params: Value, options: CodexConfigCallOptions) -> Promise<Result<Value>> {
        (self.on_call)(method);
        self.client.call_raw(method, params, options)
    }
    fn close(&self) -> Promise<Result<()>> {
        let done = self.client.close();
        self.closing.borrow_mut().push(done.clone());
        done
    }
}

struct Fixture {
    adapter: Rc<CodexProfileAdapter>,
    root: TempDir,
    home: String,
    codex_home: String,
    appdir: String,
    accounts: Rc<RefCell<Vec<String>>>,
    mkt: String,
    log: String,
    /// What a test runs before each call of the config API.
    on_call: Rc<RefCell<Option<OnCall>>>,
    /// Runs whenever the adapter lists the account homes (a test's hook into a mutation).
    on_account_homes: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
    bin: Rc<RefCell<String>>,
    closing: Rc<RefCell<Vec<Promise<Result<()>>>>>,
    _timers: MockTimers,
}

fn read(path: &str) -> String {
    sync::read_file_to_string(path).unwrap()
}

fn is_missing(path: &str) -> bool {
    sync::lstat_opt(path).unwrap().is_none()
}

fn managed_command(appdir: &str, event: &str) -> String {
    format!("'{appdir}/daemon/hooks/agent-hook.sh' codex {event}")
}

fn skill_text(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\nBody.\n")
}

fn hash(snake: &str, handler: &Value, matcher: Option<&str>) -> String {
    codex_hook_hash(snake, handler.as_object().unwrap(), matcher).unwrap()
}

/// A temp tree shaped like this host's real ~/.codex (secrets replaced) and two managed account homes.
fn fixture() -> Fixture {
    let root = temp_dir("codex-profile-");
    let home = root.join("home");
    let codex_home = join(&[&home, ".codex"]);
    let appdir = root.join("appdir");
    let mkt = root.join("mkt");
    let log = root.join("requests.ndjson");

    // Marketplace with two plugins that each ship a skill; only `hello` is installed.
    let manifest = json!({
        "name": "test-mkt",
        "interface": { "displayName": "Test marketplace" },
        "plugins": [
            { "name": "hello", "source": { "source": "local", "path": "./plugins/hello" } },
            { "name": "other", "source": { "source": "local", "path": "./plugins/other" } },
        ],
    });
    root.write("mkt/.agents/plugins/marketplace.json", json::stringify(&manifest));
    let write_plugin = |dir: &str, plugin: &str| {
        let manifest = json!({
            "name": plugin, "version": "1.2.3", "description": format!("The {plugin} plugin."),
            "interface": { "shortDescription": format!("Says {plugin}") },
        });
        root.write(&format!("{dir}/.codex-plugin/plugin.json"), json::stringify(&manifest));
        root.write(&format!("{dir}/skills/{plugin}-skill/SKILL.md"), skill_text(&format!("{plugin}-skill"), &format!("From {plugin}.")));
    };
    write_plugin("mkt/plugins/hello", "hello");
    write_plugin("mkt/plugins/other", "other");
    write_plugin("home/.codex/plugins/cache/test-mkt/hello/1.2.3", "hello");

    // Account homes: config.toml and hooks.json symlinked to the system ones, as syncAccountHome does.
    let accounts = ["a1", "a2"].map(|id| join(&[&appdir, "daemon", "agent-accounts", "codex", id, "home"]));
    for account in &accounts {
        link_account(&codex_home, account);
    }

    let managed = |event: &str| json!({ "type": "command", "command": managed_command(&appdir, event), "timeout": 10 });
    let user_stop = json!({ "type": "command", "command": "notify-send done", "timeout": 30 });
    let hooks = json!({ "hooks": {
        "SessionStart": [{ "hooks": [managed("SessionStart")] }],
        "PreToolUse": [{ "matcher": "*", "hooks": [managed("PreToolUse")] }],
        "Stop": [{ "hooks": [user_stop] }, { "hooks": [managed("Stop")] }],
    } });
    root.write("home/.codex/hooks.json", format!("{}\n", json::stringify_pretty(&hooks, 2)));

    let mut state = "[hooks.state]\n\n".to_owned();
    for home in [&codex_home].into_iter().chain(&accounts) {
        for (position, trusted) in [
            ("session_start:0:0", hash("session_start", &managed("SessionStart"), None)),
            ("pre_tool_use:0:0", hash("pre_tool_use", &managed("PreToolUse"), Some("*"))),
            ("stop:0:0", hash("stop", &user_stop, None)),
            ("stop:1:0", hash("stop", &managed("Stop"), None)),
        ] {
            state += &format!("[hooks.state.\"{home}/hooks.json:{position}\"]\nenabled = true\ntrusted_hash = \"{trusted}\"\n\n");
        }
    }
    let config = format!(
        r#"# Codex config (fixture shaped like the host's)
model = "gpt-5.5"
model_reasoning_effort = "xhigh" # keep me

[projects."/w/p"]
trust_level = "trusted"

[mcp_servers.centur]
command = "/usr/bin/node"
args = ["/srv/centur/index.js"]

[mcp_servers.centur.env]
CENTUR_API_URL = "https://centur.invalid"
CENTUR_PASSWORD = "hunter2-secret"

[mcp_servers.web]
url = "https://mcp.invalid/mcp"
http_headers = {{ "X-Api-Key" = "hdr-secret-value" }}
startup_timeout_sec = 20
custom_future_field = "kept"

[marketplaces.test-mkt]
source_type = "local"
source = "{mkt}"

[plugins."hello@test-mkt"]
enabled = true

[plugins."ghost@test-mkt"]
enabled = true

{state}[notice]
hide_rate_limit_model_nudge = true
"#
    );
    sync::chmod(&root.write("home/.codex/config.toml", config), 0o600).unwrap();

    root.write("home/.codex/AGENTS.md", "# Global\nBe brief.\n");
    root.write("home/.codex/AGENTS.override.md", "Override!\n");
    root.write("home/.codex/skills/.system/imagegen/SKILL.md", skill_text("imagegen", "Make images."));
    root.write("home/.codex/skills/handoff/SKILL.md", skill_text("handoff", "Write a handoff."));
    root.write("skill-sources/chdb-sql/SKILL.md", skill_text("chdb-sql", "SQL on files."));
    sync::symlink(&root.join("skill-sources/chdb-sql"), &join(&[&codex_home, "skills", "chdb-sql"])).unwrap();
    root.write("home/.agents/skills/shared-one/SKILL.md", skill_text("shared-one", "Shared."));
    root.write("home/.codex/prompts/old.md", "---\ndescription: An old prompt\n---\nDo it.\n");

    let accounts = Rc::new(RefCell::new(accounts.to_vec()));
    let on_call: Rc<RefCell<Option<OnCall>>> = Rc::default();
    let on_account_homes: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::default();
    let closing: Rc<RefCell<Vec<Promise<Result<()>>>>> = Rc::default();
    let bin = Rc::new(RefCell::new("/usr/local/bin/codex".to_owned()));

    let (listed, on_listing) = (accounts.clone(), on_account_homes.clone());
    let ctx = ProfileAdapterContext {
        homes: resolve_agent_homes(&rt::Env::new(), Some(&home)),
        appdir: appdir.clone(),
        bin: None,
        account_homes: Rc::new(move || {
            let run = on_listing.borrow().clone();
            if let Some(run) = run {
                run();
            }
            let homes = listed.borrow().clone();
            Box::pin(async move { Ok(homes) })
        }),
        logger: Rc::new(Quiet),
        now: Rc::new(Date::now),
    };
    let (before_call, closed, requests) = (on_call.clone(), closing.clone(), log.clone());
    let config_client: CodexConfigClientFactory = Rc::new(move |options| {
        let before_call = before_call.clone();
        Rc::new(Wrapped {
            client: CodexAppServerClient::new(fake_app_server(&options.codex_home, &options.home, &requests)),
            on_call: Rc::new(move |method| {
                let run = before_call.borrow().clone();
                if let Some(run) = run {
                    run(method);
                }
            }),
            closing: closed.clone(),
        })
    });
    let now = bin.clone();
    let deps = CodexProfileAdapterDeps {
        backups: Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(&appdir), now: None })),
        config_client: Some(config_client),
        bin: Some(Rc::new(move || Some(now.borrow().clone()))),
    };
    let adapter = CodexProfileAdapter::new(ctx, deps);
    let _timers = MockTimers::enable();
    Fixture { adapter, root, home, codex_home, appdir, accounts, mkt, log, on_call, on_account_homes, bin, closing, _timers }
}

/// An account home whose `config.toml` and `hooks.json` are links to the system ones.
fn link_account(codex_home: &str, account: &str) {
    sync::mkdir(account, fs::MkdirOptions::RECURSIVE).unwrap();
    for file in ["config.toml", "hooks.json"] {
        sync::symlink(&join(&[codex_home, file]), &join(&[account, file])).unwrap();
    }
}

fn profile_error(error: &Error) -> &AgentProfileError {
    error.downcast_ref().unwrap_or_else(|| panic!("expected AgentProfileError, got {error:?}"))
}

#[track_caller]
fn assert_fails<T>(answer: Result<T>, code: Code, status: i64) {
    let error = answer.err().expect("it must fail");
    assert_eq!((profile_error(&error).code, profile_error(&error).status), (code, status), "{}", error.message());
}

fn codes(warnings: &[ProfileItemWarning]) -> Vec<&str> {
    warnings.iter().map(|warning| warning.code.as_str()).collect()
}

fn draft<T: serde::de::DeserializeOwned>(value: Value) -> T {
    json::from_value(value).unwrap()
}

/// `{ kind: "mcp", mcp }`.
fn mcp_draft(mcp: Value) -> ProfileItemDraft {
    ProfileItemDraft::Mcp { mcp: draft(mcp) }
}
fn hook_draft(hook: Value) -> ProfileItemDraft {
    ProfileItemDraft::Hook { hook: draft(hook) }
}
fn skill_draft(document: Value) -> ProfileItemDraft {
    ProfileItemDraft::Skill { document: draft(document) }
}

impl Fixture {
    fn config_file(&self) -> String {
        join(&[&self.codex_home, "config.toml"])
    }
    fn hooks_file(&self) -> String {
        join(&[&self.codex_home, "hooks.json"])
    }
    fn skill_file(&self, name: &str) -> String {
        join(&[&self.codex_home, "skills", name, SKILL_FILE])
    }
    fn config(&self) -> Value {
        toml_patch::parse(read(&self.config_file())).unwrap().to_json().unwrap().into()
    }
    /// `config.hooks.state[key]`.
    fn state(&self, path: &str, position: &str) -> Option<Value> {
        self.config()["hooks"]["state"].get(format!("{path}:{position}")).cloned()
    }
    fn hooks(&self) -> Value {
        json::parse(&read(&self.hooks_file())).unwrap()["hooks"].clone()
    }
    /// The `hooks.json` paths Codex keys state by: the system one, then the accounts'.
    fn hooks_paths(&self) -> Vec<String> {
        let accounts = self.accounts.borrow();
        [self.codex_home.clone()].iter().chain(accounts.iter()).map(|home| join(&[home, "hooks.json"])).collect()
    }
    async fn items(&self) -> Vec<ProfileItem> {
        self.adapter.snapshot().await.unwrap().items
    }
    async fn item(&self, id: &str) -> ProfileItem {
        self.items().await.into_iter().find(|item| item.id == id).unwrap_or_else(|| panic!("item {id} is not listed"))
    }
    async fn item_named(&self, name: &str) -> ProfileItem {
        self.items().await.into_iter().find(|item| item.name == name).unwrap_or_else(|| panic!("no item named {name}"))
    }
    async fn set_enabled(&self, id: &str, enabled: bool) {
        let item = self.item(id).await;
        self.adapter.set_enabled(id, &item.revision, enabled).await.unwrap();
    }
    async fn remove(&self, id: &str) {
        let item = self.item(id).await;
        self.adapter.remove(id, &item.revision).await.unwrap();
    }
    async fn update(&self, id: &str, draft: ProfileItemDraft) -> AdapterMutationResult {
        let item = self.item(id).await;
        self.adapter.update(id, &item.revision, draft).await.unwrap()
    }
    async fn create(&self, draft: ProfileItemDraft) -> Result<AdapterMutationResult> {
        self.adapter.create(draft, FAIL).await
    }
    fn requests(&self, method: &str) -> Vec<Value> {
        let text = sync::read_file_to_string(&self.log).unwrap_or_default();
        let all = text.split('\n').filter(|line| !line.is_empty()).map(|line| json::parse(line).unwrap());
        all.filter(|request| method.is_empty() || request["method"] == method).collect()
    }
    fn last_pid(&self) -> i64 {
        json::int(&self.requests("").last().unwrap()["pid"]).unwrap()
    }
    /// Someone edits config.toml between the adapter's read and its write.
    fn race_config_writes(&self) {
        let file = self.config_file();
        let edit = move |method| {
            if method == CodexConfigMethod::ConfigBatchWrite {
                sync::write_file(&file, format!("{}# edited meanwhile\n", read(&file))).unwrap();
            }
        };
        self.on_call.replace(Some(Rc::new(edit)));
    }
    async fn close(self) {
        self.adapter.close().await.unwrap();
    }
}

// --- snapshot ---

/// lists every kind with its source, switches and warnings, and no secret
#[rt::test(paused)]
async fn lists_every_kind_and_no_secret() {
    use ProfileItemSourceType::{Bundled, Inherited, Orquester, Plugin, User};
    let f = fixture();
    let snapshot = f.adapter.snapshot().await.unwrap();
    let item = |id: &str| snapshot.items.iter().find(|item| item.id == id).unwrap_or_else(|| panic!("no {id}"));
    let meta = |id: &str, key: &str| item(id).meta.as_ref().and_then(|meta| meta.get(key)).cloned();
    let switches = |item: &ProfileItem| (item.editable, item.deletable, item.toggleable, item.source.r#type);
    assert_eq!(snapshot.file_errors, []);

    assert!(item("mcp:centur").enabled);
    assert_eq!(meta("mcp:centur", "transport").as_deref(), Some("stdio"));
    assert_eq!(meta("mcp:web", "transport").as_deref(), Some("http"));

    assert_eq!(switches(item("skill:handoff")), (true, true, true, User));
    item("skill:chdb-sql");
    assert_eq!(switches(item("skill:system/imagegen")), (false, false, true, Bundled));
    assert_eq!(switches(item("skill:agents/shared-one")), (false, false, true, Inherited));
    let plugin_skill = &item("skill:hello:hello-skill").source;
    assert_eq!((plugin_skill.r#type, plugin_skill.plugin_id.as_deref()), (Plugin, Some("hello@test-mkt")));

    assert!(item("plugin:hello@test-mkt").enabled);
    assert_eq!(item("plugin:hello@test-mkt").warnings, []);
    assert_eq!(meta("plugin:hello@test-mkt", "version").as_deref(), Some("1.2.3"));
    assert_eq!(codes(&item("plugin:ghost@test-mkt").warnings), ["plugin-cache-missing"]);
    assert!(item("marketplace:test-mkt").deletable);

    let (locked, own): (Vec<_>, Vec<_>) = snapshot.items.iter().filter(|item| item.kind == ProfileItemKind::Hook).partition(|item| item.locked);
    assert_eq!((locked.len(), own.len()), (3, 1));
    for item in locked {
        assert_eq!(switches(item), (false, false, false, Orquester));
    }
    assert_eq!(own[0].name, "notify-send done");
    assert_eq!(own[0].warnings, [], "the user hook is trusted");

    let prompt = item("command:old");
    assert_eq!((prompt.enabled, prompt.toggleable, prompt.editable, prompt.deletable), (false, false, false, true));
    assert_eq!(prompt.warnings[0].code, "codex-prompts-deprecated");

    assert!(snapshot.instructions.exists);
    assert_eq!(snapshot.instructions.lines, 2);
    assert_eq!(codes(&snapshot.instructions.warnings), ["agents-override"]);

    let text = json::stringify(&json!([snapshot.items, snapshot.instructions, snapshot.file_errors]));
    for secret in SECRETS {
        assert!(!text.contains(secret), "snapshot leaks {secret}");
    }
    f.close().await;
}

/// warns about an untrusted hook with a Trust action, and trust() fixes it on every path
#[rt::test(paused)]
async fn warns_about_an_untrusted_hook_and_trust_fixes_it() {
    let f = fixture();
    let mut hooks = f.hooks();
    hooks["UserPromptSubmit"] = json!([{ "hooks": [{ "type": "command", "command": "echo hand-added" }] }]);
    sync::write_file(&f.hooks_file(), json::stringify(&json!({ "hooks": hooks }))).unwrap();
    let item = f.item_named("echo hand-added").await;
    let warnings: Vec<_> = item.warnings.iter().map(|w| (w.code.as_str(), w.action)).collect();
    assert_eq!(warnings, [("hook-untrusted", Some(ProfileItemWarningAction::Trust))]);
    f.adapter.trust(&item.id, &item.revision).unwrap().await.unwrap();
    assert_eq!(f.item(&item.id).await.warnings, []);
    f.close().await;
}

/// reports an unreadable config.toml and refuses to write it
#[rt::test(paused)]
async fn reports_an_unreadable_config_and_refuses_to_write_it() {
    let f = fixture();
    sync::write_file(&f.config_file(), "model = = 1\n").unwrap();
    let snapshot = f.adapter.snapshot().await.unwrap();
    assert_eq!(snapshot.file_errors.iter().map(|error| &error.path).collect::<Vec<_>>(), [&f.config_file()]);
    assert!(snapshot.items.iter().any(|item| item.id == "skill:handoff"), "disk items still listed");
    assert_fails(f.create(mcp_draft(json!({ "name": "x", "transport": "stdio", "command": "x" }))).await, Code::ConfigUnreadable, 409);
    f.close().await;
}

/// reports an unparseable hooks.json
#[rt::test(paused)]
async fn reports_an_unparseable_hooks_json() {
    let f = fixture();
    sync::write_file(&f.hooks_file(), "{nope").unwrap();
    let snapshot = f.adapter.snapshot().await.unwrap();
    assert_eq!(snapshot.file_errors.iter().map(|error| &error.path).collect::<Vec<_>>(), [&f.hooks_file()]);
    assert_fails(f.create(hook_draft(json!({ "event": "Stop", "command": "x" }))).await, Code::ConfigUnreadable, 409);
    f.close().await;
}

// --- mcp ---

/// masks secrets in readItem
#[rt::test(paused)]
async fn masks_secrets_in_read_item() {
    let f = fixture();
    let centur = json::to_value(&f.adapter.read_item("mcp:centur").await.unwrap());
    assert_eq!(centur["kind"], "mcp");
    assert_eq!(centur["mcp"]["env"], json!([{ "key": "CENTUR_API_URL", "set": true }, { "key": "CENTUR_PASSWORD", "set": true }]));
    let web = json::to_value(&f.adapter.read_item("mcp:web").await.unwrap());
    assert_eq!(web["mcp"]["headers"], json!([{ "key": "X-Api-Key", "set": true }]));
    assert_eq!(web["mcp"]["advanced"], json!({ "startup_timeout_sec": 20 }));
    let text = json::stringify(&json!([centur, web]));
    assert!(SECRETS.iter().all(|secret| !text.contains(secret)));
    f.close().await;
}

/// creates, edits (keeping a secret and unknown fields), toggles and deletes through config/batchWrite
#[rt::test(paused)]
async fn creates_edits_toggles_and_deletes_a_server() {
    let f = fixture();
    let created = f
        .create(mcp_draft(json!({
            "name": "jira", "transport": "stdio", "command": "node", "args": ["jira.js"],
            "env": [{ "key": "JIRA_TOKEN", "value": "tok-123" }],
            "advanced": { "tool_timeout_sec": 60, "enabled_tools": ["search"] },
        })))
        .await
        .unwrap();
    assert_eq!(created.item_ids, ["mcp:jira"]);
    assert_eq!(
        f.config()["mcp_servers"]["jira"],
        json!({
            "command": "node", "args": ["jira.js"], "env": { "JIRA_TOKEN": "tok-123" }, "tool_timeout_sec": 60, "enabled_tools": ["search"],
        })
    );
    let text = read(&f.config_file());
    assert!(text.starts_with("# Codex config (fixture shaped like the host's)\n"), "comments kept");
    assert!(text.contains("# keep me"));

    let same = || mcp_draft(json!({ "name": "jira", "transport": "stdio", "command": "x" }));
    assert_fails(f.create(same()).await, Code::ItemExists, 409);
    let both = f.adapter.create(same(), ProfileConflictPolicy::KeepBoth).await.unwrap();
    assert_eq!(both.item_ids, ["mcp:jira-2"]);

    // Edit web: keep the header, change the URL; the unknown field survives.
    f.update(
        "mcp:web",
        mcp_draft(json!({
            "name": "web", "transport": "http", "url": "https://mcp2.invalid/mcp", "headers": [{ "key": "X-Api-Key", "keep": true }],
            "advanced": { "startup_timeout_sec": 30, "bearer_token_env_var": "WEB_TOKEN" },
        })),
    )
    .await;
    assert_eq!(
        f.config()["mcp_servers"]["web"],
        json!({
            "url": "https://mcp2.invalid/mcp", "http_headers": { "X-Api-Key": "hdr-secret-value" }, "startup_timeout_sec": 30,
            "bearer_token_env_var": "WEB_TOKEN", "custom_future_field": "kept",
        })
    );

    // Switch centur to http: stdio fields go, env with it.
    f.update("mcp:centur", mcp_draft(json!({ "name": "centur", "transport": "http", "url": "https://centur.invalid/mcp" }))).await;
    assert_eq!(f.config()["mcp_servers"]["centur"], json!({ "url": "https://centur.invalid/mcp" }));

    // Off = enabled = false; on = the key removed.
    f.set_enabled("mcp:jira", false).await;
    assert_eq!(f.config()["mcp_servers"]["jira"]["enabled"], false);
    assert!(!f.item("mcp:jira").await.enabled);
    f.set_enabled("mcp:jira", true).await;
    assert_eq!(f.config()["mcp_servers"]["jira"].get("enabled"), None);
    f.remove("mcp:jira").await;
    assert_eq!(f.config()["mcp_servers"].get("jira"), None);

    // Every write carried the version it read, and asked for a reload.
    for write in f.requests("config/batchWrite") {
        assert!(write["params"]["expectedVersion"].as_str().unwrap().starts_with("sha256:"));
        assert_eq!(write["params"]["reloadUserConfig"], true);
    }
    f.close().await;
}

/// renames a server and preserves secret values
#[rt::test(paused)]
async fn renames_a_server_and_preserves_secret_values() {
    let f = fixture();
    let keep = json!([{ "key": "CENTUR_API_URL", "keep": true }, { "key": "CENTUR_PASSWORD", "keep": true }]);
    let renamed = json!({ "name": "centur2", "transport": "stdio", "command": "/usr/bin/node", "env": keep });
    assert_eq!(f.update("mcp:centur", mcp_draft(renamed)).await.item_ids, ["mcp:centur2"]);
    let servers = f.config()["mcp_servers"].clone();
    assert_eq!(servers.get("centur"), None);
    assert_eq!(servers["centur2"]["env"], json!({ "CENTUR_API_URL": "https://centur.invalid", "CENTUR_PASSWORD": "hunter2-secret" }));
    f.close().await;
}

/// refuses bad drafts before writing
#[rt::test(paused)]
async fn refuses_bad_drafts_before_writing() {
    let f = fixture();
    let before = read(&f.config_file());
    assert_fails(f.create(mcp_draft(json!({ "name": "x", "transport": "sse", "url": "https://x.invalid" }))).await, Code::InvalidItem, 400);
    assert_fails(f.create(mcp_draft(json!({ "name": "bad name", "transport": "stdio", "command": "x" }))).await, Code::InvalidName, 400);
    let nothing_to_keep = json!({ "name": "x", "transport": "stdio", "command": "x", "env": [{ "key": "NEW", "keep": true }] });
    assert_fails(f.create(mcp_draft(nothing_to_keep)).await, Code::InvalidItem, 400);
    assert_eq!(read(&f.config_file()), before);
    f.close().await;
}

/// answers 409 on a stale item revision and on a config version conflict
#[rt::test(paused)]
async fn answers_409_on_a_stale_revision_and_a_version_conflict() {
    let f = fixture();
    assert_fails(f.adapter.set_enabled("mcp:centur", "stale", false).await, Code::ProfileConflict, 409);
    f.race_config_writes();
    let item = f.item("mcp:centur").await;
    assert_fails(f.adapter.set_enabled(&item.id, &item.revision, false).await, Code::ProfileConflict, 409);
    assert_eq!(f.config()["mcp_servers"]["centur"].get("enabled"), None, "nothing written");
    f.close().await;
}

/// exports real values and imports a portable server
#[rt::test(paused)]
async fn exports_real_values_and_imports_a_portable_server() {
    let f = fixture();
    let PortableItem::Mcp { server } = f.adapter.export_item("mcp:centur").await.unwrap() else { panic!("not an MCP server") };
    let env = server.env.clone().unwrap();
    assert_eq!(env["CENTUR_PASSWORD"], "hunter2-secret");
    let copied = PortableItem::Mcp { server: PortableMcpServer { name: "copied".to_owned(), ..server } };
    f.adapter.import_item(copied, FAIL).await.unwrap();
    assert_eq!(f.config()["mcp_servers"]["copied"]["env"], json!(env));
    f.close().await;
}

/// An app-server of another version, answering fixed texts; `config/batchWrite`'s params are kept.
struct Scripted {
    writes: Rc<RefCell<Vec<Value>>>,
}
impl CodexConfigClient for Scripted {
    fn call_raw(&self, method: CodexConfigMethod, params: Value, _options: CodexConfigCallOptions) -> Promise<Result<Value>> {
        let answer = match method {
            CodexConfigMethod::ConfigRead => json!({ "layers": [
                { "name": { "type": "project", "file": { "path": "x" } }, "version": null, "config": null },
                { "name": { "type": "user", "profile": 1 }, "config": { "mcp_servers": { "a": { "command": "x" } } }, "disabledReason": {} },
            ] }),
            CodexConfigMethod::SkillsList => json!({ "data": [{ "cwd": null, "skills": [
                { "name": "imagegen", "path": "/s", "scope": "system", "enabled": true, "pluginId": null, "shortDescription": 5 },
            ] }] }),
            CodexConfigMethod::HooksList => json!({ "data": [{ "hooks": [{
                "key": "k", "eventName": "stop", "source": "plugin", "pluginId": "p@m", "command": "c", "enabled": true, "timeoutSec": null,
                "statusMessage": 1, "isManaged": null,
            }] }] }),
            CodexConfigMethod::PluginInstalled => json!({ "marketplaces": [{ "name": "m", "path": null, "plugins": [
                { "id": "p@m", "name": "p", "installed": true, "version": 2, "source": null },
            ] }] }),
            _ => {
                self.writes.borrow_mut().push(params);
                Value::Null
            }
        };
        Promise::resolved(Ok(answer))
    }
    fn close(&self) -> Promise<Result<()>> {
        Promise::resolved(Ok(()))
    }
}

/// TS casts the app-server's answers and never reads a write's result: an odd field costs only itself, a missing config version is sent as
/// none, and a write that answered `null` is done.
#[rt::test(paused)]
async fn tolerates_odd_answers_of_the_app_server() {
    let f = fixture();
    let writes: Rc<RefCell<Vec<Value>>> = Rc::default();
    let scripted = writes.clone();
    let deps = CodexProfileAdapterDeps {
        config_client: Some(Rc::new(move |_| Rc::new(Scripted { writes: scripted.clone() }))),
        ..f.adapter.deps.clone()
    };
    let adapter = CodexProfileAdapter::new(f.adapter.ctx.clone(), deps);
    let snapshot = adapter.snapshot().await.unwrap();
    assert_eq!(snapshot.file_errors, []);
    let listed = |id: &str| snapshot.items.iter().any(|item| item.id == id);
    assert!(listed("skill:system/imagegen") && listed("plugin:p@m"));
    assert!(snapshot.items.iter().any(|item| item.kind == ProfileItemKind::Hook && item.name == "c"));

    let server = snapshot.items.iter().find(|item| item.id == "mcp:a").unwrap();
    adapter.set_enabled("mcp:a", &server.revision, false).await.unwrap();
    let edit = json!({ "keyPath": "mcp_servers.a.enabled", "value": false, "mergeStrategy": "replace" });
    assert_eq!(*writes.borrow(), [json!({ "edits": [edit], "reloadUserConfig": true })]);
    adapter.create(hook_draft(json!({ "event": "Stop", "command": "say" })), FAIL).await.unwrap();
    assert_eq!(f.hooks()["Stop"].as_array().unwrap().len(), 3, "the edited hooks.json stays");
}

// --- skills ---

/// creates, edits, toggles by path and deletes a user skill
#[rt::test(paused)]
async fn creates_edits_toggles_and_deletes_a_user_skill() {
    let f = fixture();
    let review = |description: &str, body: &str| skill_draft(json!({ "name": "review", "frontmatter": { "description": description }, "body": body }));
    f.create(review("Review diffs.", "Look.\n")).await.unwrap();
    let file = f.skill_file("review");
    assert_eq!(read(&file), "---\nname: review\ndescription: Review diffs.\n---\nLook.\n");
    f.update("skill:review", review("Review changes.", "Look harder.\n")).await;
    assert_eq!(read(&file), "---\nname: review\ndescription: Review changes.\n---\nLook harder.\n");

    f.set_enabled("skill:review", false).await;
    assert_eq!(f.config()["skills"]["config"], json!([{ "path": file, "enabled": false }]));
    assert!(!f.item("skill:review").await.enabled);
    f.set_enabled("skill:review", true).await;
    assert_eq!(f.config().get("skills"), None);
    f.remove("skill:review").await;
    assert!(is_missing(&path::dirname(&file)));
    f.close().await;
}

/// toggles a symlinked skill by its realpath, and deleting it removes only the link
#[rt::test(paused)]
async fn toggles_a_symlinked_skill_and_removes_only_the_link() {
    let f = fixture();
    f.set_enabled("skill:chdb-sql", false).await;
    let real = f.root.join("skill-sources/chdb-sql/SKILL.md");
    assert_eq!(f.config()["skills"]["config"], json!([{ "path": real, "enabled": false }]));
    f.remove("skill:chdb-sql").await;
    assert!(is_missing(&join(&[&f.codex_home, "skills", "chdb-sql"])));
    assert!(sync::stat(&real).unwrap().is_file(), "the link's target is untouched");
    assert_eq!(f.config().get("skills"), None, "the switch of the removed skill is dropped");
    f.close().await;
}

/// deleting or renaming a link to a shared skill that is off leaves the shared skill off
#[rt::test(paused)]
async fn deleting_or_renaming_a_link_to_a_shared_skill_leaves_it_off() {
    let f = fixture();
    let shared = join(&[&f.home, ".agents", "skills", "shared-one"]);
    for link in ["link-a", "link-b"] {
        sync::symlink(&shared, &join(&[&f.codex_home, "skills", link])).unwrap();
    }
    f.set_enabled("skill:link-a", false).await;
    f.remove("skill:link-a").await;
    f.update("skill:link-b", skill_draft(json!({ "name": "own", "frontmatter": {}, "body": "Mine.\n" }))).await;
    assert_eq!(
        f.config()["skills"]["config"],
        json!([{ "path": join(&[&shared, SKILL_FILE]), "enabled": false }, { "path": f.skill_file("own"), "enabled": false }])
    );
    assert!(!f.item("skill:agents/shared-one").await.enabled);
    f.close().await;
}

/// toggles bundled and plugin skills by name and shared skills by path, and never edits them
#[rt::test(paused)]
async fn toggles_bundled_and_plugin_skills_by_name_and_never_edits_them() {
    let f = fixture();
    for id in ["skill:system/imagegen", "skill:hello:hello-skill", "skill:agents/shared-one"] {
        f.set_enabled(id, false).await;
    }
    assert_eq!(
        f.config()["skills"]["config"],
        json!([
            { "name": "imagegen", "enabled": false },
            { "name": "hello:hello-skill", "enabled": false },
            { "path": join(&[&f.home, ".agents", "skills", "shared-one", SKILL_FILE]), "enabled": false },
        ])
    );
    let bundled = f.item("skill:system/imagegen").await;
    assert!(!bundled.enabled);
    let edit = skill_draft(json!({ "name": "imagegen", "frontmatter": {}, "body": "" }));
    assert_fails(f.adapter.update(&bundled.id, &bundled.revision, edit).await, Code::NotEditable, 403);
    assert_fails(f.adapter.remove(&bundled.id, &bundled.revision).await, Code::NotDeletable, 403);
    let shared = f.item("skill:agents/shared-one").await;
    assert_fails(f.adapter.remove(&shared.id, &shared.revision).await, Code::NotDeletable, 403);
    f.close().await;
}

/// renames a skill, keeping its off switch
#[rt::test(paused)]
async fn renames_a_skill_keeping_its_off_switch() {
    let f = fixture();
    f.set_enabled("skill:handoff", false).await;
    let renamed = f.update("skill:handoff", skill_draft(json!({ "name": "hand-off", "frontmatter": {}, "body": "Renamed.\n" }))).await;
    assert_eq!(renamed.item_ids, ["skill:hand-off"]);
    assert!(is_missing(&path::dirname(&f.skill_file("handoff"))));
    assert!(!f.item("skill:hand-off").await.enabled);
    assert_eq!(f.config()["skills"]["config"], json!([{ "path": f.skill_file("hand-off"), "enabled": false }]));
    f.close().await;
}

/// renaming an off skill whose switch cannot be written leaves only the old one
#[rt::test(paused)]
async fn renaming_an_off_skill_whose_switch_cannot_be_written_leaves_only_the_old_one() {
    let f = fixture();
    f.set_enabled("skill:handoff", false).await;
    let off = f.item("skill:handoff").await;
    let (file, text) = (f.config_file(), read(&f.config_file()));
    f.on_call.replace(Some(Rc::new(move |method| {
        if method == CodexConfigMethod::SkillsConfigWrite {
            sync::write_file(&file, "[broken").unwrap();
        }
    })));
    let renamed = skill_draft(json!({ "name": "hand-off", "frontmatter": {}, "body": "Renamed.\n" }));
    assert_fails(f.adapter.update(&off.id, &off.revision, renamed).await, Code::AgentCliFailed, 502);
    assert!(is_missing(&path::dirname(&f.skill_file("hand-off"))));
    sync::write_file(&f.config_file(), text).unwrap();
    assert!(!f.item("skill:handoff").await.enabled);
    f.close().await;
}

/// says which symlinks a renamed skill lost
#[rt::test(paused)]
async fn says_which_symlinks_a_renamed_skill_lost() {
    let f = fixture();
    let scripts = join(&[&f.codex_home, "skills", "handoff", "scripts"]);
    sync::mkdir(&scripts, fs::MkdirOptions::RECURSIVE).unwrap();
    sync::symlink("/bin/true", &join(&[&scripts, "tool"])).unwrap();
    let renamed = f.update("skill:handoff", skill_draft(json!({ "name": "hand-off", "frontmatter": {}, "body": "Renamed.\n" }))).await;
    assert_eq!(renamed.notes, ["Left out while renaming (symlinks): scripts/tool."]);
    f.close().await;
}

/// exports a skill as a copy and imports one
#[rt::test(paused)]
async fn exports_a_skill_as_a_copy_and_imports_one() {
    let f = fixture();
    let PortableItem::Skill { name, dir } = f.adapter.export_item("skill:handoff").await.unwrap() else { panic!("not a skill") };
    assert_ne!(dir, path::dirname(&f.skill_file("handoff")));
    f.adapter.import_item(PortableItem::Skill { name, dir }, ProfileConflictPolicy::KeepBoth).await.unwrap();
    assert!(read(&f.skill_file("handoff-2")).contains("name: handoff-2"));
    let command = PortableItem::Command { name: "x".to_owned(), frontmatter: Default::default(), body: String::new() };
    assert_fails(f.adapter.import_item(command, FAIL).await, Code::InvalidItem, 400);
    f.close().await;
}

// --- hooks ---

/// inserts a new hook before the managed group and re-keys every account path
#[rt::test(paused)]
async fn inserts_a_new_hook_before_the_managed_group_and_re_keys() {
    let f = fixture();
    let paths = f.hooks_paths();
    let managed_stop = f.hooks()["Stop"][1]["hooks"][0]["command"].clone();
    let (stop_before, managed_before) = (paths.iter().map(|path| f.state(path, "stop:0:0")).collect::<Vec<_>>(), f.state(&paths[0], "stop:1:0"));

    let result = f.create(hook_draft(json!({ "event": "Stop", "command": "say finished", "timeoutSec": 20, "matcher": "ignored" }))).await.unwrap();
    assert_eq!(result.item_ids.len(), 1);
    let stop = f.hooks()["Stop"].clone();
    let commands: Vec<_> = stop.as_array().unwrap().iter().map(|group| group["hooks"][0]["command"].clone()).collect();
    assert_eq!(commands, [json!("notify-send done"), json!("say finished"), managed_stop], "the new group sits before Orquester's, which stays last");
    assert_eq!(stop[1], json!({ "hooks": [{ "type": "command", "command": "say finished", "timeout": 20 }] }), "no matcher on Stop");

    for (path, stop_before) in paths.iter().zip(stop_before) {
        assert_eq!(f.state(path, "stop:1:0").unwrap()["enabled"], true);
        assert_eq!(f.state(path, "stop:2:0"), managed_before, "managed trust moved");
        assert_eq!(f.state(path, "stop:0:0"), stop_before);
        assert_eq!(f.state(path, "session_start:0:0").unwrap()["enabled"], true, "other events untouched");
    }
    // The new hook is listed trusted and on.
    let item = f.item(&result.item_ids[0]).await;
    assert_eq!(item.warnings, []);
    assert!(item.enabled);
    f.close().await;
}

/// toggles a hook on every path, edits it (re-trusted) and deletes it (shifting the rest back)
#[rt::test(paused)]
async fn toggles_edits_and_deletes_a_hook_on_every_path() {
    let f = fixture();
    let paths = f.hooks_paths();
    let id = f.item_named("notify-send done").await.id;
    f.set_enabled(&id, false).await;
    assert!(paths.iter().all(|path| f.state(path, "stop:0:0").unwrap()["enabled"] == false));
    assert!(!f.item(&id).await.enabled);

    let edited = f.update(&id, hook_draft(json!({ "event": "Stop", "command": "notify-send finished", "timeoutSec": 5 }))).await;
    assert_eq!(f.hooks()["Stop"][0]["hooks"][0], json!({ "type": "command", "command": "notify-send finished", "timeout": 5 }));
    assert!(paths.iter().all(|path| f.state(path, "stop:0:0").unwrap()["enabled"] == false));
    assert_eq!(f.item(&edited.item_ids[0]).await.warnings, [], "the edited hook is trusted anew");

    let managed = f.state(&paths[0], "stop:1:0");
    f.remove(&edited.item_ids[0]).await;
    assert_eq!(f.hooks()["Stop"].as_array().unwrap().len(), 1);
    for path in &paths {
        assert_eq!(f.state(path, "stop:0:0"), managed, "managed moved back to 0");
        assert_eq!(f.state(path, "stop:1:0"), None);
    }
    f.close().await;
}

/// an edited hook in a group with an empty matcher stays trusted
#[rt::test(paused)]
async fn an_edited_hook_in_a_group_with_an_empty_matcher_stays_trusted() {
    let f = fixture();
    let mut hooks = f.hooks();
    hooks["PreToolUse"].as_array_mut().unwrap().insert(0, json!({ "matcher": "", "hooks": [{ "type": "command", "command": "a" }] }));
    sync::write_file(&f.hooks_file(), json::stringify(&json!({ "hooks": hooks }))).unwrap();
    let id = f.item_named("a").await.id;
    let edited = f.update(&id, hook_draft(json!({ "event": "PreToolUse", "command": "b" }))).await;
    assert_eq!(f.hooks()["PreToolUse"][0], json!({ "matcher": "", "hooks": [{ "type": "command", "command": "b" }] }));
    assert_eq!(f.item(&edited.item_ids[0]).await.warnings, []);
    f.close().await;
}

/// moves a hook to another event on edit
#[rt::test(paused)]
async fn moves_a_hook_to_another_event_on_edit() {
    let f = fixture();
    let system = f.hooks_file();
    let id = f.item_named("notify-send done").await.id;
    let (tool_before, stop_before) = (f.state(&system, "pre_tool_use:0:0"), f.state(&system, "stop:1:0"));
    let updated = f.update(&id, hook_draft(json!({ "event": "PreToolUse", "matcher": "Bash", "command": "notify-send done" }))).await;
    assert_eq!(f.hooks()["Stop"].as_array().unwrap().len(), 1);
    assert_eq!(f.hooks()["PreToolUse"][0], json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "notify-send done" }] }));
    assert_eq!(f.item(&updated.item_ids[0]).await.warnings, []);
    assert_eq!(f.state(&system, "pre_tool_use:1:0"), tool_before, "managed PreToolUse moved to 1");
    assert_eq!(f.state(&system, "stop:0:0"), stop_before);
    f.close().await;
}

/// refuses to touch Orquester's managed hooks
#[rt::test(paused)]
async fn refuses_to_touch_managed_hooks() {
    let f = fixture();
    let before = read(&f.hooks_file());
    let managed: Vec<_> = f.items().await.into_iter().filter(|item| item.locked).collect();
    assert_eq!(managed.len(), 3);
    for item in managed {
        assert_fails(f.adapter.set_enabled(&item.id, &item.revision, false).await, Code::ItemLocked, 403);
        assert_fails(f.adapter.remove(&item.id, &item.revision).await, Code::ItemLocked, 403);
        let edit = hook_draft(json!({ "event": "Stop", "command": "x" }));
        assert_fails(f.adapter.update(&item.id, &item.revision, edit).await, Code::ItemLocked, 403);
    }
    assert_eq!(read(&f.hooks_file()), before);
    assert_fails(f.create(hook_draft(json!({ "event": "Nope", "command": "x" }))).await, Code::InvalidItem, 400);
    f.close().await;
}

/// keeps hooks.json and its links intact when writing through the account-home symlinks' target
#[rt::test(paused)]
async fn keeps_the_account_home_links_intact() {
    let f = fixture();
    f.create(hook_draft(json!({ "event": "SessionEnd", "command": "bye" }))).await.unwrap();
    for account in f.accounts.borrow().iter() {
        assert_eq!(sync::readlink(&join(&[account, "hooks.json"])).unwrap(), f.hooks_file());
        assert_eq!(sync::readlink(&join(&[account, "config.toml"])).unwrap(), f.config_file());
    }
    assert_eq!(sync::stat(&f.config_file()).unwrap().mode & 0o777, 0o600);
    f.close().await;
}

/// puts hooks.json back when the state write fails
#[rt::test(paused)]
async fn puts_hooks_json_back_when_the_state_write_fails() {
    let f = fixture();
    f.race_config_writes();
    let before = read(&f.hooks_file());
    assert_fails(f.create(hook_draft(json!({ "event": "Stop", "command": "x" }))).await, Code::ProfileConflict, 409);
    assert_eq!(read(&f.hooks_file()), before);
    f.close().await;
}

/// warns about a hook an account home does not trust, and trust() writes it there
#[rt::test(paused)]
async fn warns_about_a_hook_an_account_home_does_not_trust() {
    let f = fixture();
    // An account added after the hook was trusted: its hooks.json link carries no trust entry yet.
    let late = join(&[&f.appdir, "daemon", "agent-accounts", "codex", "a3", "home"]);
    link_account(&f.codex_home, &late);
    f.accounts.borrow_mut().push(late.clone());

    let item = f.item_named("notify-send done").await;
    let warnings: Vec<_> = item.warnings.iter().map(|w| (w.code.as_str(), w.action)).collect();
    assert_eq!(warnings, [("hook-untrusted-elsewhere", Some(ProfileItemWarningAction::Trust))]);
    let is_quiet = |item: &ProfileItem| !item.locked || item.warnings.is_empty();
    assert!(f.items().await.iter().all(is_quiet), "Orquester's own hooks are trusted by its installer");

    f.adapter.trust(&item.id, &item.revision).unwrap().await.unwrap();
    let trusted = |path: &str| f.state(path, "stop:0:0").unwrap()["trusted_hash"].clone();
    assert_eq!(trusted(&join(&[&late, "hooks.json"])), trusted(&f.hooks_file()));
    assert_eq!(f.item(&item.id).await.warnings, []);
    f.close().await;
}

/// keys an account home reached through a symlink by its realpath too, as Codex canonicalizes CODEX_HOME
#[rt::test(paused)]
async fn keys_a_symlinked_account_home_by_its_realpath_too() {
    let f = fixture();
    let real = f.root.join("elsewhere/a4/home");
    link_account(&f.codex_home, &real);
    let linked = join(&[&f.appdir, "daemon", "agent-accounts", "codex", "a4"]);
    sync::mkdir(&linked, fs::MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(&real, &join(&[&linked, "home"])).unwrap();
    f.accounts.borrow_mut().push(join(&[&linked, "home"]));
    // What a session of that account (CODEX_HOME=<linked>/home) keys its hooks by: the realpath.
    let canonical = join(&[&sync::realpath(&real).unwrap(), "hooks.json"]);
    let managed = f.state(&f.hooks_file(), "stop:1:0").unwrap();
    let entry = format!("\n[hooks.state.\"{canonical}:stop:1:0\"]\nenabled = true\ntrusted_hash = {}\n", managed["trusted_hash"]);
    sync::write_file(&f.config_file(), read(&f.config_file()) + &entry).unwrap();

    let created = f.create(hook_draft(json!({ "event": "Stop", "command": "say finished" }))).await.unwrap();
    assert_eq!(f.state(&canonical, "stop:2:0"), Some(managed), "managed trust moved");
    assert_eq!(f.state(&canonical, "stop:1:0").unwrap()["enabled"], true);
    assert_eq!(f.item(&created.item_ids[0]).await.warnings, []);
    f.close().await;
}

/// refuses to overwrite a hooks.json rewritten while the mutation ran
#[rt::test(paused)]
async fn refuses_to_overwrite_a_hooks_json_rewritten_meanwhile() {
    let f = fixture();
    let (file, state_before) = (f.hooks_file(), read(&f.config_file()));
    let rewrites = Rc::new(Cell::new(0));
    let count = rewrites.clone();
    f.on_account_homes.replace(Some(Rc::new(move || {
        let mut doc = json::parse(&read(&file)).unwrap();
        doc["hooks"]["SessionEnd"] = json!([{ "hooks": [{ "type": "command", "command": "added meanwhile" }] }]);
        sync::write_file(&file, json::stringify(&doc)).unwrap();
        count.set(count.get() + 1);
    })));
    assert_fails(f.create(hook_draft(json!({ "event": "Stop", "command": "x" }))).await, Code::ProfileConflict, 409);
    assert!(rewrites.get() > 0);
    f.on_account_homes.replace(None);
    assert_eq!(f.hooks()["SessionEnd"][0]["hooks"][0]["command"], "added meanwhile", "the other writer's change survives");
    assert_eq!(f.hooks()["Stop"].as_array().unwrap().len(), 2);
    assert_eq!(read(&f.config_file()), state_before);
    f.close().await;
}

/// replaces and terminates the app-server when the registry's codex binary moves
#[rt::test(paused)]
async fn replaces_the_app_server_when_the_binary_moves() {
    let f = fixture();
    f.items().await;
    let old_pid = f.last_pid();
    f.bin.replace("/new/bin/codex".to_owned());
    f.items().await;
    let closing = f.closing.borrow().clone();
    assert_eq!(closing.len(), 1);
    rt::promise::all(closing).await.unwrap();
    assert_eq!(rt::process::kill(old_pid, 0).unwrap_err().code(), Some("ESRCH"), "the previous app-server process exited");
    assert_ne!(f.last_pid(), old_pid);
    rt::process::kill(f.last_pid(), 0).expect("the replacement app-server is running");
    f.close().await;
}

// --- plugins and marketplaces ---

/// toggles, uninstalls and installs a plugin through the app-server
#[rt::test(paused)]
async fn toggles_uninstalls_and_installs_a_plugin() {
    let f = fixture();
    let hello = "plugin:hello@test-mkt";
    f.set_enabled(hello, false).await;
    assert_eq!(f.config()["plugins"]["hello@test-mkt"], json!({ "enabled": false }));
    assert!(!f.item(hello).await.enabled);
    assert_eq!(f.adapter.read_item(hello).await.unwrap().kind(), ProfileItemKind::Plugin);
    f.remove(hello).await;
    assert_eq!(f.config()["plugins"].get("hello@test-mkt"), None);
    assert!(is_missing(&join(&[&f.codex_home, "plugins", "cache", "test-mkt", "hello"])));

    let install = ProfileItemDraft::Plugin { plugin: draft(json!({ "plugin": "other", "marketplace": "test-mkt" })) };
    assert_eq!(f.create(install).await.unwrap().item_ids, ["plugin:other@test-mkt"]);
    assert_eq!(f.item("plugin:other@test-mkt").await.warnings, []);
    let manifest = join(&[&f.mkt, ".agents", "plugins", "marketplace.json"]);
    assert_eq!(f.requests("plugin/install")[0]["params"], json!({ "pluginName": "other", "marketplacePath": manifest }));
    let spec = ProfileItemDraft::Plugin { plugin: draft(json!({ "spec": "npm-thing" })) };
    assert_fails(f.create(spec).await, Code::InvalidItem, 400);
    f.close().await;
}

/// pluginSource: the plugin's directory inside the marketplace checkout, whose root (not its manifest) is the pinned checkout
#[rt::test(paused)]
async fn plugin_source_is_inside_the_marketplace_checkout() {
    let f = fixture();
    let location = f.adapter.plugin_source("test-mkt", "other").unwrap().await.unwrap();
    assert_eq!(location.marketplace_dir.as_ref(), Some(&f.mkt), "plugin/list names the manifest; the checkout is its root");
    assert_eq!(location.source, PluginSource::Local { dir: join(&[&f.mkt, "plugins", "other"]) });
    assert_fails(f.adapter.plugin_source("test-mkt", "ghost").unwrap().await, Code::InvalidRequest, 400);
    assert_fails(f.adapter.plugin_source("nope", "other").unwrap().await, Code::ItemNotFound, 404);
    f.close().await;
}

/// lists a marketplace's plugins, removes and adds a marketplace
#[rt::test(paused)]
async fn lists_removes_and_adds_a_marketplace() {
    let f = fixture();
    let plugins = f.adapter.list_marketplace_plugins("test-mkt").unwrap().await.unwrap();
    assert_eq!(plugins.iter().map(|p| (p.name.as_str(), p.installed)).collect::<Vec<_>>(), [("hello", true), ("other", false)]);
    let ProfileItemDetail::Marketplace { marketplace, .. } = f.adapter.read_item("marketplace:test-mkt").await.unwrap() else {
        panic!("not a marketplace")
    };
    let source = MarketplaceSource::Path { path: f.mkt.clone() };
    assert_eq!(marketplace.source, source);
    f.remove("marketplace:test-mkt").await;
    assert_eq!(json::get(&f.config(), &["marketplaces", "test-mkt"]), None);
    let added = f.create(ProfileItemDraft::Marketplace { marketplace: MarketplaceDraft { name: None, source } }).await.unwrap();
    assert_eq!(added.item_ids, ["marketplace:test-mkt"]);
    assert_eq!(f.requests("marketplace/add")[0]["params"], json!({ "source": f.mkt }));
    f.close().await;
}

// --- commands and instructions ---

/// deletes a legacy prompt and refuses to create one
#[rt::test(paused)]
async fn deletes_a_legacy_prompt_and_refuses_to_create_one() {
    let f = fixture();
    let prompt = f.item("command:old").await;
    let command = |name: &str| ProfileItemDraft::Command { document: draft(json!({ "name": name, "frontmatter": {}, "body": "" })) };
    assert_fails(f.adapter.update(&prompt.id, &prompt.revision, command("old")).await, Code::NotEditable, 403);
    assert_fails(f.adapter.set_enabled(&prompt.id, &prompt.revision, true).await, Code::NotToggleable, 403);
    let ProfileItemDetail::Command { document, .. } = f.adapter.read_item(&prompt.id).await.unwrap() else { panic!("not a command") };
    assert_eq!(json::to_value(&document), json!({ "frontmatter": { "description": "An old prompt" }, "body": "Do it.\n" }));
    assert_eq!(f.adapter.export_item(&prompt.id).await.unwrap().kind(), ProfileCopyableKind::Command);
    f.adapter.remove(&prompt.id, &prompt.revision).await.unwrap();
    assert!(is_missing(&join(&[&f.codex_home, "prompts", "old.md"])));
    assert_fails(f.create(command("x")).await, Code::InvalidItem, 400);
    f.close().await;
}

/// reads and writes AGENTS.md against its revision
#[rt::test(paused)]
async fn reads_and_writes_agents_md_against_its_revision() {
    let f = fixture();
    let file = join(&[&f.codex_home, "AGENTS.md"]);
    let ProfileInstructionsResponse { text, info } = f.adapter.read_instructions().await.unwrap();
    assert_eq!(text, "# Global\nBe brief.\n");
    assert_fails(f.adapter.write_instructions("x", "stale").await, Code::ProfileConflict, 409);
    f.adapter.write_instructions("# Global\nBe briefer.\n", &info.revision).await.unwrap();
    assert_eq!(read(&file), "# Global\nBe briefer.\n");

    sync::rm(&file, Default::default()).unwrap();
    sync::rm(&join(&[&f.codex_home, "AGENTS.override.md"]), Default::default()).unwrap();
    let empty = f.adapter.read_instructions().await.unwrap().info;
    assert_eq!((empty.exists, empty.revision.as_str(), empty.warnings), (false, "", Vec::new()));
    f.adapter.write_instructions("new\n", "").await.unwrap();
    assert_eq!(read(&file), "new\n");
}
