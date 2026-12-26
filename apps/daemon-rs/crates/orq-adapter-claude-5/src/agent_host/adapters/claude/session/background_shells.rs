//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 136-160, 916-1060): background shells' output files, tailed (§4.5).
use super::ClaudeSession;
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::BackgroundShellChange;
use orq_agent_host_support_1::agent_host::support::tail_file::{TAIL_MAX_READ_BYTES, TAIL_MAX_TOTAL_BYTES};
use std::rc::Rc;

/// How often a background shell's output file is re-read. The CLI streams that output nowhere (it writes it to a file and tells the model to
/// `Read` it), so this poll is the only way the chat can show a running command's output. 750 ms is a compromise: fast enough to read as live,
/// slow enough that a chatty command costs a handful of `stat`s a second.
pub(super) const BACKGROUND_SHELL_TAIL_INTERVAL_MS: i64 = 750;

/// A file read that has not answered in this long is treated as failed, like every other wait on a child (§3.1). A stuck FUSE/NFS mount must not
/// hold the message loop, which is what the final drain awaits.
pub(super) const BACKGROUND_SHELL_TAIL_READ_DEADLINE_MS: i64 = 5_000;

/// The final drain's bound: the per-shell cap divided by one read, plus one.
const BACKGROUND_SHELL_DRAIN_MAX_READS: i64 = (TAIL_MAX_TOTAL_BYTES + TAIL_MAX_READ_BYTES - 1) / TAIL_MAX_READ_BYTES + 1;

impl ClaudeSession {
    pub(super) fn on_background_shell(self: &Rc<Self>, change: BackgroundShellChange) {
        todo!()
    }
}
