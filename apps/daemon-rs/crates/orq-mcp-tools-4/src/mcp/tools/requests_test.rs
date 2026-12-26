//! Port of apps/daemon/src/mcp/tools/requests.test.ts
use super::super::direct_testing::{body_of, context, posts, refused, reply, run, tool, with};
use super::requests_family;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, UploadAttachmentResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::to_safe_tool_error;
use orq_mcp_2::mcp::attachments::MAX_ATTACHMENTS;
use orq_mcp_3::mcp::fixtures::{activity, chat_summary, head, shell_summary, snapshot, stamp};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::ToolCaller;
use rt::testing::{TempDir, temp_dir};
use rt::{Result, base64, json, re};
use serde_json::{Value, json};
use std::rc::Rc;
use zod::z;

const ANSWER: &str = "/api/sessions/c1/answer";
const DISMISS: &str = "/api/sessions/c1/dismiss";
const APPROVAL: &str = "/api/sessions/c1/approval";
const MODEL: &str = "claude-fable-5-1[1m]";

struct Harness {
    api: Rc<FakeDaemonApi>,
    _dir: TempDir,
}

impl Harness {
    fn new(sessions: Vec<Value>, snap: Value) -> Self {
        let dir = temp_dir("mcp-req-");
        let root = dir.path().to_owned();
        let project = format!("{root}/acme/api");
        std::fs::create_dir_all(&project).unwrap();
        let api = FakeDaemonApi::new();
        api.set_roots(&root);
        let here = json!({ "projectPath": project, "cwd": project });
        let thread = with(&snap, json!({ "head": with(&snap["head"], here.clone()) }));
        let sessions: Value = sessions.iter().map(|session| with(session, here.clone())).collect();
        api.on(DaemonMethod::Get, "/api/sessions", reply(200, sessions))
            .on(DaemonMethod::Get, "/api/sessions/c1/thread", reply(200, json!({ "kind": "snapshot", "thread": thread })))
            .on(DaemonMethod::Get, "/api/registry", reply(200, registry()))
            .on(DaemonMethod::Get, "/api/agent/providers", reply(200, providers()))
            .on(DaemonMethod::Get, "/api/agent-accounts", reply(200, accounts()));
        Self { api, _dir: dir }
    }

    /// A chat with a question open.
    fn asking(snap: Value) -> Self {
        Self::new(vec![with(chat_summary(), json!({ "hasPendingUserInput": true }))], snap)
    }

    fn idle() -> Self {
        Self::new(vec![json::to_value(&chat_summary()), json::to_value(&shell_summary())], json::to_value(&snapshot()))
    }

    /// `POST path` answers with `seq`.
    fn on(self, path: &str, seq: i64) -> Self {
        self.api.on(DaemonMethod::Post, path, reply(200, json!({ "seq": seq })));
        self
    }

    /// respond_to_request on the chat, as an external caller.
    async fn respond(&self, args: Value) -> Result<Value> {
        let args = with(json!({ "sessionId": "c1" }), args);
        run(&tool(requests_family(), "respond_to_request"), args, context(&self.api, "2026-09-22T12:00:00.000Z", ToolCaller::External)).await
    }

    async fn refuses(&self, args: Value) -> String {
        refused(self.respond(args).await, "INVALID_ARGUMENT")
    }

    fn uploaded(&self) -> Vec<String> {
        self.api.uploads.borrow().iter().map(|upload| upload.meta.name.clone()).collect()
    }
}

fn registry() -> Value {
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [
        { "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "chat": { "adapter": "claude" } },
        { "id": "grok", "kind": "agent", "name": "Grok Build", "bin": ["grok"], "enabled": false, "installState": "idle", "chat": { "adapter": "grok" } }
    ] })
}

fn providers() -> Value {
    let effort = json!({ "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] });
    json!({ "hostInstanceId": "h", "providers": [{
        "id": "claude", "refIds": ["claude"], "installed": true, "version": "2", "status": "ready", "auth": { "status": "authenticated" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [],
        "capabilities": { "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true, "compaction": { "type": "slash-command", "command": "/compact" } },
        "models": [{ "slug": "default", "name": "Default", "isDefault": true, "capabilities": { "optionDescriptors": [effort] } }, { "slug": "haiku", "name": "Haiku", "capabilities": null }]
    }] })
}

fn accounts() -> Value {
    json!({ "accounts": [
        { "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": null, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) },
        { "id": "acc-2", "agent": "codex", "label": "e@x.io", "email": "e@x.io", "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) }
    ], "defaults": { "claude": "acc-1", "codex": "acc-2", "grok": null } })
}

fn questions() -> [Value; 3] {
    [
        json!({ "id": "Which database?", "header": "DB", "question": "Which database?", "options": [{ "label": "Postgres", "description": "pg" }, { "label": "SQLite", "description": "lite" }], "multiSelect": false, "allowCustomAnswer": true }),
        json!({ "id": "Modules", "header": "Modules", "question": "Which modules?", "options": [{ "label": "Auth", "description": "" }, { "label": "Billing", "description": "", "value": "bill" }], "multiSelect": true, "allowCustomAnswer": false }),
        json!({ "id": "Token", "header": "Token", "question": "API token?", "options": [], "multiSelect": false, "allowCustomAnswer": true }),
    ]
}

/// A question without options.
fn free(id: &str, header: &str, question: &str) -> Value {
    json!({ "id": id, "header": header, "question": question, "options": [], "multiSelect": false, "allowCustomAnswer": true })
}

/// A snapshot with one blocking question request open.
fn pending(request_id: &str, questions: Value) -> Value {
    let input = json!({ "requestId": request_id, "createdAt": stamp(1), "dismissible": false, "questions": questions });
    with(snapshot(), json!({ "pending": { "approvals": [], "userInputs": [input] } }))
}

fn two_open() -> Value {
    pending("q5", json!([free("Log", "Log", "Attach the log"), free("Why", "Why", "Why did it fail?")]))
}

fn asked() -> Value {
    let [database, modules, token] = questions();
    let requested = json!({ "requestId": "q1", "dismissible": false, "questions": [database, modules, with(token, json!({ "isSecret": true }))] });
    with(pending("q1", questions().into_iter().collect()), json!({ "items": [with(activity("user-input.requested", requested), json!({ "kind": "activity" }))] }))
}

fn file(name: &str) -> Value {
    json!({ "name": name, "base64": base64::encode(name.as_bytes()) })
}

fn assert_detail(result: &Value) {
    assert_eq!(result["session"]["id"], "c1");
    assert_eq!(result["session"]["chat"]["model"], MODEL);
}

#[track_caller]
fn assert_names(message: &str, parts: &[&str]) {
    for part in parts {
        assert!(message.contains(part), "{part:?} in {message:?}");
    }
}

/// answer_question encodes single, multi (values over labels), custom text and index keys, and posts one /answer
#[rt::test]
async fn answers_are_encoded_and_posted_once() {
    let h = Harness::asking(asked()).on(ANSWER, 30);
    let r = h.respond(json!({ "answers": { "1": "Postgres", "Modules": ["Auth", "Billing"], "3": "sk-secret" } })).await.unwrap();
    assert_eq!(r["seq"], 30);
    assert_detail(&r);
    assert_eq!(posts(&h.api), 1);
    let body = body_of(&h.api, ANSWER);
    assert_eq!(body["requestId"], "q1");
    assert_eq!(body["answers"], json!({ "Which database?": "Postgres", "Modules": ["Auth", "bill"], "Token": "sk-secret" }));
    assert_eq!(body.get("attachmentsByQuestionId"), None);
}

/// answer_question: custom text where allowed, wrapped single→multi, unwrapped one-element arrays, case-insensitive labels
#[rt::test]
async fn answers_are_normalised_to_the_question() {
    let h = Harness::asking(asked()).on(ANSWER, 31);
    h.respond(json!({ "requestId": "q1", "answers": { "Which database?": ["mysql"], "Modules": "auth", "Token": "none" } })).await.unwrap();
    assert_eq!(body_of(&h.api, ANSWER)["answers"], json!({ "Which database?": "mysql", "Modules": ["Auth"], "Token": "none" }));
}

/// answer_question refusals: unanswered question, invalid selection without custom, secret with attachments, unknown key, wrong
/// requestId, none pending
#[rt::test]
async fn answer_refusals() {
    let h = Harness::asking(asked());
    assert_names(&h.refuses(json!({ "answers": { "1": "Postgres" } })).await, &["Modules"]);
    assert_names(&h.refuses(json!({ "answers": { "1": "Postgres", "Modules": ["Nope"], "Token": "x" } })).await, &["Auth", "Billing"]);
    let secret = json!({ "answers": { "1": "Postgres", "Modules": ["Auth"], "Token": "x" }, "attachments": { "Token": [{ "name": "a.txt", "base64": "YQ==" }] } });
    assert_names(&h.refuses(secret).await, &["Token"]);
    assert_names(&h.refuses(json!({ "answers": { "1": "Postgres", "Modules": ["Auth"], "Token": "x", "Bogus": "y" } })).await, &["Bogus"]);
    assert_names(&h.refuses(json!({ "requestId": "q9", "answers": {} })).await, &["q1"]);
    Harness::idle().refuses(json!({ "answers": {} })).await;
    assert_eq!(posts(&h.api), 0);
}

/// dismiss_question only for message-mode questions; resolve_approval validates the decision
#[rt::test]
async fn dismissals_and_decisions() {
    let options = json!([{ "decision": "accept", "label": "Approve" }, { "decision": "decline", "label": "Decline" }]);
    let open = json!({
        "approvals": [{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(1), "options": options }],
        "userInputs": [{ "requestId": "q3", "createdAt": stamp(1), "dismissible": true, "responseMode": "message", "questions": [free("x", "H", "X?")] }]
    });
    let chat = with(chat_summary(), json!({ "hasPendingUserInput": true, "hasPendingApprovals": true }));
    let h = Harness::new(vec![chat], with(snapshot(), json!({ "pending": open }))).on(DISMISS, 40).on(APPROVAL, 41);
    let dismissed = h.respond(json!({ "dismiss": true })).await.unwrap();
    assert_eq!(dismissed["seq"], 40);
    assert_detail(&dismissed);
    assert_eq!(body_of(&h.api, DISMISS)["requestId"], "q3");
    let decided = h.respond(json!({ "decision": "decline" })).await.unwrap();
    assert_eq!(decided["seq"], 41);
    assert_detail(&decided);
    let approval = body_of(&h.api, APPROVAL);
    assert_eq!((&approval["requestId"], &approval["decision"]), (&json!("r1"), &json!("decline")));
    assert_names(&h.refuses(json!({ "decision": "acceptAlways" })).await, &["accept", "decline"]);
    let blocking = Harness::asking(asked());
    assert_names(&blocking.refuses(json!({ "dismiss": true })).await, &["control_session {action: \"interrupt\"}"]);
}

/// answer_question validates every question before uploading any attachment
#[rt::test]
async fn questions_are_validated_before_uploads() {
    let h = Harness::asking(two_open());
    let message = h.refuses(json!({ "answers": {}, "attachments": { "Log": [{ "name": "app.log", "base64": "YQ==" }] } })).await;
    assert_names(&message, &["Why"]);
    assert_eq!(h.uploaded().len(), 0);
    assert_eq!(posts(&h.api), 0);
}

/// answer_question keys: an exact id beats a 1-based index, and a question named twice is refused
#[rt::test]
async fn an_exact_id_beats_an_index() {
    let choice = |id: &str, header: &str, question: &str, labels: [&str; 2]| {
        let options: Value = labels.iter().map(|label| json!({ "label": label, "description": "" })).collect();
        json!({ "id": id, "header": header, "question": question, "options": options, "multiSelect": false, "allowCustomAnswer": false })
    };
    let numbered = json!([choice("2", "Ship", "Ship it?", ["Yes", "No"]), choice("Env", "Env", "Which env?", ["prod", "staging"])]);
    let h = Harness::asking(pending("q6", numbered)).on(ANSWER, 33);
    // "2" is the first question's id, so it never reaches the second question by index.
    assert_names(&h.refuses(json!({ "answers": { "2": "Yes" } })).await, &["Env"]);
    // "1" (its index) and "2" (its id) both name the first question.
    assert_names(&h.refuses(json!({ "answers": { "1": "Yes", "2": "No", "Env": "prod" } })).await, &["Ship"]);
    assert_eq!(posts(&h.api), 0);
    h.respond(json!({ "answers": { "2": "No", "Env": "staging" } })).await.unwrap();
    assert_eq!(body_of(&h.api, ANSWER)["answers"], json!({ "2": "No", "Env": "staging" }));
}

/// answer_question reports every problem at once, treats blank answers as unanswered, dedupes selections and takes files only where the
/// GUI offers them
#[rt::test]
async fn every_problem_is_reported_at_once() {
    let h = Harness::asking(asked()).on(ANSWER, 34);
    let message = h.refuses(json!({ "answers": { "1": "Postgres", "Modules": ["Nope", "Auth", "Zilch"] } })).await;
    assert_names(&message, &["Nope", "Zilch", "Modules", "Token"]);
    assert_names(&h.refuses(json!({ "answers": { "1": "  ", "Modules": [], "Token": "x" } })).await, &["DB", "Modules"]);
    // The GUI offers no attachments on an options-only question (`allowsAnswerAttachments`).
    let files = json!({ "answers": { "1": "Postgres", "Modules": ["Auth"], "Token": "x" }, "attachments": { "Modules": [{ "name": "a.txt", "base64": "YQ==" }] } });
    assert_names(&h.refuses(files).await, &["Modules"]);
    assert_eq!(h.uploaded().len(), 0);
    assert_eq!(posts(&h.api), 0);
    h.respond(json!({ "answers": { "1": "Postgres", "Modules": ["Auth", "auth", "bill"], "Token": "x" } })).await.unwrap();
    assert_eq!(body_of(&h.api, ANSWER)["answers"]["Modules"], json!(["Auth", "bill"]));
}

/// answer_question: a blank answer beside files is normalized to an attachment-only answer
#[rt::test]
async fn a_blank_answer_beside_files_is_attachment_only() {
    let h = Harness::asking(pending("q2", json!([free("Upload", "U", "Upload the log")]))).on(ANSWER, 35);
    h.respond(json!({ "answers": { "Upload": " " }, "attachments": { "Upload": [{ "name": "app.log", "base64": "YQ==" }] } })).await.unwrap();
    let body = body_of(&h.api, ANSWER);
    assert_eq!(body["answers"], json!({ "Upload": "" }));
    assert_eq!(names_by_question(&body), json!({ "Upload": ["app.log"] }));
}

/// The names of the posted attachments, by question.
fn names_by_question(body: &Value) -> Value {
    let by_question = body["attachmentsByQuestionId"].as_object().unwrap();
    let names = |refs: &Value| refs.as_array().unwrap().iter().map(|r| r["name"].clone()).collect::<Value>();
    Value::Object(by_question.iter().map(|(id, refs)| (id.clone(), names(refs))).collect())
}

/// resolve_approval lists every pending id when several are open, and resolves the one requested
#[rt::test]
async fn several_pending_approvals_need_a_request_id() {
    let approvals = json!([{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(1) }, { "requestId": "r2", "requestKind": "file-change", "createdAt": stamp(2) }]);
    let snap = with(snapshot(), json!({ "pending": { "userInputs": [], "approvals": approvals } }));
    let h = Harness::new(vec![with(chat_summary(), json!({ "hasPendingApprovals": true }))], snap).on(APPROVAL, 42);
    assert_names(&h.refuses(json!({ "decision": "accept" })).await, &["r1, r2"]);
    // No advertised options: the default four apply, so acceptForSession is offered.
    assert_eq!(h.respond(json!({ "requestId": "r2", "decision": "acceptForSession" })).await.unwrap()["seq"], 42);
    let body = body_of(&h.api, APPROVAL);
    assert_eq!((&body["requestId"], &body["decision"]), (&json!("r2"), &json!("acceptForSession")));
}

/// answer_question answers a Codex async question (responseMode "message") that outlived its turn: one /answer, the host makes it a
/// message
#[rt::test]
async fn an_async_question_is_answered_not_messaged() {
    // Codex's request_user_input in async mode: dismissible, answered by a later user message; the turn that asked is over.
    let options = json!([{ "label": "staging", "description": "safe" }, { "label": "production", "description": "live" }]);
    let target = with(free("deploy_target", "Target", "Deploy to which environment?"), json!({ "options": options }));
    let question = json!({
        "requestId": "q7", "turnId": "t1", "createdAt": stamp(2), "dismissible": true, "responseMode": "message",
        "questions": [target, free("notes", "Notes", "Anything else?")]
    });
    let codex = with(chat_summary(), json!({ "refId": "codex", "hasPendingUserInput": true, "chatSessionStatus": "ready" }));
    let head = with(head(), json!({ "refId": "codex", "adapter": "codex" }));
    let snap = with(snapshot(), json!({ "head": head, "pending": { "approvals": [], "userInputs": [question] } }));
    let h = Harness::new(vec![codex], snap).on(ANSWER, 60);
    let r = h.respond(json!({ "answers": { "1": "Production", "notes": "after 18:00" } })).await.unwrap();
    assert_eq!(r["seq"], 60);
    assert_eq!(r["session"]["id"], "c1");
    // An answer, never a turn: the host turns it into the message.
    assert_eq!(posts(&h.api), 1);
    let mut body = body_of(&h.api, ANSWER);
    assert!(json::delete(body.as_object_mut().unwrap(), "commandId").unwrap().is_string());
    assert_eq!(body, json!({ "requestId": "q7", "answers": { "deploy_target": "production", "notes": "after 18:00" } }));
}

/// a refusal quotes the caller's text cut short, so the tail that helps — Options, Questions, Pending — always survives the 4 000 cap
#[rt::test]
async fn refusals_quote_the_caller_cut_short() {
    let h = Harness::asking(asked());
    let huge = "z".repeat(2 * 1024 * 1024);
    // The refusal as the caller reads it: through to_safe_tool_error, whose 4 000-character backstop cuts the tail.
    let refusal = async |args: Value| -> String {
        let error = h.respond(args).await.expect_err("answered");
        assert_eq!(error.downcast_ref::<ToolError>().unwrap().code, "INVALID_ARGUMENT");
        let message = to_safe_tool_error(&error).structured_content.message;
        assert!(message.chars().count() < 1_000, "{} characters", message.chars().count());
        message
    };
    // A huge answer to an options-only question: quoted cut, and the options still named after it.
    let options = re!(r"Modules.*Auth.*Billing");
    assert!(options.test(&refusal(json!({ "answers": { "1": "Postgres", "Modules": huge, "Token": "t" } })).await));
    // Seven huge picks on it: five quoted, then how many more.
    let picks: Vec<String> = (0..7).map(|i| format!("{i}{huge}")).collect();
    assert!(options.test(&refusal(json!({ "answers": { "1": "Postgres", "Modules": picks, "Token": "t" } })).await));
    // A huge unknown key: quoted cut, and the questions still listed.
    let mut answers = json!({ "1": "Postgres", "Modules": ["Auth"], "Token": "t" });
    answers[&huge] = "x".into();
    assert!(re!(r"Which database.*Modules.*Token").test(&refusal(json!({ "answers": answers })).await));
    // A huge requestId: quoted cut, and the pending ids still named.
    assert_names(&refusal(json!({ "requestId": huge, "answers": {} })).await, &["q1"]);
    assert_eq!(posts(&h.api), 0, "nothing was answered");
}

/// an empty requestId is refused, never read as omitted: with one request pending it would have acted on that one
#[rt::test]
async fn an_empty_request_id_is_refused() {
    let open = json!({
        "approvals": [{ "requestId": "r1", "requestKind": "command", "createdAt": stamp(1) }],
        "userInputs": [{ "requestId": "q3", "createdAt": stamp(1), "dismissible": true, "responseMode": "message", "questions": [free("x", "H", "X?")] }]
    });
    let chat = with(chat_summary(), json!({ "hasPendingUserInput": true, "hasPendingApprovals": true }));
    let h = Harness::new(vec![chat], with(snapshot(), json!({ "pending": open }))).on(APPROVAL, 50).on(DISMISS, 51).on(ANSWER, 52);
    let calls = [
        (json!({ "sessionId": "c1", "requestId": "", "decision": "accept" }), "r1"),
        (json!({ "sessionId": "c1", "requestId": "", "dismiss": true }), "q3"),
        (json!({ "sessionId": "c1", "requestId": "", "answers": { "1": "yes" } }), "q3"),
    ];
    let schema = z::object(tool(requests_family(), "respond_to_request").input.clone());
    for (args, named) in calls {
        assert!(schema.safe_parse(&args).is_err(), "the schema refuses an empty requestId: {args}");
        assert!(schema.safe_parse(&with(&args, json!({ "requestId": named }))).is_ok(), "{args}");
        assert_names(&h.refuses(args).await, &[named]);
    }
    assert_eq!(posts(&h.api), 0, "nothing was resolved, dismissed or answered");
}

/// answer_question validates every file of every question before uploading any, and slices the refs back per question
#[rt::test]
async fn files_are_validated_whole_and_sliced_back() {
    let h = Harness::asking(two_open()).on(ANSWER, 36);
    // The bad file is the second question's second file: flat index 2, reported as that question's attachments[1].
    let bad = json!({ "Log": [file("app.log")], "Why": [file("df.txt"), { "name": "bad.txt", "base64": "not base64!!" }] });
    assert_names(&h.refuses(json!({ "answers": { "Why": "disk full" }, "attachments": bad })).await, &["Why", "attachments[1]"]);
    let many: Vec<Value> = (0..=MAX_ATTACHMENTS).map(|i| file(&format!("{i}.log"))).collect();
    assert_names(&h.refuses(json!({ "answers": { "Why": "disk full" }, "attachments": { "Log": many } })).await, &["Log"]);
    assert_eq!(h.uploaded().len(), 0);
    assert_eq!(posts(&h.api), 0);
    let files = json!({ "Why": [file("df.txt"), file("du.txt")], "Log": [file("app.log")] });
    h.respond(json!({ "answers": { "Why": "disk full" }, "attachments": files })).await.unwrap();
    let body = body_of(&h.api, ANSWER);
    assert_eq!(body["answers"], json!({ "Log": "", "Why": "disk full" }));
    assert_eq!(names_by_question(&body), json!({ "Log": ["app.log"], "Why": ["df.txt", "du.txt"] }));
    assert_eq!(h.uploaded(), ["app.log", "df.txt", "du.txt"], "uploaded once, in question order");
}

/// answer_question: a host refusal while uploading names the question and that question's own attachment index
#[rt::test]
async fn an_upload_refusal_names_the_question() {
    let h = Harness::asking(two_open()).on(ANSWER, 37);
    h.api.on_upload(|session_id, meta, bytes| {
        let (status, value) = if meta.name == "df.txt" {
            (400, json!({ "error": { "code": "INVALID_COMMAND", "message": "Attachment exceeds the 50 MiB limit." } }))
        } else {
            (200, json!({ "type": "file", "id": format!("{session_id}-{}", meta.name), "name": meta.name, "sizeBytes": bytes.len() }))
        };
        UploadAttachmentResponse { status, value }
    });
    // df.txt is the SECOND question's FIRST file: flat index 1, reported as that question's attachments[0].
    let files = json!({ "Log": [file("app.log")], "Why": [file("df.txt"), file("du.txt")] });
    let message = refused(h.respond(json!({ "answers": { "Why": "disk full" }, "attachments": files })).await, "INVALID_COMMAND");
    assert_names(&message, &["Why", "attachments[0]", "Attachment exceeds the 50 MiB limit."]);
    assert_eq!(h.uploaded(), ["app.log", "df.txt"]);
    assert_eq!(posts(&h.api), 0, "nothing is sent after a refused upload");
}

/// respond_to_request takes exactly one of answers, dismiss and decision; attachments only beside answers
#[rt::test]
async fn exactly_one_response() {
    let h = Harness::idle();
    let wrong = [
        json!({}),
        json!({ "answers": { "1": "a" }, "dismiss": true }),
        json!({ "dismiss": true, "decision": "accept" }),
        json!({ "dismiss": true, "attachments": { "1": [{ "path": "x" }] } }),
    ];
    for args in wrong {
        h.refuses(args).await;
    }
    assert_eq!(h.api.calls.borrow().len(), 0, "refused before anything is read");
}
