//! Port of apps/daemon/src/speech/worker.ts
//!
//! Adapted from T3 Code's native speech worker (MIT), see LICENSE-T3Code. The native library lives only in this killable child,
//! never in the daemon.
//!
//! TS forks this module with an IPC channel; here it is the subcommand [`SPEECH_WORKER_COMMAND`] of the daemon's own binary, over a
//! duplex pipe at fd 3 (stdin, stdout and stderr ignored).
use orq_api_5::api_pkg::SpeechOptions;

/// The `orquester-daemon` subcommand that runs [`run_speech_worker`].
pub const SPEECH_WORKER_COMMAND: &str = "speech-worker";

/// What the engine asks of the worker, one at a time.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerRequest {
    Load {
        path: String,
        vad_path: String,
        cpu_only: bool,
    },
    Start(SpeechOptions),
    Audio {
        pcm: Vec<f32>,
    },
    Finish,
}

/// The worker's `main`: answers requests on fd 3 until the daemon closes it. Then it kills its own process, because native teardown
/// during inference is unsafe.
pub async fn run_speech_worker() -> rt::Result<()> {
    todo!()
}
