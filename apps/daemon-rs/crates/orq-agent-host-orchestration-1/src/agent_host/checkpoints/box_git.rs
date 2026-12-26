//! Port of apps/daemon/src/agent-host/checkpoints/box-git.ts
//!
//! Checkpoints: the git runner for a repository in a box (spec 2026-10-19 §8.5): the same bounded runner (`git.rs`: permits, timeouts,
//! output caps, transient retries), with each git child started in the box through `orq-agent` and the capture's few file operations
//! sent there too. The hidden refs therefore live in the box's repository, beside its checkout.
//!
//! Paths: the service names the HOST path of the project (identical in a POSIX box); a path git itself printed (the common dir, a temp
//! index) is already a box path. An absolute POSIX path is mapped with `host_to_box_path`; anything else is the box's own.
use super::git::{GitRunner, GitRunnerFiles, GitRunnerOptions, GitSpawn, GitSpawnInput, create_git_runner};
use crate::agent_host::boxes::remote_child::{SpawnBoxChildOptions, spawn_box_child};
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxFsRmParams, BoxFsStatParams, BoxOs, BoxPathMap, box_methods, host_to_box_path};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt};
use rt::{Env, Result};
use std::rc::Rc;

/// A path the service or git named, as the box knows it.
fn box_path(paths: &BoxPathMap, path: &str) -> Result<String> {
    if path.starts_with('/') { host_to_box_path(paths, path) } else { Ok(path.to_owned()) }
}

struct BoxFiles {
    connection: Rc<dyn BoxConnection>,
    paths: BoxPathMap,
}
#[async_trait(?Send)]
impl GitRunnerFiles for BoxFiles {
    async fn rm(&self, path: &str) -> Result<()> {
        let params = BoxFsRmParams { path: box_path(&self.paths, path)?, recursive: Some(false), force: Some(true) };
        self.connection.request(box_methods::FsRm, params, Default::default()).await
    }
    async fn exists(&self, path: &str) -> Result<bool> {
        let params = BoxFsStatParams { path: box_path(&self.paths, path)?, follow_symlinks: None };
        Ok(self.connection.request(box_methods::FsStat, params, Default::default()).await?.is_some())
    }
}

/// What [`create_box_git_runner`] runs git in.
#[derive(Clone)]
pub struct BoxGitRunnerInput {
    pub connection: Rc<dyn BoxConnection>,
    /// The box's login PATH (`boxes/box_tools.rs`), in the box's syntax.
    pub path: String,
}

/// A [`GitRunner`] whose repositories are in the box.
pub fn create_box_git_runner(input: BoxGitRunnerInput) -> Rc<dyn GitRunner> {
    let BoxGitRunnerInput { connection, path } = input;
    let path_variable = if connection.sys().os == BoxOs::Win32 { "Path" } else { "PATH" };
    let paths = connection.paths();
    let (box_, map) = (connection.clone(), paths.clone());
    let spawn: GitSpawn = Rc::new(move |GitSpawnInput { args, env, unset, cwd }| {
        let cwd = box_path(&map, &cwd)?;
        let child = spawn_box_child(SpawnBoxChildOptions { env, env_unset: unset, ..SpawnBoxChildOptions::new(box_.clone(), "git", args, cwd) });
        Ok(child.into())
    });
    create_git_runner(GitRunnerOptions {
        git_env: Env::from([(path_variable.to_owned(), path), ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned())]),
        spawn: Some(spawn),
        files: Some(Rc::new(BoxFiles { connection, paths })),
    })
}
