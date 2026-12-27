//! Port of apps/daemon/src/workflows/integration.test.ts
//!
//! Code and shell blocks through the REAL sandbox (short-lived node/bash children), and the HTTP block against a local server, all driven by the
//! engine on the real clock.
use crate::assert_match;
use crate::support::*;
use orq_api_5::api_pkg::WorkflowNodeType::{Http, Shell, TriggerManual};
use orq_api_5::api_pkg::{RunWorkflowRequest, WorkflowNode, WorkflowRunStatus};
use orq_html_preview_1::workflows::sandbox::sandbox::{SandboxRunnerOptions, create_sandbox_runner};
use orq_root_3::workflows::nodes::http::create_http_executor;
use orq_workflows_1::workflows::contracts::{NodeExecutorRegistry, RunCaller, WorkflowEngine};
use orq_workflows_3::workflows::factory::real_clock;
use orq_workflows_testing_1::workflows::testing::fakes::{FakeProjects, InMemoryRunStore, edge, node, workflow};
use orq_workflows_testing_1::workflows::testing::harness::{Harness, HarnessOptions, create_harness};
use rt::fs::MkdirOptions;
use rt::http::{HttpHeaders, Server, create_server};
use rt::testing::{TempDir, temp_dir};
use rt::url::Url;

/// A temp root with the project `ws/app`.
async fn root() -> (TempDir, String) {
    let root = temp_dir("orq-wf-int-");
    let project_path = root.join("ws/app");
    rt::fs::mkdir(&project_path, MkdirOptions::RECURSIVE).await.unwrap();
    (root, project_path)
}
/// The blocks `nodes` in a row, in that project, on the real sandbox and clock.
fn sandbox_harness(root: &TempDir, project_path: &str, nodes: Vec<WorkflowNode>) -> Harness {
    let projects = FakeProjects::new();
    projects.existing.borrow_mut().insert(project_path.to_owned());
    let edges = nodes.windows(2).map(|pair| edge(&pair[0].id, &pair[1].id)).collect();
    create_harness(HarnessOptions {
        workflows: vec![workflow("w1", nodes, edges, json!({ "project": { "kind": "existing", "projectPath": project_path } }))],
        run_store: Some(InMemoryRunStore::with_root(&root.join("runs"))),
        projects: Some(projects),
        engine_clock: Some(real_clock()),
        engine_sandbox: Some(create_sandbox_runner(SandboxRunnerOptions { appdir_tmp: Some(root.path().to_owned()), ..Default::default() })),
        ..Default::default()
    })
}
async fn start(h: &Harness, input: Value) -> String {
    h.engine.run("w1", RunWorkflowRequest { input: Some(input), ..Default::default() }, RunCaller::default()).await.unwrap().run_id.unwrap()
}
async fn run_of(h: &Harness, run_id: &str) -> Value {
    rt::json::to_value(&h.engine.get_run(run_id).await.unwrap())
}

/// "a shell block gets its env (secrets included), never a rendered script; exit codes map"
#[rt::test]
async fn a_shell_block_gets_its_env_and_exit_codes_map() {
    let (root, project_path) = root().await;
    let ok = json!({
        "script": r#"echo "who=$WHO key=$KEY"; echo oops >&2"#,
        "env": [{ "name": "WHO", "value": "{{ trigger.input.who }}" }, { "name": "KEY", "value": "{{ secrets.API_KEY }}" }],
    });
    let nodes = vec![node("T", TriggerManual, None), node("Ok", Shell, ok), node("Bad", Shell, json!({ "script": "echo partial; exit 3" }))];
    let h = sandbox_harness(&root, &project_path, nodes);
    h.secrets.global.borrow_mut().insert("API_KEY".into(), "key-abcdef".into());
    let run_id = start(&h, json!({ "who": "$(touch /tmp/pwned) ada" })).await;
    let result = h.engine.wait_for_run(&run_id).await.unwrap();
    let run = run_of(&h, &run_id).await;
    let ok = json!({ "stdout": "who=$(touch /tmp/pwned) ada key=«secret:API_KEY»\n", "stderr": "oops\n", "exitCode": 0 });
    assert_eq!(run["blocks"]["Ok"]["output"], ok);
    let bad = &run["blocks"]["Bad"];
    assert_eq!(bad["status"], "failed");
    assert_eq!(bad["error"]["kind"], "exit_code");
    assert_eq!(bad["output"], json!({ "stdout": "partial\n", "stderr": "", "exitCode": 3 }));
    assert_eq!(result.status, WorkflowRunStatus::Failed);
}

/// "cancelling a run kills its shell promptly"
#[rt::test]
async fn cancelling_a_run_kills_its_shell_promptly() {
    let (root, project_path) = root().await;
    let ready = root.join("child-ready");
    let sleeper = json!({ "script": r#"echo $$ > "$READY"; sleep 30"#, "env": [{ "name": "READY", "value": ready }] });
    let h = sandbox_harness(&root, &project_path, vec![node("T", TriggerManual, None), node("S", Shell, sleeper)]);
    let run_id = start(&h, Value::Null).await;
    let read = || async { Ok(rt::fs::read_file_to_string(&ready).await.unwrap_or_default()) };
    let pid = wait_for_file_state(&ready, read, |text: &String| rt::re!(r"^\d+\s*$").test(text)).await.unwrap();
    h.engine.cancel(&run_id).await.unwrap();
    let result = h.engine.wait_for_run(&run_id).await.unwrap();
    assert_eq!(result.status, WorkflowRunStatus::Cancelled);
    let gone = rt::process::kill(pid.trim().parse().unwrap(), 0).unwrap_err();
    assert_eq!(gone.code(), Some("ESRCH"));
}

/// What the local server was asked: each request's headers.
type Seen = Rc<RefCell<Vec<Rc<HttpHeaders>>>>;

/// The local server and what it saw.
async fn http_server() -> (Server, String, Seen) {
    let seen = Seen::default();
    let record = seen.clone();
    let server = create_server(move |req, res| {
        let (body, record, req_, res) = (Rc::new(RefCell::new(String::new())), record.clone(), req.clone(), res.clone());
        let text = body.clone();
        req.on_text(move |chunk| text.borrow_mut().push_str(chunk));
        req.once_end(move || {
            record.borrow_mut().push(req_.headers());
            let url = Url::parse_with_base(&req_.url(), "http://x").unwrap();
            const JSON: [(&str, &str); 1] = [("content-type", "application/json")];
            const TEXT: [(&str, &str); 1] = [("content-type", "text/plain")];
            match url.pathname() {
                "/json" => {
                    res.write_head(200, [("content-type", "application/json; charset=utf-8")]).unwrap();
                    res.end_with(json!({ "hello": "world", "q": url.search_params().get("q") }).to_string());
                }
                "/text" => {
                    res.write_head(200, TEXT).unwrap();
                    res.end_with("plain text");
                }
                "/redirect" => {
                    res.write_head(302, [("location", "/json")]).unwrap();
                    res.end();
                }
                "/missing" => {
                    res.write_head(404, JSON).unwrap();
                    res.end_with(json!({ "error": "nope" }).to_string());
                }
                "/big" => {
                    res.write_head(200, TEXT).unwrap();
                    res.end_with("z".repeat(32 * 1024 * 1024 + 1));
                }
                // Never answers.
                "/hang" => {}
                "/echo" => {
                    res.write_head(201, JSON).unwrap();
                    let echo = json!({ "method": req_.method(), "body": *body.borrow(), "contentType": req_.header("content-type") });
                    res.end_with(echo.to_string());
                }
                _ => {
                    res.write_head(500, ()).unwrap();
                    res.end();
                }
            }
        });
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    let base = format!("http://127.0.0.1:{}", server.port());
    (server, base, seen)
}
async fn stop(server: Server) {
    server.close_all_connections();
    server.close().await.unwrap();
}

/// Runs one HTTP block of that config: the block.
async fn run_http(config: Value, input: Value, secrets: &[(&str, &str)]) -> Value {
    let h = create_harness(HarnessOptions {
        workflows: vec![workflow("w1", vec![node("T", TriggerManual, None), node("H", Http, config)], vec![edge("T", "H")], None)],
        engine_clock: Some(real_clock()),
        executors: NodeExecutorRegistry::from([(Http, create_http_executor())]),
        ..Default::default()
    });
    for (name, value) in secrets {
        h.secrets.global.borrow_mut().insert((*name).to_owned(), (*value).to_owned());
    }
    let run_id = start(&h, input).await;
    h.engine.wait_for_run(&run_id).await.unwrap();
    run_of(&h, &run_id).await["blocks"]["H"].take()
}

/// "JSON responses are parsed; query and headers are rendered (secrets allowed, redacted after)"
#[rt::test]
async fn json_responses_are_parsed_and_query_and_headers_rendered() {
    let (server, base, seen) = http_server().await;
    let config = json!({
        "url": format!("{base}/json"),
        "query": [{ "name": "q", "value": "{{ trigger.input.q }}" }],
        "headers": [{ "name": "Authorization", "value": "Bearer {{ secrets.TOKEN }}" }],
    });
    let block = run_http(config, json!({ "q": "a b&c" }), &[("TOKEN", "abcd-efgh")]).await;
    assert_eq!(block["status"], "succeeded", "{block}");
    assert_eq!(block["output"]["status"], 200);
    assert_eq!(block["output"]["body"], json!({ "hello": "world", "q": "a b&c" }));
    assert_match!(block["output"]["headers"]["content-type"], r"application\/json");
    assert_eq!(seen.borrow().last().unwrap().get("authorization"), Some("Bearer abcd-efgh"), "the real value went out");
    stop(server).await;
}

/// "text stays text; redirects are followed or not; statuses map"
#[rt::test]
async fn text_stays_text_redirects_are_followed_or_not_and_statuses_map() {
    let (server, base, _) = http_server().await;
    let run = async |config: Value| run_http(config, Value::Null, &[]).await;
    let block = run(json!({ "url": format!("{base}/text") })).await;
    assert_eq!(block["output"]["body"], "plain text");
    let block = run(json!({ "url": format!("{base}/redirect") })).await;
    assert_eq!(block["output"]["body"], json!({ "hello": "world", "q": null }));
    let block = run(json!({ "url": format!("{base}/redirect"), "followRedirects": false, "successStatuses": [302] })).await;
    assert_eq!(block["output"]["status"], 302);
    assert_eq!(block["status"], "succeeded");
    let block = run(json!({ "url": format!("{base}/missing") })).await;
    assert_eq!(block["status"], "failed");
    assert_eq!(block["error"]["kind"], "http_status");
    assert_eq!(block["output"]["body"], json!({ "error": "nope" }), "the response rides the failure");
    let block = run(json!({ "url": format!("{base}/missing"), "successStatuses": [404] })).await;
    assert_eq!(block["status"], "succeeded");
    stop(server).await;
}

/// "bodies: JSON rendered from a value, form fields, text"
#[rt::test]
async fn bodies_are_json_rendered_from_a_value_form_fields_or_text() {
    let (server, base, _) = http_server().await;
    let run = async |method: &str, body: Value, input: Value| {
        run_http(json!({ "method": method, "url": format!("{base}/echo"), "body": body }), input, &[]).await
    };
    let block = run("POST", json!({ "kind": "json", "value": "{{ trigger.input }}" }), json!({ "a": [1, 2] })).await;
    assert_eq!(block["output"]["body"], json!({ "method": "POST", "body": r#"{"a":[1,2]}"#, "contentType": "application/json" }));
    let block = run("POST", json!({ "kind": "json", "value": r#"{"name": "{{ trigger.input }}"}"# }), json!("ada")).await;
    assert_eq!(block["output"]["body"]["body"], r#"{"name": "ada"}"#);
    let block = run("POST", json!({ "kind": "json", "value": r#"{"broken": {{ trigger.input }}"# }), json!("x")).await;
    assert_eq!(block["error"]["kind"], "expression");
    let fields = json!([{ "name": "a", "value": "1 2" }, { "name": "b", "value": "&" }]);
    let block = run("PUT", json!({ "kind": "form", "fields": fields }), Value::Null).await;
    assert_eq!(block["output"]["body"], json!({ "method": "PUT", "body": "a=1+2&b=%26", "contentType": "application/x-www-form-urlencoded" }));
    let block = run("PATCH", json!({ "kind": "text", "value": "hi {{ trigger.input }}", "contentType": "text/x-custom" }), json!("there")).await;
    assert_eq!(block["output"]["body"], json!({ "method": "PATCH", "body": "hi there", "contentType": "text/x-custom" }));
    stop(server).await;
}

/// "the body cap, the timeout and a network error each fail the block with their kind"
#[rt::test]
async fn the_body_cap_the_timeout_and_a_network_error_fail_with_their_kind() {
    let (server, base, _) = http_server().await;
    let run = async |config: Value, input: Value| run_http(config, input, &[]).await["error"]["kind"].take();
    assert_eq!(run(json!({ "url": format!("{base}/big") }), Value::Null).await, "limit_exceeded");
    assert_eq!(run(json!({ "url": format!("{base}/hang"), "timeoutSeconds": 0.2 }), Value::Null).await, "timeout");
    let closed = create_server(|_, _| {});
    closed.listen((0, "127.0.0.1")).await.unwrap();
    let port = closed.port();
    closed.close().await.unwrap();
    assert_eq!(run(json!({ "url": format!("http://127.0.0.1:{port}/") }), Value::Null).await, "network");
    let rendered = run(json!({ "url": "{{ trigger.input }}" }), json!("ftp://example.test/")).await;
    assert_eq!(rendered, "validation", "a rendered URL is checked at run time");
    stop(server).await;
}
