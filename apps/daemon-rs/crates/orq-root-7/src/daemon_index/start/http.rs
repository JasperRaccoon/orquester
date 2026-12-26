//! The external HTTP transport: opt-in and hot-reloadable. Changing its config (password, host, port, enabled) restarts THIS transport
//! only; the daemon, the sessions and the unix transport keep running, and connected clients reconnect.
use crate::daemon_index::{CreateServerOptions, ResolvedPaths, ServerMode, Services, create_server};
use fastify::{Fastify, LogStream};
use orq_api_5::api_pkg::connection::{DAEMON_EVENTS_CHANNEL, DAEMON_STOPPING_EVENT, DaemonStoppingPayload, DaemonStoppingReason};
use orq_boxes_service_1::boxes::tailscale::local::DaemonHttpAddress;
use orq_config_3::config_pkg::{ClientConfig, DaemonConfig};
use orq_root_3::broadcaster::Broadcaster;
use rt::json::to_value;
use rt::{Error, Result, console};
use std::cell::RefCell;
use std::rc::Rc;

pub(super) struct HttpTransport {
    pub config: Rc<RefCell<DaemonConfig>>,
    pub resolved: Rc<ResolvedPaths>,
    pub client_config: Rc<ClientConfig>,
    pub log_stream: LogStream,
    pub services: Rc<Services>,
    pub serve_web: Option<String>,
    pub web_fallback: Option<String>,
    /// Where the transport actually listens; `None` while it does not.
    pub listening: Rc<RefCell<Option<DaemonHttpAddress>>>,
    pub server: RefCell<Option<Fastify>>,
}

impl HttpTransport {
    pub async fn start(&self) -> Result<()> {
        if !self.config.borrow().transports.http.enabled {
            return Ok(());
        }
        let app = create_server(
            self.config.clone(),
            self.resolved.clone(),
            self.client_config.clone(),
            self.log_stream.clone(),
            self.services.clone(),
            CreateServerOptions {
                auth_required: true,
                mode: ServerMode::Remote,
                serve_web: self.serve_web.clone(),
                web_fallback: self.web_fallback.clone(),
            },
        );
        let (host, port) = self.address();
        app.listen((listen_port(port)?, host.as_str())).await?;
        *self.server.borrow_mut() = Some(app.clone());
        // Tailnet: the address actually bound (the serve route must point at it).
        let (host, port) = self.address();
        let bound = match app.server().address_info() {
            Some(bound) => bound.port,
            None => listen_port(port)?,
        };
        *self.listening.borrow_mut() = Some(DaemonHttpAddress { host: host.clone(), port: bound });
        let web = match (&self.serve_web, &self.web_fallback) {
            (Some(_), Some(fallback)) => format!(" (+web, missing assets from {fallback})"),
            (Some(_), None) => " (+web)".to_owned(),
            (None, _) => String::new(),
        };
        console::log(&format!("http transport on {host}:{port}{web}"));
        Ok(())
    }

    pub async fn stop(&self) {
        let server = self.server.borrow_mut().take();
        if let Some(server) = server {
            *self.listening.borrow_mut() = None;
            close_now(&server).await;
        }
    }

    /// The configured host and port, as they are now.
    fn address(&self) -> (String, i64) {
        let config = self.config.borrow();
        (config.transports.http.host.clone(), config.transports.http.port)
    }
}

/// `close()` waits for open connections to end first and long-lived WebSocket clients would hold it open: drop them so it resolves
/// promptly (clients reconnect).
pub(super) async fn close_now(app: &Fastify) {
    let closed = app.close();
    app.server().close_all_connections();
    let _ = closed.await;
}

/// Tell every client why its connection is about to drop.
pub(super) fn publish_daemon_stopping(broadcaster: &Broadcaster, reason: DaemonStoppingReason) {
    broadcaster.publish(DAEMON_EVENTS_CHANNEL, DAEMON_STOPPING_EVENT, to_value(&DaemonStoppingPayload { reason }));
}

/// The port as the socket takes it, or what Node throws for one out of range.
fn listen_port(port: i64) -> Result<u16> {
    u16::try_from(port).map_err(|_| {
        Error::range_error(format!("options.port should be >= 0 and < 65536. Received type number ({port}).")).with_code("ERR_SOCKET_BAD_PORT")
    })
}
