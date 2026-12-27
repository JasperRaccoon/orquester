//! Port of apps/daemon/src/mcp/tools/secret-runs.ts
//!
//! Catalog family `secrets` (Secrets management): `list_secrets`, `run_with_secrets`, `get_secret_run`, `cancel_secret_run` —
//! chat-only. Agents use the owner's named secrets without reading them: Orquester runs the command with each secret in its
//! environment, on the Orquester host or one of the owner's paired machines, and answers its output with every value masked.
//!
//! - A command every named secret allows on that target (the owner's allowed commands, Secrets panel) runs without a card: `scope`
//!   finds it allowed (`resolved.tier: "act"`), and the daemon checks it again when it starts the run (the authority:
//!   `secrets/runs.rs`).
//! - Any other command is Admin, family `secrets`: a card in every permission mode that shows the command, the secrets, the machine
//!   and the plain variables; never a grant. "Always allow" on the card (`rememberOption`) adds the exact command to each secret's
//!   allowed commands for that target.
//! - A workflow-owned chat cannot raise the card (`ADMIN_NOT_AVAILABLE`): it runs allowed commands only.
//!
//! Everything goes through `DaemonApi` (D-1): the list route, and the run operations (`secret_run_start` / `secret_run_read` /
//! `secret_run_cancel`, bound to the calling chat's principal).
use super::{caution, chat_caller, fields, object, own_chat_claim, row, set, spread, titled_text, tool_error, unwrap};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AdminFamily, ApprovalPreviewSection, MachineResponse, SECRET_COMMAND_MAX_CHARS, SECRET_RUN_DEFAULT_TIMEOUT_MINUTES, SECRET_RUN_MAX_ENV,
    SECRET_RUN_MAX_SECRETS, SECRET_RUN_MAX_TIMEOUT_MINUTES, SECRET_RUN_OUTPUT_TAIL_BYTES, SecretRunShape, SecretRunStatus, SecretRunSummary,
    SecretSummary, SecretsListResponse, ToolApprovalRememberOption, ToolsetId, machine_routes, secret_allowed_command_allows, secrets_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonApiOptional, DaemonMethod, DaemonRequestOptions, DaemonSecretRunOptions, SecretRunApproval, SecretRunStartRequest,
};
use orq_mcp_1::mcp::errors::expect_ok;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallApprovalOutcome, CallContext, MUTATING, OrquesterTool, PerCall, READ_ONLY, ScopeClaim, ScopeContext,
    ScopeReads, ThreadCaller, Tier, ToolAnnotations, ToolArgs, ToolResultKind, ToolSpec, define_tool,
};
use rt::Result;
use rt::json::{Map, Value};
use rt::path::{basename, join};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::{Schema, z};

const HOST_NAME: &str = "Orquester host";
/// How long run_with_secrets waits for the run to end by default, in seconds.
const DEFAULT_START_WAIT_SECONDS: i64 = 20;
const MAX_WAIT_SECONDS: i64 = 600;

fn unavailable() -> rt::Error {
    tool_error("SECRETS_UNAVAILABLE", "Commands with secrets are not available here.")
}

/// The caller's project as secrets store it (`<workspaces_dir>/<workspace>/<project>`), or `None`.
fn stored_project(api: &dyn DaemonApi, caller: &ThreadCaller) -> Option<String> {
    if caller.project_path.is_empty() || caller.workspace.is_empty() {
        return None;
    }
    Some(join(&[&api.workspaces_dir(), &caller.workspace, &basename(&caller.project_path)]))
}

async fn list_for(api: &dyn DaemonApi) -> Result<SecretsListResponse> {
    expect_ok(api.request(DaemonMethod::Get, secrets_routes::LIST, DaemonRequestOptions::default()).await?)
}

/// The secret `name` resolves to for the caller, as the daemon resolves it (`resolve_for_run`): the project's own folder first, then
/// its repo's, then the global one. `None` for a name none answers.
fn resolve_name<'s>(list: &'s SecretsListResponse, name: &str, project: Option<&str>) -> Option<&'s SecretSummary> {
    let candidates = || list.secrets.iter().filter(|secret| secret.name == name);
    project
        .and_then(|project| candidates().find(|secret| secret.project_path.as_deref() == Some(project)))
        .or_else(|| candidates().find(|secret| secret.project_path.is_some()))
        .or_else(|| candidates().find(|secret| secret.project_path.is_none()))
}

fn run_view(run: &SecretRunSummary) -> Map<String, Value> {
    let mut view = object(json!({ "run_id": run.run_id, "status": run.status }));
    if let Some(exit_code) = run.exit_code {
        set(&mut view, "exit_code", exit_code);
    }
    if let Some(signal) = &run.signal {
        set(&mut view, "signal", signal);
    }
    set(&mut view, "machine", &run.machine_name);
    if let Some(machine_id) = &run.machine_id {
        set(&mut view, "machine_id", machine_id);
    }
    set(&mut view, "secrets", &run.secrets);
    set(&mut view, "started_at", &run.started_at);
    match &run.finished_at {
        Some(at) => set(&mut view, "finished_at", at),
        None => set(&mut view, "stops_at", &run.deadline_at),
    }
    set(&mut view, "output", &run.output);
    set(&mut view, "output_bytes", run.output_bytes);
    if run.output_bytes > SECRET_RUN_OUTPUT_TAIL_BYTES as i64 {
        set(&mut view, "output_truncated", true);
    }
    if let Some(problem) = run.problem.as_ref().filter(|problem| !problem.is_empty()) {
        set(&mut view, "problem", problem);
    }
    if run.status == SecretRunStatus::Running {
        set(&mut view, "note", "Still running: get_secret_run with wait_seconds waits for it to end; cancel_secret_run stops it.");
    }
    view
}

// list_secrets

async fn run_list(_args: ToolArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "list_secrets")?;
    let list = list_for(&*ctx.api).await?;
    let secrets: Vec<Map<String, Value>> = list
        .secrets
        .iter()
        .map(|secret| {
            let mut view = object(json!({ "name": secret.name, "scope": if secret.project_path.is_none() { "global" } else { "project" } }));
            if secret.short == Some(true) {
                set(&mut view, "not_masked", "Its value is too short to be masked in output.");
            }
            let allowed = secret.allowed.iter().map(|entry| {
                let machine = entry.machine_id.as_ref().map(|id| entry.machine_name.as_ref().unwrap_or(id).as_str());
                let mut view = object(json!({ "command": entry.command, "machine": machine.unwrap_or(HOST_NAME) }));
                if let Some(machine_id) = &entry.machine_id {
                    set(&mut view, "machine_id", machine_id);
                }
                if let Some(cwd) = &entry.cwd {
                    set(&mut view, "cwd", cwd);
                }
                if !entry.env_names.is_empty() {
                    set(&mut view, "env_names", &entry.env_names);
                }
                if entry.exact == Some(true) {
                    set(&mut view, "literal", true);
                }
                view
            });
            set(&mut view, "allowed_commands", allowed.collect::<Vec<_>>());
            view
        })
        .collect();
    let mut result = object(json!({ "secrets": secrets }));
    if secrets.is_empty() {
        set(&mut result, "note", "No secrets yet. The owner adds them in the Secrets panel (right sidebar); never ask for a secret in chat.");
    }
    Ok(result)
}

fn list_secrets() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_secrets".into(),
        title: "List the secrets you can use".into(),
        description: "The owner's secrets this chat can use with run_with_secrets: this project's and the global ones, by NAME only (you never get a value), each with the commands the owner allowed to receive it. A run matching one (command, machine, cwd, and env names among env_names) goes without asking; any other waits for the owner's approval card. `*` matches any text unless literal.".into(),
        input: Default::default(),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Secrets,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: ToolArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Metadata, false));
    define_tool(OrquesterTool::new(spec, scope, run_list))
}

// run_with_secrets

#[derive(Deserialize)]
struct RunArgs {
    secrets: IndexSet<String>,
    command: String,
    machine_id: Option<String>,
    cwd: Option<String>,
    env: Option<IndexMap<String, String>>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    timeout_minutes: Option<i64>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    wait_seconds: Option<i64>,
}

struct RunCheck {
    /// Every name resolves and every secret allows this command on this target.
    allowed: bool,
    /// Some name resolves to nothing.
    missing: bool,
    machine_name: String,
}

async fn check_run(args: &RunArgs, ctx: &ScopeContext) -> Result<RunCheck> {
    let caller = chat_caller(&ctx.caller, "run_with_secrets")?;
    let api = &*ctx.api;
    let list = list_for(api).await?;
    let project = stored_project(api, caller);
    let resolved: Vec<Option<&SecretSummary>> = args.secrets.iter().map(|name| resolve_name(&list, name, project.as_deref())).collect();
    let mut machine_name = HOST_NAME.to_owned();
    if let Some(machine_id) = &args.machine_id {
        let res = api.request(DaemonMethod::Get, &machine_routes::machine(machine_id), DaemonRequestOptions::default()).await?;
        machine_name = expect_ok::<MachineResponse>(res)?.machine.name;
    }
    // The engine's own rule (`SecretsService::allows`): it checks again when it starts the run.
    let shape = SecretRunShape {
        command: args.command.clone(),
        machine_id: args.machine_id.clone(),
        cwd: args.cwd.clone(),
        env_names: args.env.iter().flat_map(IndexMap::keys).cloned().collect(),
        project_path: project,
    };
    let allows = |secret: &SecretSummary| {
        let via_repo = secret.project_path.is_some() && secret.project_path != shape.project_path;
        secret.allowed.iter().any(|entry| secret_allowed_command_allows(entry, &shape, via_repo))
    };
    Ok(RunCheck { allowed: resolved.iter().all(|secret| secret.is_some_and(allows)), missing: resolved.contains(&None), machine_name })
}

fn run_card(args: &RunArgs, check: RunCheck, caller: &ThreadCaller) -> ApprovalPreview {
    let names = args.secrets.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
    let machine_name = check.machine_name;
    let directory = args.cwd.as_deref().unwrap_or(if args.machine_id.is_some() { "The machine user's home" } else { "The project folder" });
    let limit = args.timeout_minutes.unwrap_or(SECRET_RUN_DEFAULT_TIMEOUT_MINUTES);
    let rows = vec![row("Secrets", &names), row("Runs on", &machine_name), row("Directory", directory), row("Time limit", format!("{limit} minutes"))];
    let command = ApprovalPreviewSection::Code {
        title: "Command".into(),
        language: Some("bash".into()),
        text: args.command.clone(),
        partial: None,
        sha256: None,
    };
    let mut sections = vec![fields("The run", rows), command];
    if let Some(env) = args.env.as_ref().filter(|env| !env.is_empty()) {
        sections.push(fields("Plain variables", env.iter().map(|(name, value)| row(name, value)).collect()));
    }
    let secret = if args.secrets.len() == 1 { "the secret" } else { "each secret" };
    sections.push(titled_text("What happens", format!("The command gets {secret} as an environment variable and runs in the background; its output comes back to the agent with every value masked. The agent never sees a value, but a command can still send one somewhere: approve only a command you trust.")));
    if caller.exchange.is_some() {
        sections.push(caution("Another agent started this turn: nobody may be watching this chat. Unanswered, the card is denied after 30 minutes."));
    }
    ApprovalPreview {
        title: format!("Run a command with {names} on {machine_name}"),
        sections,
        ungrantable: Some(true),
        remember_option: Some(ToolApprovalRememberOption {
            label: "Always allow".into(),
            hint: format!("Approve, and let exactly this command — in this directory, with these variable names — use {names} on {machine_name} from now on without asking. Edit or remove it in the Secrets panel."),
        }),
        scope_label: machine_name,
        ..Default::default()
    }
}

fn run_body(args: &RunArgs) -> Value {
    let mut body = object(json!({ "secrets": args.secrets, "command": args.command, "machineId": args.machine_id }));
    if let Some(cwd) = &args.cwd {
        set(&mut body, "cwd", cwd);
    }
    if let Some(env) = &args.env {
        set(&mut body, "env", env);
    }
    if let Some(minutes) = args.timeout_minutes {
        set(&mut body, "timeoutMinutes", minutes);
    }
    body.into()
}

async fn run_run(args: RunArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "run_with_secrets")?;
    let DaemonApiOptional { secret_run_start: Some(start), secret_run_read: Some(read), .. } = ctx.api.optional() else {
        return Err(unavailable());
    };
    let opts = || DaemonSecretRunOptions { signal: Some(ctx.signal.clone()), ..Default::default() };
    let approval = ctx.approval.as_ref().filter(|approval| approval.outcome == CallApprovalOutcome::Approved);
    let approved = approval.map(|approval| SecretRunApproval { remember: approval.remember });
    let started = unwrap(start(SecretRunStartRequest { body: run_body(&args), approved }, opts()).await?)?;
    let remembered = started.remembered;
    let mut run = started;
    let wait = args.wait_seconds.unwrap_or(DEFAULT_START_WAIT_SECONDS) * 1000;
    if run.status == SecretRunStatus::Running
        && wait > 0
        && !ctx.signal.aborted()
        && let Ok(read) = read(run.run_id.clone(), wait, opts()).await?
    {
        run = read;
    }
    let mut result = run_view(&run);
    spread(
        &mut result,
        match remembered {
            Some(true) => object(json!({ "remembered": "The owner allowed this command for these secrets: run exactly the same way (command, machine, directory, variable names), it runs without asking." })),
            Some(false) => object(json!({ "remembered_not_kept": "The owner chose Always allow, but it could not be kept for every secret; the next run may ask again." })),
            None => Map::new(),
        },
    );
    Ok(result)
}

fn secret_name() -> Schema {
    z::string().regex(rt::re!(r"^[A-Z_][A-Z0-9_]{0,127}$")).message("a secret name from list_secrets (capital letters, digits and _)")
}

fn run_with_secrets() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "run_with_secrets".into(),
        title: "Run a command with secrets".into(),
        description: "Run a command that needs the owner's secrets (passwords, keys, tokens) without seeing them: each named secret becomes an environment variable of the command, on the Orquester host or a paired machine, and its output comes back with every value masked as «secret:NAME». A command the owner allowed (list_secrets) runs at once; any other waits for their approval card. Runs in the background: waits wait_seconds, then get_secret_run. Keep the command text identical between runs (changing values in env). Never print, decode or copy a secret out.".into(),
        input: z::shape([
            (
                "secrets",
                z::array(secret_name())
                    .min(1)
                    .max(SECRET_RUN_MAX_SECRETS)
                    .describe("Secret names from list_secrets; each becomes an environment variable of that name."),
            ),
            (
                "command",
                z::string().min(1).max(SECRET_COMMAND_MAX_CHARS).describe("bash (login shell on machines; on the host no profile, the server's PATH); PowerShell on Windows. Read each secret as \"$NAME\"; never write a value."),
            ),
            (
                "machine_id",
                z::string().trim().min(1).max(200).optional().describe("A machine from list_machines (paired, Commands on); omit for the Orquester host."),
            ),
            (
                "cwd",
                z::string()
                    .min(1)
                    .max(4096)
                    .optional()
                    .describe("Host: inside this chat's project (default its root). Machine: an absolute path (default home)."),
            ),
            (
                "env",
                z::record_of(z::string().max(16 * 1024))
                    .optional()
                    .describe(format!("Plain env vars (max {SECRET_RUN_MAX_ENV}; PATH, LD_*, NODE_OPTIONS… refused). Put values that change between runs here to keep the command text fixed.")),
            ),
            (
                "timeout_minutes",
                z::number()
                    .int()
                    .min(1)
                    .max(SECRET_RUN_MAX_TIMEOUT_MINUTES)
                    .optional()
                    .describe(format!("Stopped after this many minutes (default {SECRET_RUN_DEFAULT_TIMEOUT_MINUTES}).")),
            ),
            (
                "wait_seconds",
                z::number()
                    .int()
                    .min(0)
                    .max(MAX_WAIT_SECONDS)
                    .optional()
                    .describe(format!("Wait up to this long for it to end (default {DEFAULT_START_WAIT_SECONDS}); it keeps running after: get_secret_run.")),
            ),
            ("reason", z::string().max(300).optional().describe("Why, for the owner's approval card.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Secrets,
        tier: PerCall::by(|_args: &RunArgs, scope: &ScopeClaim| scope.resolved.as_ref().map_or(Tier::Admin, |resolved| resolved.tier)),
        annotations: ToolAnnotations { open_world_hint: Some(true), ..MUTATING },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: RunArgs, ctx: ScopeContext| {
        let claim = own_chat_claim(&ctx, ScopeReads::Metadata, true);
        if ctx.caller.thread().is_none() {
            return Ok(claim);
        }
        Ok(match check_run(&args, &ctx).await {
            Ok(check) if !check.allowed && !check.missing => claim,
            // Allowed, or a name that resolves to nothing (the run refuses it, no card for it); or an unknown or unusable machine, an
            // unreadable list: no card, the start names the refusal.
            _ => ScopeClaim { resolved: Some(Tier::Act.into()), ..claim },
        })
    };
    let approval = async |args: RunArgs, ctx: ScopeContext| {
        let caller = chat_caller(&ctx.caller, "run_with_secrets")?;
        Ok(run_card(&args, check_run(&args, &ctx).await?, caller))
    };
    define_tool(OrquesterTool::new(spec, scope, run_run).with_admin_family(AdminFamily::Secrets).with_approval(approval))
}

// get_secret_run / cancel_secret_run

fn run_id() -> Schema {
    z::string().trim().min(1).max(200).describe("run_id from run_with_secrets.")
}

#[derive(Deserialize)]
struct ReadArgs {
    run_id: String,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    wait_seconds: Option<i64>,
}

async fn run_read(args: ReadArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "get_secret_run")?;
    let read = ctx.api.optional().secret_run_read.ok_or_else(unavailable)?;
    let opts = DaemonSecretRunOptions { signal: Some(ctx.signal.clone()), ..Default::default() };
    let run = unwrap(read(args.run_id, args.wait_seconds.unwrap_or(0) * 1000, opts).await?)?;
    Ok(run_view(&run))
}

fn get_secret_run() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "get_secret_run".into(),
        title: "Read a run with secrets".into(),
        description: "A run_with_secrets run of this chat: status, exit code and the masked output tail. wait_seconds waits (up to 600) for it to end first.".into(),
        input: z::shape([
            ("run_id", run_id()),
            ("wait_seconds", z::number().int().min(0).max(MAX_WAIT_SECONDS).optional().describe("Wait up to this long for it to end (default 0).")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Secrets,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: ReadArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Metadata, false));
    define_tool(OrquesterTool::new(spec, scope, run_read))
}

#[derive(Deserialize)]
struct CancelArgs {
    run_id: String,
}

async fn run_cancel(args: CancelArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, "cancel_secret_run")?;
    let cancel = ctx.api.optional().secret_run_cancel.ok_or_else(unavailable)?;
    let run = unwrap(cancel(args.run_id, DaemonSecretRunOptions::default()).await?)?;
    Ok(run_view(&run))
}

fn cancel_secret_run() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "cancel_secret_run".into(),
        title: "Stop a run with secrets".into(),
        description: "Stop a running run_with_secrets run of this chat (SIGTERM to everything it started, then SIGKILL). Answers the run as it ends.".into(),
        input: z::shape([("run_id", run_id())]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Secrets,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations { destructive_hint: Some(true), ..MUTATING },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: CancelArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::Metadata, true));
    define_tool(OrquesterTool::new(spec, scope, run_cancel))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_secrets(), run_with_secrets(), get_secret_run(), cancel_secret_run()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn secret_runs_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
