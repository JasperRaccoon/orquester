//! Port of apps/daemon/src/agent-host/adapters/grok/profile-isolation.live.test.ts
//!
//! Agent Profiles: Grok isolation against the REAL CLI (spec 2026-10-18 §6.3, §8). OPT-IN: runs only with `ORQUESTER_GROK_LIVE=1` (it spawns the
//! installed `grok`; `ORQUESTER_GROK_BIN` overrides it). Nothing else in the suite runs the real CLI. No prompt is ever sent.
//!
//! The daemon user's REAL `HOME` is read (never written) so its real Global setup is what must stay out: `~/.claude/skills` with its symlinked
//! entries, Claude-installed plugins, `~/.claude.json` MCP servers, `~/.claude/CLAUDE.md`. `ORQUESTER_GROK_LIVE_HOME` points at another HOME. A
//! temp "Global" Grok home (the carry-over config, the shared `sessions/` the session files land in, the folder trust), a temp repo with
//! `AGENTS.md`, `CLAUDE.md` and `.claude/skills/repo-skill`, and a profile (instructions, a skill, a command, a Grok plugin with a skill, a hook)
//! prepared by the real preparer; then the real adapter's spawn-time render.
//!
//! Part 1 (no sign-in): `grok inspect --json` in the repo under the profile home, once with the real HOME, once with a seeded temp HOME holding user
//! skills and commands (real and symlinked entries under `~/.claude/{skills,commands}` and `~/.agents/{skills,commands}`).
//! Part 2 (`ORQUESTER_GROK_LIVE_AUTH` = an account's `auth.json`, used in place through `GROK_AUTH_PATH` exactly as a chat would, never copied): the
//! real adapter starts a session (`session/new`, no prompt); the last `available_commands_update` is the model's catalog, and the profile's
//! SessionStart hook leaves a file proving it ran.
use super::create_grok_adapter;
use orq_adapter_grok_3::agent_host::adapters::grok::profile_launch::{GrokProfileSpawnInput, prepare_grok_profile_spawn};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, Clock, IdGen, LogDetail, StartSessionInput};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, ProfileLogger};
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, ModelSelection, RuntimeMode};
use orq_root_3::session_profiles::resolve::{ResolvedAgentProfile, ResolvedAgentSettings, ResolvedCommand, ResolvedHook, ResolvedPlugin, ResolvedSkill};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePreparer};
use orq_session_profiles_3::session_profiles::preparers::grok::GrokPreparer;
use rt::abort::AbortController;
use rt::date::Date;
use rt::fs::{MkdirOptions, sync as fs};
use rt::path::join;
use rt::process::{SpawnSyncOptions, exec_file_sync};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env, json};
use serde_json::{Map, Value};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

fn grok_bin() -> Option<String> {
    rt::env::truthy("ORQUESTER_GROK_BIN").or_else(|| {
        let path = rt::env::get("PATH").unwrap_or_default();
        path.split(':').map(|dir| join(&[dir, "grok"])).find(|bin| fs::access(bin, rt::fs::constants::X_OK).is_ok())
    })
}
/// The CLI the live tests run, or `None` (said on stdout) when they are not asked for.
fn live_bin() -> Option<String> {
    if rt::env::get("ORQUESTER_GROK_LIVE").as_deref() != Some("1") {
        println!("skipped: set ORQUESTER_GROK_LIVE=1 to run against the real grok CLI");
        return None;
    }
    let bin = grok_bin();
    if bin.is_none() {
        println!("skipped: no grok binary");
    }
    bin
}
fn live_home() -> String {
    rt::env::get("ORQUESTER_GROK_LIVE_HOME").unwrap_or_else(rt::os::homedir)
}

fn mkdirs(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}
fn write(path: &str, text: &str) {
    mkdirs(&join(&[path, ".."]));
    fs::write_file(path, text).unwrap();
}
fn md(name: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} description\n---\n{name} body\n")
}

const USER_ROOTS: [(&str, &str); 4] = [(".claude", "skills"), (".agents", "skills"), (".claude", "commands"), (".agents", "commands")];

/// Every entry of the Global user skill and command roots, and each symlinked entry's target (what must stay out).
fn global_skill_paths() -> Vec<String> {
    let home = live_home();
    let mut out = Vec::new();
    for (dir, kind) in USER_ROOTS {
        let root = join(&[&home, dir, kind]);
        for name in fs::readdir(&root).unwrap_or_default() {
            let path = join(&[&root, &name]);
            let target = fs::realpath(&path).ok();
            out.push(path);
            // `None`: dangling.
            out.extend(target);
        }
    }
    out
}

/// A temp HOME with a real and a symlinked entry in every user skill and command root.
fn seeded_home(root: &str) -> String {
    let (home, shared) = (join(&[root, "seeded-home"]), join(&[root, "seeded-shared"]));
    for (dir, kind) in USER_ROOTS {
        let tag = format!("{}-{kind}", &dir[1..]);
        let base = join(&[&home, dir, kind]);
        let (leak, linked) = (format!("leak-{tag}"), format!("linked-{tag}"));
        if kind == "skills" {
            write(&join(&[&base, &leak, "SKILL.md"]), &md(&leak));
            write(&join(&[&shared, &linked, "SKILL.md"]), &md(&linked));
            fs::symlink(&join(&[&shared, &linked]), &join(&[&base, &linked])).unwrap();
        } else {
            let (leak_file, linked_file) = (format!("{leak}.md"), format!("{linked}.md"));
            write(&join(&[&base, &leak_file]), &format!("---\ndescription: {leak}\n---\nleak\n"));
            write(&join(&[&shared, &linked_file]), &format!("---\ndescription: {linked}\n---\nleak\n"));
            fs::symlink(&join(&[&shared, &linked_file]), &join(&[&base, &linked_file])).unwrap();
        }
    }
    home
}

struct Silent;
impl ProfileLogger for Silent {
    fn info(&self, _: &str) {}
    fn warn(&self, _: &str) {}
}

struct World {
    root: String,
    home: String,
    repo: String,
    prepared_dir: String,
    profile: HostThreadProfile,
    env: Env,
    hook_mark: String,
    _dir: TempDir,
}

async fn world(seed_home: bool) -> World {
    let dir = temp_dir("orq-grok-live-");
    let root = fs::realpath(dir.path()).unwrap();
    let at = |parts: &[&str]| join(&[&[root.as_str()], parts].concat());
    let home = if seed_home { seeded_home(&root) } else { live_home() };
    let (global_grok, repo) = (at(&["global-grok"]), at(&["repo"]));
    write(
        &join(&[&global_grok, "config.toml"]),
        "[marketplace]\nofficial_marketplace_auto_installed = true\ndefault_skills_installs_purged = true\n",
    );
    mkdirs(&join(&[&global_grok, "sessions"]));
    let trusted = format!("[folders.{}]\ntrusted = true\ndecided_at = 1785966231\n", json::stringify(&repo));
    write(&join(&[&global_grok, "trusted_folders.toml"]), &trusted);
    write(&join(&[&repo, "AGENTS.md"]), "REPO-AGENTS-MARKER\n");
    write(&join(&[&repo, "CLAUDE.md"]), "REPO-CLAUDE-MARKER\n");
    write(&join(&[&repo, ".claude", "skills", "repo-skill", "SKILL.md"]), &md("repo-skill"));
    write(&join(&[&repo, ".claude", "commands", "repo-cmd.md"]), "---\ndescription: repo command\n---\nrepo\n");

    let source = at(&["profile-source"]);
    let skill_dir = join(&[&source, "skills", "s1"]);
    write(&join(&[&skill_dir, "SKILL.md"]), &md("profile-skill"));
    let command = join(&[&source, "commands", "c1.md"]);
    write(&command, "---\ndescription: profile command\n---\nrun it\n");
    let plugin = join(&[&source, "plugins", "pl1"]);
    write(&join(&[&plugin, ".grok-plugin", "plugin.json"]), "{\"name\":\"probe-plugin\",\"version\":\"1.0.0\"}\n");
    write(&join(&[&plugin, "skills", "plugin-skill", "SKILL.md"]), &md("plugin-skill"));
    let hook_mark = at(&["profile-hook-fired"]);
    let resolved = ResolvedAgentProfile {
        profile_id: "live".to_owned(),
        revision: "1".to_owned(),
        name: "Live".to_owned(),
        agent: SessionProfileAgentId::Grok,
        settings: ResolvedAgentSettings { hide_builtin_skills: true, claude_workflow_tool: true, claude_builtin_tools: None },
        instructions: "PROFILE-INSTRUCTIONS-MARKER\n".to_owned(),
        skills: vec![ResolvedSkill {
            id: "s1".to_owned(),
            name: "profile-skill".to_owned(),
            description: None,
            skill_file: join(&[&skill_dir, "SKILL.md"]),
            dir: skill_dir,
        }],
        commands: vec![ResolvedCommand { id: "c1".to_owned(), name: "profile-cmd".to_owned(), description: None, file: command }],
        mcp_servers: Vec::new(),
        hooks: vec![ResolvedHook {
            id: "h1".to_owned(),
            name: "mark".to_owned(),
            event: "SessionStart".to_owned(),
            command: format!("echo fired >> {}", json::stringify(&hook_mark)),
            ..ResolvedHook::default()
        }],
        plugins: vec![ResolvedPlugin { id: "pl1".to_owned(), name: "probe-plugin".to_owned(), cache_dir: plugin, ..ResolvedPlugin::default() }],
        skipped: Vec::new(),
    };
    let system_homes = AgentHomes {
        home: home.clone(),
        claude_dir: join(&[&home, ".claude"]),
        claude_json: join(&[&home, ".claude.json"]),
        codex_home: join(&[&home, ".codex"]),
        grok_home: global_grok,
        opencode_dir: join(&[&home, ".config", "opencode"]),
        agents_skills_dir: join(&[&home, ".agents", "skills"]),
    };
    let prepared_dir = at(&["appdir", "prepared", "live", "grok", "shared", "v-1"]);
    fs::mkdir(&prepared_dir, MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
    let section = GrokPreparer
        .prepare(&SessionProfilePrepareContext {
            resolved,
            agent: SessionProfileAgentId::Grok,
            account_key: "shared".to_owned(),
            account_home: None,
            system_homes,
            staging_dir: prepared_dir.clone(),
            prepared_dir: prepared_dir.clone(),
            previous_prepared_dir: None,
            appdir: at(&["appdir"]),
            cli_bin: None,
            logger: Rc::new(Silent),
            signal: None,
        })
        .await
        .unwrap();
    let manifest = PreparedManifestFor {
        profile_id: "live".to_owned(),
        revision: "1".to_owned(),
        account_key: "shared".to_owned(),
        prepared_at: Date::now().to_iso_string().unwrap(),
        fingerprint: None,
        agent_section: section,
        extra: Map::new(),
    };
    write_prepared_manifest(&prepared_dir, &manifest).await.unwrap();
    let profile = HostThreadProfile { profile_id: "live".to_owned(), revision: "1".to_owned(), prepared_dir: prepared_dir.clone() };
    let env = Env::from([
        ("HOME".to_owned(), home.clone()),
        ("PATH".to_owned(), rt::env::get("PATH").unwrap_or_default()),
        ("GROK_HOME".to_owned(), prepared_dir.clone()),
        ("GROK_AUTH_PATH".to_owned(), rt::env::truthy("ORQUESTER_GROK_LIVE_AUTH").unwrap_or_else(|| at(&["no-sign-in", "auth.json"]))),
    ]);
    World { root, home, repo, prepared_dir, profile, env, hook_mark, _dir: dir }
}

impl World {
    /// `env` with the spawn-time render's own on top.
    async fn spawn_env(&self, bin: &str) -> Env {
        let input = GrokProfileSpawnInput { profile: Some(self.profile.clone()), env: self.env.clone(), command: bin.to_owned(), inspect: None };
        let spawn = prepare_grok_profile_spawn(input).await.unwrap().expect("a profile spawn");
        let mut env = self.env.clone();
        env.extend(spawn.env);
        env
    }
}

fn inspect_in(bin: &str, cwd: &str, env: Env) -> Value {
    let options = SpawnSyncOptions { cwd: Some(cwd.to_owned()), env: Some(env), timeout: 60_000, ..SpawnSyncOptions::default() };
    json::parse(&exec_file_sync(bin, &["inspect", "--json"], options).unwrap()).unwrap()
}
fn list<'a>(report: &'a Value, key: &str) -> &'a [Value] {
    report.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}
fn text<'a>(value: &'a Value, keys: &[&str]) -> &'a str {
    json::get_str(value, keys).unwrap_or_default()
}
fn off(value: &Value) -> bool {
    value["disabled"] == true
}
fn on_off(value: &Value) -> &'static str {
    if off(value) { "off" } else { "ON" }
}
fn names_in(report: &Value) -> HashSet<&str> {
    list(report, "skills").iter().map(|skill| text(skill, &["name"])).collect()
}
fn joined(items: &[Value], line: impl Fn(&Value) -> String) -> String {
    items.iter().map(line).collect::<Vec<_>>().join(", ")
}

/// inspect in the repo under the profile home: profile + repo items only
#[rt::test]
async fn inspect_under_the_profile_home_lists_profile_and_repo_only() {
    let Some(bin) = live_bin() else { return };
    let world = world(false).await;
    let report = inspect_in(&bin, &world.repo, world.spawn_env(&bin).await);
    let config = fs::read_file_to_string(&join(&[&world.prepared_dir, "config.toml"])).unwrap();
    let discovered = list(&report, "plugins");
    println!("discovered plugins: {}", joined(discovered, |plugin| text(plugin, &["name"]).to_owned()));
    for plugin in discovered {
        assert!(config.contains(&json::stringify(&plugin["name"])), "plugin {} is denied in config.toml", plugin["name"]);
    }

    let skills = list(&report, "skills");
    println!("inspect skills: {}", joined(skills, |skill| format!("{}<{}:{}>", text(skill, &["name"]), text(skill, &["source", "type"]), text(skill, &["source", "plugin_name"]))));
    let names = names_in(&report);
    for expected in ["profile-skill", "repo-skill", "repo-cmd"] {
        assert!(names.contains(expected), "{expected} is listed");
    }
    let global = global_skill_paths();
    for skill in skills {
        let path = text(skill, &["source", "path"]);
        let leaked = global.iter().any(|entry| path == entry || path.starts_with(&format!("{entry}/")));
        assert!(!leaked, "no Global skill: {} ({path})", skill["name"]);
    }
    let hooks = list(&report, "hooks");
    println!("inspect hooks: {}", joined(hooks, |hook| format!("{}:{}:{}:{}", text(hook, &["event"]), text(hook, &["vendor"]), text(hook, &["source", "path"]), on_off(hook))));
    // Claude-compat hooks are off. (Hooks of DISABLED plugins still show as on here: inspect lists a disabled plugin as enabled; the session's debug
    // log below is the authority on plugins.)
    for hook in hooks {
        assert!(off(hook) || hook["vendor"] != "claude", "Claude hook not active: {}", hook["target"]);
    }
    let servers = list(&report, "mcpServers");
    println!("inspect MCP: {}", joined(servers, |server| format!("{}:{}:{}", text(server, &["name"]), text(server, &["source", "type"]), on_off(server))));
    for server in servers {
        assert!(off(server), "MCP server {} is not active", server["name"]);
    }
    // The profile's AGENTS.md and the repo's AGENTS.md / CLAUDE.md load; the user's CLAUDE.md does not.
    let mut active: Vec<&str> =
        list(&report, "projectInstructions").iter().filter(|entry| !off(entry)).map(|entry| text(entry, &["path"])).collect();
    active.sort_unstable();
    let mut expected = [join(&[&world.prepared_dir, "AGENTS.md"]), join(&[&world.repo, "AGENTS.md"]), join(&[&world.repo, "CLAUDE.md"])];
    expected.sort_unstable();
    assert_eq!(active, expected);
}

/// inspect with a seeded HOME: no user skill or command (real or symlinked) loads; the repo's do
#[rt::test]
async fn inspect_with_a_seeded_home_loads_no_user_skill() {
    let Some(bin) = live_bin() else { return };
    let world = world(true).await;
    let report = inspect_in(&bin, &world.repo, world.spawn_env(&bin).await);
    let skills = list(&report, "skills");
    println!("seeded-home inspect skills: {}", joined(skills, |skill| format!("{}<{}>", text(skill, &["name"]), text(skill, &["source", "path"]))));
    let names = names_in(&report);
    for expected in ["profile-skill", "repo-skill", "repo-cmd"] {
        assert!(names.contains(expected), "{expected} is listed");
    }
    for skill in skills {
        let (name, path) = (text(skill, &["name"]), text(skill, &["source", "path"]));
        assert!(!name.starts_with("leak-") && !name.starts_with("linked-"), "no user skill or command: {name} ({path})");
        assert!(!path.starts_with(&format!("{}/", world.home)), "nothing from the seeded HOME: {name}");
    }
    // Control: the same HOME under a Global-shaped home (no ignore list) does list the seeded items, so the assertion above is not vacuous.
    let global_env = Env::from([
        ("HOME".to_owned(), world.home.clone()),
        ("PATH".to_owned(), world.env.get("PATH").cloned().unwrap_or_default()),
        ("GROK_HOME".to_owned(), join(&[&world.prepared_dir, "..", "global-control"])),
    ]);
    let global_report = inspect_in(&bin, &world.repo, global_env);
    let global_names = names_in(&global_report);
    for leaked in ["leak-claude-commands", "linked-claude-commands", "linked-agents-commands", "leak-claude-skills", "linked-claude-skills"] {
        assert!(global_names.contains(leaked), "{leaked} loads in a Global-shaped home (control)");
    }
}

struct Verbose;
impl Verbose {
    fn log(message: &str, detail: Option<&LogDetail<'_>>) {
        if rt::env::get("ORQUESTER_GROK_LIVE_VERBOSE").as_deref() == Some("1") {
            println!("adapter: {message} {}", detail.map(LogDetail::text).unwrap_or_default());
        }
    }
}
impl AdapterLogger for Verbose {
    fn debug(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::log(message, detail.as_ref());
    }
    fn info(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::log(message, detail.as_ref());
    }
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::log(message, detail.as_ref());
    }
    fn error(&self, message: &str, detail: Option<LogDetail<'_>>) {
        Self::log(message, detail.as_ref());
    }
}
struct Now;
impl Clock for Now {
    fn now(&self) -> Date {
        Date::now()
    }
    fn now_iso(&self) -> String {
        Date::now().to_iso_string().unwrap()
    }
}
#[derive(Default)]
struct CountedIds(Cell<i64>);
impl CountedIds {
    fn next(&self) -> i64 {
        self.0.set(self.0.get() + 1);
        self.0.get()
    }
}
impl IdGen for CountedIds {
    fn event_id(&self) -> String {
        format!("e{}", self.next())
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.next())
    }
    fn uuid(&self) -> String {
        format!("u{}", self.next())
    }
}

/// a real session (no prompt): the catalog includes profile/repo skills, excludes Global skills and runs the profile hook
#[rt::test]
async fn a_real_sessions_catalog_and_hook() {
    let Some(bin) = live_bin() else { return };
    if rt::env::truthy("ORQUESTER_GROK_LIVE_AUTH").is_none() {
        println!("skipped: set ORQUESTER_GROK_LIVE_AUTH to an account's auth.json");
        return;
    }
    let world = world(false).await;
    let commands_ready: Deferred<Vec<String>> = Deferred::new();
    let commands_seen = commands_ready.clone();
    let controller = AbortController::new();
    let (attachment, attachments, tmp) = (world.root.clone(), world.root.clone(), world.root.clone());
    let mut child_env = world.env.clone();
    child_env.insert("TMPDIR".to_owned(), world.root.clone());
    let adapter = create_grok_adapter(AdapterContext {
        logger: Rc::new(Verbose),
        clock: Rc::new(Now),
        ids: Rc::new(CountedIds::default()),
        resolve_attachment_path: Rc::new(move |_, _| {
            let path = attachment.clone();
            Box::pin(async move { Ok(path) })
        }),
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: None,
        log_raw_frame: Rc::new(move |_, entry| {
            let Some(update) = json::get(entry, &["frame", "params", "update"]) else { return };
            if update["sessionUpdate"] == "available_commands_update" {
                let names: Vec<String> = list(update, "availableCommands").iter().map(|command| text(command, &["name"]).to_owned()).collect();
                if names.iter().any(|name| name.contains("plugin-skill")) {
                    commands_seen.resolve(names);
                }
            }
        }),
        build_env: Rc::new(move |_| Ok(child_env.clone())),
        resolve_bin: Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(Some(bin)) })
        }),
        session_path: Rc::new(|| rt::env::get("PATH").unwrap_or_default()),
        tmp_dir: Rc::new(move || tmp.clone()),
        leftover_work_path: None,
        signal: controller.signal(),
        session_tools: None,
        boxes: None,
        idle_compaction_mode: None,
        auto_compact_limits: None,
    })
    .await
    .unwrap();
    let stream = adapter.events();
    let drained = rt::spawn(async move { while stream.next().await.unwrap().is_some() {} });
    let started = {
        let home = AccountHome { kind: AccountHomeKind::Account, account_id: Some("live".to_owned()), path: world.prepared_dir.clone() };
        let model = ModelSelection { model: "grok-build".to_owned(), ..ModelSelection::default() };
        let input = StartSessionInput {
            profile: Some(world.profile.clone()),
            ..StartSessionInput::new("live-1", &world.repo, home, model, RuntimeMode::ApprovalRequired)
        };
        adapter.start_session(input).await
    };
    let names = match &started {
        Ok(_) => tokio::select! {
            names = commands_ready.promise() => Some(names),
            () = rt::time::sleep(60_000) => None,
        },
        Err(_) => None,
    };
    let hook = fs::read_file_to_string(&world.hook_mark).unwrap_or_default();
    controller.abort();
    adapter.stop_all().await.unwrap();
    drained.await;

    started.unwrap();
    let names = names.expect("no available_commands_update with the profile plugin's skill");
    println!("catalog: {}", names.join(", "));
    for expected in ["profile-skill", "profile-cmd", "repo-skill"] {
        assert!(names.iter().any(|name| name == expected), "{expected} is in the catalog");
    }
    assert!(names.iter().any(|name| name.ends_with("plugin-skill")), "the profile plugin's skill is in the catalog");
    let global = global_skill_paths();
    let global_names: HashSet<&str> = global.iter().filter_map(|path| path.rsplit('/').next()).collect();
    for name in &names {
        assert!(!global_names.contains(name.as_str()), "no Global skill in the catalog: {name}");
    }
    assert!(hook.contains("fired"), "the profile's SessionStart hook ran");
}
