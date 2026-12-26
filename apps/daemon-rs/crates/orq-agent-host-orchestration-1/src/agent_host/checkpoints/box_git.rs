//! Port of apps/daemon/src/agent-host/checkpoints/box-git.ts
//!
//! Checkpoints: the git runner for a repository in a box (spec 2026-10-19 §8.5): the same bounded runner (`git.rs`: permits, timeouts,
//! output caps, transient retries), with each git child started in the box through `orq-agent` and the capture's few file operations
//! sent there too. The hidden refs therefore live in the box's repository, beside its checkout.
//!
//! Paths: the service names the HOST path of the project (identical in a POSIX box); a path git itself printed (the common dir, a temp
//! index) is already a box path. An absolute POSIX path is mapped with `host_to_box_path`; anything else is the box's own.
use super::git::GitRunner;
use orq_boxes_1::boxes::contracts::BoxConnection;
use std::rc::Rc;

/// What [`create_box_git_runner`] runs git in.
#[derive(Clone)]
pub struct BoxGitRunnerInput {
    pub connection: Rc<dyn BoxConnection>,
    /// The box's login PATH (`boxes/box_tools.rs`), in the box's syntax.
    pub path: String,
}

/// A [`GitRunner`] whose repositories are in the box.
pub fn create_box_git_runner(input: BoxGitRunnerInput) -> Rc<dyn GitRunner> {
    todo!()
}
