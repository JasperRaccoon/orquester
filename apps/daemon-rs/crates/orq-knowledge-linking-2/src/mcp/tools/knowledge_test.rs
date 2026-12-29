//! Port of apps/daemon/src/mcp/tools/knowledge.test.ts
//!
//! The knowledge tools, through the executor: inputs mirror the contract's limits, every request
//! names the calling session, results are compact text with collections by name and each entry's citation, and the daemon's refusals (plugin off, not a
//! worker, an invalid worker answer) come back as clean tool errors. The hybrid retrieval additions (filters, examples, paging, match explanations, body
//! windows, similar entries and duplicates) render when the daemon sends them and are left out when an older one does not; so do the phase 2 ones
//! (insights, disagreements, novelty, clusters, merged and similar concepts).
use crate::knowledge::linking::inbox_pages_test::text_of;
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{
    KNOWLEDGE_ENTRY_MAX_BYTES, KNOWLEDGE_FILTER_MAX_VALUES, KNOWLEDGE_SAVE_MAX_ENTRIES, KNOWLEDGE_SEARCH_MAX_LIMIT, KNOWLEDGE_SIMILAR_MAX_EXAMPLES,
    KNOWLEDGE_TITLE_MAX, KNOWLEDGE_WORKER_PART_MAX, KNOWLEDGE_WORKER_RESULT_MAX, KnowledgeEntryMeta, KnowledgeWorkerTask, knowledge_citation,
    knowledge_routes, knowledge_worker_text_size,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_knowledge_linking_1::knowledge::store::validate::{KNOWLEDGE_AUTHOR_MAX, KNOWLEDGE_HANDLE_MAX, KNOWLEDGE_KIND_MAX, KNOWLEDGE_URL_MAX};
use orq_knowledge_search_3::knowledge::search::search::KNOWLEDGE_QUERY_MAX;
use orq_mcp_3::mcp::testing::{Call, FakeDaemonApi};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use orq_mcp_tools_6::mcp::tools::knowledge::{WorkerTaskPart, split_worker_text};
use rt::abort::AbortController;
use rt::regex::Regex;
use rt::{json, re, str16};
use serde_json::{Value, json};
use std::rc::Rc;

type Api = Rc<FakeDaemonApi>;

fn caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: "chat-1".into(),
        title: "Landing page".into(),
        project_path: "/w/acme/web".into(),
        workspace: "acme".into(),
        cwd: "/w/acme/web".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "call-1".into(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}
fn planning() -> ThreadCaller {
    ThreadCaller { planning: true, ..caller() }
}
fn workflow_owned() -> ThreadCaller {
    ThreadCaller { workflow_owned: true, runtime_mode: RuntimeMode::FullAccess, ..caller() }
}

async fn run_by(api: &Api, name: &str, args: Value, who: ToolCaller) -> CallToolResult {
    let env = CallEnv { caller: who, api: api.clone(), signal: AbortController::new().signal(), principal: None };
    execute_tool_call(&ExecutorDeps { approvals: Some(None), ..Default::default() }, ToolCall::new(name, args), env).await
}
async fn run(api: &Api, name: &str, args: Value) -> CallToolResult {
    run_by(api, name, args, ToolCaller::Thread(caller())).await
}
/// The text of a call that went well.
async fn ok(api: &Api, name: &str, args: Value) -> String {
    let result = run(api, name, args).await;
    let text = text_of(&result);
    assert_eq!(result.is_error, None, "{text}");
    text
}
/// `(code, message)` of a failed call.
fn error_of(result: &CallToolResult) -> (String, String) {
    assert_eq!(result.is_error, Some(true), "{}", text_of(result));
    let error = result.structured_content.as_ref().unwrap();
    let text = |key: &str| error[key].as_str().unwrap().to_owned();
    (text("code"), text("message"))
}
async fn error(api: &Api, name: &str, args: Value) -> (String, String) {
    error_of(&run(api, name, args).await)
}
fn refusal(code: &str, message: &str) -> (String, String) {
    (code.into(), message.into())
}
/// Every one of these inputs is refused.
async fn all_invalid(api: &Api, name: &str, inputs: impl IntoIterator<Item = Value>) {
    for args in inputs {
        let shown: String = json::stringify(&args).chars().take(80).collect();
        assert_eq!(error(api, name, args).await.0, "INVALID_ARGUMENT", "{shown}");
    }
}

fn answer(status: u16, body: Value) -> DaemonResponse {
    DaemonResponse { status: status.into(), body }
}
fn refused(status: u16, code: &str, message: &str) -> DaemonResponse {
    answer(status, json!({ "code": code, "message": message }))
}
fn get(api: &Api, path: &str, body: Value) -> Api {
    api.on(DaemonMethod::Get, path, answer(200, body))
}
fn post(api: &Api, path: &str, body: Value) -> Api {
    api.on(DaemonMethod::Post, path, answer(200, body))
}
/// `GET /api/knowledge/items/<id>` answers this entry, or this concept.
fn serve_entry(api: &Api, id: &str, detail: Value) -> Api {
    get(api, &knowledge_routes::item(id), json!({ "kind": "entry", "entry": detail }))
}
fn serve_concept(api: &Api, id: &str, detail: Value) -> Api {
    get(api, &knowledge_routes::item(id), json!({ "kind": "concept", "concept": detail }))
}

fn calls_to(api: &Api, path: &str) -> Vec<Call> {
    api.calls.borrow().iter().filter(|call| call.path == path).cloned().collect()
}
fn calls_by(api: &Api, method: DaemonMethod) -> Vec<Call> {
    api.calls.borrow().iter().filter(|call| call.method == method).cloned().collect()
}
fn item_calls(api: &Api) -> Vec<Call> {
    api.calls.borrow().iter().filter(|call| call.path.starts_with("/api/knowledge/items/")).cloned().collect()
}
fn last_call(api: &Api) -> Call {
    api.calls.borrow().last().unwrap().clone()
}
fn body_to(api: &Api, path: &str) -> Value {
    calls_to(api, path)[0].body.clone().unwrap()
}
fn query_of(pairs: &[(&str, &str)]) -> Option<IndexMap<String, String>> {
    Some(pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect())
}

fn has_all<T: AsRef<str>>(text: &str, values: impl IntoIterator<Item = T>) {
    for value in values {
        assert!(text.contains(value.as_ref()), "missing: {}\n{text}", value.as_ref());
    }
}
fn matches(text: &str, pattern: &Regex) {
    assert!(pattern.test(text), "/{}/\n{text}", pattern.source());
}
fn no_match(text: &str, pattern: &Regex) {
    assert!(!pattern.test(text), "/{}/\n{text}", pattern.source());
}

/// `{ ...base, ...over }`.
fn with(mut base: Value, over: Value) -> Value {
    if let (Some(base), Value::Object(over)) = (base.as_object_mut(), over) {
        base.extend(over);
    }
    base
}
fn seo() -> Value {
    json!({
        "id": "kc_seo0000000", "name": "SEO", "description": "Ranking in search engines.", "color": "chart-1", "createdAt": "t", "updatedAt": "t",
        "entryCount": 40, "profiles": []
    })
}
fn ads() -> Value {
    json!({
        "id": "kc_ads0000000", "name": "Ads", "description": "Paid acquisition.", "color": "chart-2", "createdAt": "t", "updatedAt": "t",
        "entryCount": 9, "profiles": [{ "id": "p1", "name": "Growth" }]
    })
}
fn collections_response(collections: Value) -> Value {
    json!({ "collections": collections, "unfiledCount": 3, "totalEntries": 52 })
}
/// An API that answers the two collections.
fn api() -> Api {
    get(&FakeDaemonApi::new(), knowledge_routes::COLLECTIONS, collections_response(json!([seo(), ads()])))
}

const A: &str = "ke_aaaaaaaaaaaa";
const B: &str = "ke_bbbbbbbbbbbb";
const C: &str = "ke_cccccccccccc";
const D: &str = "ke_dddddddddddd";
const E: &str = "ke_eeeeeeeeeeee";

/// An entry summary with its citation.
fn meta(over: Value) -> Value {
    let base = json!({
        "id": A, "title": "Alternatives pages", "kind": "thread", "author": "Om Patel", "handle": "om_patel5", "url": null,
        "postedAt": "2026-10-11T08:00:00.000Z", "savedAt": "t", "updatedAt": "t", "savedFrom": { "by": "agent", "sessionId": "chat-0" },
        "collections": ["kc_seo0000000", "kc_ads0000000"], "contentHash": "h", "linkState": "linked",
        "snippet": "Build a page per competitor:\n\n  \"[competitor] vs [you]\" ranks fast.", "linkCount": 3
    });
    let mut entry = with(base, over);
    let cited: KnowledgeEntryMeta = json::from_value(entry.clone()).unwrap();
    entry["citation"] = json!(knowledge_citation(&cited));
    entry
}
/// The entry all the tests read.
fn entry() -> Value {
    meta(json!({}))
}
fn other(id: &str, title: &str) -> Value {
    meta(json!({ "id": id, "title": title }))
}
fn cite(entry: &Value) -> &str {
    entry["citation"].as_str().unwrap()
}
/// An entry's detail: nothing around it but `over`.
fn detail_of(entry: &Value, body: &str, over: Value) -> Value {
    with(json!({ "entry": with(entry.clone(), json!({ "body": body })), "concepts": [], "related": [], "citation": entry["citation"] }), over)
}
fn concept_of(id: &str, name: &str, r#type: &str) -> Value {
    json!({ "id": id, "name": name, "type": r#type })
}
fn tactic(id: &str, name: &str) -> Value {
    concept_of(id, name, "Tactic")
}
/// A concept without a description, aliases or attributes.
fn node(id: &str, name: &str, r#type: &str) -> Value {
    with(concept_of(id, name, r#type), json!({ "confidence": 0.9, "description": null, "aliases": [], "attributes": {} }))
}
fn entry_ids(count: usize, letter: &str) -> Vec<String> {
    (0..count).map(|i| format!("ke_{letter}{i:0width$}", width = 12 - letter.len())).collect()
}

// Search

/// knowledge_search: posts the query with the calling session; compact hits with collection names, one-line snippets and citations
#[rt::test]
async fn search_posts_the_query_and_answers_compact_hits() {
    let entry = entry();
    let concept = with(tactic("tactic-alternatives", "Alternatives pages"), json!({ "description": "Pages comparing a product with a competitor." }));
    let response = json!({
        "hits": [
            { "kind": "entry", "score": 0.9, "entry": entry },
            { "kind": "concept", "score": 0.5, "concept": concept, "entryIds": [A] }
        ],
        "searched": ["kc_seo0000000", "kc_ads0000000"]
    });
    let api = post(&api(), knowledge_routes::SEARCH, response);
    let out = ok(&api, "knowledge_search", json!({ "query": "  ranking in ChatGPT ", "collections": ["SEO", "SEO"], "limit": 5 })).await;
    let sent = json!({ "query": "ranking in ChatGPT", "sessionId": "chat-1", "collections": ["SEO"], "limit": 5 });
    assert_eq!(body_to(&api, knowledge_routes::SEARCH), sent);
    has_all(&out, ["SEO", "Ads", A, "thread", "Om Patel", "@om_patel5", "2026-10-11", "tactic-alternatives", "Alternatives pages", "Tactic"]);
    has_all(&out, ["Pages comparing a product with a competitor.", cite(&entry)]);
    assert!(out.contains(r#"Build a page per competitor: "[competitor] vs [you]" ranks fast."#), "the supplied snippet remains on one line");
    assert!(out.find(A) < out.find("tactic-alternatives"), "search rank order is preserved");
    // Never the full objects; an older daemon supplies none of the match metadata.
    no_match(&out, re!(r#""score"|savedFrom|contentHash"#));
    no_match(&out, re!(r"\bstrong\b|\bgood\b|\bweak\b|via |passage:|Showing|Next page"));
}

/// knowledge_search: nothing found says so; the limits are the contract's
#[rt::test]
async fn search_says_nothing_was_found_and_checks_the_limits() {
    let api = post(&api(), knowledge_routes::SEARCH, json!({ "hits": [], "searched": ["kc_seo0000000"] }));
    let empty = ok(&api, "knowledge_search", json!({ "query": "x" })).await;
    assert!(empty.contains("SEO"));
    assert!(!empty.contains("orquester-knowledge:entry/"));
    let inputs = [
        json!({ "query": "" }),
        json!({ "query": "   " }),
        json!({ "query": "x", "limit": KNOWLEDGE_SEARCH_MAX_LIMIT + 1 }),
        json!({ "query": "x", "limit": 0 }),
        json!({ "query": "x".repeat(KNOWLEDGE_QUERY_MAX + 1) }),
        json!({ "query": "x", "collections": ["c".repeat(65)] }),
        json!({ "query": "x", "sessionId": "other" }),
    ];
    all_invalid(&api, "knowledge_search", inputs).await;
}

// Get

/// knowledge_get: the entry whole with its citation, concepts and related entries (an older daemon); the session in the query
#[rt::test]
async fn get_answers_the_entry_whole() {
    let url = "https://x.com/om_patel5/status/1";
    let entry = meta(json!({ "url": url, "linkState": "pending" }));
    let related = meta(json!({ "id": B, "title": "Competitor pages", "handle": "hridoyreh", "author": null, "collections": ["kc_gone000000"] }));
    let body = "Line one.\nLine two.";
    let around = json!({ "concepts": [tactic("tactic-alternatives", "Alternatives pages")], "related": [related] });
    let api = serve_entry(&api(), A, detail_of(&entry, body, around));
    let out = ok(&api, "knowledge_get", json!({ "id": A })).await;
    assert_eq!(item_calls(&api)[0].query, query_of(&[("sessionId", "chat-1")]));
    has_all(&out, [cite(&entry), A, "thread", "Om Patel", "@om_patel5", "2026-10-11", "SEO", "Ads", "pending", url, "Alternatives pages", "Tactic"]);
    has_all(&out, ["tactic-alternatives", B, "@hridoyreh", "kc_gone000000", cite(&related), body]);
}

/// The first run of `c` in the text.
fn run_of(text: &str, c: char) -> String {
    text.chars().skip_while(|other| *other != c).take_while(|other| *other == c).collect()
}

/// knowledge_get: a long body is cut at 48 000 bytes on a character boundary, with the offset to read on from; from reads on
#[rt::test]
async fn get_cuts_a_long_body_and_reads_on() {
    let entry = entry();
    let api = api();
    let serve = |body: &str| {
        let around = json!({ "concepts": [tactic("tactic-alternatives", "Alternatives pages")], "similar": [], "possibleDuplicates": [] });
        serve_entry(&api, A, detail_of(&entry, body, around));
    };
    // Two bytes a character: 24 000 characters fill the window.
    serve(&"é".repeat(48_000));
    let cut = ok(&api, "knowledge_get", json!({ "id": A })).await;
    assert!(run_of(&cut, 'é') == "é".repeat(24_000));
    matches(&cut, re!(r"\bfrom=24000\b"));
    assert!(cut.len() < 60_000);
    let rest = ok(&api, "knowledge_get", json!({ "id": A, "from": 24_000 })).await;
    assert!(run_of(&rest, 'é') == "é".repeat(24_000));
    assert!(rest.contains(A) && rest.contains(cite(&entry)), "reading on keeps the entry identity and citation");
    assert!(!rest.contains("tactic-alternatives"), "reading on does not repeat the neighbouring concepts");
    let past = ok(&api, "knowledge_get", json!({ "id": A, "from": 100_000 })).await;
    matches(&past, re!(r"\bfrom=100000\b"));
    matches(&past, re!(r"\b48000\b"));
    assert!(!past.contains('é'));

    // Four bytes and two UTF-16 units a character: a window never splits a surrogate pair, at either end.
    serve(&"😀".repeat(20_000));
    let emoji = ok(&api, "knowledge_get", json!({ "id": A })).await;
    assert!(run_of(&emoji, '😀') == "😀".repeat(12_000));
    matches(&emoji, re!(r"\bfrom=24000\b"));
    let odd = ok(&api, "knowledge_get", json!({ "id": A, "from": 24_001 })).await;
    assert!(run_of(&odd, '😀') == "😀".repeat(8_000), "a start inside a pair moves back to the pair");
    no_match(&odd, re!(r"\bfrom=\d+"));
    // A half pair would have become U+FFFD here.
    assert!(!emoji.contains('\u{fffd}') && !odd.contains('\u{fffd}'), "no lone surrogate");
}

/// knowledge_get: a concept — description, entries, links; a hidden or unknown id is the daemon's refusal
#[rt::test]
async fn get_answers_a_concept_or_the_daemons_refusal() {
    let concept = with(
        tactic("tactic-alternatives", "Alternatives pages"),
        json!({
            "confidence": 0.912, "description": "Comparison pages.", "aliases": ["vs pages"],
            "attributes": { "channel": { "value": "SEO", "confidence": 0.8 } }
        }),
    );
    let edge = json!({ "id": "e1", "type": "uses", "from": "tactic-alternatives", "to": "tool-ahrefs", "confidence": 0.7 });
    let detail = json!({
        "concept": concept, "collections": ["kc_seo0000000"], "entries": [entry()],
        "neighbors": [{ "edge": edge, "concept": concept_of("tool-ahrefs", "Ahrefs", "Tool") }]
    });
    let api = serve_concept(&api(), "tactic-alternatives", detail);
    api.on(DaemonMethod::Get, &knowledge_routes::item("ke_hidden00000"), refused(404, "KNOWLEDGE_NOT_FOUND", "No such entry."));
    let out = ok(&api, "knowledge_get", json!({ "id": "tactic-alternatives" })).await;
    has_all(&out, ["tactic-alternatives", "Alternatives pages", "Tactic", "0.91", "SEO", "vs pages", "Comparison pages.", "channel", A, "uses"]);
    has_all(&out, ["Ahrefs", "Tool", "tool-ahrefs"]);
    assert_eq!(error(&api, "knowledge_get", json!({ "id": "ke_hidden00000" })).await, refusal("KNOWLEDGE_NOT_FOUND", "No such entry."));
}

/// knowledge_get: a concept's summary and each entry's position, attributed and cited; with a summary, no one-sided extracted description
#[rt::test]
async fn get_answers_a_concepts_summary_and_positions() {
    let id = "tactic-tiktok-account-warmup";
    let description = "Scroll, then post the first video after 1–2 days.";
    let concept = with(node(id, "TikTok account warm-up", "Tactic"), json!({ "description": description }));
    let plain = json!({ "concept": concept, "collections": ["kc_seo0000000"], "entries": [entry()], "neighbors": [] });
    let summary = json!({
        "text": "Using a new TikTok account like a real user for a while before posting.",
        "positions": [
            { "entryId": A, "title": "Alternatives pages", "author": "Om Patel", "claim": "Post the first video after 1–2 days." },
            { "entryId": B, "title": "Don't use NordVPN", "author": null, "claim": "Warm up for 3–5 days." }
        ]
    });
    let served = serve_concept(&api(), id, with(plain.clone(), json!({ "summary": summary })));
    let out = ok(&served, "knowledge_get", json!({ "id": id })).await;
    has_all(&out, ["\nSummary: Using a new TikTok account like a real user for a while before posting.\nPositions:\n"]);
    // An entry the detail lists cites as it does; another by its id.
    has_all(&out, [format!("- Om Patel: Post the first video after 1–2 days. {}", cite(&entry()))]);
    has_all(&out, [format!("- unknown author: Warm up for 3–5 days. [Don't use NordVPN](orquester-knowledge:entry/{B})")]);
    // myKG's description (one entry's claim, stated as the concept's) is left out: that entry's position says it.
    assert!(!out.contains(description) && !out.contains("Extracted description"), "{out}");
    // Without a summary (an older daemon, or not written yet): the description as before.
    let before = ok(&serve_concept(&api(), id, plain), "knowledge_get", json!({ "id": id })).await;
    assert!(!before.contains("Summary:") && !before.contains("Extracted description"));
    assert!(before.contains(&format!("\n{description}")));
}

/// knowledge_get: a concept's family — the question, its summary, the other members and every member entry's position
#[rt::test]
async fn get_answers_a_concepts_family() {
    let id = "tactic-warm-3";
    let family = json!({
        "id": "family-0123456789ab",
        "name": "Warm-up length before the first post",
        "concepts": [
            tactic("tactic-warm-48", "Warm up the account for 48 hours before posting"),
            tactic(id, "Warm up each account for 3 days"),
            tactic("tactic-warm-57", "Warm up the TikTok account for 5-7 days")
        ]
    });
    let summary = json!({
        "text": "How long a new account is used like a real user's before it posts.",
        "positions": [
            { "entryId": A, "title": "Alternatives pages", "author": "jason", "claim": "Warm up for 48 hours." },
            { "entryId": C, "title": "US TikTok from Italy", "author": "Emanuele Totaro", "claim": "Warm up for 5–7 days." }
        ]
    });
    let concept = node(id, "Warm up each account for 3 days", "Tactic");
    let detail = json!({ "concept": concept, "collections": ["kc_seo0000000"], "entries": [entry()], "neighbors": [] });
    let read = async |detail: Value| ok(&serve_concept(&api(), id, detail), "knowledge_get", json!({ "id": id })).await;
    let out = read(with(detail.clone(), json!({ "family": with(family.clone(), json!({ "summary": summary })) }))).await;
    has_all(&out, [
        "\nFamily: Warm-up length before the first post — How long a new account is used like a real user's before it posts.\n".to_owned(),
        "\nFamily members: Warm up the account for 48 hours before posting (Tactic) [tactic-warm-48], Warm up the TikTok account for 5-7 days (Tactic) [tactic-warm-57]\n"
            .to_owned(),
        format!(
            "\nFamily positions:\n- jason: Warm up for 48 hours. {}\n- Emanuele Totaro: Warm up for 5–7 days. [US TikTok from Italy · Emanuele Totaro](orquester-knowledge:entry/{C})",
            cite(&entry())
        ),
    ]);
    // Before it is written (or for a caller who may not read it): the family under its fallback name, no summary.
    let unnamed = with(family, json!({ "name": "Concepts answering the same question" }));
    let bare = read(with(detail.clone(), json!({ "family": unnamed }))).await;
    assert!(bare.contains("\nFamily: Concepts answering the same question\nFamily members: "), "{bare}");
    assert!(!bare.contains("Family positions"));
    // An older daemon: no family line.
    assert!(!read(detail).await.contains("Family"));
}

/// knowledge_get: every summary and family position, in the daemon's order, compact when reading several (at most 20)
#[rt::test]
async fn get_answers_every_position_compact_when_reading_several() {
    let positions = |count: usize, letter: &str| -> Vec<Value> {
        let position = |(i, id): (usize, String)| {
            json!({ "entryId": id, "title": format!("Guide {i}"), "author": format!("Author {i}"), "claim": format!("Warm up for {} days.", i + 1) })
        };
        entry_ids(count, letter).into_iter().enumerate().map(position).collect()
    };
    let (warm_id, vpn_id) = ("tactic-warm-48", "tool-nordvpn");
    let warm = node(warm_id, "Warm up the account for 48 hours before posting", "Tactic");
    let vpn = node(vpn_id, "NordVPN", "Tool");
    let detail = |concept: &Value, over: Value| with(json!({ "concept": concept, "collections": [], "entries": [entry()], "neighbors": [] }), over);
    // Ten family positions (the daemon puts the entry behind this concept first) and six summary positions.
    let family = |summary: Value| {
        let concepts = json!([warm, tactic("tactic-warm-57", "Warm up for 5-7 days")]);
        json!({ "family": { "id": "family-0123456789ab", "name": "Account warm-up before first post", "concepts": concepts, "summary": summary } })
    };
    let ten = family(json!({ "text": "How long to warm up.", "positions": positions(10, "f") }));
    let api_ = serve_concept(&api(), warm_id, detail(&warm, ten));
    serve_concept(&api_, vpn_id, detail(&vpn, json!({ "summary": { "text": "A commercial VPN.", "positions": positions(6, "s") } })));
    // Reading several: one compact line per position (author, entry id, claim), none behind "+N more".
    let several = ok(&api_, "knowledge_get", json!({ "ids": [warm_id, vpn_id] })).await;
    let block = |head: &str| -> Vec<String> {
        let after = several.split(head).nth(1).unwrap().split("\nEntries").next().unwrap();
        after.split('\n').map(str::to_owned).collect()
    };
    let lines = |count: usize, letter: &str| -> Vec<String> {
        entry_ids(count, letter).iter().enumerate().map(|(i, id)| format!("- Author {i} [{id}]: Warm up for {} days.", i + 1)).collect()
    };
    assert_eq!(block("\nFamily positions:\n"), lines(10, "f"));
    assert_eq!(block("\nPositions:\n"), lines(6, "s"));
    // Reading one: each with its citation.
    let one = ok(&api_, "knowledge_get", json!({ "id": warm_id })).await;
    let first = &entry_ids(10, "f")[0];
    has_all(&one, [format!("\nFamily positions:\n- Author 0: Warm up for 1 days. [Guide 0 · Author 0](orquester-knowledge:entry/{first})\n")]);
    let shown = |text: &str| text.split('\n').filter(|line| line.starts_with("- Author ")).count();
    assert_eq!(shown(&one), 10);
    // More than 20: the first 20, then how many more.
    let many = serve_concept(&api(), warm_id, detail(&warm, family(json!({ "text": "x", "positions": positions(23, "m") }))));
    let capped = ok(&many, "knowledge_get", json!({ "id": warm_id })).await;
    assert_eq!(shown(&capped), 20);
    assert!(capped.contains("- Author 19: ") && !capped.contains("- Author 20: ") && capped.contains("\n+3 more\n"), "{capped}");
}

// Save, update, delete, merge

/// knowledge_save: one call, many items, the session named, handles without @; no card, even while planning
#[rt::test]
async fn save_posts_many_items_in_one_call() {
    let old = format!("[Old](orquester-knowledge:entry/{B})");
    let entry = entry();
    let new = json!({ "name": "AI search", "description": "Getting cited by AI engines." });
    let created = with(new.clone(), json!({ "id": "kc_new0000000", "color": "chart-3", "createdAt": "t", "updatedAt": "t" }));
    let saved = json!({
        "results": [
            {
                "entryId": A, "status": "saved", "title": "Alternatives pages", "collections": ["kc_seo0000000", "kc_new0000000"],
                "citation": cite(&entry)
            },
            { "entryId": B, "status": "duplicate", "title": "Old", "collections": ["kc_ads0000000"], "citation": old }
        ],
        "createdCollections": [created],
        "linking": "queued"
    });
    let api = post(&api(), knowledge_routes::SAVE, saved);
    let item = json!({
        "body": "Build a page per competitor.", "title": "Alternatives pages", "kind": "thread", "author": "Om Patel", "postedAt": "2026-10-11"
    });
    let second = json!({ "body": "Old text", "collections": ["Ads"] });
    let first = with(item.clone(), json!({ "handle": "@om_patel5", "collections": ["SEO", "AI search", "SEO"] }));
    let args = json!({ "entries": [first, second], "newCollections": [new] });
    for who in [caller(), planning(), workflow_owned()] {
        let result = run_by(&api, "knowledge_save", args.clone(), ToolCaller::Thread(who)).await;
        let out = text_of(&result);
        assert_eq!(result.is_error, None, "{out}");
        assert_eq!(result.structured_content, None, "a text result: no toolApproval reference, no card");
        has_all(&out, [A, B, "SEO", "AI search", "Ads", "queued", cite(&entry), &old]);
        matches(&out, re!(r"already saved[^\n]*ke_bbbbbbbbbbbb"));
    }
    let sent = with(item, json!({ "handle": "om_patel5", "collections": ["SEO", "AI search"] }));
    assert_eq!(body_to(&api, knowledge_routes::SAVE), json!({ "entries": [sent, second], "sessionId": "chat-1", "newCollections": [new] }));
}

/// knowledge_save: inputs mirror the contract — at least one collection, body and count caps, strict items; the daemon's refusals pass through
#[rt::test]
async fn save_checks_its_inputs_and_passes_refusals_through() {
    let off = "The Knowledge Graph plugin is off.";
    let api = api().on(DaemonMethod::Post, knowledge_routes::SAVE, refused(403, "KNOWLEDGE_DISABLED", off));
    let item = json!({ "body": "text", "collections": ["SEO"] });
    let one = |over: Value| json!({ "entries": [with(item.clone(), over)] });
    let inputs = [
        json!({ "entries": [] }),
        one(json!({ "collections": [] })),
        json!({ "entries": [{ "body": "text" }] }),
        one(json!({ "body": "" })),
        one(json!({ "body": "   " })),
        one(json!({ "body": "x".repeat(KNOWLEDGE_ENTRY_MAX_BYTES + 1) })),
        json!({ "entries": vec![item.clone(); KNOWLEDGE_SAVE_MAX_ENTRIES + 1] }),
        one(json!({ "title": "t".repeat(201) })),
        // The store's own limits: one field over them would refuse the whole batch at the daemon.
        one(json!({ "kind": "k".repeat(KNOWLEDGE_KIND_MAX + 1) })),
        one(json!({ "author": "a".repeat(KNOWLEDGE_AUTHOR_MAX + 1) })),
        one(json!({ "handle": "h".repeat(KNOWLEDGE_HANDLE_MAX + 1) })),
        one(json!({ "url": format!("https://x.com/{}", "u".repeat(KNOWLEDGE_URL_MAX)) })),
        one(json!({ "tags": ["x"] })),
        json!({ "entries": [item], "newCollections": [{ "name": "New" }] }),
        json!({ "entries": [item], "newCollections": [{ "name": "n".repeat(61), "description": "d" }] }),
    ];
    all_invalid(&api, "knowledge_save", inputs).await;
    assert_eq!(error(&api, "knowledge_save", json!({ "entries": [item] })).await, refusal("KNOWLEDGE_DISABLED", off));
}

/// knowledge_update: PATCHes only the fields passed (null clears, no @, collections once), names the session, answers what changed and the citation; no card
#[rt::test]
async fn update_patches_only_the_fields_passed() {
    let entry = meta(json!({ "title": "Playbook v2", "author": null, "handle": null, "linkState": "pending" }));
    let patched = answer(200, detail_of(&entry, "Organic only.", json!({})));
    let api = api().on(DaemonMethod::Patch, &knowledge_routes::entry(A), patched);
    let args = json!({
        "id": A, "title": " Playbook v2 ", "body": "Organic only.", "author": null, "handle": "@@claude", "url": null,
        "collections": ["SEO", "Ads", "SEO"]
    });
    for who in [caller(), workflow_owned()] {
        let result = run_by(&api, "knowledge_update", args.clone(), ToolCaller::Thread(who)).await;
        let out = text_of(&result);
        assert_eq!(result.is_error, None, "{out}");
        assert_eq!(result.structured_content, None, "a text result: no card");
        for field in ["title", "body", "author", "handle", "url", "collections"] {
            matches(&out, &Regex::new(&format!(r"\b{field}\b"), "i").unwrap());
        }
        has_all(&out, [A, "SEO", "Ads", "pending", "Playbook v2", cite(&entry)]);
        assert!(!out.contains("Organic only."), "the body is not echoed back");
    }
    let patch = &calls_by(&api, DaemonMethod::Patch)[0];
    assert_eq!(patch.query, query_of(&[("sessionId", "chat-1")]));
    let sent = json!({ "title": "Playbook v2", "body": "Organic only.", "author": null, "handle": "claude", "url": null, "collections": ["SEO", "Ads"] });
    assert_eq!(patch.body, Some(sent));
}

/// knowledge_update: an id, at least one change and the save limits; the daemon's refusals pass through
#[rt::test]
async fn update_checks_its_inputs_and_passes_refusals_through() {
    let hidden = "ke_hidden000000";
    let api = api().on(DaemonMethod::Patch, &knowledge_routes::entry(hidden), refused(404, "KNOWLEDGE_NOT_FOUND", "No such entry."));
    let inputs = [
        json!({ "title": "t" }),
        json!({ "id": "kc_seo0000000", "title": "t" }),
        json!({ "id": A }),
        json!({ "id": A, "collections": [] }),
        json!({ "id": A, "body": "   " }),
        json!({ "id": A, "body": "x".repeat(KNOWLEDGE_ENTRY_MAX_BYTES + 1) }),
        json!({ "id": A, "title": null }),
        json!({ "id": A, "kind": "k".repeat(KNOWLEDGE_KIND_MAX + 1) }),
        json!({ "id": A, "tags": ["x"] }),
    ];
    all_invalid(&api, "knowledge_update", inputs).await;
    assert_eq!(calls_by(&api, DaemonMethod::Patch), [], "nothing invalid reaches the daemon");
    let not_found = error(&api, "knowledge_update", json!({ "id": hidden, "title": "t" })).await;
    assert_eq!(not_found, refusal("KNOWLEDGE_NOT_FOUND", "No such entry."));
}

/// knowledge_delete: reads then deletes each id once, with the session; reports each deleted or not; nothing deleted is the daemon's refusal
#[rt::test]
async fn delete_reads_then_deletes_each_id_once() {
    let hidden = "ke_hidden000000";
    let (found_path, hidden_path) = (knowledge_routes::entry(A), knowledge_routes::entry(hidden));
    let api = get(&FakeDaemonApi::new(), &found_path, detail_of(&other(A, "Old playbook"), "b", json!({})))
        .on(DaemonMethod::Get, &hidden_path, refused(404, "KNOWLEDGE_NOT_FOUND", "No such entry."))
        .on(DaemonMethod::Delete, &found_path, answer(204, Value::Null));
    let result = run(&api, "knowledge_delete", json!({ "ids": [A, hidden, A] })).await;
    let out = text_of(&result);
    assert_eq!(result.is_error, None, "{out}");
    assert_eq!(result.structured_content, None, "a text result: no card");
    matches(&out, re!(r"\bdeleted\b[^\n]*ke_aaaaaaaaaaaa[^\n]*Old playbook"));
    matches(&out, re!(r"\bnot deleted\b[^\n]*ke_hidden000000[^\n]*No such entry"));
    let session = query_of(&[("sessionId", "chat-1")]);
    let calls: Vec<_> = api.calls.borrow().iter().map(|call| (call.method, call.path.clone(), call.query.clone())).collect();
    let expected = [
        (DaemonMethod::Get, found_path.clone(), session.clone()),
        (DaemonMethod::Delete, found_path, session.clone()),
        (DaemonMethod::Get, hidden_path, session),
    ];
    assert_eq!(calls, expected, "a hidden entry is never deleted, and a repeated id is deleted once");

    assert_eq!(error(&api, "knowledge_delete", json!({ "ids": [hidden] })).await, refusal("KNOWLEDGE_NOT_FOUND", "No such entry."));
    let inputs = [json!({ "ids": [] }), json!({ "ids": ["nope"] }), json!({ "ids": vec![A; 51] }), json!({ "id": A })];
    all_invalid(&api, "knowledge_delete", inputs).await;
}

/// knowledge_merge: one POST with the session, ids once each; answers the kept entry, its citation and what was deleted; no card
#[rt::test]
async fn merge_is_one_post() {
    let entry = meta(json!({ "linkState": "pending" }));
    let merged = json!({ "kept": detail_of(&entry, "Combined.", json!({})), "deleted": [B, C] });
    let api = post(&api(), knowledge_routes::ENTRIES_MERGE, merged);
    let args = json!({ "ids": [A, B, A, C], "keep": A, "title": " Alternatives pages ", "body": "Combined." });
    let result = run(&api, "knowledge_merge", args).await;
    let out = text_of(&result);
    assert_eq!(result.is_error, None, "{out}");
    assert_eq!(result.structured_content, None, "a text result: no card");
    has_all(&out, [A, "Alternatives pages", cite(&entry), B, C, "SEO", "Ads", "pending"]);
    matches(&out, re!(r"\b(?:deleted|removed)\b", "i"));
    // The deleted entries are not offered as citations.
    no_match(&out, re!(r"orquester-knowledge:entry\/ke_[bc]{12}"));
    let posts = calls_by(&api, DaemonMethod::Post);
    assert_eq!(posts.len(), 1, "merge is one atomic request");
    let sent = json!({ "ids": [A, B, C], "sessionId": "chat-1", "keep": A, "title": "Alternatives pages", "body": "Combined." });
    assert_eq!(posts[0].body, Some(sent));
    run(&api, "knowledge_merge", json!({ "ids": [A, B] })).await;
    let bare = calls_by(&api, DaemonMethod::Post).pop().unwrap().body;
    assert_eq!(bare, Some(json!({ "ids": [A, B], "sessionId": "chat-1" })), "no keep: the daemon's rule");
}

/// knowledge_merge: 2..10 distinct entry ids, keep among them, the save limits; the daemon's refusals pass through
#[rt::test]
async fn merge_checks_its_inputs_and_passes_refusals_through() {
    let message = "No such entry: ke_hidden000000.";
    let api = api().on(DaemonMethod::Post, knowledge_routes::ENTRIES_MERGE, refused(404, "KNOWLEDGE_NOT_FOUND", message));
    let inputs = [
        json!({ "ids": [A] }),
        json!({ "ids": [A, A] }),
        json!({ "ids": entry_ids(11, "") }),
        json!({ "ids": [A, "nope"] }),
        json!({ "ids": [A, B], "keep": C }),
        json!({ "ids": [A, B], "body": "   " }),
        json!({ "ids": [A, B], "title": "t".repeat(KNOWLEDGE_TITLE_MAX + 1) }),
        json!({ "ids": [A, B], "collections": ["SEO"] }),
    ];
    all_invalid(&api, "knowledge_merge", inputs).await;
    assert_eq!(calls_by(&api, DaemonMethod::Post), [], "nothing invalid reaches the daemon");
    let hidden = error(&api, "knowledge_merge", json!({ "ids": [A, "ke_hidden000000"] })).await;
    assert_eq!(hidden, refusal("KNOWLEDGE_NOT_FOUND", message));
}

/// knowledge_collections: every collection by name, count and description
#[rt::test]
async fn collections_answers_each_by_name_count_and_description() {
    let api = api();
    let out = ok(&api, "knowledge_collections", json!({})).await;
    matches(&out, re!(r"SEO\D*40\b\D*Ranking in search engines\."));
    matches(&out, re!(r"Ads\D*9\b\D*Paid acquisition\."));
    matches(&out, re!(r"52\b\D*entries", "i"));
    matches(&out, re!(r"3\b\D*unfiled", "i"));
    get(&api, knowledge_routes::COLLECTIONS, json!({ "collections": [], "unfiledCount": 0, "totalEntries": 0 }));
    matches(&ok(&api, "knowledge_collections", json!({})).await, re!(r"0\b\D*collections", "i"));
}

// Worker tools

fn next_task(task: &KnowledgeWorkerTask) -> Value {
    json!({ "kind": "task", "task": json::to_value(task) })
}
fn accepted(task: &KnowledgeWorkerTask) -> Value {
    json!({ "accepted": true, "next": next_task(task) })
}

/// worker tools: next task (instructions once, then a pointer), submit returns the next one; an invalid answer is refused to be redone
#[rt::test]
async fn a_worker_takes_and_answers_tasks() {
    let second = KnowledgeWorkerTask {
        task_id: "t2".into(),
        step: "pass2".into(),
        instructions: None,
        same_instructions_as: Some("t1".into()),
        input: "Author: Om Patel\nAlternatives pages\n…".into(),
        max_tokens: 4000,
        remaining: 5,
    };
    let instructions = "Extract concepts as JSON.";
    let first =
        KnowledgeWorkerTask { task_id: "t1".into(), instructions: Some(instructions.into()), same_instructions_as: None, ..second.clone() };
    let accept = accepted(&second);
    let api = post(&FakeDaemonApi::new(), knowledge_routes::WORKER_NEXT, next_task(&first)).on_fn(
        DaemonMethod::Post,
        knowledge_routes::WORKER_SUBMIT,
        move |call| {
            let json = call.body.as_ref().is_some_and(|body| body["answer"].as_str().unwrap().starts_with('{'));
            let refuse = json!({ "accepted": false, "error": "Unexpected token 'n' at position 0." });
            Ok(answer(200, if json { accept.clone() } else { refuse }))
        },
    );
    let out = ok(&api, "knowledge_worker_next_task", json!({})).await;
    assert_eq!(last_call(&api).path, knowledge_routes::WORKER_NEXT);
    assert_eq!(last_call(&api).body, Some(json!({ "sessionId": "chat-1" })));
    has_all(&out, ["t1", "pass2", "4000", "5", instructions, &first.input, "knowledge_worker_submit"]);

    let next = ok(&api, "knowledge_worker_submit", json!({ "taskId": "t1", "answer": "{\"nodes\": []}" })).await;
    assert_eq!(last_call(&api).body, Some(json!({ "sessionId": "chat-1", "taskId": "t1", "answer": "{\"nodes\": []}" })));
    has_all(&next, ["t2", "pass2", "t1", &second.input]);
    assert!(!next.contains(instructions), "unchanged instructions are referenced rather than repeated");

    let (code, message) = error(&api, "knowledge_worker_submit", json!({ "taskId": "t2", "answer": "nodes: []" })).await;
    assert_eq!(code, "KNOWLEDGE_INVALID");
    // The broker reason is preserved.
    has_all(&message, ["t2", "Unexpected token 'n' at position 0."]);

    post(&api, knowledge_routes::WORKER_NEXT, json!({ "kind": "done", "reason": "session-budget" }));
    let done = ok(&api, "knowledge_worker_next_task", json!({})).await;
    assert!(done.contains("session-budget"));
    // No active task is returned after the session budget ends.
    no_match(&done, re!(r"\bt[12]\b"));
}

/// worker tools: a chat that is no worker gets the daemon's KNOWLEDGE_NOT_A_WORKER as a clean error
#[rt::test]
async fn a_chat_that_is_no_worker_is_refused() {
    let refuse = refused(403, "KNOWLEDGE_NOT_A_WORKER", "Only the plugin's indexing sessions take tasks.");
    let api = FakeDaemonApi::new().on(DaemonMethod::Post, knowledge_routes::WORKER_NEXT, refuse);
    assert_eq!(error(&api, "knowledge_worker_next_task", json!({})).await.0, "KNOWLEDGE_NOT_A_WORKER");
    let inputs = [json!({ "taskId": "", "answer": "{}" }), json!({ "taskId": "t", "answer": "" }), json!({ "taskId": "t" })];
    all_invalid(&api, "knowledge_worker_submit", inputs).await;
}

// Worker tasks in parts

fn task_id() -> String {
    "f".repeat(64)
}
/// Name-normalization input as myKG writes it: one numbered name per line (about 75 bytes each).
fn name_list(bytes: usize) -> String {
    let mut lines = Vec::new();
    let (mut i, mut size) = (0, 0);
    while size < bytes {
        let line = format!("{i}. \"Warm-up routine {i} for a new TikTok account\" — \"café ≤ 48 h\"");
        size += line.len() + 1;
        lines.push(line);
        i += 1;
    }
    lines.join("\n")
}
const MERGE_NAMES: &str = r#"Merge names that mean the same thing. Answer {"groups": [...]}."#;
fn worker_task(input: String) -> KnowledgeWorkerTask {
    KnowledgeWorkerTask {
        task_id: task_id(),
        step: "normalize_names".into(),
        instructions: Some(MERGE_NAMES.into()),
        same_instructions_as: None,
        input,
        max_tokens: 32000,
        remaining: 41,
    }
}
/// The size the CLI measures: the result's text, serialized.
fn assert_fits(text: &str, what: &str) {
    let size = knowledge_worker_text_size(text);
    assert!(size <= KNOWLEDGE_WORKER_RESULT_MAX, "{what}: {size}");
}
fn body_of(task: &KnowledgeWorkerTask) -> String {
    let instructions = match (&task.instructions, &task.same_instructions_as) {
        (Some(instructions), _) => format!("Instructions:\n{instructions}"),
        (None, same) => format!("Instructions: the same as task {}.", same.as_deref().unwrap_or("null")),
    };
    format!("{instructions}\n\nInput:\n{}", task.input)
}

/// Reads every part of the task in `first` through the tool, checking each result's budget; answers the body rebuilt and the parts' texts.
async fn read_parts(api: &Api, first: &str, task_id: &str) -> (String, Vec<String>) {
    let Some(head) = re!(r"\nThis task is in (\d+) parts\. Part 1 of \1:\n\n").exec(first) else {
        panic!("{}", str16::slice(first, 0, 400));
    };
    let parts: usize = head.str(1).parse().unwrap();
    let mut texts = vec![first.to_owned()];
    for part in 2..=parts {
        let text = ok(api, "knowledge_worker_next_task", json!({ "taskId": task_id, "part": part })).await;
        assert_fits(&text, &format!("part {part}"));
        texts.push(text);
    }
    let mut body = String::new();
    for (i, text) in texts.iter().enumerate() {
        let part = i + 1;
        let head = format!("Part {part} of {parts}:\n\n");
        let start = text.find(&head).unwrap() + head.len();
        let end = text.rfind(&format!("\n\nEnd of part {part} of {parts}")).unwrap();
        assert!(end > start, "part {part} framed");
        let mid_line = i > 0 && texts[i - 1].contains(&format!("(it stops mid-line: part {part} continues that line)"));
        if i > 0 && !mid_line {
            body.push('\n');
        }
        body.push_str(&text[start..end]);
    }
    (body, texts)
}

/// worker tools: a task under the result budget is one result, exactly as before (no part line)
#[rt::test]
async fn a_task_under_the_budget_is_one_result() {
    let task = KnowledgeWorkerTask { remaining: 3, ..worker_task(name_list(30_000)) };
    let api = post(&FakeDaemonApi::new(), knowledge_routes::WORKER_NEXT, next_task(&task));
    let out = ok(&api, "knowledge_worker_next_task", json!({})).await;
    let id = task_id();
    let expected = format!(
        "Task {id} · step normalize_names · answer ≤ 32000 tokens · 3 more waiting\nInstructions:\n{MERGE_NAMES}\n\nInput:\n{}\n\nReply with knowledge_worker_submit: taskId \"{id}\" and the answer — only the JSON text the instructions ask for.",
        task.input
    );
    assert_eq!(out, expected);
    no_match(&out, re!(r"\bparts?\b", "i"));
}

/// worker tools: a task over the result budget comes in parts under it; the parts are read through taskId and part, in order, from the task the chat
/// holds, and rebuild it exactly
#[rt::test]
async fn a_task_over_the_budget_comes_in_parts() {
    let task = worker_task(name_list(75_000));
    let id = task_id();
    let api = post(&FakeDaemonApi::new(), knowledge_routes::WORKER_NEXT, next_task(&task));
    let out = ok(&api, "knowledge_worker_next_task", json!({})).await;
    assert_fits(&out, "part 1");
    let head = format!("Task {id} · step normalize_names · answer ≤ 32000 tokens · 41 more waiting\nThis task is in ");
    assert!(out.starts_with(&head), "{}", str16::slice(&out, 0, 200));
    let (body, texts) = read_parts(&api, &out, &id).await;
    let parts = texts.len();
    assert!(parts >= 2, "{parts} parts");
    has_all(&out, [format!(
        "Call knowledge_worker_next_task with {{\"taskId\": \"{id}\", \"part\": 2}}, and so on until you have all {parts} parts; only then answer the whole task with knowledge_worker_submit"
    )]);
    assert!(body == body_of(&task), "the parts are the task's instructions and input, cut at line breaks");
    has_all(&texts[parts - 1], [format!(
        "End of part {parts} of {parts}: you now have the whole task. Answer it with knowledge_worker_submit: taskId \"{id}\""
    )]);
    let bodies: Vec<_> = api.calls.borrow().iter().map(|call| call.body.clone().unwrap()).collect();
    assert_eq!(bodies[0], json!({ "sessionId": "chat-1" }), "the first call asks for the next task");
    assert!(bodies[1..].iter().all(|body| *body == json!({ "sessionId": "chat-1", "taskId": id })), "a part reads the held task again");
    // Asking for part 1 by id answers the same text as the first call.
    assert!(ok(&api, "knowledge_worker_next_task", json!({ "taskId": id, "part": 1 })).await == out);
    assert!(ok(&api, "knowledge_worker_next_task", json!({ "taskId": id })).await == out, "no part: part 1");

    // The answer to a task in parts is submitted once, and a next task in parts comes as its first part.
    let next = KnowledgeWorkerTask { instructions: None, same_instructions_as: Some("t0".into()), ..task };
    post(&api, knowledge_routes::WORKER_SUBMIT, accepted(&next));
    let submitted = ok(&api, "knowledge_worker_submit", json!({ "taskId": id, "answer": "{\"groups\": []}" })).await;
    assert!(submitted.starts_with(&format!("Accepted.\nTask {id}")) && submitted.contains("Part 1 of "));
    assert_fits(&submitted, "after submit");
}

/// worker tools: a part of a task the chat does not hold, a part out of range, or a part without its task is refused, and only a held task is read
#[rt::test]
async fn a_part_that_cannot_be_read_is_refused() {
    let id = task_id();
    let next = next_task(&worker_task(name_list(75_000)));
    let held = id.clone();
    let api = FakeDaemonApi::new().on_fn(DaemonMethod::Post, knowledge_routes::WORKER_NEXT, move |call| {
        let asked = call.body.as_ref().and_then(|body| body["taskId"].as_str()).unwrap_or("undefined");
        if asked == held {
            return Ok(answer(200, next.clone()));
        }
        Ok(refused(400, "KNOWLEDGE_INVALID", &format!("You do not hold task \"{asked}\", so it has no parts to read.")))
    });
    let first = ok(&api, "knowledge_worker_next_task", json!({ "taskId": id })).await;
    let parts: usize = re!(r"This task is in (\d+) parts").exec(&first).unwrap().str(1).parse().unwrap();
    let calls = api.calls.borrow().len();
    let no_task = error(&api, "knowledge_worker_next_task", json!({ "part": 2 })).await;
    assert_eq!(no_task, refusal("INVALID_ARGUMENT", "A part needs the taskId of the task it belongs to."));
    let parts_of = |part: Value| json!({ "taskId": id, "part": part });
    all_invalid(&api, "knowledge_worker_next_task", [json!(0), json!(-1), json!(1.5)].map(parts_of)).await;
    assert_eq!(api.calls.borrow().len(), calls, "nothing invalid reaches the daemon");
    let beyond = error(&api, "knowledge_worker_next_task", parts_of(json!(parts + 1))).await;
    assert_eq!(beyond, refusal("INVALID_ARGUMENT", &format!("Task {id} has {parts} parts: ask for a part from 1 to {parts}.")));
    let not_held = error(&api, "knowledge_worker_next_task", json!({ "taskId": "other", "part": 2 })).await;
    assert_eq!(not_held, refusal("KNOWLEDGE_INVALID", "You do not hold task \"other\", so it has no parts to read."));
    // A task in one part has only part 1.
    post(&api, knowledge_routes::WORKER_NEXT, next_task(&worker_task("x".into())));
    let (_, message) = error(&api, "knowledge_worker_next_task", parts_of(json!(2))).await;
    has_all(&message, ["has 1 part: it is not in parts, ask for part 1."]);
    // The run ended while the chat read its parts: it is told to stop.
    post(&api, knowledge_routes::WORKER_NEXT, json!({ "kind": "done", "reason": "run-finished" }));
    assert_eq!(ok(&api, "knowledge_worker_next_task", parts_of(json!(2))).await, "No task (run-finished). End your turn now.");
}

/// worker tools: no result exceeds the budget, whatever the task's size, characters or lines
#[rt::test]
async fn no_result_is_over_the_budget() {
    let long = |bytes: usize| "Pass 2 document with no line break at all, 中文 and 😀 emoji, \"quoted\" \\ back\tslash. ".repeat(bytes.div_ceil(90));
    let inputs = [
        name_list(10_000),
        name_list(49_500),
        name_list(52_000),
        name_list(75_000),
        long(50_000),
        long(130_000),
        format!("{}\n{}", "\u{1}".repeat(9_000), "😀".repeat(12_000)),
    ];
    for (i, input) in inputs.iter().enumerate() {
        for instructions in [Some("I".repeat(6_000)), None] {
            let same = instructions.is_none().then(|| "t0".to_owned());
            let id = str16::pad_end(&format!("task-{i}"), 200, "0");
            let task = KnowledgeWorkerTask { task_id: id.clone(), instructions, same_instructions_as: same, ..worker_task(input.clone()) };
            let api = post(&FakeDaemonApi::new(), knowledge_routes::WORKER_NEXT, next_task(&task));
            post(&api, knowledge_routes::WORKER_SUBMIT, accepted(&task));
            let first = ok(&api, "knowledge_worker_next_task", json!({})).await;
            assert_fits(&first, &format!("input {i}"));
            let submitted = ok(&api, "knowledge_worker_submit", json!({ "taskId": id, "answer": "{}" })).await;
            assert_fits(&submitted, &format!("input {i} after submit"));
            if knowledge_worker_text_size(&body_of(&task)) <= KNOWLEDGE_WORKER_PART_MAX {
                assert!(!first.contains("This task is in"), "input {i}: one result");
                continue;
            }
            let (body, _) = read_parts(&api, &first, &id).await;
            assert!(body == body_of(&task), "input {i}: rebuilt");
        }
    }
}

/// splitWorkerText: parts within the size, cut at line breaks, a longer line at a character boundary (never inside a surrogate pair)
#[test]
fn a_task_is_split_at_line_breaks_and_character_boundaries() {
    let split = |text: &str, max: usize| -> Vec<(String, bool)> {
        split_worker_text(text, max).into_iter().map(|WorkerTaskPart { text, mid_line }| (text, mid_line)).collect()
    };
    let part = |text: &str, mid_line: bool| (text.to_owned(), mid_line);
    assert_eq!(split("", 10), [part("", false)]);
    assert_eq!(split("aaa\nbbb\nccc", 8), [part("aaa\nbbb", false), part("ccc", false)]);
    let long = [part("aa", false), part("bbbbbb", true), part("bbbbbb", true), part("b\nc", false)];
    assert_eq!(split("aa\nbbbbbbbbbbbbb\nc", 6), long);
    let texts = |text: &str, max: usize| split(text, max).into_iter().map(|(text, _)| text).collect::<Vec<_>>();
    assert_eq!(texts("😀😀😀", 6), ["😀", "😀", "😀"]);
    assert_eq!(texts(r#""""""#, 4), [r#""""#, r#""""#], "escapes count serialized");
}

/// the family is chat-only: an external caller is never served it
#[rt::test]
async fn an_external_caller_is_never_served_the_family() {
    let api = FakeDaemonApi::new();
    let result = run_by(&api, "knowledge_search", json!({ "query": "x" }), ToolCaller::External).await;
    assert_eq!(error_of(&result).0, "TOOL_NOT_FOUND");
    assert_eq!(api.calls.borrow().len(), 0);
}

/// knowledge inputs accept exactly the daemon's limits (query, kind, author, handle)
#[rt::test]
async fn inputs_at_the_daemons_limits_are_accepted() {
    let api = post(&api(), knowledge_routes::SEARCH, json!({ "hits": [], "searched": [] }));
    post(&api, knowledge_routes::SAVE, json!({ "results": [], "createdCollections": [], "linking": "not-needed" }));
    ok(&api, "knowledge_search", json!({ "query": "q".repeat(KNOWLEDGE_QUERY_MAX) })).await;
    let item = json!({
        "body": "text", "kind": "k".repeat(KNOWLEDGE_KIND_MAX), "author": "a".repeat(KNOWLEDGE_AUTHOR_MAX),
        "handle": format!("@{}", "h".repeat(KNOWLEDGE_HANDLE_MAX)), "collections": ["SEO"]
    });
    ok(&api, "knowledge_save", json!({ "entries": [item] })).await;
}

/// `count` links of `id`, each concept named `text`, typed as it too.
fn wide_links(id: &str, count: usize, target: &str, text: &str) -> Vec<Value> {
    let link = |index: usize| {
        let to = format!("{target}{index}");
        json!({
            "edge": { "id": format!("e{index}"), "type": text, "from": id, "to": to, "confidence": 1 },
            "concept": { "id": to, "name": text, "type": text }
        })
    };
    (0..count).map(link).collect()
}
/// Twenty attributes of the value, their keys from their index.
fn wide_attributes(key: impl Fn(usize) -> String, value: &str) -> Value {
    (0..20).map(|index| (key(index), json!({ "value": value, "confidence": 1 }))).collect::<serde_json::Map<String, Value>>().into()
}

/// knowledge_get: a concept's text fields are bounded — a text result is not capped by the executor
#[rt::test]
async fn get_bounds_a_concepts_text_fields() {
    let huge = "word ".repeat(30_000);
    let aliases: Vec<_> = (0..2_000).map(|index| format!("alias {index} {}", "a".repeat(200))).collect();
    let concept = json!({
        "id": "tactic-x", "name": huge, "type": "Tactic", "confidence": 0.5, "description": huge, "aliases": aliases,
        "attributes": wide_attributes(|index| format!("{}{index}", "k".repeat(5_000)), &huge)
    });
    let detail = json!({
        "concept": concept, "collections": ["kc_seo0000000"], "entries": vec![entry(); 30], "neighbors": wide_links("tactic-x", 100, "tool-", &huge)
    });
    let api = serve_concept(&api(), "tactic-x", detail);
    let out = ok(&api, "knowledge_get", json!({ "id": "tactic-x" })).await;
    assert!(out.len() < 60_000, "{} bytes", out.len());
    // Omitted text is marked.
    has_all(&out, ["tactic-x", "word word", "alias 0", "…"]);
}

// Retrieval

fn empty_search() -> Value {
    json!({ "hits": [], "searched": ["kc_seo0000000"], "total": 0, "nextCursor": null })
}
fn cursor_at(offset: i64) -> String {
    rt::base64::encode_url(json::stringify(&json!({ "v": 1, "o": offset, "h": "f" })))
}

/// knowledge_search: typed filters, examples, sort and cursor map onto the request — lists once each, empty ones left out
#[rt::test]
async fn search_maps_filters_examples_sort_and_cursor() {
    let api = post(&api(), knowledge_routes::SEARCH, empty_search());
    let bounds = json!({
        "postedAfter": "2025-01-01", "postedBefore": "2026-10-27T12:00:00Z", "savedAfter": "2026-01-01", "savedBefore": "2026-10-27"
    });
    let rest = json!({ "unlike": [C], "collections": ["SEO", "SEO"], "authors": ["@om_patel5", "Om Patel"], "sort": "recent", "limit": 10 });
    let args = with(
        with(bounds.clone(), rest),
        json!({
            "query": " paywall tests ", "similarTo": [A, A, B], "kinds": ["thread", "thread", "article"], "years": ["2025", " 2026 "],
            "cursor": cursor_at(10)
        }),
    );
    ok(&api, "knowledge_search", args).await;
    let filters = with(json!({ "kinds": ["thread", "article"], "authors": ["@om_patel5", "Om Patel"], "years": ["2025", "2026"] }), bounds);
    let sent = json!({
        "query": "paywall tests", "sessionId": "chat-1", "collections": ["SEO"], "limit": 10, "filters": filters, "similarTo": [A, B],
        "unlike": [C], "sort": "recent", "cursor": cursor_at(10)
    });
    assert_eq!(body_to(&api, knowledge_routes::SEARCH), sent);

    // Examples alone: no query; empty lists are not filters.
    run(&api, "knowledge_search", json!({ "similarTo": [A], "kinds": [], "collections": [] })).await;
    let last = calls_to(&api, knowledge_routes::SEARCH).pop().unwrap().body;
    assert_eq!(last, Some(json!({ "sessionId": "chat-1", "similarTo": [A] })));
}

/// knowledge_search: refuses what the daemon would — no query and no examples, unlike alone, bad ids, years, dates, sort or cursor — before any request
#[rt::test]
async fn search_refuses_what_the_daemon_would() {
    let api = post(&api(), knowledge_routes::SEARCH, empty_search());
    let (code, message) = error(&api, "knowledge_search", json!({})).await;
    assert_eq!(code, "INVALID_ARGUMENT");
    matches(&message, re!("query.*similarTo")); // the refusal says what to pass
    // Filters alone are no search.
    all_invalid(&api, "knowledge_search", [json!({ "similarTo": [], "kinds": ["thread"] })]).await;
    let (code, message) = error(&api, "knowledge_search", json!({ "query": "x", "unlike": [A] })).await;
    assert_eq!(code, "INVALID_ARGUMENT");
    assert!(message.contains("with similarTo"), "{message}");
    let too_many = entry_ids(KNOWLEDGE_SIMILAR_MAX_EXAMPLES + 1, "");
    let kinds: Vec<_> = (0..=KNOWLEDGE_FILTER_MAX_VALUES).map(|index| format!("k{index}")).collect();
    let x = |over: Value| with(json!({ "query": "x" }), over);
    let inputs = [
        json!({ "similarTo": ["kc_seo0000000"] }),
        json!({ "similarTo": ["ke_AAAAAAAAAAAA"] }),
        json!({ "similarTo": too_many }),
        json!({ "similarTo": [A], "unlike": too_many }),
        x(json!({ "kinds": kinds })),
        x(json!({ "kinds": [" "] })),
        x(json!({ "kinds": ["k".repeat(KNOWLEDGE_KIND_MAX + 1)] })),
        x(json!({ "authors": ["a".repeat(KNOWLEDGE_AUTHOR_MAX + 1)] })),
        x(json!({ "years": ["25"] })),
        x(json!({ "years": ["2025-01"] })),
        x(json!({ "postedAfter": "last week" })),
        x(json!({ "savedAfter": "2026-12-01T25:00" })),
        x(json!({ "postedBefore": "2026-13-45" })),
        x(json!({ "savedAfter": "" })),
        x(json!({ "savedBefore": "27/10/2026" })),
        x(json!({ "sort": "oldest" })),
        x(json!({ "cursor": "" })),
        x(json!({ "cursor": "c".repeat(1_001) })),
        x(json!({ "diverse": false })),
        x(json!({ "filters": { "kinds": ["thread"] } })),
    ];
    all_invalid(&api, "knowledge_search", inputs).await;
    assert_eq!(calls_to(&api, knowledge_routes::SEARCH), [], "nothing invalid reaches the daemon");
    // The limits themselves pass.
    let full = json!({
        "similarTo": entry_ids(KNOWLEDGE_SIMILAR_MAX_EXAMPLES, ""), "unlike": [A], "years": ["2026"],
        "postedAfter": "2026-10-27T08:30:00.000+01:00", "kinds": ["k".repeat(KNOWLEDGE_KIND_MAX)]
    });
    ok(&api, "knowledge_search", full).await;
}

/// knowledge_search: entry match data, concept titles and citations survive; the footer pages
#[rt::test]
async fn search_answers_match_data_and_pages() {
    let strong = entry();
    let weak_id = "ke_wwwwwwwwwwww";
    let weak = meta(json!({
        "id": weak_id, "title": "Paywall\n  pricing ", "kind": "note", "author": null, "handle": null, "postedAt": null, "collections": [],
        "linkState": "pending", "snippet": "Weekly plans convert."
    }));
    let alternatives = tactic("tactic-alternatives", "Alternatives pages");
    let strong_hit = json!({
        "kind": "entry", "score": 1, "entry": strong,
        "match": {
            "band": "strong", "via": ["keyword", "meaning"], "terms": ["alternatives", "competitor"],
            "passage": { "start": 120, "end": 480, "chunk": 1, "chunks": 5 }, "concepts": []
        }
    });
    let concept_hit = json!({
        "kind": "concept", "score": 0.6, "concept": with(alternatives.clone(), json!({ "description": null })), "entryIds": [A, B],
        "entries": [{ "id": A, "title": "Alternatives pages" }, { "id": B, "title": "Competitor\npages" }]
    });
    let weak_hit = json!({
        "kind": "entry", "score": 0.2, "entry": weak,
        "match": { "band": "weak", "via": ["concept"], "terms": [], "passage": null, "concepts": [alternatives] }
    });
    let page = |hits: Value, searched: Value, next: Value| json!({ "hits": hits, "searched": searched, "total": 31, "nextCursor": next });
    let both = json!(["kc_seo0000000", "kc_ads0000000"]);
    let api = post(&api(), knowledge_routes::SEARCH, page(json!([strong_hit, concept_hit, weak_hit]), both, json!(cursor_at(2))));
    let out = ok(&api, "knowledge_search", json!({ "query": "alternatives competitor" })).await;
    has_all(&out, [A, "Alternatives pages", cite(&strong), weak_id, "Paywall pricing", "Weekly plans convert.", cite(&weak)]);
    has_all(&out, ["tactic-alternatives", B, "Competitor pages", &cursor_at(2)]);
    matches(&out, re!(r"ke_aaaaaaaaaaaa[^\n]*strong[^\n]*keyword[^\n]*meaning"));
    matches(&out, re!(r"ke_wwwwwwwwwwww[^\n]*weak[^\n]*concept"));
    // The passage retains its offsets and one-based chunk number.
    matches(&out, re!(r"120[^\d]+480[^\n]*2\/5"));
    matches(&out, re!(r"Weak[^\n]*never cite[^\n]*evidence", "i"));
    // The header and the footer count alike: entries, and the concept hits beside them.
    assert!(out.starts_with("2 entries and 1 concept (over SEO, Ads)."), "{out}");
    has_all(&out, ["Showing entries 1–2 of 31 matching (the 1 concept not counted)."]);

    // A later page counts from the cursor's offset; the last one has no next cursor.
    let seo = json!(["kc_seo0000000"]);
    post(&api, knowledge_routes::SEARCH, page(json!([strong_hit]), seo.clone(), json!(cursor_at(9))));
    let later = ok(&api, "knowledge_search", json!({ "query": "x", "cursor": cursor_at(8) })).await;
    assert!(later.starts_with("1 entry (over SEO)."), "{later}");
    has_all(&later, ["Showing entries 9–9 of 31 matching.", &cursor_at(9)]);
    post(&api, knowledge_routes::SEARCH, page(json!([strong_hit, weak_hit]), seo, Value::Null));
    let last = ok(&api, "knowledge_search", json!({ "query": "x", "cursor": cursor_at(29) })).await;
    has_all(&last, ["Showing entries 30–31 of 31 matching."]);
    assert!(!last.contains("Next page"));
}

fn meaning(similarity: f64) -> Value {
    json!({ "kind": "meaning", "similarity": similarity })
}

/// knowledge_get: similar entries with every reason, possible duplicates once, at most 8 similar; related only from an older daemon
#[rt::test]
async fn get_answers_similar_entries_and_duplicates() {
    let duplicate = json!({ "entry": other(D, "Same thread"), "similarity": 0.973, "reasons": [meaning(0.973)] });
    let author = json!({ "kind": "author", "value": "om_patel5" });
    let shared = |concepts: Value, shared: i64| json!({ "kind": "concepts", "concepts": concepts, "shared": shared });
    let two = json!([tactic("tactic-alternatives", "Alternatives pages"), concept_of("channel-seo", "SEO", "Channel")]);
    let three = json!([concept_of("a", "A", "T"), concept_of("b", "B", "T"), concept_of("c", "C", "T")]);
    let mut similar = vec![
        json!({ "entry": other(B, "Competitor pages"), "similarity": 0.912, "reasons": [meaning(0.912), shared(two, 2), author] }),
        duplicate.clone(),
        json!({ "entry": other(C, "Pricing pages"), "similarity": null, "reasons": [shared(three, 5)] }),
        json!({ "entry": other(E, "Old notes"), "similarity": null, "reasons": [author] }),
    ];
    let more = entry_ids(8, "x").into_iter().enumerate();
    similar.extend(more.map(|(index, id)| json!({ "entry": other(&id, &format!("More {index}")), "similarity": 0.8, "reasons": [meaning(0.8)] })));
    let related = other("ke_rrrrrrrrrrrr", "Related only");
    let around = json!({ "related": [related], "similar": similar, "possibleDuplicates": [duplicate] });
    let api = serve_entry(&api(), A, detail_of(&entry(), "Body.", around));
    let out = ok(&api, "knowledge_get", json!({ "id": A })).await;
    for item in [&similar[0], &similar[2], &similar[3], &duplicate] {
        let entry = &item["entry"];
        has_all(&out, [entry["id"].as_str().unwrap(), entry["title"].as_str().unwrap(), cite(entry)]);
    }
    has_all(&out, ["meaning 0.91", "Alternatives pages, SEO", "A, B, C +2 more", "same author", "0.97", "knowledge_merge"]);
    let listed: IndexSet<&str> =
        similar.iter().map(|item| &item["entry"]).filter(|entry| entry["id"] != D && out.contains(cite(entry))).map(cite).collect();
    assert_eq!(listed.len(), 8, "the documented similar-entry limit excludes the separately offered duplicate");
    assert_eq!(out.matches(cite(&duplicate["entry"])).count(), 1, "the duplicate is offered once");
    assert!(!out.contains("ke_rrrrrrrrrrrr"), "similar replaces related");
    assert!(out.contains("Body."));
}

/// The first run of two or more `B`s.
fn bs(text: &str) -> &str {
    re!("B{2,}").exec(text).map_or("", |found| found.str(0))
}

/// knowledge_get: ids reads each distinct item in order, preserves partial success and fails when all fail
#[rt::test]
async fn get_reads_several_items_in_order() {
    let (hidden, gone) = ("ke_hidden000000", "ke_gone00000000");
    let api = api();
    let serve = |id: &str, body: &str| serve_entry(&api, id, detail_of(&other(id, &format!("Title {id}")), body, json!({})));
    serve(A, "short body");
    serve(B, &"B".repeat(100_000));
    for id in [hidden, gone] {
        api.on(DaemonMethod::Get, &knowledge_routes::item(id), refused(404, "KNOWLEDGE_NOT_FOUND", "No such entry."));
    }
    let x = with(node("tactic-x", "X", "Tactic"), json!({ "confidence": 0.5 }));
    serve_concept(&api, "tactic-x", json!({ "concept": x, "collections": [], "entries": [], "neighbors": [] }));
    let out = ok(&api, "knowledge_get", json!({ "ids": [A, hidden, B, A, "tactic-x"] })).await;
    let distinct = [A, hidden, B, "tactic-x"];
    let calls: Vec<_> = item_calls(&api).into_iter().map(|call| (call.path, call.query)).collect();
    let session = query_of(&[("sessionId", "chat-1")]);
    assert_eq!(calls, distinct.map(|id| (knowledge_routes::item(id), session.clone())), "one request per distinct id, with the session");
    let positions = distinct.map(|id| out.find(id).unwrap());
    assert!(positions.is_sorted_by(|a, b| a < b), "results retain the distinct ids' order");
    has_all(&out, ["KNOWLEDGE_NOT_FOUND", "short body"]);
    let shown = bs(&out).len();
    assert!(shown > 0 && shown < 100_000);
    assert!("short body".len() + shown <= 48_000, "the bodies share one byte budget");
    assert!(out.contains(&format!("from={shown}")), "continuation starts after the body characters shown");

    assert_eq!(error(&api, "knowledge_get", json!({ "ids": [hidden, gone] })).await, refusal("KNOWLEDGE_NOT_FOUND", "No such entry."));
    // One id in ids reads like id; from reads on in it.
    let single = ok(&api, "knowledge_get", json!({ "ids": [B], "from": 99_990 })).await;
    assert_eq!(bs(&single), "B".repeat(10));
    matches(&single, re!(r"99990[^\d]+100000"));
}

/// knowledge_get: exactly one of id and ids, at most 5 ids, from a whole offset and only for one entry
#[rt::test]
async fn get_checks_its_inputs() {
    let api = api();
    let inputs = [
        json!({}),
        json!({ "id": A, "ids": [B] }),
        json!({ "ids": [] }),
        json!({ "ids": entry_ids(6, "") }),
        json!({ "ids": [""] }),
        json!({ "id": A, "from": -1 }),
        json!({ "id": A, "from": 1.5 }),
        json!({ "id": A, "from": "10" }),
        json!({ "ids": [A, B], "from": 10 }),
    ];
    all_invalid(&api, "knowledge_get", inputs).await;
    has_all(&error(&api, "knowledge_get", json!({})).await.1, ["id, or ids"]);
    has_all(&error(&api, "knowledge_get", json!({ "ids": [A, B], "from": 10 })).await.1, ["with id"]);
    assert_eq!(item_calls(&api), [], "nothing invalid reaches the daemon");
}

/// knowledge_get: five full entries or five huge concepts stay under the result cap
#[rt::test]
async fn get_keeps_five_large_items_under_the_result_cap() {
    let api = api();
    let ids = entry_ids(5, "");
    let long_name = concept_of("c", &"n".repeat(500), "T");
    let reasons = json!([meaning(0.9), { "kind": "concepts", "concepts": [long_name], "shared": 9 }, { "kind": "author", "value": "a" }]);
    let similar_entry = |id: String| json!({ "entry": other(&id, &"s".repeat(KNOWLEDGE_TITLE_MAX)), "similarity": 0.9, "reasons": reasons });
    let similar: Vec<Value> = entry_ids(8, "s").into_iter().map(similar_entry).collect();
    let concepts: Vec<_> = (0..30).map(|index| concept_of(&format!("c-{index}"), &"n".repeat(200), "T")).collect();
    let mut citations = Vec::new();
    for id in &ids {
        let entry = other(id, &"t".repeat(KNOWLEDGE_TITLE_MAX));
        citations.push(cite(&entry).to_owned());
        let around = json!({ "concepts": concepts, "similar": similar, "possibleDuplicates": similar[..3] });
        serve_entry(&api, id, detail_of(&entry, &"€".repeat(6_000), around));
    }
    let entries = ok(&api, "knowledge_get", json!({ "ids": ids })).await;
    assert!(entries.len() < 60_000, "{} bytes", entries.len());
    assert_eq!(re!(r"\bfrom=\d+\b", "g").match_strs(&entries).len(), 5, "every body has a continuation offset");
    assert!(!entries.contains('\u{fffd}'));
    has_all(&entries, citations); // each citation survives beside the body window

    let huge = "word ".repeat(12_001);
    let concepts: Vec<_> = (0..5).map(|index| format!("tactic-{index}")).collect();
    for id in &concepts {
        let concept = json!({
            "id": id, "name": huge, "type": huge, "confidence": 1, "description": "€".repeat(30_000), "aliases": vec!["€".repeat(500); 50],
            "attributes": wide_attributes(|index| format!("k{index}"), &"€".repeat(500))
        });
        let entries = vec![meta(json!({ "snippet": "€".repeat(1_000) })); 30];
        serve_concept(&api, id, json!({ "concept": concept, "collections": [], "entries": entries, "neighbors": wide_links(id, 100, "t", &huge) }));
    }
    let many = ok(&api, "knowledge_get", json!({ "ids": concepts })).await;
    assert!(many.len() < 60_000, "{} bytes", many.len());
    assert!(many.contains("tactic-0"));
    // The cut and a smaller follow-up read are disclosed.
    matches(&many, re!(r"(?:cut|truncat)[^\n]*ids"));
}

fn saved(id: &str, title: &str, over: Value) -> Value {
    let citation = format!("[{title}](orquester-knowledge:entry/{id})");
    with(json!({ "entryId": id, "status": "saved", "title": title, "collections": ["kc_seo0000000"], "citation": citation }), over)
}
fn copy_of(id: &str, title: &str, similarity: f64, name: &str) -> Value {
    json!({ "entryId": id, "title": title, "similarity": similarity, "citation": format!("[{name}](orquester-knowledge:entry/{id})") })
}
async fn save_one(results: Value) -> String {
    let api = post(&api(), knowledge_routes::SAVE, json!({ "results": results, "createdCollections": [], "linking": "queued" }));
    ok(&api, "knowledge_save", json!({ "entries": [{ "body": "text", "collections": ["SEO"] }] })).await
}

/// knowledge_save: a saved entry close in meaning to one already there gets a possible-duplicate line; an older daemon's answer has none
#[rt::test]
async fn save_names_possible_duplicates() {
    let similar = json!([copy_of(C, "Alternatives\npages (copy)", 0.953, "c"), copy_of(D, "Comparison pages", 0.9, "d")]);
    let new = saved(E, "New", json!({ "similar": [] }));
    let older = saved("ke_ffffffffffff", "Older daemon", json!({}));
    let first = saved(A, "Alternatives pages", json!({ "citation": cite(&entry()), "similar": similar }));
    let out = save_one(json!([first, new, older])).await;
    has_all(&out, [C, "Alternatives pages (copy)", "0.95", D, "Comparison pages", "0.90", "knowledge_merge", cite(&new), cite(&older)]);
    assert_eq!(out.matches("possible duplicate").count(), 2, "only where the daemon named one");
}

// Phase 2

const G: &str = "ke_gggggggggggg";
const H: &str = "ke_hhhhhhhhhhhh";
const F: &str = "ke_ffffffffffff";

/// The second contradiction of [`insights`]: LLM-checked, without a note.
fn checked_contradiction(over: Value) -> Value {
    let base = json!({
        "a": other(C, "Long pages"), "b": other(D, "Short pages"), "similarity": null, "source": "checked", "pairs": [], "note": null,
        "also": [other("ke_iiiiiiiiiiii", "Medium pages")]
    });
    with(base, over)
}
fn insights(over: Value) -> Value {
    let rules = |a: &str, b: &str| {
        let rule = |letter: &str| concept_of(&format!("rule-{}", letter.to_lowercase()), letter, "Rule");
        json!({ "from": rule(a), "to": rule(b) })
    };
    let base = json!({
        "contradictions": [
            {
                "a": other(A, "Cap the budget"),
                "b": other(B, "Never cap\nthe budget"),
                "similarity": 0.842,
                "source": "graph",
                "pairs": [
                    { "from": tactic("tactic-cap", "Daily cap"), "to": tactic("tactic-uncapped", "Uncapped spend") },
                    rules("A", "B"),
                    rules("C", "D"),
                    rules("E", "F")
                ],
                "note": "Capping\nslows learning"
            },
            checked_contradiction(json!({}))
        ],
        "bridges": [{
            "entry": other(E, "Ads feed SEO"),
            "clusters": [{ "label": "Paid ads", "size": 12 }, { "label": "SEO", "size": 8 }, { "label": null, "size": 3 }],
            "concepts": [tactic("tactic-alternatives", "Alternatives pages"), concept_of("metric-cpc", "CPC", "Metric")]
        }],
        "singleSource": [{
            "concept": concept_of("rule-48h", "Wait 48 hours", "Rule"), "entry": other(F, "Learning phase"),
            "cluster": { "label": "Paid ads", "size": 12 }
        }],
        "gaps": [
            { "a": other(A, "Cap the budget"), "b": other(G, "Budget pacing"), "similarity": 0.931, "queued": true },
            { "a": other(C, "Long pages"), "b": other(H, "Pillar pages"), "similarity": 0.9, "queued": false }
        ],
        "totals": { "contradictions": 5, "bridges": 1, "singleSource": 1, "gaps": 2 }
    });
    with(base, over)
}

/// knowledge_insights: one GET with the session, the limit (default 10) and the collections once, comma-joined; four sections, contradictions first, with
/// totals
#[rt::test]
async fn insights_answers_four_sections_with_totals() {
    let api = get(&api(), knowledge_routes::INSIGHTS, insights(json!({})));
    let result = run(&api, "knowledge_insights", json!({ "collections": ["SEO", "Ads", "SEO"], "limit": 5 })).await;
    let out = text_of(&result);
    assert_eq!(result.is_error, None, "{out}");
    assert_eq!(result.structured_content, None, "a text result");
    let call = Call {
        method: DaemonMethod::Get,
        path: knowledge_routes::INSIGHTS.into(),
        query: query_of(&[("sessionId", "chat-1"), ("limit", "5"), ("collections", "SEO,Ads")]),
        body: None,
    };
    assert_eq!(*api.calls.borrow(), [call], "no collections read: no name holds a comma");
    let c = |id: &str, title: &str| format!("   cite: {}", cite(&other(id, title)));
    let expected = [
        "Knowledge insights (in SEO, Ads). Read an entry with knowledge_get; cite each entry you use with its cite link, verbatim.",
        "Contradictions, entries that disagree (2 of 5):",
        r#"1. ke_aaaaaaaaaaaa "Cap the budget" ↔ ke_bbbbbbbbbbbb "Never cap the budget" · concept graph · meaning 0.84"#,
        "   note: Capping slows learning",
        "   concepts: Daily cap (Tactic) vs Uncapped spend (Tactic); A (Rule) vs B (Rule); C (Rule) vs D (Rule) +1 more",
        &c(A, "Cap the budget"),
        &c(B, "Never cap\nthe budget"),
        r#"2. ke_cccccccccccc "Long pages" ↔ ke_dddddddddddd "Short pages" · LLM-checked"#,
        r#"   also: ke_iiiiiiiiiiii "Medium pages" (the same point)"#,
        &c(C, "Long pages"),
        &c(D, "Short pages"),
        "Bridges, entries tying clusters together (1):",
        r#"1. ke_eeeeeeeeeeee "Ads feed SEO" · links "Paid ads" (12), "SEO" (8), unlabelled (3)"#,
        "   via: Alternatives pages (Tactic), CPC (Metric)",
        &c(E, "Ads feed SEO"),
        "Single source, claims its cluster discusses that only one entry backs (1):",
        r#"1. Wait 48 hours (Rule) [rule-48h] → only ke_ffffffffffff "Learning phase" · in cluster "Paid ads" (12 entries)"#,
        &c(F, "Learning phase"),
        "Link gaps, close in meaning, no shared concept (2):",
        r#"1. ke_aaaaaaaaaaaa "Cap the budget" ↔ ke_gggggggggggg "Budget pacing" · meaning 0.93 · queued for re-linking"#,
        r#"2. ke_cccccccccccc "Long pages" ↔ ke_hhhhhhhhhhhh "Pillar pages" · meaning 0.90 · not queued"#,
    ];
    assert_eq!(out, expected.join("\n"));
    run(&api, "knowledge_insights", json!({})).await;
    // No collections: every visible one; the tool's default limit.
    assert_eq!(last_call(&api).query, query_of(&[("sessionId", "chat-1"), ("limit", "10")]));
}

/// knowledge_insights: an empty list says none; nothing anywhere is one line; a collection name holding a comma goes by its id
#[rt::test]
async fn insights_says_none_and_names_a_comma_collection_by_id() {
    let totals = |contradictions, bridges, single, gaps| {
        json!({ "contradictions": contradictions, "bridges": bridges, "singleSource": single, "gaps": gaps })
    };
    let partly = insights(json!({ "contradictions": [], "singleSource": [], "totals": totals(0, 1, 0, 2) }));
    let api = get(&api(), knowledge_routes::INSIGHTS, partly);
    let some = ok(&api, "knowledge_insights", json!({})).await;
    let some: Vec<_> = some.split('\n').collect();
    assert_eq!(some[0], "Knowledge insights. Read an entry with knowledge_get; cite each entry you use with its cite link, verbatim.");
    assert_eq!(some[1], "Contradictions: none.");
    assert!(some.contains(&"Single source: none."));
    assert!(some.iter().position(|line| *line == "Bridges, entries tying clusters together (1):").unwrap() > 1);

    let nothing = json!({ "contradictions": [], "bridges": [], "singleSource": [], "gaps": [], "totals": totals(0, 0, 0, 0) });
    get(&api, knowledge_routes::INSIGHTS, nothing);
    assert_eq!(
        ok(&api, "knowledge_insights", json!({ "collections": ["SEO"] })).await,
        "No knowledge insights (in SEO): no contradictions, bridges, single-source concepts or link gaps found."
    );

    let comma = with(seo(), json!({ "id": "kc_comma00000", "name": "Growth, paid" }));
    get(&api, knowledge_routes::COLLECTIONS, collections_response(json!([seo(), ads(), comma])));
    run(&api, "knowledge_insights", json!({ "collections": ["growth, PAID", "Ads"] })).await;
    assert_eq!(last_call(&api).query.unwrap()["collections"], "kc_comma00000,Ads");
    let (code, message) = error(&api, "knowledge_insights", json!({ "collections": ["Nope, none"] })).await;
    assert_eq!(code, "INVALID_ARGUMENT");
    has_all(&message, [r#"No collection named "Nope, none""#]);
}

/// knowledge_insights: a collection name holding a comma is looked up in the graph the route answers from, whose refusal passes through
#[rt::test]
async fn insights_looks_a_comma_name_up_in_its_graph() {
    let graphs = json!([{ "id": "kg_a", "name": "Marketing", "searchable": true }, { "id": "kg_b", "name": "Marketing copy", "searchable": true }]);
    let api = get(&FakeDaemonApi::new(), knowledge_routes::GRAPHS, json!({ "graphs": graphs }));
    get(&api, knowledge_routes::INSIGHTS, insights(json!({})));
    api.on_fn(DaemonMethod::Get, knowledge_routes::COLLECTIONS, |call| {
        let Some(graph) = call.query.as_ref().and_then(|query| query.get("graph")) else {
            return Ok(refused(400, "KNOWLEDGE_INVALID", "Name the knowledge graph (graph): Marketing, Marketing copy."));
        };
        let id = if ["kg_b", "Marketing copy"].contains(&graph.as_str()) { "kc_bbbbbbbbbb" } else { "kc_aaaaaaaaaa" };
        Ok(answer(200, collections_response(json!([with(seo(), json!({ "id": id, "name": "Growth, paid" }))]))))
    });
    run(&api, "knowledge_insights", json!({ "graph": "Marketing copy", "collections": ["Growth, paid"] })).await;
    let query = last_call(&api).query.unwrap();
    assert_eq!((query["graph"].as_str(), query["collections"].as_str()), ("Marketing copy", "kc_bbbbbbbbbb"));
    has_all(&error(&api, "knowledge_insights", json!({ "collections": ["Growth, paid"] })).await.1, ["Name the knowledge graph"]);
}

/// knowledge_insights: inputs (limit 1..20, collection refs) are checked before any request; an older daemon's 404 says it has no insights; knowledge
/// refusals pass through
#[rt::test]
async fn insights_checks_its_inputs_and_explains_an_older_daemon() {
    let api = api();
    let inputs = [
        json!({ "limit": 0 }),
        json!({ "limit": 21 }),
        json!({ "limit": 1.5 }),
        json!({ "limit": "5" }),
        json!({ "collections": [""] }),
        json!({ "collections": ["c".repeat(65)] }),
        json!({ "collections": "SEO" }),
        json!({ "sessionId": "other" }),
    ];
    all_invalid(&api, "knowledge_insights", inputs).await;
    assert_eq!(api.calls.borrow().len(), 0, "nothing invalid reaches the daemon");

    // An older daemon: no such route (the daemon's own 404 shape, Fastify's, or none; the fake's own when unrouted).
    let old = refusal("NOT_FOUND", "This Orquester server has no insights yet (it predates them): use knowledge_search and knowledge_get.");
    assert_eq!(error(&api, "knowledge_insights", json!({ "limit": 20 })).await, old);
    let bodies = [
        json!({ "code": "NOT_FOUND", "message": "Route not found." }),
        json!({ "statusCode": 404, "error": "Not Found", "message": "Route GET:/api/knowledge/insights not found" }),
        Value::Null,
    ];
    for body in bodies {
        api.on(DaemonMethod::Get, knowledge_routes::INSIGHTS, answer(404, body));
        assert_eq!(error(&api, "knowledge_insights", json!({})).await, old);
    }
    for (status, code) in [(400, "KNOWLEDGE_UNKNOWN_COLLECTION"), (403, "KNOWLEDGE_DISABLED"), (404, "KNOWLEDGE_NOT_FOUND")] {
        let message = format!("refused: {code}");
        api.on(DaemonMethod::Get, knowledge_routes::INSIGHTS, refused(status, code, &message));
        assert_eq!(error(&api, "knowledge_insights", json!({ "collections": ["Marketing"] })).await, refusal(code, &message));
    }
}

/// knowledge_get: entries it disagrees with come first (source, note, concept pairs, cite) and leave Similar; New here; distinctive shared concepts
#[rt::test]
async fn get_answers_disagreements_first() {
    let alternatives = tactic("tactic-alternatives", "Alternatives pages");
    let rank = concept_of("metric-x", "Rank in 6 weeks", "Metric");
    let contradicts = |source: &str, pairs: Value, note: Value| json!({ "kind": "contradicts", "source": source, "pairs": pairs, "note": note });
    let shared = json!({
        "kind": "concepts", "concepts": [alternatives, concept_of("channel-seo", "SEO", "Channel")], "shared": 2, "distinctive": [alternatives]
    });
    let pair = json!([{ "from": alternatives, "to": tactic("tactic-no-comparisons", "No comparison pages") }]);
    let against = contradicts("graph", pair, json!("Comparison pages\ncannibalise"));
    let similar = [
        json!({ "entry": other(B, "Competitor pages"), "similarity": 0.912, "reasons": [meaning(0.912), shared] }),
        json!({ "entry": other(C, "Never build comparison pages"), "similarity": 0.71, "reasons": [meaning(0.71), against] }),
        json!({ "entry": other(D, "Thin pages"), "similarity": null, "reasons": [contradicts("checked", json!([]), Value::Null)] }),
    ];
    let detail = detail_of(
        &entry(),
        "Body.",
        json!({
            "concepts": [alternatives, rank], "similar": similar, "possibleDuplicates": [],
            "novelty": { "newConcepts": [rank], "cluster": { "label": "Comparison pages", "size": 7 } }
        }),
    );
    let api = serve_entry(&api(), A, detail.clone());
    let out = ok(&api, "knowledge_get", json!({ "id": A })).await;
    let cited = |i: usize| format!("  cite: {}", cite(&similar[i]["entry"]));
    let expected = [
        r#"New here: Rank in 6 weeks (Metric) · in cluster "Comparison pages" (7 entries)"#,
        "Disagrees with:",
        r#"- ke_cccccccccccc "Never build comparison pages" · concept graph · meaning 0.71"#,
        "  note: Comparison pages cannibalise",
        "  concepts: Alternatives pages (Tactic) vs No comparison pages (Tactic)",
        &cited(1),
        r#"- ke_dddddddddddd "Thin pages" · LLM-checked"#,
        &cited(2),
        "Similar:",
        r#"- ke_bbbbbbbbbbbb "Competitor pages" · meaning 0.91 · shares concepts Alternatives pages (distinctive), SEO"#,
        &cited(0),
        "---",
        "Body.",
    ];
    let lines: Vec<_> = out.split('\n').skip_while(|line| !line.starts_with("Concepts:")).skip(1).collect();
    assert_eq!(lines, expected);
    assert_eq!(out.matches(C).count(), 2, "a disagreeing entry is listed once (its id, and its citation)");

    // Nothing new, no cluster yet; only disagreements: no Similar head.
    serve_entry(&api, A, with(detail, json!({ "similar": similar[2..], "novelty": { "newConcepts": [], "cluster": null } })));
    let bare = ok(&api, "knowledge_get", json!({ "id": A })).await;
    assert!(bare.contains("\nNew here: no concept of its own\nDisagrees with:\n"), "{bare}");
    assert!(!bare.contains("Similar:"));
}

/// knowledge_get: `disagreements` lists every entry it disagrees with (+N more past them), none repeated under Similar
#[rt::test]
async fn get_answers_every_disagreement_once() {
    let outlook = other(B, "Use Outlook");
    let no_sim = other(C, "No SIM");
    let accounts = other(D, "Three accounts a phone");
    let warmup = other(E, "Warm-up guide");
    let sim = json!({ "from": tactic("t-sim", "Keep the SIM"), "to": tactic("t-nosim", "No SIM") });
    let contradicts = json!({ "kind": "contradicts", "source": "checked", "pairs": [], "note": "Gmail vs Outlook" });
    let around = json!({
        "similar": [
            { "entry": outlook, "similarity": 0.95, "reasons": [contradicts, meaning(0.95)] },
            // Not carrying the reason (the daemon keeps 3 in `similar`), yet on the disagreements list.
            { "entry": accounts, "similarity": 0.92, "reasons": [meaning(0.92)] },
            { "entry": warmup, "similarity": 0.9, "reasons": [meaning(0.9)] }
        ],
        "possibleDuplicates": [],
        "disagreements": [
            { "entry": outlook, "similarity": 0.95, "source": "checked", "pairs": [], "note": "Gmail vs Outlook" },
            { "entry": no_sim, "similarity": null, "source": "graph", "pairs": [sim], "note": null },
            { "entry": accounts, "similarity": 0.92, "source": "checked", "pairs": [], "note": "2-3 vs 5 accounts" }
        ],
        "disagreementsTotal": 25
    });
    let api = serve_entry(&api(), A, detail_of(&entry(), "Body.", around));
    let out = ok(&api, "knowledge_get", json!({ "id": A })).await;
    let cited = |entry: &Value| format!("  cite: {}", cite(entry));
    let expected = [
        "Disagrees with:",
        r#"- ke_bbbbbbbbbbbb "Use Outlook" · LLM-checked · meaning 0.95"#,
        "  note: Gmail vs Outlook",
        &cited(&outlook),
        r#"- ke_cccccccccccc "No SIM" · concept graph"#,
        "  concepts: Keep the SIM (Tactic) vs No SIM (Tactic)",
        &cited(&no_sim),
        r#"- ke_dddddddddddd "Three accounts a phone" · LLM-checked · meaning 0.92"#,
        "  note: 2-3 vs 5 accounts",
        &cited(&accounts),
        "+22 more (knowledge_insights lists every contradiction)",
        "Similar:",
        r#"- ke_eeeeeeeeeeee "Warm-up guide" · meaning 0.90"#,
        &cited(&warmup),
    ];
    let lines: Vec<_> = out.split('\n').skip_while(|line| *line != "Disagrees with:").take_while(|line| *line != "---").collect();
    assert_eq!(lines, expected);
}

/// knowledge_get with several ids: every disagreement with its note, up to 20, one line of note each; +N more past them
#[rt::test]
async fn get_of_several_answers_compact_disagreements() {
    let ids = entry_ids(6, "d");
    let disagreeing = |n: usize| other(&ids[n], &format!("Disagreeing {n}"));
    let note_of = |n: usize| format!("Note {n}: Alex says 2-3 accounts per device; the other says 5.");
    let long = "jason says to warm up for 48 hours before posting and to use an ISP proxy. ".repeat(6);
    let sim = json!([{ "from": tactic("t-sim", "Keep the SIM"), "to": tactic("t-nosim", "No SIM") }]);
    let disagreement = |n: usize| {
        let (source, pairs, note) = match n {
            0 => ("checked", json!([]), json!(long)),
            5 => ("graph", sim.clone(), Value::Null),
            _ => ("checked", json!([]), json!(note_of(n))),
        };
        json!({ "entry": disagreeing(n), "similarity": 0.9, "source": source, "pairs": pairs, "note": note })
    };
    let disagreements: Vec<_> = (0..6).map(disagreement).collect();
    let api = api();
    for (id, total) in [(A, 6), (B, 26)] {
        let around = json!({ "similar": [], "possibleDuplicates": [], "disagreements": disagreements, "disagreementsTotal": total });
        serve_entry(&api, id, detail_of(&other(id, &format!("Title {id}")), "Body.", around));
    }
    let out = ok(&api, "knowledge_get", json!({ "ids": [A, B] })).await;
    let parts: Vec<_> = out.split("Disagrees with:").skip(1).collect();
    for part in &parts[..2] {
        // Every disagreement, not "+2 more".
        has_all(part, (0..6).map(|n| format!("- {} \"Disagreeing {n}\" · ", ids[n])));
        has_all(part, (1..5).map(|n| format!("  note: {}", note_of(n))));
        assert!(part.contains("  concepts: Keep the SIM (Tactic) vs No SIM (Tactic)"), "no note: its concept pairs");
        let note = part.split('\n').find(|line| line.starts_with("  note: jason")).unwrap();
        assert!(str16::len(note) <= "  note: ".len() + 240 && note.ends_with('…'), "a long note is cut shorter, on one line");
        assert!(!part.contains(&format!("cite: {}", cite(&disagreeing(1)))), "compact: no citation per disagreement");
    }
    assert!(!parts[0].contains("more (knowledge_insights"), "every one listed");
    assert!(parts[1].contains("+20 more (knowledge_insights lists every contradiction)"));
}

/// knowledge_insights: `also` by the side each entry joins, each once; an older daemon's list once per entry
#[rt::test]
async fn insights_answers_the_side_each_entry_joins() {
    let by = |id: &str, title: &str, author: &str| meta(json!({ "id": id, "title": title, "author": author }));
    let alex = by("ke_kkkkkkkkkkkk", "iPhone setup", "Alex Nguyen");
    let jason = meta(json!({ "id": "ke_jjjjjjjjjjjj", "title": "13 steps", "author": null, "handle": "jasonugc" }));
    let yanme = by("ke_yyyyyyyyyyyy", "Zero to app", "yanme");
    let ema = by("ke_mmmmmmmmmmmm", "7 steps", "Emanuele Totaro");
    let item = json!({
        "a": alex, "b": jason, "similarity": 0.95, "source": "checked", "pairs": [], "note": "Alex says 2-3 accounts per device; jason says one."
    });
    let render = async |over: Value| -> Vec<String> {
        let body = insights(json!({ "contradictions": [with(item.clone(), over)] }));
        let out = ok(&get(&api(), knowledge_routes::INSIGHTS, body), "knowledge_insights", json!({})).await;
        out.split('\n').filter(|line| line.starts_with("   also")).map(str::to_owned).collect()
    };
    let both = render(json!({ "also": [yanme, ema], "alsoJoins": { "a": [yanme], "b": [yanme, ema] } })).await;
    let expected = [
        r#"   also with Alex Nguyen (against @jasonugc): ke_yyyyyyyyyyyy "Zero to app""#,
        r#"   also with @jasonugc (against Alex Nguyen): ke_yyyyyyyyyyyy "Zero to app"; ke_mmmmmmmmmmmm "7 steps""#,
    ];
    assert_eq!(both, expected);
    let one = render(json!({ "also": [ema], "alsoJoins": { "a": [], "b": [ema] } })).await;
    assert_eq!(one, [r#"   also with @jasonugc (against Alex Nguyen): ke_mmmmmmmmmmmm "7 steps""#]);
    let older = render(json!({ "also": [yanme, yanme] })).await;
    assert_eq!(older, [r#"   also: ke_yyyyyyyyyyyy "Zero to app" (the same point)"#], "an older daemon: no sides, each entry once");
}

/// knowledge_insights: a long note is cut at a sentence end, else a word end, with …
#[rt::test]
async fn insights_cuts_a_long_note_at_a_sentence_or_word_end() {
    let first = "Entry A says to sign up with an Outlook or Proton email because Gmail accounts get linked across devices by Google's own signals.";
    let second = "Entry B says to sign up with the email and not the phone number, and that only Gmail is safe because other providers carry a much higher ban risk on TikTok.";
    let words = (0..90).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
    let noted = |note: &str| checked_contradiction(json!({ "note": note }));
    let body = insights(json!({ "contradictions": [noted(&format!("{first} {second} {second}")), noted(&words)] }));
    let out = ok(&get(&api(), knowledge_routes::INSIGHTS, body), "knowledge_insights", json!({})).await;
    let notes: Vec<_> = out.split('\n').filter_map(|line| line.strip_prefix("   note: ")).collect();
    assert_eq!(notes[0], format!("{first} {second} …"), "whole sentences, past 200 characters");
    assert!(str16::len(notes[1]) <= 400, "{}", notes[1]);
    matches(notes[1], re!(r" word\d+…$")); // a whole word before the …
    assert!(words.starts_with(notes[1].trim_end_matches('…')));
}

/// knowledge_get: a name that repeats in one list of shared concepts carries its type
#[rt::test]
async fn get_types_a_name_that_repeats() {
    let app = concept_of("app-tiktok", "tiktok", "App");
    let concepts = json!([concept_of("channel-tiktok", "TikTok", "Channel"), concept_of("permission-location", "Location", "Permission"), app]);
    let reasons = json!([{ "kind": "concepts", "concepts": concepts, "shared": 5, "distinctive": [app] }]);
    let similar = json!([{ "entry": other(B, "US TikTok via eSIM"), "similarity": 0.9, "reasons": reasons }]);
    let api = serve_entry(&api(), A, detail_of(&entry(), "Body.", json!({ "similar": similar, "possibleDuplicates": [] })));
    let out = ok(&api, "knowledge_get", json!({ "id": A })).await;
    has_all(&out, ["· shares concepts TikTok (Channel), Location, tiktok (App) (distinctive) +2 more"]);
}

/// knowledge_get: a concept with more entries than it shows lists every other visible entry by id
#[rt::test]
async fn get_lists_the_entries_it_does_not_show_by_id() {
    let mut ids: Vec<String> = (0..6).map(|i| format!("ke_{}", i.to_string().repeat(12))).collect();
    let entries: Vec<_> = ids.iter().enumerate().map(|(i, id)| other(id, &format!("Entry {i}"))).collect();
    ids.push("ke_bk4lk3nknmiw".into());
    let detail = |concept: Value| json!({ "concept": concept, "collections": [], "entries": entries, "neighbors": [], "entryIds": ids });
    let channel = "channel-tiktok";
    let api_ = serve_concept(&api(), channel, detail(node(channel, "TikTok", "Channel")));
    serve_entry(&api_, A, detail_of(&entry(), "Body.", json!({})));
    // Read with another id, the concept shows 4 entries in full: the 3 others by id, none missing.
    let out = ok(&api_, "knowledge_get", json!({ "ids": [channel, A] })).await;
    has_all(&out, ["Entries (7; the newest 4 in full):", "- also: ke_444444444444, ke_555555555555, ke_bk4lk3nknmiw"]);
    let alone = ok(&api_, "knowledge_get", json!({ "id": channel })).await;
    has_all(&alone, ["Entries (7; the newest 6 in full):", "- also: ke_bk4lk3nknmiw"]);
    // A Person's entries come their own first (the daemon's order): the list says so, in that order.
    let people = serve_concept(&api(), "person-jason", detail(node("person-jason", "jason", "Person")));
    let page = ok(&people, "knowledge_get", json!({ "id": "person-jason" })).await;
    has_all(&page, ["Entries (7; their own first, the first 6 in full):\n- ke_000000000000 "]);
}

/// knowledge_get: a concept shows what was merged into it and its similar concepts; an older daemon's concept renders as before
#[rt::test]
async fn get_answers_merged_and_similar_concepts() {
    let id = "tactic-alternatives";
    let concept = with(node(id, "Alternatives pages", "Tactic"), json!({ "aliases": ["vs pages"] }));
    let base = json!({ "concept": concept, "collections": ["kc_seo0000000"], "entries": [], "neighbors": [] });
    let read = async |over: Value| ok(&serve_concept(&api(), id, with(base.clone(), over)), "knowledge_get", json!({ "id": id })).await;
    let old = read(json!({})).await;
    let expected = "concept tactic-alternatives \"Alternatives pages\" (Tactic) · confidence 0.90 · in SEO\nAliases: vs pages";
    assert_eq!(old, expected);

    let mut similar = vec![json!({ "concept": tactic("tactic-comparison", "Comparison pages"), "similarity": 0.812 })];
    similar.extend((0..6).map(|i| json!({ "concept": tactic(&format!("t-{i}"), &format!("T{i}")), "similarity": 0.7 })));
    let merged = json!([tactic("tactic-alternative-pages", "Alternative pages"), tactic("tactic-vs-pages", "VS pages")]);
    let out = read(json!({ "mergedFrom": merged, "similarConcepts": similar })).await;
    let expected = [
        "Aliases: vs pages",
        "Merged from: Alternative pages (Tactic) [tactic-alternative-pages], VS pages (Tactic) [tactic-vs-pages]",
        "Similar concepts: Comparison pages (Tactic) [tactic-comparison] 0.81, T0 (Tactic) [t-0] 0.70, T1 (Tactic) [t-1] 0.70, T2 (Tactic) [t-2] 0.70, T3 (Tactic) [t-3] 0.70",
    ];
    assert_eq!(out.split('\n').skip(1).collect::<Vec<_>>(), expected);
    assert_eq!(read(json!({ "mergedFrom": [], "similarConcepts": [] })).await, old, "empty lists: no lines");
}

/// knowledge_get: an older daemon's entry (no novelty, no contradicts or distinctive) renders exactly as before
#[rt::test]
async fn get_of_an_older_daemons_entry_is_unchanged() {
    let entry = entry();
    let alternatives = tactic("tactic-alternatives", "Alternatives pages");
    let competitor = other(B, "Competitor pages");
    let reasons = json!([meaning(0.9), { "kind": "concepts", "concepts": [alternatives], "shared": 1 }]);
    let similar = json!([{ "entry": competitor, "similarity": 0.9, "reasons": reasons }]);
    let around = json!({ "concepts": [alternatives], "similar": similar, "possibleDuplicates": [] });
    let api = serve_entry(&api(), A, detail_of(&entry, "Body.", around));
    let expected = [
        &format!("cite: {}", cite(&entry)),
        "entry ke_aaaaaaaaaaaa · thread · Om Patel (@om_patel5) · 2026-10-11 · in SEO, Ads",
        "Title: Alternatives pages",
        "Concepts: Alternatives pages (Tactic) [tactic-alternatives]",
        "Similar:",
        r#"- ke_bbbbbbbbbbbb "Competitor pages" · meaning 0.90 · shares concept Alternatives pages"#,
        &format!("  cite: {}", cite(&competitor)),
        "---",
        "Body.",
    ];
    assert_eq!(ok(&api, "knowledge_get", json!({ "id": A })).await, expected.join("\n"));
}

/// knowledge_save: a saved entry names the cluster it joins; none when the daemon sends null or nothing, or for a duplicate
#[rt::test]
async fn save_names_the_cluster_an_entry_joins() {
    let cited = entry();
    let cluster = |label: Value, size: i64| json!({ "label": label, "size": size });
    let first = json!({
        "citation": cite(&cited), "cluster": cluster(json!("Comparison pages"), 7),
        "similar": [copy_of(C, "Alternatives pages (copy)", 0.953, "c")]
    });
    let duplicate = json!({ "status": "duplicate", "collections": ["kc_ads0000000"], "cluster": cluster(json!("Paid ads"), 9) });
    let results = json!([
        saved(A, "Alternatives pages", first),
        saved(E, "New", json!({ "cluster": cluster(Value::Null, 3) })),
        saved(F, "Alone", json!({ "cluster": null })),
        saved(G, "Older daemon", json!({})),
        saved(B, "Old", duplicate)
    ]);
    let expected = [
        "Saved 4 entries, 1 already saved; linking queued.",
        &format!("- saved ke_aaaaaaaaaaaa · in SEO · cite: {}", cite(&cited)),
        r#"  joins cluster "Comparison pages" (7 entries)"#,
        r#"  possible duplicate of ke_cccccccccccc "Alternatives pages (copy)" (0.95) — if it is the same content, knowledge_merge the two"#,
        "- saved ke_eeeeeeeeeeee · in SEO · cite: [New](orquester-knowledge:entry/ke_eeeeeeeeeeee)",
        "  joins an unlabelled cluster (3 entries)",
        "- saved ke_ffffffffffff · in SEO · cite: [Alone](orquester-knowledge:entry/ke_ffffffffffff)",
        "- saved ke_gggggggggggg · in SEO · cite: [Older daemon](orquester-knowledge:entry/ke_gggggggggggg)",
        "- already saved as ke_bbbbbbbbbbbb (not saved again; the collections it is in now) · in Ads · cite: [Old](orquester-knowledge:entry/ke_bbbbbbbbbbbb)",
    ];
    assert_eq!(save_one(results).await, expected.join("\n"));
}
