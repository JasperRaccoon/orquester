//! What both groups of `create_server` tests start from: the default config with a password, the two transports and a session summary.
use orq_api_5::api_pkg::SessionSummary;
use orq_config_3::config_pkg::{DaemonConfig, create_default_daemon_config};
use orq_root_7::daemon_index::{CreateServerOptions, ServerMode};
use rt::env::Env;
use rt::json::{Value, from_value};

pub const USERNAME: &str = "admin";
/// Only a session token authenticates; the hash just turns remote auth on.
pub const PASSWORD_HASH: &str = "$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa";

pub const LOCAL: CreateServerOptions = CreateServerOptions::new(false, ServerMode::Local);
pub const REMOTE: CreateServerOptions = CreateServerOptions::new(true, ServerMode::Remote);

/// The default config with a username and a password hash.
pub fn config() -> DaemonConfig {
    let mut config = create_default_daemon_config(&Env::default()).unwrap();
    config.transports.http.username = USERNAME.to_owned();
    config.transports.http.password_hash = Some(PASSWORD_HASH.to_owned());
    config
}

/// A session summary: `fields` over a running terminal.
pub fn session(fields: Value) -> SessionSummary {
    let mut summary = serde_json::json!({
        "id": "s", "kind": "shell", "refId": "sh", "title": "", "projectPath": "", "cwd": "", "cols": 0, "rows": 0,
        "status": "running", "order": 0, "createdAt": ""
    });
    summary.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    from_value(summary).unwrap()
}
