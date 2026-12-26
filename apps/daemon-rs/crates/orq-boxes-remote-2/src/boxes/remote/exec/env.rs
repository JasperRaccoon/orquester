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
use crate::boxes::remote::exec::run::{BoxRunOptions, run_in_box};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxToolingProvisioner, SessionToolingContribution};
use orq_config_3::config_pkg::append_node_require_option;
use rt::events::Subscription;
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
    let cached = BASE_PATHS.with_borrow(|paths| paths.iter().find(|entry| is_link(&entry.connection, connection)).map(|entry| entry.path.clone()));
    if let Some(cached) = cached {
        return cached;
    }
    let (reading, link) = (connection.clone(), Rc::downgrade(connection));
    let pending = rt::spawn(async move {
        let options = BoxRunOptions { timeout: Some(15_000), ..Default::default() };
        let read = if reading.sys().os == BoxOs::Win32 {
            run_in_box(&*reading, "powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", "[Console]::Out.Write($env:Path)"], options).await
        } else {
            run_in_box(&*reading, "/bin/sh", &["-c", "printf %s \"$PATH\""], options).await
        };
        if read.is_err() {
            forget_base_path(&link, None);
        }
        read.map(|read| read.stdout)
    });
    if matches!(pending.peek(), Some(Err(_))) {
        return pending;
    }
    BASE_PATHS.with_borrow_mut(|paths| {
        paths.retain(|entry| entry.connection.strong_count() > 0);
        paths.push(BasePath { connection: Rc::downgrade(connection), path: pending.clone() });
    });
    let listening: Rc<RefCell<Option<Subscription>>> = Rc::default();
    let (link, read, own) = (Rc::downgrade(connection), pending.clone(), listening.clone());
    let subscription = connection.on_status(Rc::new(move |connected| {
        if !connected {
            return;
        }
        if let Some(subscription) = own.take() {
            subscription.off();
        }
        forget_base_path(&link, Some(&read));
    }));
    listening.replace(Some(subscription));
    pending
}

fn is_link(link: &Weak<dyn BoxConnection>, connection: &Rc<dyn BoxConnection>) -> bool {
    std::ptr::addr_eq(link.as_ptr(), Rc::as_ptr(connection))
}

/// `base_paths.delete(connection)`; only that `read` of it when one is given.
fn forget_base_path(connection: &Weak<dyn BoxConnection>, read: Option<&Promise<Result<String>>>) {
    BASE_PATHS.with_borrow_mut(|paths| {
        paths.retain(|entry| !std::ptr::addr_eq(entry.connection.as_ptr(), connection.as_ptr()) || read.is_some_and(|read| !entry.path.ptr_eq(read)));
    });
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
    let mut env = contribution.env.clone();
    let sys = connection.sys();
    if !contribution.path_prepend.is_empty() {
        let separator = if sys.os == BoxOs::Win32 { ";" } else { ":" };
        let base = box_base_path(connection).await?;
        let mut entries: Vec<&str> = contribution.path_prepend.iter().map(String::as_str).collect();
        if !base.is_empty() {
            entries.push(&base);
        }
        env.insert(path_variable(&sys).to_owned(), entries.join(separator));
    }
    if !contribution.node_require.is_empty() {
        let mut options: Option<String> = None;
        for file in &contribution.node_require {
            options = Some(append_node_require_option(options.as_deref(), file));
        }
        if let Some(options) = options {
            env.insert("NODE_OPTIONS".to_owned(), options);
        }
    }
    Ok(env)
}
