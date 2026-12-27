//! Port of packages/api/src/box-tools.ts
//!
//! Ephemeral AI VMs: temporary boxes for agent chats (spec docs/superpowers/specs/2026-10-19-ephemeral-ai-vms-design.md §13): the HTTP
//! routes between the box MCP tools (through `DaemonApi`) and the daemon, and the limits both sides share.
//!
//! A temporary box belongs to the agent chat that created it (`BoxSummary.threadId`). The daemon enforces that on every route: a request
//! carrying an agent principal reaches only its own chat's boxes (another chat's box reads as not found); a person (no principal)
//! reaches every temporary box; an external MCP client reaches none (the box tools are chat-only).
//!
//! Streaming operations (exec, file transfer, port forwards) are not routes: they are `DaemonApi` methods with the same ownership rule,
//! so file bytes never travel through JSON.

use orq_api_1::api_pkg::boxes::{BoxDestroyedReason, BoxKind, BoxLendAgent, BoxLentAccount, BoxProviderId, BoxSummary};
use serde::{Deserialize, Serialize};

/// `create_box`'s default time limit (spec §13.1).
pub const TEMPORARY_BOX_DEFAULT_LIFETIME_MINUTES: i64 = 120;

pub const TEMPORARY_BOX_MIN_LIFETIME_MINUTES: i64 = 10;

/// The ceiling when the provider states no maximum of its own (one week).
pub const TEMPORARY_BOX_MAX_LIFETIME_MINUTES: i64 = 7 * 24 * 60;

/// The agent's short purpose, shown on the approval card and the box's card.
pub const TEMPORARY_BOX_PURPOSE_MAX_CHARS: usize = 300;

/// `POST temporaryBoxRoutes.list`: an APPROVED `create_box`: provider, size and region are the ones the approval card showed
/// (resolved before the card opened), never re-chosen by the daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTemporaryBoxRequest {
    pub kind: BoxKind,
    pub provider: BoxProviderId,
    /// A `BoxSizeOffer.id`.
    pub size: String,
    /// A `BoxRegionOffer.id`.
    pub region: String,
    /// A `BoxImageOffer.id`, when the provider offers a choice for the kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    pub lifetime_minutes: i64,
    /// The agent's purpose (≤ [`TEMPORARY_BOX_PURPOSE_MAX_CHARS`]).
    pub purpose_note: String,
}

/// `GET temporaryBoxRoutes.list`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TemporaryBoxesResponse {
    pub boxes: Vec<BoxSummary>,
}

rt::string_enum! {
    /// Why an agent destroys its box: `agent` (it is done) or `provisioning-failed` (it never became ready).
    pub enum TemporaryBoxDestroyReason { Agent = "agent", ProvisioningFailed = "provisioning-failed" }
}
impl From<TemporaryBoxDestroyReason> for BoxDestroyedReason {
    fn from(reason: TemporaryBoxDestroyReason) -> Self {
        match reason {
            TemporaryBoxDestroyReason::Agent => BoxDestroyedReason::Agent,
            TemporaryBoxDestroyReason::ProvisioningFailed => BoxDestroyedReason::ProvisioningFailed,
        }
    }
}

/// TS `temporaryBoxRoutes`.
pub mod temporary_box_routes {
    /// `GET` → `TemporaryBoxesResponse`: an agent gets its chat's boxes; a person every temporary box, or one chat's with
    /// `?threadId=`. `POST` `CreateTemporaryBoxRequest` → `BoxResponse` (state `provisioning`): agent principals only, the chat's
    /// approved `create_box`.
    pub const LIST: &str = "/api/boxes/temporary";
    /// `GET` → `BoxResponse`; `DELETE ?reason=agent|provisioning-failed` → `BoxResponse` once the provider confirmed. TS `box`.
    pub fn box_(id: &str) -> String {
        format!("/api/boxes/temporary/{}", rt::uri::encode_uri_component(id))
    }
}

/// Ownership as for temporary boxes: an agent principal reaches only the box its chat runs in or its own temporary boxes
/// (another box reads as not found); a person reaches every box; an external MCP client reaches none. No route ever returns a
/// token.
pub mod account_lend_routes {
    use rt::uri::encode_uri_component;

    /// `GET` → `AccountLendsResponse`: the calling chat's active lends on every box (a person: every lend).
    pub const ALL: &str = "/api/account-lends";
    /// `POST` `LendAccountsRequest` → `LendAccountsResponse`: an APPROVED lend; the accounts are the ones the card showed. `DELETE`
    /// ends every lend the caller may end on this box (`?threadId=` limits a person to one chat's) → `AccountLendsResponse`. TS `box`.
    pub fn box_(box_id: &str) -> String {
        format!("/api/boxes/{}/account-lends", encode_uri_component(box_id))
    }
    /// `POST` `LendAccountsPreviewRequest` → `LendAccountsPreviewResponse`: resolves and validates for the card; changes nothing.
    pub fn preview(box_id: &str) -> String {
        format!("{}/preview", box_(box_id))
    }
    /// `DELETE` ends one lend → `AccountLendsResponse`.
    pub fn lend(box_id: &str, lend_id: &str) -> String {
        format!("{}/{}", box_(box_id), encode_uri_component(lend_id))
    }
}

/// What an agent names: a label, the label's part before `@`, or an id prefix, per agent.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LendAccountsPreviewRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex: Option<Vec<String>>,
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub minutes: Option<i64>,
}

/// One account as resolved for the card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LendAccountPlan {
    pub account_id: String,
    pub agent: BoxLendAgent,
    pub label: String,
    /// Expiry of the account's current token (ISO); null when unknown.
    pub token_expires_at: Option<String>,
    /// Already lent to this box: approving replaces the end time.
    pub already_lent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LendAccountsPreviewResponse {
    pub accounts: Vec<LendAccountPlan>,
    /// The asked minutes, clamped to the limits and to a temporary box's time limit.
    #[serde(with = "rt::serde_ext::int")]
    pub minutes: i64,
    pub expires_at: String,
    /// What the card calls the box ("Hetzner · 8 vCPU", or the project's name).
    pub box_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LendAccountPick {
    pub agent: BoxLendAgent,
    pub account_id: String,
}

/// An APPROVED lend: exactly the accounts and minutes the card showed.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LendAccountsRequest {
    pub accounts: Vec<LendAccountPick>,
    #[serde(with = "rt::serde_ext::int")]
    pub minutes: i64,
    /// The agent's purpose (≤ [`TEMPORARY_BOX_PURPOSE_MAX_CHARS`]).
    pub purpose_note: String,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LendAccountsResponse {
    pub box_id: String,
    /// The appdir on the box, as evals take it (`--appdir` / `ORQUESTER_APPDIR`).
    pub appdir: String,
    pub lent: Vec<BoxLentAccount>,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountLendsResponse {
    pub lends: Vec<AccountLend>,
}

/// One lend and the box it is on: [`BoxLentAccount`] plus `boxId`, one flat JSON object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLend {
    #[serde(flatten)]
    pub lent: BoxLentAccount,
    pub box_id: String,
}
extends!(AccountLend.lent: BoxLentAccount);
