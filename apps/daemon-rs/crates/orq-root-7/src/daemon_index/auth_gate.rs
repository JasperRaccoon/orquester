//! The bearer gate of one app, and the open streams a revoked session closes.
use super::server::{ServerContext, ServerMode};
use super::services::Services;
use super::web_assets::safe_decode_path;
use fastify::{Payload, Reply, Request};
use indexmap::IndexMap;
use orq_agent_chat_3::agent_chat::proxy_routes::AGENT_VISUAL_ROUTE_PATTERN;
use orq_api_5::api_pkg::{STREAM_SOCKET, auth_routes, device_query_token_allowed, storage_routes};
use orq_auth_1::auth::routes::{AuthCredentials, AuthRouteDeps, AuthRouteMode, NotifySignInAlert, register_auth_routes, set_auth_session};
use orq_auth_1::auth::second_factor::{SecondFactorStore, SecondFactorStoreOptions};
use orq_auth_1::auth::sessions::{AuthSessionStore, AuthSessionStoreOptions};
use orq_auth_1::auth::throttle::{LoginThrottle, LoginThrottleOptions, client_ip};
use orq_boxes_service_2::boxes::hub::routes::BOX_HUB_PUBLIC_ROUTES;
use orq_desktops_1::desktops::http_routes::desktop_query_token_allowed;
use orq_mcp_6::mcp::principal::{register_principal_hook, register_remote_field_stripping};
use rt::{Result, console, re, tick};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::WebSocket;

/// Ends one open stream. Told apart by identity (its `Rc`).
type CloseStream = Rc<dyn Fn()>;

/// What one app authenticates with. Open streams (event stream, WebSockets) are kept by the session that opened them: a request re-checks
/// its bearer every time, but a stream outlives that check, so revoking a session closes its streams too.
pub(super) struct AuthGate {
    /// The unix socket is trusted local control; the remote transport authenticates.
    pub required: bool,
    pub sessions: Rc<AuthSessionStore>,
    pub second_factor: Rc<SecondFactorStore>,
    /// Invalid tokens, per IP.
    pub throttle: LoginThrottle,
    /// Password guesses (login, verify) have their own count: a valid bearer's success on the same IP must not reset it.
    pub password_throttle: Rc<LoginThrottle>,
    pub live_streams: RefCell<IndexMap<String, Vec<CloseStream>>>,
}

impl AuthGate {
    /// The gate over the shared stores, or over empty in-memory ones.
    pub(super) fn new(mode: ServerMode, services: &Services) -> Self {
        Self {
            required: mode == ServerMode::Remote,
            sessions: services.auth_sessions.clone().unwrap_or_else(|| AuthSessionStore::new(AuthSessionStoreOptions::default())),
            second_factor: services.second_factor.clone().unwrap_or_else(|| SecondFactorStore::new(SecondFactorStoreOptions::default())),
            throttle: LoginThrottle::new(LoginThrottleOptions::default()),
            password_throttle: Rc::new(LoginThrottle::new(LoginThrottleOptions::default())),
            live_streams: RefCell::default(),
        }
    }

    /// Close `close`'s stream when the session is revoked, until the returned function is called.
    pub(super) fn track_stream(self: &Rc<Self>, session_id: &str, close: CloseStream) -> Rc<dyn Fn()> {
        self.live_streams.borrow_mut().entry(session_id.to_owned()).or_default().push(close.clone());
        let (gate, session_id) = (self.clone(), session_id.to_owned());
        Rc::new(move || {
            let mut streams = gate.live_streams.borrow_mut();
            let Some(set) = streams.get_mut(&session_id) else { return };
            set.retain(|other| !Rc::ptr_eq(other, &close));
            if set.is_empty() {
                streams.shift_remove(&session_id);
            }
        })
    }

    fn close_streams(&self, session_ids: &[String]) {
        for id in session_ids {
            let closers = self.live_streams.borrow_mut().shift_remove(id);
            closers.unwrap_or_default().iter().for_each(|close| close());
        }
    }

    /// The `?token=` check of a WebSocket route: true when auth is off or the token is a live session (the socket is then closed if that
    /// session is revoked).
    pub(super) fn authorize_socket(self: &Rc<Self>, token: Option<&str>, socket: &WebSocket) -> bool {
        if !self.required {
            return true;
        }
        let Some(session) = self.sessions.verify(token) else { return false };
        let revoked = socket.clone();
        let untrack = self.track_stream(
            &session.id,
            Rc::new(move || {
                let _ = revoked.close_with(1008, "unauthorized");
            }),
        );
        let _ = socket.once_close(move |_, _| untrack());
        true
    }

    /// Tie a gated request's response to its session: revoking the session destroys a response that is already streaming, and one that
    /// hijacks afterwards; one still being computed is left to finish.
    pub(super) fn end_on_revoke(self: &Rc<Self>, session_id: &str, reply: &Reply) {
        let revoked = Rc::new(Cell::new(false));
        let raw = reply.raw().clone();
        let close = {
            let (revoked, reply) = (revoked.clone(), reply.clone());
            move || {
                if reply.sent() || reply.raw().headers_sent() {
                    if !reply.raw().writable_ended() {
                        reply.raw().destroy();
                    }
                } else {
                    revoked.set(true);
                }
            }
        };
        let untrack = self.track_stream(session_id, Rc::new(close));
        let _ = raw.once_close(move || untrack());
        reply.on_hijack(move || {
            if revoked.get() {
                let raw = raw.clone();
                tick::next_tick(move || {
                    if !raw.writable_ended() {
                        raw.destroy();
                    }
                });
            }
        });
    }
}

/// The bearer hook, the principals (and, on the remote app, the stripping of socket-trusted body fields), then the auth routes.
pub(super) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    let gate = ctx.auth.clone();
    let revoke_watch = Rc::new(ctx.auth.sessions.on_revoked(Rc::new(move |ids| {
        gate.close_streams(ids);
        Ok(())
    })));
    app.on_close(move |_| {
        let revoke_watch = revoke_watch.clone();
        async move {
            revoke_watch.off();
            Ok(())
        }
    });

    app.decorate_request("authSession");
    let gate = ctx.auth.clone();
    app.on_request(move |request, reply| {
        let gate = gate.clone();
        async move { check_bearer(&gate, &request, &reply) }
    });

    // Principals, after the bearer hook: an unauthenticated request never reaches the token registry. Both apps resolve the in-process
    // principal token; a request without one is the user's. The remote app also strips socket-trusted body fields (`causedBy` on turns
    // and merge-backs) before any route reads them.
    register_principal_hook(app);
    if ctx.options.mode == ServerMode::Remote {
        register_remote_field_stripping(app);
    }

    // Public `info` (whether auth is needed: never the hash, a salt or the username), `login` and `secondFactorLogin`; the session and
    // token management routes behind the bearer hook.
    let config = ctx.config.clone();
    let push = ctx.services.push.clone().map(|push| -> NotifySignInAlert {
        Rc::new(move |body| {
            let push = push.clone();
            Box::pin(async move {
                push.notify_sign_in_alert(&body).await;
                Ok(())
            })
        })
    });
    register_auth_routes(
        app,
        AuthRouteDeps {
            mode: if ctx.options.mode == ServerMode::Remote { AuthRouteMode::Remote } else { AuthRouteMode::Local },
            store: ctx.auth.sessions.clone(),
            password_throttle: ctx.auth.password_throttle.clone(),
            credentials: Rc::new(move || {
                let http = &config.borrow().transports.http;
                AuthCredentials { username: http.username.clone(), password_hash: http.password_hash.clone() }
            }),
            second_factor: ctx.auth.second_factor.clone(),
            push,
            logger: Some(ctx.services.auth_logger.clone().unwrap_or_else(console::console)),
        },
    );
}

/// Only the API and the event stream are token-gated; the static web client, its assets and the public auth info and login endpoints load
/// freely (the web app then authenticates its API calls with its session token).
fn gated(path: &str) -> bool {
    (path.starts_with("/api") || path.starts_with("/events") || path.starts_with("/mcp"))
        && path != auth_routes::INFO
        && path != auth_routes::LOGIN
        && path != auth_routes::SECOND_FACTOR_LOGIN
}

fn check_bearer(gate: &Rc<AuthGate>, request: &Request, reply: &Reply) -> Result<Payload> {
    let full_url = request.url();
    let raw_path = full_url.split('?').next().unwrap_or("");
    // The router matches the percent-DECODED path (`/%61pi/sessions` is routed to `/api/sessions`), so the gate is decided on the raw path,
    // its decoded form AND the matched route's own pattern, never on the raw request line alone.
    let route_options = request.route_options();
    let route_path = route_options.url.as_deref();
    // The multiplexed WebSockets authenticate themselves via a query token (browsers can't set WS headers).
    if ["/ws", STREAM_SOCKET].iter().any(|socket| raw_path == *socket || route_path == Some(socket)) {
        return Ok(Payload::Undefined);
    }
    if let Some(route_path) = route_path {
        // An agent's page is framed by an iframe, which cannot send the bearer: the route is authorised by its own HMAC signature. Only
        // the matched route pattern lets it through, never a path prefix.
        if route_path == AGENT_VISUAL_ROUTE_PATTERN.as_str() {
            return Ok(Payload::Undefined);
        }
        // The box connect WebSocket and the orq-agent download authenticate the box themselves (bootstrap token, box credential or GitHub
        // OIDC) and accept nothing else. Only these matched route patterns, never a path prefix.
        if BOX_HUB_PUBLIC_ROUTES.contains(&route_path) {
            return Ok(Payload::Undefined);
        }
    }

    let decoded_path = safe_decode_path(raw_path);
    let url = route_path.or(decoded_path.as_deref()).unwrap_or(raw_path);
    // A path that does not even decode is refused unless authenticated.
    let needs_auth = decoded_path.as_deref().is_none_or(gated) || gated(raw_path) || route_path.is_some_and(gated);
    if !gate.required || !needs_auth {
        return Ok(Payload::Undefined);
    }

    // A browser download navigation (<a download>) can't set an Authorization header, so the downloads also accept the token as ?token=,
    // as /ws does; so do a device's or a desktop's kept screenshot (GET/HEAD of matched route patterns only). The token is redacted from
    // the logs. Only a live session or API token passes, never the stored password hash.
    let header_token = request.header("authorization").map(|header| re!(r"^Bearer\s+", "i").replace(&header, ""));
    let query_token_route = url == "/api/fs/download"
        || url == storage_routes::DOWNLOAD
        || device_query_token_allowed(&request.method(), route_path)
        || desktop_query_token_allowed(&request.method(), route_path);
    let token = header_token.or_else(|| if query_token_route { request.query_str("token") } else { None });
    // The token is checked BEFORE the IP's lockout: a stale tab's revoked token polling from the owner's home IP must not refuse the
    // owner's live session from the same address. A token is 256 random bits matched in constant time, so the lockout is defence in depth.
    let ip = client_ip(request);
    let Some(session) = gate.sessions.verify(token.as_deref()) else {
        let retry_after_ms = gate.throttle.retry_after_ms(&ip);
        if retry_after_ms > 0 {
            reply.header("retry-after", (retry_after_ms + 999) / 1000);
            return reply.code(429).send(json!({ "code": "TOO_MANY_ATTEMPTS", "message": "Too many failed login attempts. Try again later." }));
        }
        gate.throttle.record_failure(&ip, false);
        return reply
            .code(401)
            .send(json!({ "code": "UNAUTHORIZED", "message": "A valid bearer token is required for this daemon transport." }));
    };
    // A valid token resets only the IP's pending failure count (most likely the owner's own stale client), never an active lockout or its
    // doubling: anyone else sharing the address keeps the lockout they earned.
    gate.throttle.clear_fails(&ip);
    let session_id = session.id.clone();
    set_auth_session(request, session);
    gate.end_on_revoke(&session_id, reply);
    Ok(Payload::Undefined)
}
