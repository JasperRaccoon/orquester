//! Port of apps/daemon/src/workflows/sandbox/sandbox.ts
//!
//! Automated workflows: the sandbox runner the code and shell blocks run through (spec §5.6, §5.8).
//!
//! `spawn()` lays the attempt out on disk and starts `runner.mjs` DETACHED (a session and process group of its own, stdio on /dev/null), so the attempt
//! survives a daemon restart and its exit is recorded on disk whether or not the daemon is up:
//!
//! ```text
//! <attemptDir>/spec.json     what to run and its limits (kind, shell, cwd, deadline, caps)
//! <attemptDir>/block.mjs     code: the user's module            (0600)
//! <attemptDir>/input.json    code: {input, nodes, trigger, run, project, secrets} (0600; the code
//!                            host deletes it the moment it has read it, the runner at the end)
//! <attemptDir>/script.sh     shell: the script, run as `bash -c` / `sh -c` (0600)
//! <attemptDir>/handle.json   {pid, starttime, attemptDir} of the runner
//! <attemptDir>/runner.json   the runner's "my SIGTERM handler is installed" marker
//! <attemptDir>/child.json    {pid, starttime} of the work (written by the runner)
//! <attemptDir>/stdout.log, stderr.log   capped copies of the work's output
//! <attemptDir>/result.json   code: the outcome (code-host.mjs)
//! <attemptDir>/exit.json     the runner's record of the end, written last
//! ```
//!
//! `wait()` works the same for a child of this daemon and for a runner adopted after a restart: it watches for exit.json, and treats a runner that is gone
//! without one as interrupted. The runner enforces the deadline itself; `wait()` only backs it up, well past the runner's own grace.
use orq_workflows_1::workflows::contracts::{Clock, WorkflowLogger};
use std::rc::Rc;
use std::sync::LazyLock;

/// `SandboxExit` plus what the runner recorded beside it (additive; the engine may ignore it): the contract's struct has those fields.
pub use orq_workflows_1::workflows::contracts::SandboxExit as SandboxExitDetail;
/// The contract's `SandboxRunner`, whose exits already carry what the runner records beside them.
pub use orq_workflows_1::workflows::contracts::SandboxRunner as DetailedSandboxRunner;

static SANDBOX_RUNNER_PATH: LazyLock<String> = LazyLock::new(|| rt::assets::path("workflows/sandbox/runner.mjs"));

/// SIGTERM → SIGKILL grace, the runner's and `kill()`'s (spec §5.6).
const SANDBOX_KILL_GRACE_MS: i64 = 5_000;
/// How far past the deadline + grace `wait()` steps in for a runner that did not.
const SANDBOX_DEADLINE_BACKSTOP_MS: i64 = 10_000;
const DEFAULT_POLL_MS: i64 = 250;
/// How long kill() waits for a runner that is still booting to install its SIGTERM handler.
const RUNNER_READY_TIMEOUT_MS: i64 = 5_000;

/// Options of [`create_sandbox_runner`].
#[derive(Clone, Default)]
pub struct SandboxRunnerOptions {
    /// `<appdir>/tmp`: the attempt's TMPDIR. Defaults to the daemon's TMPDIR, else the OS's.
    pub appdir_tmp: Option<String>,
    /// The real one by default.
    pub clock: Option<Rc<dyn Clock>>,
    pub logger: Option<Rc<dyn WorkflowLogger>>,
}

/// The sandbox runner. A started `spawn`, `wait` or `kill` runs to its end, awaited or not: its work goes through `rt::spawn`.
pub fn create_sandbox_runner(options: SandboxRunnerOptions) -> Rc<dyn DetailedSandboxRunner> {
    todo!()
}
