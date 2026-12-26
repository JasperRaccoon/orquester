//! The provider-session lifecycle (§3.4, §4.1 lazy recovery): ensure, start, history replay, the requests the host closes itself, stop
//! (orchestrator.ts 1976–2820, 10569–10626).
use super::state::*;
use super::*;
use orq_agent_host_orchestration_3::agent_host::orchestration::session_policy::DesiredSessionShape;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, ProviderSession, ProviderSessionStatus, ThreadSessionStatus};

rt::string_enum! {
    /// What makes a thread busy for a session restart ([`Core::restart_blocker`]).
    pub(crate) enum RestartBlocker { Turn = "turn", Request = "request", Background = "background", Goal = "goal" }
}

impl Core {
    /// The session the thread should have now.
    pub(crate) fn desired_shape_for(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        auto_compact_limits: &IndexMap<String, i64>,
    ) -> DesiredSessionShape {
        todo!()
    }

    /// One live session per thread: a resume cursor must never be advanced by two processes. Stops every other adapter's.
    pub(crate) async fn stop_stale_sessions(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, keep: AgentAdapterId) {
        todo!()
    }

    /// What makes a thread busy for a session restart, or `None` when it is idle: a turn running, an approval or question open, live subagents or
    /// monitors, a goal its provider is continuing. A restart kills all of it. The turn is read off the session alone, not `turn_is_active`: the send
    /// that asks is itself a turn on its way.
    pub(crate) fn restart_blocker(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: &ThreadHead,
        adapter: Option<&Rc<dyn AgentAdapter>>,
    ) -> Option<RestartBlocker> {
        todo!()
    }

    /// §3.4: "the check runs on the send path, not beside it". Either answers the live session or restarts it and rebinds, and only then does the caller
    /// send. Nothing else starts sessions.
    pub(crate) async fn ensure_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, options: EnsureSessionOptions) -> Result<ProviderSession> {
        todo!()
    }

    /// goals §5.3: the thread's account moved since its last session, so its goal must be carried over.
    pub(crate) fn account_moved_since_last_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, desired: &DesiredSessionShape) -> bool {
        todo!()
    }

    /// goals §5.3: the goal the thread shows, handed to every start so an adapter emits only real changes.
    pub(crate) fn known_goal_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<AgentGoal> {
        todo!()
    }

    /// The Agent Profile the thread launches with, off `launch.json`; fails when the head names one the launch config lost (never Global instead).
    pub(crate) fn launch_profile_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Result<Option<HostThreadProfile>> {
        todo!()
    }

    /// One start, with the loading screen of a resumed thread around it. Refuses a runtime this host let go of (P2.5 I4).
    pub(crate) async fn start_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>, start: SessionStart) -> Result<ProviderSession> {
        todo!()
    }

    /// Every live session's prepared dir (the one it STARTED on and the pending one in `launch.json`) and every start's in flight.
    pub(crate) fn profile_leases(self: &Rc<Self>) -> Vec<String> {
        todo!()
    }

    /// Agent Profiles (spec 2026-10-18 §5.6, §6.5): before a profile thread's session starts, ask the daemon for the profile's current prepared version
    /// and launch fields and rewrite `launch.json` with them. A deleted profile's fallback is recorded here. A refusal fails the start with its reason; a
    /// daemon that cannot be asked leaves the persisted profile, only if its manifest still validates (never Global). A Global thread asks nothing.
    pub(crate) async fn refresh_launch_profile(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &Rc<ThreadHead>) -> Result<()> {
        todo!()
    }

    /// The version gate, the profile refresh and its lease, then the start itself.
    pub(crate) async fn start_session_now(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: Rc<ThreadHead>, start: SessionStart) -> Result<ProviderSession> {
        todo!()
    }

    /// The adapter's start, the binding (written before the session is announced), the history replay, then `thread.session-set`.
    pub(crate) async fn start_profiled_session(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        head: Rc<ThreadHead>,
        start: SessionStart,
        profile: Option<HostThreadProfile>,
    ) -> Result<ProviderSession> {
        todo!()
    }

    /// Replay the provider's own history into the thread, once, for a thread that resumes from a cursor and has nothing of its own (§4.1 `read_thread`).
    /// Everything it produces is stamped historical. Its own failure is never fatal: the reason lands as one activity row.
    pub(crate) async fn project_history_if_empty(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: &Rc<dyn AgentAdapter>) -> Result<()> {
        todo!()
    }

    /// What a native fork's parent rows lend the child's replayed calls and images, whose provider history never names the app or the image. Only what the
    /// child holds a copy of.
    pub(crate) async fn forked_references(self: &Rc<Self>, head: &ThreadHead) -> ForkedReferences {
        todo!()
    }

    /// The host closed these requests itself: the adapter's own report of it is not a second row.
    pub(crate) fn remember_host_closures(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, request_ids: &[String]) {
        todo!()
    }

    /// The event reports a closure the host already wrote. Forgets the id; so does a new request that reuses it.
    pub(crate) fn repeats_host_closure(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, event: &AppendableDomainEvent) -> bool {
        todo!()
    }

    /// Cancel every pending request of the thread (`/interrupt`, `/session/stop`): the closing rows first.
    pub(crate) async fn settle_pending_requests(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }

    /// A turn ended: the blocking questions it left open can never be answered, and are dismissed. A message-mode one stays.
    pub(crate) async fn settle_stranded_questions(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, turn_id: Option<&str>) -> Result<()> {
        todo!()
    }

    /// The user ends the thread's session: requests settled, its agent's work ended, the provider process stopped, `stopped` written.
    pub(crate) async fn stop_session_internal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }
}

/// The session status the thread shows. A `ready` session with a turn start pending is `starting`, so the UI never shows idle between the restart and
/// the send.
pub(crate) fn map_session_status(status: ProviderSessionStatus, pending_turn_start: bool) -> ThreadSessionStatus {
    todo!()
}

/// A replayed history's events, each stamped before `created_at` in order, where the provider gave no time.
pub(crate) fn stamp_history_times(events: Vec<RuntimeEvent>, created_at: &str) -> Vec<RuntimeEvent> {
    todo!()
}

/// A replayed call's completion with the app its parent row named, or a replayed Codex image with its parent row's image; else as it was.
pub(crate) fn with_forked_references(event: RuntimeEvent, lent: &ForkedReferences) -> RuntimeEvent {
    todo!()
}
