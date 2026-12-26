//! Port of apps/daemon/src/boxes/remote/exec/env.ts
//!
//! The environment of processes the daemon starts in a box: git, terminals and workflow blocks.
//!
//! A box process is never given the host's environment: `orq-agent` starts it with its OWN environment, and these helpers only add
//! to it. That is what keeps the host's `NODE_OPTIONS` preload, host PATH entries and the daemon's `ORQUESTER_*` secrets out of the
//! box.
//!
//! - Git: nothing is added. A box never holds a git hosting token: git in the box reaches the workspace account's host over SSH only,
//!   through the agent socket `orq-agent` exports as `SSH_AUTH_SOCK` (the host's restricted `ssh-agent` channel, `git_auth.rs`), with
//!   the HTTPS → SSH rewrites and pinned host keys the box setup wrote to the box user's own git config. No env overrides that config
//!   (a `GIT_SSH_COMMAND` here would replace its pinned `core.sshCommand`).
//! - `gh`: nothing is added either. `orq-agent` exports `GH_CONFIG_DIR` itself while the host brokers a GitHub login for the box
//!   (`gh_api.rs`); a `GH_TOKEN` or `GH_CONFIG_DIR` here would take `gh` away from it.
//! - [`box_tooling_env`]: a tooling plugin's per-target contribution (`BoxToolingProvisioner::contribution`), with PATH prepended to
//!   the box's own PATH and the `--require` files as the whole of `NODE_OPTIONS`.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxOs, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxToolingProvisioner, SessionToolingContribution};
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::LazyLock;

/// The name of the search-path variable a box's OS uses.
pub fn path_variable(sys: &BoxSysInfo) -> &'static str {
    if sys.os == BoxOs::Win32 { "Path" } else { "PATH" }
}

/// A read of [`box_base_path`]. TS keys a `WeakMap` by the connection.
struct BasePath {
    connection: Weak<dyn BoxConnection>,
    path: Promise<Result<String>>,
}
thread_local! {
    static BASE_PATHS: RefCell<Vec<BasePath>> = const { RefCell::new(Vec::new()) };
}

/// `orq-agent`'s own PATH in the box, read once per connection, by identity (and again after it reconnects: an updated `orq-agent`
/// may have started with another PATH). A failed read is not kept.
pub fn box_base_path(connection: &Rc<dyn BoxConnection>) -> Promise<Result<String>> {
    todo!()
}

/// An empty contribution: what a box gets when no tooling plugin applies.
pub static NO_TOOLING: LazyLock<SessionToolingContribution> = LazyLock::new(SessionToolingContribution::default);

/// The tooling contribution for a box, tolerating an absent provisioner.
pub fn tooling_for(tooling: Option<&dyn BoxToolingProvisioner>, box_id: &str) -> SessionToolingContribution {
    tooling.map_or_else(|| NO_TOOLING.clone(), |tooling| tooling.contribution(box_id))
}

/// Env for a tooling contribution in this box: its vars, PATH with its entries first (when there are any), and `NODE_OPTIONS` made
/// of its `--require` files only. Without `--require` files `NODE_OPTIONS` is left to the box.
pub async fn box_tooling_env(connection: &Rc<dyn BoxConnection>, contribution: &SessionToolingContribution) -> Result<IndexMap<String, String>> {
    todo!()
}
