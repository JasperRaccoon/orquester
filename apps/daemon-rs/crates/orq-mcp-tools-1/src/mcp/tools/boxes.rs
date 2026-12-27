//! Port of apps/daemon/src/mcp/tools/boxes.ts
//!
//! Catalog family `boxes` (Ephemeral AI VMs spec §13): temporary cloud machines an agent chat rents for a task (`create_box`,
//! `list_boxes`, `box_exec`, `box_exec_output`, `box_upload`, `box_download`, `box_forward_port`, `destroy_box`) and lending it logins
//! (`box_lend_accounts`, `box_return_accounts`). Chat-only (like `request_secret`): external MCP clients do not get them; the daemon
//! advertises them only while the plugin can rent a box, and the two lending tools also to a chat already running in a box
//! (`session_tools/manifest.rs`).
//!
//! - **Approval.** `create_box` spends the owner's money, so every call opens a `spend` card (`spend_family`: in every permission mode,
//!   workflow-owned and agent-to-agent chats included, never grantable) showing provider, size, region, the estimated $/h, the time limit
//!   and the worst-case cost. The provider, size and region are resolved BEFORE the card (from the plugin's kinds and offers routes) and
//!   pinned: what the owner approved is what is rented.
//! - **The owner's own machines** (`provider: "byo"`, paired in the plugin's settings) cost nothing, but an agent must not run commands on
//!   them unseen: `create_box` with that provider opens a "Use your machine" card (same family, same rules, never grantable) naming the
//!   machine; the approved machine is lent to the chat until its time limit, `destroy_box` or the chat closing, then given back (never
//!   destroyed). It is used only when asked for by provider, or when no rented provider rents the kind. Machines (tailnet machines spec
//!   2026-11-22 §4.1): the daemon offers an agent only machines it may run commands on (a Hidden one is unknown to it), a machine the
//!   owner set to Free use with Commands and SSH on is lent without a card, and `list_boxes` shows an owner's machine only while the
//!   daemon lists it to the chat.
//! - **Ownership** is the daemon's: the temporary-box routes and the `DaemonApi` box operations reach only the calling chat's own boxes
//!   (`boxes/temporary/tools.rs`).
//! - **Nothing is copied into a box**: the agent moves what it needs itself, over plain `ssh`, `scp` and `rsync` with the box's
//!   `orq-<name>` alias (agent SSH, spec 2026-11-22 §4.3), or with `box_upload` / `box_download` (streamed by the daemon, never through
//!   JSON; paths inside the chat's project, spelled as host paths, whose files are in the project's own box for a box project).
//! - **Lending** (spec docs/superpowers/specs/2026-11-03-lend-accounts-to-boxes-design.md §8, §9): `box_lend_accounts` uses subscription
//!   quota and exposes tokens to the box, so it opens a `spend` card like `create_box`. The accounts, box and minutes are resolved BEFORE
//!   the card and pinned; no token ever passes through this module.
//!
//! Everything goes through `DaemonApi` (D-1): this module uses types and pure contracts only.
use super::{caution, row, set, set_text};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AccountLend, AccountLendsResponse, ApprovalPreviewSection, BOX_KIND_LABELS, BOX_KINDS, BOX_LEND_MAX_ACCOUNTS, BOX_LEND_MAX_MINUTES, BOX_LEND_MIN_MINUTES,
    BYO_PROVIDER_ID, BoxKind, BoxKindsResponse, BoxLendAgent, BoxLentAccount, BoxOffersResponse, BoxProviderId, BoxProviderInfo, BoxProvidersResponse, BoxResponse,
    BoxSizeOffer, BoxState, BoxSummary, CreateTemporaryBoxRequest, LendAccountPick, LendAccountsPreviewRequest, LendAccountsPreviewResponse, LendAccountsRequest,
    LendAccountsResponse, SYSTEM_ACCOUNT_ID, SpendFamily, TEMPORARY_BOX_DEFAULT_LIFETIME_MINUTES, TEMPORARY_BOX_MAX_LIFETIME_MINUTES,
    TEMPORARY_BOX_MIN_LIFETIME_MINUTES, TEMPORARY_BOX_PURPOSE_MAX_CHARS, TemporaryBoxesResponse, ToolsetId, account_lend_routes, box_routes, machine_routes,
    temporary_box_routes,
};
use orq_boxes_temporary_1::boxes::temporary::contract::{BoxExecRequest, BoxExecResult, BoxOutputTail, BoxShell, BoxTransferRequest, BoxTransferResult};
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonApi, DaemonBoxCallOptions, DaemonChatBox, DaemonChatBoxTarget, DaemonMethod, DaemonOutcome, DaemonRequestOptions, DaemonResponse,
};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_2::mcp::addressing::caller_host_path;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, DESTRUCTIVE, MUTATING, OrquesterTool, PerCall, ScopeClaim, ScopeContext, ScopeReads, ScopeResolution,
    ScopeSelf, ThreadCaller, Tier, ToolAnnotations, ToolCaller, ToolResultKind, ToolSpec, define_tool,
};
use rt::intl::{DateTimeFormat, DateTimeFormatOptions};
use rt::json::{self, Map, Value};
use rt::promise::finish2;
use rt::{Result, date, num};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use zod::{Schema, ZodRawShape, z};

// Limits

pub const BOX_EXEC_DEFAULT_TIMEOUT_SECONDS: i64 = 600;
pub const BOX_EXEC_MAX_TIMEOUT_SECONDS: i64 = 7_200;
pub const BOX_EXEC_COMMAND_MAX_CHARS: usize = 64 * 1024;
pub const BOX_OUTPUT_MAX_WAIT_SECONDS: i64 = 600;

/// How long `create_box` waits for a box to become ready, per kind (Windows images and GPU marketplaces are slow).
const fn box_ready_timeout_ms(kind: BoxKind) -> i64 {
    match kind {
        BoxKind::Linux => 15 * 60_000,
        BoxKind::LinuxGpu | BoxKind::Windows => 25 * 60_000,
        BoxKind::WindowsGpu => 30 * 60_000,
        BoxKind::Macos => 20 * 60_000,
    }
}

/// The kind as the card's title says it: "Rent a Linux box".
const fn kind_words(kind: BoxKind) -> &'static str {
    match kind {
        BoxKind::Linux => "Linux",
        BoxKind::LinuxGpu => "Linux + GPU",
        BoxKind::Windows => "Windows",
        BoxKind::WindowsGpu => "Windows + GPU",
        BoxKind::Macos => "macOS",
    }
}

const SETUP_HINT: &str = "Settings › Plugins › Ephemeral AI VMs";

// Helpers

zod::schema! {
    static BOX_ID_FIELD = z::string().trim().min(1).max(100).describe("A box id from create_box or list_boxes.");
}

fn thread_caller<'c>(caller: &'c ToolCaller, tool: &str) -> Result<&'c ThreadCaller> {
    caller.thread().ok_or_else(|| ToolError::new("TOOL_NOT_FOUND", format!("{tool} is a chat tool.")).into())
}

fn invalid(message: String) -> rt::Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

/// A box operation's refusal as a tool error (the daemon's message is written for the agent).
fn unwrap<T>(outcome: DaemonOutcome<T>) -> Result<T> {
    outcome.map_err(|refusal| ToolError::new(refusal.code, refusal.message).into())
}

fn unwired() -> rt::Error {
    ToolError::new("BOXES_DISABLED", "Temporary boxes are not available right now.").into()
}

/// A daemon answer that is not an error.
fn accepted(res: DaemonResponse) -> Result<Value> {
    if res.status >= 400 { Err(daemon_error(&res, None).into()) } else { Ok(res.body) }
}

/// The claim of a call on the caller's own box: no project, the caller itself.
fn own_box_scope(ctx: &ScopeContext, reads: ScopeReads, writes: bool) -> ScopeClaim {
    let sessions = ctx.caller.thread().map(|thread| thread.thread_id.clone()).into_iter().collect();
    ScopeClaim { sessions, self_: Some(ScopeSelf::Allow), reads, writes, ..Default::default() }
}

/// The claim of a transfer: the box call's, plus the host path it reads (upload) or writes (download). The gate classifies that path
/// like any other tool's (outside every project is refused; another project's is a card below Full access) before the daemon's own check
/// that it lies in this chat's project (`boxes/temporary/tools.rs`).
fn transfer_scope(local_path: &str, ctx: &ScopeContext, reads: ScopeReads, writes: bool) -> Result<ScopeClaim> {
    let paths = ctx.caller.thread().map(|thread| Ok::<_, rt::Error>(vec![host_path(thread, local_path)?])).transpose()?;
    Ok(ScopeClaim { paths, ..own_box_scope(ctx, reads, writes) })
}

/// A host path the agent gave ([`caller_host_path`]): relative ones are taken from its cwd (else its project root).
fn host_path(caller: &ThreadCaller, path: &str) -> Result<String> {
    if caller.project_path.is_empty() {
        return Err(ToolError::new("NO_PROJECT", "This chat has no project, so there is nowhere on the host to move files from or to.").into());
    }
    caller_host_path(Some(caller), path, if caller.cwd.is_empty() { &caller.project_path } else { &caller.cwd })
}

fn money(usd: f64) -> String {
    format!("${}", num::to_fixed(usd, if usd < 1.0 { 3 } else { 2 }))
}

/// Minutes as the card says them: "45 min", "2 h", "1 h 30 min", "3 d 4 h".
fn duration_label(minutes: i64) -> String {
    let (days, hours, mins) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    let mut parts = Vec::new();
    if days != 0 {
        parts.push(format!("{days} d"));
    }
    if hours != 0 {
        parts.push(format!("{hours} h"));
    }
    if mins != 0 && days == 0 {
        parts.push(format!("{mins} min"));
    }
    if parts.is_empty() { "0 min".to_owned() } else { parts.join(" ") }
}

/// A moment as the card says it, in UTC (the daemon's clock is not the reader's): "19:40 UTC" today, else "Nov 13, 19:40 UTC".
fn time_label(iso: &str, now: i64) -> Result<String> {
    let Some(at) = date::parse_ms(iso) else { return Ok("unknown".to_owned()) };
    let stamp = date::iso(at);
    let time = format!("{} UTC", &stamp[11..16]);
    if stamp[..10] == date::iso(now)[..10] {
        return Ok(time);
    }
    let format = DateTimeFormat::new(DateTimeFormatOptions { time_zone: Some("UTC".to_owned()), month: "short", day: "numeric", ..Default::default() })?;
    Ok(format!("{}, {time}", format.format(at as f64)?))
}

fn size_label(size: &BoxSizeOffer) -> String {
    let mut parts = vec![format!("{} vCPU", num::to_string(size.vcpu)), format!("{} GB RAM", num::to_string(size.ram_gb))];
    if let Some(disk) = size.disk_gb {
        parts.push(format!("{} GB disk", num::to_string(disk)));
    }
    if let Some(gpu) = &size.gpu {
        let vram = gpu.vram_gb.map(|vram| format!(" ({} GB)", num::to_string(vram))).unwrap_or_default();
        parts.push(format!("GPU {}× {}{vram}", gpu.count, gpu.model));
    }
    format!("{} — {}", size.label, parts.join(" · "))
}

/// An output tail as the agent reads it.
fn set_tail(result: &mut Map<String, Value>, prefix: &str, output: &BoxOutputTail) {
    set(result, prefix, &output.text);
    set(result, &format!("{prefix}_bytes"), output.bytes);
    set(result, &format!("{prefix}_truncated"), output.truncated);
}

/// A box as `list_boxes` and `destroy_box` show it.
fn box_view(r#box: &BoxSummary) -> Map<String, Value> {
    let mut view = Map::new();
    set(&mut view, "box_id", &r#box.id);
    set(&mut view, "kind", r#box.kind);
    set(&mut view, "provider", r#box.provider);
    set(&mut view, "state", r#box.state);
    set_text(&mut view, "state_reason", r#box.state_reason.as_deref());
    if let Some(reason) = r#box.destroyed_reason {
        set(&mut view, "destroyed_reason", reason);
    }
    set(&mut view, "os", r#box.os);
    set(&mut view, "arch", r#box.arch);
    set(&mut view, "connected", r#box.connected);
    set(&mut view, "hourly_usd", r#box.hourly_usd);
    set(&mut view, "estimated_cost_usd", num::round(r#box.estimated_cost_usd * 100.0) / 100.0);
    set(&mut view, "deadline", &r#box.deadline_at);
    set(&mut view, "purpose", &r#box.purpose_note);
    set_ssh(&mut view, r#box);
    view
}

/// The box's `orq-<name>` alias for this chat and the command that opens a shell with it, when it has one.
fn set_ssh(view: &mut Map<String, Value>, r#box: &BoxSummary) {
    if let Some((alias, command)) = json::non_empty(r#box.ssh_alias.as_deref()).zip(json::non_empty(r#box.ssh_command.as_deref())) {
        set(view, "ssh_alias", alias);
        set(view, "ssh_command", command);
    }
}

/// A read of one of the plugin's routes; they are not there while it is off.
async fn get_json<T: DeserializeOwned>(api: &dyn DaemonApi, path: &str) -> Result<T> {
    let res = api.request(DaemonMethod::Get, path, DaemonRequestOptions::default()).await?;
    // A 404 that is not the plugin's own refusal (a `BOX_*` code): its routes are not there.
    if res.status == 404 && !json::get_str(&res.body, &["code"]).is_some_and(|code| code.starts_with("BOX")) {
        return Err(ToolError::new(
            "BOXES_DISABLED",
            format!("The Ephemeral AI VMs plugin is not enabled. Ask the owner to turn it on and connect a provider in {SETUP_HINT}."),
        )
        .into());
    }
    json::from_value(accepted(res)?)
}

/// `a, b, c`.
fn joined<T: ToString>(names: impl IntoIterator<Item = T>) -> String {
    names.into_iter().map(|name| name.to_string()).collect::<Vec<_>>().join(", ")
}

// create_box: the plan the card shows and the run rents

/// A region or image of a [`BoxPlan`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxPlanChoice {
    pub id: String,
    pub label: String,
}

/// What `create_box` would rent.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxPlan {
    pub kind: BoxKind,
    pub provider: BoxProviderInfo,
    pub size: BoxSizeOffer,
    pub region: BoxPlanChoice,
    pub image: Option<BoxPlanChoice>,
    pub lifetime_minutes: i64,
    pub hourly_usd: Option<f64>,
}

/// What [`plan_box`] is asked for: `create_box`'s arguments but its purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanBoxArgs<'a> {
    pub kind: BoxKind,
    pub provider: Option<&'a str>,
    pub size: Option<&'a str>,
    pub region: Option<&'a str>,
    pub lifetime_minutes: Option<i64>,
}

/// Resolve what `create_box` would rent from the plugin's routes: the provider (the requested one, else the cheapest connected one for
/// the kind), the size (requested, else the cheapest priced), the region (requested, else the first the size is offered in), the time
/// limit (default 2 h, capped by the provider). Fails with a refusal naming what to set up when nothing can rent the kind.
pub async fn plan_box(api: &dyn DaemonApi, args: PlanBoxArgs<'_>) -> Result<BoxPlan> {
    let (kinds, providers) =
        finish2(get_json::<BoxKindsResponse>(api, box_routes::KINDS), get_json::<BoxProvidersResponse>(api, box_routes::PROVIDERS)).await?;
    let label = BOX_KIND_LABELS.get(args.kind);
    let availability = kinds.kinds.iter().find(|entry| entry.kind == args.kind);
    let connected = availability.map(|entry| entry.providers.as_slice()).unwrap_or_default();
    let Some(cheapest) = connected.first().copied() else {
        let candidates = joined(providers.providers.iter().filter(|provider| provider.kinds.contains(&args.kind)).map(|provider| &provider.label));
        let candidates = if candidates.is_empty() { candidates } else { format!(": {candidates}") };
        let macos = if args.kind == BoxKind::Macos {
            " macOS boxes need the Blacksmith setup there (a GitHub organisation with the Blacksmith app)."
        } else {
            ""
        };
        return Err(ToolError::new(
            "BOX_PROVIDER_NOT_CONFIGURED",
            format!("No provider that rents {label} boxes is set up. Ask the owner to connect one in {SETUP_HINT}{candidates}.{macos}"),
        )
        .into());
    };
    if let Some(reason) = availability.and_then(|entry| json::non_empty(entry.unavailable_reason.as_deref())) {
        return Err(ToolError::new("BOX_CONNECTION_NOT_CONFIGURED", format!("{label} boxes cannot be rented right now: {reason} ({SETUP_HINT}).")).into());
    }
    let provider_id = match args.provider {
        Some(name) => {
            let named = BoxProviderId::parse(name);
            if named == Some(BYO_PROVIDER_ID) && !connected.contains(&BYO_PROVIDER_ID) {
                return Err(ToolError::new(
                    "BOX_NOT_READY",
                    format!(
                        "None of the owner's own {} machines is free and online right now (they are paired in {SETUP_HINT}). Ask the owner, or rent one from {}.",
                        kind_words(args.kind),
                        joined(connected)
                    ),
                )
                .into());
            }
            named
                .filter(|named| connected.contains(named))
                .ok_or_else(|| invalid(format!("provider must be one of the connected providers for {label}: {}.", joined(connected))))?
        }
        None => cheapest,
    };
    let Some(provider) = providers.providers.into_iter().find(|entry| entry.id == provider_id) else {
        return Err(ToolError::new("BOX_PROVIDER_NOT_CONFIGURED", format!("The provider {provider_id} is not set up ({SETUP_HINT}).")).into());
    };
    let offers: BoxOffersResponse = get_json(api, &box_routes::offers(provider_id.as_ref(), args.kind)).await?;

    let size = match args.size {
        Some(id) => offers.sizes.iter().find(|offer| offer.id == id).ok_or_else(|| {
            invalid(format!(
                "{} has no {label} size \"{}\". Sizes: {}.",
                provider.label,
                clip_text(id, MAX_ECHO_CHARS),
                joined(offers.sizes.iter().take(20).map(|offer| &offer.id))
            ))
        })?,
        None => {
            // The cheapest priced size; unpriced ones only when none has a price.
            let mut sizes: Vec<&BoxSizeOffer> = offers.sizes.iter().collect();
            rt::sort::sort_by_num(&mut sizes, |a, b| a.hourly_usd.unwrap_or(f64::INFINITY) - b.hourly_usd.unwrap_or(f64::INFINITY));
            sizes.first().copied().ok_or_else(|| ToolError::new("BOX_PROVIDER_ERROR", format!("{} offers no {label} size right now.", provider.label)))?
        }
    };
    let mut allowed = offers.regions.iter().filter(|region| size.regions.is_empty() || size.regions.contains(&region.id));
    let region = match args.region {
        Some(id) => allowed.clone().find(|entry| entry.id == id).ok_or_else(|| {
            invalid(format!(
                "Size {} of {} is not offered in region \"{}\". Regions: {}.",
                size.id,
                provider.label,
                clip_text(id, MAX_ECHO_CHARS),
                joined(allowed.clone().map(|entry| &entry.id))
            ))
        })?,
        None => allowed
            .next()
            .ok_or_else(|| ToolError::new("BOX_PROVIDER_ERROR", format!("{} offers size {} in no region right now.", provider.label, size.id)))?,
    };

    let max = provider.max_lifetime_minutes.unwrap_or(TEMPORARY_BOX_MAX_LIFETIME_MINUTES);
    let lifetime_minutes = args.lifetime_minutes.unwrap_or(TEMPORARY_BOX_DEFAULT_LIFETIME_MINUTES.min(max));
    if lifetime_minutes > max {
        return Err(invalid(format!("lifetime_minutes is at most {max} with {}.", provider.label)));
    }
    let region_label = match json::non_empty(region.country.as_deref()) {
        Some(country) => format!("{} ({country})", region.label),
        None => region.label.clone(),
    };
    Ok(BoxPlan {
        kind: args.kind,
        provider,
        size: size.clone(),
        region: BoxPlanChoice { id: region.id.clone(), label: region_label },
        image: offers.images.first().map(|image| BoxPlanChoice { id: image.id.clone(), label: image.label.clone() }),
        lifetime_minutes,
        hourly_usd: size.hourly_usd,
    })
}

const UNATTENDED_WARNING: &str = "This chat runs unattended (an automated workflow, or a turn another agent started). It waits for your answer here; unanswered, it is denied after 30 minutes.";

/// The card for one of the owner's own machines: nothing is billed, but the agent gets a shell on their machine, so it says whose
/// machine, as which user, and until when.
pub fn byo_machine_card(plan: &BoxPlan, purpose: &str, unattended: bool) -> ApprovalPreview {
    let machine = &plan.size.label;
    let mut sections = vec![
        purpose_section(purpose),
        ApprovalPreviewSection::Fields {
            title: Some("Your machine".to_owned()),
            rows: vec![
                row("Machine", machine),
                row("Kind", BOX_KIND_LABELS.get(plan.kind)),
                row("Time limit", duration_label(plan.lifetime_minutes)),
                row("Cost", "Free (your own machine)"),
            ],
        },
    ];
    if unattended {
        sections.push(caution(UNATTENDED_WARNING));
    }
    sections.push(caution(format!(
        "The agent can run any command on {machine} as the user orq-agent runs as there, and read or change what that user can, until it calls destroy_box, the time limit passes, or this chat closes. The machine is then given back, not wiped: what the agent left there stays."
    )));
    ApprovalPreview {
        title: format!("Use your machine: {machine}"),
        scope_label: "Runs on your own machine".to_owned(),
        sections,
        pins: Some(plan_pins(plan)),
        ungrantable: Some(true),
        ..Default::default()
    }
}

fn purpose_section(purpose: &str) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Text { title: Some("Purpose".to_owned()), text: purpose.to_owned(), partial: None }
}

/// The card (spec §13.2): what is rented, what it costs per hour and at worst.
pub fn box_card(plan: &BoxPlan, purpose: &str, unattended: bool) -> ApprovalPreview {
    if plan.provider.id == BYO_PROVIDER_ID {
        return byo_machine_card(plan, purpose, unattended);
    }
    let provider = &plan.provider.label;
    let whole = duration_label(plan.lifetime_minutes);
    let mut rows = vec![row("Provider", provider), row("Size", size_label(&plan.size)), row("Region", &plan.region.label)];
    rows.extend(plan.image.as_ref().map(|image| row("Image", &image.label)));
    rows.push(row("Estimated price", plan.hourly_usd.map_or_else(|| "unknown".to_owned(), |usd| format!("{}/h", money(usd)))));
    rows.push(row("Time limit", &whole));
    let worst = plan.hourly_usd.map(|usd| usd * plan.lifetime_minutes as f64 / 60.0);
    rows.push(row("Worst case", worst.map_or_else(|| "unknown".to_owned(), |usd| format!("{} if it runs the whole {whole}", money(usd)))));
    let mut sections = vec![purpose_section(purpose), ApprovalPreviewSection::Fields { title: Some("The box".to_owned()), rows }];
    if plan.hourly_usd.is_none() {
        sections.push(caution(format!("{provider} reported no price for this size: check its pricing before approving.")));
    }
    if unattended {
        sections.push(caution(UNATTENDED_WARNING));
    }
    sections.push(caution(format!(
        "{provider} bills your account from now until the box is destroyed: by the agent (destroy_box), at the time limit, or when this chat closes. Orquester copies nothing into the box; the agent decides what to upload."
    )));
    ApprovalPreview {
        title: format!("Rent a {} box", kind_words(plan.kind)),
        scope_label: format!("Billed to your {provider} account"),
        sections,
        pins: Some(plan_pins(plan)),
        ungrantable: Some(true),
        ..Default::default()
    }
}

/// The approved plan, frozen with the card ([`ApprovalPreview::pins`]): what `run` rents.
fn plan_pins(plan: &BoxPlan) -> IndexMap<String, String> {
    let mut pins = IndexMap::new();
    pins.insert("provider".to_owned(), plan.provider.id.to_string());
    pins.insert("size".to_owned(), plan.size.id.clone());
    pins.insert("region".to_owned(), plan.region.id.clone());
    if let Some(image) = &plan.image {
        pins.insert("image".to_owned(), image.id.clone());
    }
    pins.insert("lifetimeMinutes".to_owned(), plan.lifetime_minutes.to_string());
    pins
}

/// The machines the daemon lists to the caller; `None` when the read was refused. Read as sent: only a few of a machine's fields matter
/// here.
async fn listed_machines(api: &dyn DaemonApi) -> Result<Option<Vec<Value>>> {
    let res = api.request(DaemonMethod::Get, machine_routes::LIST, DaemonRequestOptions::default()).await?;
    if res.status >= 400 {
        return Ok(None);
    }
    Ok(Some(json::get_array(&res.body, &["machines"]).cloned().unwrap_or_default()))
}

/// Machines (tailnet machines spec §4.1.3): whether the plan borrows one of the owner's machines that is Free use with Commands and SSH
/// on (then no card is shown). Asked of the daemon with the chat's principal: a machine it does not list (Hidden, or unknown) or a
/// failed read means a card (fail closed).
async fn free_use_machine(api: &dyn DaemonApi, plan: &BoxPlan) -> Result<bool> {
    if plan.provider.id != BYO_PROVIDER_ID {
        return Ok(false);
    }
    let Some(machines) = listed_machines(api).await? else { return Ok(false) };
    let machine = machines.iter().find(|entry| json::get_str(entry, &["boxId"]) == Some(plan.size.id.as_str()));
    Ok(machine.is_some_and(|machine| {
        json::get_str(machine, &["visibility"]) == Some("free") && json::get_bool(machine, &["capabilities", "commands"]) == Some(true)
    }))
}

/// Destroy a box `create_box` gave up on (best effort: the reconciler catches what this misses).
async fn abandon(api: &dyn DaemonApi, box_id: &str, reason: &str) {
    // The box service's own deadline and the reconciler tear down what this could not.
    let _ = api.request(DaemonMethod::Delete, &temporary_box_routes::box_(box_id), with_reason(reason)).await;
}

fn with_reason(reason: &str) -> DaemonRequestOptions {
    DaemonRequestOptions { query: Some(IndexMap::from([("reason".to_owned(), reason.to_owned())])), ..Default::default() }
}

fn with_body(body: &impl Serialize) -> DaemonRequestOptions {
    DaemonRequestOptions { body: Some(json::to_value(body)), ..Default::default() }
}

/// `{ signal }`: the principal is the caller's own, which `DaemonApi` forces.
fn aborted_with(ctx: &CallContext) -> DaemonBoxCallOptions {
    DaemonBoxCallOptions { signal: Some(ctx.signal.clone()), principal: None }
}

/// The data every tool here shares: chat only, filed under `boxes`, a JSON result.
fn box_tool<A>(name: &str, title: &str, description: &str, tier: Tier, annotations: ToolAnnotations, input: ZodRawShape) -> ToolSpec<A> {
    ToolSpec {
        name: name.to_owned(),
        title: title.to_owned(),
        description: description.to_owned(),
        input,
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Boxes,
        tier: tier.into(),
        annotations,
        result_kind: ToolResultKind::Json,
    }
}

const fn hints(read_only: bool, destructive: Option<bool>, idempotent: bool, open_world: bool) -> ToolAnnotations {
    ToolAnnotations { read_only_hint: Some(read_only), destructive_hint: destructive, idempotent_hint: Some(idempotent), open_world_hint: Some(open_world) }
}

#[derive(Deserialize)]
struct CreateArgs {
    kind: BoxKind,
    provider: Option<String>,
    size: Option<String>,
    region: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    lifetime_minutes: Option<i64>,
    purpose: String,
}

impl CreateArgs {
    fn plan(&self) -> PlanBoxArgs<'_> {
        PlanBoxArgs {
            kind: self.kind,
            provider: self.provider.as_deref(),
            size: self.size.as_deref(),
            region: self.region.as_deref(),
            lifetime_minutes: self.lifetime_minutes,
        }
    }
}

/// The chat works with nobody at the keyboard.
const fn is_unattended(caller: &ThreadCaller) -> bool {
    caller.workflow_owned || caller.exchange.is_some()
}

/// What the approved pins say to rent; `None` unless they are whole.
fn rental(args: CreateArgs, pins: &IndexMap<String, String>) -> Option<CreateTemporaryBoxRequest> {
    let pin = |name: &str| json::non_empty(pins.get(name).map(String::as_str));
    Some(CreateTemporaryBoxRequest {
        kind: args.kind,
        provider: BoxProviderId::parse(pin("provider")?)?,
        size: pin("size")?.to_owned(),
        region: pin("region")?.to_owned(),
        image: pin("image").map(str::to_owned),
        lifetime_minutes: num::number(pin("lifetimeMinutes")?) as i64,
        purpose_note: args.purpose,
    })
}

async fn run_create_box(args: CreateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "create_box")?;
    let mut pins = ctx.approval.as_ref().and_then(|approval| approval.pins.clone());
    if pins.is_none() {
        // No card: only one of the owner's Free-use machines, checked again now (fail closed).
        let plan = plan_box(&*ctx.api, args.plan()).await?;
        if free_use_machine(&*ctx.api, &plan).await? {
            pins = Some(plan_pins(&plan));
        }
    }
    let kind = args.kind;
    // Fail closed: a box is rented only as a card showed it.
    let Some(body) = pins.and_then(|pins| rental(args, &pins)) else {
        return Err(ToolError::new("PERMISSION_DENIED", "create_box needs the owner's approval on its card.").into());
    };
    let (api, signal) = (&*ctx.api, &ctx.signal);
    let Some(wait_ready) = api.optional().box_wait_ready else { return Err(unwired()) };
    let res = api.request(DaemonMethod::Post, temporary_box_routes::LIST, with_body(&body)).await?;
    let created = json::from_value::<BoxResponse>(accepted(res)?)?.r#box;
    let cancelled = || ToolError::new("CANCELLED", "The call was cancelled; the box was destroyed.");
    if signal.aborted() {
        abandon(api, &created.id, "agent").await;
        return Err(cancelled().into());
    }
    let r#box = match wait_ready(created.id.clone(), box_ready_timeout_ms(kind), aborted_with(&ctx)).await? {
        Ok(r#box) => r#box,
        Err(refusal) => {
            let gave_up = signal.aborted() || refusal.code == "CANCELLED";
            abandon(api, &created.id, if gave_up { "agent" } else { "provisioning-failed" }).await;
            if gave_up {
                return Err(cancelled().into());
            }
            return Err(
                ToolError::new(refusal.code, format!("{} The box was destroyed; you may try again or another provider.", refusal.message)).into()
            );
        }
    };
    let mut result = Map::new();
    set(&mut result, "box_id", &r#box.id);
    set(&mut result, "kind", r#box.kind);
    set(&mut result, "provider", r#box.provider);
    set(&mut result, "os", r#box.os);
    set(&mut result, "arch", r#box.arch);
    set(&mut result, "hourly_usd", r#box.hourly_usd);
    set(&mut result, "deadline", &r#box.deadline_at);
    set_ssh(&mut result, &r#box);
    set(
        &mut result,
        "note",
        if r#box.provider == BYO_PROVIDER_ID {
            "The owner's own machine, lent to this chat: it is not empty, so touch only what the task needs. destroy_box gives it back (nothing is deleted); so do its deadline and this chat closing."
        } else {
            "Ready and empty: Orquester copied nothing into it. It bills until destroy_box, its deadline, or this chat closing."
        },
    );
    Ok(result)
}

fn create_box() -> AnyOrquesterTool {
    let spec = box_tool(
        "create_box",
        "Rent a temporary box",
        "Rent a cloud machine for this chat when the host can't do the job (CPU, RAM, another OS, a GPU, isolation). It COSTS the owner money: each box needs their approval card (up to 30 min); if denied, don't retry: ask. Waits until ready (minutes). It starts empty. Work on it from bash with the result's ssh_command (ssh orq-<name>; scp and rsync the same way); box_exec, box_upload and box_download also work. destroy_box when done; it is also destroyed at its time limit and when this chat closes.",
        Tier::Act,
        hints(false, Some(false), false, true),
        z::shape([
            ("kind", z::enum_(BOX_KINDS.iter().map(|kind| kind.as_str()))),
            (
                "provider",
                z::string().trim().min(1).max(40).optional().describe(
                    "A connected provider id; default: the cheapest for the kind. \"byo\": one of the owner's own paired machines (free; card unless free use).",
                ),
            ),
            ("size", z::string().trim().min(1).max(200).optional().describe("A size id; default: the cheapest.")),
            ("region", z::string().trim().min(1).max(200).optional().describe("A region id; default: the first the size is offered in.")),
            (
                "lifetime_minutes",
                z::number()
                    .int()
                    .min(TEMPORARY_BOX_MIN_LIFETIME_MINUTES)
                    .max(TEMPORARY_BOX_MAX_LIFETIME_MINUTES)
                    .optional()
                    .describe("Time limit, then it is destroyed. Default 120; at most the provider's maximum."),
            ),
            ("purpose", z::string().trim().min(1).max(TEMPORARY_BOX_PURPOSE_MAX_CHARS).describe("What you need it for, shown to the owner.")),
        ]),
    );
    let scope = async |args: CreateArgs, ctx: ScopeContext| {
        let claim = own_box_scope(&ctx, ScopeReads::None, true);
        if ctx.caller.thread().is_none() || args.provider.as_deref().is_some_and(|provider| provider != BYO_PROVIDER_ID.as_str()) {
            return Ok(claim);
        }
        let plan = plan_box(&*ctx.api, args.plan()).await?;
        let resolved = free_use_machine(&*ctx.api, &plan).await?.then(|| Tier::Act.into());
        Ok(ScopeClaim { resolved, ..claim })
    };
    define_tool(
        OrquesterTool::new(spec, scope, run_create_box)
            // A spend card for every call, but for one of the owner's Free-use machines (looked up by `scope`).
            .with_spend_family(PerCall::by(|_: &CreateArgs, scope| match scope.resolved {
                Some(ScopeResolution { spend_family: None, .. }) => None,
                _ => Some(SpendFamily::Boxes),
            }))
            .with_approval(async |args: CreateArgs, ctx| {
                let caller = thread_caller(&ctx.caller, "create_box")?;
                let plan = plan_box(&*ctx.api, args.plan()).await?;
                Ok(box_card(&plan, &args.purpose, is_unattended(caller)))
            }),
    )
}

/// No arguments.
#[derive(Deserialize)]
struct NoArgs {}

async fn run_list_boxes(_args: NoArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "list_boxes")?;
    let api = &*ctx.api;
    let (boxes, lends) = finish2(
        api.request(DaemonMethod::Get, temporary_box_routes::LIST, DaemonRequestOptions::default()),
        api.request(DaemonMethod::Get, account_lend_routes::ALL, DaemonRequestOptions::default()),
    )
    .await?;
    // No box can be rented, but a chat running in a box may still have lends to see.
    let no_rental = json::get_str(&boxes.body, &["code"]) == Some("BOXES_DISABLED");
    let boxes = if no_rental { None } else { Some(accepted(boxes)?) };
    let lends: AccountLendsResponse = json::from_value(accepted(lends)?)?;
    let mut listed = match boxes {
        Some(boxes) => json::from_value::<TemporaryBoxesResponse>(boxes)?.boxes,
        None => Vec::new(),
    };
    if listed.iter().any(|r#box| r#box.provider == BYO_PROVIDER_ID) {
        // Machines (tailnet machines spec §4.1.3): an owner's machine shows only while the daemon lists it to this chat (never a
        // Hidden one); a failed read shows none of them.
        let machines = listed_machines(api).await?.unwrap_or_default();
        listed.retain(|r#box| r#box.provider != BYO_PROVIDER_ID || machines.iter().any(|machine| json::get_str(machine, &["boxId"]) == Some(r#box.id.as_str())));
    }
    let mut result = Map::new();
    set(&mut result, "boxes", listed.iter().map(box_view).collect::<Vec<_>>());
    set(&mut result, "lent_accounts", lends.lends.iter().map(lent_view).collect::<Vec<_>>());
    Ok(result)
}

fn list_boxes() -> AnyOrquesterTool {
    let spec = box_tool(
        "list_boxes",
        "List this chat's boxes",
        "This chat's temporary boxes: id, kind, provider, state, OS/arch, $/h, cost so far, deadline, ssh_command; lent_accounts: logins it borrowed on any VM.",
        Tier::Read,
        hints(true, None, true, false),
        ZodRawShape::default(),
    );
    define_tool(OrquesterTool::new(spec, async |_: NoArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::Metadata, false)), run_list_boxes))
}

#[derive(Deserialize)]
struct ExecArgs {
    box_id: String,
    command: String,
    shell: Option<BoxShell>,
    cwd: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    timeout_seconds: Option<i64>,
    background: Option<bool>,
}

async fn run_box_exec(args: ExecArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "box_exec")?;
    let Some(exec) = ctx.api.optional().box_exec else { return Err(unwired()) };
    let request = BoxExecRequest {
        command: args.command,
        shell: args.shell,
        cwd: args.cwd.filter(|cwd| !cwd.is_empty()),
        timeout_seconds: args.timeout_seconds.unwrap_or(BOX_EXEC_DEFAULT_TIMEOUT_SECONDS),
        background: args.background == Some(true),
    };
    let mut result = Map::new();
    let done = match unwrap(exec(args.box_id, request, aborted_with(&ctx)).await?)? {
        BoxExecResult::Background(job) => {
            set(&mut result, "job_id", job.job_id);
            set(&mut result, "shell", job.shell);
            set(&mut result, "started_at", job.started_at);
            set(&mut result, "note", "Running in the background: read it with box_exec_output.");
            return Ok(result);
        }
        BoxExecResult::Foreground(done) => done,
    };
    set(&mut result, "exit_code", done.exit_code);
    set(&mut result, "signal", &done.signal);
    set(&mut result, "timed_out", done.timed_out);
    if done.connection_lost {
        set(&mut result, "connection_lost", true);
    }
    set(&mut result, "duration_ms", done.duration_ms);
    set_tail(&mut result, "stdout", &done.stdout);
    set_tail(&mut result, "stderr", &done.stderr);
    if done.timed_out {
        set(&mut result, "note", "Stopped at the timeout: run long commands with background: true.");
    } else if done.stdout.truncated || done.stderr.truncated {
        set(&mut result, "note", "Only the end of the output is shown: redirect to a file and box_download it for all of it.");
    }
    Ok(result)
}

fn box_exec() -> AnyOrquesterTool {
    let spec = box_tool(
        "box_exec",
        "Run a command in a box",
        "Run a command line in one of this chat's boxes (bash on Linux/macOS, PowerShell on Windows by default) and return exit code and output (the last 24 KB of stdout, 12 KB of stderr, with total byte counts). Long builds: background: true returns a job_id at once; read it with box_exec_output.",
        Tier::Act,
        hints(false, Some(true), false, true),
        z::shape([
            ("box_id", BOX_ID_FIELD.clone()),
            ("command", z::string().min(1).max(BOX_EXEC_COMMAND_MAX_CHARS)),
            ("shell", z::enum_(["bash", "sh", "powershell", "cmd"]).optional()),
            ("cwd", z::string().min(1).max(4096).optional().describe("A path in the box; default: its user's home.")),
            (
                "timeout_seconds",
                z::number()
                    .int()
                    .min(1)
                    .max(BOX_EXEC_MAX_TIMEOUT_SECONDS)
                    .optional()
                    .describe("Foreground only; default 600. The command is stopped then."),
            ),
            ("background", z::boolean().optional()),
        ]),
    );
    define_tool(OrquesterTool::new(spec, async |_: ExecArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::Content, true)), run_box_exec))
}

#[derive(Deserialize)]
struct ExecOutputArgs {
    box_id: String,
    job_id: String,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    wait_seconds: Option<i64>,
}

async fn run_box_exec_output(args: ExecOutputArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "box_exec_output")?;
    let Some(job_output) = ctx.api.optional().box_job_output else { return Err(unwired()) };
    let job = unwrap(job_output(args.box_id, args.job_id, args.wait_seconds.unwrap_or(0) * 1000, aborted_with(&ctx)).await?)?;
    let mut result = Map::new();
    set(&mut result, "job_id", &job.job_id);
    set(&mut result, "running", job.running);
    set(&mut result, "exit_code", job.exit_code);
    set(&mut result, "signal", &job.signal);
    set(&mut result, "started_at", &job.started_at);
    set(&mut result, "finished_at", &job.finished_at);
    set_tail(&mut result, "output", &job.output);
    set_text(&mut result, "lost", job.lost.as_deref());
    Ok(result)
}

fn box_exec_output() -> AnyOrquesterTool {
    let spec = box_tool(
        "box_exec_output",
        "Read a background job",
        "A background job's state (running, exit code) and the last 32 KB of its output (stdout and stderr together). wait_seconds waits for it to finish first.",
        Tier::Read,
        hints(true, None, true, false),
        z::shape([
            ("box_id", BOX_ID_FIELD.clone()),
            ("job_id", z::string().trim().min(1).max(100)),
            ("wait_seconds", z::number().int().min(0).max(BOX_OUTPUT_MAX_WAIT_SECONDS).optional()),
        ]),
    );
    define_tool(OrquesterTool::new(spec, async |_: ExecOutputArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::Content, false)), run_box_exec_output))
}

#[derive(Deserialize)]
struct TransferArgs {
    box_id: String,
    local_path: String,
    remote_path: String,
}

fn transfer_input() -> ZodRawShape {
    z::shape([
        ("box_id", BOX_ID_FIELD.clone()),
        ("local_path", z::string().min(1).max(4096).describe("A file or directory inside this chat's project (relative: from your cwd).")),
        ("remote_path", z::string().min(1).max(4096).describe("Its path in the box (relative: from the box user's home).")),
    ])
}

async fn run_transfer(args: TransferArgs, ctx: CallContext, tool: &'static str) -> Result<Map<String, Value>> {
    let thread = thread_caller(&ctx.caller, tool)?;
    let ops = ctx.api.optional();
    let Some(transfer) = (if tool == "box_upload" { ops.box_upload } else { ops.box_download }) else { return Err(unwired()) };
    let request = BoxTransferRequest { local_path: host_path(thread, &args.local_path)?, remote_path: args.remote_path };
    let BoxTransferResult { kind, bytes, local_path, remote_path } = unwrap(transfer(args.box_id, request, aborted_with(&ctx)).await?)?;
    let mut result = Map::new();
    set(&mut result, "kind", kind);
    set(&mut result, "bytes", bytes);
    set(&mut result, "local_path", local_path);
    set(&mut result, "remote_path", remote_path);
    Ok(result)
}

fn box_transfer(tool: &'static str, title: &str, description: &str) -> AnyOrquesterTool {
    let spec = box_tool(tool, title, description, Tier::Act, hints(false, Some(true), true, true), transfer_input());
    let scope = async |args: TransferArgs, ctx| transfer_scope(&args.local_path, &ctx, ScopeReads::Content, true);
    define_tool(OrquesterTool::new(spec, scope, move |args, ctx| run_transfer(args, ctx, tool)))
}

fn box_upload() -> AnyOrquesterTool {
    box_transfer(
        "box_upload",
        "Copy into a box",
        "Copy a file or directory from this chat's project into one of its boxes, streamed. remote_path becomes the copy (a directory's contents land in it). Send only what the task needs; for a repo, a git bundle is compact.",
    )
}

fn box_download() -> AnyOrquesterTool {
    box_transfer(
        "box_download",
        "Copy out of a box",
        "Copy a file or directory from one of this chat's boxes into its project, streamed. local_path becomes the copy: an existing file is replaced, an existing directory is refused. Never into git metadata (.git), and never a directory that carries any.",
    )
}

#[derive(Deserialize)]
struct ForwardArgs {
    box_id: String,
    #[serde(with = "rt::serde_ext::int")]
    port: i64,
}

async fn run_box_forward_port(args: ForwardArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "box_forward_port")?;
    let Some(forward_port) = ctx.api.optional().box_forward_port else { return Err(unwired()) };
    let forward = unwrap(forward_port(args.box_id, args.port, aborted_with(&ctx)).await?)?;
    let mut result = Map::new();
    set(&mut result, "url", &forward.url);
    let Some(project_box_port) = forward.project_box_port else {
        if let Some(host_port) = forward.host_port {
            set(&mut result, "host_port", host_port);
        }
        set(&mut result, "box_port", forward.box_port);
        return Ok(result);
    };
    if let Some(browser_url) = &forward.browser_url {
        set(&mut result, "browser_url", browser_url);
    }
    set(&mut result, "box_port", forward.box_port);
    set(&mut result, "project_box_port", project_box_port);
    if let Some(host_port) = forward.host_port {
        set(&mut result, "host_port", host_port);
    }
    set(
        &mut result,
        "note",
        if forward.browser_url.is_some() {
            "This project runs in its own box: use url from your shell and curl there. The Browser tab runs on the host: open browser_url in it."
        } else {
            "This project runs in its own box, and so do your shell, curl and the Browser tab: use url for all of them."
        },
    );
    Ok(result)
}

fn box_forward_port() -> AnyOrquesterTool {
    let spec = box_tool(
        "box_forward_port",
        "Forward a box port",
        "Expose a box port (a dev server) at a loopback `url` for your shell, curl and the Browser tab; if the result has `browser_url`, the Browser tab uses that. Closed with the box.",
        Tier::Act,
        ToolAnnotations { idempotent_hint: Some(true), open_world_hint: Some(false), ..MUTATING },
        z::shape([("box_id", BOX_ID_FIELD.clone()), ("port", z::number().int().min(1).max(65_535))]),
    );
    define_tool(OrquesterTool::new(spec, async |_: ForwardArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::None, true)), run_box_forward_port))
}

#[derive(Deserialize)]
struct DestroyArgs {
    box_id: String,
}

async fn run_destroy_box(args: DestroyArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "destroy_box")?;
    let res = ctx.api.request(DaemonMethod::Delete, &temporary_box_routes::box_(&args.box_id), with_reason("agent")).await?;
    Ok(box_view(&json::from_value::<BoxResponse>(accepted(res)?)?.r#box))
}

fn destroy_box() -> AnyOrquesterTool {
    let spec = box_tool(
        "destroy_box",
        "Destroy a box",
        "Destroy one of this chat's boxes and stop its billing; waits for the provider to confirm. Everything in it is lost: box_download what you need first.",
        Tier::Act,
        ToolAnnotations { open_world_hint: Some(true), ..DESTRUCTIVE },
        z::shape([("box_id", BOX_ID_FIELD.clone())]),
    );
    let scope = async |_: DestroyArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::None, true));
    // Stopping spend is never refused while planning.
    define_tool(OrquesterTool::new(spec, scope, run_destroy_box).with_plan_safe())
}

// Lending accounts: the card, its pins, and the two tools

const fn agent_words(agent: BoxLendAgent) -> &'static str {
    match agent {
        BoxLendAgent::Claude => "Claude",
        BoxLendAgent::Codex => "Codex",
    }
}

const LEND_NEXT: &str = "Pass this appdir to the eval (--appdir or ORQUESTER_APPDIR). Logins renew by themselves until lent_until. Call box_return_accounts when the run ends.";

/// A fresh schema per field: a shared one serializes as a `$ref`, which clients do not take.
fn lend_names() -> Schema {
    z::array(z::string().trim().min(1).max(200)).max(BOX_LEND_MAX_ACCOUNTS).optional()
}

/// One lent login as the agent reads it. Never a token: the routes carry none.
fn lent_view(lend: &AccountLend) -> Map<String, Value> {
    let lent = &lend.lent;
    let mut view = Map::new();
    set(&mut view, "box_id", &lend.box_id);
    set(&mut view, "agent", lent.agent);
    set(&mut view, "label", &lent.label);
    set(&mut view, "id", &lent.account_id);
    set(&mut view, "status", lent.status);
    set_text(&mut view, "status_message", lent.status_message.as_deref());
    set(&mut view, "lent_until", &lent.expires_at);
    set(&mut view, "token_expires_at", &lent.token_expires_at);
    set(&mut view, "home", &lent.home);
    view
}

/// The box a lend goes to when the agent names none: the VM this chat runs in, else its only temporary box.
async fn default_lend_box(api: &dyn DaemonApi, caller: &ThreadCaller) -> Result<String> {
    if let Some(project_box) = &caller.project_box_id {
        return Ok(project_box.clone());
    }
    let res = api.request(DaemonMethod::Get, temporary_box_routes::LIST, DaemonRequestOptions::default()).await?;
    let boxes = json::from_value::<TemporaryBoxesResponse>(accepted(res)?)?.boxes;
    // The route keeps a chat's destroyed boxes on the list.
    let gone = |state| matches!(state, BoxState::Destroying | BoxState::DestroyFailed | BoxState::Destroyed);
    let mut live: Vec<String> = boxes.into_iter().filter(|r#box| !gone(r#box.state)).map(|r#box| r#box.id).collect();
    match live.len() {
        1 => Ok(live.remove(0)),
        0 => Err(ToolError::new("LEND_NO_BOX", "This chat has no VM: rent one with create_box first.").into()),
        _ => Err(ToolError::new("LEND_NO_BOX", format!("This chat has several VMs: pass box_id ({}).", live.join(", "))).into()),
    }
}

/// The card (spec §9): what is lent, to what, until when, and what approving exposes.
fn lend_card(box_id: &str, plan: &LendAccountsPreviewResponse, purpose: &str, caller: &ThreadCaller, now: i64) -> Result<ApprovalPreview> {
    let own_vm = caller.project_box_id.as_deref() == Some(box_id);
    let mut accounts = Vec::new();
    for account in &plan.accounts {
        let mut parts = vec![agent_words(account.agent).to_owned()];
        parts.push(match &account.token_expires_at {
            Some(until) => format!("current token valid until {}", time_label(until, now)?),
            None => "current token's expiry unknown".to_owned(),
        });
        if account.already_lent {
            parts.push("already lent: approving replaces its end time".to_owned());
        }
        accounts.push(row(&account.label, parts.join(" · ")));
    }
    // Counted from approval, however long the card waited; a temporary box's own limit still ends it.
    let limit = if own_vm { "" } else { ", at most until the VM's own time limit" };
    let mut sections = vec![
        purpose_section(purpose),
        ApprovalPreviewSection::Fields {
            title: Some("The VM".to_owned()),
            rows: vec![row("VM", &plan.box_label), row("Time limit", format!("{} from approval{limit}", duration_label(plan.minutes)))],
        },
        ApprovalPreviewSection::Fields { title: Some("Accounts".to_owned()), rows: accounts },
    ];
    if is_unattended(caller) {
        sections.push(caution(UNATTENDED_WARNING));
    }
    sections.push(caution(
        "Anything running on this VM can read these logins and use their quota until each token expires, even after the lend ends. Their refresh tokens stay on this server, so nothing on the VM can renew them or change your login.",
    ));
    let codex: Vec<_> = plan.accounts.iter().filter(|account| account.agent == BoxLendAgent::Codex).collect();
    if !codex.is_empty() {
        let mut known = Vec::new();
        for account in codex {
            if let Some(until) = &account.token_expires_at {
                known.push(format!("{} until {}", account.label, time_label(until, now)?));
            }
        }
        let known = if known.is_empty() { String::new() } else { format!(" Current tokens: {}.", known.join(", ")) };
        sections.push(caution(format!("Codex tokens last about 10 days.{known}")));
    }
    let count = plan.accounts.len();
    Ok(ApprovalPreview {
        title: format!("Lend {count} account{} to a VM", if count == 1 { "" } else { "s" }),
        scope_label: "Uses your subscription quota".to_owned(),
        sections,
        pins: Some(lend_pins(box_id, plan)),
        ungrantable: Some(true),
        ..Default::default()
    })
}

/// The approved lend, frozen with the card ([`ApprovalPreview::pins`]): what `run` posts.
fn lend_pins(box_id: &str, plan: &LendAccountsPreviewResponse) -> IndexMap<String, String> {
    let picks: Vec<LendAccountPick> =
        plan.accounts.iter().map(|account| LendAccountPick { agent: account.agent, account_id: account.account_id.clone() }).collect();
    IndexMap::from([
        ("boxId".to_owned(), box_id.to_owned()),
        ("accounts".to_owned(), json::stringify(&picks)),
        ("minutes".to_owned(), plan.minutes.to_string()),
    ])
}

/// The approved lend, read back from its pins.
struct PinnedLend {
    box_id: String,
    accounts: Vec<LendAccountPick>,
    minutes: i64,
}

/// The pins read back; `None` unless they are whole (fail closed).
fn read_lend_pins(pins: Option<&IndexMap<String, String>>) -> Option<PinnedLend> {
    let pin = |name: &str| json::non_empty(pins?.get(name).map(String::as_str));
    let (box_id, accounts, minutes) = (pin("boxId")?, pin("accounts")?, pin("minutes")?);
    let minutes = num::number(minutes);
    if !num::is_integer(minutes) || minutes <= 0.0 {
        return None;
    }
    let Value::Array(accounts) = json::parse(accounts).ok()? else { return None };
    if accounts.is_empty() {
        return None;
    }
    let accounts = accounts.iter().map(|account| {
        let account_id = json::non_empty(json::get_str(account, &["accountId"]))?;
        Some(LendAccountPick { agent: BoxLendAgent::from_value(account.get("agent")?)?, account_id: account_id.to_owned() })
    });
    Some(PinnedLend { box_id: box_id.to_owned(), accounts: accounts.collect::<Option<_>>()?, minutes: minutes as i64 })
}

#[derive(Deserialize)]
struct LendArgs {
    claude: Option<Vec<String>>,
    codex: Option<Vec<String>>,
    purpose: String,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    minutes: Option<i64>,
    box_id: Option<String>,
}

async fn approve_lend(args: LendArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let caller = thread_caller(&ctx.caller, "box_lend_accounts")?;
    let named = args.claude.as_ref().map_or(0, Vec::len) + args.codex.as_ref().map_or(0, Vec::len);
    if named == 0 {
        return Err(invalid("Name at least one account in claude or codex (labels from list_agents).".to_owned()));
    }
    if named > BOX_LEND_MAX_ACCOUNTS {
        return Err(invalid(format!("At most {BOX_LEND_MAX_ACCOUNTS} accounts in one call.")));
    }
    let box_id = match args.box_id {
        Some(box_id) => box_id,
        None => default_lend_box(&*ctx.api, caller).await?,
    };
    let body = LendAccountsPreviewRequest {
        claude: args.claude.filter(|names| !names.is_empty()),
        codex: args.codex.filter(|names| !names.is_empty()),
        minutes: args.minutes,
    };
    let res = ctx.api.request(DaemonMethod::Post, &account_lend_routes::preview(&box_id), with_body(&body)).await?;
    lend_card(&box_id, &json::from_value(accepted(res)?)?, &args.purpose, caller, ctx.now())
}

async fn run_box_lend_accounts(args: LendArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    thread_caller(&ctx.caller, "box_lend_accounts")?;
    // Fail closed: logins are lent only as a card showed them.
    let Some(pinned) = read_lend_pins(ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref())) else {
        return Err(ToolError::new("PERMISSION_DENIED", "box_lend_accounts needs the owner's approval on its card.").into());
    };
    let body = LendAccountsRequest { accounts: pinned.accounts, minutes: pinned.minutes, purpose_note: args.purpose };
    let res = ctx.api.request(DaemonMethod::Post, &account_lend_routes::box_(&pinned.box_id), with_body(&body)).await?;
    let lent: LendAccountsResponse = json::from_value(accepted(res)?)?;
    let account = |lend: &BoxLentAccount| {
        let mut view = Map::new();
        set(&mut view, "agent", lend.agent);
        set(&mut view, "label", &lend.label);
        set(&mut view, "id", &lend.account_id);
        set(&mut view, "home", &lend.home);
        set(&mut view, "lent_until", &lend.expires_at);
        set(&mut view, "token_expires_at", &lend.token_expires_at);
        view
    };
    let mut result = Map::new();
    set(&mut result, "box_id", &lent.box_id);
    set(&mut result, "appdir", &lent.appdir);
    set(&mut result, "accounts", lent.lent.iter().map(account).collect::<Vec<_>>());
    set(&mut result, "next", LEND_NEXT);
    Ok(result)
}

fn box_lend_accounts() -> AnyOrquesterTool {
    let spec = box_tool(
        "box_lend_accounts",
        "Lend accounts to a VM",
        "Put logins without refresh tokens of named managed accounts on this chat's VM, so a paid eval or CLI there can use them. Needs the owner's approval on a card (up to 30 min); if denied, don't retry: ask. Never copy logins yourself. Names from `list_agents`, quota from `get_usage`.",
        Tier::Act,
        hints(false, Some(false), false, true),
        z::shape([
            ("claude", lend_names().describe("Account labels, label parts before @, or id prefixes.")),
            ("codex", lend_names().describe("Same.")),
            ("purpose", z::string().trim().min(1).max(TEMPORARY_BOX_PURPOSE_MAX_CHARS).describe("What you need them for, shown to the owner.")),
            (
                "minutes",
                z::number()
                    .int()
                    .min(BOX_LEND_MIN_MINUTES)
                    .max(BOX_LEND_MAX_MINUTES)
                    .optional()
                    .describe("Default 240. Clamped to a temporary box's time limit."),
            ),
            ("box_id", BOX_ID_FIELD.optional().describe("Default: this chat's VM, or its only temporary box.")),
        ]),
    );
    let scope = async |_: LendArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::None, true));
    define_tool(OrquesterTool::new(spec, scope, run_box_lend_accounts).with_spend_family(Some(SpendFamily::Accounts)).with_approval(approve_lend))
}

/// Whether `name` names this lend's account, as `box_lend_accounts` takes names: a label, its part before `@`, or an id prefix.
fn names_lend(lend: &BoxLentAccount, name: &str) -> bool {
    let (query, label) = (name.to_lowercase(), lend.label.to_lowercase());
    lend.account_id.to_lowercase().starts_with(&query) || label == query || label.split('@').next() == Some(query.as_str())
}

#[derive(Deserialize)]
struct ReturnArgs {
    box_id: Option<String>,
    claude: Option<Vec<String>>,
    codex: Option<Vec<String>>,
}

async fn run_box_return_accounts(args: ReturnArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let thread = thread_caller(&ctx.caller, "box_return_accounts")?;
    let res = ctx.api.request(DaemonMethod::Get, account_lend_routes::ALL, DaemonRequestOptions::default()).await?;
    // This chat's own lends: another chat's on the same VM stay.
    let mine = json::from_value::<AccountLendsResponse>(accepted(res)?)?.lends;
    let box_ids: IndexSet<&str> = mine.iter().map(|lend| lend.box_id.as_str()).collect();
    let own_vm = thread.project_box_id.as_deref().filter(|own| box_ids.contains(own));
    let only = box_ids.first().copied().filter(|_| box_ids.len() == 1);
    let box_id = args.box_id.as_deref().or(own_vm).or(only);
    if box_id.is_none() && box_ids.len() > 1 {
        return Err(ToolError::new("LEND_NO_BOX", format!("This chat borrowed on several VMs: pass box_id ({}).", joined(&box_ids))).into());
    }
    let on_box: Vec<&AccountLend> = mine.iter().filter(|lend| Some(lend.box_id.as_str()) == box_id).collect();
    let named: Vec<(BoxLendAgent, &String)> = [(BoxLendAgent::Claude, &args.claude), (BoxLendAgent::Codex, &args.codex)]
        .into_iter()
        .flat_map(|(agent, names)| names.iter().flatten().map(move |name| (agent, name)))
        .collect();
    let is_named = |lend: &AccountLend, (agent, name): &(BoxLendAgent, &String)| lend.lent.agent == *agent && names_lend(&lend.lent, name);
    let targets: Vec<&AccountLend> = on_box.iter().copied().filter(|lend| named.is_empty() || named.iter().any(|name| is_named(lend, name))).collect();
    for lend in &targets {
        let ended = ctx.api.request(DaemonMethod::Delete, &account_lend_routes::lend(&lend.box_id, &lend.lent.id), DaemonRequestOptions::default()).await?;
        accepted(ended)?;
    }
    let not_lent: Vec<&String> = named.iter().filter(|name| !on_box.iter().any(|lend| is_named(lend, name))).map(|(_, name)| *name).collect();
    let returned = |lend: &&AccountLend| {
        let mut view = Map::new();
        set(&mut view, "agent", lend.lent.agent);
        set(&mut view, "label", &lend.lent.label);
        set(&mut view, "id", &lend.lent.account_id);
        view
    };
    let mut result = Map::new();
    if let Some(box_id) = box_id {
        set(&mut result, "box_id", box_id);
    }
    set(&mut result, "returned", targets.iter().map(returned).collect::<Vec<_>>());
    if !not_lent.is_empty() {
        set(&mut result, "not_lent", not_lent);
    }
    Ok(result)
}

fn box_return_accounts() -> AnyOrquesterTool {
    let spec = box_tool(
        "box_return_accounts",
        "Return lent accounts",
        "End logins box_lend_accounts put on a VM, when the run ends. Without claude or codex: all this chat borrowed on that VM. No card; always safe.",
        Tier::Act,
        ToolAnnotations { idempotent_hint: Some(true), open_world_hint: Some(false), ..MUTATING },
        z::shape([
            ("box_id", BOX_ID_FIELD.optional().describe("Default: the VM this chat borrowed on.")),
            ("claude", lend_names()),
            ("codex", lend_names()),
        ]),
    );
    let scope = async |_: ReturnArgs, ctx| Ok(own_box_scope(&ctx, ScopeReads::None, true));
    // Ending a lend stops quota use: never refused while planning.
    define_tool(OrquesterTool::new(spec, scope, run_box_return_accounts).with_plan_safe())
}

// A chat that would give a box an account it does not use yet

/// The account a card approved for a chat on a box (`ApprovalPreview::pins`): what `run` launches.
pub const BOX_ACCOUNT_PIN: &str = "boxAccountId";

/// What the card for [`exposed_box`] names.
#[derive(Clone)]
pub struct BoxAccountExposure {
    pub r#box: DaemonChatBox,
    pub account_id: String,
    pub label: String,
    /// The account's agent family, for the Codex caution.
    pub agent: String,
}

/// A chat using an account makes `token.get` answer for it on that box, so a process there could get and renew its token. The box this
/// chat would newly open to `account_id`, or `None`: on the host, the box already uses it, or no account or the System login (a box
/// chat refuses it, spec §7).
pub fn exposed_box(api: &dyn DaemonApi, target: &DaemonChatBoxTarget, account_id: Option<&str>) -> Option<DaemonChatBox> {
    let account_id = json::non_empty(account_id).filter(|id| *id != SYSTEM_ACCOUNT_ID)?;
    api.optional().boxes_of_chat?(target).into_iter().find(|r#box| !(r#box.uses_account)(account_id))
}

/// A call that needs the card, as `scope` claims it (`ScopeClaim::resolved`, read by the tool's `spend_family`).
pub const ACCOUNT_SPEND: ScopeResolution = ScopeResolution { tier: Tier::Act, admin_family: None, spend_family: Some(SpendFamily::Accounts) };

/// The tool's own card, led by what approving really gives the VM.
pub fn box_account_card(base: ApprovalPreview, exposure: &BoxAccountExposure, caller: &ThreadCaller) -> ApprovalPreview {
    let label = &exposure.label;
    let mut sections = vec![ApprovalPreviewSection::Fields {
        title: Some("The login".to_owned()),
        rows: vec![row("Account", label), row("VM", &exposure.r#box.label)],
    }];
    sections.extend(base.sections);
    if is_unattended(caller) {
        sections.push(caution(UNATTENDED_WARNING));
    }
    sections.push(caution(format!(
        "No chat on this VM uses {label} yet. While one does, anything running on the VM can read this login, ask this server for its token and for a renewal, and use its quota; a copied token works until it expires. Its refresh token stays on this server."
    )));
    if exposure.agent == "codex" {
        sections.push(caution("Codex tokens last about 10 days."));
    }
    let mut pins = base.pins.unwrap_or_default();
    pins.insert(BOX_ACCOUNT_PIN.to_owned(), exposure.account_id.clone());
    ApprovalPreview {
        title: format!("Run a chat on a VM as {label}"),
        scope_label: "Uses your subscription quota".to_owned(),
        sections,
        pins: Some(pins),
        ungrantable: Some(true),
        ..base
    }
}

/// The last check before a launch or switch: an account new to the box runs only as a card approved it (fail closed). Reads `ctx`'s
/// `api` and `approval`; `tool` names the caller in the refusal. As in TS, no pin and no `account_id` are equal: nothing to check.
pub fn require_box_account_card(ctx: &CallContext, target: &DaemonChatBoxTarget, account_id: Option<&str>, tool: &str) -> Result<()> {
    let pinned = ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref()?.get(BOX_ACCOUNT_PIN));
    if pinned.map(String::as_str) == account_id || exposed_box(&*ctx.api, target, account_id).is_none() {
        return Ok(());
    }
    Err(ToolError::new("PERMISSION_DENIED", format!("{tool}: this account is new to the VM and needs the owner's approval. Call it again to ask.")).into())
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        create_box(),
        list_boxes(),
        box_exec(),
        box_exec_output(),
        box_upload(),
        box_download(),
        box_forward_port(),
        destroy_box(),
        box_lend_accounts(),
        box_return_accounts(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn boxes_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "boxes_test.rs"]
mod boxes_test;
