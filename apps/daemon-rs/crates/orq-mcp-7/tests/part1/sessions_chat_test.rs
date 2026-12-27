//! Port of apps/daemon/src/mcp/tools/sessions.chat.test.ts
//!
//! The Sessions family for CHAT callers (unified MCP design 2026-10-15 §4.1, §5, §13 a–c), through THE executor with the approval-port
//! double: own project by default, `"all"` narrowed per mode (never a card), content omitted on metadata reads without content rights,
//! boundary cards for content reads and cross-project Act, own children = `agent_created` children only (a GUI fork is the user's), self,
//! the plan-mode data-change refusal, and respond_to_request answering provider questions only (an Orquester card id is not found there).
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{ApprovalFamily, ApprovalKind};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, ThreadHead, ThreadMessageItem, ThreadMessageRole, UNTRUSTED_NOTICE, agent_chat_routes};
use orq_mcp_3::mcp::fixtures::{activity, chat_summary, head, message, shell_summary, snapshot, stamp, turn};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ThreadCaller};
use rt::json;
use serde_json::{Value, json};
use std::rc::Rc;

const SECRET_GOAL: &str = "Ship the secret plan";

/// A chat's thread: a settled turn whose reply says who it is, an optional plan, pending requests.
fn thread(id: &str, over: Value) -> Value {
    let mut read = snapshot();
    read.head = ThreadHead { id: id.into(), runtime_mode: RuntimeMode::Auto, ..head() };
    read.turns = vec![turn()];
    let items = json!([message(ThreadMessageRole::User, &format!("ask {id}")), message(ThreadMessageRole::Assistant, &format!("reply of {id}"))]);
    with(with(json::to_value(&read), json!({ "items": items })), over)
}
fn question() -> Value {
    let asked = json!({
        "id": "db", "header": "DB", "question": "Which database?", "options": [{ "label": "Postgres", "description": "pg" }], "multiSelect": false,
        "allowCustomAnswer": true,
    });
    json!({ "requestId": "q1", "createdAt": stamp(1), "dismissible": false, "questions": [asked] })
}
fn secret_question() -> Value {
    let asked = json!({ "id": "tok", "header": "Token", "question": "API token?", "options": [], "multiSelect": false, "allowCustomAnswer": true });
    json!({ "requestId": "q2", "createdAt": stamp(1), "dismissible": false, "questions": [asked] })
}
fn pending(user_inputs: Value) -> Value {
    json!({ "pending": { "approvals": [], "userInputs": user_inputs } })
}

struct Rig {
    _root: Root,
    api: Rc<FakeDaemonApi>,
    port: Rc<FakeApprovalPort>,
    own: String,
    same: String,
    other: String,
}
impl Rig {
    fn new() -> Self {
        Self::with_threads(Vec::new(), None)
    }
    /// The tabs — the caller, siblings in each project class, its children (agent-made and a GUI fork), a terminal, and `extra` (id and
    /// title) in the own project — with their threads, `threads` replacing the plain ones.
    fn with_threads(threads: Vec<Value>, extra: Option<(&str, &str)>) -> Self {
        let root = Root::new("umcp-t7-", &["w/acme/api", "w/acme/web", "w/beta/app"]);
        let [own, same, other] = ["w/acme/api", "w/acme/web", "w/beta/app"].map(|path| root.join(path));
        let api = FakeDaemonApi::new();
        *api.fs_root.borrow_mut() = root.path.clone();
        *api.workspaces_dir.borrow_mut() = root.join("w");
        let goal = json!({ "goal": { "objective": SECRET_GOAL, "status": "active", "continuing": false } });
        let child_of_me = |relation: &str| {
            json!({ "lineage": { "parentThreadId": "me", "relation": relation, "createdAt": stamp(1), "agentCreated": true } })
        };
        let gui_fork = json!({ "lineage": { "parentThreadId": "me", "relation": "fork", "createdAt": stamp(1) } });
        let tab = |id: &str, project: &str, order: i64, over: Value| {
            let own = json!({ "id": id, "title": format!("Chat {id}"), "projectPath": project, "cwd": project, "order": order });
            with(with(json::to_value(&chat_summary()), own), over)
        };
        let mut sessions = vec![
            tab("me", &own, 1, json!({ "title": "Implement auth" })),
            tab("sib", &own, 2, goal.clone()),
            tab("child", &own, 3, child_of_me("opened")),
            tab("task", &own, 4, child_of_me("delegate")),
            tab("guifork", &own, 5, gui_fork),
            tab("web1", &same, 1, goal.clone()),
            tab("far", &other, 1, goal),
            tab("farkid", &other, 2, child_of_me("opened")),
            with(json::to_value(&shell_summary()), json!({ "id": "term", "projectPath": own, "cwd": own, "order": 6 })),
        ];
        if let Some((id, title)) = extra {
            sessions.push(tab(id, &own, 9, json!({ "title": title })));
        }
        let claude = json!({
            "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle",
            "chat": { "adapter": "claude" },
        });
        let listed = sessions.clone();
        api.serve_fn("GET", "/api/sessions", move |call| {
            let project = query(call, "projectPath").filter(|project| !project.is_empty());
            let wanted = |session: &&Value| project.as_ref().is_none_or(|project| session["projectPath"] == *project);
            reply(200, listed.iter().filter(wanted).collect::<Vec<_>>())
        })
        .serve("GET", "/api/registry", 200, json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [claude] }))
        .serve("GET", "/api/agent-accounts", 200, json!({ "accounts": [], "defaults": {} }))
        .serve("GET", "/api/workspaces", 200, json!([]))
        .serve("GET", "/api/accounts", 200, json!([]));
        for session in sessions.iter().filter(|session| session["kind"] == "agent-chat") {
            let id = &text_of(session, "id");
            let read = threads.iter().find(|read| read["head"]["id"] == **id).cloned().unwrap_or_else(|| thread(id, json!({})));
            let lineage = session.get("lineage").cloned().unwrap_or_default();
            let parent = match lineage.get("parentThreadId") {
                Some(parent) => json!({ "sessionId": parent, "title": "Implement auth", "exists": true }),
                None => Value::Null,
            };
            let child = json!({ "sessionId": "child", "title": "Chat child", "exists": true, "relation": "opened", "createdAt": stamp(1) });
            let delivery = json!({
                "kind": "reply", "mergeId": "m1", "parentSessionId": "web1", "childSessionId": "x", "queuedAt": stamp(2), "state": "queued",
                "preview": "words of another chat", "attempts": 0,
            });
            let relations = json!({
                "sessionId": id, "lineage": lineage, "parent": parent, "children": if id == "me" { json!([child]) } else { json!([]) },
                "pendingMerges": if id == "web1" { json!([delivery]) } else { json!([]) },
            });
            api.serve("GET", &agent_chat_routes::thread(id), 200, json!({ "kind": "snapshot", "thread": read }))
                .serve("GET", &agent_chat_routes::lineage(id), 200, relations)
                .serve("DELETE", &format!("/api/sessions/{id}"), 204, Value::Null);
            for command in ["interrupt", "compact", "answer", "session/stop"] {
                api.serve("POST", &format!("/api/sessions/{id}/{command}"), 200, json!({ "seq": 7 }));
            }
        }
        Self { _root: root, api, port: FakeApprovalPort::answering(ApprovalOutcome::approved("")), own, same, other }
    }
    /// The caller, Supervised.
    fn me(&self) -> ThreadCaller {
        self.me_in(RuntimeMode::ApprovalRequired)
    }
    fn me_in(&self, runtime_mode: RuntimeMode) -> ThreadCaller {
        ThreadCaller { title: "Implement auth".into(), call_id: "c".into(), runtime_mode, ..chat_of(&self.own) }
    }
    fn planning(&self) -> ThreadCaller {
        ThreadCaller { planning: true, ..self.me() }
    }
    fn workflow_owned(&self) -> ThreadCaller {
        ThreadCaller { workflow_owned: true, ..self.me() }
    }
    async fn call(&self, name: &str, args: Value) -> CallToolResult {
        self.call_as(self.me(), name, args).await
    }
    async fn call_as(&self, caller: ThreadCaller, name: &str, args: Value) -> CallToolResult {
        execute(&approvals(Some(&self.port)), &self.api, caller, name, args).await
    }
    /// The writes made.
    fn posts(&self) -> Vec<String> {
        let writes = calls(&self.api).into_iter().filter(|call| call["method"] == "POST" || call["method"] == "DELETE");
        writes.map(|call| format!("{} {}", text_of(&call, "method"), text_of(&call, "path"))).collect()
    }
}
fn on(session: &str, action: &str) -> Value {
    json!({ "sessionId": session, "action": action })
}

/// list_sessions: this chat's project by default, self marked; a terminal listed; nothing else
#[rt::test]
async fn list_sessions_own_project() {
    let r = Rig::new();
    let rows = ok(&r.call("list_sessions", json!({})).await)["sessions"].clone();
    assert_eq!(pluck(&rows, "id"), ["me", "sib", "child", "task", "guifork", "term"]);
    let own: Vec<String> = list(&rows).iter().filter(|row| json::truthy(&row["self"])).map(|row| text_of(row, "id")).collect();
    assert_eq!(own, ["me"]);
    assert_eq!(card_count(&r.port), 0);
}

/// list_sessions "all": narrowed below Full access to the workspace, never a card; content omitted below auto
#[rt::test]
async fn list_sessions_all_is_narrowed() {
    let find = |listed: &Value, id: &str| list(&listed["sessions"]).iter().find(|row| row["id"] == id).unwrap().clone();
    let all = || json!({ "project": "all", "kind": "chat" });
    let supervised = Rig::new();
    let narrowed = body(&supervised.call("list_sessions", all()).await);
    assert_eq!(narrowed["listed"], "workspace");
    assert_eq!(narrowed["excludedProjects"], 1, "beta/app (far) — a project counted once, for its chat tabs");
    // Its own agent-created children come along wherever they are (farkid, in another workspace); a GUI fork is the user's.
    let mut ids = pluck(&narrowed["sessions"], "id");
    ids.sort();
    assert_eq!(ids, ["child", "farkid", "guifork", "me", "sib", "task", "web1"]);
    let farkid = find(&narrowed, "farkid");
    assert_eq!(farkid["contentOmitted"], true, "listed as its own work, but another workspace's content stays out");
    let web = find(&narrowed, "web1");
    assert_eq!(web["contentOmitted"], true, "another project of the workspace, below auto: no content");
    assert!(web["chat"]["goal"].is_object());
    assert_eq!(web["chat"]["goal"].get("objective"), None);
    assert_eq!(find(&narrowed, "sib")["chat"]["goal"]["objective"], SECRET_GOAL, "own project: content");
    assert_matches_re!(text_of(&narrowed, "hint"), r"read_transcript asks for content access");
    assert_eq!(card_count(&supervised.port), 0);

    let r = Rig::new();
    let auto = body(&r.call_as(r.me_in(RuntimeMode::Auto), "list_sessions", all()).await);
    assert_eq!(auto["listed"], "workspace");
    assert_eq!(find(&auto, "web1").get("contentOmitted"), None);

    let r = Rig::new();
    let full = body(&r.call_as(r.me_in(RuntimeMode::FullAccess), "list_sessions", all()).await);
    assert_eq!(full["listed"], "all");
    assert_eq!(full.get("excludedProjects"), None);
    assert!(pluck(&full["sessions"], "id").contains(&"far".into()));
}

/// list_sessions of another workspace's project: a cross-workspace-read card below Full access (S13), none in it
#[rt::test]
async fn list_sessions_of_another_workspace() {
    let r = Rig::new();
    ok(&r.call("list_sessions", json!({ "project": "beta/app" })).await);
    assert_eq!(card_count(&r.port), 1);
    let shown = card(&r.port, 0);
    assert_eq!(shown.family, ApprovalFamily::CrossWorkspaceRead);
    assert_matches_re!(shown.title, r"beta\/app");
    let full = Rig::new();
    full.call_as(full.me_in(RuntimeMode::FullAccess), "list_sessions", json!({ "project": "beta/app" })).await;
    assert_eq!(card_count(&full.port), 0);
}

/// get_session (§13 a): another project's chat without content rights is metadata only, never a content card
#[rt::test]
async fn get_session_metadata_only() {
    let web = || json!({ "sessionId": "web1" });
    let r = Rig::with_threads(vec![thread("web1", with(pending(json!([question()])), json!({ "roster": [] })))], None);
    let result = body(&r.call("get_session", web()).await);
    assert_eq!(card_count(&r.port), 0, "same workspace metadata: no card");
    assert_eq!(result["contentOmitted"], true);
    assert_eq!(result["hint"], "read_transcript asks for content access");
    assert_eq!(result.get("notice"), None);
    let session = &result["session"];
    assert!(session.is_object());
    assert_eq!(session.get("lastReply"), None);
    assert_eq!(session["pending"], json!({ "approvals": 0, "questions": 1 }));
    assert!(session["chat"].is_object());
    assert_eq!(session["chat"]["goal"].get("objective"), None);
    assert!(result["pendingDeliveries"][0].is_object());
    assert_eq!(result["pendingDeliveries"][0].get("preview"), None, "a queued delivery's words are content");
    assert!(!json::stringify(&result).contains("reply of web1"));
    assert_eq!(result["threadRef"], json!({ "threadId": "web1", "title": "Chat web1", "relation": "thread" }));

    // From auto, the same workspace's content is readable: the whole detail, marked as another chat's words.
    let r = Rig::new();
    let auto = body(&r.call_as(r.me_in(RuntimeMode::Auto), "get_session", web()).await);
    assert_eq!(auto["notice"], UNTRUSTED_NOTICE);
    assert_eq!(auto["session"]["lastReply"]["text"], "reply of web1");
    assert_eq!(auto["pendingDeliveries"][0]["preview"], "words of another chat");
    assert_eq!(auto.get("contentOmitted"), None);
}

/// get_session: lineage, a delegate's settled reply as its result, and the caller itself
#[rt::test]
async fn get_session_lineage() {
    let r = Rig::new();
    let task = body(&r.call("get_session", json!({ "sessionId": "task" })).await);
    assert_eq!(task["result"], json!({ "text": "reply of task", "turnId": "t1" }));
    assert_eq!(task["session"].get("lastReply"), None);
    assert_eq!(task["lineage"]["relation"], "delegate");
    assert_eq!(task["lineage"]["parent"]["sessionId"], "me");
    assert_eq!(task["threadRef"]["relation"], "delegate");
    let own = body(&r.call("get_session", json!({ "sessionId": "me" })).await);
    assert_eq!(own.get("notice"), None, "its own words are no other chat's");
    assert_eq!(pluck(&own["lineage"]["children"], "sessionId"), ["child"]);
}

/// get_session of another workspace below Full access: a metadata card (S13); content still omitted after approval
#[rt::test]
async fn get_session_of_another_workspace() {
    let r = Rig::new();
    let far = || json!({ "sessionId": "far" });
    let result = body(&r.call_as(r.me_in(RuntimeMode::Auto), "get_session", far()).await);
    assert_eq!(card(&r.port, 0).family, ApprovalFamily::CrossWorkspaceRead);
    assert_eq!(result["contentOmitted"], true);
    r.port.answer_with(ApprovalOutcome::Denied { approval_id: String::new(), reason: Some("not that one".into()) });
    assert_eq!(code(&r.call("get_session", far()).await), "APPROVAL_DENIED");
}

/// read_transcript: own project free; another project below auto raises a boundary card naming the session — the content read is the card
#[rt::test]
async fn read_transcript_boundary() {
    let r = Rig::new();
    let own = body(&r.call("read_transcript", json!({ "sessionId": "sib" })).await);
    assert_eq!(own["notice"], UNTRUSTED_NOTICE);
    assert_eq!(own["threadRef"]["threadId"], "sib");
    assert_eq!(card_count(&r.port), 0);
    ok(&r.call("read_transcript", json!({ "sessionId": "web1" })).await);
    let shown = card(&r.port, 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Boundary, ApprovalFamily::CrossProjectRead));
    assert_matches_re!(shown.title, r"Chat web1.*acme\/web");
    assert!(!shown.sections.iter().any(|section| json::to_value(section)["kind"] == "code"), "a composed preview, not the raw arguments");
    let auto = Rig::new();
    auto.call_as(auto.me_in(RuntimeMode::Auto), "read_transcript", json!({ "sessionId": "web1" })).await;
    assert_eq!(card_count(&auto.port), 0);
}

/// search_sessions: own project by default; "all" narrowed per mode and never carded; a named other project follows the matrix
#[rt::test]
async fn search_sessions_scopes() {
    let searching = || {
        let r = Rig::new();
        let hits = [("sib", &r.own, "own"), ("web1", &r.same, "web"), ("far", &r.other, "far")];
        let hit = |(i, (id, project, word)): (usize, (&str, &String, &str))| {
            json!({
                "threadId": id, "projectPath": project, "title": "", "turnId": "t1", "ordinal": 1, "kind": "message", "id": (i + 1).to_string(),
                "role": "assistant", "activityKind": null, "snippet": format!("«build» {word}"), "at": stamp(1), "seq": i + 1,
            })
        };
        let hits: Vec<Value> = hits.into_iter().enumerate().map(hit).collect();
        r.api.serve_fn("GET", agent_chat_routes::SEARCH, move |call| {
            let project = query(call, "projectPath").filter(|project| !project.is_empty());
            let wanted = |hit: &&Value| project.as_ref().is_none_or(|project| hit["projectPath"] == *project);
            let hits: Vec<&Value> = hits.iter().filter(wanted).collect();
            reply(200, json!({ "query": "build", "hits": hits, "truncated": false, "indexed": true }))
        });
        r
    };
    let ids = |result: &CallToolResult| pluck(&body(result)["hits"], "sessionId");
    let all = || json!({ "query": "build", "project": "all" });

    let own = searching().call("search_sessions", json!({ "query": "build" })).await;
    assert_eq!(ids(&own), ["sib"]);
    assert_eq!(body(&own)["searched"], "own-project");
    assert_eq!(body(&own)["notice"], UNTRUSTED_NOTICE);

    let supervised = searching();
    let narrowed = supervised.call("search_sessions", all()).await;
    assert_eq!(ids(&narrowed), ["sib"]);
    assert_eq!(body(&narrowed)["searched"], "own-project");
    assert_eq!(body(&narrowed)["excludedProjects"], 2);
    assert_eq!(card_count(&supervised.port), 0);

    let auto = searching();
    let workspace = auto.call_as(auto.me_in(RuntimeMode::Auto), "search_sessions", all()).await;
    assert_eq!(ids(&workspace), ["sib", "web1"]);
    assert_eq!(body(&workspace)["searched"], "workspace");
    assert_eq!(body(&workspace)["excludedProjects"], 1);

    let full = searching();
    assert_eq!(ids(&full.call_as(full.me_in(RuntimeMode::FullAccess), "search_sessions", all()).await), ["sib", "web1", "far"]);

    let named = searching();
    let args = json!({ "query": "build", "project": "beta/app" });
    let other = named.call_as(named.me_in(RuntimeMode::Auto), "search_sessions", args).await;
    assert_eq!(card(&named.port, 0).family, ApprovalFamily::CrossWorkspaceRead);
    assert_eq!(ids(&other), ["far"]);
}

/// control_session: interrupt any chat but self; stop_process/compact/rewind/close only on agent-created children (§13 c)
#[rt::test]
async fn control_session_targets() {
    let r = Rig::new();
    // An interrupt only stops work.
    ok(&r.call("control_session", on("sib", "interrupt")).await);
    refused(&r.call("control_session", on("me", "interrupt")).await, "PERMISSION_DENIED");
    // A GUI fork is the user's.
    let gui = refused(&r.call("control_session", on("guifork", "close")).await, "PERMISSION_DENIED");
    assert_matches_re!(gui, r"chats this chat created");
    refused(&r.call("control_session", on("sib", "compact")).await, "PERMISSION_DENIED");
    let mut closed = body(&r.call("control_session", on("child", "close")).await);
    let thread_ref = closed.as_object_mut().unwrap().remove("threadRef").unwrap();
    assert_eq!(closed, json!({ "closed": true, "sessionId": "child" }));
    assert_eq!(thread_ref["relation"], "opened");
    assert_eq!(r.posts(), ["POST /api/sessions/sib/interrupt", "DELETE /api/sessions/child"]);
    // Rewind needs keepTurns.
    refused(&r.call("control_session", on("child", "rewind")).await, "INVALID_ARGUMENT");
}

/// control_session while planning: a data change is refused, stopping work is not
#[rt::test]
async fn control_session_while_planning() {
    let r = Rig::new();
    let compact = r.call_as(r.planning(), "control_session", on("child", "compact")).await;
    assert_matches_re!(refused(&compact, "PERMISSION_DENIED"), r"planning");
    ok(&r.call_as(r.planning(), "control_session", on("child", "interrupt")).await);
    assert_eq!(r.posts(), ["POST /api/sessions/child/interrupt"]);
}

/// control_session on an own child in another workspace: a cross-project Act card below Full access
#[rt::test]
async fn control_session_in_another_workspace() {
    let r = Rig::new();
    r.call_as(r.me_in(RuntimeMode::Auto), "control_session", on("farkid", "compact")).await;
    let shown = card(&r.port, 0);
    assert_eq!(shown.family, ApprovalFamily::CrossProject);
    assert_matches_re!(shown.title, r"Chat farkid.*beta\/app");
}

/// update_session: own title yes, own settings no; children only; never a broader mode
#[rt::test]
async fn update_session_rules() {
    let r = Rig::new();
    r.api.serve("PUT", "/api/sessions/me", 200, json!({})).serve("PUT", "/api/sessions/child", 200, json!({}));
    ok(&r.call("update_session", json!({ "sessionId": "me", "title": "Renamed" })).await);
    for args in [
        json!({ "sessionId": "me", "model": "haiku" }),
        json!({ "sessionId": "guifork", "title": "x" }),
        json!({ "sessionId": "sib", "title": "x" }),
    ] {
        refused(&r.call("update_session", args).await, "PERMISSION_DENIED");
    }
    let broader = r.call("update_session", json!({ "sessionId": "child", "runtimeMode": "full-access" })).await;
    assert_matches_re!(refused(&broader, "PERMISSION_DENIED"), r"broader");
    let kid = || json!({ "sessionId": "child", "title": "Kid" });
    ok(&r.call("update_session", kid()).await);
    // A data change while planning.
    refused(&r.call_as(r.planning(), "update_session", kid()).await, "PERMISSION_DENIED");
    // A caller mode the catalogue does not know is the narrowest (fail closed): no mode is allowed, not every one.
    let unknown = ThreadCaller { runtime_mode: "god-mode".into(), ..r.me() };
    let unknown = r.call_as(unknown, "update_session", json!({ "sessionId": "child", "runtimeMode": "approval-required" })).await;
    assert_matches_re!(refused(&unknown, "PERMISSION_DENIED"), r"allowed: none");
}

/// respond_to_request: own children's provider questions only; never a decision, a secret, or an Orquester card
#[rt::test]
async fn respond_to_request_rules() {
    // A secret question is flagged on its raw request row, as the provider asked it.
    let raw = with(secret_question()["questions"][0].clone(), json!({ "isSecret": true }));
    let row = activity("user-input.requested", json!({ "requestId": "q2", "questions": [raw] }));
    let threads = vec![
        thread("child", pending(json!([question()]))),
        thread("task", with(pending(json!([secret_question()])), json!({ "items": [row] }))),
        thread("sib", pending(json!([question()]))),
    ];
    let r = Rig::with_threads(threads, None);
    let answer = |session: &str| json!({ "sessionId": session, "answers": { "db": "Postgres" } });
    // A card id (an Orquester approval, which lives on its own route) is no provider request.
    let to_card = r.call("respond_to_request", with(answer("child"), json!({ "requestId": "a_1" }))).await;
    assert_matches_re!(refused(&to_card, "INVALID_ARGUMENT"), r"No pending question");
    // A decision is external only; a secret is the user's to give.
    refused(&r.call("respond_to_request", json!({ "sessionId": "child", "decision": "accept" })).await, "INVALID_ARGUMENT");
    refused(&r.call("respond_to_request", answer("sib")).await, "PERMISSION_DENIED");
    refused(&r.call("respond_to_request", answer("guifork")).await, "PERMISSION_DENIED");
    refused(&r.call("respond_to_request", json!({ "sessionId": "task", "answers": { "tok": "sk-x" } })).await, "PERMISSION_DENIED");
    assert!(r.posts().is_empty());
    ok(&r.call("respond_to_request", answer("child")).await);
    assert_eq!(r.posts(), ["POST /api/sessions/child/answer"]);
}

/// respond_to_request's boundary card lists an inline attachment by name and size, never its bytes
#[rt::test]
async fn respond_to_request_card_lists_attachments() {
    let r = Rig::with_threads(vec![thread("farkid", pending(json!([question()])))], None);
    let base64 = rt::base64::encode("x".repeat(3000));
    let args = json!({ "sessionId": "farkid", "answers": { "db": "see log" }, "attachments": { "db": [{ "name": "log.txt", "base64": base64 }] } });
    r.call_as(r.me_in(RuntimeMode::Auto), "respond_to_request", args).await;
    let shown = json::stringify(&card(&r.port, 0).sections);
    assert!(!shown.contains(&base64[..64]));
    assert_matches_re!(shown, r"log\.txt \(3000 bytes, inline\)");
    assert_matches_re!(shown, r"see log");
}

/// a workflow-owned caller's "all" is narrowed too, and a would-be card is a denial
#[rt::test]
async fn a_workflow_owned_caller() {
    let r = Rig::new();
    assert_eq!(body(&r.call_as(r.workflow_owned(), "list_sessions", json!({ "project": "all" })).await)["listed"], "workspace");
    refused(&r.call_as(r.workflow_owned(), "read_transcript", json!({ "sessionId": "web1" })).await, "PERMISSION_DENIED");
    assert_eq!(card_count(&r.port), 0);
}

/// §4.3: another chat's words are marked — list rows with goal text, and the session detail an Act returns
#[rt::test]
async fn another_chats_words_are_marked() {
    let r = Rig::with_threads(vec![thread("child", pending(json!([question()])))], None);
    r.api.serve("PUT", "/api/sessions/me", 200, json!({})).serve("PUT", "/api/sessions/child", 200, json!({}));
    let marked = Some(UNTRUSTED_NOTICE);
    for (name, args, notice, why) in [
        ("list_sessions", json!({}), marked, "sib's goal objective is another chat's words"),
        ("list_sessions", json!({ "kind": "terminal" }), None, "no chat"),
        ("control_session", on("sib", "interrupt"), marked, "an Act's detail"),
        ("update_session", json!({ "sessionId": "child", "title": "Kid" }), marked, "a child's detail"),
        ("update_session", json!({ "sessionId": "me", "title": "Me" }), None, "its own title: its own words"),
        ("respond_to_request", json!({ "sessionId": "child", "answers": { "db": "Postgres" } }), marked, "a child's detail"),
        ("control_session", on("child", "close"), None, "a closed tab returns no words"),
    ] {
        let result = ok(&r.call(name, args).await);
        assert_eq!(result.get("notice").and_then(Value::as_str), notice, "{name}: {why}");
        if name == "control_session" && notice.is_some() {
            assert_eq!(result.as_object().unwrap().keys().next().unwrap(), "notice");
        }
    }
}

/// the chat frame is measured: a 200-character CJK title cannot push get_turn_diff or read_tool_output past the result cap
#[rt::test]
async fn the_chat_frame_is_measured() {
    let (title, huge) = ("長".repeat(200), "x".repeat(90_000));
    let checkpoint = json!({
        "turnId": "t1", "checkpointTurnCount": 1, "checkpointRef": "r", "status": "ready", "files": [], "assistantMessageId": null, "completedAt": stamp(2),
    });
    let r = Rig::with_threads(vec![thread("cjk", json!({ "checkpoints": [checkpoint] }))], Some(("cjk", &title)));
    let item = ThreadMessageItem { id: "big".into(), ..message(ThreadMessageRole::Assistant, &huge) };
    r.api
        .serve("GET", &agent_chat_routes::turn_diff("cjk", 1), 200, json!({ "fromTurnCount": 0, "toTurnCount": 1, "diff": huge }))
        .serve("GET", &agent_chat_routes::item("cjk", "big"), 200, json!({ "item": item }));
    for (name, args) in [
        ("get_turn_diff", json!({ "sessionId": "cjk" })),
        ("read_tool_output", json!({ "sessionId": "cjk", "itemId": "big", "maxBytes": 55_000 })),
    ] {
        let result = r.call(name, args).await;
        let answer = body(&result);
        assert!(!(answer["truncated"] == true && answer.get("truncationNote").is_some()), "{name}: never cut by ok()");
        let size = block_text(&result, 0).len();
        assert!(size <= 60_000, "{name}: {size} bytes");
        assert_eq!(answer["threadRef"]["title"], title);
        assert_eq!(answer["notice"], UNTRUSTED_NOTICE);
    }
}

/// external callers through the executor: respond_to_request takes a decision; control_session argument errors come from scope, before any
/// read
#[rt::test]
async fn external_callers_through_the_executor() {
    let approval = json!({ "requestId": "r1", "requestKind": "command", "createdAt": stamp(1) });
    let r = Rig::with_threads(vec![thread("sib", json!({ "pending": { "approvals": [approval], "userInputs": [] } }))], None);
    r.api.serve("POST", "/api/sessions/sib/approval", 200, json!({ "seq": 9 }));
    let run = async |name: &str, args: Value| execute(&approvals(Some(&r.port)), &r.api, EXTERNAL, name, args).await;
    let decided = ok(&run("respond_to_request", json!({ "sessionId": "sib", "decision": "accept" })).await);
    assert_eq!(decided["seq"], 9);
    assert_eq!(decided.get("notice"), None, "external results carry no chat frame");
    let reads = calls(&r.api).len();
    let missing = run("control_session", on("sib", "stop_task")).await;
    assert_matches_re!(refused(&missing, "INVALID_ARGUMENT"), r"needs taskId");
    assert_eq!(calls(&r.api).len(), reads, "refused in scope: nothing read");
    assert_eq!(card_count(&r.port), 0);
}
