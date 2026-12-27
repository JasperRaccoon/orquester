//! Port of apps/daemon/src/mcp/tools/requests.ts
//!
//! Catalog family module `requests` (Provider requests: respond_to_request) (unified MCP design
//! 2026-10-15 §4 row 17, §4.1, D-21). It answers PROVIDER requests only — the questions and tool approvals in the thread snapshot.
//! Orquester cards (tool approvals, boundary and secret cards, an older build's toolset cards) have their own ids, are never in
//! that snapshot, and are answered only on their card route (§7.3, §12.1): an id of one is not found here.
use super::{fields, object, row, spread, tool_error};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{ApprovalPreviewFieldRow, ToolsetId};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, ApprovalDecision, AttachmentRef};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_2::mcp::addressing::caller_host_path;
use orq_mcp_2::mcp::attachments::{ATTACHMENT_INPUT_SCHEMA, AttachmentInput, MAX_ATTACHMENTS, UploadInlineAttachmentsOptions, upload_inline_attachments};
use orq_mcp_4::mcp::reads::{SendCommandOptions, read_thread, require_chat_session, send_command};
use orq_mcp_4::mcp::views::{PendingApprovalView, PendingQuestionView, QuestionView, chat_detail, pending_approval_views, pending_question_views};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, MUTATING, OrquesterTool, ScopeClaim, ScopeContext, ScopeReads, ScopeSelf, ThreadCaller, Tier,
    ToolCaller, ToolResultKind, ToolSpec, define_tool,
};
use orq_mcp_tools_3::mcp::tools::session_access::{SessionCardMore, chat_notice, chat_thread_ref, session_among_tabs, session_card, session_claim};
use orq_mcp_tools_3::mcp::tools::sessions::SESSION_ID_FIELD;
use rt::json::{Map, Value};
use rt::{Result, path, str16};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::rc::Rc;
use zod::z;

/// The decisions respond_to_request takes, in its schema's order.
const DECISIONS: &[ApprovalDecision] = &[
    ApprovalDecision::Accept,
    ApprovalDecision::AcceptForSession,
    ApprovalDecision::AcceptAlways,
    ApprovalDecision::Decline,
    ApprovalDecision::Cancel,
];

/// How many of the caller's values one refusal quotes; the rest are counted.
const MAX_QUOTED_VALUES: usize = 5;

const OWN_CHILDREN_RESPOND: &str = "respond_to_request answers only the questions of chats this chat created (create_session, fork_session); the user answers the rest.";

fn invalid(message: impl Into<String>) -> rt::Error {
    tool_error("INVALID_ARGUMENT", message)
}

/// The caller's values as a refusal quotes them: each cut to MAX_ECHO_CHARS, at most MAX_QUOTED_VALUES of them, then how many more.
/// A caller's text is of any length: quoted whole it would push a refusal past the 4 000-character backstop, which cuts the part
/// that helps (the options, the questions, the pending ids).
fn quote_values<S: AsRef<str>>(values: &[S]) -> String {
    let quoted: Vec<String> = values.iter().take(MAX_QUOTED_VALUES).map(|v| format!("\"{}\"", clip_text(v.as_ref(), MAX_ECHO_CHARS))).collect();
    let quoted = quoted.join(", ");
    if values.len() > MAX_QUOTED_VALUES { format!("{quoted} and {} more", values.len() - MAX_QUOTED_VALUES) } else { quoted }
}

trait Request {
    fn request_id(&self) -> &str;
}

impl Request for PendingQuestionView {
    fn request_id(&self) -> &str {
        &self.request_id
    }
}

impl Request for PendingApprovalView {
    fn request_id(&self) -> &str {
        &self.request_id
    }
}

fn pick<T: Request>(rows: Vec<T>, request_id: Option<&str>, noun: &str) -> Result<T> {
    let ids: Vec<&str> = rows.iter().map(Request::request_id).collect();
    let ids = ids.join(", ");
    if let Some(request_id) = request_id {
        return rows.into_iter().find(|r| r.request_id() == request_id).ok_or_else(|| {
            let pending = if ids.is_empty() { "none" } else { &ids };
            invalid(format!("No pending {noun} with requestId {}. Pending: {pending}.", quote_values(&[request_id])))
        });
    }
    if rows.len() > 1 {
        return Err(invalid(format!("Several {noun}s are pending; pass requestId ({ids}).")));
    }
    rows.into_iter().next().ok_or_else(|| invalid(format!("No pending {noun} on this session.")))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Answer {
    One(String),
    Many(Vec<String>),
}

impl Answer {
    fn items(&self) -> &[String] {
        match self {
            Self::One(text) => std::slice::from_ref(text),
            Self::Many(items) => items,
        }
    }

    /// "", whitespace or [] is the GUI's unanswered state; files alone then answer the question, as "".
    fn is_blank(&self) -> bool {
        self.items().iter().all(|s| str16::trim(s).is_empty())
    }
}

struct Batch<'a> {
    q: &'a QuestionView,
    files: &'a [AttachmentInput],
}

fn name_of(q: &QuestionView) -> &str {
    if q.header.is_empty() { &q.question } else { &q.header }
}

/// Resolve each key to its question, by index: an exact id wins over a 1-based index (spec §7.5); unknown keys and a question named
/// twice are reported, never guessed.
fn by_question<'a, T>(
    map: Option<&'a IndexMap<String, T>>,
    questions: &[QuestionView],
    unknown: &mut IndexSet<String>,
    errors: &mut Vec<String>,
) -> IndexMap<i64, &'a T> {
    let mut out = IndexMap::new();
    for (key, value) in map.into_iter().flatten() {
        let Some(q) = questions.iter().find(|x| x.id == *key).or_else(|| questions.iter().find(|x| x.index.to_string() == *key)) else {
            unknown.insert(key.clone());
            continue;
        };
        if out.contains_key(&q.index) {
            errors.push(format!("\"{}\" is named twice, by its id and by its index {}.", name_of(q), q.index));
        } else {
            out.insert(q.index, value);
        }
    }
    out
}

fn option_value<'q>(q: &'q QuestionView, text: &str) -> Option<&'q str> {
    let norm = |s: &str| str16::trim(s).to_lowercase();
    let exact = q.options.iter().find(|o| o.value.as_deref() == Some(text) || o.label == text);
    let wanted = norm(text);
    let loose = exact.or_else(|| q.options.iter().find(|o| norm(&o.label) == wanted || o.value.as_deref().is_some_and(|value| norm(value) == wanted)));
    loose.map(|o| o.value.as_deref().unwrap_or(&o.label))
}

/// Encode one non-blank answer exactly as the GUI card does (spec §7.5): an option's value ?? label, several on multiSelect, else the
/// custom text. `Err` is the problem's text.
fn encode_answer(q: &QuestionView, raw: &Answer) -> std::result::Result<Answer, String> {
    let not_options = |texts: &[&str], hint: &str| {
        let labels: Vec<&str> = q.options.iter().map(|o| o.label.as_str()).collect();
        let are = if texts.len() == 1 { "is not an option" } else { "are not options" };
        format!("{} {are} of \"{}\". Options: {}.{hint}", quote_values(texts), name_of(q), labels.join(", "))
    };
    if q.multi_select {
        if let Answer::One(text) = raw
            && option_value(q, text).is_none()
        {
            return if q.allow_custom_answer { Ok(Answer::One(str16::trim(text).to_owned())) } else { Err(not_options(&[text], "")) };
        }
        let mut values: Vec<String> = vec![];
        let mut bad: Vec<&str> = vec![];
        for item in raw.items() {
            match option_value(q, item) {
                None => bad.push(item),
                Some(value) if !values.iter().any(|v| v == value) => values.push(value.to_owned()),
                Some(_) => {}
            }
        }
        if bad.is_empty() {
            return Ok(Answer::Many(values));
        }
        return Err(not_options(&bad, if q.allow_custom_answer { " Pass a string for a custom answer." } else { "" }));
    }
    let [text] = raw.items() else { return Err(format!("\"{}\" takes one answer.", name_of(q))) };
    match option_value(q, text) {
        Some(value) => Ok(Answer::One(value.to_owned())),
        None if q.allow_custom_answer => Ok(Answer::One(str16::trim(text).to_owned())),
        None => Err(not_options(&[text], "")),
    }
}

/// Every question's files in ONE upload call, which validates them all before sending any (§8), so a bad file anywhere leaves
/// nothing uploaded. The refs come back in input order and are sliced back per question.
async fn upload_all(api: &dyn DaemonApi, caller: Option<&ThreadCaller>, session_id: &str, batches: &[Batch<'_>]) -> Result<IndexMap<String, Vec<AttachmentRef>>> {
    let flat: Vec<AttachmentInput> = batches.iter().flat_map(|b| b.files.iter().cloned()).collect();
    if flat.is_empty() {
        return Ok(IndexMap::new());
    }
    // The per-question cap is pass 1's.
    let refs = upload_inline_attachments(api, session_id, &flat, UploadInlineAttachmentsOptions { max: Some(flat.len()), caller }).await;
    let mut refs = refs.map_err(|error| point_at_question(error, batches))?.into_iter();
    Ok(batches.iter().map(|batch| (batch.q.id.clone(), refs.by_ref().take(batch.files.len()).collect())).collect())
}

/// Point a refusal's flat `attachments[i]` back at the question it belongs to and that question's own index.
fn point_at_question(error: rt::Error, batches: &[Batch<'_>]) -> rt::Error {
    let Some(refusal) = error.downcast_ref::<ToolError>() else { return error };
    let found = refusal.message.strip_prefix("attachments[").and_then(|rest| rest.split_once(']'));
    let Some((Ok(mut index), tail)) = found.map(|(digits, tail)| (digits.parse::<usize>(), tail)) else { return error };
    for Batch { q, files } in batches {
        if index < files.len() {
            let message = format!("Attachments for \"{}\": attachments[{index}]{tail}", name_of(q));
            return ToolError { message, ..refusal.clone() }.into();
        }
        index -= files.len();
    }
    error
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RespondArgs {
    session_id: String,
    request_id: Option<String>,
    answers: Option<IndexMap<String, Answer>>,
    attachments: Option<IndexMap<String, Vec<AttachmentInput>>>,
    dismiss: Option<bool>,
    decision: Option<ApprovalDecision>,
}

impl RespondArgs {
    fn dismisses(&self) -> bool {
        self.dismiss == Some(true)
    }

    /// Exactly one of `answers`, `dismiss` and `decision`; attachments only beside answers.
    fn check(&self) -> Result<()> {
        let given = [self.answers.is_some(), self.dismisses(), self.decision.is_some()].into_iter().filter(|given| *given).count();
        if given != 1 {
            return Err(invalid("Give exactly one of answers, dismiss: true or decision."));
        }
        if self.attachments.is_some() && self.answers.is_none() {
            return Err(invalid("attachments go with answers."));
        }
        Ok(())
    }
}

/// Send one command and answer with its seq and the session's detail.
async fn send(api: &dyn DaemonApi, session_id: &str, name: AgentChatCommandName, body: Value) -> Result<Map<String, Value>> {
    let seq = send_command(api, session_id, name, body, SendCommandOptions::default()).await?.seq;
    Ok(object(json!({ "seq": seq, "session": rt::json::to_value(&chat_detail(api, session_id).await?) })))
}

/// Answer a pending question, every question at once.
async fn answer(api: &dyn DaemonApi, args: &RespondArgs, caller: &ToolCaller) -> Result<Map<String, Value>> {
    let chat = caller.thread();
    require_chat_session(api, &args.session_id).await?;
    let snap = read_thread(api, &args.session_id).await?;
    let req = pick(pending_question_views(&snap), args.request_id.as_deref(), "question")?;
    // A secret question asks the USER for a secret: no secret value passes through a chat agent (§12.5, D-11).
    if chat.is_some() && req.questions.iter().any(|q| q.is_secret) {
        let message = format!("Question \"{}\" asks for a secret: only the user answers it, in that chat's tab.", req.request_id);
        return Err(tool_error("PERMISSION_DENIED", message));
    }
    // Pass 1 validates the whole request and reports every problem at once: nothing is uploaded unless it all passes.
    let mut errors: Vec<String> = vec![];
    let mut unknown: IndexSet<String> = IndexSet::new();
    let given = by_question(args.answers.as_ref(), &req.questions, &mut unknown, &mut errors);
    let attached = by_question(args.attachments.as_ref(), &req.questions, &mut unknown, &mut errors);
    if !unknown.is_empty() {
        let unknown: Vec<&String> = unknown.iter().collect();
        let are = if unknown.len() == 1 { "is not a question" } else { "are not questions" };
        let questions: Vec<String> = req.questions.iter().map(|q| format!("{}: {}", q.index, q.id)).collect();
        errors.push(format!("{} {are} of this request. Questions: {}.", quote_values(&unknown), questions.join(" | ")));
    }
    let mut answers: IndexMap<&str, Answer> = IndexMap::new();
    let mut batches: Vec<Batch<'_>> = vec![];
    let mut missing: Vec<&str> = vec![];
    for q in &req.questions {
        let files: &[AttachmentInput] = attached.get(&q.index).map_or(&[], |files| files);
        // The GUI offers files only beside a custom answer, and never on a secret (`allowsAnswerAttachments`); refused files never
        // stand in for the answer.
        let files_allowed = q.allow_custom_answer && !q.is_secret;
        if !files.is_empty() && !files_allowed {
            errors.push(if q.is_secret {
                format!("\"{}\" is a secret field and takes no attachments.", name_of(q))
            } else {
                format!("\"{}\" takes only its listed options, so no attachments.", name_of(q))
            });
        } else if files.len() > MAX_ATTACHMENTS {
            errors.push(format!("\"{}\" takes at most {MAX_ATTACHMENTS} attachments.", name_of(q)));
        } else if !files.is_empty() {
            batches.push(Batch { q, files });
        }
        let Some(raw) = given.get(&q.index).filter(|raw| !raw.is_blank()) else {
            if !files.is_empty() && files_allowed {
                answers.insert(&q.id, Answer::One(String::new()));
            } else {
                missing.push(name_of(q));
            }
            continue;
        };
        match encode_answer(q, raw) {
            Ok(value) => {
                answers.insert(&q.id, value);
            }
            Err(error) => errors.push(error),
        }
    }
    if !missing.is_empty() {
        errors.push(format!("Every question must be answered. Missing: {}.", missing.join(", ")));
    }
    if !errors.is_empty() {
        return Err(invalid(errors.join(" ")));
    }
    // Pass 2 uploads every file in question order, in one call that validates them all first, before the command (§8.3).
    let attachments_by_question_id = upload_all(api, chat, &args.session_id, &batches).await?;
    let mut body = json!({ "requestId": req.request_id, "answers": answers });
    if !attachments_by_question_id.is_empty() {
        body["attachmentsByQuestionId"] = rt::json::to_value(&attachments_by_question_id);
    }
    send(api, &args.session_id, AgentChatCommandName::Answer, body).await
}

/// Close a dismissible question without answering it.
async fn dismiss(api: &dyn DaemonApi, args: &RespondArgs) -> Result<Map<String, Value>> {
    require_chat_session(api, &args.session_id).await?;
    let snap = read_thread(api, &args.session_id).await?;
    let req = pick(pending_question_views(&snap), args.request_id.as_deref(), "question")?;
    if !req.dismissible {
        return Err(invalid(format!(
            "Question \"{}\" blocks the agent and cannot be dismissed; answer it, or stop the turn with control_session {{action: \"interrupt\"}}.",
            req.request_id
        )));
    }
    send(api, &args.session_id, AgentChatCommandName::Dismiss, json!({ "requestId": req.request_id })).await
}

/// Decide a provider tool approval with one of its offered decisions. External only.
async fn decide(api: &dyn DaemonApi, args: &RespondArgs, decision: ApprovalDecision) -> Result<Map<String, Value>> {
    require_chat_session(api, &args.session_id).await?;
    let snap = read_thread(api, &args.session_id).await?;
    let req = pick(pending_approval_views(&snap), args.request_id.as_deref(), "approval")?;
    if !req.decisions.iter().any(|d| d.decision == decision) {
        let offered: Vec<&str> = req.decisions.iter().map(|d| d.decision.as_str()).collect();
        return Err(invalid(format!("\"{decision}\" is not offered for this request. Offered: {}.", offered.join(", "))));
    }
    send(api, &args.session_id, AgentChatCommandName::Approval, json!({ "requestId": req.request_id, "decision": decision })).await
}

/// The attachment `{path}`s a call names, as the upload resolves them (under the sandbox root, `caller_host_path`).
fn attachment_paths(api: &dyn DaemonApi, caller: &ThreadCaller, attachments: Option<&IndexMap<String, Vec<AttachmentInput>>>) -> Result<Vec<String>> {
    let root = api.fs_root();
    let mut paths = vec![];
    for file in attachments.into_iter().flat_map(IndexMap::values).flatten() {
        if let AttachmentInput::Path { path: file } = file {
            paths.push(path::resolve(&[&root, &caller_host_path(Some(caller), file, &root)?]));
        }
    }
    Ok(paths)
}

async fn respond_scope(args: RespondArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    args.check()?;
    let paths = match ctx.caller.thread() {
        Some(caller) => attachment_paths(&*ctx.api, caller, args.attachments.as_ref())?,
        None => vec![],
    };
    let claim = ScopeClaim {
        reads: ScopeReads::None,
        writes: true,
        self_: Some(ScopeSelf::Refuse),
        own_children_only: Some(OWN_CHILDREN_RESPOND.to_owned()),
        ..Default::default()
    };
    let claim = session_claim(&ctx, &args.session_id, claim).await?;
    Ok(if paths.is_empty() { claim } else { ScopeClaim { paths: Some(paths), ..claim } })
}

/// A file by name (a path, or an inline file's name and size), never its bytes.
fn file_label(file: &AttachmentInput) -> String {
    match file {
        AttachmentInput::Path { path } => path.clone(),
        AttachmentInput::Inline { name, base64, .. } => {
            let length = str16::len(&rt::re!(r"\s+", "g").replace(base64, ""));
            format!("{name} ({} bytes, inline)", length * 3 / 4)
        }
    }
}

async fn respond_card(args: RespondArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let action = if args.dismisses() {
        "dismiss a question of"
    } else if args.decision.is_some() {
        "decide a tool approval of"
    } else {
        "answer a question of"
    };
    let mut rows: Vec<ApprovalPreviewFieldRow> = vec![];
    if let Some(request_id) = &args.request_id {
        rows.push(row("Request", request_id));
    }
    if let Some(decision) = args.decision {
        rows.push(row("Decision", decision.as_str()));
    }
    let mut sections = vec![];
    if let Some(answers) = &args.answers {
        sections.push(fields("Answers", answers.iter().map(|(key, value)| row(key, value.items().join(", "))).collect()));
    }
    if let Some(attachments) = &args.attachments {
        let rows = attachments.iter().flat_map(|(key, files)| files.iter().map(move |file| row(key, file_label(file)))).collect();
        sections.push(fields("Attachments", rows));
    }
    session_card(&ctx, &args.session_id, action, rows, SessionCardMore { sections, ..Default::default() }).await
}

async fn run_respond(args: RespondArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let (api, caller) = (&*ctx.api, &ctx.caller);
    args.check()?;
    let result = match args.decision {
        Some(decision) => decide(api, &args, decision).await?,
        None if args.dismisses() => dismiss(api, &args).await?,
        None => answer(api, &args, caller).await?,
    };
    if caller.thread().is_none() {
        return Ok(result);
    }
    let tabs = session_among_tabs(api, &args.session_id).await?;
    // The detail carries the target's words (its last reply, plan, requests): marked as another chat's data (§4.3).
    let mut out = chat_notice(caller, &args.session_id);
    spread(&mut out, result);
    spread(&mut out, chat_thread_ref(caller, &tabs.sessions, &tabs.summary, None));
    Ok(out)
}

fn respond_to_request() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "respond_to_request".into(),
        title: "Respond to a request".into(),
        description: "Answer or dismiss an agent's pending question, or decide a provider tool approval (ids, options: get_session). answers: question id or 1-based index → an option's label/value, custom text where allowCustomAnswer, or an array on multiSelect. Orquester's approval cards in a chat are not requests: the user answers those.".into(),
        input: z::shape([
            ("sessionId", SESSION_ID_FIELD.clone()),
            // min(1): an empty requestId is not an omitted one. Read as omitted, it would act on the one request pending.
            ("requestId", z::string().min(1).optional().describe("The request id from get_session; omit when exactly one is pending.")),
            ("answers", z::record_of(z::union([z::string(), z::array(z::string())])).optional().describe("questionId (or index) → answer.")),
            (
                "attachments",
                z::record_of(z::array(ATTACHMENT_INPUT_SCHEMA.clone()).max(MAX_ATTACHMENTS)).optional().describe("questionId (or index) → attachments."),
            ),
            ("dismiss", z::literal(true).optional().describe("Close a dismissible question unanswered.")),
            ("decision", z::enum_(DECISIONS.iter().map(|decision| decision.as_str())).optional().describe("A tool approval's decision.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::ChatExtras,
        tier: Tier::Act.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, respond_scope, run_respond)
            .with_chat_note("Only questions of chats you created; never approvals or secret questions.")
            .with_external_note("decision quirks: on Claude acceptAlways denies; on OpenCode acceptForSession/acceptAlways mean 'always' for the directory.")
            .with_external_only_input(&["decision"])
            .with_approval(respond_card),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([respond_to_request()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn requests_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "requests_test.rs"]
mod requests_test;
