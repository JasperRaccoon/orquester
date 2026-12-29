//! Port of apps/daemon/src/workflows/e2e.test.ts
//!
//! The workflow runtime exactly as the daemon wires it, driven over its REAL routes, on real stores in a temp appdir, with the REAL sandbox
//! (node/bash children) and a local HTTP server. Every wait is an event on the "workflows" bus.
use crate::assert_match;
use crate::support::*;
use orq_adapter_codex_7::workflows::testing::daemon_harness::FakeGitRemote;
use orq_api_5::api_pkg::EventMessage;
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use orq_workflows_triggers_1::workflows::triggers::clock::mock_system_trigger_clock;
use orq_workflows_triggers_1::workflows::triggers::git_poller::mock_poll_random;
use orq_workflows_triggers_1::workflows::triggers::test_support::advance;
use rt::Error;
use rt::http::{Server, create_server};

const SECRET: &str = "tok-e2e-5ecret-value";

/// A server that echoes each request; `tokens` holds their `x-token`s.
async fn hook_server(tokens: Rc<RefCell<Vec<Option<String>>>>) -> Server {
    let hook = create_server(move |req, res| {
        let (body, tokens, req_, res) = (Rc::new(RefCell::new(String::new())), tokens.clone(), req.clone(), res.clone());
        let text = body.clone();
        req.on_text(move |chunk| text.borrow_mut().push_str(chunk));
        req.once_end(move || {
            let token = req_.header("x-token");
            tokens.borrow_mut().push(token.clone());
            let echo = if body.borrow().is_empty() { Value::Null } else { rt::json::parse(&body.borrow()).unwrap() };
            res.write_head(200, [("content-type", "application/json")]).unwrap();
            res.end_with(json!({ "method": req_.method(), "url": req_.url(), "token": token, "echo": echo }).to_string());
        });
    });
    hook.listen((0, "127.0.0.1")).await.unwrap();
    hook
}

fn project_of(dir: &TempAppdir) -> Value {
    json!({ "kind": "existing", "projectPath": join(&[&dir.workspaces_dir, "acme", "app"]) })
}
/// Whether the event is a rail row of which `matches` holds.
fn row(event: &EventMessage, matches: impl Fn(&Value) -> bool) -> bool {
    event.r#type == "workflow.upserted" && event.payload.get("workflow").is_some_and(matches)
}

/// "a manual pipeline produces its final output and redacts secrets in public and durable artifacts"
#[rt::test]
async fn a_manual_pipeline_produces_its_output_and_redacts_secrets() {
    let tokens: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let hook = hook_server(tokens.clone()).await;
    let dir = temp_appdir(&["acme/app"]).await.unwrap();
    let h = boot(&dir.root, BootOptions::default()).await.unwrap();
    let secret = request(&h, "PUT", "/api/workflow-secrets/TOKEN", Some(json!({ "value": SECRET }))).await;
    assert_eq!(secret.status, 200);

    let written = create(&h, json!({
        "name": "Pipeline",
        "project": project_of(&dir),
        "settings": { "timezone": "UTC" },
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "compute", "type": "code", "name": "Compute", "config": {
                "source": "export default async ({ input, secrets, log }) => { log('computing ' + secrets.TOKEN); return { ok: input.input.n > 10, greeting: 'hello ' + input.input.name, n: input.input.n, leaked: secrets.TOKEN }; }",
            } },
            { "id": "check", "type": "if", "name": "Check", "config": { "combine": "all", "rules": [{ "left": "{{ nodes.Compute.output.ok }}", "op": "isTrue" }] } },
            { "id": "greet", "type": "shell", "name": "Greet", "config": {
                "script": r#"echo "greet=$GREETING"; echo "token=$TOKEN"; echo "careful" >&2"#,
                "env": [
                    { "name": "GREETING", "value": "{{ nodes.Compute.output.greeting }}" },
                    { "name": "TOKEN", "value": "{{ secrets.TOKEN }}" },
                ],
            } },
            { "id": "never", "type": "shell", "name": "Never", "config": { "script": "echo never" } },
            { "id": "call", "type": "http", "name": "Call", "config": {
                "method": "POST",
                "url": format!("http://127.0.0.1:{}/hook", hook.port()),
                "query": [{ "name": "n", "value": "{{ nodes.Compute.output.n }}" }],
                "headers": [{ "name": "X-Token", "value": "{{ secrets.TOKEN }}" }],
                "body": { "kind": "json", "value": r#"{"exit": {{ nodes.Greet.output.exitCode }}, "who": "{{ nodes.Compute.output.greeting }}"}"# },
            } },
        ],
        "edges": [
            { "source": "Start", "target": "Compute" },
            { "source": "Compute", "target": "Check" },
            { "source": "Check", "sourceHandle": "true", "target": "Greet" },
            { "source": "Check", "sourceHandle": "false", "target": "Never" },
            { "source": "Greet", "target": "Call" },
        ],
    }))
    .await;
    let workflow_id = string(&written["workflow"]["id"]);
    let id = workflow_id.clone();
    h.wait_event(move |event| row(event, |row| row["id"] == id.as_str())).await.unwrap();

    let since = h.events.borrow().len();
    let run_id = start_run(&h, &workflow_id, json!({ "input": { "n": 21, "name": "Ada" } })).await;
    h.wait_event_since(run_finished(&run_id), 30_000, since).await.unwrap();
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["status"], "succeeded", "{:#}", run["blocks"]);
    let call = &run["finalOutput"];
    assert_eq!(call["status"], 200);
    assert_eq!(call["body"]["method"], "POST");
    assert_eq!(call["body"]["url"], "/hook?n=21");
    assert_eq!(call["body"]["token"], "«secret:TOKEN»", "the echoed secret is redacted in the block's output");
    assert_eq!(call["body"]["echo"], json!({ "exit": 0, "who": "hello Ada" }));
    assert_eq!(tokens.borrow().last().unwrap().as_deref(), Some(SECRET), "the real value was sent");

    // The bus: started, updates, finished, and a rail row carrying the last run.
    let events = h.events.borrow().clone();
    let mine: Vec<_> = events[since..].iter().filter(|event| event.payload["run"]["id"] == run_id.as_str()).map(|event| event.r#type.as_str()).collect();
    assert_eq!(mine[0], "workflowRun.started");
    assert!(mine.contains(&"workflowRun.updated"));
    assert_eq!(*mine.last().unwrap(), "workflowRun.finished");
    let settled = |row: &Value| row["lastRun"]["id"] == run_id.as_str() && row["lastRun"]["status"] == "succeeded" && row["activeRuns"] == json!([]);
    assert!(events[since..].iter().any(|event| row(event, settled)));
    for event in &events {
        assert!(!rt::json::stringify(event).contains(SECRET), "event {} carries no secret", event.r#type);
    }

    // Persisted: run.json and events.ndjson hold no secret; the history lists the run.
    let run_dir = join(&[&workflow_runs_dir(&dir.root), &run_id]);
    let on_disk = rt::fs::read_file_to_string(&join(&[&run_dir, "run.json"])).await.unwrap();
    assert_eq!(rt::json::parse(&on_disk).unwrap()["status"], "succeeded");
    assert!(!on_disk.contains(SECRET));
    assert!(!rt::fs::read_file_to_string(&join(&[&run_dir, "events.ndjson"])).await.unwrap().contains(SECRET));
    let history = get(&h, &format!("/api/workflows/{workflow_id}/runs")).await;
    assert_eq!(history.body["runs"][0]["id"], run_id.as_str());

    // Logs: redacted when served (the raw attempt log on disk keeps what the process printed).
    let log = h.inject(format!("/api/workflow-runs/{run_id}/nodes/greet/log?stream=stdout")).await.unwrap();
    assert_eq!(log.status_code, 200);
    assert_match!(log.payload, r"token=«secret:TOKEN»");
    assert!(!log.body().contains(SECRET));
    assert_eq!(log.header("x-log-live"), Some("0"));
    let raw = rt::fs::read_file_to_string(&join(&[&run_dir, "nodes", "greet", "1", "stdout.log"])).await.unwrap();
    assert!(raw.contains(&format!("token={SECRET}")), "{raw}");
    let input = rt::fs::stat(&join(&[&run_dir, "nodes", "compute", "1", "input.json"])).await.unwrap_err();
    assert_eq!(input.code(), Some("ENOENT"), "input.json (with secrets) is gone");
    h.close().await.unwrap();
    dir.cleanup().await.unwrap();
    hook.close().await.unwrap();
}

/// "the runtime stops while a shell block sleeps; a new one over the same appdir resumes it"
#[rt::test]
async fn a_new_runtime_over_the_same_appdir_resumes_a_sleeping_shell_block() {
    let dir = temp_appdir(&["acme/app"]).await.unwrap();
    let h = boot(&dir.root, BootOptions::default()).await.unwrap();
    let release = join(&[&dir.root, "release"]);
    let script = r#"node -e 'const fs = require("node:fs"); const file = process.env.RELEASE; const done = () => { if (fs.existsSync(file)) { console.log("slept"); process.exit(0); } }; fs.watch(require("node:path").dirname(file), done); done();'"#;
    let written = create(&h, json!({
        "name": "Sleeper",
        "project": project_of(&dir),
        "nodes": [
            { "id": "start", "type": "trigger.manual", "name": "Start" },
            { "id": "sleep", "type": "shell", "name": "Sleep", "config": { "script": script, "env": [{ "name": "RELEASE", "value": release }] } },
            { "id": "after", "type": "code", "name": "After", "config": { "source": "export default ({ input }) => ({ after: input.stdout.trim() })" } },
        ],
        "edges": [{ "source": "Start", "target": "Sleep" }, { "source": "Sleep", "target": "After" }],
    }))
    .await;
    let workflow_id = string(&written["workflow"]["id"]);
    let run_id = start_run(&h, &workflow_id, json!({})).await;
    // Wait until the block runs and what it waits on is on disk.
    let id = run_id.clone();
    let runs = move |event: &EventMessage| {
        let sleeps = |block: &Value| block["nodeId"] == "sleep" && block["status"] == "running";
        event.r#type == "workflowRun.updated"
            && event.payload["run"]["id"] == id.as_str()
            && event.payload["blocks"].as_array().is_some_and(|blocks| blocks.iter().any(sleeps))
    };
    h.wait_event(runs).await.unwrap();
    // The spawned runner's handle, not the pre-spawn marker (`spawning`, pid 0): stopping while the spawn is in flight is a different case.
    let persisted = persisted_run(&h, &run_id, |run| {
        let waiting = &run["blocks"]["sleep"]["waitingOn"];
        waiting["kind"] == "process" && waiting["spawning"] != true && waiting["pid"].as_i64().is_some_and(|pid| pid > 0)
    })
    .await;
    let waiting_on = &persisted["blocks"]["sleep"]["waitingOn"];
    assert_eq!(waiting_on["kind"], "process", "{}", persisted["blocks"]["sleep"]);
    let pid = waiting_on["pid"].as_i64().unwrap();

    h.close().await.unwrap();
    // The detached child outlived the runtime that started it.
    rt::process::kill(pid, 0).expect("the sandbox child survives the stop");
    let stopped = rt::json::to_value(&h.run_store.load(&run_id).await.unwrap());
    assert_eq!(stopped["status"], "running", "{stopped:#}");

    let h = boot(&dir.root, BootOptions::default()).await.unwrap();
    assert_eq!(get(&h, "/api/workflows").await.body["workflows"][0]["id"], workflow_id.as_str(), "the workflow is read back");
    rt::fs::write_file(&release, "go").await.unwrap();
    h.wait_event_since(run_finished(&run_id), 30_000, 0).await.unwrap();
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["status"], "succeeded", "{:#}", run["blocks"]);
    assert_eq!(run["blocks"]["sleep"]["attempt"], 1, "the block was resumed, never re-run");
    assert_match!(run["blocks"]["sleep"]["output"]["stdout"], "slept");
    assert_eq!(run["blocks"]["after"]["output"], json!({ "after": "slept" }));
    h.close().await.unwrap();
    dir.cleanup().await.unwrap();
}

/// "nextRunAt reaches the rail, the scheduler fires the run on time, the next time follows"
#[rt::test]
async fn the_scheduler_fires_on_time_and_next_run_at_reaches_the_rail() {
    let dir = temp_appdir(&["acme/app"]).await.unwrap();
    let clock = ManualClock::starting_at("2026-09-28T12:01:30.000Z");
    let _mocked = mock_system_trigger_clock(clock.clone());
    let h = boot(&dir.root, BootOptions::default()).await.unwrap();
    let since = h.events.borrow().len();
    let written = create(&h, json!({
        "name": "Every five",
        "enabled": true,
        "project": project_of(&dir),
        "settings": { "timezone": "UTC" },
        "nodes": [
            { "id": "tick", "type": "trigger.schedule", "name": "Tick", "config": { "preset": { "kind": "minutes", "every": 5 }, "cron": "*/5 * * * *" } },
            { "id": "work", "type": "code", "name": "Work", "config": { "source": "export default ({ trigger }) => ({ kind: trigger.kind, scheduledFor: trigger.scheduledFor })" } },
        ],
        "edges": [{ "source": "Tick", "target": "Work" }],
    }))
    .await;
    assert_eq!(written["workflow"]["enabled"], true);
    let workflow_id = string(&written["workflow"]["id"]);
    let next_run_at = async || {
        let listed = get(&h, "/api/workflows").await.body;
        let row = listed["workflows"].as_array().unwrap().iter().find(|row| row["id"] == workflow_id.as_str()).unwrap().clone();
        string(&row["triggers"][0]["nextRunAt"])
    };
    // The edit's own row went out before the scheduler reconciled; the watcher follows with the time.
    h.wf.scheduler.idle().await;
    advance(&clock, async || h.wf.scheduler.idle().await, 15_000).await;
    let on_the_rail = |event: &EventMessage| row(event, |row| row["triggers"][0]["nextRunAt"] == "2026-09-28T12:05:00.000Z");
    h.wait_event_since(on_the_rail, 20_000, since).await.unwrap();
    assert_eq!(next_run_at().await, "2026-09-28T12:05:00.000Z");

    let before = h.events.borrow().len();
    advance(&clock, async || h.wf.scheduler.idle().await, 195_000).await;
    let id = workflow_id.clone();
    let started = move |event: &EventMessage| event.r#type == "workflowRun.started" && event.payload["run"]["workflowId"] == id.as_str();
    let started = h.wait_event_since(started, 20_000, before).await.unwrap();
    let run_id = string(&started.payload["run"]["id"]);
    h.wait_event(run_finished(&run_id)).await.unwrap();
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["status"], "succeeded");
    assert_eq!(run["trigger"]["kind"], "schedule");
    assert_eq!(run["trigger"]["nodeId"], "tick");
    assert_eq!(run["blocks"]["work"]["output"], json!({ "kind": "schedule", "scheduledFor": "2026-09-28T12:05:00.000Z" }));
    assert_eq!(next_run_at().await, "2026-09-28T12:10:00.000Z");
    let state = rt::json::to_value(&h.state.get());
    assert_eq!(state["schedules"][format!("{workflow_id}:tick")]["lastFiredAt"], "2026-09-28T12:05:00.000Z");
    h.close().await.unwrap();
    dir.cleanup().await.unwrap();
}

/// "the poller baselines, fires once on a push, and a failing poll shows on the rail"
#[rt::test]
async fn the_poller_baselines_fires_once_on_a_push_and_shows_a_failing_poll() {
    let dir = temp_appdir(&["acme/app"]).await.unwrap();
    let clock = ManualClock::starting_at("2026-09-28T12:00:00.000Z");
    let remote = FakeGitRemote::new();
    let sha = |c: &str| c.repeat(40);
    remote.heads.borrow_mut().insert("main".into(), sha("a"));
    let _mocked = mock_system_trigger_clock(clock.clone());
    let _random = mock_poll_random(|| 0.0);
    let h = boot(&dir.root, BootOptions { git_remote: Some(remote.clone()), ..Default::default() }).await.unwrap();
    let pump = async |ms| advance(&clock, async || h.wf.poller.idle().await, ms).await;
    let started = |event: &EventMessage| event.r#type == "workflowRun.started";
    let started_since = |since: usize| h.events.borrow()[since..].iter().filter(|event| started(event)).count();
    let written = create(&h, json!({
        "name": "On push",
        "enabled": true,
        "project": project_of(&dir),
        "nodes": [
            { "id": "push", "type": "trigger.git", "name": "Push", "config": { "repo": { "kind": "url", "url": "https://github.com/acme/app.git" }, "event": { "kind": "push", "branches": ["main"] } } },
            { "id": "see", "type": "code", "name": "See", "config": { "source": "export default ({ trigger }) => ({ branch: trigger.branch, sha: trigger.sha, previousSha: trigger.previousSha })" } },
        ],
        "edges": [{ "source": "Push", "target": "See" }],
    }))
    .await;
    let workflow_id = string(&written["workflow"]["id"]);
    h.wf.poller.idle().await;
    pump(1_000).await;
    let state = rt::json::to_value(&h.state.get());
    assert_eq!(state["git"][format!("{workflow_id}:push")]["baselined"], true);
    assert_eq!(started_since(0), 0, "a baseline fires nothing");
    let listed = get(&h, "/api/workflows").await.body;
    assert!(rt::json::truthy(&listed["workflows"][0]["triggers"][0]["lastPollAt"]), "the rail knows the last poll");

    remote.heads.borrow_mut().insert("main".into(), sha("b"));
    let before = h.events.borrow().len();
    pump(70_000).await;
    let start = h.wait_event_since(started, 20_000, before).await.unwrap();
    let run_id = string(&start.payload["run"]["id"]);
    h.wait_event(run_finished(&run_id)).await.unwrap();
    let run = get_run(&h, &run_id).await;
    assert_eq!(run["status"], "succeeded", "{}", run["blocks"]);
    assert_eq!(run["trigger"]["kind"], "git");
    assert_eq!(run["blocks"]["see"]["output"], json!({ "branch": "main", "sha": sha("b"), "previousSha": sha("a") }));

    // The same state again fires nothing; a failing poll lands on the rail as lastError.
    let quiet = h.events.borrow().len();
    remote.ls_error.replace(Some(Error::new("Permission denied (publickey)").with_prop("kind", "auth")));
    pump(70_000).await;
    assert_eq!(started_since(quiet), 0);
    let failing = |event: &EventMessage| row(event, |row| rt::json::truthy(&row["triggers"][0]["lastError"]));
    let failing = h.wait_event_since(failing, 20_000, quiet).await.unwrap();
    assert_eq!(failing.payload["workflow"]["id"], workflow_id.as_str());
    h.close().await.unwrap();
    dir.cleanup().await.unwrap();
}
