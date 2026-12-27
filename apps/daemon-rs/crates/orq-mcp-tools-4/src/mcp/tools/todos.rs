//! Port of apps/daemon/src/mcp/tools/todos.ts
//!
//! Catalog family module `todos` (Notes: list_todos, update_todos) — unified MCP design 2026-10-15 §4 rows 22–23.
//! Both audiences; Read / Act in the `notes` toolset. Every read and write goes through `/api/todos` (`../todo_tools.rs`, D-19).
//!
//! Scope: a project's lists claim that project (the gate's matrix, §5.2). A workspace's own lists belong to no project: they claim
//! that workspace (`ScopeClaim::workspaces`). In the caller's own workspace they are the caller's; in another workspace the S13 rule
//! applies as for a project there — a read below Full access is a card, a write always a card — and never a grant.
use super::{object, object_of, set, tool_error};
use orq_api_5::api_pkg::{TodoItemRef, ToolsetId, UpdateTodoRequest};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, clip_text, fit_json_bytes, result_bytes};
use orq_mcp_1::mcp::todo_tools::{
    TodoProjection, TodoSelector, create_todo_list, delete_todo_list, list_todo_lists, todo_list_ref, toggle_todo_item, update_todo_list,
};
use orq_mcp_2::mcp::addressing::resolve_project;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolAnnotations, ToolResultKind,
    ToolSpec, closed_world, define_tool,
};
use rt::Result;
use rt::json::{self, Map, Value};
use rt::path::{basename, join};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::{Schema, z};

const CHAT_DEFAULT_NOTE: &str = "Without workspace or project: this chat's project.";
/// The most of a list's name, or of a toggled item, a result keeps when even an empty body leaves it over one result.
const LAST_RESORT_TEXT_CHARS: i64 = 200;

rt::string_enum! {
    /// update_todos' `action`.
    enum UpdateAction { Create = "create", Update = "update", Toggle = "toggle", Delete = "delete" }
}

/// `min(1)`, and an absent field told from an empty one below: an empty field is a field given, never read as omitted; beside the
/// other one it would put the list in the other scope.
fn scope_fields() -> [(&'static str, Schema); 2] {
    [
        ("workspace", z::string().min(1).optional().describe("A workspace's own lists. Pass this or project.")),
        ("project", z::string().min(1).optional().describe("A project's lists: \"<workspace>/<project>\" or a path.")),
    ]
}

/// The two scope fields as given.
#[derive(Deserialize)]
struct ScopeArgs {
    workspace: Option<String>,
    project: Option<String>,
}

/// Exactly one of `workspace` / `project`, the project resolved like every other tool's. A chat caller naming neither means its own
/// project (§5.1).
async fn selector_of(args: &ScopeArgs, ctx: &ScopeContext) -> Result<TodoSelector> {
    let own = ctx.caller.thread().filter(|caller| !caller.project_path.is_empty() && !caller.workspace.is_empty());
    let project = match (&args.workspace, &args.project, own) {
        (None, None, Some(caller)) => {
            return Ok(TodoSelector { workspace: caller.workspace.clone(), project: Some(basename(&caller.project_path)) });
        }
        (Some(workspace), None, _) => return Ok(TodoSelector { workspace: workspace.clone(), project: None }),
        (None, Some(project), _) => project,
        _ => return Err(tool_error("INVALID_ARGUMENT", "Pass exactly one of workspace or project.")),
    };
    let names = resolve_project(&*ctx.api, project, ctx.caller.thread()).await?;
    // resolve_project only returns a `<workspace>/<project>` directory; the guard narrows the types.
    let (Some(workspace), Some(name)) = (json::non_empty(names.workspace.as_deref()), json::non_empty(names.name.as_deref())) else {
        return Err(tool_error("PROJECT_NOT_FOUND", "Todo lists need a project inside a workspace."));
    };
    Ok(TodoSelector { workspace: workspace.to_owned(), project: Some(name.to_owned()) })
}

/// What a call on `sel`'s lists claims (see the module notes).
async fn claim_for(sel: &TodoSelector, ctx: &ScopeContext, access: Tier) -> Result<ScopeClaim> {
    todo_list_ref(&*ctx.api, sel).await?; // PROJECT_NOT_FOUND before anything is judged
    let read = access == Tier::Read;
    let claim = ScopeClaim { reads: if read { ScopeReads::Metadata } else { ScopeReads::None }, writes: !read, ..Default::default() };
    Ok(match &sel.project {
        Some(project) => ScopeClaim { projects: vec![join(&[&ctx.api.workspaces_dir(), &sel.workspace, project])], ..claim },
        // A workspace's own lists: the gate classifies the workspace against the caller's (S13).
        None => ScopeClaim { workspaces: Some(vec![sel.workspace.clone()]), ..claim },
    })
}

/// `value` (one list's `body` and the fields around it) within one result, as `wrap` places it there: whole when it fits; else its
/// body cut to the head that fits, marked `bodyTruncated: true`, and everything else whole. Only a text of tens of KB that leaves no
/// room even for an empty body (`spare`: a list's name, a toggled item) is cut too. The result always fits, so `ok()` never has to
/// cut it: a SUCCESSFUL write must never read as a failed one, as a client that retried a flip on that would undo it.
fn fit_body(value: Map<String, Value>, wrap: impl Fn(&Map<String, Value>) -> Value, spare: &str) -> Map<String, Value> {
    let fits = |value: &Map<String, Value>| result_bytes(&wrap(value)) <= MAX_RESULT_BYTES;
    // Its body empty and marked: what everything else takes.
    let emptied = |value: &Map<String, Value>| {
        let mut cut = value.clone();
        set(&mut cut, "body", "");
        set(&mut cut, "bodyTruncated", true);
        cut
    };
    if fits(&value) {
        return value;
    }
    let text = |value: &Map<String, Value>, key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let mut base = value;
    if !fits(&emptied(&base)) {
        let clipped = clip_text(&text(&base, spare), LAST_RESORT_TEXT_CHARS);
        set(&mut base, spare, clipped);
    }
    if fits(&base) {
        return base; // only the huge text was in the way: the body stays whole, and unmarked
    }
    let mut cut = emptied(&base);
    // What the body's escaped text may take: the cap less everything else, its empty quotes and the mark included.
    let body = text(&base, "body");
    let fitted = fit_json_bytes(&body, MAX_RESULT_BYTES - result_bytes(&wrap(&cut)));
    set(&mut cut, "body", fitted.text);
    cut
}

/// list_todos' result with `omitted` of the lists left out.
fn list_result(todos: &[Map<String, Value>], omitted: usize) -> Map<String, Value> {
    let mut result = object(json!({ "todos": todos, "truncated": true }));
    if omitted > 0 {
        set(&mut result, "omittedLists", omitted);
    }
    result
}

/// Lists that fit one result (`ok()` would otherwise cut the JSON and lose them all): the newest ones, the oldest left out first,
/// still oldest first; `truncated` when anything was left out or cut, `omittedLists` counting the lists left out. A body is never cut
/// silently: an update replaces a whole body, so an agent that edits a cut one and writes it back deletes its tail. Only a newest list
/// too big for a result on its own is cut (`fit_body`), to the head of its body, marked `bodyTruncated`.
fn fit_todos(todos: &[TodoProjection]) -> Map<String, Value> {
    let whole = object(json!({ "todos": todos }));
    if result_bytes(&whole) <= MAX_RESULT_BYTES {
        return whole;
    }
    // Everything but the lists, as returned with `omitted` of them left out.
    let frame = |omitted: usize| result_bytes(&list_result(&[], omitted));
    let mut kept: Vec<Map<String, Value>> = Vec::new(); // newest first
    let mut used = 0;
    for (i, todo) in todos.iter().enumerate().rev() {
        let cost = result_bytes(todo) + i64::from(!kept.is_empty()); // the separating comma
        // One more list costs far more than `omittedLists` can shrink by, so the first list that does not fit ends it.
        if frame(i) + used + cost > MAX_RESULT_BYTES {
            break;
        }
        used += cost;
        kept.push(object_of(todo));
    }
    kept.reverse();
    if let (true, Some(newest)) = (kept.is_empty(), todos.last()) {
        kept.push(fit_body(object_of(newest), |todo| list_result(std::slice::from_ref(todo), todos.len() - 1).into(), "name"));
    }
    list_result(&kept, todos.len() - kept.len())
}

async fn run_list(args: ScopeArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let sel = selector_of(&args, &ctx).await?;
    Ok(fit_todos(&list_todo_lists(&*ctx.api, &sel).await?))
}

fn list_todos() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_todos".into(),
        title: "List todo lists".into(),
        description: "A workspace's or project's shared todo lists (the user edits them live in the Todo tab), oldest first, with id and markdown body. If not all fit, the oldest are left out (truncated, omittedLists). A list marked bodyTruncated holds only its body's head: never write it back.".into(),
        input: z::shape(scope_fields()),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Notes,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: ScopeArgs, ctx: ScopeContext| claim_for(&selector_of(&args, &ctx).await?, &ctx, Tier::Read).await;
    define_tool(OrquesterTool::new(spec, scope, run_list).with_chat_note(CHAT_DEFAULT_NOTE))
}

#[derive(Deserialize)]
struct UpdateArgs {
    action: UpdateAction,
    #[serde(flatten)]
    scope: ScopeArgs,
    id: Option<String>,
    name: Option<String>,
    body: Option<String>,
    item: Option<TodoItemRef>,
    checked: Option<bool>,
}

/// The fields each action takes (required, then allowed): anything else given is refused, never ignored.
fn action_fields(action: UpdateAction) -> (&'static [&'static str], &'static [&'static str]) {
    match action {
        UpdateAction::Create => (&["name"], &[]),
        UpdateAction::Update => (&["id"], &["name", "body"]),
        UpdateAction::Toggle => (&["id", "item"], &["checked"]),
        UpdateAction::Delete => (&["id"], &[]),
    }
}

/// The action with what it needs.
enum Change {
    Create { name: String },
    Update { id: String, patch: UpdateTodoRequest },
    Toggle { id: String, item: TodoItemRef, checked: Option<bool> },
    Delete { id: String },
}

fn check_action(args: UpdateArgs) -> Result<Change> {
    let UpdateArgs { action, id, name, body, item, checked, .. } = args;
    let needs = |key: &str| tool_error("INVALID_ARGUMENT", format!("update_todos {action} needs {key}."));
    let given = [("id", id.is_some()), ("name", name.is_some()), ("body", body.is_some()), ("item", item.is_some()), ("checked", checked.is_some())];
    let (required, allowed) = action_fields(action);
    for key in required {
        if !given.contains(&(key, true)) {
            return Err(needs(key));
        }
    }
    for (key, _) in given.iter().filter(|(_, given)| *given) {
        if !required.contains(key) && !allowed.contains(key) {
            return Err(tool_error("INVALID_ARGUMENT", format!("update_todos {action} takes no {key}.")));
        }
    }
    if action == UpdateAction::Update && name.is_none() && body.is_none() {
        return Err(tool_error("INVALID_ARGUMENT", "update_todos update needs name, body or both."));
    }
    Ok(match action {
        UpdateAction::Create => Change::Create { name: name.ok_or_else(|| needs("name"))? },
        UpdateAction::Update => Change::Update { id: id.ok_or_else(|| needs("id"))?, patch: UpdateTodoRequest { name, body } },
        UpdateAction::Toggle => Change::Toggle { id: id.ok_or_else(|| needs("id"))?, item: item.ok_or_else(|| needs("item"))?, checked },
        UpdateAction::Delete => Change::Delete { id: id.ok_or_else(|| needs("id"))? },
    })
}

/// `{ todo }`, its body cut to fit.
fn todo_result(todo: &TodoProjection) -> Map<String, Value> {
    object(json!({ "todo": fit_body(object_of(todo), |todo| json!({ "todo": todo }), "name") }))
}

async fn run_update(mut args: UpdateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let scope = ScopeArgs { workspace: args.scope.workspace.take(), project: args.scope.project.take() };
    let change = check_action(args)?;
    let sel = selector_of(&scope, &ctx).await?;
    let api = &*ctx.api;
    Ok(match change {
        Change::Create { name } => todo_result(&create_todo_list(api, &sel, &name).await?),
        Change::Update { id, patch } => todo_result(&update_todo_list(api, &sel, &id, patch).await?),
        Change::Toggle { id, item, checked } => {
            fit_body(object_of(&toggle_todo_item(api, &sel, &id, item, checked).await?), |result| result.clone().into(), "item")
        }
        Change::Delete { id } => {
            delete_todo_list(api, &sel, &id).await?;
            object(json!({ "deleted": true, "id": id }))
        }
    })
}

fn update_todos() -> AnyOrquesterTool {
    let [workspace, project] = scope_fields();
    let spec = ToolSpec {
        name: "update_todos".into(),
        title: "Change todo lists".into(),
        description: "Change a workspace's or project's shared todo lists (live in the user's Todo tab). create: a new EMPTY list `name` (add items with update). update `id`: rename and/or replace the whole `body`. toggle `id`: check/uncheck one `item` atomically, keeping concurrent edits — prefer it to rewriting the body. delete `id`. A result body marked bodyTruncated is only its head; the write was whole.".into(),
        input: z::shape([
            ("action", z::enum_(UpdateAction::ALL.iter().map(|action| action.as_str()))),
            workspace,
            project,
            ("id", z::string().min(1).optional().describe("From list_todos; update, toggle, delete.")),
            ("name", z::string().min(1).optional().describe("create, or update to rename.")),
            ("body", z::string().optional().describe("update: the whole new markdown body ('- [ ] item' lines). Never a bodyTruncated one.")),
            ("item", z::union([z::string(), z::number().int().min(1)]).optional().describe("toggle: 1-based item index, or its exact text.")),
            ("checked", z::boolean().optional().describe("toggle: state to set; omit to flip.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Notes,
        tier: Tier::Act.into(),
        // The most dangerous action is delete; a toggle without `checked` flips, so a retry is not a no-op.
        annotations: closed_world(ToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(true),
            idempotent_hint: Some(false),
            ..Default::default()
        }),
        result_kind: ToolResultKind::Json,
    };
    let scope = async |mut args: UpdateArgs, ctx: ScopeContext| {
        let scope = ScopeArgs { workspace: args.scope.workspace.take(), project: args.scope.project.take() };
        check_action(args)?;
        claim_for(&selector_of(&scope, &ctx).await?, &ctx, Tier::Act).await
    };
    define_tool(OrquesterTool::new(spec, scope, run_update).with_chat_note(CHAT_DEFAULT_NOTE))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_todos(), update_todos()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn todos_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
