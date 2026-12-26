//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 152-157, 1062-1209): workflow agents' transcripts, tailed (§4.5).
use super::ClaudeSession;
use super::background_shells::{BACKGROUND_SHELL_TAIL_INTERVAL_MS, BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS};
use super::state::{WorkflowAgentTail, WorkflowRunTails};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::WorkflowAgentChange;
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_agent_host_support_1::agent_host::support::tail_file::{FileTailOptions, JsonlFileTail};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::{Promise, fs, path, time};
use std::rc::Rc;

/// A drain of one workflow's transcripts reads at most this many chunks per agent before the frame that settles it is handled (16 MiB), so an
/// agent still writing cannot hold the message loop open.
const WORKFLOW_TAIL_DRAIN_MAX_READS: i64 = 64;

impl ClaudeSession {
    pub(super) fn on_workflow_agent(self: &Rc<Self>, change: WorkflowAgentChange) {
        let (coordinator_task_id, member_task_id, transcript_path) = match change {
            WorkflowAgentChange::Stop { coordinator_task_id } => {
                self.workflow_tails.borrow_mut().shift_remove(&coordinator_task_id);
                return;
            }
            WorkflowAgentChange::Untail { coordinator_task_id, member_task_id } => {
                if let Some(tails) = self.workflow_tails.borrow().get(&coordinator_task_id) {
                    tails.borrow_mut().retain(|_, entry| entry.member_task_id != member_task_id);
                }
                return;
            }
            WorkflowAgentChange::Tail { coordinator_task_id, member_task_id, transcript_path } => {
                (coordinator_task_id, member_task_id, transcript_path)
            }
        };
        if self.closed.get() {
            return;
        }
        // The path comes from the CLI's own tool result, and it is only ever one of its agent transcripts under this session's config dir.
        let path = path::resolve(&[&transcript_path]);
        let projects_dir = path::join(&[&claude_config_dir(&self.options.env), "projects"]);
        let logger = self.options.context.logger.clone();
        let outside = format!("claude: not tailing a workflow transcript outside {projects_dir}: {path}");
        if !path.starts_with(&format!("{projects_dir}{}", path::SEP))
            || !rt::re!(r"^agent-[A-Za-z0-9_-]+\.jsonl$").test(&path::basename(&path))
        {
            logger.warn(&outside, None);
            return;
        }
        // The lexical check above, again on real paths: `projects` may itself be a link, and nothing under it may lead out of it.
        let this = self.clone();
        rt::spawn(async move {
            let dir = path::dirname(&path);
            match futures::future::try_join(fs::realpath(&projects_dir), fs::realpath(&dir)).await {
                Ok((real_projects, real_dir)) if real_dir.starts_with(&format!("{real_projects}{}", path::SEP)) => {
                    this.register_workflow_agent(coordinator_task_id, member_task_id, path);
                }
                Ok(_) => logger.warn(&outside, None),
                Err(error) => {
                    let message = format!("claude: not tailing a workflow transcript it cannot resolve: {path}: {}", error.message());
                    logger.warn(&message, None);
                }
            }
        })
        .detach();
    }

    fn register_workflow_agent(&self, coordinator_task_id: String, member_task_id: String, path: String) {
        if self.closed.get() {
            return;
        }
        let tails = self.workflow_tails.borrow_mut().entry(coordinator_task_id).or_default().clone();
        tails
            .borrow_mut()
            .entry(path.clone())
            .or_insert_with(|| WorkflowAgentTail { member_task_id, tail: JsonlFileTail::new(FileTailOptions { path }) });
        self.schedule_workflow_tail_poll();
    }

    fn schedule_workflow_tail_poll(&self) {
        if self.workflow_tail_timer.borrow().is_some() || self.closed.get() || self.workflow_tails.borrow().is_empty() {
            return;
        }
        let me = self.me.clone();
        let timer = time::set_timeout(BACKGROUND_SHELL_TAIL_INTERVAL_MS, move || {
            let Some(session) = me.upgrade() else { return };
            session.workflow_tail_timer.take();
            rt::spawn(async move {
                session.read_workflow_tails(None, 1).await;
                session.schedule_workflow_tail_poll();
            })
            .detach();
        });
        self.workflow_tail_timer.replace(Some(timer));
    }

    /// Read every transcript of one run up to its end, before the frame that settles it.
    pub(super) fn drain_workflow_tails(self: &Rc<Self>, coordinator_task_id: &str) -> Promise<()> {
        self.read_workflow_tails(Some(coordinator_task_id.to_owned()), WORKFLOW_TAIL_DRAIN_MAX_READS)
    }

    /// Up to `max_reads` chunks of each transcript (of one run, or of all), each one's new records projected into its member's items. Serialised
    /// on `workflow_tail_work`.
    fn read_workflow_tails(self: &Rc<Self>, coordinator_task_id: Option<String>, max_reads: i64) -> Promise<()> {
        let (this, before) = (self.clone(), self.workflow_tail_work.borrow().clone());
        let work = rt::spawn(async move {
            before.await;
            let runs: Vec<WorkflowRunTails> = match coordinator_task_id {
                None => this.workflow_tails.borrow().values().cloned().collect(),
                Some(id) => this.workflow_tails.borrow().get(&id).cloned().into_iter().collect(),
            };
            for tails in runs {
                let entries: Vec<_> = tails.borrow().iter().map(|(path, entry)| (path.clone(), entry.clone())).collect();
                for (path, entry) in entries {
                    if !this.read_workflow_tail(&tails, &path, &entry, max_reads).await {
                        return;
                    }
                }
            }
        });
        self.workflow_tail_work.replace(work.clone());
        work
    }

    /// Up to `max_reads` chunks of one transcript. False when the session closed during a read: nothing more is read.
    async fn read_workflow_tail(&self, tails: &WorkflowRunTails, path: &str, entry: &WorkflowAgentTail, max_reads: i64) -> bool {
        for _ in 0..max_reads {
            if self.closed.get() {
                return true;
            }
            let before = entry.tail.bytes_read();
            let tail = entry.tail.clone();
            let deadline = DeadlineOptions::new("claude/workflow-transcript-tail", BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS);
            let result = match with_deadline(async move { Ok(tail.read().await) }, deadline).await {
                Ok(result) => result,
                Err(error) => {
                    let message = format!("claude: reading a workflow transcript timed out: {}", error.message());
                    self.options.context.logger.warn(&message, None);
                    return true;
                }
            };
            if self.closed.get() {
                return false;
            }
            if !result.records.is_empty() {
                self.emit(self.normalizer.workflow_agent_records(&entry.member_task_id, &result.records));
            }
            if result.done {
                tails.borrow_mut().shift_remove(path);
                return true;
            }
            // Not "no records": a chunk inside one long line yields none, and the drain must read on to that line's end.
            if entry.tail.bytes_read() == before {
                return true;
            }
        }
        true
    }

    pub(super) fn stop_all_workflow_tails(&self) {
        if let Some(timer) = self.workflow_tail_timer.take() {
            timer.clear();
        }
        self.workflow_tails.borrow_mut().clear();
    }
}
