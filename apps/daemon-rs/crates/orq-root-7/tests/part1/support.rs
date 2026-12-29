//! What these tests share: one app of `create_server` over partial services, driven through `inject`. Nothing here reaches the live
//! daemon.
use fastify::{Fastify, Inject, InjectResponse, LogStream};
use orq_config_3::config_pkg::{DaemonConfig, create_default_client_config};
use orq_root_7::daemon_index::{CreateServerOptions, ResolvedPaths, Services, create_server};
use rt::json::Value;
use std::cell::RefCell;
use std::rc::Rc;

#[path = "../common/mod.rs"]
mod common;
pub use common::{FakeSessions, LOCAL, PASSWORD_HASH, REMOTE, USERNAME, call, config, session};

/// The paths of a daemon whose file sandbox is `workspaces_dir`.
pub fn resolved(daemon_dir: &str, workspaces_dir: &str) -> ResolvedPaths {
    ResolvedPaths {
        daemon_dir: daemon_dir.to_owned(),
        workspaces_dir: RefCell::new(workspaces_dir.to_owned()),
        workspaces_meta_file: format!("{daemon_dir}/workspaces.json"),
        fs_root: RefCell::new(workspaces_dir.to_owned()),
        ..ResolvedPaths::default()
    }
}

/// `createServer` over `services`, its log thrown away.
pub fn server(resolved: ResolvedPaths, services: Services, options: CreateServerOptions) -> Fastify {
    server_with(Rc::new(RefCell::new(config())), Rc::new(resolved), Rc::new(|_| {}), Rc::new(services), options)
}
/// `createServer` over parts a test shares between two apps, or reads back.
pub fn server_with(config: Rc<RefCell<DaemonConfig>>, resolved: Rc<ResolvedPaths>, log: LogStream, services: Rc<Services>, options: CreateServerOptions) -> Fastify {
    let client = create_default_client_config("/nonexistent-orquester-test/daemon.sock").unwrap();
    create_server(config, resolved, Rc::new(client), log, services, options)
}

/// `app.inject({ method, url, payload })`.
pub async fn send(app: &Fastify, method: &str, url: &str, payload: &Value) -> InjectResponse {
    app.inject(Inject::new(method, url).json(payload)).await.unwrap()
}

/// `encodeURIComponent(path)`.
pub fn q(path: &str) -> String {
    rt::uri::encode_uri_component(path)
}
