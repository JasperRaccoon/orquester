//! Port of apps/daemon/src/devices/agent-device.test.ts (`agent_device.rs` is in orq-devices-2; its fake host is here).
use super::test_support::{lease, matches, refusal, refused};
use super::testing::FakeDeviceHost;
use async_trait::async_trait;
use orq_devices_1::devices::host::{AgentDeviceCommand, ProgressFn};
use orq_devices_2::devices::agent_device::{
    AgentDeviceClient, AgentDeviceDeps, AgentDeviceError, AgentDeviceResult, AgentDeviceRunOptions, AgentDeviceTarget, agent_device_data,
    agent_device_session, create_agent_device_client,
};
use orq_devices_2::devices::toolchain::{AndroidSdkStatus, DeviceToolName, DeviceToolStatus, DeviceToolchain};
use rt::abort::{AbortController, AbortSignal};
use rt::fs::{WatchOptions, watch};
use rt::json::Value;
use rt::testing::{TempDir, fixture, temp_dir};
use rt::{Deferred, Env};
use serde_json::json;
use std::rc::Rc;

fn answer(name: &str) -> AgentDeviceResult {
    let stdout = fixture(&format!("devices/fixtures/agent-device/{name}.json"));
    let json = rt::json::parse(&stdout).unwrap();
    AgentDeviceResult { exit_code: i64::from(json["success"] == false), stdout, json: Some(json), ..Default::default() }
}
fn answered(exit_code: i64, json: Value) -> AgentDeviceResult {
    AgentDeviceResult { exit_code, json: Some(json), ..Default::default() }
}
fn crashed(stderr: &str) -> AgentDeviceResult {
    AgentDeviceResult { exit_code: 2, stderr: stderr.to_owned(), ..Default::default() }
}
#[track_caller]
fn data(result: &AgentDeviceResult, command: &str) -> Value {
    Value::Object(agent_device_data(result, command).unwrap())
}
#[track_caller]
fn catch_error(result: &AgentDeviceResult, command: &str) -> AgentDeviceError {
    let error = agent_device_data(result, command).unwrap_err();
    error.downcast_ref::<AgentDeviceError>().cloned().unwrap_or_else(|| panic!("{error}"))
}

/// automation sessions stay stable per chat, host and device without colliding across chats or hosts
#[test]
fn sessions_are_stable_per_chat_host_and_device() {
    let session = agent_device_session("thread-1", "local", "emulator-5554");
    assert_eq!(session, agent_device_session("thread-1", "local", "emulator-5554"));
    assert_ne!(session, agent_device_session("thread-2", "local", "emulator-5554"));
    assert_ne!(session, agent_device_session("thread-1", "box:a", "emulator-5554"));
}

/// batch (type/wait text through stdin): the step's data and the step's own refusal
#[test]
fn a_batch_answers_its_steps_data_and_refusal() {
    let batch = |answer: Value| data(&answered(0, json!({ "success": true, "data": answer })), "batch");
    let step = json!({ "waitedMs": 120, "text": "Done" });
    assert_eq!(batch(json!({ "total": 1, "executed": 1, "results": [{ "command": "wait", "data": step }] })), step);
    assert_eq!(batch(json!({ "results": [{ "ok": true }] })), json!({ "ok": true }));
    assert_eq!(batch(json!({})), json!({}));
    // Observed (0.21.31): a one-step batch's refusal keeps the step's code; the prefix goes.
    let message = "Batch failed at step 1 (type): No active session. Run open first.";
    let failed = json!({ "success": false, "error": { "code": "SESSION_NOT_FOUND", "message": message, "details": { "step": 1, "command": "type" } } });
    let error = catch_error(&answered(1, failed), "batch");
    assert_eq!(error.cli_code.as_deref(), Some("SESSION_NOT_FOUND"));
    assert!(error.message.starts_with("No active session"));
}

/// output: data from real answers; refusals become DeviceErrors that name the next call, without host paths
#[test]
fn refusals_name_the_next_call_without_host_paths() {
    let click = data(&answer("click-settle"), "click");
    assert_eq!(click["x"], 360);
    assert_eq!(click["refLabel"], "Google search");
    assert_eq!(data(&answer("devices"), "devices")["devices"].as_array().unwrap().len(), 2);

    let stale = catch_error(&answer("err-ref"), "click");
    assert_eq!(stale.code.as_str(), "INVALID_ARGUMENT");
    matches(&stale.message, "Take a new snapshot");
    assert_eq!(stale.reason.as_deref(), Some("plain_ref_requires_complete_frame"));

    let unknown = catch_error(&answer("err-cmd"), "bogus");
    assert_eq!(unknown.code.as_str(), "INVALID_ARGUMENT");
    assert_eq!(unknown.cli_code.as_deref(), Some("INVALID_ARGS"));

    let session = catch_error(&answer("home3"), "home");
    assert_eq!(session.cli_code.as_deref(), Some("SESSION_NOT_FOUND"));
    matches(&session.message, "open_app");
    assert!(!session.message.contains("/tmp/orq-smoke"));

    let boom = catch_error(&crashed("boom at /var/lib/x/y.js:1\n"), "snapshot");
    assert_eq!(boom.code.as_str(), "UNAVAILABLE");
    assert!(boom.message.contains("boom") && !boom.message.contains("/var/lib/x/y.js"));
    let path = catch_error(&crashed("see https://example.com/a/b and /home/u/.agent-device/x.log"), "snapshot");
    assert!(path.message.contains("https://example.com/a/b"));
    assert!(!path.message.contains("/home/u/.agent-device/x.log"));
}

/// A node script standing in for the CLI: `(dir, path)`.
fn fake_cli(script: &str) -> (TempDir, String) {
    let dir = temp_dir("orq-ad-cli-");
    let path = dir.write("agent-device.mjs", script);
    rt::fs::sync::chmod(&path, 0o700).unwrap();
    (dir, path)
}

struct Toolchain(Option<String>);
#[async_trait(?Send)]
impl DeviceToolchain for Toolchain {
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>> {
        Ok(Vec::new())
    }
    async fn ensure_tool(&self, _name: DeviceToolName, _signal: &AbortSignal, _on_progress: Option<ProgressFn>) -> rt::Result<String> {
        Ok(String::new())
    }
    fn tool_bin(&self, _name: DeviceToolName) -> Option<String> {
        self.0.clone()
    }
    async fn android_status(&self, _profiles: &[String]) -> rt::Result<AndroidSdkStatus> {
        Ok(AndroidSdkStatus::default())
    }
    async fn ensure_android(&self, _profiles: &[String], _signal: &AbortSignal, _on_progress: Option<ProgressFn>) -> rt::Result<()> {
        Ok(())
    }
}
fn client(bin: Option<String>, env: Env) -> Rc<dyn AgentDeviceClient> {
    create_agent_device_client(AgentDeviceDeps { toolchain: Rc::new(Toolchain(bin)), env })
}
/// `host.agentDeviceCommand = () => ({ command: process.execPath, args, env })`.
fn own_command(host: &FakeDeviceHost, args: &[&str], env: &[(&str, &str)]) {
    let own = AgentDeviceCommand {
        command: rt::process::node_path(),
        args: args.iter().map(|&arg| arg.to_owned()).collect(),
        env: env.iter().map(|&(key, value)| (key.to_owned(), value.to_owned())).collect(),
    };
    host.agent_device_command.replace(Some(Rc::new(move || Some(own.clone()))));
}
async fn run(
    client: &Rc<dyn AgentDeviceClient>,
    host: &Rc<FakeDeviceHost>,
    over: Value,
    command: &str,
    args: &[&str],
    options: AgentDeviceRunOptions,
) -> rt::Result<AgentDeviceResult> {
    let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
    client.run(&AgentDeviceTarget { host: host.clone(), lease: lease(over) }, command, &args, options).await
}
fn stdin(text: &str) -> AgentDeviceRunOptions {
    AgentDeviceRunOptions { stdin: Some(text.to_owned()), ..Default::default() }
}
fn configured(path: &str) -> Rc<FakeDeviceHost> {
    let host = FakeDeviceHost::local();
    host.agent_device_config.replace(Some(path.to_owned()));
    host
}

/// the runner: the toolchain's CLI under this Node, the host's config, no token in argv, stdin, scrubbed env
#[rt::test]
async fn the_runner_scrubs_the_environment_and_pins_the_config() {
    let (_dir, cli) = fake_cli(
        r#"let input = ""; process.stdin.on("data", (d) => (input += d)).on("end", () => {
      const env = process.env;
      console.log("preliminary CLI diagnostic");
      console.log(JSON.stringify({ success: true, data: { argv: process.argv.slice(2), input, env } }));
    });"#,
    );
    let host = configured("/state/agent-device/local.json");
    let path = rt::env::get("PATH").unwrap_or_default();
    let env = [
        ("PATH", path.as_str()),
        ("HOME", "/home/device-test"),
        ("LANG", "en_US.UTF-8"),
        ("AGENT_DEVICE_DAEMON_AUTH_TOKEN", "leak"),
        ("AGENT_DEVICE_CONFIG", "/evil"),
        ("ANTHROPIC_API_KEY", "secret-provider"),
        ("NODE_OPTIONS", "--require /tmp/evil.js"),
    ];
    let client = client(Some(cli.clone()), env.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect());
    let result = run(&client, &host, json!({}), "fill", &["@e3", "--text-stdin", "--settle"], stdin("secret words")).await.unwrap();
    let sent = data(&result, "fill");
    let session = agent_device_session("thread-1", "local", "emulator-5554");
    let argv = json!([
        "--config", "/state/agent-device/local.json", "--session", session, "--platform", "android", "--serial", "emulator-5554", "--json", "fill",
        "@e3", "--text-stdin", "--settle"
    ]);
    assert_eq!(sent["argv"], argv);
    assert_eq!(sent["input"], "secret words");
    assert_eq!(sent["env"]["HOME"], "/home/device-test");
    assert_eq!(sent["env"]["LANG"], "en_US.UTF-8");
    for key in ["AGENT_DEVICE_DAEMON_AUTH_TOKEN", "AGENT_DEVICE_CONFIG", "ANTHROPIC_API_KEY", "NODE_OPTIONS"] {
        assert_eq!(sent["env"].get(key), None, "{key}");
    }
    own_command(&host, &[&cli], &[("HOME", "/host/home"), ("AGENT_DEVICE_HOME", "/host/state")]);
    let ios = run(&client, &host, json!({ "platform": "ios", "deviceId": "UDID" }), "snapshot", &["-i"], AgentDeviceRunOptions::default()).await.unwrap();
    let ios = data(&ios, "snapshot");
    assert_eq!(ios["env"]["HOME"], "/host/home");
    assert_eq!(ios["env"]["AGENT_DEVICE_HOME"], "/host/state");
    assert_eq!(ios["argv"].as_array().unwrap()[4..], ["--platform", "ios", "--udid", "UDID", "--json", "snapshot", "-i"]);
    assert!(!sent["argv"].as_array().unwrap().iter().any(|arg| arg.as_str().is_some_and(|arg| arg.contains("secret") || arg.contains("leak"))));
}

/// the runner: a one-step batch reads its steps from /dev/stdin
#[rt::test]
async fn a_batch_reads_its_steps_from_dev_stdin() {
    let (_dir, cli) =
        fake_cli(r#"import { readFileSync } from "node:fs"; console.log(JSON.stringify({ success: true, data: { steps: readFileSync("/dev/stdin", "utf8") } }));"#);
    let host = configured("/state/agent-device/local.json");
    let client = client(Some(cli), rt::env::all());
    let steps = rt::json::stringify(&json!([{ "command": "type", "input": { "text": " saver" } }]));
    let result = run(&client, &host, json!({}), "batch", &["--steps-file", "/dev/stdin"], stdin(&steps)).await.unwrap();
    assert_eq!(result.json.unwrap()["data"]["steps"], steps);
}

/// the runner: a host's own command wins; missing config, missing CLI, timeouts and aborts refuse
#[rt::test]
async fn missing_pieces_timeouts_and_aborts_refuse() {
    let (slow, cli) = fake_cli(
        r#"import { writeFileSync } from "node:fs";
    writeFileSync(new URL("./started", import.meta.url), "ready");
    setTimeout(() => console.log("{}"), 30_000);"#,
    );
    /// Settles once something in the slow CLI's directory changes: it runs.
    fn started(dir: &str) -> impl Future<Output = ()> {
        let change = Deferred::new();
        let changed = change.clone();
        let watcher = watch(dir, WatchOptions::default(), move |_| {
            changed.resolve(());
        });
        let watcher = watcher.unwrap();
        async move {
            change.promise().await;
            watcher.close();
        }
    }
    let host = FakeDeviceHost::local();
    let client = client(None, rt::env::all());

    own_command(&host, &["-e", "console.log(JSON.stringify({ success: true, data: {} }))", "--"], &[]);
    refused(run(&client, &host, json!({}), "snapshot", &[], AgentDeviceRunOptions::default()).await, "UNAVAILABLE", "");
    host.agent_device_command.replace(None);
    host.agent_device_config.replace(Some("/c.json".into()));
    let no_cli = refusal(run(&client, &host, json!({}), "snapshot", &[], AgentDeviceRunOptions::default()).await);
    matches(&no_cli.message, "not installed");

    own_command(&host, &[&cli], &[]);
    let start = |options: AgentDeviceRunOptions| {
        let (client, host) = (client.clone(), host.clone());
        rt::spawn(async move { run(&client, &host, json!({}), "snapshot", &[], options).await })
    };
    let running = started(&slow);
    // Long enough that the CLI is up before the deadline, which then passes on a stopped clock.
    let waiting = start(AgentDeviceRunOptions { timeout_ms: Some(120_000), ..Default::default() });
    running.await;
    tokio::time::pause();
    rt::time::advance(120_000).await;
    tokio::time::resume();
    matches(&refusal(waiting.await).message, "timed out");

    let abort = AbortController::new();
    let running = started(&slow);
    let pending = start(AgentDeviceRunOptions { signal: abort.signal(), ..Default::default() });
    let exited = pending.clone();
    tokio::select! {
        () = running => {}
        _ = exited => panic!("the stalled fixture exited before cancellation"),
    }
    abort.abort();
    refused(pending.await, "CANCELLED", "");

    let starting = run(&client, &host, json!({ "deviceId": null }), "snapshot", &[], AgentDeviceRunOptions::default()).await;
    matches(&refusal(starting).message, "still starting");
}
