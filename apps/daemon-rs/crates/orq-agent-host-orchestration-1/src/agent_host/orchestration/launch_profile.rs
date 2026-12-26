//! Port of apps/daemon/src/agent-host/orchestration/launch-profile.ts
//!
//! The refresh of a profile thread's launch before every provider-session start (spec 2026-10-18 §5.6, §6.5;
//! `daemon_routes_for_host::THREAD_LAUNCH_PROFILE`).
//!
//! The daemon answers the profile's CURRENT prepared version and the launch fields its agent's contribution derives from it, so an edited
//! profile applies at the next start (resume, crash restart, a host restart's rehydrate) and a version the daemon's GC removed never
//! fails one. The orchestrator rewrites `launch.json` from the answer before it starts the session.
//!
//! [`create_daemon_launch_profile_client`] never fails and never hangs: an unreachable daemon, a 5xx, a timeout, an unreadable answer or a
//! daemon that predates the route (its generic 404) is `Unavailable`, and the orchestrator then launches from the persisted profile only
//! if its manifest still validates (and appends a `runtime.warning` row saying so: an edit made since that version does not apply to this
//! start), never Global.
use orq_agent_host_support_1::agent_host::host_protocol::ThreadLaunchProfileResponse;
use rt::LocalBoxFuture;
use serde_json::Value;
use std::rc::Rc;

/// What asking for a thread's launch came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchProfileAnswer {
    /// The launch to start with (already validated field-wise).
    Launch { launch: ThreadLaunchProfileResponse },
    /// The daemon refused: the start fails with `message` (never Global).
    Refused { code: String, message: String },
    /// The daemon could not be asked; `reason` is for the log.
    Unavailable { reason: String },
}

/// The third argument of [`FetchLaunchProfile`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchLaunchProfileContext {
    /// The account the thread's head names (`ThreadLaunchProfileRequest::account_id`).
    pub account_id: String,
}

/// `(thread_id, profile_id, context)`: asks the daemon for the thread's launch.
pub type FetchLaunchProfile = Rc<dyn Fn(&str, &str, Option<FetchLaunchProfileContext>) -> LocalBoxFuture<'static, LaunchProfileAnswer>>;

/// The longest a session start waits for the daemon's answer (a preparation may run first).
pub const LAUNCH_PROFILE_TIMEOUT_MS: i64 = 120_000;

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// The daemon's 200 answer, field-wise; `None` when it is not one.
pub fn parse_launch_profile_response(value: &Value) -> Option<ThreadLaunchProfileResponse> {
    todo!()
}

/// What [`create_daemon_launch_profile_client`] asks with.
#[derive(Clone)]
pub struct DaemonLaunchProfileClientOptions {
    /// Read at each request.
    pub socket_path: Rc<dyn Fn() -> String>,
    pub token: String,
    /// Default [`LAUNCH_PROFILE_TIMEOUT_MS`].
    pub timeout_ms: Option<i64>,
}

/// `POST daemon_routes_for_host::THREAD_LAUNCH_PROFILE` with the host's bearer. Never fails.
pub fn create_daemon_launch_profile_client(options: DaemonLaunchProfileClientOptions) -> FetchLaunchProfile {
    todo!()
}
