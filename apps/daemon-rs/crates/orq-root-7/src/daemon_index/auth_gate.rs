//! The bearer gate of one app, and the open streams a revoked session closes.
#![allow(dead_code)] // until the bodies that call these land
use super::server::ServerContext;
use fastify::Reply;
use orq_auth_1::auth::second_factor::SecondFactorStore;
use orq_auth_1::auth::sessions::AuthSessionStore;
use orq_auth_1::auth::throttle::LoginThrottle;
use std::cell::RefCell;
use std::rc::Rc;
use ws::WebSocket;

/// Ends one open stream. Told apart by identity (its `Rc`).
type CloseStream = Rc<dyn Fn()>;

/// What one app authenticates with. Open streams (event stream, WebSockets) are kept by the session that opened them: a request re-checks
/// its bearer every time, but a stream outlives that check, so revoking a session closes its streams too.
pub(super) struct AuthGate {
    /// `CreateServerOptions::auth_required`.
    pub required: bool,
    pub sessions: Rc<AuthSessionStore>,
    pub second_factor: Rc<SecondFactorStore>,
    /// Invalid tokens, per IP.
    pub throttle: LoginThrottle,
    /// Password guesses (login, verify) have their own count: a valid bearer's success on the same IP must not reset it.
    pub password_throttle: Rc<LoginThrottle>,
    pub live_streams: RefCell<indexmap::IndexMap<String, Vec<CloseStream>>>,
}

impl AuthGate {
    /// Close `close`'s stream when the session is revoked, until the returned function is called.
    pub(super) fn track_stream(self: &Rc<Self>, session_id: &str, close: CloseStream) -> Rc<dyn Fn()> {
        let _ = (session_id, close);
        todo!()
    }

    /// The `?token=` check of a WebSocket route: true when auth is off or the token is a live session (the socket is then closed if that
    /// session is revoked).
    pub(super) fn authorize_socket(self: &Rc<Self>, token: Option<&str>, socket: &WebSocket) -> bool {
        let _ = (token, socket);
        todo!()
    }

    /// Tie a gated request's response to its session: revoking the session destroys a response that is already streaming, and one that
    /// hijacks afterwards; one still being computed is left to finish.
    pub(super) fn end_on_revoke(self: &Rc<Self>, session_id: &str, reply: &Reply) {
        let _ = (session_id, reply);
        todo!()
    }
}

/// The bearer hook, the principals (and, on the remote app, the stripping of socket-trusted body fields), then the auth routes.
pub(super) fn register(ctx: &Rc<ServerContext>) {
    let _ = ctx;
    todo!()
}
