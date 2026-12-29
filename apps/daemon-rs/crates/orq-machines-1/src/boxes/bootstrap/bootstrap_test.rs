//! Port of apps/daemon/src/boxes/bootstrap/bootstrap.test.ts. The module is `orq-boxes-temporary-1`'s; the test reads its probes with
//! `machines/pairing/probe`, which is here.
use crate::machines::pairing::probe::parse_probe_lines;
use orq_api_5::api_pkg::ByoMachineKind;
use orq_boxes_1::boxes::contracts::{BootstrapInput, BoxBootstrap};
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::{
    ByoPairingScriptInput, OOM_DROPIN_LINES, bootstrap_second_stage, build_bootstrap, byo_pairing_script, byo_unpair_cleanup_script,
    byo_windows_pairing_command, normalize_daemon_url,
};
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::http::{Server, create_server};
use rt::process::{SpawnOptions, SpawnSyncOptions, SpawnSyncReturns, Stdio, spawn, spawn_sync};
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Env, re};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const TOKEN: &str = "obt_test-TOKEN.value_0123456789abcdef";
// Split so secret scanners do not read the fake key as a real one.
const TS_KEY: &str = concat!("tskey-auth-", "kTEST1CNTRL-0123456789abcdefABCDEF");
const BOX_ID: &str = "box-0123456789ab";

fn input() -> BootstrapInput {
    BootstrapInput {
        box_id: BOX_ID.into(),
        daemon_url: "https://orq.example.com:8443/base/".into(),
        bootstrap_token: TOKEN.into(),
        tailscale_auth_key: None,
        container: false,
    }
}
/// A box that joins the tailnet first.
fn tailnet_input() -> BootstrapInput {
    BootstrapInput { tailscale_auth_key: Some(TS_KEY.into()), ..input() }
}
fn build(input: BootstrapInput) -> BoxBootstrap {
    build_bootstrap(&input).unwrap()
}

fn yaml(text: &str) -> Value {
    yaml_js::parse(text, &yaml_js::Options::default()).unwrap().to_json()
}
fn cloud_init_script(cloud_init: &str) -> String {
    let cloud = yaml(cloud_init);
    let files = cloud["write_files"].as_array().unwrap();
    let script = files.iter().find(|file| file["path"] == "/var/lib/orq-agent/bootstrap.sh").expect("cloud-init carries the bootstrap script");
    let content = script["content"].as_str().unwrap();
    if script.get("encoding").is_some_and(|encoding| encoding == "b64") {
        rt::buffer::into_utf8(rt::base64::decode(content))
    } else {
        content.to_owned()
    }
}

fn sync(file: &str, args: &[&str], options: SpawnSyncOptions) -> SpawnSyncReturns {
    spawn_sync(file, args, options).unwrap()
}
fn has(command: &str) -> bool {
    sync("sh", &["-c", &format!("command -v {command}")], SpawnSyncOptions { stdio: Stdio::Ignore.into(), ..Default::default() }).status == Some(0)
}

fn pairing_input(kind: ByoMachineKind, name: &str) -> ByoPairingScriptInput {
    ByoPairingScriptInput {
        box_id: BOX_ID.into(),
        daemon_url: "https://orq.example.com".into(),
        bootstrap_token: TOKEN.into(),
        kind,
        name: name.into(),
        unattended: false,
    }
}

/// `assert.throws(…, pattern)`.
#[track_caller]
fn refused<T>(result: rt::Result<T>, part: &str) {
    match result {
        Ok(_) => panic!("not refused ({part})"),
        Err(error) => assert!(error.message().contains(part), "{}", error.message()),
    }
}

// Static checks

/// validates its input before anything reaches a script
#[test]
fn validates_its_input_before_anything_reaches_a_script() {
    refused(build_bootstrap(&BootstrapInput { box_id: "x".into(), ..input() }), "box id");
    refused(build_bootstrap(&BootstrapInput { bootstrap_token: "short".into(), ..input() }), "token");
    refused(build_bootstrap(&BootstrapInput { bootstrap_token: format!("{TOKEN}'; rm -rf /"), ..input() }), "token");
    refused(build_bootstrap(&BootstrapInput { tailscale_auth_key: Some("tskey $(id)".into()), ..input() }), "Tailscale");
    refused(normalize_daemon_url("http://orq.example.com"), "https");
    refused(normalize_daemon_url("https://user:pw@orq.example.com"), "credentials");
    refused(normalize_daemon_url("https://orq.example.com/?a=1"), "query");
    for path in ["/;id;/path", "/&id/path", "/|id/path", "/(id)/path"] {
        refused(normalize_daemon_url(&format!("https://orq.example.com{path}")), "characters");
    }
    for (url, normalized) in [
        ("https://orq.example.com/base%3Bdata%26part%7Cname/", "https://orq.example.com/base%3Bdata%26part%7Cname"),
        ("https://orq.example.com/`name`", "https://orq.example.com/%60name%60"),
        ("https://orq.example.com:8443/base/", "https://orq.example.com:8443/base"),
        ("http://127.0.0.1:4000", "http://127.0.0.1:4000"),
    ] {
        assert_eq!(normalize_daemon_url(url).unwrap(), normalized);
    }
}

/// bootstrap serialization keeps secrets out of argv and writes cloud-init secret files privately
#[test]
fn serialization_keeps_secrets_out_of_argv() {
    let boot = build(tailnet_input());
    assert!(boot.container_command.iter().all(|arg| !arg.contains(TOKEN) && !arg.contains(TS_KEY)));
    for (name, value) in [
        ("ORQ_DAEMON_URL", "https://orq.example.com:8443/base"),
        ("ORQ_BOX_ID", BOX_ID),
        ("ORQ_BOOTSTRAP_TOKEN", TOKEN),
        ("ORQ_TAILSCALE_AUTHKEY", TS_KEY),
    ] {
        assert_eq!(boot.env.get(name).map(String::as_str), Some(value), "{name}");
    }
    let cloud = yaml(&boot.cloud_init);
    for secret in [TOKEN, TS_KEY] {
        let file = cloud["write_files"].as_array().unwrap().iter().find(|file| file["content"] == secret).unwrap();
        assert_eq!(file["permissions"], "0600");
    }
    let script = cloud_init_script(&boot.cloud_init);
    assert!(!script.contains(TOKEN) && !script.contains(TS_KEY));
    let runs = cloud["runcmd"].as_array().unwrap();
    assert!(runs.iter().any(|command| command[0] == "/bin/sh" && command[1] == "/var/lib/orq-agent/bootstrap.sh"));
    assert!(boot.powershell_script.starts_with("#ps1_sysnative\n"));
    assert!(boot.powershell_script.contains("/api/boxes/agent/win32-x64"));
}

/// containers use userspace tailscaled and hand orq-agent its proxy
#[test]
fn containers_use_userspace_tailscaled() {
    let boot = build(BootstrapInput { container: true, ..tailnet_input() });
    for script in [&boot.posix_script, &boot.container_command[2]] {
        assert!(script.contains("--tun=userspace-networking"));
        assert!(script.contains("ORQ_PROXY="));
    }
    assert!(build(tailnet_input()).posix_script.contains("https://tailscale.com/install.sh"));
}

/// the POSIX scripts parse under dash, bash and busybox sh
#[test]
fn the_posix_scripts_parse_under_every_shell() {
    let mut scripts: Vec<String> = ["posix", "container"].map(|variant| bootstrap_second_stage(variant).unwrap()).into();
    for variant in [
        input(),
        tailnet_input(),
        BootstrapInput { container: true, ..input() },
        BootstrapInput { container: true, ..tailnet_input() },
    ] {
        let boot = build(variant);
        let cloud = cloud_init_script(&boot.cloud_init);
        scripts.extend([boot.posix_script, boot.container_command[2].clone(), cloud, boot.staged_posix_script.unwrap()]);
    }
    for kind in [ByoMachineKind::Linux, ByoMachineKind::Macos] {
        for unattended in [false, true] {
            scripts.push(byo_pairing_script(&ByoPairingScriptInput { unattended, ..pairing_input(kind, "Mac 'mini' $(x)") }).unwrap());
        }
    }
    scripts.push(byo_unpair_cleanup_script());
    scripts.sort();
    scripts.dedup();
    let shells: [&[&str]; 3] = [&["dash", "-n"], &["bash", "-n"], &["busybox", "sh", "-n"]];
    let shells: Vec<_> = shells.into_iter().filter(|shell| has(shell[0])).collect();
    assert!(!shells.is_empty(), "at least one POSIX shell to check with");
    for script in &scripts {
        for shell in &shells {
            let result = sync(shell[0], &shell[1..], SpawnSyncOptions { input: Some(script.clone().into_bytes()), ..Default::default() });
            assert_eq!(result.status, Some(0), "{}: {}", shell.join(" "), result.stderr_text());
        }
    }
}

// End to end: a local "daemon" serving a fake orq-agent

const FAKE_AGENT: &str = r#"#!/bin/sh
case "$1" in
  --version) echo 0.0.0-test ;;
  run | install-service)
    {
      echo "cmd=$1"
      echo "url=$ORQ_DAEMON_URL"
      echo "box=$ORQ_BOX_ID"
      echo "file=$ORQ_BOOTSTRAP_TOKEN_FILE"
      echo "proxy=${ORQ_PROXY:-}"
      echo "token=$(cat "$ORQ_BOOTSTRAP_TOKEN_FILE")"
      echo "mode=$(stat -c %a "$ORQ_BOOTSTRAP_TOKEN_FILE")"
    } >"$ORQ_TEST_RESULT"
    env >"$ORQ_TEST_RESULT.env" ;;
  *) exit 2 ;;
esac
"#;

#[derive(Default)]
struct DaemonState {
    url: RefCell<String>,
    /// Path and `authorization` of each request.
    requests: RefCell<Vec<(String, Option<String>)>>,
    /// Status code to answer before serving anything.
    fail_first: Cell<Option<i64>>,
    /// The token was spent by a first connect: every request is refused.
    spent: Cell<bool>,
    /// How many requests to answer with a redirect to `/stolen` (on this same server) first.
    redirect_first: Cell<usize>,
}
struct FakeDaemon {
    state: Rc<DaemonState>,
    url: String,
    server: Server,
}
impl std::ops::Deref for FakeDaemon {
    type Target = DaemonState;
    fn deref(&self) -> &DaemonState {
        &self.state
    }
}
impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.server.close();
    }
}
impl FakeDaemon {
    /// The paths asked for, without the platform.
    fn paths(&self) -> Vec<String> {
        let platform = re!(r"linux-(x64|arm64)(-musl)?$");
        self.requests.borrow().iter().map(|(path, _)| platform.replace(path, "linux")).collect()
    }
}

async fn start_fake_daemon() -> FakeDaemon {
    let state = Rc::new(DaemonState::default());
    let daemon = state.clone();
    let server = create_server(move |request, response| {
        let (path, authorization) = (request.url(), request.header("authorization"));
        daemon.requests.borrow_mut().push((path.clone(), authorization.clone()));
        if daemon.redirect_first.get() > 0 && path != "/stolen" {
            daemon.redirect_first.set(daemon.redirect_first.get() - 1);
            let location = format!("{}/stolen", daemon.url.borrow());
            response.write_head(302, [("location", location.as_str())]).unwrap().end();
            return;
        }
        if let Some(status) = daemon.fail_first.take() {
            response.write_head(status, ()).unwrap().end();
            return;
        }
        if daemon.spent.get() || authorization != Some(format!("Bearer {TOKEN}")) {
            response.write_head(401, ()).unwrap().end();
            return;
        }
        if let Some(stage) = re!(r"^\/api\/boxes\/bootstrap\/([^/]+)$").exec(&path) {
            let script = bootstrap_second_stage(stage.str(1));
            let status = if script.is_none() { 404 } else { 200 };
            response.write_head(status, [("content-type", "text/x-shellscript")]).unwrap().end_with(script.unwrap_or_default());
            return;
        }
        if !re!(r"^\/api\/boxes\/agent\/linux-(x64|arm64)(-musl)?$").test(&path) {
            response.write_head(404, ()).unwrap().end();
            return;
        }
        response.write_head(200, [("content-type", "application/octet-stream")]).unwrap().end_with(FAKE_AGENT);
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    let url = format!("http://127.0.0.1:{}", server.port());
    state.url.replace(url.clone());
    FakeDaemon { state, url, server }
}

struct Sandbox {
    dir: TempDir,
    home: String,
    bin: String,
    result: String,
    log: String,
}
impl Sandbox {
    /// An executable in the shim bin dir.
    async fn shim(&self, name: &str, body: &str) {
        let file = format!("{}/{name}", self.bin);
        write(&file, format!("#!/bin/sh\n{body}\n")).await;
        fs::chmod(&file, 0o755).await.unwrap();
    }
    async fn argv_log(&self) -> String {
        read(&self.log).await
    }
    /// The `curl` and `tailscale` command lines run.
    async fn argv_lines(&self) -> Vec<String> {
        self.argv_log().await.split('\n').filter(|line| line.starts_with("curl ") || line.starts_with("tailscale ")).map(str::to_owned).collect()
    }
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn write(path: &str, data: impl AsRef<[u8]>) {
    fs::write_file(path, data).await.unwrap();
}
async fn make_dir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).await.unwrap();
}
async fn mode_of(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}
#[track_caller]
fn assert_missing(path: &str) {
    assert_eq!(fs::sync::stat(path).err().and_then(|error| error.code().map(str::to_owned)).as_deref(), Some("ENOENT"), "{path}");
}

/// A temp HOME and a shim bin dir: `id` always reports a non-root user (the scripts then use ~/.orq-agent even if the tests run as root), `curl` and
/// `tailscale` record their argv. With `only`, PATH holds nothing but the shims and links to those tools (to hide curl).
async fn sandbox(only: Option<&[&str]>) -> Sandbox {
    let dir = temp_dir("orq-boot-");
    let sandbox = Sandbox { home: dir.join("home"), bin: dir.join("bin"), result: dir.join("result"), log: dir.join("argv.log"), dir };
    make_dir(&sandbox.home).await;
    make_dir(&sandbox.bin).await;
    let log = &sandbox.log;
    // Retry behavior is exercised without waiting through shell backoffs.
    sandbox.shim("sleep", "exit 0").await;
    sandbox.shim("id", r#"if [ "${1:-}" = -u ]; then echo 1000; else exec /usr/bin/id "$@"; fi"#).await;
    let tailscale = r#"echo "tailscale $*" >>"@LOG@"
for a in "$@"; do case "$a" in --auth-key=file:*) f=${a#--auth-key=file:}; echo "keyfile=$(cat "$f") mode=$(stat -c %a "$f")" >>"@LOG@" ;; esac; done"#;
    sandbox.shim("tailscale", &tailscale.replace("@LOG@", log)).await;
    match only {
        None => sandbox.shim("curl", &format!("echo \"curl $*\" >>\"{log}\"\nexec /usr/bin/curl \"$@\"")).await,
        Some(tools) => {
            for tool in tools {
                let found = sync("sh", &["-c", &format!("command -v {tool}")], Default::default()).stdout_text();
                assert!(!found.trim().is_empty(), "{tool} is available");
                fs::symlink(found.trim(), &format!("{}/{tool}", sandbox.bin)).await.unwrap();
            }
        }
    }
    sandbox
}

#[derive(Default)]
struct RunOptions<'a> {
    only_path: bool,
    env: Vec<(&'a str, String)>,
}

async fn run_script(sandbox: &Sandbox, argv: &[&str], options: RunOptions<'_>) -> (Option<i64>, String) {
    let unprivileged = rt::process::getuid() == 0;
    if unprivileged {
        // BusyBox may resolve its built-in id before PATH's shim. Run without root privileges so no generated bootstrap can write the host's real
        // /var/lib/orq-agent, under any shell. lchown changes the sandbox's tool symlinks, never the system executables they point at.
        fs::lchown(&sandbox.dir, 65534, 65534).await.unwrap();
        for name in fs::readdir_recursive(&sandbox.dir).await.unwrap() {
            fs::lchown(&sandbox.dir.join(&name), 65534, 65534).await.unwrap();
        }
    }
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let mut env = Env::default();
    env.insert("HOME".into(), sandbox.home.clone());
    env.insert("PATH".into(), if options.only_path { sandbox.bin.clone() } else { format!("{}:{path}", sandbox.bin) });
    env.insert("ORQ_TEST_RESULT".into(), sandbox.result.clone());
    env.extend(options.env.into_iter().map(|(name, value)| (name.to_owned(), value)));
    let owner = unprivileged.then_some(65534);
    let stdio = [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into();
    let child = spawn(argv[0], &argv[1..], SpawnOptions { uid: owner, gid: owner, env: Some(env), stdio, ..Default::default() }).unwrap();
    let output: Rc<RefCell<Vec<u8>>> = Rc::default();
    let gather = |stream: Readable| {
        let into = output.clone();
        stream.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
    };
    gather(child.stdout());
    gather(child.stderr());
    let closed = Deferred::<Option<i64>>::new();
    let done = closed.clone();
    child.once_close(move |code, _| {
        done.resolve(code);
    });
    let code = closed.promise().await;
    (code, String::from_utf8_lossy(&output.take()).into_owned())
}

/// Writes `script` to `name` in the sandbox and runs it with `sh`.
async fn run_file(sandbox: &Sandbox, name: &str, script: &str, options: RunOptions<'_>) -> (Option<i64>, String) {
    let file = sandbox.dir.join(name);
    write(&file, script).await;
    run_script(sandbox, &["sh", &file], options).await
}

async fn read_result(sandbox: &Sandbox) -> HashMap<String, String> {
    let text = read(&sandbox.result).await;
    text.trim().split('\n').map(|line| line.split_once('=').unwrap()).map(|(name, value)| (name.to_owned(), value.to_owned())).collect()
}

async fn assert_agent_started(sandbox: &Sandbox, daemon: &FakeDaemon, output: &str) {
    let result = read_result(sandbox).await;
    let data_dir = format!("{}/.orq-agent", sandbox.home);
    assert_eq!(result["cmd"], "run");
    assert_eq!(result["url"], daemon.url);
    assert_eq!(result["box"], BOX_ID);
    assert_eq!(result["file"], format!("{data_dir}/bootstrap-token"));
    assert_eq!(result["token"], TOKEN);
    assert_eq!(result["mode"], "600");
    assert!(!read(&format!("{}.env", sandbox.result)).await.contains(TOKEN), "the token is not in orq-agent's environment");
    assert!(!output.contains(TOKEN), "the token is not in the bootstrap's output");
    assert_eq!(mode_of(&data_dir).await, 0o700);
    assert_eq!(mode_of(&format!("{data_dir}/bin/orq-agent")).await, 0o755);
    assert!(daemon.requests.borrow().iter().all(|(_, authorization)| *authorization == Some(format!("Bearer {TOKEN}"))));
}

/// The `tailscale up` line and the key file it read: a 0600 file, gone afterwards; and no secret in any recorded argv.
async fn assert_tailnet_joined(sandbox: &Sandbox, at_least: usize) {
    let lines = sandbox.argv_lines().await;
    assert!(lines.len() >= at_least && lines.iter().all(|line| !line.contains(TOKEN) && !line.contains(TS_KEY)), "no secret in any recorded argv");
    let up = re!(r"^tailscale up --auth-key=file:\S+ --hostname=orq-box-0123456789ab --timeout=180s$");
    assert!(lines.iter().any(|line| up.test(line)), "{lines:?}");
    assert!(sandbox.argv_log().await.contains(&format!("keyfile={TS_KEY} ")));
    assert_missing(&format!("{}/.orq-agent/ts-authkey", sandbox.home));
}

/// posixScript downloads with the bearer token via curl, joins the tailnet by key file, and execs orq-agent
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn posix_script_downloads_via_curl_and_joins_the_tailnet() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), ..tailnet_input() });
    let (code, output) = run_file(&sandbox, "user-data.sh", &boot.posix_script, Default::default()).await;
    assert_eq!(code, Some(0), "{output}");
    assert_agent_started(&sandbox, &daemon, &output).await;
    assert_eq!(daemon.paths(), ["/api/boxes/agent/linux"]);

    assert_tailnet_joined(&sandbox, 2).await;
    let log = sandbox.argv_log().await;
    assert!(re!(r"^curl -K - ", "m").test(&log));
    assert!(re!(r"^keyfile=\S+ mode=600$", "m").test(&log));
}

/// What the scripts need when PATH hides curl.
fn wget_tools() -> Option<Vec<&'static str>> {
    if !has("wget") {
        eprintln!("skipped: wget is not installed");
        return None;
    }
    let tools = ["sh", "uname", "ls", "ldd", "grep", "mkdir", "chmod", "mv", "rm", "cat", "date", "awk", "wget", "stat", "env"];
    Some(tools.into_iter().filter(|tool| has(tool)).collect())
}

/// posixScript falls back to GNU wget and retries a failing daemon
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn posix_script_falls_back_to_wget_and_retries() {
    let Some(tools) = wget_tools() else { return };
    let daemon = start_fake_daemon().await;
    daemon.fail_first.set(Some(503));
    let sandbox = sandbox(Some(&tools)).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), ..input() });
    let (code, output) = run_file(&sandbox, "user-data.sh", &boot.posix_script, RunOptions { only_path: true, ..Default::default() }).await;
    assert_eq!(code, Some(0), "{output}");
    assert!(output.contains("download failed (HTTP 503); retrying"), "{output}");
    assert_eq!(daemon.requests.borrow().len(), 2);
    assert_agent_started(&sandbox, &daemon, &output).await;
}

/// the wget fallback never follows a redirect with the bearer token
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_wget_fallback_never_follows_a_redirect() {
    let Some(tools) = wget_tools() else { return };
    let daemon = start_fake_daemon().await;
    daemon.redirect_first.set(1);
    let sandbox = sandbox(Some(&tools)).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), ..input() });
    let (code, output) = run_file(&sandbox, "user-data.sh", &boot.posix_script, RunOptions { only_path: true, ..Default::default() }).await;
    // The 302 is answered as a failed attempt and retried; its target is never asked.
    assert_eq!(daemon.paths(), ["/api/boxes/agent/linux", "/api/boxes/agent/linux"]);
    assert_eq!(code, Some(0), "{output}");
    assert!(output.contains("download failed (HTTP 302); retrying"), "{output}");
    assert_agent_started(&sandbox, &daemon, &output).await;
}

/// containerCommand takes its secrets from env, unsets them and stays in the foreground
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn container_command_takes_its_secrets_from_env() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), container: true, ..input() });
    let mut argv = if has("busybox") { vec!["busybox", "sh"] } else { vec!["sh"] };
    argv.extend(boot.container_command[1..].iter().map(String::as_str));
    let env = boot.env.iter().map(|(name, value)| (name.as_str(), value.clone())).collect();
    let (code, output) = run_script(&sandbox, &argv, RunOptions { env, ..Default::default() }).await;
    assert_eq!(code, Some(0), "{output}");
    assert_agent_started(&sandbox, &daemon, &output).await;
    let agent_env = read(&format!("{}.env", sandbox.result)).await;
    assert!(!agent_env.lines().any(|line| line.starts_with("ORQ_BOOTSTRAP_TOKEN=")));
}

/// The token file as `write_files` or a first stage leaves it.
async fn write_token_file(sandbox: &Sandbox) -> String {
    let data_dir = format!("{}/.orq-agent", sandbox.home);
    fs::mkdir(&data_dir, MkdirOptions { recursive: true, mode: 0o700 }).await.unwrap();
    let file = format!("{data_dir}/bootstrap-token");
    fs::write_file_with(&file, TOKEN, WriteFileOptions::new().mode(0o600)).await.unwrap();
    file
}

/// the cloud-init script reads the token file written by write_files
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_cloud_init_script_reads_the_token_file() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), ..input() });
    let data_dir = format!("{}/.orq-agent", sandbox.home);
    make_dir(&data_dir).await;
    fs::write_file_with(&format!("{data_dir}/bootstrap-token"), TOKEN, WriteFileOptions::new().mode(0o600)).await.unwrap();
    let file = sandbox.dir.join("bootstrap.sh");
    write(&file, cloud_init_script(&boot.cloud_init)).await;
    let (code, output) = run_script(&sandbox, &["bash", &file], Default::default()).await;
    assert_eq!(code, Some(0), "{output}");
    assert_agent_started(&sandbox, &daemon, &output).await;
}

/// a refused token stops the bootstrap without printing it
#[rt::test]
async fn a_refused_token_stops_the_bootstrap() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), bootstrap_token: "obt_wrong-token-0123456789".into(), ..input() });
    let (code, output) = run_file(&sandbox, "user-data.sh", &boot.posix_script, Default::default()).await;
    assert_eq!(code, Some(1));
    assert!(output.contains("refused the bootstrap token (HTTP 401)"), "{output}");
    assert!(!output.contains("obt_wrong-token"));
    assert_missing(&sandbox.result);
}

/// stagedPosixScript joins the tailnet, fetches the second stage with the bearer token, and that starts orq-agent
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn staged_posix_script_fetches_the_second_stage() {
    let daemon = start_fake_daemon().await;
    daemon.fail_first.set(Some(502));
    let sandbox = sandbox(None).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), ..tailnet_input() });
    let script = boot.staged_posix_script.unwrap();
    let (code, output) = run_file(&sandbox, "user-data.sh", &script, Default::default()).await;
    assert_eq!(code, Some(0), "{output}");
    assert!(output.contains("download failed (HTTP 502); retrying"), "{output}");
    assert_agent_started(&sandbox, &daemon, &output).await;
    assert_eq!(daemon.paths(), ["/api/boxes/bootstrap/posix", "/api/boxes/bootstrap/posix", "/api/boxes/agent/linux"]);
    assert_tailnet_joined(&sandbox, 3).await;
    // The second stage is kept for a restart, with nothing secret in it.
    let saved = read(&format!("{}/.orq-agent/bootstrap-stage2.sh", sandbox.home)).await;
    assert_eq!(Some(saved), bootstrap_second_stage("posix"));

    // Restart after the first connect spent the token: the saved stage and the installed orq-agent carry on.
    daemon.spent.set(true);
    fs::rm(&sandbox.result, RmOptions::FORCE).await.unwrap();
    let (code, output) = run_file(&sandbox, "user-data.sh", &script, Default::default()).await;
    assert_eq!(code, Some(0), "{output}");
    assert!(output.contains("token already used; running the saved bootstrap"), "{output}");
    assert!(output.contains("token already used; keeping the installed orq-agent"), "{output}");
    assert_eq!(read_result(&sandbox).await["cmd"], "run");
}

/// stagedPosixScript without the saved second stage stops on a refused token
#[rt::test]
async fn staged_posix_script_stops_on_a_refused_token() {
    let daemon = start_fake_daemon().await;
    daemon.spent.set(true);
    let sandbox = sandbox(None).await;
    let boot = build(BootstrapInput { daemon_url: daemon.url.clone(), container: true, ..input() });
    let (code, output) = run_file(&sandbox, "onstart.sh", &boot.staged_posix_script.unwrap(), Default::default()).await;
    assert_eq!(code, Some(1));
    assert!(output.contains("refused the bootstrap token (HTTP 401)"), "{output}");
    assert!(!output.contains(TOKEN));
    assert_eq!(daemon.paths(), ["/api/boxes/bootstrap/container"]);
}

/// the container second stage runs from the first stage's environment and refuses to run without it
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_container_second_stage_needs_the_first_stages_environment() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let script = bootstrap_second_stage("container").unwrap();
    let env = vec![("ORQ_DAEMON_URL", daemon.url.clone())];
    let (code, output) = run_file(&sandbox, "stage2.sh", &script, RunOptions { env: env.clone(), ..Default::default() }).await;
    assert_eq!(code, Some(1));
    assert!(output.contains("must be set"), "{output}");

    let token_file = write_token_file(&sandbox).await;
    let env = [env, vec![("ORQ_BOX_ID", BOX_ID.to_owned()), ("ORQ_BOOTSTRAP_TOKEN_FILE", token_file)]].concat();
    let (code, output) = run_file(&sandbox, "stage2.sh", &script, RunOptions { env, ..Default::default() }).await;
    assert_eq!(code, Some(0), "{output}");
    assert_agent_started(&sandbox, &daemon, &output).await;
}

/// the pairing script installs orq-agent for the user and runs install-service with the token in a 0600 file
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn the_pairing_script_installs_orq_agent_for_the_user() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    // sudo would try to link into /usr/local/bin: here it is refused (and recorded), like a user without sudo.
    sandbox.shim("sudo", &format!("echo \"sudo $*\" >>\"{}\"\nexit 1", sandbox.log)).await;
    let input = pairing_input(ByoMachineKind::Linux, "Build server $(touch \"$HOME/pairing-injected\")");
    let script = byo_pairing_script(&ByoPairingScriptInput { daemon_url: daemon.url.clone(), ..input }).unwrap();
    let (code, output) = run_file(&sandbox, "pair.sh", &script, Default::default()).await;
    assert_eq!(code, Some(0), "{output}");
    let result = read_result(&sandbox).await;
    assert_eq!(result["cmd"], "install-service");
    assert_missing(&format!("{}/pairing-injected", sandbox.home));
    assert_eq!(result["url"], daemon.url);
    assert_eq!(result["box"], BOX_ID);
    assert_eq!(result["token"], TOKEN);
    assert_eq!(result["mode"], "600");
    assert_eq!(result["file"], format!("{}/.orq-agent/bootstrap-token", sandbox.home));
    assert!(!output.contains(TOKEN), "the token is not in the output");
    assert!(!read(&format!("{}.env", sandbox.result)).await.contains(TOKEN), "nor in orq-agent's environment");
    // A user without root: ~/.local/bin, the real file (the service runs it, and updates replace it).
    assert_eq!(mode_of(&format!("{}/.local/bin/orq-agent", sandbox.home)).await, 0o755);
    assert_missing(&format!("{}/.orq-agent/bin/orq-agent", sandbox.home));
}

/// a pairing script made for macOS refuses to run on Linux and leaves no token behind
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn a_macos_pairing_script_refuses_to_run_on_linux() {
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let input = ByoPairingScriptInput { daemon_url: daemon.url.clone(), ..pairing_input(ByoMachineKind::Macos, "Mac") };
    let (code, output) = run_file(&sandbox, "pair.sh", &byo_pairing_script(&input).unwrap(), Default::default()).await;
    assert_ne!(code, Some(0));
    assert!(output.contains("for a macOS machine, but this one runs linux"), "{output}");
    assert!(daemon.requests.borrow().is_empty(), "nothing was downloaded");
    assert_missing(&format!("{}/.orq-agent/bootstrap-token", sandbox.home));
}

/// the pairing script refuses bad input and puts the macOS agent under Application Support
#[test]
fn the_pairing_script_refuses_bad_input() {
    let ok = || pairing_input(ByoMachineKind::Macos, "Mac");
    refused(byo_pairing_script(&ByoPairingScriptInput { daemon_url: "http://orq.example.com".into(), ..ok() }), "https");
    refused(byo_pairing_script(&ByoPairingScriptInput { bootstrap_token: "short".into(), ..ok() }), "token");
    refused(byo_pairing_script(&ByoPairingScriptInput { box_id: "x;rm".into(), ..ok() }), "box id");
    let script = byo_pairing_script(&pairing_input(ByoMachineKind::Macos, "Mac 'mini' $(reboot)")).unwrap();
    assert!(script.contains(r#"T="$HOME/Library/Application Support/Orquester/orq-agent""#));
}

/// the Windows pairing script is one ASCII PowerShell statement whose only secret is written to the token file
#[test]
fn the_windows_pairing_script_is_one_ascii_statement() {
    for unattended in [false, true] {
        let input = ByoPairingScriptInput {
            daemon_url: "https://orq.example.com/base/".into(),
            unattended,
            ..pairing_input(ByoMachineKind::Windows, "Mini PC 'x' $(Stop-Computer) ünïcode")
        };
        let script = byo_pairing_script(&input).unwrap();
        // `-Command -` runs its input statement by statement: the whole script is one block, closed by a blank line.
        assert!(script.starts_with("& {\n") && script.ends_with("\n}\n\n"));
        // The console code page is not UTF-8: nothing but ASCII may reach it.
        assert!(re!(r"^[\x09\x0a\x20-\x7e]*$").test(&script));
        assert_eq!(script.matches(TOKEN).count(), 1, "the token appears once");
        assert!(script.contains(&format!("[IO.File]::WriteAllText($TokenFile, '{TOKEN}')")));
        assert!(script.contains("$DaemonUrl = 'https://orq.example.com/base'"));
        assert!(script.contains("\"$DaemonUrl/api/boxes/agent/win32-x64\""));
        assert!(!script.contains("$(Stop-Computer)"), "the machine's name cannot inject PowerShell");
        assert!(script.contains(&format!("$Unattended = ${unattended}")));
        // Winlogon is read value by value: the stored password never enters the script's memory.
        assert!(!re!(r"DefaultPassword", "i").test(&re!(r"# .*$", "gm").replace(&script, "")));
    }
    refused(byo_pairing_script(&ByoPairingScriptInput { bootstrap_token: "short".into(), ..pairing_input(ByoMachineKind::Windows, "PC") }), "token");
    let url = "https://orq.example.com/api/boxes/pair/AbCdEfGhIjKlMnOpQrStUvWx";
    let command = format!(
        "powershell -NoProfile -ExecutionPolicy Bypass -Command \"[Net.ServicePointManager]::SecurityProtocol = 'Tls12'; irm '{url}' | iex\""
    );
    assert_eq!(byo_windows_pairing_command(url).unwrap(), command);
    refused(byo_windows_pairing_command("https://orq.example.com/x';Stop-Computer;'"), "characters");
}

// Pairing over SSH: probes, fixes and OOM protection

/// Root on a sandboxed machine: `sudo` runs only the commands the fixes use, with `/etc` and `/proc` paths moved under `<dir>/root`, and refuses
/// everything when `allow` is false. `systemctl` and `loginctl` answer as Ubuntu 24.04 with systemd 255 would (user manager pid 4444 at 100,
/// tailscaled pid 4242, sshd socket-activated). Every call is logged.
async fn machine_shims(sandbox: &Sandbox, allow: bool) -> String {
    let root = sandbox.dir.join("root");
    let fill = |body: &str| body.replace("@LOG@", &sandbox.log).replace("@ROOT@", &root).replace("@ALLOW@", if allow { "" } else { "exit 1" });
    let sudo = r#"echo "sudo $*" >>"@LOG@"
@ALLOW@
[ "$1" = -n ] && shift
r() { case "$1" in /etc/* | /proc/*) printf '%s%s' "@ROOT@" "$1" ;; *) printf '%s' "$1" ;; esac; }
cmd=$1; shift
case "$cmd" in
  true) exit 0 ;;
  mkdir) [ "$1" = -p ] && shift; exec mkdir -p "$(r "$1")" ;;
  tee) t=$(r "$1"); mkdir -p "$(dirname "$t")"; exec tee "$t" ;;
  rm) [ "$1" = -f ] && shift; exec rm -f "$(r "$1")" ;;
  rmdir) exec rmdir "$(r "$1")" ;;
  chmod) exec chmod "$1" "$(r "$2")" ;;
  test) exec test "$1" "$(r "$2")" ;;
  systemctl | loginctl) exec "$cmd" "$@" ;;
  usermod | gpasswd | ln) exit 0 ;;
  *) echo "unexpected sudo $cmd" >>"@LOG@"; exit 1 ;;
esac"#;
    let systemctl = r#"echo "systemctl $*" >>"@LOG@"
case "$*" in
  --version) echo "systemd 255 (255.4-1ubuntu8.18)" ;;
  "show -p LoadState --value tailscaled.service" | "show -p LoadState --value ssh.service") echo loaded ;;
  "show -p LoadState --value "*) echo not-found ;;
  "show -p MainPID --value tailscaled.service") echo 4242 ;;
  "show -p MainPID --value user@1000.service") echo 4444 ;;
  "show -p MainPID --value "*) echo 0 ;;
  "show -p OOMScoreAdjust --value user@1000.service") echo 100 ;;
  "show -p OOMScoreAdjust --value "*) echo 0 ;;
  "is-active -q ssh.socket") exit 0 ;;
  "is-active "*) exit 3 ;;
esac
exit 0"#;
    let loginctl = r#"echo "loginctl $*" >>"@LOG@"
case "$1" in show-user) echo no ;; esac
exit 0"#;
    for (name, body) in [("sudo", sudo), ("systemctl", systemctl), ("loginctl", loginctl)] {
        sandbox.shim(name, &fill(body)).await;
    }
    make_dir(&sandbox.dir.join("run/systemd")).await;
    root
}

/// The scripts read systemd's own marker, which no shim can stand in for.
fn has_systemd() -> bool {
    let found = std::path::Path::new("/run/systemd/system").is_dir();
    if !found {
        eprintln!("skipped: needs systemd's /run/systemd/system");
    }
    found
}
fn oom_dropin() -> String {
    format!("{}\n", OOM_DROPIN_LINES.join("\n"))
}
async fn pair_unattended(sandbox: &Sandbox, daemon: &FakeDaemon) -> (Option<i64>, String) {
    let input = ByoPairingScriptInput { daemon_url: daemon.url.clone(), unattended: true, ..pairing_input(ByoMachineKind::Linux, "jasper") };
    let env = vec![("XDG_RUNTIME_DIR", sandbox.dir.join("run"))];
    run_file(sandbox, "pair.sh", &byo_pairing_script(&input).unwrap(), RunOptions { env, ..Default::default() }).await
}

/// unattended pairing with passwordless sudo turns on linger and protects tailscaled, the user manager and orq-agent from the OOM killer
#[rt::test]
async fn unattended_pairing_with_sudo_protects_the_machine() {
    if !has_systemd() {
        return;
    }
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let root = machine_shims(&sandbox, true).await;
    // Left by an earlier pairing under a narrow umask.
    let left = format!("{root}/etc/systemd/user.conf.d");
    make_dir(&left).await;
    write(&format!("{left}/orquester-oom.conf"), "").await;
    fs::chmod(&format!("{left}/orquester-oom.conf"), 0o600).await.unwrap();
    fs::chmod(&left, 0o700).await.unwrap();
    let (code, output) = pair_unattended(&sandbox, &daemon).await;
    assert_eq!(code, Some(0), "{output}");
    assert_eq!(read_result(&sandbox).await["cmd"], "install-service");
    assert!(!output.contains(TOKEN), "the token is not in the output");

    let facts = parse_probe_lines(&output);
    let fact = |name: &str| facts.get(name).map(String::as_str);
    assert_eq!(fact("sudo"), Some("yes"));
    assert!(matches!(fact("linger"), Some("on" | "enabled")), "{output}");
    assert_eq!(fact("oom.tailscaled"), Some("applied"));
    assert_eq!(fact("oom.sshd"), Some("ok"), "socket-activated sshd is respawned by systemd");
    assert_eq!(fact("oom.orq-agent"), Some("applied"));
    let log = sandbox.argv_log().await;
    if fact("linger") == Some("enabled") {
        assert!(re!(r"^sudo -n loginctl enable-linger \S+$", "m").test(&log));
    }

    // tailscaled and the user manager: a system drop-in, applied to the running process (no restart).
    for unit in ["tailscaled", "user@1000"] {
        assert_eq!(read(&format!("{root}/etc/systemd/system/{unit}.service.d/orquester-oom.conf")).await, oom_dropin());
    }
    for pid in [4242, 4444] {
        assert_eq!(read(&format!("{root}/proc/{pid}/oom_score_adj")).await.trim(), "-900");
    }
    assert!(!re!(r"systemctl (--user )?restart (tailscaled|ssh|user@)").test(&log), "nothing the session runs through is restarted");
    // Other user services keep the unprivileged manager's default (its stock 100 + 100), set before the manager is lowered.
    let user_conf = read(&format!("{root}/etc/systemd/user.conf.d/orquester-oom.conf")).await;
    assert!(re!(r"^\[Manager\]\nDefaultOOMScoreAdjust=200$", "m").test(&user_conf), "{user_conf}");
    // `indexOf` is -1 for what was never logged.
    assert!(log.find("user.conf.d/orquester-oom.conf") < log.find("/proc/4444/oom_score_adj"));
    // Readable without root, though the script runs under umask 077 and this sudo keeps it.
    for dir in ["user.conf.d", "system/tailscaled.service.d", "system/user@1000.service.d"] {
        assert_eq!(mode_of(&format!("{root}/etc/systemd/{dir}")).await, 0o755, "{dir}");
        assert_eq!(mode_of(&format!("{root}/etc/systemd/{dir}/orquester-oom.conf")).await, 0o644, "{dir}");
    }
    // orq-agent's own user unit drop-in, in place before install-service restarts the unit.
    let own = read(&format!("{}/.config/systemd/user/orq-agent.service.d/orquester-oom.conf", sandbox.home)).await;
    assert_eq!(own, oom_dropin());

    if has("systemd-analyze") {
        let units = sandbox.dir.join("units");
        sandbox.dir.write("units/orq-check.service", "[Unit]\nDescription=check\n[Service]\nExecStart=/bin/true\n");
        sandbox.dir.write("units/orq-check.service.d/orquester-oom.conf", oom_dropin());
        let mut env = rt::env::all();
        env.insert("SYSTEMD_UNIT_PATH".into(), format!("{units}:"));
        let options = SpawnSyncOptions { env: Some(env), ..Default::default() };
        let verify = sync("systemd-analyze", &["verify", &format!("{units}/orq-check.service")], options);
        assert_eq!(verify.status, Some(0), "{}", verify.stderr_text());
        assert!(!verify.stderr_text().contains("orquester-oom.conf"), "{}", verify.stderr_text());
    }
}

/// unattended pairing without passwordless sudo changes nothing outside the user's files and reports each gap
#[rt::test]
async fn unattended_pairing_without_sudo_reports_each_gap() {
    if !has_systemd() {
        return;
    }
    let daemon = start_fake_daemon().await;
    let sandbox = sandbox(None).await;
    let root = machine_shims(&sandbox, false).await;
    let (code, output) = pair_unattended(&sandbox, &daemon).await;
    assert_eq!(code, Some(0), "{output}");
    let facts = parse_probe_lines(&output);
    for (name, value) in [("sudo", "no"), ("oom.tailscaled", "missing"), ("oom.orq-agent", "missing")] {
        assert_eq!(facts.get(name).map(String::as_str), Some(value), "{name}");
    }
    assert_missing(&root);
    // Without the manager lowered first, the unit's own drop-in would not take effect: none is written.
    assert_missing(&format!("{}/.config/systemd/user/orq-agent.service.d", sandbox.home));
    let log = sandbox.argv_log().await;
    assert!(!log.split('\n').any(|line| line.starts_with("sudo ") && !line.starts_with("sudo -n ")), "sudo never prompts");
}

/// removing a machine deletes the drop-ins pairing wrote and gives the running services their scores back
#[rt::test]
async fn removing_a_machine_deletes_the_dropins() {
    let sandbox = sandbox(None).await;
    let root = machine_shims(&sandbox, true).await;
    let system = "etc/systemd/system/tailscaled.service.d";
    for dir in [system, "etc/systemd/system/user@1000.service.d", "etc/systemd/user.conf.d", "proc/4242", "proc/4444"] {
        make_dir(&format!("{root}/{dir}")).await;
    }
    write(&format!("{root}/{system}/orquester-oom.conf"), oom_dropin()).await;
    // Someone else's drop-in beside ours stays.
    write(&format!("{root}/{system}/override.conf"), "[Service]\nNice=1\n").await;
    write(&format!("{root}/etc/systemd/system/user@1000.service.d/orquester-oom.conf"), oom_dropin()).await;
    write(&format!("{root}/etc/systemd/user.conf.d/orquester-oom.conf"), "[Manager]\nDefaultOOMScoreAdjust=200\n").await;
    let user_dropins = format!("{}/.config/systemd/user/orq-agent.service.d", sandbox.home);
    make_dir(&user_dropins).await;
    write(&format!("{user_dropins}/orquester-oom.conf"), oom_dropin()).await;

    let (code, output) = run_script(&sandbox, &["sh", "-c", &byo_unpair_cleanup_script()], Default::default()).await;
    assert_eq!(code, Some(0), "{output}");
    assert_missing(&format!("{root}/{system}/orquester-oom.conf"));
    assert!(fs::stat(&format!("{root}/{system}/override.conf")).await.unwrap().is_file());
    assert_missing(&format!("{root}/etc/systemd/system/user@1000.service.d"));
    assert_missing(&format!("{root}/etc/systemd/user.conf.d"));
    assert_missing(&user_dropins);
    assert_eq!(read(&format!("{root}/proc/4444/oom_score_adj")).await.trim(), "100");
    assert_eq!(read(&format!("{root}/proc/4242/oom_score_adj")).await.trim(), "0");
}

/// a rented Linux VM protects tailscaled and orq-agent before install-service; containers have no service manager to protect with
#[test]
fn a_rented_vm_protects_its_services_before_install_service() {
    let vm = build(tailnet_input());
    for script in [&vm.posix_script, &cloud_init_script(&vm.cloud_init), &bootstrap_second_stage("posix").unwrap()] {
        let protect = script.find("oom_dropin /etc/systemd/system/orq-agent.service.d").unwrap();
        assert!(protect > 0 && protect < script.find("exec \"$B\" install-service").unwrap());
        assert!(script.contains("oom_service tailscaled.service"));
    }
    assert!(!vm.container_command[2].contains("oom_"));
    assert!(!bootstrap_second_stage("container").unwrap().contains("oom_"));
}
