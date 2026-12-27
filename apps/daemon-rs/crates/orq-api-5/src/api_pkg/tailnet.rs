//! Port of packages/api/src/tailnet.ts
//!
//! Tailscale on the daemon host, beyond box connections (spec
//! docs/superpowers/specs/2026-11-22-tailnet-machines-and-agent-ssh-design.md §4.7): the daemon's tailnet HTTPS address for web
//! clients (Settings → Server), the one-time operator grant, and dev-server previews shared on the tailnet.
//!
//! The raw facts come from the same `LocalTailscale` that fills `BoxLocalTailscale`; [`TailnetHttpsStatus`] is Settings → Server's
//! view of them. Ownership rule for every `tailscale serve` change: Orquester never takes a port another live app serves
//! (`serve-port-taken`) and removes only routes it created.

use orq_api_2::api_pkg::machines::MachineProblem;
use serde::{Deserialize, Serialize};

// Which addresses are tailnet ones (§4.7.5): by interface or Tailscale's IPv6 range, never 100.64/10 alone.
pub use super::tailnet_address::*;

rt::string_enum! {
    /// Orquester's own `tailscale serve` route to the daemon:
    /// - `off`: not set up (or disabled);
    /// - `serving`: the route exists and points at the daemon's live port;
    /// - `repairing`: the 30 s check found it missing or stale and is recreating it;
    /// - `taken`: the port serves another app; nothing was changed;
    /// - `failed`: the last setup or repair failed (`problem` says why and how to fix it).
    pub enum TailnetServeState {
        Off = "off",
        Serving = "serving",
        Repairing = "repairing",
        Taken = "taken",
        Failed = "failed",
    }
}
default_is!(TailnetServeState::Off);

/// Settings → Server's tailnet HTTPS row (shown with a QR code of `url`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetHttpsStatus {
    /// Tailscale runs and is logged in on the daemon host.
    pub available: bool,
    /// `https://<host>.<tailnet>.ts.net:<port>` while `serving`; null otherwise.
    pub url: Option<String>,
    /// The daemon's user may change serve config without sudo (`tailscale set --operator=<user>` done).
    pub operator_ok: bool,
    pub serve_state: TailnetServeState,
    /// The HTTPS port served, or the one setup would use.
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    /// ISO time of the last check; null before the first.
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<MachineProblem>,
}

/// A dev-server port shared on the tailnet as `https://<host>.ts.net:<port>` (spec §4.7.4).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetPreviewShare {
    /// The local port; the tailnet HTTPS port is the same number.
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    pub url: String,
    /// The chat that shared it (removed when it closes); null when shared from the UI outside a chat.
    pub thread_id: Option<String>,
    /// ISO time it was shared.
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetPreviewSharesResponse {
    pub previews: Vec<TailnetPreviewShare>,
}

/// `POST tailnetRoutes.previews` (UI or the preview-share agent tool).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateTailnetPreviewShareRequest {
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    /// Set by the daemon from an agent principal; a person may name a chat or none.
    #[serde(with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetPreviewShareResponse {
    pub preview: TailnetPreviewShare,
}

/// Both transports, owner-facing except `previews` (an agent principal lists and shares only its chat's previews). Classified
/// failures answer 409 `{ code: "TAILNET_PROBLEM", message, problem }`.
pub mod tailnet_routes {
    /// `GET` → `TailnetHttpsStatus`; `POST` → `TailnetHttpsStatus`: set up (or repair) the serve route through the existing "Set up
    /// for me" path; `DELETE` → `TailnetHttpsStatus`: remove Orquester's own route only. While boxes or paired machines reach the
    /// daemon through that address, `DELETE` answers 409 `TailnetConfirmRequired` unless it carries `?${TAILNET_CONFIRM_PARAM}=true`.
    pub const HTTPS: &str = "/api/tailnet/https";
    /// `POST` → `TailnetHttpsStatus`: run `tailscale set --operator=<daemon user>` once (with `sudo -n`).
    pub const OPERATOR: &str = "/api/tailnet/operator";
    /// `GET` → `TailnetPreviewSharesResponse`; `POST` `CreateTailnetPreviewShareRequest` → `TailnetPreviewShareResponse`.
    pub const PREVIEWS: &str = "/api/tailnet/previews";
    /// `DELETE` → `TailnetPreviewSharesResponse`: stop sharing the port (Orquester's route only).
    pub fn preview(port: i64) -> String {
        format!("/api/tailnet/previews/{port}")
    }
}

/// The `/events` channel tailnet changes go out on.
pub const TAILNET_CHANNEL: &str = "tailnet";

/// Payload: [`TailnetChangedPayload`].
pub const TAILNET_CHANGED_EVENT: &str = "tailnet.changed";

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetChangedPayload {
    pub https: TailnetHttpsStatus,
    pub previews: Vec<TailnetPreviewShare>,
}

rt::string_enum! {
    pub enum TailnetErrorCode {
        TailnetProblem = "TAILNET_PROBLEM",
        TailnetInvalidRequest = "TAILNET_INVALID_REQUEST",
        TailnetPreviewNotFound = "TAILNET_PREVIEW_NOT_FOUND",
        TailnetConfirmRequired = "TAILNET_CONFIRM_REQUIRED",
    }
}
default_is!(TailnetErrorCode::TailnetProblem);

/// The query flag that confirms turning the tailnet address off while something reaches the daemon through it.
pub const TAILNET_CONFIRM_PARAM: &str = "confirm";

/// `DELETE tailnetRoutes.https` without the confirm flag while the address is in use: 409 with who would disconnect.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TailnetConfirmRequired {
    pub code: TailnetErrorCode,
    pub message: String,
    /// Plain names of what reaches the daemon through the address ("Tailscale-mode boxes", "2 paired machines").
    pub users: Vec<String>,
}
