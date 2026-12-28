//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 2394-2646, 2963-2974): the thread as the provider holds it, and the rewind.
use super::ClaudeSession;
use orq_adapter_claude_2::agent_host::adapters::claude::workflow_history::{
    ReadWorkflowHistoryRunInput, WorkflowLaunchCall, read_workflow_history_run, workflow_launches_in,
};
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeResumeCursor;
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_adapter_claude_4::agent_host::adapters::claude::fork::{ClaudeForkRequest, claude_rewind_cursor, fork_claude_at_turn};
use orq_adapter_claude_4::agent_host::adapters::claude::goal_transcript::{LocateClaudeTranscriptInput, locate_claude_transcript};
use orq_adapter_claude_4::agent_host::adapters::claude::history::{
    ClaudeHistoryReadInput, ClaudeHistoryReader, ClaudeHistoryReaderOptions, create_claude_history_reader,
};
use orq_adapter_claude_4::agent_host::adapters::claude::rollback::{ClaudeHistoryMessage, ROLLBACK_SESSION_UNAVAILABLE, group_claude_history_turns};
use orq_agent_host_boxes_1::agent_host::adapter::RollbackTarget;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderThreadTurnSnapshot, ThreadSnapshot};
use rt::{Error, Promise, Result, json, path};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::rc::Rc;

/// What a rewind restarts from ([`ClaudeSession::plan_rollback`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeSessionRollback {
    /// The fork's; `None` when every turn went (a fresh session).
    pub cursor: Option<ClaudeResumeCursor>,
    /// The in-memory turns kept, for the restarted session's [`ClaudeSession::seed_turns`].
    pub retained_turns: Vec<ProviderThreadTurnSnapshot>,
}

impl ClaudeSession {
    /// The thread as the PROVIDER holds it.
    ///
    /// A live session has its turns in memory. A **resumed** one does not: a resume replays nothing onto the message stream, so the in-memory turns
    /// are empty while the CLI holds the whole conversation. That case reads the native transcript out-of-band and groups it into turns, which is
    /// what `project_history` then turns into a timeline.
    ///
    /// Best-effort by construction: a transcript that cannot be read answers with an empty snapshot rather than failing the read.
    pub fn read_thread(self: &Rc<Self>) -> Promise<ThreadSnapshot> {
        let this = self.clone();
        rt::spawn(async move { ThreadSnapshot { thread_id: this.thread_id.clone(), turns: this.read_turns().await } })
    }

    /// Compute the fork for a rewind to before `target`'s first removed turn and answer the cursor the restarted session must use. Fails with the
    /// refusal when the boundary cannot be established: refuse rather than guess.
    pub fn plan_rollback(self: &Rc<Self>, num_turns: i64, target: RollbackTarget) -> Promise<Result<ClaudeSessionRollback>> {
        let this = self.clone();
        rt::spawn(async move { this.plan_rewind(num_turns, target).await })
    }

    /// Seed a restarted session with the turns a rollback kept.
    pub fn seed_turns(&self, turns: &[ProviderThreadTurnSnapshot]) {
        self.normalizer.turns.borrow_mut().extend_from_slice(turns);
    }

    async fn read_turns(&self) -> Vec<ProviderThreadTurnSnapshot> {
        let turns = self.normalizer.turns.borrow().clone();
        if !turns.is_empty() {
            return turns;
        }
        // Only a RESUMED session has history the stream never showed us. A session started fresh has written nothing yet, so reading it would spawn
        // a worker for a transcript that does not exist.
        let session_id = self.resume_session_id.borrow().clone();
        let Some(session_id) = session_id.filter(|_| self.started_from_cursor) else { return Vec::new() };
        let messages = match self.history_prefetch.take() {
            Some(prefetch) if prefetch.session_id == session_id => prefetch.messages,
            _ => self.read_history_messages(&session_id),
        };
        match messages.await {
            Ok(messages) => {
                let mut turns = group_claude_history_turns(&messages);
                self.attach_workflow_history(session_id, &messages, &mut turns).await;
                turns
            }
            Err(error) => {
                let message = format!("claude: could not read the native history for thread {}", self.thread_id);
                self.options.context.logger.warn(&message, Some((&error).into()));
                Vec::new()
            }
        }
    }

    pub(super) fn read_history_messages(&self, session_id: &str) -> Promise<Result<Vec<ClaudeHistoryMessage>>> {
        let (reader, input) = (self.history_reader(), self.history_read(session_id));
        rt::spawn(async move { reader.read_messages(input).await })
    }

    fn history_read(&self, session_id: &str) -> ClaudeHistoryReadInput {
        ClaudeHistoryReadInput { session_id: session_id.to_owned(), cwd: Some(self.options.cwd.clone()) }
    }

    /// A resumed session's `Workflow` runs: what the CLI wrote beside the transcript, read now and carried into each launch's turn as one item
    /// (`workflow_history.rs`), so the projection can rebuild the run's roster and its agents' drill-ins. Best effort: a run it cannot read keeps
    /// only its call.
    async fn attach_workflow_history(&self, session_id: String, messages: &[ClaudeHistoryMessage], turns: &mut [ProviderThreadTurnSnapshot]) {
        let launches = workflow_launches_in(messages.iter().filter_map(|row| row.message.as_ref()));
        if launches.is_empty() {
            return;
        }
        let config_dir = claude_config_dir(&self.options.env);
        let locate = LocateClaudeTranscriptInput { config_dir: config_dir.clone(), cwd: self.options.cwd.clone(), session_id };
        let Some(transcript) = locate_claude_transcript(&locate).await else { return };
        let session_dir = transcript.strip_suffix(".jsonl").unwrap_or(&transcript);
        for WorkflowLaunchCall { tool_use_id, launch } in launches {
            let turn = turns.iter_mut().find(|turn| turn.items.iter().any(|item| launches_workflow(item, &tool_use_id)));
            let Some(turn) = turn else { continue };
            let run = read_workflow_history_run(ReadWorkflowHistoryRunInput {
                projects_dir: path::join(&[&config_dir, "projects"]),
                session_dir: session_dir.to_owned(),
                tool_use_id,
                launch,
            });
            turn.items.push(json::to_value(&run.await));
        }
    }

    /// The host's `num_turns` is counted over its own fold, and that is not the list this session's boundaries
    /// count: a transcript resumed from the CLI has history turns no cursor recorded, and a compaction writes rows shaped like turn starts that the
    /// host never counted. A count-based cut would land on the wrong turn WITHOUT refusing, so the id decides and a disagreeing count is only
    /// logged.
    ///
    /// The ids are the fold's turn ids, which for Claude are transcript uuids (a live turn's is the user message's uuid `send_turn` stamps, a
    /// history turn's is its human row's uuid) until a fork rewrites them; the recorded pairs (`ClaudeNormalizer::turn_boundaries`) are what still
    /// resolve them then, and every fork re-pairs the turns it keeps (`remap_claude_fork_turn_boundaries`).
    async fn plan_rewind(&self, num_turns: i64, target: RollbackTarget) -> Result<ClaudeSessionRollback> {
        let session_id = self.resume_session_id.borrow().clone();
        let session_id = session_id.ok_or_else(|| Error::new(ROLLBACK_SESSION_UNAVAILABLE))?;
        let request = ClaudeForkRequest {
            session_id,
            cwd: self.options.cwd.clone(),
            resume_session_at: None,
            boundaries: self.normalizer.turn_boundaries.borrow().clone(),
            first_removed_turn_id: Some(target.first_removed_turn_id.clone()),
            preserved_uuids: self.normalizer.preserved_message_uuids(),
        };
        let fork = fork_claude_at_turn(&*self.history_reader(), &request).await?;
        if fork.dropped_turn_ids.len() as i64 != num_turns {
            let message = format!(
                "claude: the rewind of thread {} cuts at turn {}, which drops {} turn(s) of the native history; the host counted {num_turns}. The id wins.",
                self.thread_id,
                target.first_removed_turn_id,
                fork.dropped_turn_ids.len()
            );
            let detail = json!({ "droppedHere": fork.dropped_turn_ids, "droppedByHost": target.dropped_turn_ids });
            self.options.context.logger.debug(&message, Some(detail.into()));
        }
        let retained_ids: HashSet<&str> = fork.retained.iter().map(|boundary| boundary.turn_id.as_str()).collect();
        Ok(ClaudeSessionRollback {
            cursor: claude_rewind_cursor(&self.thread_id, &fork),
            retained_turns: self.normalizer.turns.borrow().iter().filter(|turn| retained_ids.contains(turn.id.as_str())).cloned().collect(),
        })
    }

    /// The native-history reader, under this thread's own config dir.
    fn history_reader(&self) -> Rc<dyn ClaudeHistoryReader> {
        let deps = &self.options.deps;
        create_claude_history_reader(ClaudeHistoryReaderOptions {
            env: self.options.env.clone(),
            cwd: self.options.cwd.clone(),
            host_config_dir: deps.host_config_dir.clone(),
            spawn: Some(deps.spawn.clone()),
            node_path: Some(deps.node_path.clone()),
        })
    }
}

/// Whether a transcript row holds the `Workflow` call `tool_use_id`.
fn launches_workflow(item: &Value, tool_use_id: &str) -> bool {
    let content = json::get_array(item, &["message", "content"]);
    content.is_some_and(|content| {
        content.iter().any(|block| json::get_str(block, &["type"]) == Some("tool_use") && json::get_str(block, &["id"]) == Some(tool_use_id))
    })
}
