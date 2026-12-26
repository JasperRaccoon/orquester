//! Port of apps/daemon/src/plugins/session-env.ts
use orq_config_3::config_pkg::append_node_require_option;
use std::cell::RefCell;

thread_local!(static PRELOAD_PATH: RefCell<Option<String>> = const { RefCell::new(None) });

/// Set by the plugins service: the host preload's absolute path while the plugin is on and the file has been written, otherwise `None`.
pub fn set_session_node_preload(path: Option<&str>) {
    PRELOAD_PATH.set(path.map(str::to_owned));
}

/// The file host sessions `--require`, or `None` when the plugin is off.
pub fn session_node_preload() -> Option<String> {
    PRELOAD_PATH.with_borrow(Clone::clone)
}

/// Append the host preload to NODE_OPTIONS, preserving the value while the plugin is off.
pub fn session_node_options(existing: Option<&str>) -> Option<String> {
    match session_node_preload() {
        None => existing.map(str::to_owned),
        Some(path) => Some(append_node_require_option(existing, &path)),
    }
}

#[cfg(test)]
#[path = "session_env_test.rs"]
mod session_env_test;
