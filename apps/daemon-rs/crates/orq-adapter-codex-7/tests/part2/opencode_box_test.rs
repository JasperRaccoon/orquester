//! Port of apps/daemon/src/agent-host/boxes/opencode-box.test.ts
use crate::support::{
    assert_matches_re, box_connection, connector, grant, launch_box, launch_refusal, mkdirs, system, write_json, write_login_shell,
};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{FakeContext, create_fake_context};
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeRequestOptions;
use orq_adapter_opencode_2::agent_host::adapters::opencode::testing::peer::{Peer, make_peer};
use orq_adapter_opencode_3::agent_host::adapters::opencode::box_launch::{
    OpenCodeBoxConfig, OpenCodeBoxServerSpec, OpenCodeBoxStart, PrepareOpenCodeBoxServerInput, prepare_open_code_box_server,
};
use orq_adapter_opencode_3::agent_host::adapters::opencode::server::{OpenCodeServerPool, OpenCodeServerPoolOptions};
use orq_agent_host_boxes_1::agent_host::adapter_testing::Quiet;
use orq_agent_host_boxes_1::agent_host::boxes::{AgentHostBoxesOptions, create_agent_host_boxes};
use orq_agent_host_index_1::agent_host::boxes::testing::{RecordingSync, recording_sync, recording_tokens};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::read_mcp_bridge_entry;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile, HostThreadServerPool};
use orq_agent_host_support_1::agent_host::support::stderr::ClassifiedStderrLine;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use orq_config_3::config_pkg::box_mcp::with_run_in_box;
use orq_config_3::config_pkg::box_mcp_settings_path;
use rt::abort::AbortController;
use rt::fs::sync;
use rt::path::{dirname, join};
use rt::process::{SIGUSR2, kill};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env, Error, json, net};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

struct Setup {
    peer: Peer,
    appdir: TempDir,
    connection: Rc<LocalBoxConnection>,
    sync: Rc<RecordingSync>,
    fake: FakeContext,
    box_: HostThreadBox,
    host_env: Env,
    home: TempDir,
    xdg: TempDir,
}

fn setup(auth: Value) -> Setup {
    let home = temp_dir("opencode-box-home-");
    write_login_shell(&home);
    let peer = make_peer();
    sync::symlink(&peer.bin, &join(&[&home, ".local", "bin", "opencode"])).unwrap();
    // The host's own OpenCode config and logins (the source of truth; never synced).
    let xdg = temp_dir("opencode-box-xdg-");
    mkdirs(&xdg.join("config/opencode"));
    mkdirs(&xdg.join("data/opencode"));
    let github =
        json!({ "type": "local", "command": ["gh-mcp", "--stdio"], "environment": { "GITHUB_TOKEN": "{env:GH_PAT}", "KEY": "{file:./key.txt}" } });
    write_json(&xdg.join("config/opencode/opencode.json"), &json!({ "mcp": { "github": github } }));
    xdg.write("config/opencode/key.txt", "a \"quoted\" key\n");
    write_json(&xdg.join("data/opencode/auth.json"), &auth);
    let appdir = temp_dir("opencode-box-appdir-");
    let connection = box_connection(&home);
    let sync = recording_sync();
    let boxes = create_agent_host_boxes(AgentHostBoxesOptions::new(
        appdir.path(),
        connector(connection.clone()),
        recording_tokens(grant("unused", None)),
        sync.clone(),
        Rc::new(Quiet),
    ));
    let fake = create_fake_context(|context| {
        context.boxes = Some(boxes);
        let tmp = appdir.join("tmp");
        context.tmp_dir = Rc::new(move || tmp.clone());
    });
    let host_env = [
        ("PATH", rt::env::get("PATH").unwrap_or_default()),
        ("HOME", home.to_string()),
        ("XDG_CONFIG_HOME", xdg.join("config")),
        ("XDG_DATA_HOME", xdg.join("data")),
        ("GH_PAT", "ghp_host_secret".to_owned()),
        ("MOCK_REPORT_ENV", "OPENCODE_CONFIG_CONTENT".to_owned()),
    ];
    let host_env = host_env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    let box_ = launch_box(&*connection);
    Setup { peer, appdir, connection, sync, fake, box_, host_env, home, xdg }
}
impl Setup {
    fn input(&self, cwd: &str) -> PrepareOpenCodeBoxServerInput<'_> {
        PrepareOpenCodeBoxServerInput {
            context: &self.fake.context,
            start: OpenCodeBoxStart::new("t1", system(&self.home), cwd, self.box_.clone()),
            host_env: self.host_env.clone(),
        }
    }
}

fn box_pool() -> (Rc<OpenCodeServerPool>, AbortController) {
    box_pool_hearing(None)
}

fn box_pool_hearing(on_stderr: Option<Rc<dyn Fn(&str)>>) -> (Rc<OpenCodeServerPool>, AbortController) {
    let abort = AbortController::new();
    let mut options = OpenCodeServerPoolOptions::new(
        Rc::new(Quiet),
        Rc::new(|| Box::pin(async { Err(Error::new("a box server never resolves the host's binary")) })),
        Rc::new(|_| Err(Error::new("a box server never builds the host's env"))),
        abort.signal(),
    );
    options.on_stderr = on_stderr.map(|heard| Rc::new(move |_: &str, line: &ClassifiedStderrLine, _: &str| heard(&line.text)) as _);
    (OpenCodeServerPool::new(options), abort)
}

/// The host commands the bridged servers of a config content's `mcp` run, by name.
async fn host_commands(s: &Setup, mcp: &Value) -> Value {
    let mut commands = json!({});
    for (name, server) in mcp.as_object().into_iter().flatten() {
        let Some(server_id) = server["command"][2].as_str() else { continue };
        let entry = read_mcp_bridge_entry(&s.appdir, s.connection.box_id(), server_id).await.unwrap();
        commands[name] = json::to_value(&entry.target)["command"].take();
    }
    commands
}

/// The `mcp` of the config content a box server with `spec` would start with, and the host commands it bridges.
async fn configured_mcp(s: &Setup, spec: OpenCodeBoxServerSpec) -> (Value, Value) {
    let server = prepare_open_code_box_server(s.input(&s.home)).await.unwrap();
    let config = server.config_content(spec).await.unwrap();
    let mcp = config.content["mcp"].clone();
    let commands = host_commands(s, &mcp).await;
    config.release().await;
    (mcp, commands)
}

/// Starts a box server the way a chat does and answers the host commands its config content bridges, by name.
async fn bridged_commands(s: &Setup, profile: Option<HostThreadProfile>, server_pool: Option<HostThreadServerPool>) -> Value {
    let (pool, abort) = box_pool();
    let mut input = s.input(&s.home);
    input.start.profile = profile;
    let server = prepare_open_code_box_server(input).await.unwrap();
    let handle = pool.acquire(&s.home, server_pool.as_ref(), Some(server)).await.unwrap();
    let mut options = OpenCodeRequestOptions::new(10_000);
    options.label = Some("peer env".to_owned());
    let reported: Value = handle.client(&s.home, None).get("/__peer/env", options).await.unwrap();
    let content = json::parse(reported["OPENCODE_CONFIG_CONTENT"].as_str().unwrap_or("{}")).unwrap();
    let commands = host_commands(s, &content["mcp"]).await;
    handle.release();
    pool.stop_all().await.unwrap();
    abort.abort();
    commands
}

fn local_server(command: &str) -> Value {
    json!({ "type": "local", "command": [command] })
}

/// OpenCode in a box refuses a host whose OpenCode is signed in with OAuth
#[rt::test]
async fn open_code_in_a_box_refuses_a_host_signed_in_with_oauth() {
    let s = setup(json!({ "anthropic": { "type": "oauth", "refresh": "never-leaves", "access": "x", "expires": 0 } }));
    let (code, message) = launch_refusal(prepare_open_code_box_server(s.input("/w/p")).await);
    assert_eq!(code, "BOX_UNSUPPORTED");
    assert_matches_re!(&message, "anthropic");
    s.peer.cleanup();
}

/// opencode serve runs in the box, reached through a forwarded port; API keys and bridged servers ride its config content
#[rt::test]
async fn opencode_serve_runs_in_the_box() {
    let s = setup(json!({ "openrouter": { "type": "api", "key": "sk-or-host-key" } }));
    let project = temp_dir("opencode-box-project-");
    let (pool, abort) = box_pool();
    let mut server = prepare_open_code_box_server(s.input(&project)).await.unwrap();
    let registrations_released = Deferred::new();
    let (config_content, released) = (server.config_content.clone(), registrations_released.clone());
    server.config_content = Rc::new(move |spec| {
        let (config, released) = (config_content(spec), released.clone());
        Box::pin(async move {
            let config = config.await?;
            let release = config.release.clone();
            let release = Rc::new(move || {
                let (ended, released) = (release(), released.clone());
                Box::pin(async move {
                    ended.await;
                    released.resolve(());
                }) as rt::LocalBoxFuture<'static, ()>
            });
            Ok(OpenCodeBoxConfig { release, ..config })
        })
    });
    let handle = pool.acquire(&project, None, Some(server)).await.unwrap();
    assert_eq!(handle.pid, None);
    assert_matches_re!(&handle.url, r"^http:\/\/127\.0\.0\.1:\d+$");
    // The health check already passed through the forward; the peer reports the env it got.
    let mut options = OpenCodeRequestOptions::new(10_000);
    options.label = Some("peer env".to_owned());
    let reported: Value = handle.client(&project, None).get("/__peer/env", options).await.unwrap();
    let content = json::parse(reported["OPENCODE_CONFIG_CONTENT"].as_str().unwrap_or("{}")).unwrap();
    assert_eq!(content["provider"]["openrouter"]["options"]["apiKey"], "sk-or-host-key");
    let github = &content["mcp"]["github"];
    assert_eq!(github["type"], "local");
    assert_eq!(github["command"].as_array().unwrap()[..2], ["/opt/orq-agent", "mcp-bridge"]);
    assert_eq!(github["environment"], json!({ "GITHUB_TOKEN": "", "KEY": "" }));
    let server_id = github["command"][2].as_str().unwrap();
    // The bridge replaces the CLI that would have resolved the config's `{env:}` and `{file:}`.
    let entry = read_mcp_bridge_entry(&s.appdir, s.connection.box_id(), server_id).await.unwrap();
    assert_eq!(
        json::to_value(&entry.target),
        json!({
            "transport": "stdio",
            "command": "gh-mcp",
            "args": ["--stdio"],
            "env": { "GITHUB_TOKEN": "ghp_host_secret", "KEY": "a \"quoted\" key" }
        })
    );
    handle.release();
    pool.stop_all().await.unwrap();
    // The server's bridge registrations went with it.
    registrations_released.promise().await;
    assert_eq!(read_mcp_bridge_entry(&s.appdir, s.connection.box_id(), server_id).await, None);
    abort.abort();
    pool.stop_all().await.unwrap();
    s.peer.cleanup();
}

/// an OpenCode server in a box whose port was taken before it bound it is started on another one, its bridges kept
#[rt::test]
async fn an_open_code_server_in_a_box_whose_port_was_taken_is_started_on_another_one() {
    let mut s = setup(json!({}));
    s.host_env.insert("MOCK_MODE".to_owned(), "late".to_owned());
    // The first server's port, bound here before that server binds it.
    let taken: Rc<RefCell<Option<net::Server>>> = Rc::default();
    let first = taken.clone();
    let (pool, abort) = box_pool_hearing(Some(Rc::new(move |line| {
        let Some(found) = rt::re!(r"will bind port (\d+) \(pid (\d+)\)").exec(line) else { return };
        let (port, pid) = (found.str(1).parse::<u16>().unwrap(), found.str(2).parse().unwrap());
        if first.borrow().is_some() {
            return kill(pid, SIGUSR2).unwrap();
        }
        let server = net::create_server(net::ServerOptions::default(), |_| {});
        first.replace(Some(server.clone()));
        rt::spawn(async move {
            server.listen((port, "127.0.0.1")).await.unwrap();
            kill(pid, SIGUSR2).unwrap();
        })
        .detach();
    })));
    let server = prepare_open_code_box_server(s.input(&s.home)).await.unwrap();
    let handle = pool.acquire(&s.home, None, Some(server)).await.unwrap();
    let taken = taken.take().expect("the first server's port was taken");
    let mut options = OpenCodeRequestOptions::new(10_000);
    options.label = Some("peer env".to_owned());
    let reported: Value = handle.client(&s.home, None).get("/__peer/env", options).await.unwrap();
    let content = json::parse(reported["OPENCODE_CONFIG_CONTENT"].as_str().unwrap_or("{}")).unwrap();
    assert_eq!(host_commands(&s, &content["mcp"]).await, json!({ "github": "gh-mcp" }));
    handle.release();
    pool.stop_all().await.unwrap();
    abort.abort();
    taken.close().await.unwrap();
    s.peer.cleanup();
}

/// a profile chat's OpenCode in a box is bridged the profile's MCP servers, never the Global config's
#[rt::test]
async fn a_profile_chat_in_a_box_is_bridged_the_profiles_mcp_servers() {
    let s = setup(json!({}));
    let prepared_dir = s.appdir.join("prepared");
    let config_dir = join(&[&prepared_dir, "opencode"]);
    mkdirs(&config_dir);
    write_json(&join(&[&config_dir, "opencode.json"]), &json!({ "mcp": { "tracker": local_server("tracker-mcp") } }));
    let env = [("XDG_CONFIG_HOME", join(&[&prepared_dir, "xdg"])), ("OPENCODE_CONFIG_DIR", config_dir)];
    let env = env.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    let profile = HostThreadProfile { profile_id: "p1".to_owned(), revision: "1".to_owned(), prepared_dir };
    let server_pool = HostThreadServerPool { key: "profile:p1".to_owned(), env: Some(env), unset_env: None };
    assert_eq!(bridged_commands(&s, Some(profile), Some(server_pool)).await, json!({ "tracker": "tracker-mcp" }));
    s.peer.cleanup();
}

/// OpenCode in a box is bridged the servers of the OPENCODE_CONFIG file and of ~/.opencode, merged between the global dir and OPENCODE_CONFIG_DIR
#[rt::test]
async fn open_code_in_a_box_is_bridged_the_servers_of_the_other_config_files() {
    let mut s = setup(json!({}));
    let (extra_dir, custom) = (s.appdir.join("extra"), s.appdir.join("custom.json"));
    mkdirs(&extra_dir);
    mkdirs(&s.home.join(".opencode"));
    let servers = |servers: Value| json!({ "mcp": servers });
    write_json(&custom, &servers(json!({ "github": local_server("custom-gh"), "a": local_server("custom"), "b": local_server("custom") })));
    write_json(&s.home.join(".opencode/opencode.jsonc"), &servers(json!({ "a": local_server("home"), "b": local_server("home") })));
    write_json(&join(&[&extra_dir, "opencode.json"]), &servers(json!({ "b": local_server("extra") })));
    s.host_env.insert("OPENCODE_CONFIG".to_owned(), custom);
    s.host_env.insert("OPENCODE_CONFIG_DIR".to_owned(), extra_dir);
    let (_, commands) = configured_mcp(&s, OpenCodeBoxServerSpec::default()).await;
    assert_eq!(commands, json!({ "github": "custom-gh", "a": "home", "b": "extra" }));
    let elsewhere = OpenCodeBoxServerSpec {
        env: [("OPENCODE_TEST_HOME".to_owned(), s.appdir.to_string())].into_iter().collect(),
        unset_env: vec!["OPENCODE_CONFIG".to_owned()],
    };
    assert_eq!(configured_mcp(&s, elsewhere).await.1, json!({ "github": "gh-mcp", "b": "extra" }));
    s.peer.cleanup();
}

/// OpenCode in a box is handed what its files lack of the servers that are not bridged, with the box's variables in their references
#[rt::test]
async fn open_code_in_a_box_is_handed_what_its_files_lack_of_the_servers_that_are_not_bridged() {
    let mut s = setup(json!({}));
    let wiki = json!({ "type": "remote", "url": "https://wiki.example.com/mcp", "enabled": true });
    write_json(&s.xdg.join("config/opencode/opencode.jsonc"), &json!({ "mcp": { "wiki": wiki } }));
    mkdirs(&s.home.join(".opencode"));
    let docs = json!({ "type": "remote", "url": "https://docs.example.com/mcp" });
    let linter =
        json!({ "type": "local", "command": ["lint-mcp"], "environment": { "TOKEN": "{env:GITHUB_TOKEN}", "MODE": "{env:LINT_MODE}" } });
    write_json(&s.home.join(".opencode/opencode.json"), &json!({ "mcp": { "docs": docs, "linter": linter, "github": { "disabled": true } } }));
    let settings = box_mcp_settings_path(&s.appdir);
    mkdirs(&dirname(&settings));
    write_json(&settings, &with_run_in_box(&json!({}), "opencode", "linter", true));
    s.host_env.insert("GITHUB_TOKEN".to_owned(), "ghp_host_only".to_owned());
    s.host_env.insert("LINT_MODE".to_owned(), "strict".to_owned());
    let (mcp, _) = configured_mcp(&s, OpenCodeBoxServerSpec::default()).await;
    let in_box = json!({ "type": "local", "command": ["lint-mcp"], "environment": { "TOKEN": "", "MODE": "strict" } });
    assert_eq!(mcp, json!({ "docs": docs, "linter": in_box, "github": { "enabled": false } }));
    s.peer.cleanup();
}

/// an OpenCode server switched on or off by a later config file follows that file, in either spelling
#[rt::test]
async fn an_open_code_server_follows_the_switch_of_the_later_file() {
    let s = setup(json!({}));
    let earlier = json!({
        "github": { "enabled": false },
        "off": { "type": "local", "command": ["off-mcp"], "enabled": true },
        "on": { "type": "local", "command": ["on-mcp"], "enabled": false }
    });
    let later = json!({ "off": { "disabled": true }, "on": { "disabled": false } });
    write_json(&s.xdg.join("config/opencode/opencode.json"), &json!({ "mcp": earlier }));
    write_json(&s.xdg.join("config/opencode/opencode.jsonc"), &json!({ "mcp": later }));
    assert_eq!(configured_mcp(&s, OpenCodeBoxServerSpec::default()).await.1, json!({ "on": "on-mcp" }));
    s.peer.cleanup();
}

/// OpenCode in a box is bridged the servers of every config file it merges, OPENCODE_CONFIG_DIR's on top of the global dir's
#[rt::test]
async fn open_code_in_a_box_is_bridged_the_servers_of_every_config_file() {
    let mut s = setup(json!({}));
    let global_dir = s.xdg.join("config/opencode");
    let extra_dir = s.appdir.join("extra");
    mkdirs(&extra_dir);
    write_json(&join(&[&global_dir, "config.json"]), &json!({ "mcp": { "old": local_server("old-mcp"), "github": local_server("overridden") } }));
    let docs = json::stringify(&json!({ "mcp": { "docs": local_server("docs-mcp") } }));
    s.xdg.write("config/opencode/opencode.jsonc", format!("// mine\n{docs}"));
    write_json(
        &join(&[&extra_dir, "opencode.json"]),
        &json!({ "mcp": { "docs": local_server("extra-docs-mcp"), "extra": local_server("extra-mcp") } }),
    );
    s.host_env.insert("OPENCODE_CONFIG_DIR".to_owned(), extra_dir.clone());
    let commands = bridged_commands(&s, None, None).await;
    assert_eq!(commands, json!({ "old": "old-mcp", "github": "gh-mcp", "docs": "extra-docs-mcp", "extra": "extra-mcp" }));
    let synced = s.sync.calls.borrow()[0].detail.clone();
    assert_eq!(synced, json!({ "agent": "opencode", "configRoots": [global_dir, extra_dir], "threadId": "t1" }));
    s.peer.cleanup();
}
