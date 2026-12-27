//! `src/session-profiles/`: preparing a profile for its agents (preparers, lifecycle, `manifest.json`), launching a chat with it, and the
//! service behind the REST surface.
pub mod contributions;
pub mod launch;
pub mod lifecycle;
pub mod manifest;
pub mod preparer;
pub mod preparers;
pub mod service;
