use super::*;
use indexmap::IndexMap;
use rt::fs;
use rt::http::create_server;
use rt::process::{SpawnOptions, SpawnSyncOptions, SpawnSyncReturns, Stdio, spawn, spawn_sync};
use rt::url::Url;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

fn yaml(text: &str) -> Value {
    yaml_js::parse(text, &yaml_js::Options::default()).unwrap().to_json()
}
fn parsed_with(options: &BlacksmithWorkflowOptions) -> Value {
    yaml(&blacksmith_workflow_template(options).unwrap())
}
fn parsed() -> Value {
    parsed_with(&BlacksmithWorkflowOptions::default())
}
fn parsed_cache_workflow() -> Value {
    yaml(&blacksmith_device_cache_workflow_template())
}

/// A job's steps.
fn steps(job: &Value) -> &[Value] {
    job["steps"].as_array().unwrap()
}
fn box_steps(workflow: &Value) -> &[Value] {
    steps(&workflow["jobs"]["box"])
}
/// A step's string at `key`, "" without one.
fn field<'a>(step: &'a Value, key: &str) -> &'a str {
    step[key].as_str().unwrap_or("")
}
fn env<'a>(step: &'a Value, name: &str) -> Option<&'a str> {
    step["env"][name].as_str()
}
fn with<'a>(step: &'a Value, name: &str) -> &'a str {
    step["with"][name].as_str().unwrap_or("")
}
fn keys(object: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = object.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}
fn position(steps: &[Value], found: impl Fn(&Value) -> bool) -> usize {
    steps.iter().position(found).unwrap()
}

/// The steps a run executes for these inputs, evaluating the template's `if:` conditions (the subset of GitHub's expression syntax
/// the templates use; cache outputs come from `outputs`).
fn steps_for(steps: &[Value], inputs: &[(&str, &str)], outputs: &[(&str, &str)]) -> Vec<Value> {
    let get = |list: &[(&str, &str)], name: &str| list.iter().find(|(key, _)| *key == name).map_or(String::new(), |(_, value)| (*value).to_owned());
    let evaluate = |condition: &str| {
        condition.split(" && ").all(|clause| {
            let found = rt::re!(r"^([a-z.\-_]+) (==|!=) '([^']*)'$").exec(clause.trim());
            let found = found.unwrap_or_else(|| panic!("unsupported condition: {clause}"));
            let path = found.str(1);
            let actual = path.strip_prefix("inputs.").map_or_else(|| get(outputs, path), |name| get(inputs, name));
            (actual == found.str(3)) == (found.str(2) == "==")
        })
    };
    steps.iter().filter(|step| step["if"].as_str().is_none_or(evaluate)).cloned().collect()
}

/// the workflow: dispatch inputs, OIDC permission, runner choice, lifetime, steps
#[test]
fn the_workflow() {
    let workflow = parsed();
    assert_eq!(workflow["run-name"], "orq-${{ inputs.box_id }}");
    let inputs = &workflow["on"]["workflow_dispatch"]["inputs"];
    for input in ["box_id", "lifetime_minutes", "daemon_url", "runner", "os", "prepare"] {
        assert!(inputs[input].is_object(), "{input}");
    }
    let runners = inputs["runner"]["options"].as_array().unwrap();
    assert!(runners.contains(&json!("blacksmith-6vcpu-macos-26")));
    assert!(runners.contains(&json!("blacksmith-12vcpu-macos-15")));
    // Dispatches from builds that send no os/prepare (and old runs) stay plain macOS boxes.
    let os = &inputs["os"];
    assert_eq!(json!([os["required"], os["type"], os["default"], os["options"]]), json!([false, "choice", "macos", ["macos", "linux"]]));
    assert_eq!(json!([inputs["prepare"]["default"], inputs["prepare"]["options"]]), json!(["none", ["none", "devices"]]));
    assert_eq!(workflow["permissions"], json!({ "id-token": "write", "contents": "read" }));
    assert_eq!(workflow["jobs"]["box"]["runs-on"], "${{ inputs.runner }}");
    assert_eq!(workflow["jobs"]["box"]["timeout-minutes"], "${{ fromJSON(inputs.lifetime_minutes) }}");
    let steps = box_steps(&workflow);
    let platform = steps.iter().find_map(|step| env(step, "AGENT_PLATFORM"));
    assert_eq!(platform, Some("${{ inputs.os == 'linux' && 'linux-x64' || 'darwin-arm64' }}"));
    let agent = steps.iter().find(|step| env(step, "ORQ_GITHUB_OIDC") == Some("1")).unwrap();
    assert_eq!(env(agent, "ORQ_DAEMON_URL"), Some("${{ inputs.daemon_url }}"));
    assert_eq!(env(agent, "ORQ_BOX_ID"), Some("${{ inputs.box_id }}"));
    // Inputs reach shell only through env, never interpolated into a script.
    for step in steps {
        assert!(!field(step, "run").contains("${{"), "{} interpolates an expression into shell", step["name"]);
    }
}

/// the optional Tailscale step uses workload identity, the box tag and hostname
#[test]
fn the_optional_tailscale_step() {
    let options = |client: &str, audience: &str| BlacksmithWorkflowOptions {
        tailscale: Some(BlacksmithTailscale { oauth_client_id: client.into(), audience: audience.into() }),
        ..Default::default()
    };
    let workflow = parsed_with(&options("kAbc123CNTRL", "api.tailscale.com/kAbc123CNTRL"));
    let steps = box_steps(&workflow);
    let at = position(steps, |step| field(step, "uses").starts_with("tailscale/github-action@"));
    let expected = json!({
        "oauth-client-id": "kAbc123CNTRL",
        "audience": "api.tailscale.com/kAbc123CNTRL",
        "tags": "tag:orq-box",
        "hostname": "orq-${{ inputs.box_id }}",
    });
    assert_eq!(steps[at]["with"], expected);
    let url = "ACTIONS_ID_TOKEN_REQUEST_URL";
    assert!(at < position(steps, |step| env(step, url).is_some() || field(step, "run").contains(url)), "joins before the authenticated download");
    let error = blacksmith_workflow_template(&options("x\ny", "a")).unwrap_err();
    assert!(error.message().contains("Invalid"), "{error}");
}

/// Linux device hosts restore their SDK and tools before the agent, without saving on cancellation
#[test]
fn linux_device_hosts_restore_before_the_agent() {
    let workflow = parsed();
    let all = box_steps(&workflow);
    let plain = steps_for(all, &[("os", "linux"), ("prepare", "none")], &[]);
    assert!(!plain.iter().any(|step| field(step, "uses").starts_with("actions/cache")));
    let devices = steps_for(all, &[("os", "linux"), ("prepare", "devices")], &[]);
    let at = position(&devices, |step| with(step, "path").contains("/var/lib/orquester/devices/android-sdk"));
    let android = &devices[at];
    assert_eq!(android["uses"], "actions/cache/restore@v4");
    assert_eq!(android["continue-on-error"], true, "a cache failure does not prevent the agent starting");
    let paths: Vec<&str> = with(android, "path").trim().split('\n').collect();
    assert_eq!(paths, ["/var/lib/orquester/devices/android-sdk", "/var/lib/orquester/devices/avd"]);
    let tools = devices.iter().find(|step| with(step, "path").trim() == "/var/lib/orquester/devices/tools").unwrap();
    assert_eq!(tools["uses"], "actions/cache/restore@v4");
    assert!(at < position(&devices, |step| env(step, "ORQ_GITHUB_OIDC") == Some("1")));
    assert!(!all.iter().any(|step| field(step, "uses").starts_with("actions/cache/save")));
}

/// macOS device hosts restore the iOS runner only for a known Xcode build
#[test]
fn macos_device_hosts_restore_the_runner_for_a_known_xcode() {
    let workflow = parsed();
    let runner = |outputs: &[(&str, &str)]| {
        let steps = steps_for(box_steps(&workflow), &[("os", "macos"), ("prepare", "devices")], outputs);
        steps.into_iter().find(|step| with(step, "path").trim() == "~/.agent-device/apple-runner")
    };
    let restored = runner(&[("steps.xcode.outputs.build", "17E202")]).unwrap();
    assert_eq!(restored["uses"], "actions/cache/restore@v4");
    assert!(rt::re!(r"\$\{\{ steps\.[a-z-]+\.outputs\.build \}\}").test(with(&restored, "key")));
    assert_eq!(runner(&[]), None);
}

/// the device-cache workflow saves the same SDK, tools and iOS runner keys and paths that box runs restore
#[test]
fn the_device_cache_workflow_saves_what_box_runs_restore() {
    let workflow = parsed_cache_workflow();
    assert_eq!(workflow["run-name"], "orq-cache-${{ inputs.os }}-${{ inputs.request_id }}");
    assert_eq!(keys(&workflow["on"]["workflow_dispatch"]["inputs"]), ["os", "request_id", "runner"]);
    assert_eq!(workflow["permissions"], json!({ "contents": "read" }));
    assert_eq!(workflow["jobs"]["linux"]["if"], "inputs.os == 'linux'");
    assert_eq!(workflow["jobs"]["macos"]["if"], "inputs.os == 'macos'");
    let parsed = parsed();
    let restores = box_steps(&parsed);
    let xcode = ("steps.xcode.outputs.build", "17E202");
    for (os, job) in workflow["jobs"].as_object().unwrap() {
        for step in steps(job) {
            assert!(!field(step, "run").contains("${{"), "inputs are passed through env");
        }
        let miss = steps_for(steps(job), &[("os", os)], &[xcode]);
        let saved_caches: Vec<&Value> = miss.iter().filter(|step| step["uses"] == "actions/cache/save@v4").collect();
        let paths: BTreeSet<&str> = saved_caches.iter().map(|step| with(step, "path").trim()).collect();
        let expected = if os == "linux" {
            ["/var/lib/orquester/devices/tools", "/var/lib/orquester/devices/android-sdk\n/var/lib/orquester/devices/avd"]
        } else {
            ["/var/lib/orquester/devices/tools", "~/.agent-device/apple-runner"]
        };
        assert_eq!(paths, BTreeSet::from(expected));
        for saved in saved_caches {
            let restored = restores.iter().find(|step| step["with"]["path"] == saved["with"]["path"]);
            let mut restore_key = with(restored.expect("every saved cache can be restored by a box"), "key").to_owned();
            if let Some(choice) = rt::re!(r"^\$\{\{ inputs\.os == 'linux' && '([^']+)' \|\| '([^']+)' \}\}$").exec(&restore_key.clone()) {
                restore_key = choice.str(if os == "linux" { 1 } else { 2 }).to_owned();
            }
            assert_eq!(with(saved, "key"), restore_key);
        }
        let hits = [("steps.android.outputs.cache-hit", "true"), ("steps.tools.outputs.cache-hit", "true"), ("steps.runner.outputs.cache-hit", "true"), xcode];
        let hit = steps_for(steps(job), &[("os", os)], &hits);
        assert!(!hit.iter().any(|step| step["uses"] == "actions/cache/save@v4"), "cache hits do no save work");
        let installs = |step: &Value| rt::re!(r"sdkmanager|npm ci|simctl create").test(field(step, "run"));
        assert!(!hit.iter().any(installs), "cache hits do no install/build work");
        let tools = steps(job).iter().find(|step| step["id"] == "tools").unwrap();
        assert_eq!(tools["with"].get("lookup-only"), None);
    }
    let android = steps(&workflow["jobs"]["linux"]).iter().find(|step| step["id"] == "android").unwrap();
    assert_eq!(android["with"]["lookup-only"], true);
}

fn bash(args: &[&str], options: SpawnSyncOptions) -> SpawnSyncReturns {
    spawn_sync("bash", args, options).unwrap()
}
fn path() -> String {
    rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())
}

/// the step scripts pass bash -n
#[rt::test]
async fn the_step_scripts_pass_bash_n() {
    let (workflow, cache) = (parsed(), parsed_cache_workflow());
    let mut all: Vec<&Value> = box_steps(&workflow).iter().collect();
    all.extend(cache["jobs"].as_object().unwrap().values().flat_map(steps));
    let scripts: BTreeSet<&str> = all.into_iter().map(|step| field(step, "run")).filter(|run| !run.is_empty()).collect();
    assert!(!scripts.is_empty());
    for script in scripts {
        let syntax = bash(&["-n"], SpawnSyncOptions { input: Some(script.as_bytes().to_vec()), ..Default::default() });
        assert_eq!(syntax.status, Some(0), "{}", syntax.stderr_text());
    }
}

/// The exit status of the script with only `good` as its environment, `changes` over it.
fn status_with(script: &str, good: &[(&str, &str)], changes: &[(&str, &str)]) -> Option<i64> {
    let mut env = IndexMap::from([("PATH".to_owned(), path())]);
    env.extend(good.iter().chain(changes).map(|(key, value)| ((*key).to_owned(), (*value).to_owned())));
    bash(&["-c", script], SpawnSyncOptions { env: Some(env), ..Default::default() }).status
}

/// the input check rejects values that could break out of the run
#[rt::test]
async fn the_input_check() {
    let workflow = parsed();
    let script = field(box_steps(&workflow).iter().find(|step| env(step, "LIFETIME").is_some()).unwrap(), "run");
    let good = [
        ("BOX_ID", "box-0123456789ab"),
        ("DAEMON_URL", "https://orq.example.com:8443/t4"),
        ("LIFETIME", "120"),
        ("RUNNER", "blacksmith-6vcpu-macos-26"),
        ("OS", "macos"),
        ("PREPARE", "none"),
    ];
    let check = |changes: &[(&str, &str)]| status_with(script, &good, changes);
    let linux = ("RUNNER", "blacksmith-8vcpu-ubuntu-2404");
    assert_eq!(check(&[]), Some(0));
    assert_eq!(check(&[linux, ("OS", "linux"), ("PREPARE", "devices")]), Some(0));
    assert_eq!(check(&[linux]), Some(1), "a Linux runner for a macOS box");
    assert_eq!(check(&[("OS", "linux")]), Some(1), "a macOS runner for a Linux box");
    for bad in [
        ("OS", "windows"),
        ("PREPARE", "everything"),
        ("BOX_ID", "x; curl evil"),
        // A second line would be a curl option.
        ("BOX_ID", "box-0123456789ab\nurl = \"https://evil.example.com"),
        ("DAEMON_URL", "http://orq.example.com"),
        ("DAEMON_URL", "https://orq.example.com/$(id)"),
        ("DAEMON_URL", "https://orq.example.com:8443/t4\nx"),
        ("LIFETIME", "7201"),
        ("LIFETIME", "0"),
        ("LIFETIME", "1e3"),
    ] {
        assert_eq!(check(&[bad]), Some(1), "{bad:?}");
    }

    let cache = parsed_cache_workflow();
    let script = field(steps(&cache["jobs"]["linux"]).iter().find(|step| env(step, "REQUEST_ID").is_some()).unwrap(), "run");
    let good = [("REQUEST_ID", "6f1c1d1e-4a1b-4c7d-9e2f-0a1b2c3d4e5f"), ("OS", "linux"), linux];
    let cache_check = |changes: &[(&str, &str)]| status_with(script, &good, changes);
    assert_eq!(cache_check(&[]), Some(0));
    assert_eq!(cache_check(&[("REQUEST_ID", "x; id")]), Some(1));
    assert_eq!(cache_check(&[("REQUEST_ID", "6f1c1d1e-4a1b-4c7d-9e2f-0a1b2c3d4e5f\nx")]), Some(1));
    assert_eq!(cache_check(&[("OS", "macos")]), Some(1));
}

struct Seen {
    url: String,
    authorization: Option<String>,
    box_id: Option<String>,
}

async fn the_download_step(platform: &'static str) {
    let dir = rt::testing::temp_dir("orq-wf-");
    let seen: Rc<RefCell<Vec<Seen>>> = Rc::default();
    let log = seen.clone();
    let server = create_server(move |request, response| {
        let (url, authorization) = (request.url(), request.header("authorization"));
        log.borrow_mut().push(Seen { url: url.clone(), authorization: authorization.clone(), box_id: request.header("x-orq-box-id") });
        if url.starts_with("/oidc?") {
            if authorization.as_deref() != Some("Bearer request-token-SECRET") {
                response.write_head(401, ()).unwrap().end();
                return;
            }
            let answer = json!({ "count": 1, "value": "aaa.bbb.ccc" }).to_string();
            response.write_head(200, [("content-type", "application/json")]).unwrap().end_with(answer);
            return;
        }
        if url == format!("/base/api/boxes/agent/{platform}") && authorization.as_deref() == Some("GitHubOIDC aaa.bbb.ccc") {
            response.write_head(200, ()).unwrap().end_with("#!/bin/sh\n[ \"$1\" = --version ] && echo 0.0.0-test\n");
            return;
        }
        response.write_head(403, ()).unwrap().end();
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    let origin = format!("http://127.0.0.1:{}", server.port());
    let (home, runner_temp) = (dir.join("home"), dir.join("tmp"));
    fs::mkdir(&home, Default::default()).await.unwrap();
    fs::mkdir(&runner_temp, Default::default()).await.unwrap();

    let workflow = parsed();
    let script = field(box_steps(&workflow).iter().find(|step| env(step, "AGENT_PLATFORM").is_some()).unwrap(), "run");
    let env = [
        ("PATH", path()),
        ("HOME", home.clone()),
        ("RUNNER_TEMP", runner_temp),
        ("ACTIONS_ID_TOKEN_REQUEST_URL", format!("{origin}/oidc?api-version=2.0")),
        ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "request-token-SECRET".into()),
        ("BOX_ID", "box-0123456789ab".into()),
        ("DAEMON_URL", format!("{origin}/base/")),
        ("AGENT_PLATFORM", platform.into()),
    ];
    let env = IndexMap::from(env.map(|(key, value)| (key.to_owned(), value)));
    let stdio = [Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into();
    let child = spawn("bash", &["-eo", "pipefail", "-c", script], SpawnOptions { env: Some(env), stdio, ..Default::default() }).unwrap();
    let closed = child.close_event();
    let output = rt::promise::all([child.stdout(), child.stderr()].map(|stream| async move { stream.collect_text().await })).await.unwrap().concat();
    assert_eq!(closed.await.unwrap().code, Some(0), "{output}");
    assert!(!output.contains("SECRET") && !output.contains("aaa.bbb.ccc"), "no token in the step log");

    {
        let seen = seen.borrow();
        let oidc = Url::parse(&format!("{origin}{}", seen[0].url)).unwrap();
        let audience = oidc.search_params().get("audience").map(|audience| audience.to_string());
        assert_eq!(audience, Some(origin.clone()), "audience = the daemon origin, without the base path");
        assert_eq!(seen[1].url, format!("/base/api/boxes/agent/{platform}"));
        assert_eq!(seen[1].authorization.as_deref(), Some("GitHubOIDC aaa.bbb.ccc"));
        assert_eq!(seen[1].box_id.as_deref(), Some("box-0123456789ab"));
    }
    let agent = fs::read_file_to_string(&format!("{home}/.orq-agent/bin/orq-agent")).await.unwrap();
    assert!(agent.contains("0.0.0-test"));
    server.close().await.unwrap();
}

/// the download step (darwin-arm64) gets an OIDC token for the daemon origin and sends it as GitHubOIDC
#[rt::test]
async fn the_download_step_darwin_arm64() {
    the_download_step("darwin-arm64").await;
}

/// the download step (linux-x64) gets an OIDC token for the daemon origin and sends it as GitHubOIDC
#[rt::test]
async fn the_download_step_linux_x64() {
    the_download_step("linux-x64").await;
}
