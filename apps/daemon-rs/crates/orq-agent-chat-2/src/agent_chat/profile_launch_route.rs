//! Port of apps/daemon/src/agent-chat/profile-launch-route.ts
//!
//! Agent Profiles: the daemon's socket-only route the agent host calls before every provider session start of a profile thread
//! (`daemon_routes_for_host::THREAD_LAUNCH_PROFILE`, spec 2026-10-18 §5.6, §6.5): the thread's current prepared profile and
//! launch fields, or a refusal the host fails the start with.
//!
//! Registered ONLY on the unix-socket app, never on remote HTTP, and it requires the agent host's own bearer besides (it answers
//! a thread's launch environment, which may carry credentials).
use fastify::Fastify;
use orq_agent_host_support_1::agent_host::host_protocol::ThreadLaunchProfileResponse;
use rt::LocalBoxFuture;
use rt::console::Logger;
use std::rc::Rc;

/// `(thread_id, profile_id, account_id)`; `account_id` is the host's thread's, when sent. Its errors carry a `code`.
pub type ResolveThreadLaunchProfile =
    Rc<dyn Fn(String, String, Option<String>) -> LocalBoxFuture<'static, rt::Result<ThreadLaunchProfileResponse>>>;

/// What [`register_thread_launch_profile_route`] needs.
#[derive(Clone)]
pub struct ThreadLaunchProfileRouteDeps {
    /// The request's `authorization` header: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    /// `AgentChatService::thread_launch_profile`.
    pub resolve: ResolveThreadLaunchProfile,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `POST daemon_routes_for_host::THREAD_LAUNCH_PROFILE` on the unix-socket app.
pub fn register_thread_launch_profile_route(app: &Fastify, deps: ThreadLaunchProfileRouteDeps) {
    todo!()
}
