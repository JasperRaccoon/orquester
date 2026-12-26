//! Port of packages/api/src/agent-chat/tool-approvals.ts
//!
//! Orquester approval cards (unified MCP design 2026-10-15 §7).
//!
//! A chat agent's Admin tool call, or a call that crosses a project boundary its permission mode does not cover, each raise a
//! CARD in the chat's banner dock: provider-agnostic, composed by the daemon from the call's structured arguments, with a
//! complete preview of what will run. The daemon holds pending cards in memory only (`agent-chat/tool-approvals`); they are
//! answered ONLY on their own route (`agentChatRoutes.toolApproval`), never through `respond_to_request` or a provider request
//! route.
//!
//! Secrets a card asks for (MCP `{ask: true}` values, workflow secrets) go from the answer body to the waiting call and nowhere
//! else: never into a summary, an event, a preview, a log or a tool row ([`strip_tool_approval_secrets`]).
//!
//! Every string an agent wrote is rendered as plain text: titles and labels go through [`sanitize_approval_label`] (one line,
//! bidi/control/zero-width characters stripped), prose through [`sanitize_approval_prose`], and code/diff text through
//! [`escape_approval_code_text`] (those characters shown as visible escapes). Daemon and UI share these.

use super::secret_requests::{SECRET_REDACTED_TEXT, SECRET_VALUE_MAX_CHARS};
use indexmap::{IndexMap, IndexSet};
use orq_api_1::api_pkg::agent_chat::session_tools::{session_tool_name_of_data, session_tool_references};
use rt::{Regex, json, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cmp::Reverse;

// --- Vocabulary ---

rt::string_enum! {
    /// What raised the card: an Admin call or a project boundary.
    pub enum ApprovalKind {
        Admin = "admin",
        Boundary = "boundary",
        /// LEGACY: older builds' `request_toolset` raised it, and their cards and tool-row references still read; no current
        /// build raises one.
        Toolset = "toolset",
        /// A call that spends the owner's money: a card in EVERY permission mode, workflow-owned and agent-to-agent chats
        /// included, never grantable.
        Spend = "spend",
    }
}
/// Every [`ApprovalKind`].
pub const APPROVAL_KINDS: &[ApprovalKind] = ApprovalKind::ALL;

rt::string_enum! {
    /// The Admin families (spec §3.2, §6): what an Admin call changes. Grants are per family (§7.6).
    pub enum AdminFamily {
        Workflows = "workflows",
        WorkflowSecrets = "workflow-secrets",
        AgentProfile = "agent-profile",
        Desktops = "desktops",
        SavedPrompts = "saved-prompts",
        SecretFiles = "secret-files",
        Secrets = "secrets",
    }
}
/// Every [`AdminFamily`].
pub const ADMIN_FAMILIES: &[AdminFamily] = AdminFamily::ALL;

rt::string_enum! {
    /// Boundary families (spec §5.2).
    pub enum BoundaryFamily {
        /// An Act in another project the caller's mode does not cover.
        CrossProject = "cross-project",
        /// A content read of another project of the same workspace below `auto`.
        CrossProjectRead = "cross-project-read",
        /// A read in another workspace below `full-access`.
        CrossWorkspaceRead = "cross-workspace-read",
    }
}
/// Every [`BoundaryFamily`].
pub const BOUNDARY_FAMILIES: &[BoundaryFamily] = BoundaryFamily::ALL;

rt::string_enum! {
    /// The `spend` kind's families (Ephemeral AI VMs spec §13.2).
    pub enum SpendFamily {
        /// Renting a temporary box (`create_box`).
        Boxes = "boxes",
        /// Renting a device host for a device an agent opens (`open_device`, devices spec §6.3).
        Devices = "devices",
        /// Lending account logins to a box, which spends subscription quota (`box_lend_accounts`).
        Accounts = "accounts",
        /// An agent waking one of the owner's Ask-first machines (`wake_machine`, tailnet machines spec §4.8).
        Machines = "machines",
    }
}
/// Every [`SpendFamily`].
pub const SPEND_FAMILIES: &[SpendFamily] = SpendFamily::ALL;

rt::string_enum! {
    /// Every card family. An [`AdminFamily`], [`BoundaryFamily`] or [`SpendFamily`] converts into it.
    pub enum ApprovalFamily {
        Workflows = "workflows",
        WorkflowSecrets = "workflow-secrets",
        AgentProfile = "agent-profile",
        Desktops = "desktops",
        SavedPrompts = "saved-prompts",
        SecretFiles = "secret-files",
        Secrets = "secrets",
        CrossProject = "cross-project",
        CrossProjectRead = "cross-project-read",
        CrossWorkspaceRead = "cross-workspace-read",
        /// Legacy, see [`ApprovalKind::Toolset`].
        Toolset = "toolset",
        Boxes = "boxes",
        Devices = "devices",
        Accounts = "accounts",
        Machines = "machines",
    }
}
/// Every [`ApprovalFamily`].
pub const APPROVAL_FAMILIES: &[ApprovalFamily] = ApprovalFamily::ALL;

impl From<AdminFamily> for ApprovalFamily {
    fn from(family: AdminFamily) -> Self {
        match family {
            AdminFamily::Workflows => Self::Workflows,
            AdminFamily::WorkflowSecrets => Self::WorkflowSecrets,
            AdminFamily::AgentProfile => Self::AgentProfile,
            AdminFamily::Desktops => Self::Desktops,
            AdminFamily::SavedPrompts => Self::SavedPrompts,
            AdminFamily::SecretFiles => Self::SecretFiles,
            AdminFamily::Secrets => Self::Secrets,
        }
    }
}

impl From<BoundaryFamily> for ApprovalFamily {
    fn from(family: BoundaryFamily) -> Self {
        match family {
            BoundaryFamily::CrossProject => Self::CrossProject,
            BoundaryFamily::CrossProjectRead => Self::CrossProjectRead,
            BoundaryFamily::CrossWorkspaceRead => Self::CrossWorkspaceRead,
        }
    }
}

impl From<SpendFamily> for ApprovalFamily {
    fn from(family: SpendFamily) -> Self {
        match family {
            SpendFamily::Boxes => Self::Boxes,
            SpendFamily::Devices => Self::Devices,
            SpendFamily::Accounts => Self::Accounts,
            SpendFamily::Machines => Self::Machines,
        }
    }
}

/// Whether `value` spells a card family; [`ApprovalFamily::from_name`] is the narrowing. TS takes `unknown`, false for a
/// non-string.
pub fn is_approval_family(value: &str) -> bool {
    ApprovalFamily::from_name(value).is_some()
}

rt::string_enum! {
    /// A grant's reach (§7.6): this chat, or every chat of the caller's project.
    pub enum ToolApprovalGrantScope { Chat = "chat", Project = "project" }
}

// --- Limits and timing ---

/// How long every card kind waits for the user (D-17); then the call ends `APPROVAL_TIMEOUT`.
pub const ADMIN_APPROVAL_TIMEOUT_MS: i64 = 30 * 60 * 1000;
/// The preview a summary (list answer, bus event) carries, at most: UTF-8 bytes of its sections' JSON.
pub const TOOL_APPROVAL_SUMMARY_MAX_BYTES: usize = 64 * 1024;
/// The whole preview, at most; a bigger one is refused before any card (`PREVIEW_TOO_LARGE`).
pub const TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES: usize = 1024 * 1024;
/// The agent's `reason` on an Admin call (UTF-16 units, as every `…_CHARS` here).
pub const TOOL_APPROVAL_REASON_MAX_CHARS: usize = 300;
/// The user's deny reason, returned to the agent as the user's words.
pub const TOOL_APPROVAL_DENY_REASON_MAX_CHARS: usize = 500;
/// A title or label after sanitising.
pub const TOOL_APPROVAL_LABEL_MAX_CHARS: usize = 300;
/// Keyboard approval (⌘/Ctrl+Enter) is ignored this long after a card appears or changes (§7.1).
pub const TOOL_APPROVAL_KEYBOARD_GUARD_MS: i64 = 1_500;
/// A card secret value, at most (as `request_secret`'s).
pub const TOOL_APPROVAL_SECRET_MAX_CHARS: usize = SECRET_VALUE_MAX_CHARS;
/// At most this many cards wait in one chat at once; one more is refused before any card with the tool error
/// [`TOOL_APPROVAL_LIMIT`] (other chats are not affected; an answered card frees a slot).
pub const MAX_PENDING_TOOL_APPROVALS_PER_THREAD: usize = 5;
/// The tool error code of a card refused by [`MAX_PENDING_TOOL_APPROVALS_PER_THREAD`]: wait for answers, batch changes.
pub const TOOL_APPROVAL_LIMIT: &str = "APPROVAL_LIMIT";

// --- The card (§7.3) ---

rt::string_enum! {
    /// [`ApprovalPreviewSection::File`]: why a file is flagged.
    pub enum ApprovalPreviewFileFlag { Binary = "binary", Executable = "executable" }
}

rt::string_enum! {
    /// [`ApprovalPreviewSection::Warning`]: `Danger` is red (e.g. a server pointing at this daemon's `/mcp`).
    pub enum ApprovalPreviewWarningLevel { Caution = "caution", Danger = "danger" }
}

/// One section of a preview. `partial`: this copy is cut; the full preview has the rest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum ApprovalPreviewSection {
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<bool>,
    },
    Code {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
        /// After `sha256`, unlike in the TS type: a cut is where the daemon sets it, on a section that has its `sha256` already.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<bool>,
    },
    Diff {
        title: String,
        unified_diff: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<bool>,
    },
    Fields {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        rows: Vec<ApprovalPreviewFieldRow>,
    },
    Changes {
        title: String,
        items: Vec<ApprovalPreviewChange>,
    },
    /// A file shown by identity only: binary, executable, or listed beside its text.
    File {
        path: String,
        /// Bytes.
        #[serde(with = "rt::serde_ext::int")]
        size: i64,
        sha256: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flag: Option<ApprovalPreviewFileFlag>,
    },
    /// A flag the user must see.
    Warning { level: ApprovalPreviewWarningLevel, text: String },
}

rt::string_enum! {
    /// `ApprovalPreviewSection["kind"]`.
    pub enum ApprovalPreviewSectionKind {
        Text = "text",
        Code = "code",
        Diff = "diff",
        Fields = "fields",
        Changes = "changes",
        File = "file",
        Warning = "warning",
    }
}

impl ApprovalPreviewSection {
    /// The section's `kind`.
    pub const fn kind(&self) -> ApprovalPreviewSectionKind {
        match self {
            Self::Text { .. } => ApprovalPreviewSectionKind::Text,
            Self::Code { .. } => ApprovalPreviewSectionKind::Code,
            Self::Diff { .. } => ApprovalPreviewSectionKind::Diff,
            Self::Fields { .. } => ApprovalPreviewSectionKind::Fields,
            Self::Changes { .. } => ApprovalPreviewSectionKind::Changes,
            Self::File { .. } => ApprovalPreviewSectionKind::File,
            Self::Warning { .. } => ApprovalPreviewSectionKind::Warning,
        }
    }
}

rt::string_enum! {
    /// [`ApprovalPreviewFieldRow::state`].
    pub enum ApprovalPreviewFieldState {
        /// A value is configured.
        Set = "set",
        /// Typed in this card.
        Asked = "asked",
        /// A plain value that looks secret.
        Flagged = "flagged",
    }
}

/// A `fields` row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalPreviewFieldRow {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ApprovalPreviewFieldState>,
}

rt::string_enum! {
    /// [`ApprovalPreviewChange::change`].
    pub enum ApprovalPreviewChangeKind { Added = "added", Removed = "removed", Changed = "changed" }
}

/// A `changes` item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalPreviewChange {
    pub label: String,
    pub change: ApprovalPreviewChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A project the card's call reaches, with the workspace git identity a session there would use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalScopeProject {
    pub path: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_account_label: Option<String>,
}

/// The scope badge ("Global — every Claude Code chat", "Project jaspersito/orquester-3") and the projects reached.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalScope {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<ToolApprovalScopeProject>>,
}

/// A masked input the user fills before approving.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalSecretField {
    pub key: String,
    pub label: String,
}

/// [`ToolApprovalSummary::remember_option`]: the button's words and what it keeps, said before it is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalRememberOption {
    pub label: String,
    pub hint: String,
}

/// A pending card as every client sees it: never a secret value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalSummary {
    pub approval_id: String,
    /// The chat (= session id) whose call waits.
    pub thread_id: String,
    /// The tool's bare name.
    pub tool: String,
    pub kind: ApprovalKind,
    pub family: ApprovalFamily,
    /// Composed by the daemon ("Claude wants to add the skill `release-notes` to Claude Code"); one line.
    pub title: String,
    pub scope: ToolApprovalScope,
    /// The agent's reason, plain text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub sections: Vec<ApprovalPreviewSection>,
    /// True when `sections` are cut to fit [`TOOL_APPROVAL_SUMMARY_MAX_BYTES`]: the whole preview is fetched from
    /// `GET agentChatRoutes.toolApproval(sessionId, approvalId)`.
    pub full_preview: bool,
    /// Masked inputs the user fills before approving (`{ask: true}` values, workflow secrets).
    pub secret_fields: Vec<ToolApprovalSecretField>,
    /// Grant choices for the Approve menu; empty unless the caller is `full-access` and the family allows one (§7.6).
    pub grant_options: Vec<ToolApprovalGrantScope>,
    /// A second way to approve that also remembers this exact call for later ones (the secrets family: "Always allow" adds the
    /// command to each secret's allowed commands). Answered with `remember: true`; absent when the card offers none. Never a
    /// grant: what it remembers is the tool's own record, which the owner sees and removes where the tool keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember_option: Option<ToolApprovalRememberOption>,
    pub requested_at: String,
    pub expires_at: String,
}

rt::string_enum! {
    /// How a card ended.
    pub enum ToolApprovalOutcome {
        Approved = "approved",
        Denied = "denied",
        TimedOut = "timed_out",
        Cancelled = "cancelled",
        /// Approved, but the call's result never left the daemon.
        NotDelivered = "not_delivered",
    }
}
/// Every [`ToolApprovalOutcome`].
pub const TOOL_APPROVAL_OUTCOMES: &[ToolApprovalOutcome] = ToolApprovalOutcome::ALL;

rt::string_enum! {
    /// [`ToolApprovalAnswer::decision`].
    pub enum ToolApprovalDecision { Approve = "approve", Deny = "deny" }
}

/// `POST agentChatRoutes.toolApproval(sessionId, approvalId)`: the only way to answer a card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalAnswer {
    pub decision: ToolApprovalDecision,
    /// Approve and also grant (must be one of the card's `grant_options`; 400 otherwise).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<ToolApprovalGrantScope>,
    /// Approve and remember (the card must offer a `remember_option`; never with `grant`). Written only when true.
    #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
    pub remember: bool,
    /// Deny: the user's words to the agent (≤ [`TOOL_APPROVAL_DENY_REASON_MAX_CHARS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Approve: one value per `secret_fields` key. Never stored, logged, broadcast or returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<IndexMap<String, String>>,
}

impl ToolApprovalAnswer {
    /// `{ decision }` alone.
    pub const fn new(decision: ToolApprovalDecision) -> Self {
        ToolApprovalAnswer { decision, grant: None, remember: false, reason: None, secrets: None }
    }
}

rt::string_enum! {
    /// [`ToolApprovalAnswerResponse::outcome`].
    pub enum ToolApprovalAnswerOutcome { Approved = "approved", Denied = "denied" }
}

/// The answer's response: the outcome only, never a secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalAnswerResponse {
    /// Always `true`.
    pub ok: bool,
    pub outcome: ToolApprovalAnswerOutcome,
    /// The grant the answer created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
}

/// `GET agentChatRoutes.toolApprovals(sessionId)`: the chat's pending cards, oldest first.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalListResponse {
    pub approvals: Vec<ToolApprovalSummary>,
}

/// `GET agentChatRoutes.toolApproval(sessionId, approvalId)`: one pending card with its WHOLE preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalDetailResponse {
    pub approval: ToolApprovalSummary,
}

rt::string_enum! {
    /// The card routes' refusals (agent-chat error envelope).
    pub enum ToolApprovalErrorCode {
        ThreadNotFound = "THREAD_NOT_FOUND",
        /// 404: no such card (answered, expired, or dropped by a daemon restart).
        ApprovalNotFound = "APPROVAL_NOT_FOUND",
        /// 409: the card is no longer pending: answered by another client, or the agent stopped waiting.
        ApprovalNotPending = "APPROVAL_NOT_PENDING",
        /// 400: a malformed answer, a grant outside `grant_options`, a missing or unknown secret field.
        InvalidArgument = "INVALID_ARGUMENT",
        /// 403: the answer came from an agent or external principal; only a person answers a card.
        PermissionDenied = "PERMISSION_DENIED",
        /// 503: the approval needs a write (a grant) the read-only agent-tools store refuses; the card stays pending (approve
        /// without a grant, or deny).
        AgentToolsUnavailable = "AGENT_TOOLS_UNAVAILABLE",
    }
}

/// [`ToolApprovalErrorEnvelope::error`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalErrorBody {
    pub code: ToolApprovalErrorCode,
    pub message: String,
}

/// A card route's refusal body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalErrorEnvelope {
    pub error: ToolApprovalErrorBody,
}

/// The bus event a card opening or closing publishes on the `sessions` channel.
pub const TOOL_APPROVAL_EVENT_TYPE: &str = "agentChat.toolApproval";

/// [`AgentChatToolApprovalEventPayload::closed`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalClosed {
    pub approval_id: String,
    pub outcome: ToolApprovalOutcome,
}

/// The payload of [`TOOL_APPROVAL_EVENT_TYPE`]: exactly one of `opened` / `closed`. Never a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChatToolApprovalEventPayload {
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<ToolApprovalSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<ToolApprovalClosed>,
}

// --- The tool row's reference (`toolApproval`) ---

/// The result field the reference travels in; listed in `SESSION_TOOL_REFERENCE_KEYS`.
pub const TOOL_APPROVAL_REFERENCE_KEY: &str = "toolApproval";

rt::string_enum! {
    /// [`ToolApprovalReference::outcome`]: a card's outcome (which converts into it), or `granted`.
    pub enum ToolApprovalReferenceOutcome {
        Approved = "approved",
        Denied = "denied",
        TimedOut = "timed_out",
        Cancelled = "cancelled",
        NotDelivered = "not_delivered",
        /// An existing grant allowed the call without a card.
        Granted = "granted",
    }
}

impl From<ToolApprovalOutcome> for ToolApprovalReferenceOutcome {
    fn from(outcome: ToolApprovalOutcome) -> Self {
        match outcome {
            ToolApprovalOutcome::Approved => Self::Approved,
            ToolApprovalOutcome::Denied => Self::Denied,
            ToolApprovalOutcome::TimedOut => Self::TimedOut,
            ToolApprovalOutcome::Cancelled => Self::Cancelled,
            ToolApprovalOutcome::NotDelivered => Self::NotDelivered,
        }
    }
}

/// What a gated call's row keeps: "Approved by you", "Allowed by a chat grant · Revoke" (`granted`, with `grant_id` and
/// `grant_scope`), "Denied: <reason>", "Expired", "Cancelled". No arguments, no secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalReference {
    /// Absent when an existing grant allowed the call without a card (`outcome: "granted"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    pub kind: ApprovalKind,
    pub family: ApprovalFamily,
    pub title: String,
    pub outcome: ToolApprovalReferenceOutcome,
    /// The grant that allowed the call, or the one its approval created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    /// That grant's reach ("Allowed by a chat grant" / "a project grant"); with `grant_id` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<ToolApprovalGrantScope>,
    /// `denied`: the user's words (sanitised prose, ≤ [`TOOL_APPROVAL_DENY_REASON_MAX_CHARS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `value` as a reference, or `None` (never trusted as is: it came through a provider).
pub fn read_tool_approval_reference(value: &Value) -> Option<ToolApprovalReference> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let kind = ApprovalKind::from_name(text("kind")?)?;
    let family = ApprovalFamily::from_name(text("family")?)?;
    let outcome = ToolApprovalReferenceOutcome::from_name(text("outcome")?)?;
    let approval_id = match record.get("approvalId") {
        Some(id) => Some(short_id(Some(id))?.to_owned()),
        None if outcome != ToolApprovalReferenceOutcome::Granted => return None,
        None => None,
    };
    let deny_reason = text("reason")
        .filter(|_| outcome == ToolApprovalReferenceOutcome::Denied)
        .map(|reason| str16::trim(&sanitize_approval_prose(reason, Some(TOOL_APPROVAL_DENY_REASON_MAX_CHARS))).to_owned());
    let grant_id = short_id(record.get("grantId"));
    Some(ToolApprovalReference {
        approval_id,
        kind,
        family,
        title: text("title").map(|title| sanitize_approval_label(title, None)).unwrap_or_default(),
        outcome,
        grant_id: grant_id.map(str::to_owned),
        grant_scope: grant_id.and_then(|_| ToolApprovalGrantScope::from_name(text("grantScope")?)),
        reason: deny_reason.filter(|reason| !reason.is_empty()),
    })
}

/// The string `value` is when it can be an id: 1 to 200 UTF-16 units.
fn short_id(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|id| !id.is_empty() && str16::len(id) <= 200)
}

/// The card a session-tool row went through, or `None`. Only a row the host marked as its own session tool's is read.
pub fn tool_approval_reference_of_activity_data(data: &Value) -> Option<ToolApprovalReference> {
    session_tool_name_of_data(data)?;
    read_tool_approval_reference(session_tool_references(data.as_object()?, &[TOOL_APPROVAL_REFERENCE_KEY])?.get(TOOL_APPROVAL_REFERENCE_KEY)?)
}

// --- Text safety (§7.1, ruling S7) ---

/// Characters never rendered as they are: every control (`\p{Cc}`: C0, DEL, C1) and every format character (`\p{Cf}`: bidi
/// embeddings, overrides, isolates and marks U+202A–202E, U+2066–2069, U+200E/F, U+061C; zero-width U+200B–200D, U+2060–2064,
/// U+FEFF, U+00AD, U+180E; interlinear annotation U+FFF9–FFFB; tag characters U+E0000–E007F; …), the combining grapheme joiner
/// U+034F, the Hangul fillers U+115F, U+1160, U+3164, U+FFA0, and lone surrogates (which a Rust string holds as U+FFFD
/// already). `\n` and `\t` are matched too; the callers decide what they become.
fn unsafe_chars() -> &'static Regex {
    rt::re!(r"[\p{Cc}\p{Cf}\p{Cs}\u034f\u115f\u1160\u3164\uffa0]", "gu")
}

/// `<U+XXXX>` for one character (code point, so a tag character reads `<U+E0041>`).
fn visible_escape(found: &str) -> String {
    format!("<U+{:04X}>", found.chars().next().map_or(0, u32::from))
}

fn cut(text: &str, max_chars: usize) -> String {
    if str16::len(text) <= max_chars {
        return text.to_owned();
    }
    // Never inside a surrogate pair.
    let mut end = max_chars as i64 - 1;
    if usize::try_from(end - 1).ok().and_then(|last| str16::char_code_at(text, last)).is_some_and(|code| (0xd800..=0xdbff).contains(&code)) {
        end -= 1;
    }
    format!("{}…", str16::slice(text, 0, end))
}

/// A title or label as a card shows it: newlines and tabs become spaces, every other unsafe character is removed, whitespace
/// runs collapse, and the result is trimmed and cut to `max_chars` (`None`: [`TOOL_APPROVAL_LABEL_MAX_CHARS`]).
pub fn sanitize_approval_label(text: &str, max_chars: Option<usize>) -> String {
    let flat = rt::re!(r"[\r\n\t\u2028\u2029]+", "g").replace(text, " ");
    let flat = rt::re!(r"\s+", "g").replace(&unsafe_chars().replace(&flat, ""), " ");
    cut(str16::trim(&flat), max_chars.unwrap_or(TOOL_APPROVAL_LABEL_MAX_CHARS))
}

/// Agent prose (a reason, a `text` section) as plain multi-line text: line breaks are kept (`\r\n` and `\r` read as `\n`),
/// tabs kept, every other unsafe character removed. `max_chars` `None`: not cut.
pub fn sanitize_approval_prose(text: &str, max_chars: Option<usize>) -> String {
    let lines = rt::re!(r"\r\n?|[\u2028\u2029]", "g").replace(text, "\n");
    let clean = unsafe_chars().replace_with(&lines, |found| if matches!(found.text(), "\n" | "\t") { found.text().to_owned() } else { String::new() });
    match max_chars {
        None => clean,
        Some(max_chars) => cut(&clean, max_chars),
    }
}

/// Code or diff text as a card shows it: line breaks and tabs kept (`\r\n` read as `\n`); every other unsafe character shown as
/// a visible escape `<U+202E>` so a hidden override or zero-width character in a script cannot disguise what runs.
pub fn escape_approval_code_text(text: &str) -> String {
    unsafe_chars().replace_with(&text.replace("\r\n", "\n"), |found| {
        if matches!(found.text(), "\n" | "\t") { found.text().to_owned() } else { visible_escape(found.text()) }
    })
}

// --- Preview sizes ---

/// The preview's size as both caps measure it: UTF-8 bytes of its sections' JSON.
pub fn approval_preview_bytes(sections: &[ApprovalPreviewSection]) -> usize {
    json::stringify(sections).len()
}

/// UTF-8 bytes of one section's JSON, as budgets count them.
fn section_bytes(section: &ApprovalPreviewSection) -> i64 {
    json::stringify(section).len() as i64
}

/// `text` cut to at most `max_bytes` UTF-8 bytes, never inside a character.
fn cut_to_bytes(text: &str, max_bytes: i64) -> &str {
    let max_bytes = usize::try_from(max_bytes).unwrap_or(0);
    if max_bytes == 0 {
        return "";
    }
    if text.len() <= max_bytes {
        return text;
    }
    let kept = &text[..text.floor_char_boundary(max_bytes)];
    // TS reads the cut bytes back with a `TextDecoder`, which drops a leading BOM.
    kept.strip_prefix('\u{FEFF}').unwrap_or(kept)
}

/// Room kept for the closing "view all" note whenever something is cut.
const SUMMARY_NOTE_RESERVE_BYTES: i64 = 512;

/// A `text` / `code` / `diff` / `warning` section with its text replaced, the first three marked `partial`. `None` for
/// any other section.
fn with_text(section: &ApprovalPreviewSection, next: String) -> Option<ApprovalPreviewSection> {
    let mut out = section.clone();
    match &mut out {
        ApprovalPreviewSection::Text { text, partial, .. }
        | ApprovalPreviewSection::Code { text, partial, .. }
        | ApprovalPreviewSection::Diff { unified_diff: text, partial, .. } => {
            *text = next;
            *partial = Some(true);
        }
        ApprovalPreviewSection::Warning { text, .. } => *text = next,
        _ => return None,
    }
    Some(out)
}

/// A `text` / `code` / `diff` / `warning` section cut to fit `budget` bytes (`partial: true`), or `None` when even its shell
/// does not fit.
fn cut_section(section: &ApprovalPreviewSection, budget: i64) -> Option<ApprovalPreviewSection> {
    let (text, suffix) = match section {
        ApprovalPreviewSection::Text { text, .. } | ApprovalPreviewSection::Code { text, .. } => (text, ""),
        ApprovalPreviewSection::Diff { unified_diff, .. } => (unified_diff, ""),
        ApprovalPreviewSection::Warning { text, .. } => (text, " … (view all)"),
        _ => return None,
    };
    let shell = with_text(section, String::new())?;
    // JSON escaping can grow a character up to 6 bytes; leave room for it.
    let room = (budget - section_bytes(&shell) - 1).div_euclid(6);
    if room <= 0 {
        return None;
    }
    let next = with_text(section, format!("{}{suffix}", cut_to_bytes(text, room)))?;
    (section_bytes(&next) < budget).then_some(next)
}

/// What [`summarize_approval_preview`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalPreviewSummary {
    pub sections: Vec<ApprovalPreviewSection>,
    /// Something was cut or left out: the whole preview is fetched from the card route.
    pub full_preview: bool,
}

/// The sections a summary carries: NEVER more than `max_bytes` ([`approval_preview_bytes`]; `None`:
/// [`TOOL_APPROVAL_SUMMARY_MAX_BYTES`]). When the whole preview fits, all of it (`full_preview: false`). Otherwise budget goes
/// first to the flags (`warning`, then `file` sections, in order; a warning's text is cut rather than dropped), then to the
/// other sections in order: long `text` / `code` / `diff` text is cut (`partial: true`) and a section that cannot fit is left
/// out. Whatever was cut or left out, the summary ends with a `danger` note pointing at "View all" (`full_preview: true`).
/// Sections keep their original order.
pub fn summarize_approval_preview(sections: &[ApprovalPreviewSection], max_bytes: Option<usize>) -> ApprovalPreviewSummary {
    use ApprovalPreviewSectionKind as Kind;
    let max_bytes = max_bytes.unwrap_or(TOOL_APPROVAL_SUMMARY_MAX_BYTES);
    if approval_preview_bytes(sections) <= max_bytes {
        return ApprovalPreviewSummary { sections: sections.to_vec(), full_preview: false };
    }
    // `[]` is 2 bytes; each section adds its JSON and a comma.
    let mut budget = max_bytes as i64 - 2 - SUMMARY_NOTE_RESERVE_BYTES;
    let mut kept: Vec<Option<ApprovalPreviewSection>> = vec![None; sections.len()];
    let mut omitted = 0;
    let passes: [&[Kind]; 3] = [&[Kind::Warning], &[Kind::File], &[Kind::Text, Kind::Code, Kind::Diff, Kind::Fields, Kind::Changes]];
    for kinds in passes {
        for (section, slot) in sections.iter().zip(&mut kept).filter(|(section, _)| kinds.contains(&section.kind())) {
            let whole = section_bytes(section) + 1;
            if whole <= budget {
                *slot = Some(section.clone());
                budget -= whole;
            } else if let Some(cut) = cut_section(section, budget) {
                budget -= section_bytes(&cut) + 1;
                *slot = Some(cut);
            } else {
                omitted += 1;
            }
        }
    }
    let mut out: Vec<ApprovalPreviewSection> = kept.into_iter().flatten().collect();
    let left_out = if omitted > 0 { format!(" ({omitted} section{} left out)", if omitted == 1 { "" } else { "s" }) } else { String::new() };
    out.push(ApprovalPreviewSection::Warning {
        level: ApprovalPreviewWarningLevel::Danger,
        text: format!("This preview is longer than the card shows{left_out}: open \"View all\" to read every part before approving."),
    });
    ApprovalPreviewSummary { sections: out, full_preview: true }
}

// --- The answer (validated server-side, S7) ---

/// The checked answer, or the refusal's message (TS `{ ok: true, answer } | { ok: false, message }`).
pub type ToolApprovalAnswerCheck = Result<ToolApprovalAnswer, String>;

/// What [`validate_tool_approval_answer`] reads of a card (TS `Pick<ToolApprovalSummary, …>`): `&summary` converts into it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolApprovalAnswerCard<'a> {
    pub grant_options: &'a [ToolApprovalGrantScope],
    pub secret_fields: &'a [ToolApprovalSecretField],
    pub remember_option: Option<&'a ToolApprovalRememberOption>,
}

impl<'a> From<&'a ToolApprovalSummary> for ToolApprovalAnswerCard<'a> {
    fn from(card: &'a ToolApprovalSummary) -> Self {
        ToolApprovalAnswerCard {
            grant_options: &card.grant_options,
            secret_fields: &card.secret_fields,
            remember_option: card.remember_option.as_ref(),
        }
    }
}

const ANSWER_KEYS: [&str; 5] = ["decision", "grant", "reason", "secrets", "remember"];

/// Validate an answer body against its card (an absent body is `Value::Null`). Refused: anything but an object of the known
/// keys; a `decision` other than approve/deny; a `grant` on a deny or outside the card's `grant_options`; a reason that is not
/// a string; on approve, a secret key the card did not ask for, a missing or empty one, or one over
/// [`TOOL_APPROVAL_SECRET_MAX_CHARS`]. A deny drops any secrets sent (never kept). The reason is sanitised
/// ([`sanitize_approval_prose`]) and cut to [`TOOL_APPROVAL_DENY_REASON_MAX_CHARS`]. Error messages never quote a value.
pub fn validate_tool_approval_answer<'a>(body: &Value, card: impl Into<ToolApprovalAnswerCard<'a>>) -> ToolApprovalAnswerCheck {
    let card: ToolApprovalAnswerCard<'a> = card.into();
    let refuse = |message: &str| Err(message.to_owned());
    let Some(record) = body.as_object() else {
        return refuse("The answer must be an object.");
    };
    for key in record.keys() {
        if !ANSWER_KEYS.contains(&key.as_str()) {
            return Err(format!("Unknown answer field \"{}\".", sanitize_approval_label(key, Some(40))));
        }
    }
    // A `null` field is present: only an absent one is TS's `undefined`.
    let grant = record.get("grant");
    let Some(decision) = record.get("decision").and_then(Value::as_str).and_then(ToolApprovalDecision::from_name) else {
        return refuse("decision must be \"approve\" or \"deny\".");
    };
    let remember = match record.get("remember") {
        None => false,
        Some(Value::Bool(remember)) => *remember,
        Some(_) => return refuse("remember must be true or false."),
    };
    let reason = match record.get("reason") {
        None => None,
        Some(Value::String(reason)) => {
            let clean = sanitize_approval_prose(reason, Some(TOOL_APPROVAL_DENY_REASON_MAX_CHARS));
            Some(str16::trim(&clean).to_owned()).filter(|reason| !reason.is_empty())
        }
        Some(_) => return refuse("reason must be a string."),
    };
    if decision == ToolApprovalDecision::Deny {
        if grant.is_some() {
            return refuse("A grant can only come with an approval.");
        }
        if remember {
            return refuse("Remembering can only come with an approval.");
        }
        return Ok(ToolApprovalAnswer { reason, ..ToolApprovalAnswer::new(decision) });
    }
    let grant = match grant {
        None => None,
        Some(grant) => match grant.as_str().and_then(ToolApprovalGrantScope::from_name).filter(|grant| card.grant_options.contains(grant)) {
            Some(grant) => Some(grant),
            None => return refuse("That grant is not offered on this card."),
        },
    };
    if remember && card.remember_option.is_none() {
        return refuse("This card offers no way to remember the approval.");
    }
    if remember && grant.is_some() {
        return refuse("Approve with a grant or remember the approval, not both.");
    }
    let asked: IndexSet<&str> = card.secret_fields.iter().map(|field| field.key.as_str()).collect();
    let mut values: IndexMap<String, String> = IndexMap::new();
    if let Some(secrets) = record.get("secrets") {
        let Some(given) = secrets.as_object() else {
            return refuse("secrets must be an object.");
        };
        for (key, value) in given {
            if !asked.contains(key.as_str()) {
                return refuse("A secret was sent for a field this card does not ask for.");
            }
            let Some(value) = value.as_str().filter(|value| !value.is_empty()) else {
                return refuse("Every secret field needs a value.");
            };
            if str16::len(value) > TOOL_APPROVAL_SECRET_MAX_CHARS {
                return Err(format!("A secret value is longer than {TOOL_APPROVAL_SECRET_MAX_CHARS} characters."));
            }
            values.insert(key.clone(), value.to_owned());
        }
    }
    if asked.iter().any(|key| !values.contains_key(*key)) {
        return refuse("Every secret field needs a value.");
    }
    Ok(ToolApprovalAnswer { decision, grant, remember, reason, secrets: (!asked.is_empty()).then_some(values) })
}

// --- Secret stripping ---

/// Values shorter than this are removed by shape only: masking them everywhere would wreck unrelated text.
pub const TOOL_APPROVAL_SECRET_MASK_MIN_CHARS: usize = 4;

const STRIP_MAX_DEPTH: usize = 64;

/// Whether `record` is an approval answer or approval context that carries card secrets: a `secrets` key whose value is an
/// object (`{key: value}`), beside `decision` (a [`ToolApprovalAnswer`]) or `outcome` / `approvalId` / `grantId`
/// (`CallContext.approval`, an `ApprovalOutcome`). A `secrets` LIST (e.g. `list_workflow_secrets`' secret names) or a `secrets`
/// key anywhere else is data and is never touched.
fn carries_card_secrets(record: &Map<String, Value>) -> bool {
    record.get("secrets").is_some_and(Value::is_object)
        && ["decision", "outcome", "approvalId", "grantId"].iter().any(|key| record.contains_key(*key))
}

/// `value` without card secrets, for anything that leaves the waiting call (a summary, an event, a log line, a tool result, a
/// row):
/// - **by shape**: the `secrets` object of an approval answer or approval context is removed (only those records; secret NAMES
///   elsewhere stay);
/// - **by value**: every occurrence of one of `secret_values` (at least [`TOOL_APPROVAL_SECRET_MASK_MIN_CHARS`] characters) in
///   any string is replaced by `[secret redacted]`. Pass the values the card collected (TS default: none).
///
/// Fails closed past the depth bound (the value is replaced). `Cow::Borrowed` is TS's "`value` itself": nothing changed.
pub fn strip_tool_approval_secrets<'v>(value: &'v Value, secret_values: &[&str]) -> Cow<'v, Value> {
    let masks: IndexSet<&str> = secret_values.iter().copied().filter(|secret| str16::len(secret) >= TOOL_APPROVAL_SECRET_MASK_MIN_CHARS).collect();
    let mut masks: Vec<&str> = masks.into_iter().collect();
    masks.sort_by_key(|mask| Reverse(str16::len(mask)));
    strip_approval(value, &masks, 0).map_or(Cow::Borrowed(value), Cow::Owned)
}

/// The stripped value; `None` when it stays as it is.
fn strip_approval(value: &Value, masks: &[&str], depth: usize) -> Option<Value> {
    if depth > STRIP_MAX_DEPTH {
        return match value {
            Value::String(text) if text == SECRET_REDACTED_TEXT => None,
            Value::String(_) | Value::Array(_) | Value::Object(_) => Some(SECRET_REDACTED_TEXT.into()),
            _ => None,
        };
    }
    match value {
        Value::String(text) => {
            let mut out = Cow::Borrowed(text.as_str());
            for mask in masks {
                if out.contains(mask) {
                    out = Cow::Owned(out.replace(mask, SECRET_REDACTED_TEXT));
                }
            }
            (out != text.as_str()).then(|| Value::String(out.into_owned()))
        }
        Value::Array(entries) => {
            let mut copy: Option<Vec<Value>> = None;
            for (index, entry) in entries.iter().enumerate() {
                if let Some(next) = strip_approval(entry, masks, depth + 1) {
                    copy.get_or_insert_with(|| entries.clone())[index] = next;
                }
            }
            copy.map(Value::Array)
        }
        Value::Object(record) => {
            let mut copy: Option<Map<String, Value>> = None;
            let card_secrets = carries_card_secrets(record);
            if card_secrets {
                json::delete(copy.insert(record.clone()), "secrets");
            }
            for (key, entry) in record {
                if card_secrets && key == "secrets" {
                    continue;
                }
                if let Some(next) = strip_approval(entry, masks, depth + 1) {
                    copy.get_or_insert_with(|| record.clone()).insert(key.clone(), next);
                }
            }
            copy.map(Value::Object)
        }
        _ => None,
    }
}

// --- Reading untrusted card JSON (a bus payload, a list answer) ---

fn text_of<'v>(record: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    record.get(key)?.as_str()
}

/// The string at `key`, sanitised as a label.
fn label_of(record: &Map<String, Value>, key: &str) -> Option<String> {
    text_of(record, key).map(|label| sanitize_approval_label(label, None))
}

/// The list at `key`, empty when it is none.
fn list_of<'v>(record: &'v Map<String, Value>, key: &str) -> &'v [Value] {
    record.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

fn caution(text: &str) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Caution, text: text.to_owned() }
}

/// One section, sanitised; `None` when it does not read.
fn parse_section(value: &Value) -> Option<ApprovalPreviewSection> {
    let s = value.as_object()?;
    let partial = (s.get("partial") == Some(&Value::Bool(true))).then_some(true);
    let Some(kind) = text_of(s, "kind").and_then(ApprovalPreviewSectionKind::from_name) else {
        // A section kind this build does not know: shown as a note, never silently dropped.
        return Some(caution("Part of this preview needs a newer Orquester to show; open the card on an updated client before approving."));
    };
    Some(match kind {
        ApprovalPreviewSectionKind::Text => ApprovalPreviewSection::Text {
            title: label_of(s, "title"),
            text: sanitize_approval_prose(text_of(s, "text")?, None),
            partial,
        },
        ApprovalPreviewSectionKind::Code => ApprovalPreviewSection::Code {
            title: label_of(s, "title")?,
            language: text_of(s, "language").map(|language| sanitize_approval_label(language, Some(40))),
            text: escape_approval_code_text(text_of(s, "text")?),
            partial,
            sha256: text_of(s, "sha256").map(|sha256| sanitize_approval_label(sha256, Some(128))),
        },
        ApprovalPreviewSectionKind::Diff => ApprovalPreviewSection::Diff {
            title: label_of(s, "title")?,
            unified_diff: escape_approval_code_text(text_of(s, "unifiedDiff")?),
            partial,
        },
        ApprovalPreviewSectionKind::Fields => {
            let row = |row: &Value| {
                let r = row.as_object()?;
                Some(ApprovalPreviewFieldRow {
                    label: label_of(r, "label")?,
                    value: escape_approval_code_text(text_of(r, "value")?),
                    state: text_of(r, "state").and_then(ApprovalPreviewFieldState::from_name),
                })
            };
            ApprovalPreviewSection::Fields { rows: s.get("rows")?.as_array()?.iter().filter_map(row).collect(), title: label_of(s, "title") }
        }
        ApprovalPreviewSectionKind::Changes => {
            let item = |item: &Value| {
                let i = item.as_object()?;
                Some(ApprovalPreviewChange {
                    label: label_of(i, "label")?,
                    change: ApprovalPreviewChangeKind::from_name(text_of(i, "change")?)?,
                    detail: text_of(i, "detail").map(|detail| sanitize_approval_prose(detail, None)),
                })
            };
            ApprovalPreviewSection::Changes { title: label_of(s, "title")?, items: s.get("items")?.as_array()?.iter().filter_map(item).collect() }
        }
        ApprovalPreviewSectionKind::File => ApprovalPreviewSection::File {
            path: sanitize_approval_label(text_of(s, "path")?, Some(4096)),
            size: s.get("size")?.as_f64().filter(|size| *size >= 0.0)? as i64,
            sha256: sanitize_approval_label(text_of(s, "sha256")?, Some(128)),
            flag: text_of(s, "flag").and_then(ApprovalPreviewFileFlag::from_name),
        },
        ApprovalPreviewSectionKind::Warning => ApprovalPreviewSection::Warning {
            level: ApprovalPreviewWarningLevel::from_name(text_of(s, "level")?)?,
            text: sanitize_approval_prose(text_of(s, "text")?, None),
        },
    })
}

/// A card as a client renders it: [`ToolApprovalSummary`], except that a kind or family this build does not know (a newer
/// daemon's) is `None` (TS `"unknown"`): rendered as a generic card with a caution, never dropped (the agent is waiting on it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedToolApprovalSummary {
    pub approval_id: String,
    pub thread_id: String,
    pub tool: String,
    pub kind: Option<ApprovalKind>,
    pub family: Option<ApprovalFamily>,
    pub title: String,
    pub scope: ToolApprovalScope,
    pub reason: Option<String>,
    pub sections: Vec<ApprovalPreviewSection>,
    pub full_preview: bool,
    pub secret_fields: Vec<ToolApprovalSecretField>,
    pub grant_options: Vec<ToolApprovalGrantScope>,
    pub remember_option: Option<ToolApprovalRememberOption>,
    pub requested_at: String,
    pub expires_at: String,
}

impl ParsedToolApprovalSummary {
    /// The card itself, or `None` when its kind or family is unknown.
    pub fn into_known(self) -> Option<ToolApprovalSummary> {
        Some(ToolApprovalSummary {
            approval_id: self.approval_id,
            thread_id: self.thread_id,
            tool: self.tool,
            kind: self.kind?,
            family: self.family?,
            title: self.title,
            scope: self.scope,
            reason: self.reason,
            sections: self.sections,
            full_preview: self.full_preview,
            secret_fields: self.secret_fields,
            grant_options: self.grant_options,
            remember_option: self.remember_option,
            requested_at: self.requested_at,
            expires_at: self.expires_at,
        })
    }
}

/// A card from untrusted JSON (a bus payload, a list answer), sanitised for rendering, or `None` when it is not a card at all
/// (no ids, title, times, scope or sections). An unknown kind or family reads unknown with a caution first and no grant
/// options; a section that does not read is replaced by a caution, never dropped silently.
pub fn parse_tool_approval_summary(value: &Value) -> Option<ParsedToolApprovalSummary> {
    let r = value.as_object()?;
    let approval_id = short_id(r.get("approvalId"))?;
    let thread_id = short_id(r.get("threadId"))?;
    let tool = text_of(r, "tool")?;
    let title = text_of(r, "title")?;
    let requested_at = text_of(r, "requestedAt")?;
    let expires_at = text_of(r, "expiresAt")?;
    let kind = text_of(r, "kind").and_then(ApprovalKind::from_name);
    let family = text_of(r, "family").and_then(ApprovalFamily::from_name);
    let known = kind.is_some() && family.is_some();
    let scope = json::record(r.get("scope"))?;
    let scope_label = text_of(scope, "label")?;
    let read_sections = r.get("sections")?.as_array()?;
    let projects = scope.get("projects").and_then(Value::as_array).map(|projects| {
        projects
            .iter()
            .filter_map(|project| {
                let project = project.as_object()?;
                Some(ToolApprovalScopeProject {
                    path: text_of(project, "path")?.to_owned(),
                    workspace: sanitize_approval_label(text_of(project, "workspace")?, None),
                    git_account_label: label_of(project, "gitAccountLabel"),
                })
            })
            .collect()
    });
    let mut sections = Vec::with_capacity(read_sections.len() + 1);
    if !known {
        sections.push(caution("This approval comes from a newer Orquester than this client knows; check it on an updated client before approving."));
    }
    sections.extend(read_sections.iter().map(|section| {
        parse_section(section)
            .unwrap_or_else(|| caution("Part of this preview could not be read; open the card on an updated client before approving."))
    }));
    let secret_fields = list_of(r, "secretFields")
        .iter()
        .filter_map(|field| {
            let field = field.as_object()?;
            Some(ToolApprovalSecretField {
                key: json::non_empty(text_of(field, "key"))?.to_owned(),
                label: sanitize_approval_label(text_of(field, "label")?, None),
            })
        })
        .collect();
    let grant_options: IndexSet<ToolApprovalGrantScope> = if known {
        list_of(r, "grantOptions").iter().filter_map(|grant| ToolApprovalGrantScope::from_name(grant.as_str()?)).collect()
    } else {
        IndexSet::new()
    };
    let remember_option = json::record(r.get("rememberOption")).filter(|_| known).and_then(|remember| {
        let label = text_of(remember, "label").filter(|label| !str16::trim(label).is_empty())?;
        let hint = text_of(remember, "hint")?;
        Some(ToolApprovalRememberOption {
            label: sanitize_approval_label(label, Some(80)),
            hint: sanitize_approval_prose(hint, Some(TOOL_APPROVAL_REASON_MAX_CHARS)),
        })
    });
    Some(ParsedToolApprovalSummary {
        approval_id: approval_id.to_owned(),
        thread_id: thread_id.to_owned(),
        tool: sanitize_approval_label(tool, Some(64)),
        kind,
        family,
        title: sanitize_approval_label(title, None),
        scope: ToolApprovalScope { label: sanitize_approval_label(scope_label, None), projects },
        reason: text_of(r, "reason")
            .filter(|reason| !str16::trim(reason).is_empty())
            .map(|reason| sanitize_approval_prose(reason, Some(TOOL_APPROVAL_REASON_MAX_CHARS))),
        sections,
        full_preview: r.get("fullPreview") == Some(&Value::Bool(true)),
        secret_fields,
        grant_options: grant_options.into_iter().collect(),
        remember_option,
        requested_at: requested_at.to_owned(),
        expires_at: expires_at.to_owned(),
    })
}

#[cfg(test)]
#[path = "tool_approvals_test.rs"]
mod tool_approvals_test;
