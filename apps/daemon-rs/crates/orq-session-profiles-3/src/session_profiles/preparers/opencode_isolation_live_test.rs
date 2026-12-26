//! Port of apps/daemon/src/session-profiles/preparers/opencode-isolation.live.test.ts
//!
//! Agent Profiles, OpenCode isolation against the REAL CLI, with no model call and no login (spec 2026-10-18 §6.4, §8). OPT-IN: runs only with
//! `ORQUESTER_OPENCODE_LIVE=1` (it spawns the installed `opencode`; `ORQUESTER_OPENCODE_BIN` overrides the binary, else `opencode` on PATH).
//! Each `opencode debug …` takes a minute or more (OpenCode installs its plugin dependency into every config dir first; the registry is pointed
//! at a closed port so it fails fast and offline).
//!
//! A fake HOME under the OS temp dir (a global `~/.config/opencode` with an MCP server, a plugin file, a skill, a command, an agent and
//! AGENTS.md; `~/.claude/skills` with a real and a SYMLINKED skill; `~/.agents/skills`; `~/.claude/CLAUDE.md`; `~/.config/gh`; `~/.opencode`
//! with an MCP server, a command and an agent) and a git repo with AGENTS.md, `.claude/skills`, `.agents/skills` and
//! `.opencode/{skills,commands}`. Temp `XDG_DATA_HOME`/`XDG_CACHE_HOME`/`XDG_STATE_HOME`, so nothing real is read or written.
//!
//! The profile run uses exactly the env the launch contribution gives the keyed server; a Global run of the same fixture is checked too, so
//! every "absent" below is a real absence.
//!
//! Instructions are only assembled for a model request, so the second check runs `opencode run` against a local fake OpenAI-compatible
//! provider (an in-test HTTP server, no key, no network) and reads the system prompt OpenCode sent it.
use super::*;
use crate::session_profiles::lifecycle::lifecycle_test::{Logs, homes_in};
use crate::session_profiles::manifest::PreparedSectionFor;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use rt::fs::RmOptions;
use rt::http::{Server, create_server};
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::TempDir;
use rt::Env;
use std::rc::Rc;

/// The CLI to run, or `None` (with the reason printed) when these tests are not asked for.
fn live_bin() -> Option<String> {
    if rt::env::get("ORQUESTER_OPENCODE_LIVE").as_deref() != Some("1") {
        eprintln!("skipped: set ORQUESTER_OPENCODE_LIVE=1 to run against the real opencode CLI");
        return None;
    }
    let on_path = || {
        let path = rt::env::get("PATH").unwrap_or_default();
        path.split(':').map(|dir| join(&[dir, "opencode"])).find(|bin| fs::sync::access(bin, fs::constants::X_OK).is_ok())
    };
    let bin = rt::env::truthy("ORQUESTER_OPENCODE_BIN").or_else(on_path);
    if bin.is_none() {
        eprintln!("skipped: no opencode binary");
    }
    bin
}

const CLI_TIMEOUT_MS: i64 = 8 * 60_000;

fn skill(name: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} description\n---\nbody\n")
}

/// Every path below `dir`, sorted.
async fn snapshot(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut left = vec![dir.to_owned()];
    while let Some(path) = left.pop() {
        for entry in fs::readdir_types(&path).await.unwrap() {
            let full = join(&[&path, &entry.name]);
            out.push(rt::path::relative(dir, &full));
            if entry.is_directory() {
                left.push(full);
            }
        }
    }
    out.sort();
    out
}

struct World {
    root: TempDir,
    bin: String,
    prepared_dir: String,
    section: OpenCodePreparedSection,
    server_pool: HostThreadServerPool,
}

async fn world(bin: String) -> Rc<World> {
    let root = rt::testing::temp_dir("orq-opencode-live-");
    let write = |path: &str, text: &str| root.write(path, text);
    let mcp_config = |name: &str, more: Value| {
        let mut config = json!({ "$schema": SCHEMA_URL, "mcp": { name: { "type": "local", "command": ["true"], "enabled": false } } });
        json::spread(config.as_object_mut().unwrap(), &more);
        json::stringify(&config)
    };
    let global = "home/.config/opencode";
    write(&format!("{global}/opencode.json"), &mcp_config("global-mcp", json!({ "share": "disabled" })));
    write(&format!("{global}/AGENTS.md"), "GLOBAL INSTRUCTIONS\n");
    write(&format!("{global}/skills/global-oc-skill/SKILL.md"), &skill("global-oc-skill"));
    write(&format!("{global}/plugin/global-plugin.js"), "export const G = async () => ({});\n");
    write(&format!("{global}/commands/global-cmd.md"), "---\ndescription: global\n---\nx\n");
    write(&format!("{global}/agents/global-agent.md"), "---\ndescription: a global agent\nmode: subagent\n---\nYou are.\n");
    write("home/.claude/CLAUDE.md", "USER CLAUDE MEMORY\n");
    write("home/.claude/skills/claude-user-skill/SKILL.md", &skill("claude-user-skill"));
    write("shared-skills/linked-skill/SKILL.md", &skill("linked-skill"));
    fs::symlink(&root.join("shared-skills/linked-skill"), &root.join("home/.claude/skills/linked-skill")).await.unwrap();
    write("home/.agents/skills/agents-user-skill/SKILL.md", &skill("agents-user-skill"));
    write("home/.config/gh/hosts.yml", "github.com: {}\n");
    write("home/.opencode/opencode.json", &mcp_config("home-mcp", json!({})));
    write("home/.opencode/command/home-cmd.md", "---\ndescription: home\n---\nx\n");
    write("home/.opencode/agent/home-agent.md", "---\ndescription: a home agent\nmode: subagent\n---\nYou are.\n");

    write("work/repo/AGENTS.md", "REPO INSTRUCTIONS\n");
    // Shadowed by AGENTS.md in Global; the same in a profile.
    write("work/repo/CLAUDE.md", "REPO CLAUDE SHADOWED\n");
    // A repo with only CLAUDE.md: OpenCode's project-instruction fallback.
    write("work/claude-only/CLAUDE.md", "REPO CLAUDE ONLY\n");
    write("work/repo/.claude/skills/repo-skill/SKILL.md", &skill("repo-skill"));
    write("work/repo/.agents/skills/repo-agents-skill/SKILL.md", &skill("repo-agents-skill"));
    write("work/repo/.opencode/skills/repo-oc-skill/SKILL.md", &skill("repo-oc-skill"));
    write("work/repo/.opencode/commands/repo-cmd.md", "---\ndescription: repo\n---\nx\n");
    for repo in ["work/repo/.git", "work/claude-only/.git"] {
        fs::mkdir(&root.join(repo), MkdirOptions::RECURSIVE).await.unwrap();
    }

    let skill_file = write("profile/skills/s1/SKILL.md", &skill("profile-skill"));
    let command = write("profile/commands/c1.md", "---\ndescription: profile cmd\n---\nDo it.\n");
    let plugin = write("profile/plugins/pl1/profile-plugin.js", "export const P = async () => ({});\n");
    let resolved = json::from_value(json!({
        "profileId": "live",
        "revision": "1",
        "name": "Live",
        "agent": "opencode",
        "settings": { "hideBuiltinSkills": true, "claudeWorkflowTool": true },
        "instructions": "PROFILE INSTRUCTIONS",
        "skills": [{ "id": "s1", "name": "profile-skill", "dir": dirname(&skill_file), "skillFile": skill_file }],
        "commands": [{ "id": "c1", "name": "profile-cmd", "file": command }],
        "mcpServers": [
            { "id": "m1", "name": "profile-mcp", "transport": "stdio", "command": "true", "env": { "TOKEN": "x" }, "headers": {}, "advanced": {} },
        ],
        "hooks": [],
        "plugins": [{ "id": "pl1", "name": "profile-plugin.js", "cacheDir": dirname(&plugin) }],
        "skipped": [],
    }))
    .unwrap();
    let prepared_dir = root.join("appdir/prepared/live/opencode/shared/v-live-1");
    fs::mkdir(&prepared_dir, MkdirOptions::RECURSIVE.mode(0o700)).await.unwrap();
    let ctx = SessionProfilePrepareContext {
        resolved,
        agent: SessionProfileAgentId::Opencode,
        account_key: "shared".into(),
        account_home: None,
        system_homes: homes_in(&root.join("home")),
        staging_dir: prepared_dir.clone(),
        prepared_dir: prepared_dir.clone(),
        previous_prepared_dir: None,
        appdir: root.join("appdir"),
        // The real binary: preparation probes it for OPENCODE_TEST_HOME (else this home refuses).
        cli_bin: Some(bin.clone()),
        logger: Rc::new(Logs::default()),
        signal: None,
    };
    let section = OpenCodePreparedSection::from_sections(OpencodePreparer.prepare(&ctx).await.unwrap()).unwrap();
    let launch = ProfileLaunchContext {
        profile: HostThreadProfile { profile_id: "live".into(), revision: "1".into(), prepared_dir: prepared_dir.clone() },
        manifest_section: section.clone(),
        account_id: None,
        account_home: Some(root.join(global)),
        project_path: root.join("work/repo"),
        launch_env: Env::default(),
    };
    let server_pool = opencode_launch_contribution(&launch).await.unwrap().server_pool.unwrap();
    assert!(server_pool.env.is_some());
    Rc::new(World { root, bin, prepared_dir, section, server_pool })
}

/// How one run differs from a Global one: `env` over the base env, then `unset` removed.
#[derive(Clone, Default)]
struct Launch {
    env: IndexMap<String, String>,
    unset: Vec<String>,
}

impl World {
    fn profile(&self) -> Launch {
        Launch { env: self.server_pool.env.clone().unwrap(), unset: self.server_pool.unset_env.clone().unwrap_or_default() }
    }

    async fn run(&self, mode: &str, args: &[&str], launch: &Launch, cwd: &str) -> String {
        let at = |path: &str| self.root.join(path);
        let base = [
            ("PATH", rt::env::get("PATH").unwrap_or_default()),
            ("HOME", at("home")),
            ("TMPDIR", at(".")),
            ("XDG_CONFIG_HOME", at("home/.config")),
            ("XDG_DATA_HOME", at(&format!("state-{mode}/data"))),
            ("XDG_CACHE_HOME", at(&format!("state-{mode}/cache"))),
            ("XDG_STATE_HOME", at(&format!("state-{mode}/state"))),
            ("OPENCODE_DISABLE_AUTOUPDATE", "1".into()),
            ("OPENCODE_DISABLE_MODELS_FETCH", "1".into()),
            // The dependency install OpenCode runs in every config dir: offline, failing fast.
            ("BUN_CONFIG_REGISTRY", "http://127.0.0.1:9/".into()),
            ("npm_config_registry", "http://127.0.0.1:9/".into()),
        ];
        let mut env: Env = base.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
        env.extend(launch.env.clone());
        for name in &launch.unset {
            env.shift_remove(name);
        }
        let options = ExecFileOptions {
            cwd: Some(at(cwd)),
            env: Some(env),
            timeout: CLI_TIMEOUT_MS,
            max_buffer: Some(64 * 1024 * 1024),
            ..Default::default()
        };
        let running = exec_file(&self.bin, args, options);
        // `opencode run` reads a piped stdin to its end.
        if let Some(child) = &running.child {
            child.stdin().end();
        }
        running.await.unwrap_or_else(|error| panic!("opencode {} failed: {error}", args.join(" "))).stdout
    }

    async fn debug(&self, mode: &str, args: &[&str], launch: &Launch) -> Value {
        let args: Vec<&str> = std::iter::once("debug").chain(args.iter().copied()).collect();
        json::parse(&self.run(mode, &args, launch, "work/repo").await).unwrap()
    }

    async fn observe(&self, mode: &str, launch: &Launch) -> Observed {
        let skills = self.debug(mode, &["skill"], launch).await;
        let mut skills: Vec<_> = skills.as_array().unwrap().iter().map(|skill| skill["name"].as_str().unwrap().to_owned()).collect();
        skills.sort();
        let config = self.debug(mode, &["config"], launch).await;
        let build = self.debug(mode, &["agent", "build"], launch).await;
        Observed { skills, config, build }
    }

    /// The `Instructions from: <path>` files (sorted) and the full system prompt of one `opencode run`.
    async fn instructions(&self, mode: &str, cwd: &str, launch: &Launch) -> (Vec<String>, String) {
        let provider = FakeProvider::start().await;
        let mut launch = launch.clone();
        launch.env.insert("OPENCODE_CONFIG_CONTENT".to_owned(), provider.config.clone());
        self.run(mode, &["run", "hello", "-m", "fake/m"], &launch, cwd).await;
        provider.server.close().await.unwrap();
        // The main agent's request is the one with the environment block; the title agent's has none.
        let system = provider.systems.borrow().iter().find(|text| text.contains("<env>")).cloned();
        let system = system.expect("the main agent's request reached the fake provider");
        let mut files: Vec<_> = rt::re!(r"Instructions from: (\S+)", "g").match_all(&system).map(|found| found.str(1).to_owned()).collect();
        files.sort();
        (files, system)
    }

    fn sorted_paths(&self, paths: &[&str]) -> Vec<String> {
        let mut paths: Vec<_> = paths.iter().map(|path| self.root.join(path)).collect();
        paths.sort();
        paths
    }
}

/// A local OpenAI-compatible endpoint that records the system prompt of every chat request.
struct FakeProvider {
    server: Server,
    config: String,
    systems: Rc<RefCell<Vec<String>>>,
}
impl FakeProvider {
    async fn start() -> Self {
        let systems: Rc<RefCell<Vec<String>>> = Rc::default();
        let seen = systems.clone();
        let server = create_server(move |req, res| {
            let (req, res, seen) = (req.clone(), res.clone(), seen.clone());
            rt::spawn(async move {
                let body = req.collect_text().await.unwrap();
                let request = json::parse(json::non_empty(Some(&body)).unwrap_or("{}")).unwrap();
                for message in json::get_array(&request, &["messages"]).into_iter().flatten().filter(|message| message["role"] == "system") {
                    let content = &message["content"];
                    seen.borrow_mut().push(content.as_str().map_or_else(|| json::stringify(content), str::to_owned));
                }
                let answer = |object: &str, choice: Value| {
                    json::stringify(&json!({ "id": "c1", "created": 1, "model": "m", "object": object, "choices": [choice] }))
                };
                if request["stream"] == true {
                    res.write_head(200, [("content-type", "text/event-stream")]).unwrap();
                    for choice in [
                        json!({ "index": 0, "delta": { "role": "assistant", "content": "ok" }, "finish_reason": null }),
                        json!({ "index": 0, "delta": {}, "finish_reason": "stop" }),
                    ] {
                        res.write(format!("data: {}\n\n", answer("chat.completion.chunk", choice)));
                    }
                    res.end_with("data: [DONE]\n\n");
                } else {
                    res.write_head(200, [("content-type", "application/json")]).unwrap();
                    let choice = json!({ "index": 0, "message": { "role": "assistant", "content": "ok" }, "finish_reason": "stop" });
                    res.end_with(answer("chat.completion", choice));
                }
            })
            .detach();
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        let options = json!({ "baseURL": format!("http://127.0.0.1:{}/v1", server.port()), "apiKey": "none" });
        let config = json!({
            "provider": { "fake": { "npm": "@ai-sdk/openai-compatible", "name": "Fake", "options": options, "models": { "m": { "name": "m" } } } },
            "model": "fake/m",
            "small_model": "fake/m",
        });
        Self { server, config: json::stringify(&config), systems }
    }
}

struct Observed {
    skills: Vec<String>,
    config: Value,
    build: Value,
}
impl Observed {
    /// The sorted keys of one of the config's sections.
    fn keys(&self, section: &str) -> Vec<&str> {
        let mut keys = self.config[section].as_object().map(json::keys).unwrap_or_default();
        keys.sort_unstable();
        keys
    }
    fn plugins(&self) -> Vec<String> {
        let specs = self.config["plugin"].as_array().into_iter().flatten();
        specs.map(|spec| json::string(if spec.is_array() { &spec[0] } else { spec })).collect()
    }
}

/// a profile server loads only the profile's items and the repo's own; Global loads the user's
#[rt::test]
async fn a_profile_server_loads_only_the_profiles_items_and_the_repos_own() {
    let Some(bin) = live_bin() else { return };
    let w = world(bin).await;
    let global_dir = w.root.join("home/.config/opencode");
    let real_before = snapshot(&global_dir).await;

    let (as_profile, as_global) = (w.profile(), Launch::default());
    let runs = [("profile", as_profile), ("global", as_global)].map(|(mode, launch)| {
        let w = w.clone();
        async move { Rc::new(w.observe(mode, &launch).await) }
    });
    let [profile, global] = rt::promise::all_settled(runs).await.try_into().ok().unwrap();

    // Global baseline: the user's items are there (so their absence below means something).
    for name in ["global-oc-skill", "claude-user-skill", "linked-skill", "agents-user-skill", "repo-skill", "repo-agents-skill", "repo-oc-skill"] {
        assert!(global.skills.iter().any(|skill| skill == name), "Global loads {name}: {}", global.skills.join(", "));
    }
    for (section, item) in [
        ("mcp", "global-mcp"),
        ("command", "global-cmd"),
        ("agent", "global-agent"),
        // Global reads ~/.opencode.
        ("mcp", "home-mcp"),
        ("command", "home-cmd"),
        ("agent", "home-agent"),
    ] {
        assert!(global.keys(section).contains(&item), "{section} {item}");
    }
    assert!(global.plugins().iter().any(|spec| spec.ends_with("/global-plugin.js")));

    // The profile: its own items plus the repo's, nothing of the user's.
    assert_eq!(profile.skills, ["customize-opencode", "profile-skill", "repo-agents-skill", "repo-oc-skill", "repo-skill"]);
    assert_eq!(profile.keys("mcp"), ["profile-mcp"]);
    let (commands, agents) = (profile.keys("command"), profile.keys("agent"));
    assert!(commands.contains(&"profile-cmd"));
    assert!(commands.contains(&"repo-cmd"));
    assert!(!commands.contains(&"global-cmd"));
    assert!(!agents.contains(&"global-agent"));
    // ~/.opencode stays out (OPENCODE_TEST_HOME, proven against this binary at preparation).
    let test_home = w.section.test_home.as_ref().unwrap();
    assert!(test_home.verified, "{:?}", test_home.reason);
    assert!(!commands.contains(&"home-cmd"));
    assert!(!agents.contains(&"home-agent"));
    let plugins = profile.plugins();
    let own = format!("file://{}", join(&[&w.prepared_dir, "opencode/plugin/profile-plugin.js"]));
    assert!(plugins.contains(&own), "{}", plugins.join(", "));
    let status_plugin = format!("/{OPENCODE_STATUS_PLUGIN_FILE}");
    assert_eq!(plugins.iter().filter(|spec| spec.ends_with(&status_plugin)).count(), 1, "the status plugin loads once");
    assert!(!plugins.iter().any(|spec| spec.contains(&global_dir)), "no plugin of the global dir");
    assert_eq!(profile.config["skills"], json!({ "paths": [".claude/skills", ".agents/skills"] }));
    // Built-ins hidden: the build agent denies customize-opencode (the model's skill listing filters on it).
    let last_rule = profile.build["permission"].as_array().into_iter().flatten().rfind(|rule| rule["permission"] == "skill");
    assert_eq!(last_rule, Some(&json!({ "permission": "skill", "pattern": "customize-opencode", "action": "deny" })));

    // The shadow keeps other tools' config; the real global dir was never written by the profile run.
    assert_eq!(fs::readlink(&join(&[&w.prepared_dir, "xdg", "gh"])).await.unwrap(), w.root.join("home/.config/gh"));
    assert_eq!(fs::read_file_to_string(&join(&[&w.prepared_dir, "xdg/gh/hosts.yml"])).await.unwrap(), "github.com: {}\n");
    // The Global run itself writes OpenCode's own dependency files there; nothing else appears.
    let own_file = rt::re!(r"^(node_modules|package\.json|package-lock\.json|bun\.lock|\.gitignore)(\/|$)");
    let added: Vec<_> = snapshot(&global_dir).await.into_iter().filter(|path| !real_before.contains(path) && !own_file.test(path)).collect();
    assert!(added.is_empty(), "{}", added.join(", "));
}

/// instructions: the profile's and the repo's own (AGENTS.md, else CLAUDE.md) as in Global; never the user's
#[rt::test]
async fn instructions_are_the_profiles_and_the_repos_own_never_the_users() {
    let Some(bin) = live_bin() else { return };
    let w = world(bin).await;
    let (as_profile, as_global) = (w.profile(), Launch::default());
    let profile_agents = "appdir/prepared/live/opencode/shared/v-live-1/opencode/AGENTS.md";
    let global_agents = "home/.config/opencode/AGENTS.md";
    let (repo, claude_only) = ("work/repo", "work/claude-only");

    let runs = [
        ("i-global-a", repo, &as_global),
        ("i-global-c", claude_only, &as_global),
        ("i-profile-a", repo, &as_profile),
        ("i-profile-c", claude_only, &as_profile),
    ]
    .map(|(mode, cwd, launch)| {
        let (w, launch) = (w.clone(), launch.clone());
        async move { w.instructions(mode, cwd, &launch).await }
    });
    let [in_repo, in_claude_only, profile_in_repo, profile_in_claude_only] = rt::promise::all_settled(runs).await.try_into().unwrap();
    // Global baseline: its AGENTS.md and the repo's AGENTS.md (a shadowed CLAUDE.md does not load).
    assert_eq!(in_repo.0, w.sorted_paths(&[global_agents, "work/repo/AGENTS.md"]));
    assert_eq!(in_claude_only.0, w.sorted_paths(&[global_agents, "work/claude-only/CLAUDE.md"]));
    // The profile: its AGENTS.md, and the repo's files exactly as in Global.
    assert_eq!(profile_in_repo.0, w.sorted_paths(&[profile_agents, "work/repo/AGENTS.md"]));
    assert_eq!(profile_in_claude_only.0, w.sorted_paths(&[profile_agents, "work/claude-only/CLAUDE.md"]));
    for (_, system) in [&profile_in_repo, &profile_in_claude_only] {
        assert!(system.contains("PROFILE INSTRUCTIONS"));
        for absent in
            ["USER CLAUDE MEMORY", "GLOBAL INSTRUCTIONS", "claude-user-skill", "linked-skill", "agents-user-skill", "global-oc-skill"]
        {
            assert!(!system.contains(absent), "the profile's prompt has no {absent}");
        }
    }

    // A profile without instructions: an empty AGENTS.md, so ~/.claude/CLAUDE.md never steps in.
    let profile_agents = w.root.join(profile_agents);
    fs::write_file(&profile_agents, "").await.unwrap();
    let (files, system) = w.instructions("i-profile-empty", claude_only, &as_profile).await;
    assert_eq!(files, w.sorted_paths(&["work/claude-only/CLAUDE.md"]));
    assert!(!system.contains("USER CLAUDE MEMORY"));
    // Control: without that file (and without OPENCODE_TEST_HOME, which moves that lookup too) OpenCode does fall back to the user's CLAUDE.md:
    // why the file is always written.
    fs::rm(&profile_agents, RmOptions::new()).await.unwrap();
    let mut uncovered = as_profile.clone();
    uncovered.unset.push(OPENCODE_TEST_HOME_ENV.to_owned());
    let (files, _) = w.instructions("i-profile-none", claude_only, &uncovered).await;
    assert_eq!(files, w.sorted_paths(&["home/.claude/CLAUDE.md", "work/claude-only/CLAUDE.md"]));
}
