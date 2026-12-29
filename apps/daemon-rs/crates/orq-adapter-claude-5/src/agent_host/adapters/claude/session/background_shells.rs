//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 136-160, 916-1060): background shells' output files, tailed.
use super::ClaudeSession;
use super::super::box_launch::BoxTailSource;
use super::state::BackgroundShellTail;
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::BackgroundShellChange;
use orq_agent_host_support_1::agent_host::support::tail_file::{
    FileTail, FileTailOptions, TAIL_MAX_READ_BYTES, TAIL_MAX_TOTAL_BYTES, TailSource, resolve_tilde_path,
};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use orq_api_1::api_pkg::boxes::BoxOs;
use rt::{Promise, os, time};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How often a background shell's output file is re-read. The CLI streams that output nowhere (it writes it to a file and tells the model to
/// `Read` it), so this poll is the only way the chat can show a running command's output. 750 ms is a compromise: fast enough to read as live,
/// slow enough that a chatty command costs a handful of `stat`s a second.
pub(super) const BACKGROUND_SHELL_TAIL_INTERVAL_MS: i64 = 750;

/// A file read that has not answered in this long is treated as failed, like every other wait on a child. A stuck FUSE/NFS mount must not
/// hold the message loop, which is what the final drain awaits.
pub(super) const BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS: i64 = 5_000;

/// The final drain's bound: the per-shell cap divided by one read, plus one.
const BACKGROUND_SHELL_DRAIN_MAX_READS: i64 = (TAIL_MAX_TOTAL_BYTES + TAIL_MAX_READ_BYTES - 1) / TAIL_MAX_READ_BYTES + 1;

impl ClaudeSession {
    pub(super) fn on_background_shell(self: &Rc<Self>, change: BackgroundShellChange) {
        let (task_id, output_file) = match change {
            BackgroundShellChange::Stop { task_id } => return self.stop_background_shell(&task_id),
            BackgroundShellChange::Tail { task_id, output_file } => (task_id, output_file),
        };
        if self.closed.get() || self.background_shells.borrow().contains_key(&task_id) {
            return;
        }
        // The CLI abbreviates the path against ITS home: the box's, or the one this session launched with, not the daemon user's.
        let env = &self.options.env;
        let home = match &self.options.box_ {
            Some(box_) => box_.launch.sys().home.clone(),
            None => env.get("HOME").or_else(|| env.get("USERPROFILE")).cloned().unwrap_or_else(os::homedir),
        };
        let path = resolve_tilde_path(&self.cli_path(&output_file), &self.cli_path(&home));
        let entry = Rc::new(BackgroundShellTail {
            tail: FileTail::new(FileTailOptions { path, source: self.cli_files() }),
            timer: RefCell::default(),
            stopped: Cell::new(false),
            polling: RefCell::default(),
            draining: Cell::new(false),
        });
        self.background_shells.borrow_mut().insert(task_id.clone(), entry.clone());
        self.schedule_background_shell_poll(task_id, &entry);
    }

    /// Where the files the CLI writes are: in the box it runs in, or here.
    pub(super) fn cli_files(&self) -> Option<Rc<dyn TailSource>> {
        self.options.box_.as_ref().map(|box_| Rc::new(BoxTailSource::new(box_.launch.connection.clone())) as _)
    }

    /// A path the CLI named, with `/` separators (a Windows box takes both).
    pub(super) fn cli_path(&self, path: &str) -> String {
        let windows = self.options.box_.as_ref().is_some_and(|box_| box_.launch.sys().os == BoxOs::Win32);
        if windows { path.replace('\\', "/") } else { path.to_owned() }
    }

    fn schedule_background_shell_poll(&self, task_id: String, entry: &Rc<BackgroundShellTail>) {
        if entry.stopped.get() || entry.draining.get() || self.closed.get() {
            return;
        }
        let me = self.me.clone();
        let timer = time::set_timeout(BACKGROUND_SHELL_TAIL_INTERVAL_MS, move || {
            if let Some(session) = me.upgrade() {
                rt::spawn(async move { session.poll_background_shell(task_id).await }).detach();
            }
        });
        entry.timer.replace(Some(timer));
    }

    async fn poll_background_shell(self: &Rc<Self>, task_id: String) {
        let entry = self.background_shells.borrow().get(&task_id).cloned();
        let Some(entry) = entry.filter(|entry| !entry.stopped.get() && !entry.draining.get() && !self.closed.get()) else { return };
        let polling = self.read_background_shell(&task_id, &entry);
        entry.polling.replace(Some(polling.clone()));
        let done = polling.clone().await;
        entry.polling.borrow_mut().take_if(|current| current.ptr_eq(&polling));
        // A drain that began meanwhile owns the rest (and the stop).
        if entry.draining.get() {
            return;
        }
        if done {
            self.stop_background_shell(&task_id);
            return;
        }
        self.schedule_background_shell_poll(task_id, &entry);
    }

    /// One bounded read, emitted as a delta. Answers "is this tail over?".
    fn read_background_shell(self: &Rc<Self>, task_id: &str, entry: &Rc<BackgroundShellTail>) -> Promise<bool> {
        let (this, task_id, entry) = (self.clone(), task_id.to_owned(), entry.clone());
        rt::spawn(async move {
            let tail = entry.tail.clone();
            let deadline = DeadlineOptions::new("claude/background-shell-tail", BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS);
            let result = match with_deadline(async move { Ok(tail.read().await) }, deadline).await {
                Ok(result) => result,
                Err(error) => {
                    let message = format!("claude: reading a background shell's output timed out: {}", error.message());
                    this.options.context.logger.warn(&message, None);
                    return true;
                }
            };
            // A tail stopped while this read was in flight (the session's end) is over: nothing of it may land after the shell's terminal rows.
            if !result.text.is_empty() && !entry.stopped.get() {
                this.emit(this.normalizer.background_shell_output(&task_id, &result.text));
            }
            result.done
        })
    }

    /// Read whatever is left before a shell's completion frame is normalised. Bounded twice: by the tail's own per-shell cap and by an explicit
    /// read count, so a file being appended to as fast as we read cannot hold the message loop open.
    pub(super) async fn drain_background_shell(self: &Rc<Self>, task_id: &str) {
        let entry = self.background_shells.borrow().get(task_id).cloned();
        let Some(entry) = entry.filter(|entry| !entry.stopped.get()) else { return };
        entry.draining.set(true);
        if let Some(timer) = entry.timer.take() {
            timer.clear();
        }
        // A poll whose read is in flight lands its bytes first, in file order, never after the completion frame this drain precedes.
        let polling = entry.polling.borrow().clone();
        if let Some(polling) = polling
            && polling.await
        {
            self.stop_background_shell(task_id);
            return;
        }
        for _ in 0..BACKGROUND_SHELL_DRAIN_MAX_READS {
            let before = entry.tail.bytes_read();
            if self.read_background_shell(task_id, &entry).await || entry.tail.bytes_read() == before {
                break;
            }
        }
        self.stop_background_shell(task_id);
    }

    fn stop_background_shell(&self, task_id: &str) {
        let Some(entry) = self.background_shells.borrow_mut().shift_remove(task_id) else { return };
        entry.stopped.set(true);
        if let Some(timer) = entry.timer.take() {
            timer.clear();
        }
    }

    pub(super) fn stop_all_background_shells(&self) {
        let task_ids: Vec<String> = self.background_shells.borrow().keys().cloned().collect();
        for task_id in task_ids {
            self.stop_background_shell(&task_id);
        }
    }
}
