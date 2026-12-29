//! Port of apps/daemon/src/agent-host/orchestration/launch-profile.ts
//!
//! The refresh of a profile thread's launch before every provider-session start
//! (`daemon_routes_for_host::THREAD_LAUNCH_PROFILE`).
//!
//! The daemon answers the profile's CURRENT prepared version and the launch fields its agent's contribution derives from it, so an edited
//! profile applies at the next start (resume, crash restart, a host restart's rehydrate) and a version the daemon's GC removed never
//! fails one. The orchestrator rewrites `launch.json` from the answer before it starts the session.
//!
//! [`create_daemon_launch_profile_client`] never fails and never hangs: an unreachable daemon, a 5xx, a timeout, an unreadable answer or a
//! daemon that predates the route (its generic 404) is `Unavailable`, and the orchestrator then launches from the persisted profile only
//! if its manifest still validates (and appends a `runtime.warning` row saying so: an edit made since that version does not apply to this
//! start), never Global.
use crate::agent_host::ingestion::text_boundary::head_of_text;
use super::launch_config::{parse_host_thread_profile, parse_thread_launch_config};
use orq_agent_host_support_1::agent_host::daemon_request::{DaemonAnswer, DaemonRequest, post_to_daemon};
use orq_agent_host_support_1::agent_host::host_protocol::{
    HostThreadProfileFallback, ThreadLaunchProfileRequest, ThreadLaunchProfileResponse, daemon_routes_for_host,
};
use rt::{LocalBoxFuture, str16};
use serde_json::{Value, json};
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
    let value = value.as_object()?;
    let profile = match value.get("profile")? {
        Value::Null => None,
        profile => Some(parse_host_thread_profile(profile)?),
    };
    let field = |key: &str| value.get(key);
    let fields = parse_thread_launch_config(&json!({
        "launchEnv": field("launchEnv"),
        "unsetEnv": field("unsetEnv"),
        "homePath": field("homePath"),
        "serverPool": field("serverPool"),
    }))
    .unwrap_or_default();
    let fallback = field("fallback").and_then(|fallback| {
        let notice = fallback.get("notice")?.as_str().filter(|notice| !notice.is_empty())?;
        Some(HostThreadProfileFallback {
            previous_profile_id: fallback.get("previousProfileId")?.as_str()?.to_owned(),
            notice: head_of_text(notice, 500).into_owned(),
        })
    });
    Some(ThreadLaunchProfileResponse {
        profile,
        launch_env: fields.launch_env,
        unset_env: fields.unset_env,
        home_path: fields.home_path,
        server_pool: fields.server_pool,
        fallback,
    })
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

fn unavailable(reason: impl Into<String>) -> LaunchProfileAnswer {
    LaunchProfileAnswer::Unavailable { reason: reason.into() }
}

fn answer_of(answer: DaemonAnswer) -> LaunchProfileAnswer {
    let (status, body) = match answer {
        DaemonAnswer::Answer { status, body } => (status, body),
        DaemonAnswer::TooLarge => return unavailable("the daemon's answer was too large"),
        DaemonAnswer::CutOff => return unavailable("the daemon's answer was cut off"),
        DaemonAnswer::Timeout => return unavailable("the daemon did not answer in time"),
        DaemonAnswer::Aborted => return unavailable("the call was given up"),
        DaemonAnswer::Unreachable { message } => return unavailable(message),
    };
    if status == 200 {
        return match parse_launch_profile_response(&body) {
            Some(launch) => LaunchProfileAnswer::Launch { launch },
            None => unavailable("the daemon's answer did not read"),
        };
    }
    let string = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_owned);
    // A refusal names its code; a 404 without one is a daemon that predates the route.
    if (400..500).contains(&status)
        && status != 401
        && let (Some(code), Some(message)) = (string("code"), string("message"))
    {
        return LaunchProfileAnswer::Refused { code, message };
    }
    unavailable(format!("the daemon answered {status}"))
}

/// `POST daemon_routes_for_host::THREAD_LAUNCH_PROFILE` with the host's bearer. Never fails.
pub fn create_daemon_launch_profile_client(options: DaemonLaunchProfileClientOptions) -> FetchLaunchProfile {
    Rc::new(move |thread_id, profile_id, context| {
        let answer = post_to_daemon(DaemonRequest {
            socket_path: (options.socket_path)(),
            token: &options.token,
            path: daemon_routes_for_host::THREAD_LAUNCH_PROFILE,
            payload: &ThreadLaunchProfileRequest {
                thread_id: thread_id.to_owned(),
                profile_id: profile_id.to_owned(),
                account_id: context.map(|context| context.account_id),
            },
            max_bytes: MAX_RESPONSE_BYTES,
            timeout_ms: Some(options.timeout_ms.unwrap_or(LAUNCH_PROFILE_TIMEOUT_MS)),
            signal: None,
        });
        Box::pin(async move { answer_of(answer.await) })
    })
}

#[cfg(test)]
#[path = "launch_profile_test.rs"]
mod launch_profile_test;
