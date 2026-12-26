//! Thread creation and forks (§6.1; thread lineage, spec 2026-10-14 §6) (orchestrator.ts 4745–5442).
use super::state::*;
use super::*;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadCreateFields, HostThreadProfile, HostThreadProfileFallback};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, RuntimeMode, ThreadActivityItem, ThreadForkStrategy, ThreadLineage};

/// What [`Core::create_thread_now`] creates, resolved and validated by the caller.
pub(crate) struct CreateThreadInput {
    pub adapter_id: AgentAdapterId,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    pub home: AccountHomeKind,
    pub resume_cursor: Option<Value>,
    pub lineage: Option<ThreadLineage>,
    /// The thread's Agent Profile; `None` is Global.
    pub profile: Option<HostThreadProfile>,
    /// Runs after the create commits and before the eager session starts.
    pub after_create: Option<EffectTask>,
}

impl Core {
    pub(crate) fn create_thread(self: &Rc<Self>, request: CreateHostThreadRequest) -> Promise<Result<Rc<ThreadHead>>> {
        todo!()
    }

    /// The create itself, once everything that can refuse has run (§6.1): the `thread.created` (+ a resume's `session-set`), the launch config, the
    /// binding a resume seeds, and a resume's eager session start with its history replay. Shared by create and fork: a native fork IS a create-time
    /// resume of the forked conversation.
    pub(crate) async fn create_thread_now(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request: &HostThreadCreateFields,
        input: CreateThreadInput,
    ) -> Result<Rc<ThreadHead>> {
        todo!()
    }

    /// Create `request.thread_id` as a fork of the parent, its conversation the parent's up to the fork point (`resolve_fork_cut`). The parent is only
    /// read. The adapter's native fork answers a cursor the child resumes; without one, or when it refuses, the child starts fresh and the parent's
    /// conversation waits in `fork-handoff.json` for its first message, a row saying so; nothing before the fork point is a fresh child with the lineage
    /// alone.
    pub(crate) fn fork_thread(self: &Rc<Self>, parent_thread_id: &str, request: ForkHostThreadRequest) -> Promise<Result<ForkHostThreadResponse>> {
        todo!()
    }

    /// A repeat answers the child it made; one in flight is waited for; `confirm_only` never creates.
    pub(crate) async fn fork_thread_counted(
        self: &Rc<Self>,
        parent_thread_id: &str,
        request: ForkHostThreadRequest,
        thread_id: &str,
    ) -> Result<ForkHostThreadResponse> {
        todo!()
    }

    /// The parent loaded (another host's read in place), then [`Self::fork_from_parent`].
    pub(crate) async fn fork_thread_now(
        self: &Rc<Self>,
        parent_thread_id: &str,
        request: ForkHostThreadRequest,
        thread_id: &str,
    ) -> Result<ForkHostThreadResponse> {
        todo!()
    }

    pub(crate) async fn fork_from_parent(
        self: &Rc<Self>,
        parent: &Rc<ThreadRuntime>,
        parent_head: Rc<ThreadHead>,
        adapter_id: AgentAdapterId,
        request: ForkHostThreadRequest,
        thread_id: &str,
    ) -> Result<ForkHostThreadResponse> {

        todo!()
    }

    /// The child's own copies of the HTML pages, app snapshots and images the retained turns' rows show. Best effort: a failure is logged.
    pub(crate) async fn copy_retained_pages(
        self: &Rc<Self>,
        parent_thread_id: &str,
        thread_id: &str,
        activities: &[Rc<ThreadActivityItem>],
        retained_turn_ids: &[String],
    ) {
        todo!()
    }

    /// How an existing fork was carried over, for a repeat's answer.
    pub(crate) fn recorded_fork_strategy(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> ThreadForkStrategy {
        todo!()
    }
}

/// `ForkHostThreadRequest::profile_fallback`, its id and notice cut to length; `None` for a blank notice.
pub(crate) fn parse_profile_fallback(raw: Option<&HostThreadProfileFallback>) -> Option<HostThreadProfileFallback> {
    todo!()
}

/// The Agent Profile a create, fork or identity request names: `None` when it names none (create: Global; fork: the parent's; identity: the thread's own),
/// `Some(None)` for an explicit Global (fork and identity only, `allow_global`), else the profile. `profile_id` is a mirror of the profile's id and may
/// only agree with it: one alone, or a profile that does not read, would otherwise launch the thread as Global, so it is refused.
pub(crate) fn requested_profile(
    profile: Option<&Option<HostThreadProfile>>,
    profile_id: Option<&Option<String>>,
    allow_global: bool,
) -> Result<Option<Option<HostThreadProfile>>> {
    todo!()
}
