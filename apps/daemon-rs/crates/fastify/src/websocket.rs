//! WebSocket routes: `@fastify/websocket` 10.
use crate::hooks::handler;
use crate::logger::Fields;
use crate::request::Upgrade;
use crate::{Fastify, Payload, Registration, Route, lifecycle};
use rt::events::Subscription;
use rt::http::{Server, ServerResponse};
use rt::{Error, Result, spawn};
use std::cell::RefCell;
use std::rc::Rc;
use ws::{ServerOptions, WebSocket, WebSocketServer};

/// What the plugin keeps of its app.
#[derive(Default)]
pub(crate) struct WebSockets {
    server: RefCell<Option<WebSocketServer>>,
    listener: RefCell<Option<Subscription>>,
}
impl WebSockets {
    pub fn server(&self) -> Option<WebSocketServer> {
        self.server.borrow().clone()
    }
}

impl Fastify {
    /// `app.register(websocketPlugin)`: the routes declared once it loaded, in scopes registered after it, may be
    /// WebSocket ones ([`Fastify::get_ws`]); an upgrade of any other of them is accepted and closed.
    pub fn register_websocket(&self) -> Registration {
        self.register_websocket_with(ServerOptions::default())
    }
    /// `app.register(websocketPlugin, { options })`.
    pub fn register_websocket_with(&self, options: ServerOptions) -> Registration {
        self.register_plugin("@fastify/websocket", move |app| async move { plugin(&app, options) })
    }
}

fn plugin(app: &Fastify, options: ServerOptions) -> Result<()> {
    app.decorate_request("ws");
    let wss = WebSocketServer::new(ServerOptions { no_server: true, port: None, server: None, ..options })?;
    let shared = app.shared();
    *shared.websockets.server.borrow_mut() = Some(wss.clone());
    let this = app.clone();
    let sub = app.server().on_upgrade(move |raw, socket, head| {
        // The request goes the way of any other, hooks included; its handler may take the socket.
        let res = ServerResponse::new(raw);
        match res.assign_socket(socket.clone()) {
            Ok(()) => lifecycle::dispatch(&this, raw, &res, Some(Upgrade { socket: socket.clone(), head: head.clone() })),
            Err(e) => this.log().warn_with(Fields::err(&e), "websocket upgrade failed"),
        }
    });
    *shared.websockets.listener.borrow_mut() = Some(sub);
    app.on_request(|request, _| async move {
        request.0.ws.set(request.0.upgrade.is_some());
        Ok(())
    });
    app.on_response(|request, _| async move {
        if let (true, Some(up)) = (request.ws(), &request.0.upgrade) {
            up.socket.destroy();
        }
        Ok(())
    });
    let (this, server) = (app.clone(), wss);
    app.on_route(move |route| wrap(&this, &server, route));
    app.pre_close(|app| async move {
        let sockets = &app.shared().websockets;
        let Some(server) = sockets.server() else { return Ok(()) };
        server.clients().iter().for_each(WebSocket::close);
        if let Some(sub) = sockets.listener.take() {
            sub.off();
        }
        server.close().detach();
        Ok(())
    });
    Ok(())
}
/// The upgrades of a second server are the first one's.
pub(crate) fn forward_upgrades(from: &Server, to: &Server) {
    let to = to.clone();
    from.on_upgrade(move |req, socket, head| {
        to.emit_upgrade(req, socket, head);
    });
}

/// Every route's handler comes after a look at the connection.
fn wrap(app: &Fastify, server: &WebSocketServer, route: &mut Route) -> Result<()> {
    let is_ws = route.websocket || route.ws_handler.is_some();
    if is_ws {
        if route.method == ["HEAD"] {
            if route.handler.is_none() {
                // The plugin leaves it with the WebSocket handler, which is then called with a request and a reply.
                route.handler = Some(handler(|_, _| async { Err::<Payload, _>(Error::type_error("socket.on is not a function")) }));
            }
            return Ok(());
        }
        if route.method != ["GET"] {
            return Err(Error::new("websocket handler can only be declared in GET method"));
        }
        if route.ws_handler.is_none() {
            return Err(Error::new("invalid wsHandler function"));
        }
    }
    let ws_handler = route.ws_handler.clone().filter(|_| is_ws);
    let plain = match route.handler.take() {
        Some(h) if !route.websocket => h,
        None if !route.websocket => return Ok(()),
        _ => handler(|_, reply| async move { reply.code(404).send(()) }),
    };
    let (log, server) = (app.log().clone(), server.clone());
    route.handler = Some(Rc::new(move |request, reply| {
        let Some(up) = &request.0.upgrade else { return plain(request, reply) };
        reply.hijack();
        let (rq, ws_handler, wss, log) = (request.clone(), ws_handler.clone(), server.clone(), log.clone());
        let done = server.handle_upgrade(request.raw(), &up.socket, &up.head, move |socket, raw| {
            wss.emit_connection(socket, raw);
            let errors = log.clone();
            socket.on_error(move |e| errors.error_with(e, None));
            let Some(h) = &ws_handler else {
                log.info_with(Fields::new().set("path", rq.url()), "closed incoming websocket connection for path with no websocket handler");
                return socket.close();
            };
            let (result, socket) = (h(socket.clone(), rq.clone()), socket.clone());
            spawn(async move {
                if let Err(e) = result.await {
                    rq.log().error_with(&e, None);
                    socket.terminate();
                }
            })
            .detach();
        });
        Box::pin(async move { done.map(|()| Payload::Pending) })
    }));
    Ok(())
}
