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

use super::secret_requests::SECRET_VALUE_MAX_CHARS;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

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
        partial: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha256: Option<String>,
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
pub fn read_tool_approval_reference(_value: &Value) -> Option<ToolApprovalReference> {
    todo!()
}

/// The card a session-tool row went through, or `None`. Only a row the host marked as its own session tool's is read.
pub fn tool_approval_reference_of_activity_data(_data: &Value) -> Option<ToolApprovalReference> {
    todo!()
}

// --- Text safety (§7.1, ruling S7) ---

/// A title or label as a card shows it: newlines and tabs become spaces, every other unsafe character is removed, whitespace
/// runs collapse, and the result is trimmed and cut to `max_chars` (`None`: [`TOOL_APPROVAL_LABEL_MAX_CHARS`]).
pub fn sanitize_approval_label(_text: &str, _max_chars: Option<usize>) -> String {
    todo!()
}

/// Agent prose (a reason, a `text` section) as plain multi-line text: line breaks are kept (`\r\n` and `\r` read as `\n`),
/// tabs kept, every other unsafe character removed. `max_chars` `None`: not cut.
pub fn sanitize_approval_prose(_text: &str, _max_chars: Option<usize>) -> String {
    todo!()
}

/// Code or diff text as a card shows it: line breaks and tabs kept (`\r\n` read as `\n`); every other unsafe character shown as
/// a visible escape `<U+202E>` so a hidden override or zero-width character in a script cannot disguise what runs.
pub fn escape_approval_code_text(_text: &str) -> String {
    todo!()
}

// --- Preview sizes ---

/// The preview's size as both caps measure it: UTF-8 bytes of its sections' JSON.
pub fn approval_preview_bytes(_sections: &[ApprovalPreviewSection]) -> usize {
    todo!()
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
pub fn summarize_approval_preview(_sections: &[ApprovalPreviewSection], _max_bytes: Option<usize>) -> ApprovalPreviewSummary {
    todo!()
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

/// Validate an answer body against its card (an absent body is `Value::Null`). Refused: anything but an object of the known
/// keys; a `decision` other than approve/deny; a `grant` on a deny or outside the card's `grant_options`; a reason that is not
/// a string; on approve, a secret key the card did not ask for, a missing or empty one, or one over
/// [`TOOL_APPROVAL_SECRET_MAX_CHARS`]. A deny drops any secrets sent (never kept). The reason is sanitised
/// ([`sanitize_approval_prose`]) and cut to [`TOOL_APPROVAL_DENY_REASON_MAX_CHARS`]. Error messages never quote a value.
pub fn validate_tool_approval_answer<'a>(_body: &Value, _card: impl Into<ToolApprovalAnswerCard<'a>>) -> ToolApprovalAnswerCheck {
    todo!()
}

// --- Secret stripping ---

/// Values shorter than this are removed by shape only: masking them everywhere would wreck unrelated text.
pub const TOOL_APPROVAL_SECRET_MASK_MIN_CHARS: usize = 4;

/// `value` without card secrets, for anything that leaves the waiting call (a summary, an event, a log line, a tool result, a
/// row):
/// - **by shape**: the `secrets` object of an approval answer or approval context is removed (only those records; secret NAMES
///   elsewhere stay);
/// - **by value**: every occurrence of one of `secret_values` (at least [`TOOL_APPROVAL_SECRET_MASK_MIN_CHARS`] characters) in
///   any string is replaced by `[secret redacted]`. Pass the values the card collected (TS default: none).
///
/// Fails closed past the depth bound (the value is replaced). `Cow::Borrowed` is TS's "`value` itself": nothing changed.
pub fn strip_tool_approval_secrets<'v>(_value: &'v Value, _secret_values: &[&str]) -> Cow<'v, Value> {
    todo!()
}

// --- Reading untrusted card JSON (a bus payload, a list answer) ---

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
pub fn parse_tool_approval_summary(_value: &Value) -> Option<ParsedToolApprovalSummary> {
    todo!()
}
