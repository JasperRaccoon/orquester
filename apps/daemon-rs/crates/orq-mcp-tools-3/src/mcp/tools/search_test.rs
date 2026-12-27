use super::search_family;
use indexmap::IndexMap;
use orq_api_5::api_pkg::SessionSummary;
use orq_api_agent_chat_13::api_pkg::agent_chat::{THREAD_SEARCH_MAX_QUERY_CHARS, THREAD_SEARCH_MAX_RESULTS, agent_chat_routes};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::ok;
use orq_mcp_3::mcp::fixtures::{chat_summary, shell_summary, stamp};
use orq_mcp_3::mcp::testing::{Call, FakeDaemonApi};
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, CallContext, CallTurn, ScopeContext, ToolCaller};
use rt::abort::AbortController;
use rt::json::{self, Map, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{fs, re, str16};
use serde_json::json;
use std::rc::Rc;
use zod::z;

fn tool() -> AnyOrquesterTool {
    search_family().iter().find(|tool| tool.name == "search_sessions").unwrap().clone()
}

/// An external caller's context (full trust), as the executor builds it for `/mcp`.
fn ctx(api: &Rc<FakeDaemonApi>) -> CallContext {
    let now = Rc::new(|| rt::date::parse_ms("2026-09-23T12:00:00.000Z").unwrap());
    CallContext::new(ScopeContext { api: api.clone(), signal: AbortController::new().signal(), now, caller: ToolCaller::External }, CallTurn::external())
}

async fn run(api: &Rc<FakeDaemonApi>, args: Value) -> rt::Result<Map<String, Value>> {
    let result = tool().run(args.as_object().unwrap().clone(), ctx(api)).await?;
    Ok(result.as_object().unwrap().clone())
}

async fn refusal(api: &Rc<FakeDaemonApi>, args: Value) -> ToolError {
    run(api, args).await.unwrap_err().downcast_ref::<ToolError>().unwrap().clone()
}

fn reply(status: i64, body: Value) -> DaemonResponse {
    DaemonResponse { status, body }
}

/// A hit as the host sends it: an assistant message of turn 1 in session c1, unless overridden.
fn hit(over: Value) -> Value {
    let mut hit = json!({ "threadId": "c1", "projectPath": "/w/acme/api", "title": "The index's own title", "turnId": "t1", "ordinal": 1, "kind": "message", "id": "m1",
        "role": "assistant", "activityKind": null, "snippet": "the «build» is green", "at": stamp(1), "seq": 5 });
    json::spread(hit.as_object_mut().unwrap(), &over);
    hit
}

fn answer(hits: Vec<Value>, over: Value) -> DaemonResponse {
    let mut answer = json!({ "query": "build", "hits": hits, "truncated": false, "indexed": true });
    json::spread(answer.as_object_mut().unwrap(), &over);
    reply(200, answer)
}

fn sessions(sessions: Vec<SessionSummary>) -> DaemonResponse {
    reply(200, json::to_value(&sessions))
}

fn calls(api: &Rc<FakeDaemonApi>, path: &str) -> Vec<Call> {
    api.calls.borrow().iter().filter(|call| call.path == path).cloned().collect()
}

fn queries(calls: &[Call]) -> Vec<Value> {
    calls.iter().map(|call| json::to_value(&call.query)).collect()
}

/// A fake whose sandbox holds the project directory acme/api, as `resolve_project` needs.
async fn project_api() -> (TempDir, Rc<FakeDaemonApi>, String) {
    let root = temp_dir("mcp-search-");
    let project_path = root.join("acme/api");
    fs::mkdir(&project_path, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let api = FakeDaemonApi::new();
    api.set_roots(root.path());
    (root, api, project_path)
}

/// search_sessions keeps only the hits of chat sessions open now, in the host's order, titled as list_sessions titles them
#[rt::test]
async fn keeps_only_hits_of_open_chat_sessions() {
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, agent_chat_routes::SEARCH, answer(
            vec![
                hit(json!({ "threadId": "c1", "id": "m1", "ordinal": 2, "role": "user", "snippet": "why does the «build» fail?", "at": stamp(3) })),
                hit(json!({ "threadId": "t1", "id": "m2" })), // a terminal tab: the chat tools cannot address it
                hit(json!({ "threadId": "gone", "id": "m3" })), // a tab closed since it was indexed
                hit(json!({ "threadId": "legacy", "id": "m4" })), // a legacy terminal agent tab
                hit(json!({ "threadId": "c2", "projectPath": "/w/acme/web", "id": "a1", "kind": "activity", "role": null, "activityKind": "tool.completed", "turnId": null,
                    "ordinal": null, "snippet": "pnpm «build»", "at": stamp(4) })),
            ],
            json!({ "truncated": true }),
        ))
        .on(DaemonMethod::Get, "/api/sessions", sessions(vec![
            SessionSummary { title: "Fix the build".into(), ..chat_summary() },
            SessionSummary { id: "c2".into(), title: "Release".into(), project_path: "/w/acme/web".into(), cwd: "/w/acme/web".into(), ..chat_summary() },
            shell_summary(),
            SessionSummary { id: "legacy".into(), kind: orq_api_5::api_pkg::RegistryKind::Agent, ref_id: "claude".into(), ..shell_summary() },
        ]));
    let r = run(&api, json!({ "query": "build", "limit": 20 })).await.unwrap();
    // The host's own "more matches than limit": no hit was cut here, so no omittedHits. A turnless row's `turn` is null, never a guess.
    let expected = json!({
        "query": "build",
        "hits": [
            { "sessionId": "c1", "title": "Fix the build", "projectPath": "/w/acme/api", "turn": 2, "kind": "message", "role": "user", "snippet": "why does the «build» fail?", "at": stamp(3) },
            { "sessionId": "c2", "title": "Release", "projectPath": "/w/acme/web", "turn": null, "kind": "activity", "activityKind": "tool.completed", "snippet": "pnpm «build»", "at": stamp(4) }
        ],
        "truncated": true,
        "indexed": true
    });
    assert_eq!(json::stringify(&r), json::stringify(&expected));
}

/// role is only on a message hit and activityKind only on an activity hit
#[rt::test]
async fn role_and_activity_kind_by_the_hits_kind() {
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, agent_chat_routes::SEARCH, answer(
            vec![
                hit(json!({ "id": "m1", "role": "reasoning", "activityKind": "tool.completed" })),
                hit(json!({ "id": "m2", "role": null })),
                hit(json!({ "id": "a1", "kind": "activity", "role": "assistant", "activityKind": "approval.requested" })),
                hit(json!({ "id": "a2", "kind": "activity", "role": null, "activityKind": null })),
            ],
            json!({}),
        ))
        .on(DaemonMethod::Get, "/api/sessions", sessions(vec![chat_summary()]));
    let r = run(&api, json!({ "query": "build", "limit": 20 })).await.unwrap();
    let fields: Vec<_> = r["hits"].as_array().unwrap().iter().map(|h| (h["kind"].clone(), h.get("role").cloned(), h.get("activityKind").cloned())).collect();
    assert_eq!(fields, [
        (json!("message"), Some(json!("reasoning")), None),
        (json!("message"), None, None),
        (json!("activity"), None, Some(json!("approval.requested"))),
        (json!("activity"), None, None),
    ]);
}

/// indexed:false is a normal answer: no hits and a hint that search is unavailable on this host right now
#[rt::test]
async fn no_usable_index_is_a_normal_answer() {
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, agent_chat_routes::SEARCH, answer(vec![], json!({ "indexed": false })));
    let mut r = run(&api, json!({ "query": "build", "limit": 20 })).await.unwrap();
    let hint = json::delete(&mut r, "hint").unwrap();
    assert_eq!(Value::from(r), json!({ "query": "build", "hits": [], "truncated": false, "indexed": false }));
    assert!(hint.as_str().unwrap().starts_with("Search is unavailable on this host right now"));
    assert!(calls(&api, "/api/sessions").is_empty(), "no hit to check, so no session list is read");
    // A body that does not say `indexed: true` (none at all, say) reads the same way, never as a crash.
    api.on(DaemonMethod::Get, agent_chat_routes::SEARCH, reply(200, Value::Null));
    let bare = run(&api, json!({ "query": "build", "limit": 20 })).await.unwrap();
    assert_eq!((&bare["hits"], &bare["indexed"], &bare["hint"]), (&json!([]), &json!(false), &hint));
}

/// the trimmed query, the limit and the resolved project path reach the search route; the sessions read is the project's
#[rt::test]
async fn the_query_limit_and_project_reach_the_search_route() {
    let (_root, api, project_path) = project_api().await;
    let own = SessionSummary { project_path: project_path.clone(), cwd: project_path.clone(), ..chat_summary() };
    let filter = project_path.clone();
    api.on(DaemonMethod::Get, agent_chat_routes::SEARCH, answer(vec![hit(json!({ "projectPath": project_path }))], json!({})))
        .on_fn(DaemonMethod::Get, "/api/sessions", move |call| {
            let asked = call.query.as_ref().and_then(|query: &IndexMap<String, String>| query.get("projectPath"));
            Ok(sessions(if asked == Some(&filter) { vec![own.clone()] } else { vec![] }))
        });
    let r = run(&api, json!({ "query": "  deploy  script\n", "project": "acme/api", "limit": 7 })).await.unwrap();
    assert_eq!(queries(&calls(&api, agent_chat_routes::SEARCH)), [json!({ "q": "deploy  script", "limit": "7", "projectPath": project_path })]);
    assert_eq!(queries(&calls(&api, "/api/sessions")), [json!({ "projectPath": project_path })]);
    assert_eq!(r["query"], "deploy  script");
    let hits: Vec<_> = r["hits"].as_array().unwrap().iter().map(|h| (h["sessionId"].clone(), h["projectPath"].clone())).collect();
    assert_eq!(hits, [(json!("c1"), json!(project_path))]);
    // The absolute path names the same project; without one, no projectPath is sent at all.
    run(&api, json!({ "query": "x", "project": project_path, "limit": 20 })).await.unwrap();
    run(&api, json!({ "query": "x", "limit": THREAD_SEARCH_MAX_RESULTS })).await.unwrap();
    assert_eq!(queries(&calls(&api, agent_chat_routes::SEARCH)[1..]), [
        json!({ "q": "x", "limit": "20", "projectPath": project_path }),
        json!({ "q": "x", "limit": THREAD_SEARCH_MAX_RESULTS.to_string() }),
    ]);
    // The palette's 20 is the default; the host's 50 is the most.
    let schema = z::strict_object(tool().input.clone());
    assert_eq!(schema.parse(&json!({ "query": "x" })).unwrap()["limit"], 20);
    assert!(schema.safe_parse(&json!({ "query": "x", "limit": THREAD_SEARCH_MAX_RESULTS + 1 })).is_err());
    assert!(schema.safe_parse(&json!({ "query": "x", "limit": 0 })).is_err());
}

/// a blank or over-long query and an unknown project are refused before anything is searched; the longest query is sent whole
#[rt::test]
async fn bad_queries_and_projects_are_refused_before_any_search() {
    let (_root, api, _) = project_api().await;
    api.on(DaemonMethod::Get, agent_chat_routes::SEARCH, answer(vec![], json!({})));
    let max = THREAD_SEARCH_MAX_QUERY_CHARS;
    // A lone surrogate, which a Rust string holds as U+FFFD: still one code point.
    let lone = |n: usize| str16::from_units(&vec![0xd800; n]);
    // THREAD_SEARCH_MAX_QUERY_CHARS counts code points after trimming, as the host and the daemon clamp the query.
    for query in ["".to_owned(), "   \n\t".to_owned(), "x".repeat(max + 1), "😀".repeat(max + 1)] {
        let e = refusal(&api, json!({ "query": query, "limit": 20 })).await;
        assert!(e.code == "INVALID_ARGUMENT" && str16::len(&e.message) < 200, "{} code points", query.chars().count());
    }
    let too_long = re!(r"longer than the 200-character limit");
    // An emoji is one character, and a query of megabytes is refused like any other.
    for query in ["x".repeat(max + 1), "😀".repeat(max + 1), "😀".repeat(512 * 1024)] {
        let e = refusal(&api, json!({ "query": query, "limit": 20 })).await;
        assert!(e.code == "INVALID_ARGUMENT" && too_long.test(&e.message), "{}", e.message);
    }
    assert_eq!(refusal(&api, json!({ "query": lone(max + 1), "limit": 20 })).await.code, "INVALID_ARGUMENT");
    assert_eq!(refusal(&api, json!({ "query": "build", "project": "acme/nope", "limit": 20 })).await.code, "PROJECT_NOT_FOUND");
    // An empty project is refused, never read as "every project": list_sessions' rule.
    assert_eq!(refusal(&api, json!({ "query": "build", "project": "", "limit": 20 })).await.code, "PROJECT_NOT_FOUND");
    assert!(calls(&api, agent_chat_routes::SEARCH).is_empty(), "nothing was searched");
    // The longest query, and 101 emoji (202 UTF-16 units, 101 code points), are sent whole, never clipped.
    let whole = ["x".repeat(max), "😀".repeat(101), "😀".repeat(max), lone(max)];
    for query in &whole {
        run(&api, json!({ "query": format!("  {query}\n"), "limit": 20 })).await.unwrap();
    }
    let sent: Vec<String> = calls(&api, agent_chat_routes::SEARCH).into_iter().map(|call| call.query.unwrap()["q"].clone()).collect();
    assert_eq!(sent, whole);
}

/// a result over the byte cap keeps the best hits: titles and snippets capped, the lowest-ranked dropped from the end
#[rt::test]
async fn a_result_over_the_cap_keeps_the_best_hits() {
    let wide = |n: usize| "語".repeat(n); // 3 bytes of UTF-8 each
    let count = THREAD_SEARCH_MAX_RESULTS as usize;
    let hits: Vec<Value> = (0..count).map(|i| hit(json!({ "id": format!("m{i}"), "ordinal": i + 1, "snippet": format!("«build» {}", wide(5_000)) }))).collect();
    let api = FakeDaemonApi::new()
        .on(DaemonMethod::Get, agent_chat_routes::SEARCH, answer(hits, json!({})))
        .on(DaemonMethod::Get, "/api/sessions", sessions(vec![SessionSummary { title: wide(1_000), ..chat_summary() }]));
    let r = run(&api, json!({ "query": "build", "limit": THREAD_SEARCH_MAX_RESULTS })).await.unwrap();
    let bytes = json::stringify(&r).len();
    assert!(bytes <= 60_000, "{bytes} bytes");
    assert_eq!(ok(r.clone()).structured_content.as_ref(), Some(&r), "the tool bounded itself: ok() had nothing to cut");
    assert_eq!((&r["truncated"], &r["indexed"]), (&json!(true), &json!(true)));
    let kept = r["hits"].as_array().unwrap();
    assert!(!kept.is_empty() && kept.len() < count, "{} kept", kept.len());
    assert_eq!(r["omittedHits"], count - kept.len());
    let turns: Vec<i64> = kept.iter().map(|h| h["turn"].as_i64().unwrap()).collect();
    assert_eq!(turns, (1..=kept.len() as i64).collect::<Vec<_>>(), "the best-ranked are kept, in the host's order");
    for h in kept {
        let (title, snippet) = (h["title"].as_str().unwrap(), h["snippet"].as_str().unwrap());
        assert_eq!(title.chars().count(), 300);
        assert!(title.ends_with('…'));
        assert_eq!(snippet.chars().count(), 300);
        assert!(snippet.starts_with("«build» ") && snippet.ends_with('…'), "cut at its end, the match marks kept");
    }
}

/// a failed search goes through daemonError: the host's code passes through, a crash's text never does
#[rt::test]
async fn a_failed_search_goes_through_daemon_error() {
    let down = json!({ "error": { "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting. Retry the same commandId." } });
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, agent_chat_routes::SEARCH, reply(503, down));
    assert_eq!(refusal(&api, json!({ "query": "build", "limit": 20 })).await.code, "HOST_UNAVAILABLE");
    api.on(DaemonMethod::Get, agent_chat_routes::SEARCH, reply(500, json!({ "statusCode": 500, "code": "ENOENT", "error": "Internal Server Error",
        "message": "ENOENT: no such file, open '/var/lib/orquester/daemon/agent/index.sqlite'" })));
    let e = refusal(&api, json!({ "query": "build", "limit": 20 })).await;
    assert!(e.code == "INTERNAL" && !e.message.contains("index.sqlite"), "{}", e.message);
}
