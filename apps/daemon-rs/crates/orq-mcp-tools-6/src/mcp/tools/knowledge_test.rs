//! The parts of the family `knowledge.test.ts` does not reach: a chat that knows several graphs, and answers read as TS prints them. The
//! TS suite itself is ported in `orq-knowledge-linking-2` (it needs the executor and the search's own limits).
use super::knowledge_family;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{CallContext, CallTurn, ScopeContext, ThreadCaller, ToolCaller};
use rt::abort::AbortController;
use rt::json::{self, Value};
use serde_json::json;
use std::rc::Rc;

const GET: DaemonMethod = DaemonMethod::Get;

fn ok(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body: json::to_value(&body) }
}

/// A daemon with two graphs; the chat searches the first only.
fn two_graphs() -> Rc<FakeDaemonApi> {
    let graphs = json!([
        { "id": "kg_a", "name": "Marketing\n team", "description": "Ads  and SEO.", "searchable": true },
        { "id": "kg_b", "name": "Sales", "searchable": false },
        { "name": "no id" },
        null
    ]);
    FakeDaemonApi::new().on(GET, "/api/knowledge/graphs", ok(json!({ "graphs": graphs }))).on_fn(GET, "/api/knowledge/collections", |call| {
        // With no graph named, the one the chat searches.
        let first = call.query.as_ref().and_then(|query| query.get("graph")).is_none_or(|graph| graph == "kg_a");
        let seo = json!({ "id": "kc_1", "name": "SEO, organic", "description": "Ranking.", "entryCount": 4 });
        Ok(ok(if first {
            json!({ "collections": [seo], "unfiledCount": 1, "totalEntries": 5 })
        } else {
            json!({ "collections": [], "unfiledCount": 0, "totalEntries": 0 })
        }))
    })
}

async fn run(api: &Rc<FakeDaemonApi>, name: &str, args: Value) -> String {
    let caller = ThreadCaller {
        thread_id: "chat-1".into(),
        title: "Landing page".into(),
        project_path: "/w/acme/web".into(),
        workspace: "acme".into(),
        cwd: "/w/acme/web".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: json::from_value(json!("claude")).unwrap(),
        call_id: "call-1".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    };
    let signal = AbortController::new().signal();
    let scope = ScopeContext { api: api.clone(), signal, now: Rc::new(|| 0), caller: ToolCaller::Thread(caller) };
    let tool = knowledge_family().iter().find(|tool| tool.name == name).unwrap().clone();
    let result = tool.run(args.as_object().unwrap().clone(), CallContext::new(scope, CallTurn::external())).await.unwrap();
    let content = json::to_value(&result.as_result().unwrap().content);
    content[0]["text"].as_str().unwrap().to_owned()
}

/// With no graph named, `knowledge_collections` lists every graph's, and says which the chat only saves into.
#[rt::test]
async fn collections_of_several_graphs() {
    let text = run(&two_graphs(), "knowledge_collections", json!({})).await;
    let expected = [
        "2 knowledge graphs: pass graph (a name) to knowledge_search, knowledge_save and knowledge_insights.",
        "",
        "Graph \"Marketing team\": Ads and SEO.",
        "1 collection, 5 entries (1 unfiled).",
        "- SEO, organic (4): Ranking.",
        "",
        "Graph \"Sales\" (save only: this chat does not search it)",
        "0 collections, 0 entries (0 unfiled).",
        "None yet: knowledge_save can create one (newCollections).",
    ];
    assert_eq!(text, expected.join("\n"));
}

/// Collections of any graph the chat knows go by name in an answer, and a name holding a comma by its id in the insights query.
#[rt::test]
async fn collection_names_come_from_every_graph() {
    let api = two_graphs();
    let concept = json!({ "id": "c1", "name": "A", "type": "Person", "confidence": 0.5, "description": null, "aliases": [],
        "attributes": { "price": { "value": "9" }, "2024": { "value": "up" } } });
    let detail = json!({ "concept": concept, "collections": ["kc_1"], "entries": [], "neighbors": [] });
    api.on(GET, "/api/knowledge/items/c1", ok(json!({ "kind": "concept", "concept": detail })));
    // An object's index keys come first, as in JS.
    let expected = "concept c1 \"A\" (Person) · confidence 0.50 · in SEO, organic\nAttributes: 2024: up; price: 9";
    assert_eq!(run(&api, "knowledge_get", json!({ "id": "c1" })).await, expected);

    api.on(GET, "/api/knowledge/insights", ok(json!({ "contradictions": [], "bridges": [], "singleSource": [], "gaps": [] })));
    let expected = "No knowledge insights (in seo, organic, Ads): no contradictions, bridges, single-source concepts or link gaps found.";
    assert_eq!(run(&api, "knowledge_insights", json!({ "collections": ["seo, organic", "Ads"] })).await, expected);
    let query = api.calls.borrow().last().unwrap().query.clone().unwrap();
    assert_eq!(json::stringify(&query), r#"{"sessionId":"chat-1","limit":"10","collections":"kc_1,Ads"}"#);
}

/// A page of concepts alone shows no entry range, even past an unreadable cursor.
#[rt::test]
async fn a_page_of_concepts_alone_has_no_entry_range() {
    let api = two_graphs();
    let hit = json!({ "kind": "concept", "score": 1, "concept": { "id": "c1", "name": "A", "type": "T", "description": null }, "entryIds": ["ke_1"], "entries": [] });
    let answer = json!({ "searched": ["kc_1", "kc_9"], "hits": [hit], "total": 3, "nextCursor": null });
    api.on(DaemonMethod::Post, "/api/knowledge/search", ok(answer));
    let expected = [
        "1 concept (over SEO, organic, kc_9). Read one whole with knowledge_get; cite each entry you use with its cite link, verbatim.",
        "1. concept c1 \"A\" (T) · entries ke_1",
        "Too many to read? Narrow it: a more specific query, collections, kinds, authors, years or dates.",
    ];
    assert_eq!(run(&api, "knowledge_search", json!({ "query": "x", "cursor": "!!" })).await, expected.join("\n"));
}
