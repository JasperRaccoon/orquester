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
use orq_api_5::api_pkg::{BoxKind, BoxProviderInfo, BoxSizeOffer, SpendFamily};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonChatBox, DaemonChatBoxTarget};
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ApprovalPreview, CallContext, ScopeResolution, ThreadCaller, Tier};
use rt::Result;
use std::rc::Rc;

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
    todo!()
}

const UNATTENDED_WARNING: &str = "This chat runs unattended (an automated workflow, or a turn another agent started). It waits for your answer here; unanswered, it is denied after 30 minutes.";

/// The card for one of the owner's own machines: nothing is billed, but the agent gets a shell on their machine, so it says whose
/// machine, as which user, and until when.
pub fn byo_machine_card(plan: &BoxPlan, purpose: &str, unattended: bool) -> ApprovalPreview {
    todo!()
}

/// The card (spec §13.2): what is rented, what it costs per hour and at worst.
pub fn box_card(plan: &BoxPlan, purpose: &str, unattended: bool) -> ApprovalPreview {
    todo!()
}

fn create_box() -> AnyOrquesterTool {
    todo!()
}

fn list_boxes() -> AnyOrquesterTool {
    todo!()
}

fn box_exec() -> AnyOrquesterTool {
    todo!()
}

fn box_exec_output() -> AnyOrquesterTool {
    todo!()
}

fn box_upload() -> AnyOrquesterTool {
    todo!()
}

fn box_download() -> AnyOrquesterTool {
    todo!()
}

fn box_forward_port() -> AnyOrquesterTool {
    todo!()
}

fn destroy_box() -> AnyOrquesterTool {
    todo!()
}

fn box_lend_accounts() -> AnyOrquesterTool {
    todo!()
}

fn box_return_accounts() -> AnyOrquesterTool {
    todo!()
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
    todo!()
}

/// A call that needs the card, as `scope` claims it (`ScopeClaim::resolved`, read by the tool's `spend_family`).
pub const ACCOUNT_SPEND: ScopeResolution = ScopeResolution { tier: Tier::Act, admin_family: None, spend_family: Some(SpendFamily::Accounts) };

/// The tool's own card, led by what approving really gives the VM.
pub fn box_account_card(base: ApprovalPreview, exposure: &BoxAccountExposure, caller: &ThreadCaller) -> ApprovalPreview {
    todo!()
}

/// The last check before a launch or switch: an account new to the box runs only as a card approved it (fail closed). Reads `ctx`'s
/// `api` and `approval`; `tool` names the caller in the refusal. As in TS, no pin and no `account_id` are equal: nothing to check.
pub fn require_box_account_card(ctx: &CallContext, target: &DaemonChatBoxTarget, account_id: Option<&str>, tool: &str) -> Result<()> {
    todo!()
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
