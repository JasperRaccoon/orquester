//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 152-157, 1062-1209): workflow agents' transcripts, tailed.
use super::ClaudeSession;
use super::background_shells::{BACKGROUND_SHELL_TAIL_INTERVAL_MS, BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS};
use super::state::{WorkflowAgentTail, WorkflowRunTails};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::WorkflowAgentChange;
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_support_1::agent_host::support::tail_file::{FileTailOptions, JsonlFileTail};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::{Promise, fs, path, time};
use std::cell::Cell;
use std::rc::Rc;

/// A drain of one workflow's transcripts reads at most this many chunks per agent before the frame that settles it is handled (16 MiB), so an
/// agent still writing cannot hold the message loop open.
const WORKFLOW_TAIL_DRAIN_MAX_READS: i64 = 64;

impl ClaudeSession {
    pub(super) fn on_workflow_agent(self: &Rc<Self>, change: WorkflowAgentChange) {
        let (coordinator_task_id, member_task_id, transcript_path) = match change {
            WorkflowAgentChange::Stop { coordinator_task_id } => {
                let run = self.workflow_tails.borrow_mut().shift_remove(&coordinator_task_id);
                for entry in run.map(|tails| tails.take()).unwrap_or_default().into_values() {
                    self.finish_workflow_tail(entry);
                }
                return;
            }
            WorkflowAgentChange::Untail { coordinator_task_id, member_task_id } => {
                let run = self.workflow_tails.borrow().get(&coordinator_task_id).cloned();
                let Some(tails) = run else { return };
                let ended: Vec<_> = tails.borrow().values().filter(|entry| entry.member_task_id == member_task_id).cloned().collect();
                tails.borrow_mut().retain(|_, entry| entry.member_task_id != member_task_id);
                for entry in ended {
                    self.finish_workflow_tail(entry);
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
        // The path comes from the CLI's own tool result, and it is only ever one of its agent transcripts under its config dir.
        let box_ = self.options.box_.as_ref();
        let path = path::normalize(&self.cli_path(&transcript_path));
        let config_dir = claude_config_dir(box_.map_or(&self.options.env, |box_| &box_.env));
        let projects_dir = path::join(&[&self.cli_path(&config_dir), "projects"]);
        if !path.starts_with(&format!("{projects_dir}{}", path::SEP))
            || !rt::re!(r"^agent-[A-Za-z0-9_-]+\.jsonl$").test(&path::basename(&path))
        {
            self.options.context.logger.warn(&format!("claude: not tailing a workflow transcript outside {projects_dir}: {path}"), None);
            return;
        }
        let tails = self.workflow_tails.borrow_mut().entry(coordinator_task_id).or_default().clone();
        tails.borrow_mut().entry(path.clone()).or_insert_with(|| {
            Rc::new(WorkflowAgentTail {
                member_task_id,
                tail: JsonlFileTail::new(FileTailOptions { path, source: self.cli_files() }),
                // A box's files are all the box's own: nothing of this machine is behind a link there.
                inside: Cell::new(box_.is_some()),
            })
        });
        self.schedule_workflow_tail_poll();
    }

    /// An agent whose end was reported together with its start has a transcript nobody has read: it is read once, up to its end, and a call it
    /// left unanswered is closed as the agent's end closed the others.
    fn finish_workflow_tail(self: &Rc<Self>, entry: Rc<WorkflowAgentTail>) {
        if entry.tail.bytes_read() > 0 || self.closed.get() {
            return;
        }
        let this = self.clone();
        self.queue_workflow_read(async move {
            this.read_workflow_tail(&entry, WORKFLOW_TAIL_DRAIN_MAX_READS).await;
            if !this.closed.get() {
                this.emit(this.normalizer.close_workflow_agent_calls(&entry.member_task_id));
            }
        });
    }

    /// The lexical check of [`Self::on_workflow_agent`] again, on real paths: `projects` may itself be a link, and nothing under it may lead out
    /// of it. `None`: the directory is not there yet.
    async fn workflow_tail_inside(config_dir: String, path: String, logger: Rc<dyn AdapterLogger>) -> Option<bool> {
        let projects_dir = path::join(&[&config_dir, "projects"]);
        let dir = path::dirname(&path);
        let message = match futures::future::try_join(fs::realpath(&projects_dir), fs::realpath(&dir)).await {
            Ok((real_projects, real_dir)) if real_dir.starts_with(&format!("{real_projects}{}", path::SEP)) => return Some(true),
            Ok(_) => format!("claude: not tailing a workflow transcript outside {projects_dir}: {path}"),
            Err(error) if error.code() == Some("ENOENT") => return None,
            Err(error) => format!("claude: not tailing a workflow transcript it cannot resolve: {path}: {}", error.message()),
        };
        logger.warn(&message, None);
        Some(false)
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

    /// Up to `max_reads` chunks of each transcript (of one run, or of all).
    fn read_workflow_tails(self: &Rc<Self>, coordinator_task_id: Option<String>, max_reads: i64) -> Promise<()> {
        let this = self.clone();
        self.queue_workflow_read(async move {
            let runs: Vec<WorkflowRunTails> = match coordinator_task_id {
                None => this.workflow_tails.borrow().values().cloned().collect(),
                Some(id) => this.workflow_tails.borrow().get(&id).cloned().into_iter().collect(),
            };
            let mut reads = Vec::new();
            for tails in &runs {
                for (path, entry) in tails.borrow().clone() {
                    let this = &this;
                    reads.push(async move {
                        if this.read_workflow_tail(&entry, max_reads).await {
                            tails.borrow_mut().shift_remove(&path);
                        }
                    });
                }
            }
            // Side by side: a box answers each read over its link, and a drain holds the message loop.
            futures::future::join_all(reads).await;
        })
    }

    /// Serialised on `workflow_tail_work`.
    fn queue_workflow_read(&self, read: impl Future<Output = ()> + 'static) -> Promise<()> {
        let before = self.workflow_tail_work.borrow().clone();
        let work = rt::spawn(async move {
            before.await;
            read.await;
        });
        self.workflow_tail_work.replace(work.clone());
        work
    }

    /// Up to `max_reads` chunks of one transcript, its new records projected into its member's items. True when there is nothing more to read,
    /// ever.
    async fn read_workflow_tail(&self, entry: &WorkflowAgentTail, max_reads: i64) -> bool {
        let deadline = || DeadlineOptions::new("claude/workflow-transcript-tail", BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS);
        let timed_out = |error: &rt::Error| {
            let message = format!("claude: reading a workflow transcript timed out: {}", error.message());
            self.options.context.logger.warn(&message, None);
        };
        if !entry.inside.get() {
            let (config_dir, logger) = (claude_config_dir(&self.options.env), self.options.context.logger.clone());
            let inside = Self::workflow_tail_inside(config_dir, entry.tail.path.clone(), logger);
            match with_deadline(async move { Ok(inside.await) }, deadline()).await {
                Ok(Some(true)) => entry.inside.set(true),
                Ok(found) => return found.is_some(),
                Err(error) => {
                    timed_out(&error);
                    return false;
                }
            }
        }
        for _ in 0..max_reads {
            if self.closed.get() {
                return false;
            }
            let before = entry.tail.bytes_read();
            let tail = entry.tail.clone();
            let result = match with_deadline(async move { Ok(tail.read().await) }, deadline()).await {
                Ok(result) => result,
                Err(error) => {
                    timed_out(&error);
                    return false;
                }
            };
            if self.closed.get() {
                return false;
            }
            if !result.records.is_empty() {
                self.emit(self.normalizer.workflow_agent_records(&entry.member_task_id, &result.records));
            }
            if result.done {
                return true;
            }
            // Not "no records": a chunk inside one long line yields none, and the drain must read on to that line's end.
            if entry.tail.bytes_read() == before {
                return false;
            }
        }
        false
    }

    pub(super) fn stop_all_workflow_tails(&self) {
        if let Some(timer) = self.workflow_tail_timer.take() {
            timer.clear();
        }
        self.workflow_tails.borrow_mut().clear();
    }
}
