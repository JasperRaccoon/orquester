//! Port of apps/daemon/src/agent-host/adapters/profile-manifest.ts
//!
//! Agent host: what an adapter calls to launch a profile thread (spec 2026-10-18 §6, §6.5).
//!
//! `StartSessionInput::profile` / `ForkConversationInput::profile` name the prepared directory the daemon resolved for the thread's profile,
//! agent and account. The adapter reads its own section of `<prepared_dir>/manifest.json` through [`load_profile_manifest`] and launches from it.
//!
//! A manifest that is missing, does not read, or names another profile, revision or agent FAILS the session start with a message the thread
//! shows, never a quiet Global launch (spec §2 anti-goals). A thread with no profile is Global: the answer is `None`.
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_session_profiles_3::session_profiles::manifest::{PreparedSectionFor, PreparedSections};
use rt::{Error, ErrorClass, Result};
use std::borrow::Cow;

/// A profile thread's session start that cannot launch from its prepared directory.
#[derive(Clone, Debug)]
pub struct ProfileLaunchError {
    pub message: String,
    pub cause: Option<Error>,
}
impl ProfileLaunchError {
    /// `new ProfileLaunchError(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), cause: None }
    }
    /// `new ProfileLaunchError(message, { cause })`.
    pub fn with_cause(message: impl Into<String>, cause: Error) -> Self {
        Self { message: message.into(), cause: Some(cause) }
    }
}
impl ErrorClass for ProfileLaunchError {
    fn name(&self) -> Cow<'static, str> {
        "ProfileLaunchError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn cause(&self) -> Option<Error> {
        self.cause.clone()
    }
}

/// The thread's prepared section, or `None` for a Global thread (no `profile`): `load_profile_manifest::<CodexPreparedSection>(input.profile.as_ref())`,
/// the section type naming the agent. Fails with a [`ProfileLaunchError`] (the caller lets it fail the start) when the prepared directory cannot
/// be launched from.
pub async fn load_profile_manifest<S: PreparedSectionFor>(profile: Option<&HostThreadProfile>) -> Result<Option<S>> {
    todo!()
}

/// [`load_profile_manifest`] for a caller that knows its agent only at run time (the orchestrator).
pub async fn load_profile_manifest_of(profile: Option<&HostThreadProfile>, agent: SessionProfileAgentId) -> Result<Option<PreparedSections>> {
    todo!()
}
