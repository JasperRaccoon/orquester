//! Port of apps/daemon/src/auth/routes.ts
//!
//! Auth routes of both transports (`auth_routes`):
//!
//! - `info` and `login` are public on the remote transport (the bearer hook lets them through); everything else is gated there like any `/api`
//!   route. Over the unix socket all of them work without a token, and there is no "current" session.
//! - `login` and `verify_password` bcrypt-check a password. Each wrong guess counts against the per-IP password throttle (no burst collapse), and one
//!   IP runs at most one check at a time, so parallel guesses cannot outrun the count.
//! - Second factor (design 2026-11-22-login-second-factor): while it is on, a correct password at `login` (remote transport) answers a challenge, and
//!   `second_factor_login` trades the challenge plus a code for the token. Wrong codes have their own counters, which a correct password never clears:
//!   per IP (5 → 15 min doubling to 24 h), across every IP ([`GLOBAL_CODE_MAX_FAILS`]), and per challenge ([`CHALLENGE_MAX_ATTEMPTS`]). Every lockout
//!   guards only the public sign-in steps: bearer requests, streams, WebSockets and `/mcp` never consult them, and the bearer-gated management routes
//!   count wrong codes per session instead, so a signed-in owner can always turn the factor off.
//! - The management routes and API-token minting re-prove the owner on the remote transport (password, and a code while the factor is on); a wrong
//!   proof is 403 `INVALID_PROOF`, never 401. Over the unix socket no proof is asked for.
use super::second_factor::SecondFactorStore;
use super::sessions::{AuthSessionStore, VerifiedAuthSession};
use super::throttle::LoginThrottle;
use fastify::{Fastify, Request};
use rt::console::Logger;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// The request property the bearer hook sets (`request.authSession`), a [`VerifiedAuthSession`]; never set over the unix socket nor on public
/// routes.
pub const AUTH_SESSION_PROPERTY: &str = "authSession";

/// `request.authSession`: the remote bearer's session.
pub fn auth_session(request: &Request) -> Option<VerifiedAuthSession> {
    request.get(AUTH_SESSION_PROPERTY)
}

/// `request.authSession = session` (the bearer hook).
pub fn set_auth_session(request: &Request, session: VerifiedAuthSession) {
    request.set(AUTH_SESSION_PROPERTY, session);
}

/// Longest password the routes accept (bcrypt reads only the first 72 bytes anyway).
const PASSWORD_MAX: usize = 1024;
/// Longest code accepted (a recovery code with generous spacing).
const CODE_MAX: usize = 64;
/// A second-factor challenge lives this long after the password.
const CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;
/// Wrong codes one challenge takes before it is void.
const CHALLENGE_MAX_ATTEMPTS: i64 = 5;
/// Pending challenges one IP keeps at most; its oldest goes first.
const CHALLENGES_PER_IP_MAX: usize = 3;
/// Pending challenges kept at most (a memory bound): past it, the oldest challenge of the IP with the most goes, so a flood from other addresses never
/// evicts the owner's.
const CHALLENGES_MAX: usize = 256;
/// Wrong sign-in codes from every IP together that lock all public code entry (15 min doubling).
const GLOBAL_CODE_MAX_FAILS: i64 = 20;
/// The global code counter's single key.
const EVERY_IP: &str = "*";
/// A pending enrollment's secret lives this long in memory.
const PENDING_SETUP_TTL_MS: i64 = 10 * 60 * 1000;
/// The pending-enrollment key of the unix socket (which has no session).
const LOCAL_SETUP_KEY: &str = "unix-socket";

rt::string_enum! {
    /// [`AuthRouteDeps::mode`]: the transport the routes are registered on.
    pub enum AuthRouteMode {
        /// The unix socket.
        Local = "local",
        /// HTTP.
        Remote = "remote",
    }
}

/// The live credential.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthCredentials {
    pub username: String,
    /// bcrypt; `None`: no password is set.
    pub password_hash: Option<String>,
}

/// TS's `push.notifySignInAlert(body)`.
pub type NotifySignInAlert = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<()>>>;

/// What [`register_auth_routes`] needs.
#[derive(Clone)]
pub struct AuthRouteDeps {
    pub mode: AuthRouteMode,
    pub store: Rc<AuthSessionStore>,
    /// Wrong password guesses, per IP. Distinct from the bearer hook's throttle.
    pub password_throttle: Rc<LoginThrottle>,
    /// Read per request: a config save replaces it.
    pub credentials: Rc<dyn Fn() -> AuthCredentials>,
    /// The login second factor; its clock also runs the challenges and the code lockouts.
    pub second_factor: Rc<SecondFactorStore>,
    /// Pushes the owner a sign-in alert (rate-limited by the push service). An error is ignored.
    pub push: Option<NotifySignInAlert>,
    /// Only `warn` and `error` are used. Default: the console.
    pub logger: Option<Rc<dyn Logger>>,
}

/// Every route of `auth_routes`, on one transport's app.
pub fn register_auth_routes(app: &Fastify, deps: AuthRouteDeps) {
    todo!()
}
