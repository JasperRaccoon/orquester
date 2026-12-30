//! The event stream (`/events`), the WebSockets, the agent host's socket-only routes and, on the remote app, /mcp.
use super::{git_error, on};
use crate::daemon_index::daemon_id;
use crate::daemon_index::server::{ServerContext, ServerMode};
use crate::daemon_index::services::{AgentChatRoutes, BrowserTabs, DesktopActions, present};
use crate::stream_socket::{StreamSocketTarget, serve_stream_socket};
use async_trait::async_trait;
use fastify::{Payload, Reply};
use indexmap::IndexMap;
use orq_agent_chat_2::agent_chat::profile_launch_route::{ThreadLaunchProfileRouteDeps, register_thread_launch_profile_route};
use orq_api_5::api_pkg::speech::SPEECH_SOCKET;
use orq_api_5::api_pkg::{
    BROWSER_FRAME_TYPE_JPEG, BrowserKeyKind, BrowserNavAction, BrowserPickPayload, BrowserPointerButton, BrowserPointerKind,
    BrowserServerJsonMessage, BrowserStateMessage, BrowserTouchKind, BrowserTouchPoint, BrowserViewportMode, EVENTS_HELLO_EVENT, EventMessage,
    STREAM_SOCKET, SessionSummary,
};
use orq_auth_1::auth::throttle::client_ip;
use orq_auth_1::session_tools::route::{SessionToolRouteDeps, SessionToolThread, register_session_tools_route};
use orq_auth_1::session_tools::session_tools_refresh::{SessionToolsManifestRouteDeps, register_session_tools_manifest_route};
use orq_boxes_lends_1::boxes::wiring::DaemonBoxesRouteMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DesktopActionPort};
use orq_desktops_1::desktops::ws_routes::{DesktopWsDeps, register_desktop_ws_routes};
use orq_mcp_6::mcp::daemon_api::{InjectDaemonApi, InjectDaemonApiOptions};
use orq_mcp_6::mcp::principal::external_credential_id;
use orq_mcp_7::mcp::server::{McpDeps, register_mcp};
use orq_root_2::browsers::BrowserSink;
use orq_root_3::broadcaster::{Broadcaster, Resumed, Sink};
use orq_root_3::git::passes_git_event_filter;
use orq_root_3::speech::socket::serve_speech;
use orq_root_6::session_stream::{SessionStreamLimits, SessionStreamSessions, create_session_stream};
use orq_root_6::sessions::ISessionManager;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::http::HttpHeaders;
use rt::json::{Value, truthy};
use rt::stream::Bytes;
use rt::time::{set_interval, set_timeout};
use rt::{Result, console, json, num};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, SendOptions, WebSocket};

/// Declare the event stream, the WebSocket routes, the session-tool routes and /mcp.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    register_events(ctx);
    // Boxes: config-change, stats and "Run in box" routes on both transports; the box connect WebSocket and orq-agent downloads
    // (box-authenticated) on the remote one, after the WebSocket plugin; the agent host's token and sync routes on the unix socket only.
    if let Some(boxes) = &ctx.services.box_wiring {
        let mode = if ctx.options.mode == ServerMode::Remote { DaemonBoxesRouteMode::Remote } else { DaemonBoxesRouteMode::Local };
        boxes.register_routes(&ctx.app, mode);
    }
    register_session_socket(ctx);
    register_browser_socket(ctx);
    register_desktop_and_device_sockets(ctx);
    if ctx.options.mode == ServerMode::Remote {
        register_devtools_socket(ctx);
    }
    register_agent_host_routes(ctx);
    if ctx.options.mode == ServerMode::Remote {
        register_external_mcp(ctx);
    }
}

/// What an `/events` client may leave unread before its stream is closed.
const EVENTS_MAX_BUFFERED_BYTES: usize = 16 * 1024 * 1024;

/// One client of `/events`.
struct EventStream {
    reply: Reply,
    watched_project: Option<String>,
}

impl Sink for EventStream {
    fn send(&self, data: &str) -> Result<()> {
        // Status blobs go only to the streams watching that project; everything else passes through. Decided by the event's real `type`.
        if !passes_git_event_filter(data, self.watched_project.as_deref()) {
            return Ok(());
        }
        // A client that stopped reading must not grow the daemon's memory: it reconnects and resumes.
        if self.reply.raw().writable_length() > EVENTS_MAX_BUFFERED_BYTES {
            self.reply.raw().destroy();
            return Ok(());
        }
        self.reply.raw().write(format!("{data}\n"));
        Ok(())
    }
}

/// Daemon event bus (newline-delimited JSON): lifecycle broadcasts + heartbeat.
fn register_events(ctx: &Rc<ServerContext>) {
    ctx.app.get(
        "/events",
        on(ctx, |ctx, request, reply| async move {
            // Optional per-project git subscription. While this stream is open the daemon polls that project's status and pushes
            // `project.git.changed`, and ONLY to the clients that asked for that project, since a status blob is useless noise to everyone
            // else. Refcounted in the watcher, so several clients (or reconnects) on one project share one poll loop, and the stream's
            // close listener below is what stops it.
            let mut watched_project = None;
            if let Some(project) = request.query_str("project").filter(|project| !project.is_empty()) {
                match assert_inside_fs_root(&ctx.resolved.fs_root(), &project).await {
                    Ok(path) => watched_project = Some(path),
                    Err(error) => return git_error(&reply, &error),
                }
            }

            // The client can hang up BEFORE this handler registers anything: during the sandbox check above, or during an auth hook. Its
            // "close" then fires while no listener exists, and the sink + heartbeat + watcher refcount below would leak for the lifetime of
            // the daemon. Nothing is registered yet at this point, so bailing out IS the whole cleanup; hijack first so the framework does
            // not try to send a reply onto the dead socket.
            if request.raw().destroyed() {
                reply.hijack();
                return Ok(Payload::Undefined);
            }
            let broadcaster = present(&ctx.services.broadcaster, "add")?;
            let watch = match &watched_project {
                Some(path) => Some((present(&ctx.services.git_watcher, "subscribe")?, path.clone())),
                None => None,
            };

            reply.hijack();
            reply.raw().write_head(
                200,
                [("content-type", "application/x-ndjson"), ("cache-control", "no-store"), ("x-accel-buffering", "no")],
            )?;
            // Or the client learns the stream is open only at its first event, up to a heartbeat later.
            reply.raw().flush_headers();

            let sink: Rc<dyn Sink> = Rc::new(EventStream { reply: reply.clone(), watched_project });
            // A client that names a cursor is told whether it missed anything, and gets what it missed. Replay and subscription are one
            // synchronous step: nothing is published in between.
            let query = request.query();
            if let Some(after) = query.value("after") {
                // Sent more than once, it is a list, which is no number.
                let after = after.as_str().map_or(f64::NAN, num::number);
                let Resumed { hello, missed } = broadcaster.clone().broadcaster().resume(after, query.get("epoch"));
                let event = EventMessage {
                    id: rt::crypto::random_uuid(),
                    channel: "daemon".into(),
                    r#type: EVENTS_HELLO_EVENT.into(),
                    created_at: rt::date::now_iso(),
                    payload: hello,
                    seq: None,
                };
                reply.raw().write(format!("{}\n", json::stringify(&event)));
                for data in &missed {
                    let _ = sink.send(data);
                }
            }
            broadcaster.add(sink.clone());
            if let Some((watcher, path)) = &watch {
                watcher.subscribe(path);
            }

            let beat = sink.clone();
            let timer = set_interval(15_000, move || {
                let event = EventMessage {
                    id: rt::crypto::random_uuid(),
                    channel: "daemon".into(),
                    r#type: "daemon.heartbeat".into(),
                    created_at: rt::date::now_iso(),
                    payload: json!({ "daemonId": daemon_id() }),
                    seq: None,
                };
                let _ = beat.send(&json::stringify(&event));
            });

            // Revoking the session that opened this stream destroys it (the bearer gate's `end_on_revoke`); the close below cleans up then
            // too.
            request.raw().on_close(move || {
                timer.clear();
                broadcaster.remove(&sink);
                if let Some((watcher, path)) = &watch {
                    watcher.unsubscribe(path);
                }
            });
            Ok(Payload::Undefined)
        }),
    );
}

/// The session list as a [`SessionStreamSessions`].
struct StreamedSessions(Rc<dyn ISessionManager>);

#[async_trait(?Send)]
impl SessionStreamSessions for StreamedSessions {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.0.get(id)
    }
    async fn scrollback(&self, id: &str) -> String {
        self.0.scrollback(id).await
    }
    fn subscribe(&self, id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> Subscription {
        self.0.subscribe(id, on_output, on_exit)
    }
    fn input(&self, id: &str, data: &str) {
        self.0.input(id, data);
    }
    fn resize(&self, id: &str, cols: i64, rows: i64) {
        self.0.resize(id, cols, rows);
    }
    async fn settle_resize(&self, id: &str, signal: Option<AbortSignal>) {
        self.0.settle_resize(id, signal).await;
    }
}

/// The dictation socket, the multiplexed event streams, and the multiplexed session I/O: a web client opens ONE socket for ALL its
/// terminals (output + input + resize) instead of one streaming HTTP connection each, which would hit the browser's ~6 connections per
/// origin.
///
/// The websocket plugin is registered ONCE, at the root right after the app is made. The routes stay in child contexts only so they are
/// declared after the plugin has loaded. Every handler attaches its listeners before it returns: a message that arrives before a listener
/// exists is dropped.
fn register_session_socket(ctx: &Rc<ServerContext>) {
    let ctx = ctx.clone();
    let _ = ctx.app.clone().register(move |instance| async move {
        let speech = ctx.clone();
        instance.get_ws(SPEECH_SOCKET, move |socket, request| {
            let serve = || {
                if !speech.auth.authorize_socket(request.query_str("token").as_deref(), &socket) {
                    return socket.close_with(1008, "unauthorized");
                }
                serve_speech(&socket, present(&speech.services.speech, "transcribe")?);
                Ok(())
            };
            std::future::ready(serve())
        });

        // Read back over this listener's own port, so only where there is one: a unix-socket client streams over HTTP.
        if ctx.options.mode == ServerMode::Remote {
            let streams = ctx.clone();
            instance.get_ws(STREAM_SOCKET, move |socket, request| {
                let serve = || {
                    let token = request.query_str("token");
                    if !streams.auth.authorize_socket(token.as_deref(), &socket) {
                        return socket.close_with(1008, "unauthorized");
                    }
                    let mut headers = HttpHeaders::new();
                    if let Some(token) = json::non_empty(token.as_deref()) {
                        headers.set("authorization", format!("Bearer {token}"));
                    }
                    headers.set("x-forwarded-for", client_ip(&request));
                    let listener = request.raw().socket();
                    serve_stream_socket(
                        &socket,
                        StreamSocketTarget {
                            host: listener.as_ref().and_then(|socket| socket.local_address()).unwrap_or_else(|| "127.0.0.1".to_owned()),
                            port: listener.as_ref().and_then(|socket| socket.local_port()).unwrap_or(0),
                            headers,
                        },
                    );
                    Ok(())
                };
                std::future::ready(serve())
            });
        }

        instance.get_ws("/ws", move |socket, request| {
            let serve = || {
                if !ctx.auth.authorize_socket(request.query_str("token").as_deref(), &socket) {
                    return socket.close_with(1008, "unauthorized");
                }
                // Subscriptions, backpressure and resyncs live in the session stream.
                let sessions = Rc::new(StreamedSessions(present(&ctx.services.sessions, "get")?));
                let stream = create_session_stream(Rc::new(socket.clone()), sessions, SessionStreamLimits::default());
                let closing = stream.clone();
                socket.on_message(move |raw, _| {
                    let (stream, raw) = (stream.clone(), String::from_utf8_lossy(raw).into_owned());
                    rt::spawn(async move { stream.on_message(&raw).await }).detach();
                });
                socket.on_close(move |_, _| closing.on_close());
                Ok(())
            };
            std::future::ready(serve())
        });
        Ok(())
    });
}

/// Frames are skipped when the socket is backed up by more than this (mobile data).
const BROWSER_SEND_HWM: usize = 1_500_000;

/// One client of `/ws-browser`: binary JPEG frames out, JSON control in. Kept off /ws so the terminal channel's text-only fast path is
/// untouched.
struct BrowserClient {
    socket: WebSocket,
    browsers: Rc<dyn BrowserTabs>,
    subs: RefCell<IndexMap<String, Rc<BrowserSub>>>,
}

/// One subscribed tab; empty while it is still being subscribed to.
#[derive(Default)]
struct BrowserSub(RefCell<Option<Subscription>>);

impl BrowserSub {
    fn end(&self) {
        let subscription = self.0.take();
        if let Some(subscription) = subscription {
            subscription.off();
        }
    }
}

/// What a tab sends one client.
struct TabSink {
    client: Rc<BrowserClient>,
    id: String,
}

impl BrowserSink for TabSink {
    fn on_frame(&self, jpeg: &Bytes) {
        if self.client.socket.buffered_amount() > BROWSER_SEND_HWM {
            return; // The latest frame wins; the CDP acks continue.
        }
        // `[u8 type][36-byte tab id][JPEG]`.
        let mut frame = vec![0; 37];
        frame[0] = BROWSER_FRAME_TYPE_JPEG;
        frame[1..].iter_mut().zip(self.id.encode_utf16()).for_each(|(byte, unit)| *byte = unit as u8);
        frame.extend_from_slice(jpeg);
        let _ = self.client.socket.send(frame);
    }
    fn on_state(&self, state: &BrowserStateMessage) {
        self.client.send(&BrowserServerJsonMessage::State(state.clone()));
    }
    fn on_picked(&self, payload: &BrowserPickPayload) {
        self.client.send(&BrowserServerJsonMessage::Picked { id: self.id.clone(), payload: payload.clone() });
    }
    fn on_focus(&self, editable: bool) {
        self.client.send(&BrowserServerJsonMessage::Focus { id: self.id.clone(), editable });
    }
    fn on_end(&self) {
        self.client.send(&BrowserServerJsonMessage::End { id: self.id.clone() });
    }
}

impl BrowserClient {
    fn send(&self, message: &BrowserServerJsonMessage) {
        let _ = self.socket.send(json::stringify(message)); // An error: the socket is closing.
    }

    /// End the subscription of `id`, if there is one.
    fn unsubscribe(&self, id: &str) {
        let sub = self.subs.borrow_mut().shift_remove(id);
        if let Some(sub) = sub {
            sub.end();
        }
    }

    fn close(&self) {
        let subs = self.subs.take();
        subs.values().for_each(|sub| sub.end());
    }

    async fn subscribe(self: Rc<Self>, id: String) {
        self.unsubscribe(&id);
        let placeholder = Rc::new(BrowserSub::default());
        self.subs.borrow_mut().insert(id.clone(), placeholder.clone());
        let sink = Rc::new(TabSink { client: self.clone(), id: id.clone() });
        let Ok(subscription) = self.browsers.clone().subscribe(&id, sink).await else {
            self.subs.borrow_mut().shift_remove(&id);
            return self.send(&BrowserServerJsonMessage::End { id });
        };
        let current = self.subs.borrow().get(&id).is_some_and(|sub| Rc::ptr_eq(sub, &placeholder));
        if current {
            *placeholder.0.borrow_mut() = Some(subscription);
        } else {
            subscription.off(); // Raced by an unsub: honor it.
        }
    }

    /// One client message. A malformed one does nothing: what Chromium would refuse is not sent to it.
    async fn message(self: Rc<Self>, message: Value) {
        let kind = message.get("t").and_then(Value::as_str).unwrap_or("");
        if kind == "ping" {
            return self.send(&BrowserServerJsonMessage::Pong);
        }
        let text = |name: &str| message.get(name).and_then(Value::as_str);
        let number = |name: &str| message.get(name).and_then(Value::as_f64);
        let whole = |name: &str| number(name).unwrap_or(0.0) as i64;
        let Some(id) = json::non_empty(text("id")) else { return };
        let browsers = &self.browsers;
        match kind {
            "sub" => self.clone().subscribe(id.to_owned()).await,
            "unsub" => self.unsubscribe(id),
            "pointer" => {
                let Some(kind) = BrowserPointerKind::from_name(text("kind").unwrap_or("")) else { return };
                let button = BrowserPointerButton::from_name(text("button").unwrap_or("none"));
                let (Some(x), Some(y), Some(button)) = (number("x"), number("y"), button) else { return };
                browsers.dispatch_pointer(id, kind, x, y, button, whole("modifiers"), whole("clickCount"));
            }
            "wheel" => {
                let (Some(x), Some(y)) = (number("x"), number("y")) else { return };
                browsers.dispatch_wheel(id, x, y, number("dx").unwrap_or(0.0), number("dy").unwrap_or(0.0));
            }
            "key" => {
                let Some(kind) = BrowserKeyKind::from_name(text("kind").unwrap_or("")) else { return };
                let (key, code, key_code) = (text("key").unwrap_or(""), text("code").unwrap_or(""), number("keyCode").map(|code| code as i64));
                browsers.dispatch_key(id, kind, key, code, text("text"), whole("modifiers"), key_code);
            }
            "touch" => {
                let Some(kind) = BrowserTouchKind::from_name(text("kind").unwrap_or("")) else { return };
                let point = |point: &Value| {
                    Some(BrowserTouchPoint { x: point.get("x").and_then(Value::as_f64)?, y: point.get("y").and_then(Value::as_f64)? })
                };
                let points = message.get("points").and_then(Value::as_array).map(|points| points.iter().map(point).collect::<Option<Vec<_>>>());
                match points {
                    Some(Some(points)) => browsers.dispatch_touch(id, kind, &points),
                    // The points of an end or a cancel are not sent.
                    _ if matches!(kind, BrowserTouchKind::End | BrowserTouchKind::Cancel) => browsers.dispatch_touch(id, kind, &[]),
                    _ => {}
                }
            }
            "insertText" => {
                if let Some(text) = text("text") {
                    browsers.insert_text(id, text);
                }
            }
            "nav" => {
                if let Some(action) = text("action").and_then(BrowserNavAction::from_name) {
                    let _ = browsers.clone().navigate(id, action, text("url")).await;
                }
            }
            "viewport" => {
                if let Some(mode) = text("mode").and_then(BrowserViewportMode::from_name) {
                    let _ = browsers.clone().set_viewport(id, mode).await;
                }
            }
            "pick" => {
                let _ = browsers.clone().set_pick(id, message.get("on").is_some_and(truthy)).await;
            }
            _ => {}
        }
    }
}

/// Browser-tab streaming.
fn register_browser_socket(ctx: &Rc<ServerContext>) {
    let ctx = ctx.clone();
    let _ = ctx.app.clone().register(move |instance| async move {
        instance.get_ws("/ws-browser", move |socket, request| {
            let serve = || {
                if !ctx.auth.authorize_socket(request.query_str("token").as_deref(), &socket) {
                    return socket.close_with(1008, "unauthorized");
                }
                let browsers = present(&ctx.services.browsers, "subscribe")?;
                let client = Rc::new(BrowserClient { socket: socket.clone(), browsers, subs: RefCell::default() });
                let closing = client.clone();
                socket.on_message(move |raw, binary| {
                    if binary {
                        return; // The client never sends binary.
                    }
                    let Ok(message) = json::parse(&String::from_utf8_lossy(raw)) else { return };
                    rt::spawn(client.clone().message(message)).detach();
                });
                socket.on_close(move |_, _| closing.close());
                Ok(())
            };
            std::future::ready(serve())
        });
        Ok(())
    });
}

/// The desktops' RFB relay, Opus audio and voxl, and the device streams' hub relay, each in its own child context. `?token=` is checked
/// after the upgrade (1008).
fn register_desktop_and_device_sockets(ctx: &Rc<ServerContext>) {
    let authorize = |ctx: &Rc<ServerContext>| -> Rc<dyn Fn(Option<&str>, &WebSocket) -> bool> {
        let auth = ctx.auth.clone();
        Rc::new(move |token, socket| auth.authorize_socket(token, socket))
    };
    if let (Some(desktops), Some(audio)) = (&ctx.services.desktops, &ctx.services.desktop_audio) {
        let (path, stream, voxl, source) = (desktops.clone(), desktops.clone(), desktops.clone(), desktops.clone());
        let deps = DesktopWsDeps {
            authorize: authorize(ctx),
            vnc_socket_path: Rc::new(move |id| path.vnc_socket_path(id)),
            // A VM desktop's RFB socket is reached through its box link.
            vnc_stream: Some(Rc::new(move |id| stream.vnc_stream(id))),
            audio_source: Rc::new(move |id| source.audio_source(id)),
            audio: audio.clone(),
            // The relay dials the desktop's voxl, started for its first viewer.
            voxl_upstream: Some(Rc::new(move |id| voxl.voxl_upstream(id))),
        };
        let _ = ctx.app.register(move |instance| async move { register_desktop_ws_routes(&instance, deps).await });
    }
    if let Some(devices) = ctx.services.devices.clone() {
        let authorize = authorize(ctx);
        let _ = ctx.app.register(move |instance| async move { devices.register_ws_routes(&instance, authorize).await });
    }
}

/// CDP is stateful, so frames are never dropped: the faster side is PAUSED above this mark and resumed below it. A single frame is capped by
/// the upstream's `max_payload`.
const DEVTOOLS_SEND_HWM: usize = 8 * 1024 * 1024;
/// The queue of what the client sends before the upstream is open, bounded by bytes AND count (fail-closed).
const DEVTOOLS_PENDING_MAX_BYTES: usize = 8 * 1024 * 1024;
const DEVTOOLS_PENDING_MAX_MSGS: usize = 512;

/// One DevTools frontend and the CDP socket of its tab.
struct DevtoolsRelay {
    socket: WebSocket,
    upstream: RefCell<Option<WebSocket>>,
    closed: Cell<bool>,
    pending: RefCell<Vec<(Bytes, bool)>>,
    pending_bytes: Cell<usize>,
}

impl DevtoolsRelay {
    fn close_both(&self, code: u16, reason: &str) {
        if self.closed.replace(true) {
            return;
        }
        let _ = self.socket.close_with(code, reason);
        let upstream = self.upstream.take();
        if let Some(upstream) = upstream {
            upstream.close();
        }
    }

    /// Pause `from` until what `to` has yet to send drains below the mark.
    fn relieve_pressure(self: &Rc<Self>, from: &WebSocket, to: &WebSocket) {
        from.pause();
        self.clone().check_pressure(from.clone(), to.clone());
    }

    fn check_pressure(self: Rc<Self>, from: WebSocket, to: WebSocket) {
        if self.closed.get() {
            return;
        }
        if to.buffered_amount() > DEVTOOLS_SEND_HWM {
            set_timeout(25, move || self.check_pressure(from, to));
        } else {
            from.resume();
        }
    }

    fn client_message(self: &Rc<Self>, data: &Bytes, binary: bool) {
        if self.closed.get() {
            return;
        }
        let open = self.upstream.borrow().clone().filter(WebSocket::is_open);
        if let Some(upstream) = open {
            let _ = upstream.send_with(data, SendOptions::binary(binary));
            if upstream.buffered_amount() > DEVTOOLS_SEND_HWM {
                self.relieve_pressure(&self.socket, &upstream);
            }
            return;
        }
        self.pending_bytes.set(self.pending_bytes.get() + data.len());
        self.pending.borrow_mut().push((data.clone(), binary));
        let messages = self.pending.borrow().len();
        if messages > DEVTOOLS_PENDING_MAX_MSGS || self.pending_bytes.get() > DEVTOOLS_PENDING_MAX_BYTES {
            self.close_both(1011, "devtools buffer overflow");
        }
    }

    async fn connect(self: Rc<Self>, browsers: Rc<dyn BrowserTabs>, id: String) {
        let Ok(endpoint) = browsers.devtools_endpoint(&id).await else {
            return self.close_both(1011, "browser tab not running");
        };
        if self.closed.get() {
            return;
        }
        let upstream = WebSocket::new(
            &format!("ws://127.0.0.1:{}/devtools/page/{}", endpoint.port, endpoint.target_id),
            ClientOptions {
                // Loopback Host (Chrome's DNS-rebinding guard). No Origin is sent, so Chrome's CDP origin check passes without an
                // allowlist: that is why no --remote-allow-origins is set.
                headers: [("host", format!("127.0.0.1:{}", endpoint.port))].into(),
                max_payload: Some(32 * 1024 * 1024),
                // Mirror the asset route's 10s guard: a hung CDP handshake must not leave both sockets open indefinitely.
                handshake_timeout: Some(10_000),
                ..ClientOptions::default()
            },
        );
        let Ok(upstream) = upstream else { return self.close_both(1011, "devtools upstream error") };
        *self.upstream.borrow_mut() = Some(upstream.clone());

        let (relay, to) = (self.clone(), upstream.clone());
        upstream.on_open(move || {
            for (data, binary) in relay.pending.take() {
                let _ = to.send_with(data, SendOptions::binary(binary));
            }
            relay.pending_bytes.set(0);
        });
        let (relay, from) = (self.clone(), upstream.clone());
        upstream.on_message(move |data, binary| {
            if relay.closed.get() {
                return;
            }
            let _ = relay.socket.send_with(data, SendOptions::binary(binary));
            if relay.socket.buffered_amount() > DEVTOOLS_SEND_HWM {
                relay.relieve_pressure(&from, &relay.socket);
            }
        });
        let relay = self.clone();
        upstream.on_close(move |_, _| relay.close_both(1000, "devtools upstream closed"));
        upstream.on_error(move |_| self.close_both(1011, "devtools upstream error"));
    }
}

/// Embedded-DevTools CDP WebSocket, on the remote app only. The real DevTools frontend speaks raw CDP to the tab's page target through this
/// authenticated pipe (`?token=` because browsers can't set WS headers). Routed by our stable tab id; the volatile Chrome target id is
/// resolved at upgrade time so the iframe URL survives tab relaunches. DevTools attaches as a SECOND CDP session, which doesn't disturb the
/// screencast/picker session.
fn register_devtools_socket(ctx: &Rc<ServerContext>) {
    let ctx = ctx.clone();
    let _ = ctx.app.clone().register(move |instance| async move {
        instance.get_ws("/ws-devtools/:browserId", move |socket, request| {
            let serve = || {
                if !ctx.auth.authorize_socket(request.query_str("token").as_deref(), &socket) {
                    return socket.close_with(1008, "unauthorized");
                }
                let relay = Rc::new(DevtoolsRelay {
                    socket: socket.clone(),
                    upstream: RefCell::default(),
                    closed: Cell::new(false),
                    pending: RefCell::default(),
                    pending_bytes: Cell::new(0),
                });
                // The client's listener is attached at once: what it sends is kept until the upstream handshake completes.
                let (message, close, error) = (relay.clone(), relay.clone(), relay.clone());
                socket.on_message(move |data, binary| message.client_message(data, binary));
                socket.on_close(move |_, _| close.close_both(1000, "client closed"));
                socket.on_error(move |_| error.close_both(1011, "client error"));
                match &ctx.services.browsers {
                    Some(browsers) => rt::spawn(relay.connect(browsers.clone(), request.param("browserId").to_owned())).detach(),
                    None => relay.close_both(1011, "browser tab not running"),
                }
                Ok(())
            };
            std::future::ready(serve())
        });
        Ok(())
    });
}

/// What the agent host calls back, on the unix socket ONLY and behind the host's own bearer besides.
fn register_agent_host_routes(ctx: &Rc<ServerContext>) {
    if ctx.options.mode != ServerMode::Local {
        return;
    }
    let (app, services) = (&ctx.app, &ctx.services);
    let agent_chat = services.agent_chat.clone();
    let authorize_host: Rc<dyn Fn(Option<&str>) -> bool> = {
        let agent_chat = agent_chat.clone();
        Rc::new(move |authorization| agent_chat.as_ref().is_some_and(|agent_chat| agent_chat.authorize_host_request(authorization)))
    };

    // The in-chat server's per-thread manifest (it names a thread's MCP denials).
    let refresher = services.session_tools_refresher.borrow().clone();
    if let Some(refresher) = refresher {
        register_session_tools_manifest_route(app, SessionToolsManifestRouteDeps { authorize_host: authorize_host.clone(), refresher });
    }

    // Agent Profiles: the agent host's refresh before every session start of a profile thread (it answers a thread's launch environment).
    if let Some(agent_chat) = agent_chat.clone() {
        register_thread_launch_profile_route(
            app,
            ThreadLaunchProfileRouteDeps {
                authorize_host: authorize_host.clone(),
                resolve: Rc::new(move |thread_id, profile_id, account_id| {
                    let agent_chat = agent_chat.clone();
                    Box::pin(async move { agent_chat.thread_launch_profile(&thread_id, &profile_id, account_id.as_deref()).await })
                }),
                logger: Some(console::console()),
            },
        );
    }

    // Session tools: the agent host's call-back route. It derives the caller from the thread's tab record and head. Handlers reach the
    // daemon through the unix app's in-process client, as the workflow engine does, each request carrying the agent's principal.
    let shared = services.clone();
    register_session_tools_route(
        app,
        SessionToolRouteDeps {
            authorize_host,
            resolve_thread: Rc::new(move |thread_id| agent_chat.as_ref().and_then(|agent_chat| session_tool_thread(&**agent_chat, thread_id))),
            api: Rc::new(move || shared.internal_api.borrow().clone()),
            lookup: None,
            secret_requests: services.secret_requests.clone().map(|requests| requests as _),
        },
    );
}

fn session_tool_thread(agent_chat: &dyn AgentChatRoutes, thread_id: &str) -> Option<SessionToolThread> {
    let thread = agent_chat.session_tool_thread(thread_id)?;
    Some(SessionToolThread {
        project_path: thread.project_path,
        cwd: thread.cwd,
        box_paths: thread.box_paths,
        project_box_id: thread.project_box_id,
        agent_id: AgentAdapterId::from_name(thread.agent_id.as_str())?,
        owner_kind: thread.owner_kind,
    })
}

/// Orquester MCP, on HTTP only: the unix socket is unauthenticated, so full session drive must never be reachable there. Each request's
/// tools call this app's own routes in-process with the caller's bearer, so every gate and error code is the GUI's; each call acts as the
/// external principal of the authenticated credential.
fn register_external_mcp(ctx: &Rc<ServerContext>) {
    // A test's app without an event bus gets an idle one.
    let broadcaster = ctx.services.broadcaster.clone().map_or_else(|| Rc::new(Broadcaster::new()), |bus| bus.broadcaster());
    let (api, config) = (ctx.clone(), ctx.config.clone());
    register_mcp(
        &ctx.app,
        McpDeps {
            create_api: Rc::new(move |authorization| -> Rc<dyn DaemonApi> {
                let (services, resolved) = (api.services.clone(), &api.resolved);
                InjectDaemonApi::new(InjectDaemonApiOptions {
                    authorization: authorization.map(str::to_owned),
                    agent_chat: services.agent_chat.clone().map(|agent_chat| agent_chat as _),
                    // `desktop_action`, abortable by the call (the /mcp request is authenticated already).
                    desktops: services.desktops.clone().map(|desktops| -> Rc<dyn Fn() -> Rc<dyn DesktopActionPort>> {
                        Rc::new(move || Rc::new(DesktopActions(desktops.clone())))
                    }),
                    // `read_file` / directory reads of box projects go to the box.
                    box_registry: Some(Rc::new(move || services.box_registry.clone())),
                    ..InjectDaemonApiOptions::new(&api.app, broadcaster.clone(), resolved.fs_root(), resolved.workspaces_dir())
                })
            }),
            credential_id: Some(Rc::new(move |_| Some(external_credential_id(Some(&config.borrow().transports.http.username))))),
        },
    );
}

#[cfg(test)]
#[path = "streams_test.rs"]
mod streams_test;
