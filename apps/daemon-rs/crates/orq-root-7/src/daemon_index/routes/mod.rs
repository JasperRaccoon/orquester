//! The API of one app, one file per area. Each `register` declares its area's routes, in `create_server`'s order.
#![allow(dead_code)] // until `create_server`'s body calls them
use fastify::{Payload, Reply};
use rt::{Error, Result};

pub(super) mod agent_accounts;
pub(super) mod browsers;
pub(super) mod config;
pub(super) mod files;
pub(super) mod git;
pub(super) mod git_accounts;
pub(super) mod library;
pub(super) mod projects;
pub(super) mod sessions;
pub(super) mod streams;
pub(super) mod system;
pub(super) mod web;

/// Answer an error of a git route: a sandbox escape is 403 FS_FORBIDDEN, a `GitError` its status and code (GIT_ERROR without one),
/// anything else 500 GIT_ERROR.
pub(super) fn git_error(reply: &Reply, error: &Error) -> Result<Payload> {
    let _ = (reply, error);
    todo!()
}
