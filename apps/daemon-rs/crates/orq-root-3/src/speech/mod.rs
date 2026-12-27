//! `src/speech/`: dictation. The model runs in a child of this binary ([`worker::SPEECH_WORKER_COMMAND`]).
pub mod audio;
pub mod engine;
pub mod models;
pub mod socket;
pub mod worker;
