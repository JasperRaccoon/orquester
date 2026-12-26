//! Port of apps/daemon/src/boxes/remote/exec/sandbox.ts
//!
//! Workflow `shell` and `code` blocks in box projects.
//!
//! [`create_box_aware_sandbox_runner`] wraps the host's `SandboxRunner` (workflows/sandbox/sandbox.rs) and keeps its contract: a
//! request whose project lives in a box runs THERE, everything else goes to the host runner untouched. For a box attempt:
//!
//! - The work is a DETACHED `orq-agent` process (procId `wf-<uuid>`), so it survives a daemon restart in the box's process table, not
//!   through the host's `/proc` re-adoption. After a restart `wait()` reattaches with `attach(proc_id, offset)` from the last byte it
//!   recorded.
//! - The attempt directory stays ON THE HOST, laid out as the host runner lays it out where the executors read it:
//!   `stdout.log`/`stderr.log` (capped the same way, redacted at read time as always), `result.json`, `exit.json`, `handle.json`, plus
//!   `box.json` ({boxId, procId, nonce, offsets}) written BEFORE the process starts (persist before the side effect).
//! - Secrets reach the box only through env (shell blocks, by the user's choice) and stdin: a code block's input, secrets included,
//!   and its module source go over stdin to `box-code-host.mjs`, which writes nothing in the box; its result comes back as a
//!   nonce-tagged last line of stdout that is cut out of the kept log.
//! - The deadline and cancel are enforced from here (SIGTERM, SIGKILL after the same grace as the host runner); a box that stays away
//!   past the deadline is given up as interrupted, and its process killed when the box returns.
//! - Env: the box's own, the block's env, the workflow ids and launch marker, and the tooling contribution (git uses the box user's
//!   config and `orq-agent`'s `SSH_AUTH_SOCK`). Never the host's env.
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry, BoxToolingProvisioner};
use orq_html_preview_1::workflows::sandbox::sandbox::DetailedSandboxRunner;
use orq_workflows_1::workflows::contracts::{Clock, WorkflowLogger};
use rt::stream::Bytes;
use std::rc::Rc;

/// What [`create_box_aware_sandbox_runner`] uses: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxSandboxDeps {
    /// `locate`, `get`, `require_connected` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// `contribution` is used.
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    /// Default: the real clock.
    pub clock: Option<Rc<dyn Clock>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}
impl BoxSandboxDeps {
    /// The required ones; every other field is `None`.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>) -> Self {
        Self { registry, hub, tooling: None, clock: None, logger: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterPhase {
    Scan,
    Payload,
    Done,
}

/// Cuts the code host's result line (`\x1eORQ-RESULT:<nonce>:<base64>\n`) out of stdout. Bytes that may start the marker are held
/// until they can be told apart; [`Self::held`] says how many, so the persisted reattach offset never skips them.
pub struct ResultLineFilter {
    marker: Vec<u8>,
    max_payload_bytes: usize,
    pending: Vec<u8>,
    phase: FilterPhase,
    payload: Vec<u8>,
    /// Counted past the cap too, when nothing more is kept.
    payload_bytes: usize,
    /// The result JSON, once its line is complete.
    pub result: Option<String>,
}
impl ResultLineFilter {
    pub fn new(nonce: &str, max_payload_bytes: usize) -> Self {
        Self {
            marker: format!("\x1eORQ-RESULT:{nonce}:").into_bytes(),
            max_payload_bytes,
            pending: Vec::new(),
            phase: FilterPhase::Scan,
            payload: Vec::new(),
            payload_bytes: 0,
            result: None,
        }
    }
    /// How many of the bytes pushed are neither in the log nor done with.
    pub fn held(&self) -> usize {
        self.pending.len() + if self.phase == FilterPhase::Payload { self.marker.len() + self.payload_bytes } else { 0 }
    }
    /// The bytes of `chunk` that belong in the log.
    pub fn push(&mut self, chunk: &[u8]) -> Bytes {
        todo!()
    }
    /// End of stream: what is still held goes to the log; a result line cut short is still read.
    pub fn flush(&mut self) -> Bytes {
        todo!()
    }
}

/// The host runner, with box projects' attempts run in their box (see the module doc).
pub fn create_box_aware_sandbox_runner(host: Rc<dyn DetailedSandboxRunner>, deps: BoxSandboxDeps) -> Rc<dyn DetailedSandboxRunner> {
    todo!()
}
