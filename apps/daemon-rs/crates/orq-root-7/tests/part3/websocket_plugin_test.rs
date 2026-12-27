//! Port of apps/daemon/src/websocket-plugin.test.ts
use async_trait::async_trait;
use fastify::Fastify;
use orq_auth_1::auth::testing::test_auth_sessions;
use orq_config_3::config_pkg::{create_default_client_config, create_default_daemon_config};
use orq_devices_3::devices::service::DeviceService;
use orq_devices_hosts_4::devices::wiring::DaemonDevices;
use orq_devices_hosts_4::devices::ws_routes::AuthorizeDeviceSocket;
use orq_root_7::daemon_index::{CreateServerOptions, ResolvedPaths, ServerMode, Services, create_server};
use rt::Promise;
use rt::env::Env;
use rt::events::Subscription;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const TOO_MANY: &str = "MaxListenersExceededWarning";

/// Twelve child contexts, as a populated daemon has them: a plugin hook added after them exceeds Node's listener limit.
fn twelve_scopes(app: &Fastify) {
    for route in 0..12 {
        let _ = app.register(move |scope| async move {
            scope.get(&format!("/device-fixture/{route}"), |_, _| async { Ok(json!({})) });
            Ok(())
        });
    }
}

struct FixtureDevices;
#[async_trait(?Send)]
impl DaemonDevices for FixtureDevices {
    fn service(&self) -> Option<Rc<DeviceService>> {
        None
    }
    async fn start(&self) {}
    async fn stop(&self) {}
    fn chat_closed(&self, _: &str) {}
    fn tools_available(&self) -> bool {
        false
    }
    fn on_tools_change(&self, _: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| {})
    }
    fn settled(&self) -> Promise<()> {
        Promise::resolved(())
    }
    fn register_routes(&self, app: &Fastify) {
        twelve_scopes(app);
    }
    async fn register_ws_routes(&self, _: &Fastify, _: AuthorizeDeviceSocket) -> rt::Result<()> {
        Ok(())
    }
}

/// The names of the process warnings that closing `app` gives.
async fn warnings_of_closing(app: &Fastify) -> Vec<String> {
    app.ready().await.unwrap();
    let warnings = Rc::new(RefCell::new(Vec::new()));
    let heard = warnings.clone();
    let listening = rt::process::on_warning(move |warning| heard.borrow_mut().push(warning.name().to_string()));
    let closed = app.close().await;
    rt::promise::tick().await;
    listening.off();
    closed.unwrap();
    warnings.take()
}

/// shutting the app down leaves no WebSocketServer listener warning
///
/// The WebSocket plugin's preClose hook closes its WebSocketServer. Fastify copies a hook added after child contexts exist onto each of
/// them, so a plugin registered late closed the server once per child (one `close` listener each): past ten, a
/// MaxListenersExceededWarning at every daemon shutdown. Registered before any child context, it closes it once.
#[rt::test]
async fn shutting_the_app_down_leaves_no_web_socket_server_listener_warning() {
    let services =
        Services { auth_sessions: Some(test_auth_sessions().await.auth_sessions), devices: Some(Rc::new(FixtureDevices)), ..Services::default() };
    let resolved = ResolvedPaths {
        daemon_dir: "/tmp".into(),
        workspaces_dir: RefCell::new("/tmp".into()),
        workspaces_meta_file: "/tmp/workspaces.json".into(),
        fs_root: RefCell::new("/tmp".into()),
        ..ResolvedPaths::default()
    };
    let app = create_server(
        Rc::new(RefCell::new(create_default_daemon_config(&Env::default()).unwrap())),
        Rc::new(resolved),
        Rc::new(create_default_client_config("/tmp/daemon.sock").unwrap()),
        Rc::new(|_| {}),
        Rc::new(services),
        CreateServerOptions::new(true, ServerMode::Remote),
    );
    let warnings = warnings_of_closing(&app).await;
    assert!(!warnings.iter().any(|name| name == TOO_MANY), "{warnings:?}");
}

/// What the test above looks for does show here: the same scopes, with the plugin registered after them.
#[rt::test]
async fn a_plugin_registered_after_its_child_contexts_does_warn() {
    let app = Fastify::default();
    twelve_scopes(&app);
    let _ = app.register_websocket();
    assert_eq!(warnings_of_closing(&app).await, [TOO_MANY]);
}
