//! Port of apps/daemon/src/session-profiles/preparers/opencode.test.ts
use crate::agent_host::adapters::opencode::server::{OPENCODE_GLOBAL_POOL_KEY, OpenCodeServerHandle, OpenCodeServerPool, OpenCodeServerPoolOptions};
use async_trait::async_trait;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeRequestOptions;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::make_peer;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, LogDetail};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadProfile, HostThreadServerPool};
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_root_1::agent_hooks::{AgentHooks, OPENCODE_STATUS_PLUGIN_FILE, open_code_status_plugin_source};
use orq_session_profiles_1::session_profiles::manifest::opencode::{OPENCODE_PREPARED_SECTION_SCHEMA, OpenCodePreparedSection};
use orq_session_profiles_3::session_profiles::launch::{
    ChatLaunchFields, ProfileLaunchContext, ProfileLaunchContribution, ProfileLaunchLifecycle, ProfileLaunchRequest, ProfileLaunchResolverOptions,
    ResolveProfileLaunch, create_profile_launch_resolver,
};
use orq_session_profiles_3::session_profiles::lifecycle::SessionProfileReady;
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifest, PreparedSections, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::{
    SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePrepareLogger, SessionProfilePreparer,
};
use orq_session_profiles_3::session_profiles::preparers::opencode::{
    OpencodePreparer, opencode_launch_contribution, opencode_profile_pool_key, with_skills_denied,
};
use rt::abort::AbortController;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::join;
use rt::process::{SpawnSyncOptions, exec_file_sync, node_path};
use rt::testing::{TempDir, fixture_path, temp_dir};
use rt::{Env, json};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const SECRET_ENV: &str = "sekret-env-value-1";
const SECRET_HEADER: &str = "Bearer sekret-header-value-2";

/// What the preparer warned about.
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl SessionProfilePrepareLogger for Warnings {
    fn info(&self, _: &str) {}
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
}

struct FixtureOptions {
    /// Merged over the profile's settings.
    settings: Value,
    global_jsonc: Option<&'static str>,
    /// The preparer's `cli_bin`: the fake `opencode debug config` with these flags. By default none, and the probe does not run.
    cli_flags: Option<&'static [&'static str]>,
    /// Files written under the fake user's `~/.opencode` before preparing.
    opencode_home: &'static [(&'static str, &'static str)],
    instructions: &'static str,
}
impl Default for FixtureOptions {
    fn default() -> Self {
        Self { settings: json!({}), global_jsonc: None, cli_flags: None, opencode_home: &[], instructions: "Be brief.\n" }
    }
}

/// A fake daemon user (Global OpenCode config with items, other XDG config) and a profile on disk.
struct Fixture {
    root: TempDir,
    home: String,
    xdg: String,
    global_dir: String,
    prepared_dir: String,
    section: OpenCodePreparedSection,
    warnings: Vec<String>,
    global_before: BTreeMap<String, String>,
}

/// An executable `opencode` (the fake `debug config`, with `flags`). Another process writes it: a child forked by a parallel test would
/// briefly hold our own write descriptor (ETXTBSY).
fn fake_opencode_bin(dir: &str, flags: &[&str]) -> String {
    let bin = join(&[dir, "opencode-fake"]);
    let fake = fixture_path("agent-isolation/testing/fake-opencode-debug-config.mjs");
    let script = format!("#!/bin/sh\nexec {} {} {} \"$@\"\n", json::stringify(&node_path()), json::stringify(&fake), flags.join(" "));
    let write = SpawnSyncOptions { input: Some(script.into_bytes()), ..Default::default() };
    exec_file_sync("/bin/sh", &["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh", &bin], write).unwrap();
    bin
}

fn homes(home: &str, opencode_dir: &str) -> AgentHomes {
    AgentHomes {
        home: home.into(),
        claude_dir: join(&[home, ".claude"]),
        claude_json: join(&[home, ".claude.json"]),
        codex_home: join(&[home, ".codex"]),
        grok_home: join(&[home, ".grok"]),
        opencode_dir: opencode_dir.into(),
        agents_skills_dir: join(&[home, ".agents", "skills"]),
    }
}

impl Fixture {
    async fn new(options: FixtureOptions) -> rt::Result<Self> {
        let root = temp_dir("orq-opencode-preparer-");
        let write = |path: &str, text: &str| root.write(path, text);
        let global = "home/.config/opencode";
        let config = json!({ "model": "anthropic/old", "plugin": ["npm-plugin"], "mcp": { "globalmcp": { "type": "local", "command": ["g"] } } });
        write(&format!("{global}/config.json"), &json::stringify(&config));
        let jsonc = json!({
            "$schema": "https://opencode.ai/config.json",
            "model": "anthropic/claude-sonnet-4",
            "permission": "ask",
            "instructions": ["~/rules.md"],
            "agent": { "mine": { "description": "x" } },
            "default_agent": "mine",
            "skills": { "paths": ["/global/skills"] },
            "provider": { "acme": { "options": { "apiKey": "{file:./acme.key}", "other": "{file:~/k}" } } },
            "theme": "dark",
        });
        let jsonc = options.global_jsonc.map_or_else(|| format!("// the user's config\n{}\n", json::stringify(&jsonc)), str::to_owned);
        write(&format!("{global}/opencode.jsonc"), &jsonc);
        write(&format!("{global}/plugin/user.js"), "export const U = async () => ({});\n");
        write(&format!("{global}/plugin/{OPENCODE_STATUS_PLUGIN_FILE}"), "// an older copy\n");
        write(&format!("{global}/skills/user-skill/SKILL.md"), "---\nname: user-skill\ndescription: u\n---\nu\n");
        write("home/.config/gh/hosts.yml", "github.com: {}\n");
        write("home/.config/git/config", "[user]\n");
        write("home/.config/mimeapps.list", "\n");
        for (path, text) in options.opencode_home {
            write(&format!("home/.opencode/{path}"), text);
        }

        write("profile/skills/sk1/SKILL.md", "---\nname: review\ndescription: Review code\n---\nReview it.\n");
        write("profile/skills/sk1/notes.md", "notes\n");
        write("profile/commands/c1.md", "---\ndescription: Open a PR\nargument-hint: '[title]'\n---\nOpen a PR.\n");
        write("profile/commands/c2.md", "---\nsubtask: sometimes\n---\nBad.\n");
        write("profile/plugins/pl1/notify.js", "export const Notify = async () => ({});\n");
        write("profile/plugins/pl1/helper.mjs", "export const h = 1;\n");
        write("profile/plugins/pl1/README.md", "docs\n");
        write(&format!("profile/plugins/pl1/{OPENCODE_STATUS_PLUGIN_FILE}"), "// a copy imported from Global\n");
        write("profile/plugins/pl2/notify.js", "export const Other = async () => ({});\n");

        let profile = |path: &str| root.join(&format!("profile/{path}"));
        let mut settings = Map::from_iter([("hideBuiltinSkills".to_owned(), true.into()), ("claudeWorkflowTool".to_owned(), true.into())]);
        json::spread(&mut settings, &options.settings);
        let resolved = json::from_value(json!({
            "profileId": "p1",
            "revision": "4",
            "name": "Dev Kit",
            "agent": "opencode",
            "settings": settings,
            "instructions": options.instructions,
            "skills": [
                { "id": "sk1", "name": "review", "description": "Review code", "dir": profile("skills/sk1"), "skillFile": profile("skills/sk1/SKILL.md") },
            ],
            "commands": [
                { "id": "c1", "name": "git/pr", "description": "Open a PR", "file": profile("commands/c1.md") },
                { "id": "c2", "name": "bad", "file": profile("commands/c2.md") },
            ],
            "mcpServers": [
                {
                    "id": "m1", "name": "search", "transport": "stdio", "command": "search-mcp", "args": ["--fast"],
                    "env": { "API_KEY": SECRET_ENV }, "headers": {}, "advanced": {},
                },
                {
                    "id": "m2", "name": "docs", "transport": "http", "url": "https://docs.example/mcp",
                    "env": {}, "headers": { "Authorization": SECRET_HEADER }, "advanced": { "timeout": 5000 },
                },
                { "id": "m3", "name": "orquester", "transport": "stdio", "command": "fake", "env": {}, "headers": {}, "advanced": {} },
                { "id": "m4", "name": "orquester-0123456789abcdef", "transport": "stdio", "command": "fake", "env": {}, "headers": {}, "advanced": {} },
            ],
            "hooks": [],
            "plugins": [
                { "id": "pl1", "name": "notify.js", "cacheDir": profile("plugins/pl1") },
                { "id": "pl2", "name": "notify-2.js", "cacheDir": profile("plugins/pl2") },
            ],
            "skipped": [],
        }))
        .unwrap();
        let (home, xdg, global_dir) = (root.join("home"), root.join("home/.config"), root.join(global));
        // Prepared in place: the staging dir IS the version dir here, so the launch side can read it.
        let prepared_dir = root.join("prepared/p1/opencode/shared/v-abc-1");
        fs::mkdir(&prepared_dir, MkdirOptions::RECURSIVE.mode(0o700)).await.unwrap();
        let warnings = Rc::new(Warnings::default());
        let global_before = snapshot(&xdg).await;
        let context = SessionProfilePrepareContext {
            resolved,
            agent: SessionProfileAgentId::Opencode,
            account_key: "shared".into(),
            account_home: None,
            system_homes: homes(&home, &global_dir),
            staging_dir: prepared_dir.clone(),
            prepared_dir: prepared_dir.clone(),
            previous_prepared_dir: None,
            appdir: root.join("appdir"),
            cli_bin: options.cli_flags.map(|flags| fake_opencode_bin(&root, flags)),
            logger: warnings.clone(),
            signal: None,
        };
        let PreparedSections::Opencode(section) = OpencodePreparer.prepare(&context).await? else { panic!("another agent's section") };
        let manifest = PreparedManifest {
            profile_id: "p1".into(),
            revision: "4".into(),
            account_key: "shared".into(),
            prepared_at: "2026-10-18T00:00:00.000Z".into(),
            fingerprint: Some("f".into()),
            agent_section: section.clone().into(),
            extra: Map::new(),
        };
        write_prepared_manifest(&prepared_dir, &manifest).await.unwrap();
        let warnings = warnings.0.take();
        Ok(Self { root, home, xdg, global_dir, prepared_dir, section, warnings, global_before })
    }

    /// With every option at its default.
    async fn plain() -> Self {
        Self::new(FixtureOptions::default()).await.unwrap()
    }

    fn prepared(&self, path: &str) -> String {
        join(&[&self.prepared_dir, path])
    }

    async fn config(&self) -> Value {
        json::parse(&read(&self.prepared("opencode/opencode.json")).await).unwrap()
    }

    fn profile(&self) -> HostThreadProfile {
        HostThreadProfile { profile_id: "p1".into(), revision: "4".into(), prepared_dir: self.prepared_dir.clone() }
    }

    /// The launch contribution of a launcher env.
    async fn contribution_with(&self, launch_env: Env) -> rt::Result<ProfileLaunchContribution> {
        opencode_launch_contribution(&ProfileLaunchContext {
            profile: self.profile(),
            manifest_section: OPENCODE_PREPARED_SECTION_SCHEMA.parse_as(&json::to_value(&self.section)).unwrap(),
            account_id: None,
            account_home: Some(self.global_dir.clone()),
            project_path: "/w/p".into(),
            launch_env,
        })
        .await
    }

    async fn contribution(&self) -> rt::Result<ProfileLaunchContribution> {
        self.contribution_with(Env::new()).await
    }

    /// The resolver, over a lifecycle that answers this version.
    fn resolver(&self) -> ResolveProfileLaunch {
        let ready = SessionProfileReady {
            profile_id: "p1".into(),
            agent: SessionProfileAgentId::Opencode,
            account_key: "shared".into(),
            revision: "4".into(),
            prepared_dir: self.prepared_dir.clone(),
        };
        create_profile_launch_resolver(ProfileLaunchResolverOptions { lifecycle: Rc::new(Ready(ready)), account_home: None })
    }
}

struct Ready(SessionProfileReady);
#[async_trait(?Send)]
impl ProfileLaunchLifecycle for Ready {
    async fn ensure_ready(&self, _: &str, _: SessionProfileAgentId, _: Option<&str>) -> rt::Result<SessionProfileReady> {
        Ok(self.0.clone())
    }
}

fn launch_request(base: ChatLaunchFields) -> ProfileLaunchRequest {
    ProfileLaunchRequest { profile_id: "p1".into(), agent: "opencode".into(), account_id: String::new(), project_path: "/w/p".into(), base }
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}

async fn mode(path: &str) -> u32 {
    fs::stat(path).await.unwrap().mode as u32 & 0o777
}

/// Every entry below `dir`, a directory's contents after it, by name: `a/`, `a/file`, `link ->`.
async fn tree(dir: &str) -> Vec<String> {
    async fn walk(dir: &str, prefix: &str, out: &mut Vec<String>) {
        let mut entries = fs::readdir_types(dir).await.unwrap();
        entries.sort_by(|a, b| rt::intl::locale_compare(&a.name, &b.name));
        for entry in entries {
            let shown = format!("{prefix}{}", entry.name);
            if entry.is_directory() {
                let inside = format!("{shown}/");
                out.push(inside.clone());
                Box::pin(walk(&join(&[dir, &entry.name]), &inside, out)).await;
            } else {
                out.push(if entry.is_symbolic_link() { format!("{shown} ->") } else { shown });
            }
        }
    }
    let mut out = vec![];
    walk(dir, "", &mut out).await;
    out
}

/// Every file under `dir` with its bytes (links as their target), to prove nothing was written there.
async fn snapshot(dir: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut left = vec![dir.to_owned()];
    while let Some(path) = left.pop() {
        for entry in fs::readdir_types(&path).await.unwrap() {
            let full = join(&[&path, &entry.name]);
            if entry.is_directory() {
                left.push(full);
            } else {
                let text = if entry.is_symbolic_link() { format!("-> {}", fs::readlink(&full).await.unwrap()) } else { read(&full).await };
                out.insert(full, text);
            }
        }
    }
    out
}

fn message<T>(result: rt::Result<T>) -> String {
    result.err().expect("it must be refused").message().to_owned()
}

// OpenCode preparer

/// shares preparations across accounts and tracks every Global config file
#[test]
fn shares_preparations_and_tracks_the_global_config() {
    assert!(!OpencodePreparer.per_account());
    let context = SessionProfilePrepareInputsContext {
        agent: SessionProfileAgentId::Opencode,
        account_key: "shared".into(),
        account_home: None,
        system_homes: homes("/h", "/h/.config/opencode"),
        appdir: "/a".into(),
    };
    assert_eq!(
        OpencodePreparer.inputs(&context),
        ["/h/.config/opencode/config.json", "/h/.config/opencode/opencode.json", "/h/.config/opencode/opencode.jsonc"]
    );
}

/// writes the config dir, the plugin copies, the status plugin and the XDG shadow (golden)
#[rt::test]
async fn writes_the_prepared_version() {
    let f = Fixture::plain().await;
    let section = json::to_value(&f.section);
    let expected = json!({
        "configDir": "opencode",
        "xdgConfigHome": "xdg",
        "realConfigHome": f.xdg,
        "skills": ["review"],
        "commands": ["git/pr"],
        "mcpServerNames": ["search", "docs"],
        "plugins": [
            { "itemId": "pl1", "name": "notify.js", "files": ["helper.mjs", "notify.js"] },
            { "itemId": "pl2", "name": "notify-2.js", "files": [] },
        ],
        "hiddenSkills": ["customize-opencode"],
        "userHome": f.home,
        "testHome": { "dir": "home", "verified": false, "reason": "no OpenCode binary was found to check it" },
    });
    assert_eq!(section, expected);
    assert_eq!(OPENCODE_PREPARED_SECTION_SCHEMA.parse(&section).unwrap(), section, "the section reads back as written");
    let status_plugin = format!("opencode/plugin/{OPENCODE_STATUS_PLUGIN_FILE}");
    assert_eq!(
        tree(&f.prepared_dir).await,
        [
            "home/",
            "manifest.json",
            "opencode/",
            "opencode/AGENTS.md",
            "opencode/commands/",
            "opencode/commands/git/",
            "opencode/commands/git/pr.md",
            "opencode/opencode.json",
            "opencode/plugin/",
            "opencode/plugin/helper.mjs",
            "opencode/plugin/notify.js",
            &status_plugin,
            "opencode/skills/",
            "opencode/skills/review/",
            "opencode/skills/review/notes.md",
            "opencode/skills/review/SKILL.md",
            "xdg/",
            "xdg/gh ->",
            "xdg/git ->",
            "xdg/mimeapps.list ->",
        ]
    );
    let expected = json!({
        "$schema": "https://opencode.ai/config.json",
        // §6.0: the runtime settings of every Global file, merged as OpenCode merges them…
        "model": "anthropic/claude-sonnet-4",
        "provider": { "acme": { "options": { "apiKey": format!("{{file:{}/acme.key}}", f.global_dir), "other": "{file:~/k}" } } },
        "theme": "dark",
        // …without the items (mcp, plugin, instructions, agent, default_agent, skills), plus the recipe.
        "mcp": {
            "search": { "type": "local", "command": ["search-mcp", "--fast"], "environment": { "API_KEY": SECRET_ENV } },
            "docs": { "type": "remote", "url": "https://docs.example/mcp", "headers": { "Authorization": SECRET_HEADER }, "timeout": 5000 },
        },
        "skills": { "paths": [".claude/skills", ".agents/skills"] },
        "permission": { "*": "ask", "skill": { "customize-opencode": "deny" } },
    });
    assert_eq!(f.config().await, expected);
    assert_eq!(mode(&f.prepared("opencode/opencode.json")).await, 0o600, "it holds secrets");
    assert_eq!(read(&f.prepared("opencode/AGENTS.md")).await, "Be brief.\n");
    assert_eq!(
        read(&f.prepared("opencode/commands/git/pr.md")).await,
        "---\ndescription: Open a PR\nargument-hint: '[title]'\n---\nOpen a PR.\n"
    );
    assert_eq!(
        read(&f.prepared(&status_plugin)).await,
        open_code_status_plugin_source(),
        "Orquester's status plugin, not the profile's copy of it"
    );
    assert_eq!(read(&f.prepared("opencode/plugin/notify.js")).await, "export const Notify = async () => ({});\n");
    for name in ["gh", "git", "mimeapps.list"] {
        assert_eq!(fs::readlink(&f.prepared(&format!("xdg/{name}"))).await.unwrap(), join(&[&f.xdg, name]));
    }
    assert_eq!(mode(&f.prepared("opencode")).await, 0o700);
    let warnings = &f.warnings;
    assert_eq!(warnings.len(), 5, "{warnings:?}");
    let of_plugin = format!("\"{OPENCODE_STATUS_PLUGIN_FILE}\" of \"notify.js\"");
    for text in [of_plugin.as_str(), r#""orquester""#, r#""orquester-0123456789abcdef""#, r#"command "bad""#, r#""notify.js" of "notify-2.js""#] {
        assert!(warnings.iter().any(|warning| warning.contains(text)), "{text}: {warnings:?}");
    }
    assert!(!warnings.iter().any(|warning| warning.contains(SECRET_ENV) || warning.contains(SECRET_HEADER)));
    assert_eq!(snapshot(&f.xdg).await, f.global_before, "nothing under the real ~/.config was written");
}

/// keeps the Global permission as is when built-in skills are shown, and merges the deny last otherwise
#[rt::test]
async fn merges_the_skill_deny_last() {
    let f = Fixture::new(FixtureOptions { settings: json!({ "hideBuiltinSkills": false }), ..Default::default() }).await.unwrap();
    // OpenCode's own decode of a permission string, as it reads the Global file.
    assert_eq!(f.config().await["permission"], json!({ "*": "ask" }));
    assert!(f.section.hidden_skills.is_empty());

    let denied = |permission: Option<Value>| Value::from(with_skills_denied(permission.as_ref(), &["customize-opencode"]));
    assert_eq!(denied(None), json!({ "skill": { "customize-opencode": "deny" } }));
    assert_eq!(
        denied(Some(json!({ "skill": "ask", "bash": "allow" }))),
        json!({ "bash": "allow", "skill": { "*": "ask", "customize-opencode": "deny" } })
    );
    // `skill` moves after a later `*` key, and the deny after a later `*` pattern: the last match wins.
    let moved = denied(Some(json!({ "skill": { "customize-opencode": "allow", "*": "allow" }, "*": "ask" })));
    assert_eq!(json::keys(moved.as_object().unwrap()), ["*", "skill"]);
    assert_eq!(moved["skill"], json!({ "*": "allow", "customize-opencode": "deny" }));
    assert_eq!(json::keys(moved["skill"].as_object().unwrap()), ["*", "customize-opencode"]);
}

/// verifies OPENCODE_TEST_HOME against the CLI binary; the probe leaves nothing behind
#[rt::test]
async fn verifies_the_test_home() {
    let f = Fixture::new(FixtureOptions { cli_flags: Some(&[]), ..Default::default() }).await.unwrap();
    assert_eq!(json::to_value(&f.section.test_home), json!({ "dir": "home", "verified": true }));
    assert!(fs::readdir(&f.prepared("home")).await.unwrap().is_empty(), "the override home is empty");
    assert!(!tree(&f.prepared_dir).await.iter().any(|path| path.contains("probe")), "no probe scratch is published");
}

/// refuses when ~/.opencode holds config and the override is not verified (no binary, or one that ignores it)
#[rt::test]
async fn refuses_when_the_opencode_home_would_leak() {
    let leaking = |cli_flags| FixtureOptions { opencode_home: &[("opencode.json", "{}"), ("command/leak.md", "leak")], cli_flags, ..Default::default() };
    let refused = message(Fixture::new(leaking(None)).await);
    assert!(rt::re!(r"~\/\.opencode would leak into profile chats: .*command\/, opencode\.json").test(&refused), "{refused}");
    let refused = message(Fixture::new(leaking(Some(&["--ignore-test-home"]))).await);
    assert!(rt::re!(r"~\/\.opencode would leak into profile chats: .*still loads ~\/\.opencode").test(&refused), "{refused}");
    // Verified: the same home prepares.
    let f = Fixture::new(leaking(Some(&[]))).await.unwrap();
    assert!(f.section.test_home.as_ref().unwrap().verified);
    // Only OpenCode's own files in ~/.opencode (an installer's bin/, its package.json): nothing to leak.
    let installed: &[(&str, &str)] = &[("bin/opencode", "x"), ("package.json", "{}")];
    let g = Fixture::new(FixtureOptions { opencode_home: installed, ..Default::default() }).await.unwrap();
    assert!(!g.section.test_home.as_ref().unwrap().verified);
}

/// always writes AGENTS.md — empty without instructions — so OpenCode never falls back to ~/.claude/CLAUDE.md
#[rt::test]
async fn always_writes_the_instructions_file() {
    let f = Fixture::new(FixtureOptions { instructions: "  \n", ..Default::default() }).await.unwrap();
    assert_eq!(read(&f.prepared("opencode/AGENTS.md")).await, "");
    assert_eq!(mode(&f.prepared("opencode/AGENTS.md")).await, 0o600);
}

/// fails with the reason when a Global config file does not parse
#[rt::test]
async fn fails_when_a_global_config_does_not_parse() {
    let refused = message(Fixture::new(FixtureOptions { global_jsonc: Some("{ not json"), ..Default::default() }).await);
    assert!(rt::re!(r"The Global OpenCode config .*opencode\.jsonc could not be read").test(&refused), "{refused}");
}

// OpenCode launch contribution

/// names the version's keyed server with the profile env
#[rt::test]
async fn names_the_versions_keyed_server() {
    let f = Fixture::plain().await;
    let contribution = f.contribution().await.unwrap();
    let env = [
        ("XDG_CONFIG_HOME", f.prepared("xdg")),
        ("OPENCODE_CONFIG_DIR", f.prepared("opencode")),
        ("OPENCODE_DISABLE_EXTERNAL_SKILLS", "1".into()),
        ("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS", "1".into()),
        ("OPENCODE_TEST_HOME", f.prepared("home")),
    ];
    // Nothing goes into the thread's own launch env. `PATH`, `HOME`, `TMPDIR`, `OPENCODE_SERVER_PASSWORD`, `OPENCODE_CONFIG_CONTENT` and
    // `XDG_DATA_HOME` are left to the host / Global.
    let expected = ProfileLaunchContribution {
        server_pool: Some(HostThreadServerPool {
            key: "profile:p1:v-abc-1".into(),
            env: Some(env.map(|(name, value)| (name.to_owned(), value)).into()),
            unset_env: Some(vec!["OPENCODE_CONFIG".into()]),
        }),
        ..Default::default()
    };
    assert_eq!(contribution, expected);
    assert_eq!(opencode_profile_pool_key("p1", &f.prepared_dir), "profile:p1:v-abc-1");
    assert_ne!(contribution.server_pool.unwrap().key, OPENCODE_GLOBAL_POOL_KEY);
}

/// refuses at every launch while ~/.opencode holds config and the override is not verified
#[rt::test]
async fn refuses_a_launch_while_the_opencode_home_would_leak() {
    let f = Fixture::plain().await;
    f.contribution().await.unwrap();
    f.root.write("home/.opencode/agents/a.md", "a");
    let refused = message(f.contribution().await);
    assert!(rt::re!(r"~\/\.opencode would leak into profile chats: .*agents\/").test(&refused), "{refused}");
    // Through the resolver it is PROFILE_NOT_READY with that reason.
    let refused = (f.resolver())(launch_request(ChatLaunchFields::default())).await.unwrap_err();
    assert_eq!(refused.code(), Some("PROFILE_NOT_READY"));
    assert!(refused.message().contains("~/.opencode would leak"), "{refused}");
    fs::rm(&join(&[&f.home, ".opencode"]), RmOptions::RECURSIVE_FORCE).await.unwrap();
    f.contribution().await.unwrap();

    let verified = Fixture::new(FixtureOptions { cli_flags: Some(&[]), ..Default::default() }).await.unwrap();
    verified.root.write("home/.opencode/agents/a.md", "a");
    let server_pool = verified.contribution().await.unwrap().server_pool.unwrap();
    assert_eq!(server_pool.env.unwrap()["OPENCODE_TEST_HOME"], verified.prepared("home"));
}

/// refuses a version without AGENTS.md (an older preparation) instead of letting ~/.claude/CLAUDE.md in
#[rt::test]
async fn refuses_a_version_without_instructions() {
    let f = Fixture::plain().await;
    fs::unlink(&f.prepared("opencode/AGENTS.md")).await.unwrap();
    let refused = message(f.contribution().await);
    assert!(refused.contains("AGENTS.md is missing"), "{refused}");
}

/// refreshes the shadow at every launch: new entries linked, gone ones and a stray `opencode` link removed
#[rt::test]
async fn refreshes_the_shadow_at_every_launch() {
    let f = Fixture::plain().await;
    f.root.write("home/.config/rclone/rclone.conf", "\n");
    fs::unlink(&join(&[&f.xdg, "mimeapps.list"])).await.unwrap();
    // A stray link that would read the real global OpenCode dir (e.g. left by an older build).
    fs::symlink(&f.global_dir, &f.prepared("xdg/opencode")).await.unwrap();
    // A real directory a tool created inside the shadow is left alone.
    fs::mkdir(&f.prepared("xdg/newtool"), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&f.prepared("xdg/newtool/state"), "x\n").await.unwrap();
    f.contribution().await.unwrap();
    assert_eq!(tree(&f.prepared("xdg")).await, ["gh ->", "git ->", "newtool/", "newtool/state", "rclone ->"]);
    assert_eq!(fs::readlink(&f.prepared("xdg/rclone")).await.unwrap(), join(&[&f.xdg, "rclone"]));

    // The launcher env's XDG_CONFIG_HOME, when it names one, is the config home mirrored.
    f.root.write("other-config/gh/hosts.yml", "\n");
    f.root.write("other-config/opencode/opencode.json", "{}\n");
    let other = f.root.join("other-config");
    f.contribution_with(Env::from([("XDG_CONFIG_HOME".to_owned(), other.clone())])).await.unwrap();
    assert_eq!(tree(&f.prepared("xdg")).await, ["gh ->", "newtool/", "newtool/state"]);
    assert_eq!(fs::readlink(&f.prepared("xdg/gh")).await.unwrap(), join(&[&other, "gh"]));
}

/// loads Orquester's status plugin once and never writes it through to the real ~/.config/opencode
#[rt::test]
async fn never_writes_the_status_plugin_through_to_the_real_config() {
    let f = Fixture::plain().await;
    f.contribution().await.unwrap();
    // The only status plugin a profile server sees is the config dir's.
    let installed = f.prepared("xdg/opencode");
    assert!(fs::lstat(&installed).await.is_err(), "the shadow has no `opencode` of the real home");
    // Even an install aimed at the shadow (a launch whose XDG_CONFIG_HOME is it) lands in the shadow's own real `opencode/`, never through a
    // link into the real global dir.
    let hooks = AgentHooks::new(f.root.join("daemon"), f.home.clone(), Some(rt::console::silent()));
    hooks.ensure_for_entry("opencode", &Env::from([("XDG_CONFIG_HOME".to_owned(), f.prepared("xdg"))])).await;
    assert!(fs::lstat(&installed).await.unwrap().is_directory());
    assert_eq!(read(&join(&[&installed, "plugin", OPENCODE_STATUS_PLUGIN_FILE])).await, open_code_status_plugin_source());
    assert_eq!(snapshot(&f.xdg).await, f.global_before, "the real ~/.config is byte for byte as before");
    // A later refresh keeps that real dir (it is not a link) and links nothing named `opencode`.
    f.contribution().await.unwrap();
    assert!(fs::lstat(&installed).await.unwrap().is_directory());
}

/// goes through the resolver: the account's launch stays as is, the keyed server is the profile's
#[rt::test]
async fn goes_through_the_resolver() {
    let f = Fixture::plain().await;
    let launch_env = Env::from([("OPENCODE_CONFIG".to_owned(), "/user/extra.json".to_owned()), ("KEEP".to_owned(), "1".to_owned())]);
    let base = ChatLaunchFields { launch_env: launch_env.clone(), unset_env: Some(vec!["OPENCODE_API_KEY".into()]), ..Default::default() };
    let launch = (f.resolver())(launch_request(base)).await.unwrap();
    assert_eq!(launch.profile, f.profile());
    let server_pool = launch.fields.server_pool.unwrap();
    assert_eq!(server_pool.key, "profile:p1:v-abc-1");
    // OpenCode's servers read the project's launcher env; the profile's unsets ride the keyed server.
    assert_eq!(launch.fields.launch_env, launch_env);
    assert_eq!(launch.fields.unset_env.unwrap(), ["OPENCODE_API_KEY"]);
    assert_eq!(server_pool.unset_env.unwrap(), ["OPENCODE_CONFIG"]);
}

// A profile's keyed OpenCode server

const REPORTED: [&str; 9] = [
    "XDG_CONFIG_HOME",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_DISABLE_EXTERNAL_SKILLS",
    "OPENCODE_DISABLE_CLAUDE_CODE",
    "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS",
    "OPENCODE_TEST_HOME",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_CONTENT",
    "XDG_DATA_HOME",
];

struct Quiet;
impl AdapterLogger for Quiet {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

async fn env_of(handle: &OpenCodeServerHandle, directory: &str) -> Value {
    handle.client(directory, None).get("/__peer/env", OpenCodeRequestOptions::new(2_000)).await.unwrap()
}

/// starts with the contribution's env over the launcher env; the project's Global server is unchanged
#[rt::test]
async fn starts_with_the_contributions_env() {
    let f = Fixture::plain().await;
    let server_pool = f.contribution().await.unwrap().server_pool.unwrap();
    let (peer, controller) = (make_peer(), AbortController::new());
    let env: Env = [
        ("PATH", rt::env::get("PATH").unwrap_or_default()),
        ("HOME", peer.dir.clone()),
        ("TMPDIR", peer.dir.clone()),
        ("MOCK_MODE", "ok".into()),
        ("MOCK_REPORT_ENV", REPORTED.join(",")),
        ("OPENCODE_CONFIG", "/user/extra.json".into()),
        ("OPENCODE_CONFIG_CONTENT", r#"{"orquester":true}"#.into()),
        ("XDG_DATA_HOME", "/shared/data".into()),
    ]
    .map(|(name, value)| (name.to_owned(), value))
    .into();
    let bin = peer.bin.clone();
    let resolve_bin = move || -> rt::LocalBoxFuture<'static, rt::Result<String>> { Box::pin(std::future::ready(Ok(bin.clone()))) };
    let pool = OpenCodeServerPool::new(OpenCodeServerPoolOptions::new(
        Rc::new(Quiet),
        Rc::new(resolve_bin),
        Rc::new(move |_| Ok(env.clone())),
        controller.signal(),
    ));
    let global = pool.acquire(&peer.dir, None, None).await.unwrap();
    let profile = pool.acquire(&peer.dir, Some(&server_pool), None).await.unwrap();
    assert_ne!(global.pid, profile.pid);
    assert_eq!(profile.pool_key, "profile:p1:v-abc-1");
    let expected = json!({
        "XDG_CONFIG_HOME": null,
        "OPENCODE_CONFIG_DIR": null,
        "OPENCODE_DISABLE_EXTERNAL_SKILLS": null,
        "OPENCODE_DISABLE_CLAUDE_CODE": null,
        "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS": null,
        "OPENCODE_TEST_HOME": null,
        "OPENCODE_CONFIG": "/user/extra.json",
        "OPENCODE_CONFIG_CONTENT": r#"{"orquester":true}"#,
        "XDG_DATA_HOME": "/shared/data",
    });
    assert_eq!(env_of(&global, &peer.dir).await, expected);
    let expected = json!({
        "XDG_CONFIG_HOME": f.prepared("xdg"),
        "OPENCODE_CONFIG_DIR": f.prepared("opencode"),
        "OPENCODE_DISABLE_EXTERNAL_SKILLS": "1",
        // Not the broad flag: it would drop a repo's own CLAUDE.md too.
        "OPENCODE_DISABLE_CLAUDE_CODE": null,
        "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS": "1",
        "OPENCODE_TEST_HOME": f.prepared("home"),
        "OPENCODE_CONFIG": null,
        // Orquester's injected settings still reach it (OpenCode merges them last), and the data dir is shared.
        "OPENCODE_CONFIG_CONTENT": r#"{"orquester":true}"#,
        "XDG_DATA_HOME": "/shared/data",
    });
    assert_eq!(env_of(&profile, &peer.dir).await, expected);
    global.release();
    profile.release();
    pool.stop_all().await.unwrap();
    controller.abort();
    peer.cleanup();
}
