//! Port of apps/daemon/src/mcp/tools/desktops.ts
//!
//! Catalog family module `desktops` (`get_desktops`, `control_desktop`, `desktop_action`): unified MCP design 2026-10-15 §4 rows
//! 40–41, §4.1 (ruling S4); `desktop_action`: desktop agents spec 2026-11-10 §2.5. Both audiences, toolset `desktops`.
//!
//! A desktop is a virtual X display on the daemon's host that GUI apps run in, shown to the user as a tab
//! (docs/superpowers/specs/2026-09-30-desktop-tab-design.md §7.4). Every call is an in-process client of the daemon's desktop routes
//! (`desktop_routes`) through `DaemonApi` only, so a desktop an agent opens appears in every client as the GUI's own would
//! (`desktop.created`).
//!
//! Chat tiers: `open` and `launch_app` start processes on the host: Admin (`desktops`), with a card naming the command, the working
//! directory and every env value in full (`desktop_preview.rs`); `stop_app`, `close_window` and `close` only stop things: Act. A
//! desktop's project is its target (§5.2); a chat caller's `cwd` must lie inside a project (ruling S6). `desktop_action` (screen,
//! pointer, keys, clipboard) raises no card: Read for screenshot / wait / clipboard_get, Act otherwise.
use super::desktop_preview::{DesktopPreviewAction, DesktopPreviewInput, DesktopPreviewTarget, agent_label, desktop_preview};
use super::{own_project_ref, set};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AdminFamily, ChatImageMimeType, CreateDesktopRequest, DESKTOP_ACTION_KINDS, DESKTOP_CLIPBOARD_MAX_BYTES, DESKTOP_CONTROLLED_BY_USER_CODE,
    DESKTOP_ENV_KEY_PATTERN, DESKTOP_IDLE_MAX_MS, DESKTOP_IDLE_MIN_MS, DESKTOP_MAX_COMMAND_LENGTH, DESKTOP_NOT_RUNNING_CODE, DESKTOP_RESIZED_CODE,
    DESKTOP_SCREENSHOT_MAX_MAX, DESKTOP_SCREENSHOT_MIN_MAX, DESKTOP_TYPE_MAX_CHARS, DESKTOP_UNAVAILABLE_CODE, DESKTOP_WAIT_MAX_TIMEOUT_MS, DesktopActionKind,
    DesktopActionRequest, DesktopActor, DesktopAppStatus, DesktopAppSummary, DesktopHostStatus, DesktopModifier, DesktopMouseButton, DesktopRect, DesktopScrollDirection, DesktopSize,
    DesktopToolReference, DesktopWaitFor, DesktopWindow, DesktopWindowAction, LaunchAppRequest, TOOL_APPROVAL_REASON_MAX_CHARS, ToolsetId, desktop_routes,
    is_read_only_desktop_action,
};
use orq_config_3::config_pkg::{DESKTOP_MAX_HEIGHT, DESKTOP_MAX_WIDTH, DESKTOP_MIN_HEIGHT, DESKTOP_MIN_WIDTH};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonDesktopCallOptions, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text, json_bytes};
use orq_mcp_2::mcp::addressing::{caller_host_path, project_names_for, resolve_project};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, OrquesterTool, PerCall, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, ThreadCaller, Tier,
    ToolAnnotations, ToolCaller, ToolResultKind, ToolRunResult, ToolSpec, define_tool,
};
use orq_session_tools_1::session_tools::results::{SessionToolImage, image_result};
use rt::json::{self, Map, Value};
use rt::path::resolve;
use rt::{Result, re, str16};
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use zod::{Schema, z};

/// What an app's log returns at most: its tail, well under `ok()`'s 60 000-byte cap once JSON-escaped.
const LOG_RESULT_BYTES: i64 = 50_000;
/// The most of the daemon's install hint an error quotes.
const MAX_HINT_CHARS: i64 = 500;
/// The chat row's summary cap (`DesktopToolReference::summary`, one line), in code points.
const REF_SUMMARY_MAX: usize = 200;

const NOT_FOUND_HINT: &str = " get_desktops shows the desktops with their apps and windows.";

/// Box errors of a project whose VM cannot be asked right now (`boxes/remote/fs/errors.rs`).
const VM_AWAY_CODES: &[&str] = &["BOX_NOT_READY", "BOX_DESTROYED", "DESKTOP_BOX_UNREACHABLE"];

fn error_hint(code: &str) -> &'static str {
    match code {
        "NOT_FOUND" | "DESKTOP_NOT_FOUND" | "DESKTOP_APP_NOT_FOUND" => NOT_FOUND_HINT,
        "DESKTOP_WINDOW_NOT_FOUND" => " get_desktops {desktopId} shows the desktop's current windows.",
        DESKTOP_UNAVAILABLE_CODE => " get_desktops {host: true} shows what is missing.",
        DESKTOP_CONTROLLED_BY_USER_CODE => " Reads still work; wait, or ask the user to give control back.",
        DESKTOP_RESIZED_CODE | "DESKTOP_SCREENSHOT_NOT_FOUND" => " Take a new screenshot and use its screenshot_id.",
        DESKTOP_NOT_RUNNING_CODE => " get_desktops {desktopId} shows its status.",
        _ => "",
    }
}

fn invalid(message: impl Into<String>) -> rt::Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

/// A failed desktop route as a [`ToolError`]: the daemon's code passes through ([`daemon_error`]), a hint appended. A 409
/// DESKTOP_UNAVAILABLE carries the host's `hint`, the `apt-get install` line for what is missing, which goes into the text, since the
/// route may send it without a message.
fn desktop_error(res: &DaemonResponse) -> ToolError {
    let ends_sentence = |text: &str| text.ends_with(['.', '!', '?']);
    let error = daemon_error(res, None);
    let mut message = if error.message == DESKTOP_UNAVAILABLE_CODE { "Desktops are unavailable on this host".to_owned() } else { error.message };
    if !ends_sentence(&message) {
        message.push('.');
    }
    if let Some(hint) = json::non_empty(json::get_str(&res.body, &["hint"]).map(str16::trim)) {
        let hint = clip_text(hint, MAX_HINT_CHARS);
        if !message.contains(&hint) {
            message.push_str(&format!(" {hint}{}", if ends_sentence(&hint) { "" } else { "." }));
        }
    }
    message.push_str(error_hint(&error.code));
    ToolError { message, ..error }
}

/// The answer's body as the daemon sent it.
fn expect_desktop_ok(res: DaemonResponse) -> Result<Value> {
    if res.status >= 400 { Err(desktop_error(&res).into()) } else { Ok(res.body) }
}

fn project_query(project_path: Option<&str>) -> DaemonRequestOptions {
    let query = json::non_empty(project_path).map(|path| [("projectPath".to_owned(), path.to_owned())].into());
    DaemonRequestOptions { query, ..Default::default() }
}

/// The desktop prerequisites where `project_path`'s desktops run (the host's without one). boxes: a VM project whose VM is offline
/// answers a status saying so, not an error, so the rest of the result (the desktops) still comes back.
async fn host_status_of(api: &dyn DaemonApi, project_path: Option<&str>) -> Result<Value> {
    let res = api.request(DaemonMethod::Get, desktop_routes::HOST, project_query(project_path)).await?;
    if res.status >= 400 && json::get_str(&res.body, &["code"]).is_some_and(|code| VM_AWAY_CODES.contains(&code)) {
        let message = json::non_empty(json::get_str(&res.body, &["message"])).unwrap_or("The project's VM is not connected right now.");
        return Ok(json::to_value(&DesktopHostStatus { warnings: vec![message.to_owned()], ..Default::default() }));
    }
    expect_desktop_ok(res)
}

/// The last characters of `text` whose JSON size fits `budget` bytes, never splitting a character; and whether any were cut.
fn tail_json_bytes(text: &str, budget: i64) -> (&str, bool) {
    if json_bytes(text) <= budget {
        return (text, false);
    }
    let starts: Vec<usize> = text.char_indices().map(|(at, _)| at).chain([text.len()]).collect();
    // The smallest start whose tail fits: every character costs at least one byte, so at most `budget` are kept.
    let mut hi = starts.len() - 1;
    let mut lo = hi.saturating_sub(budget as usize);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if json_bytes(&text[starts[mid]..]) <= budget {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    (&text[starts[lo]..], true)
}

// Addressing

/// Every desktop, every project (the list route without `projectPath`), as the daemon lists them.
async fn all_desktops(api: &dyn DaemonApi) -> Result<Value> {
    expect_desktop_ok(api.request(DaemonMethod::Get, desktop_routes::LIST, DaemonRequestOptions::default()).await?)
}

/// One desktop by id (there is no per-desktop GET: the full list is filtered).
async fn find_desktop(api: &dyn DaemonApi, desktop_id: &str) -> Result<Value> {
    let Value::Array(desktops) = all_desktops(api).await? else { return Err(no_desktop(desktop_id)) };
    desktops.into_iter().find(|desktop| json::get_str(desktop, &["id"]) == Some(desktop_id)).ok_or_else(|| no_desktop(desktop_id))
}

fn no_desktop(desktop_id: &str) -> rt::Error {
    ToolError::new("NOT_FOUND", format!("No desktop \"{}\".{NOT_FOUND_HINT}", clip_text(desktop_id, MAX_ECHO_CHARS))).into()
}

/// The path of the project a listed desktop is in.
fn project_path_of(desktop: &Value) -> String {
    json::get_str(desktop, &["projectPath"]).unwrap_or_default().to_owned()
}

/// `project` resolved to the path desktops are keyed by; a chat caller naming none means its own (`None`: none).
async fn project_of(project: Option<&str>, ctx: &ScopeContext) -> Result<Option<String>> {
    let caller = ctx.caller.thread();
    let Some(r#ref) = project.map(str::to_owned).or_else(|| own_project_ref(caller)) else { return Ok(None) };
    Ok(Some(resolve_project(&*ctx.api, &r#ref, caller).await?.path))
}

/// `ws/p` of a project path, for cards (the path itself when it names no project).
fn label_of(api: &dyn DaemonApi, project_path: &str) -> String {
    let names = project_names_for(project_path, &api.workspaces_dir());
    match (json::non_empty(names.workspace.as_deref()), json::non_empty(names.name.as_deref())) {
        (Some(workspace), Some(name)) => format!("{workspace}/{name}"),
        _ => project_path.to_owned(),
    }
}

/// A launch's working directory as the daemon runs it: absolute, or relative to the desktop's project (as the caller spells it,
/// [`caller_host_path`]).
fn cwd_in(caller: Option<&ThreadCaller>, project_path: &str, cwd: &str) -> Result<String> {
    Ok(resolve(&[&caller_host_path(caller, cwd, project_path)?]))
}

// get_desktops

fn desktop_id_arg() -> Schema {
    z::string().min(1).describe("A desktop's id (get_desktops).")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetArgs {
    project: Option<String>,
    desktop_id: Option<String>,
    app_id: Option<String>,
    host: Option<bool>,
}

fn get_desktops() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "get_desktops".to_owned(),
        title: "Get desktops".to_owned(),
        description: "Desktop tabs: virtual X displays on the daemon's host (in a Linux VM project: inside its VM; such a desktop has box: {id, connected}) running GUI apps, shown to the user live. No desktopId: a project's desktops (id, title, status, size, audio, apps, open windows with their bounds, control: who drives its input). desktopId: that one. desktopId + appId: the app's last 64 KiB of stdout/stderr (truncated: true when cut). host: true adds whether the desktops' machine (the project's VM for a VM project) can run desktops (tools found, GPU, warnings, installHint: the apt-get line for what's missing — installing is for the host's owner; tell the user).".to_owned(),
        input: z::shape([
            ("project", z::string().min(1).optional().describe("\"<workspace>/<project>\" or a path.")),
            ("desktopId", desktop_id_arg().optional()),
            ("appId", z::string().min(1).optional().describe("With desktopId: that app's output.")),
            ("host", z::boolean().optional().describe("Add the host's desktop support status.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Desktops,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: GetArgs, ctx: ScopeContext| {
        if args.app_id.is_some() && args.desktop_id.is_none() {
            return Err(invalid("appId needs desktopId."));
        }
        if args.desktop_id.is_some() && args.project.is_some() {
            return Err(invalid("Pass desktopId or project, not both."));
        }
        if let Some(desktop_id) = &args.desktop_id {
            let desktop = find_desktop(&*ctx.api, desktop_id).await?;
            // An app's output is content (§5.2), like a tool's output.
            let reads = if args.app_id.is_some() { ScopeReads::Content } else { ScopeReads::Metadata };
            return Ok(ScopeClaim { projects: vec![project_path_of(&desktop)], reads, ..Default::default() });
        }
        let project_path = project_of(args.project.as_deref(), &ctx).await?;
        if project_path.is_none() && !ctx.caller.is_external() && args.host != Some(true) {
            return Err(invalid("This chat has no project: pass project."));
        }
        Ok(ScopeClaim { projects: project_path.into_iter().collect(), reads: ScopeReads::Metadata, ..Default::default() })
    };
    define_tool(OrquesterTool::new(spec, scope, run_get_desktops).with_external_note("Without project: every project's desktops."))
}

async fn run_get_desktops(args: GetArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    // boxes: with a project (or a desktop), the status is that project's machine's (its VM for a box project).
    let host = if args.host == Some(true) {
        let project = match &args.desktop_id {
            Some(desktop_id) => Some(project_path_of(&find_desktop(api, desktop_id).await?)),
            None => project_of(args.project.as_deref(), &ctx).await?,
        };
        Some(host_status_of(api, project.as_deref()).await?)
    } else {
        None
    };
    let mut result = Map::new();
    match (&args.desktop_id, &args.app_id) {
        (Some(desktop_id), Some(app_id)) => {
            let body = api.request(DaemonMethod::Get, &desktop_routes::app_log(desktop_id, app_id), DaemonRequestOptions::default()).await?;
            // text/plain; the in-process client parses a body that happens to be JSON, so give such a log back as text.
            let raw = match expect_desktop_ok(body)? {
                Value::String(text) => text,
                Value::Null => String::new(),
                body => json::stringify(&body),
            };
            let (text, truncated) = tail_json_bytes(&raw, LOG_RESULT_BYTES);
            set(&mut result, "desktopId", desktop_id);
            set(&mut result, "appId", app_id);
            set(&mut result, "text", text);
            if truncated {
                set(&mut result, "truncated", true);
            }
        }
        (Some(desktop_id), None) => set(&mut result, "desktop", find_desktop(api, desktop_id).await?),
        (None, _) => {
            let project_path = project_of(args.project.as_deref(), &ctx).await?;
            if project_path.is_some() || ctx.caller.is_external() {
                let desktops = api.request(DaemonMethod::Get, desktop_routes::LIST, project_query(project_path.as_deref())).await?;
                set(&mut result, "desktops", expect_desktop_ok(desktops)?);
            }
        }
    }
    if let Some(host) = host {
        set(&mut result, "host", host);
    }
    Ok(result)
}

// control_desktop

type Action = DesktopPreviewAction;

/// The arguments, in the input's order ([`given_fields`]).
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ControlArgs {
    action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    desktop_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    env: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<DesktopSize>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    render_threads: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    force: Option<bool>,
}

/// The fields a call gives beside its action and the desktop every action names, in the input's order.
fn given_fields(args: &impl Serialize) -> Map<String, Value> {
    match json::to_value(args) {
        Value::Object(mut given) => {
            json::delete(&mut given, "action");
            given
        }
        _ => Map::new(),
    }
}

/// The fields an action takes: required, then allowed.
type ActionFields = (&'static [&'static str], &'static [&'static [&'static str]]);

/// Refuses a call without a field its action requires, or with one it does not take.
fn check_fields(tool: &str, action: &str, (required, allowed): ActionFields, given: &Map<String, Value>) -> Result<()> {
    if let Some(key) = required.iter().find(|key| !given.contains_key(**key)) {
        return Err(invalid(format!("{tool} {action} needs {key}.")));
    }
    if let Some(key) = given.keys().find(|key| !required.contains(&key.as_str()) && !allowed.iter().any(|keys| keys.contains(&key.as_str()))) {
        return Err(invalid(format!("{tool} {action} takes no {key}.")));
    }
    Ok(())
}

/// The fields each action takes (`reason` always): anything else given is refused.
const fn action_fields(action: Action) -> ActionFields {
    match action {
        Action::Open => (&[], &[&["project", "title", "size", "renderThreads", "command", "cwd", "env"]]),
        Action::LaunchApp => (&["desktopId", "command"], &[&["cwd", "env"]]),
        Action::StopApp => (&["desktopId", "appId"], &[&["force"]]),
        Action::CloseWindow => (&["desktopId", "windowId"], &[]),
        Action::Close => (&["desktopId"], &[]),
    }
}

fn check_action(args: &ControlArgs, external: bool) -> Result<()> {
    check_fields("control_desktop", args.action.as_str(), action_fields(args.action), &given_fields(args))?;
    if args.action == Action::Open {
        if external && args.project.is_none() {
            return Err(invalid("control_desktop open needs project."));
        }
        if args.command.is_none() && (args.cwd.is_some() || args.env.is_some()) {
            return Err(invalid("cwd and env apply to the first app: pass command too, or launch it later with launch_app."));
        }
    }
    Ok(())
}

/// The call's target: the project it opens in, or the desktop it acts on (and that desktop's project).
async fn target_of(args: &ControlArgs, ctx: &ScopeContext) -> Result<(String, Option<Value>)> {
    if args.action == Action::Open {
        let project_path = project_of(args.project.as_deref(), ctx).await?;
        return Ok((project_path.ok_or_else(|| invalid("This chat has no project: pass project."))?, None));
    }
    let desktop = find_desktop(&*ctx.api, args.desktop_id.as_deref().unwrap_or_default()).await?;
    Ok((project_path_of(&desktop), Some(desktop)))
}

/// What the card reads of a listed desktop. An app or a window with an odd field is still counted and named.
fn preview_target(desktop: &Value) -> DesktopPreviewTarget {
    let text = |value: &Value, key: &str| json::get_str(value, &[key]).unwrap_or_default().to_owned();
    let rows = |key| json::get_array(desktop, &[key]).into_iter().flatten();
    DesktopPreviewTarget {
        id: text(desktop, "id"),
        title: text(desktop, "title"),
        apps: rows("apps")
            .map(|app| DesktopAppSummary {
                id: text(app, "id"),
                desktop_id: text(app, "desktopId"),
                command: text(app, "command"),
                cwd: text(app, "cwd"),
                env: IndexMap::new(),
                status: app.get("status").and_then(|status| json::from_ref(status).ok()).unwrap_or(DesktopAppStatus::Running),
                exit_code: None,
                started_at: text(app, "startedAt"),
                exited_at: None,
            })
            .collect(),
        windows: rows("windows").map(|window| DesktopWindow { id: text(window, "id"), title: text(window, "title"), ..Default::default() }).collect(),
    }
}

fn control_desktop() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "control_desktop".to_owned(),
        title: "Control desktops".to_owned(),
        description: "Open and drive desktop tabs (see get_desktops). open: a new desktop (virtual display, window manager, audio; the user sees it live), optionally launching a first app (command). launch_app: another GUI app in a running desktop. stop_app: SIGTERM its process group, SIGKILL after 5 s (force: at once); unsaved work is lost. close_window: ask a window to close (the app may prompt to save). close: stop every app, remove the tab. Missing host packages: open answers DESKTOP_UNAVAILABLE with the install line, for the host's owner.".to_owned(),
        input: z::shape([
            ("action", z::enum_(Action::ALL.iter().map(|action| action.as_str()))),
            ("project", z::string().min(1).optional().describe("open: \"<workspace>/<project>\" or a path.")),
            ("desktopId", desktop_id_arg().optional()),
            ("appId", z::string().min(1).optional().describe("stop_app: the app's id.")),
            ("windowId", z::string().min(1).optional().describe("close_window: the window's id (0x… hex).")),
            (
                "command",
                z::string()
                    .min(1)
                    .max(DESKTOP_MAX_COMMAND_LENGTH)
                    .refine(|command| !command.as_str().unwrap_or_default().contains(['\r', '\n']), "must be a single line")
                    .optional()
                    .describe("One shell command line, run as `sh -c 'exec <command>'` with DISPLAY and audio wired to the desktop, e.g. \"xterm\"."),
            ),
            ("cwd", z::string().min(1).optional().describe("Absolute, or relative to the project (default).")),
            (
                "env",
                z::record(z::string().regex(&DESKTOP_ENV_KEY_PATTERN).message("is not an environment variable name"), z::string())
                    .optional()
                    .describe("Extra env vars for the app, applied last."),
            ),
            ("title", z::string().min(1).max(200).optional().describe("open: the tab's title (default \"Desktop\").")),
            (
                "size",
                z::object([
                    ("width", z::number().int().min(DESKTOP_MIN_WIDTH).max(DESKTOP_MAX_WIDTH)),
                    ("height", z::number().int().min(DESKTOP_MIN_HEIGHT).max(DESKTOP_MAX_HEIGHT)),
                ])
                .strict()
                .optional()
                .describe("open: pixels (default 1280×800)."),
            ),
            (
                "renderThreads",
                z::number().int().min(1).max(256).optional().describe("open: software-OpenGL threads per app (LP_NUM_THREADS, default 4)."),
            ),
            ("force", z::boolean().optional().describe("stop_app: SIGKILL at once.")),
            ("reason", z::string().max(TOOL_APPROVAL_REASON_MAX_CHARS).optional().describe("Why, shown on the approval card.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Desktops,
        tier: PerCall::by(|args: &ControlArgs, _| if matches!(args.action, Action::Open | Action::LaunchApp) { Tier::Admin } else { Tier::Act }),
        // Launching an app runs anything, so no closed world; stop and close destroy unsaved work.
        annotations: ToolAnnotations { read_only_hint: Some(false), destructive_hint: Some(true), idempotent_hint: Some(false), open_world_hint: None },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: ControlArgs, ctx: ScopeContext| {
        check_action(&args, ctx.caller.is_external())?;
        let (project_path, _) = target_of(&args, &ctx).await?;
        // Ruling S6: a chat caller's working directory must lie inside a project.
        let paths = args.cwd.as_deref().map(|cwd| Ok::<_, rt::Error>(vec![cwd_in(ctx.caller.thread(), &project_path, cwd)?])).transpose()?;
        Ok(ScopeClaim { projects: vec![project_path], writes: true, paths, ..Default::default() })
    };
    let tool = OrquesterTool::new(spec, scope, run_control_desktop)
        .with_chat_note("open and launch_app run host commands: they need the user's approval.")
        .with_admin_family(AdminFamily::Desktops)
        .with_approval(control_approval);
    define_tool(tool)
}

async fn control_approval(args: ControlArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let (project_path, desktop) = target_of(&args, &ctx).await?;
    let caller = ctx.caller.thread();
    Ok(desktop_preview(&DesktopPreviewInput {
        action: args.action,
        agent_id: caller.map(|caller| caller.agent_id.as_str().to_owned()),
        project_label: label_of(&*ctx.api, &project_path),
        desktop: desktop.as_ref().map(preview_target),
        title: args.title,
        size: args.size,
        render_threads: args.render_threads,
        command: args.command,
        cwd: args.cwd.map(|cwd| cwd_in(caller, &project_path, &cwd)).transpose()?,
        env: args.env,
        app_id: args.app_id,
        window_id: args.window_id,
        force: args.force,
    }))
}

async fn run_control_desktop(args: ControlArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    check_action(&args, ctx.caller.is_external())?;
    let api = &*ctx.api;
    // A Windows box chat's cwd (`C:\orq\…`, `sub\dir`) goes as the host path its scope claimed; any other caller's as given.
    let cwd = match (&args.cwd, ctx.caller.thread().filter(|caller| caller.box_paths.is_some())) {
        (Some(cwd), Some(caller)) => Some(cwd_in(Some(caller), &target_of(&args, &ctx).await?.0, cwd)?),
        (cwd, _) => cwd.clone(),
    };
    let launch = |command: String| LaunchAppRequest { command, cwd, env: args.env.clone() };
    let desktop_id = args.desktop_id.as_deref().unwrap_or_default();
    let mut result = Map::new();
    match args.action {
        Action::Open => {
            let (project_path, _) = target_of(&args, &ctx).await?;
            let body = CreateDesktopRequest {
                project_path,
                title: args.title.clone(),
                size: args.size,
                render_threads: args.render_threads,
                app: args.command.clone().map(launch),
                video: None,
            };
            let opts = DaemonRequestOptions { body: Some(json::to_value(&body)), ..Default::default() };
            set(&mut result, "desktop", expect_desktop_ok(api.request(DaemonMethod::Post, desktop_routes::CREATE, opts).await?)?);
        }
        Action::LaunchApp => {
            let body = launch(args.command.clone().unwrap_or_default());
            let opts = DaemonRequestOptions { body: Some(json::to_value(&body)), ..Default::default() };
            set(&mut result, "app", expect_desktop_ok(api.request(DaemonMethod::Post, &desktop_routes::apps(desktop_id), opts).await?)?);
        }
        Action::StopApp => {
            let app_id = args.app_id.as_deref().unwrap_or_default();
            let force = args.force == Some(true);
            let query = force.then(|| [("force".to_owned(), "1".to_owned())].into());
            let opts = DaemonRequestOptions { query, ..Default::default() };
            expect_desktop_ok(api.request(DaemonMethod::Delete, &desktop_routes::app(desktop_id, app_id), opts).await?)?;
            set(&mut result, "stopped", true);
            set(&mut result, "desktopId", desktop_id);
            set(&mut result, "appId", app_id);
            set(&mut result, "force", force);
        }
        Action::CloseWindow => {
            let window_id = args.window_id.as_deref().unwrap_or_default();
            let path = desktop_routes::window_action(desktop_id, window_id, DesktopWindowAction::Close);
            expect_desktop_ok(api.request(DaemonMethod::Post, &path, DaemonRequestOptions::default()).await?)?;
            set(&mut result, "done", true);
            set(&mut result, "desktopId", desktop_id);
            set(&mut result, "windowId", window_id);
            set(&mut result, "action", "close");
        }
        Action::Close => {
            expect_desktop_ok(api.request(DaemonMethod::Delete, &desktop_routes::desktop(desktop_id), DaemonRequestOptions::default()).await?)?;
            set(&mut result, "closed", true);
            set(&mut result, "desktopId", desktop_id);
        }
    }
    Ok(result)
}

// desktop_action

// Factories: one instance in two fields is listed as a "$ref" (see the catalog's registry test). The daemon checks every point and
// region against the display.
fn coordinate() -> Schema {
    z::number().min(0)
}

fn pixel() -> Schema {
    z::number().int().min(0)
}

/// The arguments, in the input's order ([`given_fields`]).
#[derive(Clone, Deserialize, Serialize)]
struct DesktopActionArgs {
    #[serde(rename = "desktopId", skip_serializing)]
    desktop_id: String,
    action: DesktopActionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    screenshot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    button: Option<DesktopMouseButton>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modifiers: Option<Vec<DesktopModifier>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    direction: Option<DesktopScrollDirection>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    amount: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keys: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    repeat: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    region: Option<DesktopRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_id: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    max_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r#for: Option<DesktopWaitFor>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    idle_ms: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    since: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    screenshot: Option<bool>,
}

const SETTLED_SHOT: &[&str] = &["screenshot", "max_size"];
const POINT: &[&str] = &["x", "y", "screenshot_id"];

/// The fields each action takes, as the daemon checks them: anything else given is refused.
const fn desktop_action_fields(action: DesktopActionKind) -> ActionFields {
    use DesktopActionKind as Kind;
    match action {
        Kind::Screenshot => (&[], &[&["region", "window_id", "max_size"]]),
        Kind::Wait => (&[], &[&["for", "idle_ms", "since", "region", "timeout_ms"]]),
        Kind::Move => (&["x", "y"], &[&["screenshot_id"], SETTLED_SHOT]),
        Kind::Click => (&[], &[POINT, &["button", "count", "modifiers"], SETTLED_SHOT]),
        Kind::MouseDown | Kind::MouseUp => (&[], &[POINT, &["button"], SETTLED_SHOT]),
        Kind::Drag => (&["x", "y", "to_x", "to_y"], &[&["screenshot_id", "button", "modifiers"], SETTLED_SHOT]),
        Kind::Scroll => (&["direction"], &[POINT, &["amount", "modifiers"], SETTLED_SHOT]),
        Kind::Key => (&["keys"], &[&["repeat"], SETTLED_SHOT]),
        Kind::Type => (&["text"], &[SETTLED_SHOT]),
        Kind::ClipboardGet => (&[], &[]),
        Kind::ClipboardSet => (&["text"], &[]),
    }
}

fn check_desktop_action(args: &DesktopActionArgs) -> Result<()> {
    check_fields("desktop_action", args.action.as_str(), desktop_action_fields(args.action), &given_fields(args))?;
    if args.x.is_none() != args.y.is_none() {
        return Err(invalid("x and y go together."));
    }
    if args.screenshot_id.is_some() && args.x.is_none() {
        return Err(invalid("screenshot_id names the space of x and y: pass them too."));
    }
    if args.region.is_some() && args.window_id.is_some() {
        return Err(invalid("Pass region or window_id, not both."));
    }
    if !is_read_only_desktop_action(args.action) && args.max_size.is_some() && args.screenshot != Some(true) {
        return Err(invalid("max_size goes with screenshot: true."));
    }
    if args.action == DesktopActionKind::Wait {
        if args.r#for.unwrap_or(DesktopWaitFor::Idle) == DesktopWaitFor::Idle && args.since.is_some() {
            return Err(invalid("since goes with for: \"change\"."));
        }
        if args.r#for == Some(DesktopWaitFor::Change) && args.idle_ms.is_some() {
            return Err(invalid("idle_ms goes with for: \"idle\"."));
        }
    }
    let text = args.text.as_deref().unwrap_or_default();
    if args.action == DesktopActionKind::Type && text.chars().count() > DESKTOP_TYPE_MAX_CHARS {
        return Err(invalid(format!("text is longer than {DESKTOP_TYPE_MAX_CHARS} characters: type it in parts.")));
    }
    if args.action == DesktopActionKind::ClipboardSet && text.len() > DESKTOP_CLIPBOARD_MAX_BYTES {
        return Err(invalid(format!("text is larger than {DESKTOP_CLIPBOARD_MAX_BYTES} bytes.")));
    }
    Ok(())
}

/// Who acts, as the desktop's action log and control pill name it.
fn actor_of(caller: &ToolCaller) -> DesktopActor {
    match caller.thread() {
        None => DesktopActor::External { label: "MCP client".to_owned() },
        Some(caller) => DesktopActor::Chat { thread_id: caller.thread_id.clone(), label: agent_label(Some(caller.agent_id.as_str())) },
    }
}

/// The tool's arguments as the daemon's request.
fn action_request(args: DesktopActionArgs, actor: DesktopActor) -> DesktopActionRequest {
    DesktopActionRequest {
        action: args.action,
        actor,
        x: args.x,
        y: args.y,
        screenshot_id: args.screenshot_id,
        button: args.button,
        count: args.count,
        modifiers: args.modifiers,
        to_x: args.to_x,
        to_y: args.to_y,
        direction: args.direction,
        amount: args.amount,
        keys: args.keys,
        repeat: args.repeat,
        text: args.text,
        region: args.region,
        window_id: args.window_id,
        max_size: args.max_size,
        r#for: args.r#for,
        idle_ms: args.idle_ms,
        since: args.since,
        timeout_ms: args.timeout_ms,
        screenshot: args.screenshot,
    }
}

/// The result's `desktopRef` (kept through slimming): the desktop, a kept screenshot, and the row's words.
fn desktop_ref(desktop: &Value, result: &Value) -> DesktopToolReference {
    let text = |value, path: &[&str]| json::get_str(value, path).map(str::to_owned);
    let summary = json::get_str(result, &["summary"]).unwrap_or_default();
    let line = re!(r"[\u0000-\u001f\u007f\u2028\u2029\s]+", "g").replace(summary, " ");
    let mut line = str16::trim(&line).to_owned();
    if let Some((cut, _)) = line.char_indices().nth(REF_SUMMARY_MAX - 1).filter(|_| line.chars().count() > REF_SUMMARY_MAX) {
        line.truncate(cut);
        line.push('…');
    }
    DesktopToolReference {
        desktop_id: text(desktop, &["id"]).unwrap_or_default(),
        project_path: project_path_of(desktop),
        screenshot_id: text(result, &["screenshot", "screenshotId"]),
        action: text(result, &["action"]),
        summary: (!line.is_empty()).then_some(line),
    }
}

/// `{ [name]: from[key], … }`, without the keys `from` lacks.
fn picked(from: &Value, keys: &[(&str, &str)]) -> Map<String, Value> {
    keys.iter().filter_map(|(name, key)| Some(((*name).to_owned(), from.get(key)?.clone()))).collect()
}

fn desktop_action() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "desktop_action".to_owned(),
        title: "Use a desktop".to_owned(),
        description: "See and drive a desktop (get_desktops) as the user watches. Loop: screenshot → act with its screenshot_id (x, y in that image's pixels) → wait, or screenshot: true → look again. screenshot crops to region or window_id. wait: until the screen (or region) is still, or changed after since. move, click, mouse_down/up, drag (to_x, to_y), scroll; key; type; clipboard_get/set. After a resize, older screenshot_ids fail DESKTOP_RESIZED. While the user has control, input fails DESKTOP_CONTROLLED_BY_USER (wait or ask); reads work.".to_owned(),
        input: z::shape([
            ("desktopId", desktop_id_arg()),
            ("action", z::enum_(DESKTOP_ACTION_KINDS.iter().map(|kind| kind.as_str()))),
            ("x", coordinate().optional().describe("Pixels of screenshot_id's image, else of the display. Default: the pointer.")),
            ("y", coordinate().optional()),
            ("screenshot_id", z::string().min(1).max(64).optional()),
            ("button", z::enum_(["left", "middle", "right"]).optional()),
            ("count", z::number().int().min(1).max(3).optional().describe("click: 2 double, 3 triple.")),
            ("modifiers", z::array(z::enum_(["ctrl", "shift", "alt", "super"])).max(4).optional()),
            ("to_x", coordinate().optional()),
            ("to_y", coordinate().optional()),
            ("direction", z::enum_(["up", "down", "left", "right"]).optional()),
            ("amount", z::number().int().min(1).max(50).optional().describe("scroll: wheel clicks (3).")),
            ("keys", z::string().min(1).max(200).optional().describe("\"ctrl+shift+t\", \"Return\", \"alt+F4\".")),
            ("repeat", z::number().int().min(1).max(20).optional()),
            ("text", z::string().optional().describe("type (\\n is Return) or clipboard_set.")),
            (
                "region",
                z::object([("x", pixel()), ("y", pixel()), ("width", pixel().min(1)), ("height", pixel().min(1))])
                    .strict()
                    .optional()
                    .describe("Display pixels."),
            ),
            ("window_id", z::string().min(1).max(20).optional()),
            (
                "max_size",
                z::number().int().min(DESKTOP_SCREENSHOT_MIN_MAX).max(DESKTOP_SCREENSHOT_MAX_MAX).optional().describe("Long edge bound (1920)."),
            ),
            ("for", z::enum_(["idle", "change"]).optional().describe("wait: still for idle_ms (default), or changed after since (a seq).")),
            ("idle_ms", z::number().int().min(DESKTOP_IDLE_MIN_MS).max(DESKTOP_IDLE_MAX_MS).optional()),
            ("since", z::number().int().min(0).optional()),
            ("timeout_ms", z::number().int().min(1).max(DESKTOP_WAIT_MAX_TIMEOUT_MS).optional()),
            ("screenshot", z::boolean().optional().describe("Input: then a screenshot once the screen settles.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Desktops,
        // Screenshots, waits and reading the clipboard change nothing; no action raises a card.
        tier: PerCall::by(|args: &DesktopActionArgs, _| if is_read_only_desktop_action(args.action) { Tier::Read } else { Tier::Act }),
        // Input can do anything an app lets a person do.
        annotations: ToolAnnotations { read_only_hint: Some(false), destructive_hint: Some(true), idempotent_hint: Some(false), open_world_hint: None },
        result_kind: ToolResultKind::Image,
    };
    let scope = async |args: DesktopActionArgs, ctx: ScopeContext| {
        check_desktop_action(&args)?;
        let desktop = find_desktop(&*ctx.api, &args.desktop_id).await?;
        // The screen and the clipboard are content.
        Ok(ScopeClaim {
            projects: vec![project_path_of(&desktop)],
            reads: ScopeReads::Content,
            writes: !is_read_only_desktop_action(args.action),
            ..Default::default()
        })
    };
    define_tool(OrquesterTool::new(spec, scope, run_desktop_action).with_chat_note("Every action shows in the user's desktop tab."))
}

async fn run_desktop_action(args: DesktopActionArgs, ctx: CallContext) -> Result<ToolRunResult> {
    check_desktop_action(&args)?;
    let api = &*ctx.api;
    let desktop = find_desktop(api, &args.desktop_id).await?;
    let desktop_id = json::get_str(&desktop, &["id"]).unwrap_or_default();
    let request = action_request(args, actor_of(&ctx.caller));
    // Abortable where the daemon offers it: the call going away ends a wait and stops a long type.
    let answer = match api.optional().desktop_action {
        Some(act) => act(desktop_id.to_owned(), request, DaemonDesktopCallOptions { principal: None, signal: Some(ctx.signal.clone()) }).await?,
        None => {
            let opts = DaemonRequestOptions { body: Some(json::to_value(&request)), ..Default::default() };
            api.request(DaemonMethod::Post, &desktop_routes::actions(desktop_id), opts).await?
        }
    };
    let result = expect_desktop_ok(answer)?;
    const SAME: [(&str, &str); 4] = [("desktopId", "desktopId"), ("action", "action"), ("summary", "summary"), ("seq", "seq")];
    const POINT_KEYS: &[(&str, &str)] = &[("x", "x"), ("y", "y")];
    let part = |key: &str| result.get(key).filter(|part| part.is_object());
    let mut value = picked(&result, &SAME);
    set(&mut value, "display", picked(part("display").unwrap_or(&Value::Null), &[("width", "width"), ("height", "height")]));
    if let Some(cursor) = part("cursor") {
        set(&mut value, "cursor", picked(cursor, POINT_KEYS));
    }
    value.extend(picked(&result, &[("changed", "changed"), ("timed_out", "timedOut"), ("waited_ms", "waitedMs"), ("text", "text")]));
    let shot = part("screenshot");
    if let Some(shot) = shot {
        let mut view = picked(shot, &[("screenshot_id", "screenshotId"), ("width", "width"), ("height", "height"), ("scale", "scale")]);
        set(&mut view, "origin", picked(shot.get("origin").unwrap_or(&Value::Null), POINT_KEYS));
        view.extend(picked(shot, &[("mime_type", "mimeType")]));
        set(&mut value, "screenshot", view);
    }
    if json::get_str(&result, &["control", "controller"]) == Some("user") {
        set(&mut value, "note", "The user has control now: input fails until they give it back.");
    }
    set(&mut value, "desktopRef", desktop_ref(&desktop, &result));
    let Some(shot) = shot else { return Ok(value.into()) };
    let image = SessionToolImage {
        data: json::get_str(shot, &["base64"]).unwrap_or_default().to_owned(),
        mime_type: json::from_ref::<ChatImageMimeType>(shot.get("mimeType").unwrap_or(&Value::Null))?,
    };
    Ok(image_result(image, Some(value)).into())
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_desktops(), control_desktop(), desktop_action()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn desktops_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "desktops_test.rs"]
mod desktops_test;
