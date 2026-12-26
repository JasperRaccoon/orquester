//! What the route tests share: one app over partial services, driven through `inject`. Nothing here reaches the live daemon.
use super::{CreateServerOptions, ResolvedPaths, ServerMode, Services, create_server};
use fastify::Fastify;
use orq_config_3::config_pkg::{create_default_client_config, create_default_daemon_config};
use rt::env::Env;
use std::cell::RefCell;
use std::rc::Rc;

pub(super) const USERNAME: &str = "admin";
pub(super) const PASSWORD_HASH: &str = "$2a$12$0123456789012345678901uFAKEfakeFAKEfakeFAKEfa";

/// Every path the routes read, under `root`.
pub(super) fn resolved_under(root: &str) -> ResolvedPaths {
    ResolvedPaths {
        base_dir: root.to_owned(),
        daemon_dir: root.to_owned(),
        workspaces_meta_file: format!("{root}/workspaces.json"),
        app_config_file: format!("{root}/app.json"),
        workspaces_dir: RefCell::new(root.to_owned()),
        fs_root: RefCell::new(root.to_owned()),
        ..ResolvedPaths::default()
    }
}

/// `createServer` over `services`, with a password configured and logs thrown away.
pub(super) fn test_server(root: &str, services: Services, options: CreateServerOptions) -> Fastify {
    let mut config = create_default_daemon_config(&Env::default()).unwrap();
    config.transports.http.username = USERNAME.to_owned();
    config.transports.http.password_hash = Some(PASSWORD_HASH.to_owned());
    let client = create_default_client_config(&format!("{root}/daemon.sock")).unwrap();
    create_server(Rc::new(RefCell::new(config)), Rc::new(resolved_under(root)), Rc::new(client), Rc::new(|_| {}), Rc::new(services), options)
}

/// The remote app, bearer-gated.
pub(super) fn remote() -> CreateServerOptions {
    CreateServerOptions::new(true, ServerMode::Remote)
}
