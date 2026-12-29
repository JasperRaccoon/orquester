//! Port of apps/daemon/src/agent-host/adapters/grok/profile-launch.test.ts
//!
//! Agent Profiles: what a Grok profile thread launches with (`profile_launch.rs`): `config.toml` rendered before every spawn with fresh
//! exclusion lists (symlinked, real and dangling Global skills; every discovered plugin but the profile's own), `--no-leader` /
//! `--plugin-dir` after the `agent` subcommand, a start that fails when inspect fails, and Global starts unchanged, through the real adapter
//! and spawn path against the mock ACP peer, with a fake `grok inspect`.
use crate::assert_matches_re;
use crate::support::Root;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_isolation::grok::{GROK_PROFILE_ENV, GROK_USER_SKILL_ROOTS, GrokDiscoveredPluginNamesOptions};
use orq_adapter_grok_3::agent_host::adapters::grok::box_launch::box_grok_plugin_names;
use orq_adapter_grok_3::agent_host::adapters::grok::profile_launch::{
    GrokPluginInspect, GrokProfileSpawn, GrokProfileSpawnInput, prepare_grok_profile_spawn,
};
use orq_adapters_1::agent_host::adapters::profile_manifest::ProfileLaunchError;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AgentAdapter, Clock, IdGen, RefreshSnapshotInput, SendTurnInput, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::{AgentHostBoxesOptions, BoxConnector, BoxLaunchAgent, BoxLaunchInput, create_agent_host_boxes};
use orq_agent_host_index_1::agent_host::boxes::testing::{RecordedSyncCall, recording_sync, recording_tokens};
use orq_agent_host_index_1::agent_host::index::testing::test_logger;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, InteractionMode, ModelSelection, RuntimeEventBody, RuntimeMode, SlashCommand,
};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxConnection};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnectionOptions, local_box_connection};
use orq_html_preview_1::agent_host::adapters::grok::create_grok_adapter;
use orq_mcp_7::session_profiles::preparers::grok_testing::{FIXTURE_SETTINGS, GROK_FIXTURE_SECRETS, GrokProfileFixture, make_grok_profile_fixture};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePreparer;
use orq_session_profiles_3::session_profiles::preparers::grok::GrokPreparer;
use rt::abort::AbortController;
use rt::date::Date;
use rt::fs::{MkdirOptions, sync as fs};
use rt::path::join;
use rt::process::node_path;
use rt::testing::fixture_path;
use rt::{Deferred, Env, Error, Promise, json};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// TOML read back as plain objects.
fn read_toml(dir: &str) -> Value {
    let text = fs::read_file_to_string(&join(&[dir, "config.toml"])).unwrap();
    toml_patch::parse(text).unwrap().to_json().unwrap().into()
}
fn write_script(path: &str, text: &str) {
    fs::write_file(path, text).unwrap();
    fs::chmod(path, 0o755).unwrap();
}
fn path_env() -> String {
    rt::env::get("PATH").unwrap_or_default()
}

/// A published prepared version of the fixture profile, with the manifest the daemon writes.
struct Setup {
    root: Root,
    fixture: GrokProfileFixture,
    prepared_dir: String,
    profile: HostThreadProfile,
    env: Env,
    account_home: String,
}
async fn setup() -> Setup {
    let root = Root::new("orq-grok-profile-launch-", &[]);
    let fixture = make_grok_profile_fixture(&root.path, FIXTURE_SETTINGS).await.unwrap();
    let prepared_dir = root.join("appdir/prepared/p1/grok/shared/v-1");
    fs::mkdir(&prepared_dir, MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
    let section = GrokPreparer.prepare(&fixture.context(&prepared_dir, &prepared_dir)).await.unwrap();
    let manifest = PreparedManifestFor {
        profile_id: "p1".into(),
        revision: "4".into(),
        account_key: "shared".into(),
        prepared_at: "2026-10-18T00:00:00.000Z".into(),
        fingerprint: None,
        agent_section: section,
        extra: Map::new(),
    };
    write_prepared_manifest(&prepared_dir, &manifest).await.unwrap();
    let profile = HostThreadProfile { profile_id: "p1".into(), revision: "4".into(), prepared_dir: prepared_dir.clone() };
    let account_home = root.join("account-home");
    fs::mkdir(&account_home, MkdirOptions::new()).unwrap();
    let env = Env::from([
        ("HOME".into(), fixture.home.clone()),
        ("PATH".into(), path_env()),
        ("GROK_AUTH_PATH".into(), join(&[&account_home, "auth.json"])),
    ]);
    Setup { root, fixture, prepared_dir, profile, env, account_home }
}
impl Setup {
    /// A spawn of `command`, inspected by `inspect` (the real path when absent).
    fn input(&self, command: &str, inspect: Option<GrokPluginInspect>) -> GrokProfileSpawnInput {
        GrokProfileSpawnInput { profile: Some(self.profile.clone()), env: self.env.clone(), command: command.into(), inspect }
    }
    fn input_with_auth(&self, auth_path: &str) -> GrokProfileSpawnInput {
        let mut input = self.input("grok", Some(fake_inspect(&[]).0));
        input.env.insert("GROK_AUTH_PATH".into(), auth_path.into());
        input
    }
    fn plugins(&self) -> Value {
        read_toml(&self.prepared_dir)["plugins"].clone()
    }
}

type InspectCalls = Rc<RefCell<Vec<GrokDiscoveredPluginNamesOptions>>>;

/// A `grok inspect` stand-in that reports `names` and records how it was run.
fn fake_inspect(names: &[&str]) -> (GrokPluginInspect, InspectCalls) {
    let calls = InspectCalls::default();
    let (recorded, names) = (calls.clone(), names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>());
    let inspect: GrokPluginInspect = Rc::new(move |options| {
        recorded.borrow_mut().push(options);
        let names = names.clone();
        Box::pin(async move { Ok(names) })
    });
    (inspect, calls)
}

/// The message of a start refused with a `ProfileLaunchError`.
fn refusal(outcome: rt::Result<Option<GrokProfileSpawn>>) -> String {
    let error: Error = outcome.expect_err("the start was not refused");
    error.downcast_ref::<ProfileLaunchError>().unwrap_or_else(|| panic!("not a ProfileLaunchError: {error:?}")).message.clone()
}

// prepareGrokProfileSpawn

/// renders config.toml with fresh exclusion lists and answers the env and the agent options
#[rt::test]
async fn renders_config_toml_with_fresh_exclusion_lists() {
    let setup = setup().await;
    let prepared = |file: &str| join(&[&setup.prepared_dir, file]);
    let skill = |name: &str| join(&[&setup.fixture.home, ".claude", "skills", name]);
    // A Global skill linked in AFTER the preparation: it must be listed at the spawn.
    let late_target = setup.root.join("late-target");
    fs::mkdir(&late_target, MkdirOptions::new()).unwrap();
    fs::symlink(&late_target, &skill("late-link")).unwrap();
    let (inspect, calls) = fake_inspect(&["superpowers", "toolbox", "orquester-profile-hooks", "hookify"]);

    let spawn = prepare_grok_profile_spawn(setup.input("grok", Some(inspect))).await.unwrap().expect("a profile spawn");

    let mut env: Env = GROK_PROFILE_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    env.insert("GROK_HOME".into(), setup.prepared_dir.clone());
    let agent_args = [
        "--no-leader",
        "--plugin-dir",
        &prepared("profile/plugins/pl1/toolbox"),
        "--plugin-dir",
        &prepared("profile/hooks-plugin/orquester-profile-hooks"),
    ]
    .map(str::to_owned);
    assert_eq!(spawn, GrokProfileSpawn { env, agent_args: agent_args.into() });
    assert_eq!(spawn.env.get("GROK_CLAUDE_SKILLS_ENABLED"), None, "Claude skills compat stays on (the repo's .claude/skills)");
    // inspect ran under the profile home, with the home as cwd (no project layer).
    {
        let calls = calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].cwd, setup.prepared_dir);
        assert_eq!(calls[0].env["GROK_HOME"], setup.prepared_dir);
        assert_eq!(calls[0].env["GROK_CLAUDE_HOOKS_ENABLED"], "false");
    }

    let config = read_toml(&setup.prepared_dir);
    let mut ignore: Vec<String> = GROK_USER_SKILL_ROOTS.map(str::to_owned).into();
    ignore.extend([
        skill("dangling"),
        skill("late-link"),
        late_target,
        skill("linked-one"),
        setup.root.join("shared-skills/linked-one"),
        skill("real-one"),
        prepared("bundled/skills"),
    ]);
    assert_eq!(config["skills"]["ignore"], json!(ignore));
    assert_eq!(config["plugins"], json!({"disabled": ["superpowers", "hookify"]}), "every discovered plugin but the profile's own");
    assert_eq!(config["cli"], json!({"installer": "npm", "auto_update": false, "use_leader": false}));
    assert_eq!(config["compat"]["claude"]["skills"], true);
    assert_eq!(config["compat"]["claude"]["hooks"], false);
    assert_eq!(config["ui"], json!({"permission_mode": "always-approve"}), "runtime settings carried over");
    assert_eq!(config["mcp_servers"]["search"]["env"]["API_KEY"], GROK_FIXTURE_SECRETS.env, "the profile's MCP servers");
    assert_eq!(config["mcp_servers"].get("global-one"), None, "never the Global ones");
    assert_eq!(fs::stat(&prepared("config.toml")).unwrap().mode & 0o777, 0o600);
    assert!(!fs::readdir(&setup.prepared_dir).unwrap().iter().any(|name| name.ends_with(".tmp")));
}

/// regenerates over a config.toml the CLI rewrote
#[rt::test]
async fn regenerates_over_a_config_toml_the_cli_rewrote() {
    let setup = setup().await;
    let config = join(&[&setup.prepared_dir, "config.toml"]);
    fs::write_file(&config, "[cli]\nuse_leader = true\n[compat.claude]\nhooks = true\n").unwrap();
    prepare_grok_profile_spawn(setup.input("grok", Some(fake_inspect(&[]).0))).await.unwrap();
    let config = read_toml(&setup.prepared_dir);
    assert_eq!(config["cli"]["use_leader"], false);
    assert_eq!(config["compat"]["claude"]["hooks"], false);
}

/// runs the real inspect path: the profile home as GROK_HOME and cwd
#[rt::test]
async fn runs_the_real_inspect_path() {
    let setup = setup().await;
    let bin = setup.root.join("grok");
    let (node, fake) = (json::stringify(&node_path()), json::stringify(&fixture_path("agent-isolation/testing/fake-grok-inspect.mjs")));
    write_script(&bin, &format!("#!/bin/sh\nexec {node} {fake} \"$@\"\n"));
    prepare_grok_profile_spawn(setup.input(&bin, None)).await.unwrap();
    // The fake reports $GROK_HOME and its cwd as plugin names: both the home.
    assert_eq!(setup.plugins(), json!({"disabled": [setup.prepared_dir]}));
}

/// boxes: a box thread's inspect runs the box's grok in the box, under the profile home; the home is synced again
#[rt::test]
async fn a_box_threads_inspect_runs_the_boxs_grok_in_the_box() {
    let setup = setup().await;
    // The box's own `grok` in `~/.local/bin` (its login PATH has none, nor does this machine's).
    let box_home = setup.root.join("box-home");
    fs::mkdir(&join(&[&box_home, ".local", "bin"]), MkdirOptions::RECURSIVE).unwrap();
    let shell = join(&[&box_home, "sh"]);
    write_script(&shell, "#!/bin/sh\nprintf \"%s\" \"/usr/bin:/bin\"\n");
    let box_grok = join(&[&box_home, ".local", "bin", "grok"]);
    let script = |code: i64| {
        let report = r#"{"plugins":[{"name":"in-box"},{"name":"%s"},{"name":"%s"},{"name":"toolbox"}]}"#;
        write_script(&box_grok, &format!("#!/bin/sh\nprintf '{report}' \"$GROK_HOME\" \"$(pwd)\"\nexit {code}\n"));
    };
    script(0);
    let connection = local_box_connection(LocalBoxConnectionOptions {
        sys: BoxSysInfoOverrides {
            home: Some(box_home.clone()),
            shell: Some(shell),
            agent_path: Some("/opt/orq-agent".into()),
            ..BoxSysInfoOverrides::default()
        },
        ..LocalBoxConnectionOptions::default()
    });
    let sync = recording_sync();
    let opened: Rc<dyn BoxConnection> = connection.clone();
    let connector: BoxConnector = Rc::new(move |_, _| {
        let connection = opened.clone();
        Box::pin(async move { Ok(connection) })
    });
    let grant = AgentTokenGrant { access_token: "t".into(), expires_at: None, ..AgentTokenGrant::default() };
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new(
        setup.root.join("host-appdir"),
        Some(connector),
        recording_tokens(grant),
        sync.clone(),
        test_logger(),
    ));
    let box_ = HostThreadBox {
        box_id: connection.box_id().to_owned(),
        socket_path: "/nonexistent/relay.sock".into(),
        sys: (*connection.sys()).clone(),
        paths: connection.paths(),
        ..HostThreadBox::default()
    };
    let home = AccountHome { kind: AccountHomeKind::Account, account_id: Some("acct-1".into()), path: setup.account_home.clone() };
    let input = BoxLaunchInput {
        profile: Some(setup.profile.clone()),
        ..BoxLaunchInput::new("t1", BoxLaunchAgent::Grok, box_, home, setup.root.path.clone())
    };
    let launch = boxes.launch(input).await.unwrap();
    assert_eq!(launch.bin, box_grok);

    prepare_grok_profile_spawn(setup.input(&launch.bin, Some(box_grok_plugin_names(&launch)))).await.unwrap();
    // The box's plugins, inspected with GROK_HOME and cwd the profile home (as the box knows it); the profile's own stays enabled.
    assert_eq!(setup.plugins(), json!({"disabled": ["in-box", setup.prepared_dir]}));
    launch.sync_profile().await.unwrap();
    assert_eq!(
        sync.calls.borrow().last(),
        Some(&RecordedSyncCall {
            op: "ensureSynced",
            box_id: connection.box_id().to_owned(),
            detail: json!({"agent": "grok", "configRoots": [setup.prepared_dir], "threadId": "t1"}),
        })
    );

    // A failing inspect in the box fails the start, as on this machine.
    script(3);
    let refused = prepare_grok_profile_spawn(setup.input(&launch.bin, Some(box_grok_plugin_names(&launch)))).await;
    assert_matches_re!(refusal(refused), "grok inspect --json in the box exited with code 3");
    launch.close().await;
}

/// fails the start when inspect fails, and leaves the config as it was
#[rt::test]
async fn fails_the_start_when_inspect_fails() {
    let setup = setup().await;
    let config = join(&[&setup.prepared_dir, "config.toml"]);
    let before = fs::read_file_to_string(&config).unwrap();
    let inspect: GrokPluginInspect = Rc::new(|_| Box::pin(async { Err("grok inspect --json exit 1: boom".to_owned()) }));
    assert_matches_re!(
        refusal(prepare_grok_profile_spawn(setup.input("grok", Some(inspect))).await),
        r"plugin list could not be read \(grok inspect --json exit 1: boom\)"
    );
    assert_eq!(fs::read_file_to_string(&config).unwrap(), before);
}

/// fails without the account's sign-in path, or with one inside the profile home
#[rt::test]
async fn fails_without_the_accounts_sign_in_path_or_with_one_inside_the_home() {
    let setup = setup().await;
    let missing = prepare_grok_profile_spawn(setup.input_with_auth("")).await.unwrap_err();
    assert_matches_re!(missing.message(), "GROK_AUTH_PATH");
    let inside = join(&[&setup.prepared_dir, "auth.json"]);
    let inside = prepare_grok_profile_spawn(setup.input_with_auth(&inside)).await.unwrap_err();
    assert_matches_re!(inside.message(), "cannot live in the profile's home");
}

/// fails when the prepared manifest names another revision
#[rt::test]
async fn fails_when_the_prepared_manifest_names_another_revision() {
    let setup = setup().await;
    let mut input = setup.input("grok", Some(fake_inspect(&[]).0));
    input.profile = Some(HostThreadProfile { revision: "5".into(), ..setup.profile.clone() });
    refusal(prepare_grok_profile_spawn(input).await);
}

// Grok adapter — profile starts: through the real spawn path, a wrapper `grok` answers `inspect` itself and records the ACP spawn's argv and
// env before handing over to the mock ACP peer.

struct Epoch;
impl Clock for Epoch {
    fn now(&self) -> Date {
        Date::new(0.0)
    }
    fn now_iso(&self) -> String {
        "2026-10-18T00:00:00.000Z".into()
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

struct Rig {
    adapter: Rc<dyn AgentAdapter>,
    controller: AbortController,
    drain: Promise<()>,
    turn_ended: Deferred<()>,
    record: String,
}
async fn adapter_rig(root: &str, extra: Env, inspect_exit: i64) -> Rig {
    let (record, bin) = (join(&[root, "spawn-record"]), join(&[root, "grok-wrapper"]));
    let quoted = |text: &str| json::stringify(&text);
    write_script(
        &bin,
        &[
            "#!/bin/sh".to_owned(),
            "if [ \"$1\" = inspect ]; then".to_owned(),
            r#"  printf '%s' '{"plugins":[{"name":"superpowers"},{"name":"toolbox"}]}'"#.to_owned(),
            format!("  exit {inspect_exit}"),
            "fi".to_owned(),
            format!("printf '%s\\n' \"$@\" > {}", quoted(&format!("{record}.argv"))),
            format!(
                "printf 'GROK_HOME=%s\\nGROK_AUTH_PATH=%s\\nGROK_CLAUDE_HOOKS_ENABLED=%s\\nGROK_CLAUDE_SKILLS_ENABLED=%s\\n' \"$GROK_HOME\" \"$GROK_AUTH_PATH\" \"$GROK_CLAUDE_HOOKS_ENABLED\" \"$GROK_CLAUDE_SKILLS_ENABLED\" > {}",
                quoted(&format!("{record}.env"))
            ),
            format!("exec {} {} \"$@\"", quoted(&node_path()), quoted(&fixture_path("agent-host/adapters/grok/testing/mock-grok.mjs"))),
            String::new(),
        ]
        .join("\n"),
    );
    let controller = AbortController::new();
    let mut child_env =
        Env::from([("PATH".into(), path_env()), ("TMPDIR".into(), root.into()), ("GROK_MOCK_SCENARIO".into(), "happy".into())]);
    child_env.extend(extra);
    let (attachment, attachments, tmp) = (root.to_owned(), root.to_owned(), root.to_owned());
    let adapter = create_grok_adapter(AdapterContext {
        logger: test_logger(),
        clock: Rc::new(Epoch),
        ids: Rc::new(CountedIds::default()),
        resolve_attachment_path: Rc::new(move |_, _| {
            let path = attachment.clone();
            Box::pin(async move { Ok(path) })
        }),
        attachments_dir: Rc::new(move |_| attachments.clone()),
        store_attachment: None,
        log_raw_frame: Rc::new(|_, _| {}),
        build_env: Rc::new(move |_| Ok(child_env.clone())),
        resolve_bin: Rc::new(move |_| {
            let bin = bin.clone();
            Box::pin(async move { Ok(Some(bin)) })
        }),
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
    let (stream, turn_ended) = (adapter.events(), Deferred::new());
    let ended = turn_ended.clone();
    let drain = rt::spawn(async move {
        while let Some(event) = stream.next().await.unwrap() {
            if matches!(event.body, RuntimeEventBody::TurnCompleted(_)) {
                ended.resolve(());
            }
        }
    });
    Rig { adapter, controller, drain, turn_ended, record }
}
impl Rig {
    async fn stop(self) {
        self.controller.abort();
        self.adapter.stop_all().await.unwrap();
        self.drain.await;
    }
    fn argv(&self) -> rt::Result<Vec<String>> {
        let text = fs::read_file_to_string(&format!("{}.argv", self.record))?;
        Ok(text.trim().split('\n').map(str::to_owned).collect())
    }
    fn env(&self) -> IndexMap<String, String> {
        let text = fs::read_file_to_string(&format!("{}.env", self.record)).unwrap();
        text.trim().split('\n').filter_map(|line| line.split_once('=')).map(|(name, value)| (name.into(), value.into())).collect()
    }
}
fn start_input(cwd: &str, profile: Option<&HostThreadProfile>) -> StartSessionInput {
    let path = profile.map_or(cwd, |profile| &profile.prepared_dir);
    let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: path.into() };
    let model = ModelSelection { model: "grok-4.6".into(), ..ModelSelection::default() };
    StartSessionInput { profile: profile.cloned(), ..StartSessionInput::new("t1", cwd, home, model, RuntimeMode::FullAccess) }
}
/// The recorded env of an ACP spawn.
fn spawned_env(home: &str, auth_path: &str, hooks: &str) -> IndexMap<String, String> {
    IndexMap::from([
        ("GROK_HOME".into(), home.into()),
        ("GROK_AUTH_PATH".into(), auth_path.into()),
        ("GROK_CLAUDE_HOOKS_ENABLED".into(), hooks.into()),
        ("GROK_CLAUDE_SKILLS_ENABLED".into(), String::new()),
    ])
}
impl Setup {
    /// The rig of a chat with this profile.
    async fn rig(&self, inspect_exit: i64) -> Rig {
        let mut env = self.env.clone();
        env.insert("GROK_HOME".into(), self.prepared_dir.clone());
        adapter_rig(&self.root.path, env, inspect_exit).await
    }
}

/// a profile start spawns `agent --no-leader --plugin-dir … ` with the profile env, after rendering the config
#[rt::test]
async fn a_profile_start_spawns_with_the_profile_options_and_env() {
    let setup = setup().await;
    let rig = setup.rig(0).await;
    rig.adapter.start_session(start_input(&setup.root.path, Some(&setup.profile))).await.unwrap();
    assert_eq!(
        rig.argv().unwrap(),
        [
            "agent",
            "--no-leader",
            "--plugin-dir",
            &join(&[&setup.prepared_dir, "profile/plugins/pl1/toolbox"]),
            "--plugin-dir",
            &join(&[&setup.prepared_dir, "profile/hooks-plugin/orquester-profile-hooks"]),
            "--always-approve",
            "stdio",
        ]
    );
    assert_eq!(rig.env(), spawned_env(&setup.prepared_dir, &setup.env["GROK_AUTH_PATH"], "false"));
    assert_eq!(setup.plugins(), json!({"disabled": ["superpowers"]}));
    rig.stop().await;
}

/// a profile session's commands never enter the machine's catalog: a Global chat's menu does not offer them
#[rt::test]
async fn a_profile_sessions_commands_never_enter_the_machines_catalog() {
    let setup = setup().await;
    let rig = setup.rig(0).await;
    rig.adapter.start_session(start_input(&setup.root.path, Some(&setup.profile))).await.unwrap();
    let turn = SendTurnInput {
        thread_id: "t1".into(),
        input: "hi".into(),
        attachments: vec![],
        model_selection: None,
        interaction_mode: InteractionMode::Default,
        continuation: None,
    };
    rig.adapter.send_turn(turn).await.unwrap();
    rig.turn_ended.promise().await;
    let offers_loop = |commands: &[SlashCommand]| commands.iter().any(|command| command.name == "loop");
    let own = rig.adapter.session_catalog("t1").await.unwrap().unwrap();
    assert!(offers_loop(&own.slash_commands), "the profile session reported it");
    let machine = rig.adapter.refresh_snapshot(RefreshSnapshotInput::default()).await.unwrap();
    assert!(!offers_loop(&machine.slash_commands));
    rig.stop().await;
}

/// a profile start fails when inspect fails — the agent is never spawned
#[rt::test]
async fn a_profile_start_fails_when_inspect_fails() {
    let setup = setup().await;
    let rig = setup.rig(3).await;
    let error = rig.adapter.start_session(start_input(&setup.root.path, Some(&setup.profile))).await.unwrap_err();
    assert_matches_re!(error.message(), "plugin list could not be read");
    assert_eq!(rig.argv().unwrap_err().code(), Some("ENOENT"), "no ACP child was started");
    assert!(!rig.adapter.has_session("t1"));
    rig.stop().await;
}

/// a Global start is unchanged: the plain argv, no profile env, no inspect
#[rt::test]
async fn a_global_start_is_unchanged() {
    let root = Root::new("orq-grok-global-", &[]);
    // An inspect would fail the start: a Global one must never run it.
    let rig = adapter_rig(&root.path, Env::from([("HOME".into(), root.path.clone())]), 3).await;
    rig.adapter.start_session(start_input(&root.path, None)).await.unwrap();
    assert_eq!(rig.argv().unwrap(), ["agent", "--always-approve", "stdio"]);
    assert_eq!(rig.env(), spawned_env("", "", ""));
    rig.stop().await;
}
