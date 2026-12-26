//! Port of apps/daemon/src/agent-host/adapters/codex/profile.test.ts
//!
//! Agent Profile threads (spec 2026-10-18 §6.2): the thread runs in the prepared home, and every `thread/start` / `thread/resume` switches off the
//! skills that are not the profile's (`skills.config`, nested), merged with the session-tool server config. Against the scripted mock app-server;
//! Global threads are covered by the other suites and stay as they were.
use crate::support::{Cleanups, account_home, cwd, methods, params, resolve_bin, start_input, write_script};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockCodexServer, MockConfig, create_fake_context};
use orq_agent_host_2::agent_host::session_tools::testing::{RecordingSessionToolsOptions, recording_session_tools};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, ForkConversationInput, ForkCut, RefreshSnapshotInput, StartSessionInput};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_api_agent_chat_13::api_pkg::agent_chat::ProviderSession;
use orq_session_profiles_1::session_profiles::manifest::codex::CodexPreparedSection;
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use rt::fs::{MkdirOptions, sync};
use rt::testing::{TempDir, temp_dir};
use rt::{Promise, Result};
use serde_json::{Map, Value, json};
use std::rc::Rc;

fn skill(path: &str, scope: &str, plugin_id: Option<&str>) -> Value {
    let name = path.split('/').rev().nth(1);
    json!({ "name": name, "description": "d", "path": path, "scope": scope, "enabled": true, "pluginId": plugin_id })
}

struct Prepared {
    prepared_dir: String,
    home: String,
    profile: HostThreadProfile,
    skills: Vec<Value>,
    _root: TempDir,
}
/// A prepared home with its manifest and a seeded state DB, plus a `$HOME` with a global skill.
async fn prepared(manifest: bool) -> Prepared {
    let root = temp_dir("codex-profile-");
    let (prepared_dir, home) = (root.join("prepared/v-1"), root.join("home"));
    // A global skill symlinked from elsewhere: Codex reports its real location.
    let elsewhere = root.join("dotfiles/skills/notes");
    for dir in [format!("{prepared_dir}/skills/video-cut"), format!("{home}/.agents/skills/pdf"), elsewhere.clone()] {
        sync::mkdir(&dir, MkdirOptions::RECURSIVE).unwrap();
    }
    sync::symlink(&elsewhere, &format!("{home}/.agents/skills/notes")).unwrap();
    sync::write_file(&format!("{prepared_dir}/state_5.sqlite"), "").unwrap();
    let profile = HostThreadProfile { profile_id: "editor".to_owned(), revision: "3".to_owned(), prepared_dir: prepared_dir.clone() };
    if manifest {
        let section = json!({
            "stateDbFile": "state_5.sqlite", "hideBuiltinSkills": true, "skills": ["video-cut"], "userSkillRoots": [format!("{home}/.agents/skills")]
        });
        let manifest = PreparedManifestFor {
            profile_id: "editor".to_owned(),
            revision: "3".to_owned(),
            account_key: "acc1".to_owned(),
            prepared_at: "2026-10-18T00:00:00.000Z".to_owned(),
            fingerprint: None,
            agent_section: rt::json::from_value::<CodexPreparedSection>(section).unwrap(),
            extra: Map::new(),
        };
        write_prepared_manifest(&prepared_dir, &manifest.into()).await.unwrap();
    }
    let skills = vec![
        skill(&format!("{prepared_dir}/skills/video-cut/SKILL.md"), "user", None),
        skill(&format!("{home}/.agents/skills/pdf/SKILL.md"), "user", None),
        skill(&format!("{elsewhere}/SKILL.md"), "user", None),
        skill(&root.join("repo/.agents/skills/build/SKILL.md"), "repo", None),
        skill(&format!("{prepared_dir}/plugins/cache/studio/render/1.0.0/skills/render/SKILL.md"), "user", Some("render@studio")),
    ];
    Prepared { prepared_dir, home, profile, skills, _root: root }
}
impl Prepared {
    /// The `skills.config` that switches off the two Global skills.
    fn switched_off(&self) -> Value {
        json!({ "config": [{ "path": self.skills[1]["path"], "enabled": false }, { "path": self.skills[2]["path"], "enabled": false }] })
    }
}

struct Started {
    server: MockCodexServer,
    adapter: Rc<dyn AgentAdapter>,
    started: Promise<Result<ProviderSession>>,
}
async fn start(cleanups: &mut Cleanups, p: &Prepared, resume: bool, with_tools: bool) -> Started {
    let server = cleanups.server(MockConfig { skills: Some(p.skills.clone()), ..MockConfig::turns([]) });
    let fake = create_fake_context(|context| {
        context.resolve_bin = resolve_bin(&server.bin);
        if with_tools {
            context.session_tools = Some(recording_session_tools(None, RecordingSessionToolsOptions::default()));
        }
        // The launch env still names the ACCOUNT home: the profile's home must win anyway.
        let home = p.home.clone();
        context.build_env = Rc::new(move |input| {
            let mut env: rt::Env = account_env(&home);
            env.extend(input.extra_env.into_iter().flatten().filter_map(|(name, value)| Some((name, value?))));
            Ok(env)
        });
    });
    let adapter = cleanups.adapter(&fake).await;
    adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd()), ..Default::default() }).await.unwrap();
    let started = adapter.start_session(StartSessionInput {
        profile: Some(p.profile.clone()),
        resume_cursor: resume.then(|| json!({ "threadId": "prior-thread" })),
        ..start_input("thread-p", account_home("acc1", "/accounts/acc1/home"))
    });
    Started { server, adapter, started }
}
fn account_env(home: &str) -> rt::Env {
    let path = rt::env::get("PATH").unwrap_or_default();
    [("PATH", &*path), ("HOME", home), ("CODEX_HOME", "/accounts/acc1/home")].into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect()
}

async fn carries_the_switch_offs(resume: bool) {
    let mut cleanups = Cleanups::default();
    let p = prepared(true).await;
    let Started { server, started, .. } = start(&mut cleanups, &p, resume, true).await;
    started.await.unwrap();
    let methods = methods(&server);
    let at = |name: &str| methods.iter().position(|method| method == name);
    let open = if resume { "thread/resume" } else { "thread/start" };
    assert!(at("skills/list") < at(open), "listed before the thread opens");
    let config = params(&server, open)["config"].clone();
    assert_eq!(config["skills"], p.switched_off());
    assert!(config.get("mcp_servers.orquester").is_some(), "Orquester's server is still attached");
    assert_eq!(params(&server, "skills/list"), json!({ "cwds": [cwd()] }));
    cleanups.run().await;
}
/// thread/start carries the skill switch-offs beside Orquester's server, in the prepared home
#[rt::test]
async fn thread_start_carries_the_skill_switch_offs() {
    carries_the_switch_offs(false).await;
}
/// thread/resume carries the skill switch-offs beside Orquester's server, in the prepared home
#[rt::test]
async fn thread_resume_carries_the_skill_switch_offs() {
    carries_the_switch_offs(true).await;
}

/// the thread's own catalog is what it loads: the listing minus the switched-off skills (Agent Profiles composer)
#[rt::test]
async fn the_threads_own_catalog_is_what_it_loads() {
    let mut cleanups = Cleanups::default();
    let p = prepared(true).await;
    let Started { adapter, started, .. } = start(&mut cleanups, &p, false, true).await;
    assert_eq!(adapter.session_catalog("thread-p").await.unwrap(), None, "nothing before the start listed");
    started.await.unwrap();
    let catalog = adapter.session_catalog("thread-p").await.unwrap().unwrap();
    let commands: Vec<&str> = catalog.slash_commands.iter().map(|command| &*command.name).collect();
    assert_eq!(commands, ["compact", "feedback"], "the host's own Codex commands");
    let skills: Vec<&str> = catalog.skills.iter().map(|entry| &*entry.name).collect();
    assert_eq!(skills, ["video-cut", "build", "render"]);
    assert!(!catalog.skills.iter().any(|entry| entry.path.starts_with(&p.home)), "never a Global skill");
    cleanups.run().await;
}

/// without a session-tool grant the switch-offs still go
#[rt::test]
async fn without_a_session_tool_grant_the_switch_offs_still_go() {
    let mut cleanups = Cleanups::default();
    let p = prepared(true).await;
    let Started { server, started, .. } = start(&mut cleanups, &p, false, false).await;
    started.await.unwrap();
    let config = params(&server, "thread/start")["config"].clone();
    assert_eq!(config["skills"], p.switched_off());
    assert_eq!(config.get("mcp_servers.orquester"), None, "no session tools without a grant");
    cleanups.run().await;
}

/// fails the start when the prepared manifest is missing — never a Global launch
#[rt::test]
async fn fails_the_start_when_the_prepared_manifest_is_missing() {
    let mut cleanups = Cleanups::default();
    let p = prepared(false).await;
    let Started { server, started, .. } = start(&mut cleanups, &p, false, true).await;
    let error = started.await.unwrap_err();
    assert!(error.message().contains("Agent Profile could not be loaded"), "{error}");
    // Only the snapshot probe ran: no thread was opened.
    assert!(!methods(&server).iter().any(|method| method == "thread/start" || method == "thread/resume"), "no thread was opened");
    cleanups.run().await;
}

/// fails the start when the prepared home lost its state DB
#[rt::test]
async fn fails_the_start_when_the_prepared_home_lost_its_state_db() {
    let mut cleanups = Cleanups::default();
    let p = prepared(true).await;
    sync::unlink(&format!("{}/state_5.sqlite", p.prepared_dir)).unwrap();
    let error = start(&mut cleanups, &p, false, true).await.started.await.unwrap_err();
    assert!(error.message().contains("not seeded"), "{error}");
    cleanups.run().await;
}

/// forks a profile child in its prepared home
#[rt::test]
async fn forks_a_profile_child_in_its_prepared_home() {
    let mut cleanups = Cleanups::default();
    let p = prepared(true).await;
    let server = cleanups.server(MockConfig { fork_thread_id: Some("forked-1".to_owned()), ..Default::default() });
    let (wrapper, env_log) = (format!("{}/codex-wrapper.sh", server.dir), format!("{}/codex-home.txt", server.dir));
    write_script(&wrapper, &format!("printf '%s' \"$CODEX_HOME\" > '{env_log}'\nexec '{}' \"$@\"", server.bin));
    let fake = create_fake_context(|context| {
        context.resolve_bin = resolve_bin(&wrapper);
        let home = p.home.clone();
        context.build_env = Rc::new(move |_| Ok(account_env(&home)));
    });
    let adapter = cleanups.adapter(&fake).await;
    adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd()), ..Default::default() }).await.unwrap();
    let input = ForkConversationInput {
        source_thread_id: "parent".to_owned(),
        source_resume_cursor: json!({ "threadId": "source-1" }),
        thread_id: "child".to_owned(),
        project_path: cwd(),
        cwd: cwd(),
        home: account_home("acc1", "/accounts/acc1/home"),
        server_pool: None,
        profile: Some(p.profile.clone()),
        box_: None,
        cut: ForkCut { first_removed_turn_id: None, retained_turn_ids: vec!["turn-1".to_owned()] },
    };
    let forked = adapter.fork_conversation(input).await.unwrap();
    assert_eq!(forked.resume_cursor, json!({ "threadId": "forked-1" }));
    assert_eq!(sync::read_file_to_string(&env_log).unwrap(), p.prepared_dir);
    cleanups.run().await;
}
