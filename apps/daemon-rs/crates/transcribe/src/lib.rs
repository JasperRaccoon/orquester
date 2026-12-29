//! The npm package `transcribe-cpp` 0.6.0 as the daemon's speech worker uses it: transcription (whole
//! clips and streams) and voice activity detection, over the native library the package ships.
//!
//! ```text
//! let model = TranscribeModel::load(path, ModelOptions { backend: Some(Backend::Cpu), ..Default::default() }).await?;
//! let session = model.create_session(&SessionOptions { n_threads: Some(4), ..Default::default() })?;
//! let text = session.run(&pcm, TranscribeOptions::default()).await?.transcript.text;
//! ```
//!
//! The library is loaded by the first `TranscribeModel::load` and kept; it is the one of the installed
//! `@transcribe-cpp/<platform>` package, or the file `TRANSCRIBE_LIBRARY` names. Compute runs off the
//! event loop, one call at a time per model, in the order asked. What throws in JavaScript, getters
//! included, returns `Result`; the error's `name()` is the package's class name.
//!
//! Not covered, because the daemon does not use it: the diarize, langid and turn roles, `runBatch`,
//! `tokenize`, whole-clip voice detection (`vad.run`), abort signals, vocabulary, prompts and prefixes, the family
//! extensions other than `parakeet_buffered`, a model's roles, arch, variant and `vadInfo`, backend listing and choosing
//! a device, and the log handler (the log is always silent).
mod compute;
mod errors;
mod family;
mod ffi;
mod loader;
mod model;
mod native;
mod session;
mod types;
mod vad;

pub use errors::TranscribeError;
pub use model::TranscribeModel;
pub use session::{Session, Stream};
pub use types::*;
pub use vad::VadSession;

#[cfg(test)]
#[path = "transcribe_test.rs"]
mod transcribe_test;
