//! What else is done to a whole thread: rename, account and profile switch, notice, delete (orchestrator.ts 5444–5833).
use super::state::*;
use super::*;

impl Core {
    pub(crate) fn update_thread(self: &Rc<Self>, thread_id: &str, input: UpdateThreadInput) -> Promise<Result<CommandReceiptResponse>> {
        todo!()
    }

    /// The switch itself, on the command queue: refused while the thread works (`identity_switch_refusal`), then `launch.json` rewritten BEFORE the new
    /// identity is recorded on the head, so a host that dies in between relaunches under the environment the head still names. An account change drops
    /// the binding's instance and keeps the cursor. Answers the receipt's `seq`.
    pub(crate) async fn apply_identity(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        request: &SetThreadIdentityRequest,
        command_id: &str,
    ) -> Result<i64> {
        todo!()
    }

    pub(crate) fn set_identity(self: &Rc<Self>, thread_id: &str, request: SetThreadIdentityRequest) -> Promise<Result<SetThreadIdentityResponse>> {

        todo!()
    }

    pub(crate) fn append_notice(self: &Rc<Self>, thread_id: &str, request: AppendThreadNoticeRequest) -> Promise<Result<CommandReceiptResponse>> {

        todo!()
    }

    /// Stops its session, writes `thread.deleted`, then frees everything of it: refs, ingestion's state, index rows, timers, its directory.
    pub(crate) fn delete_thread(self: &Rc<Self>, thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
}
