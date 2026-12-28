//! Port of packages/api/src/self-update.ts
//!
//! Self-update of a VPS install (spec docs/superpowers/specs/2026-11-13-self-update-design.md).
//!
//! The daemon compares the commit it runs with the head of its checkout's `origin` branch on GitHub (at boot and hourly) and reports
//! it at `GET /api/self-update`. `POST /api/self-update` asks the host's root `orquester-update.service` (started by a systemd path
//! unit) to run the deploy's update cycle; that service records its run in a status file the daemon reads back as `run`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// TS `selfUpdateRoutes`.
pub mod self_update_routes {
    /// GET: `SelfUpdateStatusResponse`. POST: start an update: 202 `SelfUpdateStartResponse`, 409 when busy or unavailable.
    pub const STATUS: &str = "/api/self-update";
    /// POST: compare with the branch head on GitHub now (the hourly check, early): `SelfUpdateStatusResponse` after it.
    pub const CHECK: &str = "/api/self-update/check";
}

rt::string_enum! {
    pub enum SelfUpdateRunState {
        Running = "running",
        Succeeded = "succeeded",
        Failed = "failed",
        Reverted = "reverted",
    }
}
default_is!(SelfUpdateRunState::Running);

/// The host updater's last run, as its status file records it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelfUpdateRun {
    pub state: SelfUpdateRunState,
    /// The commit the run started from (full sha); null when the updater could not read it.
    pub from: Option<String>,
    /// ISO time the run started.
    pub started_at: String,
    /// ISO time the run ended; absent while `running`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// `remote-update.sh`'s exit code: 0 succeeded, 3 reverted to the previous release, other failed.
    #[serde(with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// While `running`: GitHub is still building this version's daemon, and the updater waits for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub waiting_for_build: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelfUpdateStatusResponse {
    /// The commit the daemon runs (full sha); null when unknown.
    pub current: Option<String>,
    /// The branch the install tracks and is compared with.
    pub branch: String,
    /// `owner/name` of the checkout's GitHub origin; null when origin is not on GitHub or unreadable.
    pub repo: Option<String>,
    /// The branch head's commit at the last successful check; null before one.
    pub latest: Option<String>,
    /// How many commits `current` is behind `latest`; 0 when up to date, ahead, diverged or unknown.
    #[serde(with = "rt::serde_ext::int")]
    pub behind_by: i64,
    /// ISO time of the last successful check; null before one.
    pub checked_at: Option<String>,
    /// Why the last check failed (or cannot run); null after a successful one.
    pub error: Option<String>,
    /// Whether this install can update itself (the host has the update units installed).
    pub can_update: bool,
    /// The host updater's last run; null when it never ran or the install cannot update itself.
    pub run: Option<SelfUpdateRun>,
    /// An update request has waited minutes without the host updater taking it (its path unit is not active): nothing will
    /// run until that is fixed. A new POST replaces the stuck request.
    pub request_stalled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelfUpdateStartResponse {
    pub started: bool,
    /// When the daemon made the request (ISO, the server's clock: the updater's `startedAt` uses the same clock): the run
    /// with `startedAt` at or after it (to the second) is this request's.
    pub requested_at: String,
}

rt::string_enum! {
    /// Refusal codes of `POST /api/self-update` (409, [`SelfUpdateRefusal`]).
    pub enum SelfUpdateErrorCode { SelfUpdateBusy = "SELF_UPDATE_BUSY", SelfUpdateUnavailable = "SELF_UPDATE_UNAVAILABLE" }
}
default_is!(SelfUpdateErrorCode::SelfUpdateBusy);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SelfUpdateRefusal {
    pub code: SelfUpdateErrorCode,
    pub message: String,
    /// BUSY only: when the update in the way began (ISO, the server's clock): the running run's `startedAt`, or the pending
    /// request's time: to follow it like a [`SelfUpdateStartResponse`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<String>,
}

/// A status-file record as a [`SelfUpdateRun`], or null when it is not one (unknown state, no start time). Tolerant of extra
/// fields an other updater version may write; a malformed optional field is dropped rather than failing the record.
pub fn parse_self_update_run(value: &Value) -> Option<SelfUpdateRun> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let state = text("state").and_then(SelfUpdateRunState::from_name)?;
    let started_at = text("startedAt").filter(|at| !at.is_empty())?;
    let sha = rt::re!(r"^[0-9a-f]{40}$");
    Some(SelfUpdateRun {
        state,
        from: text("from").filter(|from| sha.test(from)).map(str::to_owned),
        started_at: started_at.to_owned(),
        finished_at: text("finishedAt").filter(|at| !at.is_empty()).map(str::to_owned),
        exit_code: record.get("exitCode").and_then(Value::as_f64).filter(|code| code.fract() == 0.0).map(|code| code as i64),
        waiting_for_build: state == SelfUpdateRunState::Running && record.get("waitingForBuild") == Some(&Value::Bool(true)),
    })
}

#[cfg(test)]
#[path = "self_update_test.rs"]
mod self_update_test;
