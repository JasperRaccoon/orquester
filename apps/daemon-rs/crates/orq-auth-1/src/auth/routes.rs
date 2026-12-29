//! Port of apps/daemon/src/auth/routes.ts
//!
//! Auth routes of both transports (`auth_routes`):
//!
//! - `info`, `login` and `second_factor_login` are public on the remote transport (the bearer hook lets them through); everything else is gated
//!   there like any `/api` route. Over the unix socket all of them work without a token, and there is no "current" session.
//! - `login` and `verify_password` bcrypt-check a password. Each wrong guess counts against the per-IP password throttle (no burst collapse), and one
//!   IP runs at most one check at a time, so parallel guesses cannot outrun the count.
//! - Second factor: while it is on, a correct password at `login` (remote transport) answers a challenge, and
//!   `second_factor_login` trades the challenge plus a code for the token. Wrong codes have their own counters, which a correct password never clears:
//!   per IP (5 → 15 min doubling to 24 h), across every IP ([`GLOBAL_CODE_MAX_FAILS`]), and per challenge ([`CHALLENGE_MAX_ATTEMPTS`]). Every lockout
//!   guards only the public sign-in steps: bearer requests, streams, WebSockets and `/mcp` never consult them, and the bearer-gated management routes
//!   count wrong codes per session instead, so a signed-in owner can always turn the factor off.
//! - The management routes and API-token minting re-prove the owner on the remote transport (password, and a code while the factor is on); a wrong
//!   proof is 403 `INVALID_PROOF`, never 401. Over the unix socket no proof is asked for.
use super::second_factor::{SecondFactorEnableResult, SecondFactorStore, SecondFactorUnavailableError};
use super::sessions::{
    AuthRevocationNotSavedError, AuthSessionStore, AuthSessionsUnavailableError, StalePasswordError, VerifiedAuthSession, clean_label,
    device_label_from_user_agent,
};
use super::throttle::{LoginThrottle, LoginThrottleOptions, client_ip};
use super::totp::{OtpauthUriInput, generate_totp_secret, otpauth_uri};
use fastify::{Body, Fastify, Payload, Reply, Request};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AuthInfoResponse, AuthRecoveryCodesResponse, AuthSecondFactorChallenge, AuthSecondFactorSetupResponse, AuthSessionsResponse,
    RevokeAuthSessionsResponse, VerifyPasswordResponse, auth_error_codes, auth_routes,
};
use orq_config_3::config_pkg::auth_sessions::AuthSessionKind;
use rt::console::{Logger, console};
use rt::json::non_empty;
use rt::{ErrorClass, LocalBoxFuture, Result, base64, bcrypt, crypto, date, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::future::Future;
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
/// Pending challenges kept at most (a memory bound): past it, the oldest challenge of the IP with the most goes. Among IPs that tie, the one in the middle
/// by age: a flood from other addresses never evicts a challenge that was there before it, nor soon one that came during it.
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

struct Challenge {
    ip: String,
    /// The bcrypt hash the password was checked against: a password change voids the challenge.
    password_hash: String,
    label: String,
    expires_at: i64,
    attempts: Cell<i64>,
}

/// An enrollment waiting for its first code.
#[derive(Clone)]
struct PendingSetup {
    secret: String,
    expires_at: i64,
}

rt::string_enum! {
    /// What a code is checked for ([`AuthRoutes::code_guarded`]).
    enum CodeScope { SignIn = "sign-in", Management = "management" }
}

/// The proof a management route misses.
#[derive(Clone, Copy)]
enum ProofField {
    Password,
    Code,
}

/// What [`AuthRoutes::alert_owner`] tells.
#[derive(Clone, Copy)]
enum SignInAlert {
    WrongCode,
    Lockout,
}

/// The state behind the routes of one transport.
struct AuthRoutes {
    deps: AuthRouteDeps,
    logger: Rc<dyn Logger>,
    /// Keys with a check in flight.
    checking: RefCell<IndexSet<String>>,
    /// Wrong passwords in a signed-in owner's re-proof (management routes, API tokens), per session: nothing from outside that session, e.g. an
    /// attacker guessing at the login from the owner's apparent IP (CGNAT, a proxy without X-Forwarded-For), can lock the owner out of them.
    session_password_throttle: LoginThrottle,
    /// Wrong codes per IP. Distinct from `password_throttle`: the attacker this guards against knows the password, and a correct one clears that count.
    code_throttle: LoginThrottle,
    /// Wrong sign-in codes from every IP together (an attacker spreading guesses over addresses).
    global_code_throttle: LoginThrottle,
    /// Wrong management proofs, per signed-in session: someone sharing the owner's apparent IP and guessing sign-in codes never locks them out.
    session_code_throttle: LoginThrottle,
    /// By the SHA-256 of their token, in age order.
    challenges: RefCell<IndexMap<String, Rc<Challenge>>>,
    /// By the caller's session id ([`LOCAL_SETUP_KEY`] over the socket).
    pending_setups: RefCell<IndexMap<String, PendingSetup>>,
}

/// Whether `username` and `password` match, with no early return: the username compare and the bcrypt check always both run, so a wrong username is
/// indistinguishable from a wrong password. `None` for `username`: only the password is checked.
async fn password_matches(credentials: &AuthCredentials, username: Option<Option<&str>>, password: &str) -> bool {
    let Some(password_hash) = non_empty(credentials.password_hash.as_deref()) else { return false };
    let given = str16::trim(username.flatten().unwrap_or_default()).to_lowercase();
    let same = crypto::timing_safe_equal(crypto::sha256_hex(given).as_bytes(), crypto::sha256_hex(&credentials.username).as_bytes());
    let user_ok = same.unwrap_or(false);
    let pass_ok = bcrypt::compare(password, password_hash).await.unwrap_or(false);
    (user_ok || username.is_none()) && pass_ok
}

fn session_id(request: &Request) -> Option<String> {
    auth_session(request).map(|session| session.id)
}

/// `retry-after`, in whole seconds, at least one.
fn retry_after(reply: &Reply, retry_after_ms: i64) {
    let seconds = (retry_after_ms as f64 / 1000.0).ceil() as i64;
    reply.header("retry-after", seconds.max(1).to_string());
}

fn refuse(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.code(status).send_json(&json!({ "code": code, "message": message }))
}

fn invalid_proof(reply: &Reply, field: ProofField) -> Result<Payload> {
    let (field, message) = match field {
        ProofField::Password => ("password", "Incorrect password."),
        ProofField::Code => ("code", "That code didn't work."),
    };
    reply.code(403).send_json(&json!({ "code": auth_error_codes::INVALID_PROOF, "field": field, "message": message }))
}

fn factor_unavailable(reply: &Reply) -> Result<Payload> {
    refuse(reply, 503, auth_error_codes::SECOND_FACTOR_UNAVAILABLE, &SecondFactorUnavailableError.message())
}

fn sessions_unavailable(reply: &Reply) -> Result<Payload> {
    refuse(reply, 503, "AUTH_SESSIONS_UNAVAILABLE", &AuthSessionsUnavailableError.message())
}

/// A revocation the disk refused answers 500 with its message.
fn or_not_saved(reply: &Reply, answer: Result<Payload>) -> Result<Payload> {
    match answer {
        Err(error) if error.is::<AuthRevocationNotSavedError>() => refuse(reply, 500, auth_error_codes::REVOCATION_NOT_SAVED, error.message()),
        answer => answer,
    }
}

fn challenge_expired(reply: &Reply) -> Result<Payload> {
    refuse(reply, 401, auth_error_codes::CHALLENGE_EXPIRED, "Sign-in timed out. Enter your password again.")
}

fn enabled_already(reply: &Reply) -> Result<Payload> {
    refuse(reply, 409, auth_error_codes::SECOND_FACTOR_ENABLED, "Two-step sign-in is already on.")
}

fn factor_disabled(reply: &Reply) -> Result<Payload> {
    refuse(reply, 409, auth_error_codes::SECOND_FACTOR_DISABLED, "Two-step sign-in is off.")
}

/// A body field: `Some` only when it is a string.
fn text<'b>(body: &'b Body, key: &str) -> Option<&'b str> {
    body.get(key).and_then(|value| value.as_str())
}

/// Whether a body field is there and is no string.
fn not_text(body: &Body, key: &str) -> bool {
    body.get(key).is_some_and(|value| !value.is_string())
}

impl AuthRoutes {
    fn new(deps: AuthRouteDeps) -> Self {
        let throttle = |max_fails| {
            let factor = deps.second_factor.clone();
            LoginThrottle::new(LoginThrottleOptions { max_fails, now: Some(Rc::new(move || factor.now())) })
        };
        Self {
            logger: deps.logger.clone().unwrap_or_else(console),
            checking: RefCell::default(),
            session_password_throttle: throttle(None),
            code_throttle: throttle(None),
            global_code_throttle: throttle(Some(GLOBAL_CODE_MAX_FAILS)),
            session_code_throttle: throttle(None),
            challenges: RefCell::default(),
            pending_setups: RefCell::default(),
            deps,
        }
    }

    fn factor(&self) -> &Rc<SecondFactorStore> {
        &self.deps.second_factor
    }

    fn now(&self) -> i64 {
        self.factor().now()
    }

    /// Run one password check: refused (429, answered here: `None`) while its key is locked out or already has one in flight; a `false` result counts
    /// as a failure, a `true` one clears the key. Keyed on the request's IP (the per-IP `password_throttle`), or with `owner_session` on that session.
    async fn guarded(&self, request: &Request, reply: &Reply, check: impl Future<Output = bool>, owner_session: Option<String>) -> Result<Option<bool>> {
        let (throttle, key, in_flight) = match owner_session {
            Some(id) => (&self.session_password_throttle, id.clone(), format!("password-session:{id}")),
            None => (&*self.deps.password_throttle, client_ip(request), client_ip(request)),
        };
        let retry_after_ms = throttle.retry_after_ms(&key);
        if retry_after_ms > 0 || self.checking.borrow().contains(&in_flight) {
            retry_after(reply, retry_after_ms);
            refuse(reply, 429, "TOO_MANY_ATTEMPTS", "Too many failed password attempts. Try again later.")?;
            return Ok(None);
        }
        self.checking.borrow_mut().insert(in_flight.clone());
        let ok = check.await;
        if ok {
            throttle.record_success(&key);
        } else {
            throttle.record_failure(&key, true);
        }
        self.checking.borrow_mut().shift_remove(&in_flight);
        Ok(Some(ok))
    }

    /// A second factor that turned out unusable answers 503.
    fn or_unavailable(&self, reply: &Reply, answer: Result<Payload>) -> Result<Payload> {
        match answer {
            Err(error) if error.is::<SecondFactorUnavailableError>() => factor_unavailable(reply),
            answer => answer,
        }
    }

    /// Tell the owner their password has leaked: a log warning (the IP, never the code), the Settings alert, and a push (at most one per 15 minutes).
    /// Never fails.
    fn alert_owner(&self, ip: &str, event: SignInAlert) {
        let (line, body) = match event {
            SignInAlert::WrongCode => (
                format!("auth: a correct password was followed by a wrong second-factor code from {ip}; the password may have leaked."),
                format!("Someone entered your Orquester password from {ip} but not a valid code. Change your password."),
            ),
            SignInAlert::Lockout => (
                format!("auth: {GLOBAL_CODE_MAX_FAILS} wrong second-factor codes; signing in with a code is locked for every address for a while (latest from {ip}). Existing sessions keep working."),
                format!("Repeated wrong codes after your Orquester password (latest from {ip}): new sign-ins are paused for a while. Change your password."),
            ),
        };
        self.logger.warn(&line);
        let (factor, logger, ip) = (self.factor().clone(), self.logger.clone(), ip.to_owned());
        rt::spawn(async move {
            if let Err(error) = factor.record_failed_challenge(&ip).await
                && !error.is::<SecondFactorUnavailableError>()
            {
                logger.error(&format!("auth: could not record the failed second-factor attempt {}", error.name()));
            }
        })
        .detach();
        if let Some(push) = &self.deps.push {
            rt::spawn(push(body)).detach();
        }
    }

    /// Run one code check: refused (429, answered here: `None`) while its key's code entry is locked (or, for the public sign-in step, all code entry
    /// is), or the key already has a check in flight. The sign-in step is keyed on the IP; a management proof on the caller's session, so nothing from
    /// outside that session counts against it. A `false` result counts as a wrong code; a `true` one clears the key. Over the unix socket nothing is
    /// counted.
    async fn code_guarded(&self, request: &Request, reply: &Reply, scope: CodeScope, check: impl Future<Output = Result<bool>>) -> Result<Option<bool>> {
        if self.deps.mode == AuthRouteMode::Local {
            return check.await.map(Some);
        }
        let ip = client_ip(request);
        let sign_in = scope == CodeScope::SignIn;
        let (throttle, key, in_flight) = match session_id(request).filter(|_| !sign_in) {
            Some(id) => (&self.session_code_throttle, id.clone(), format!("session:{id}")),
            None => (&self.code_throttle, ip.clone(), format!("code:{ip}")),
        };
        let everyone = if sign_in { self.global_code_throttle.retry_after_ms(EVERY_IP) } else { 0 };
        let retry_after_ms = throttle.retry_after_ms(&key).max(everyone);
        if retry_after_ms > 0 || self.checking.borrow().contains(&in_flight) {
            retry_after(reply, retry_after_ms);
            refuse(reply, 429, auth_error_codes::TOO_MANY_ATTEMPTS, "Too many wrong codes. Try again later.")?;
            return Ok(None);
        }
        self.checking.borrow_mut().insert(in_flight.clone());
        let checked = check.await;
        match &checked {
            Ok(true) => {
                throttle.record_success(&key);
                // Only the owner can produce a right code, so a completed sign-in also clears the global count: their own typos, spread over months,
                // must not add up to a lockout. Its strikes stay, so an attack that resumes afterwards still meets a doubled lockout.
                if sign_in {
                    self.global_code_throttle.clear_fails(EVERY_IP);
                }
            }
            Ok(false) => {
                throttle.record_failure(&key, true);
                if sign_in {
                    self.global_code_throttle.record_failure(EVERY_IP, true);
                    if self.global_code_throttle.retry_after_ms(EVERY_IP) > 0 {
                        self.alert_owner(&ip, SignInAlert::Lockout);
                    }
                }
            }
            Err(_) => {}
        }
        self.checking.borrow_mut().shift_remove(&in_flight);
        checked.map(Some)
    }

    /// Re-prove the owner on the remote transport: the password, then, when `need_code`, a code, each against the caller session's own limits only.
    /// Answers 403 / 429 itself and returns false; over the unix socket always true.
    async fn prove_owner(&self, request: &Request, reply: &Reply, need_code: bool) -> Result<bool> {
        if self.deps.mode == AuthRouteMode::Local {
            return Ok(true);
        }
        let body = request.body();
        let Some(password) = text(&body, "password").filter(|password| !password.is_empty() && str16::len(password) <= PASSWORD_MAX) else {
            invalid_proof(reply, ProofField::Password)?;
            return Ok(false);
        };
        let credentials = (self.deps.credentials)();
        match self.guarded(request, reply, password_matches(&credentials, None, password), session_id(request)).await? {
            None => return Ok(false),
            Some(false) => {
                invalid_proof(reply, ProofField::Password)?;
                return Ok(false);
            }
            Some(true) => {}
        }
        if !need_code {
            return Ok(true);
        }
        let Some(code) = text(&body, "code").filter(|code| !str16::trim(code).is_empty() && str16::len(code) <= CODE_MAX) else {
            invalid_proof(reply, ProofField::Code)?;
            return Ok(false);
        };
        match self.code_guarded(request, reply, CodeScope::Management, self.factor().verify(code)).await? {
            None => Ok(false),
            Some(false) => {
                invalid_proof(reply, ProofField::Code)?;
                Ok(false)
            }
            Some(true) => Ok(true),
        }
    }

    fn issue_challenge(&self, ip: String, password_hash: String, label: String) -> AuthSecondFactorChallenge {
        let at = self.now();
        let mut challenges = self.challenges.borrow_mut();
        challenges.retain(|_, challenge| challenge.expires_at > at);
        // Map order is age order: the first match is the oldest.
        fn evict_oldest_of(challenges: &mut IndexMap<String, Rc<Challenge>>, from: &str) {
            if let Some(index) = challenges.values().position(|challenge| challenge.ip == from) {
                challenges.shift_remove_index(index);
            }
        }
        while challenges.values().filter(|challenge| challenge.ip == ip).count() >= CHALLENGES_PER_IP_MAX {
            evict_oldest_of(&mut challenges, &ip);
        }
        while challenges.len() >= CHALLENGES_MAX {
            let mut counts = IndexMap::<&str, usize>::new();
            for challenge in challenges.values() {
                *counts.entry(&challenge.ip).or_default() += 1;
            }
            let most = counts.values().max().copied();
            let busiest: Vec<&str> = counts.iter().filter(|(_, count)| Some(**count) == most).map(|(ip, _)| *ip).collect();
            let victim = busiest[busiest.len() / 2].to_owned();
            evict_oldest_of(&mut challenges, &victim);
        }
        let challenge = base64::encode_url(crypto::random_bytes(32));
        let expires_at = at + CHALLENGE_TTL_MS;
        challenges.insert(crypto::sha256_hex(&challenge), Rc::new(Challenge { ip, password_hash, label, expires_at, attempts: Cell::new(0) }));
        AuthSecondFactorChallenge { second_factor_required: true, challenge, expires_at: date::iso(expires_at) }
    }

    fn info(&self) -> AuthInfoResponse {
        let auth_required = self.deps.mode == AuthRouteMode::Remote && non_empty((self.deps.credentials)().password_hash.as_deref()).is_some();
        AuthInfoResponse { auth_required, requires_username: auth_required }
    }

    async fn login(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        let body = request.body();
        let password = text(&body, "password").filter(|password| !password.is_empty() && str16::len(password) <= PASSWORD_MAX);
        let Some(password) = password.filter(|_| !not_text(&body, "username")) else {
            return refuse(reply, 400, "INVALID_REQUEST", "`password` (and an optional `username`) must be strings.");
        };
        let credentials = (self.deps.credentials)();
        let Some(password_hash) = non_empty(credentials.password_hash.as_deref()) else {
            return refuse(reply, 409, "AUTH_DISABLED", "No password is set for remote access.");
        };
        let check = password_matches(&credentials, Some(text(&body, "username")), password);
        match self.guarded(request, reply, check, None).await? {
            None => return Ok(Payload::Reply),
            Some(false) => return refuse(reply, 401, "INVALID_CREDENTIALS", "Incorrect username or password."),
            Some(true) => {}
        }
        let user_agent = request.header("user-agent");
        let label = clean_label(text(&body, "label"), &device_label_from_user_agent(user_agent.as_deref()));
        // A second factor that cannot be read never lets a password alone through (fail closed). With it on, the password alone never yields a token
        // remotely (over the socket it does: trusted local control).
        if self.factor().is_unavailable() {
            return factor_unavailable(reply);
        }
        if self.deps.mode == AuthRouteMode::Remote && self.factor().is_enabled() {
            return Ok(Payload::json(&self.issue_challenge(client_ip(request), password_hash.to_owned(), label)));
        }
        // Bound to the hash bcrypt checked: a password change that landed meanwhile refuses it.
        match self.deps.store.create(AuthSessionKind::Device, &label, Some(password_hash)).await {
            Ok(issued) => Ok(Payload::json(&issued)),
            Err(error) if error.is::<StalePasswordError>() => refuse(reply, 401, "INVALID_CREDENTIALS", error.message()),
            Err(error) if error.is::<AuthSessionsUnavailableError>() => sessions_unavailable(reply),
            Err(error) => Err(error),
        }
    }

    async fn second_factor_login(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        let body = request.body();
        let token = text(&body, "challenge").filter(|challenge| str16::len(challenge) <= 200);
        let code = text(&body, "code").filter(|code| str16::len(code) <= CODE_MAX);
        let (Some(token), Some(code), false) = (token, code, not_text(&body, "label")) else {
            return refuse(reply, 400, "INVALID_REQUEST", "`challenge` and `code` must be strings.");
        };
        let ip = client_ip(request);
        let key = crypto::sha256_hex(token);
        let forget = || drop(self.challenges.borrow_mut().shift_remove(&key));
        let found = self.challenges.borrow().get(&key).cloned();
        let Some(challenge) = found.filter(|found| found.expires_at > self.now() && found.attempts.get() < CHALLENGE_MAX_ATTEMPTS) else {
            forget();
            return challenge_expired(reply);
        };
        // Another address's challenge is refused but left alone: only its own IP may use it up.
        if challenge.ip != ip {
            return challenge_expired(reply);
        }
        // A password change, or the factor turned off since the password step, voids it.
        if (self.deps.credentials)().password_hash.as_ref() != Some(&challenge.password_hash) || !self.factor().is_enabled() {
            forget();
            return challenge_expired(reply);
        }
        match self.code_guarded(request, reply, CodeScope::SignIn, self.factor().verify(code)).await? {
            None => return Ok(Payload::Reply),
            Some(false) => {
                challenge.attempts.set(challenge.attempts.get() + 1);
                if challenge.attempts.get() == 1 {
                    self.alert_owner(&ip, SignInAlert::WrongCode);
                }
                if challenge.attempts.get() >= CHALLENGE_MAX_ATTEMPTS {
                    forget();
                }
                return refuse(reply, 401, auth_error_codes::INVALID_CODE, "That code didn't work.");
            }
            Some(true) => {}
        }
        forget();
        let label = clean_label(text(&body, "label"), &challenge.label);
        match self.deps.store.create(AuthSessionKind::Device, &label, Some(&challenge.password_hash)).await {
            Ok(issued) => Ok(Payload::json(&issued)),
            Err(error) if error.is::<StalePasswordError>() => challenge_expired(reply),
            Err(error) if error.is::<AuthSessionsUnavailableError>() => sessions_unavailable(reply),
            Err(error) => Err(error),
        }
    }

    async fn setup(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        if self.factor().is_unavailable() {
            return factor_unavailable(reply);
        }
        if self.factor().is_enabled() {
            return enabled_already(reply);
        }
        if !self.prove_owner(request, reply, false).await? {
            return Ok(Payload::Reply);
        }
        let at = self.now();
        let secret = generate_totp_secret();
        let expires_at = at + PENDING_SETUP_TTL_MS;
        {
            let mut pending = self.pending_setups.borrow_mut();
            pending.retain(|_, pending| pending.expires_at > at);
            pending.insert(setup_key(request), PendingSetup { secret: secret.clone(), expires_at });
        }
        let host_header = request.header("host").unwrap_or_default();
        let host = str16::slice(str16::trim(&host_header), 0, 255);
        let username = (self.deps.credentials)().username;
        let otpauth_uri = otpauth_uri(OtpauthUriInput { secret: &secret, username: &username, host: non_empty(Some(&host)).unwrap_or("orquester") });
        Ok(Payload::json(&AuthSecondFactorSetupResponse { otpauth_uri, expires_at: date::iso(expires_at), secret }))
    }

    async fn enable(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        let body = request.body();
        let Some(code) = text(&body, "code").filter(|code| str16::len(code) <= CODE_MAX) else {
            return refuse(reply, 400, "INVALID_REQUEST", "`code` must be a string.");
        };
        if self.factor().is_unavailable() {
            return factor_unavailable(reply);
        }
        if self.factor().is_enabled() {
            return enabled_already(reply);
        }
        let setup_key = setup_key(request);
        let pending = self.pending_setups.borrow().get(&setup_key).cloned();
        let Some(pending) = pending.filter(|pending| pending.expires_at > self.now()) else {
            self.pending_setups.borrow_mut().shift_remove(&setup_key);
            return refuse(reply, 409, auth_error_codes::NO_PENDING_SETUP, "Set-up timed out. Start again.");
        };
        let result = RefCell::new(SecondFactorEnableResult::InvalidCode);
        let check = async {
            let enabled = self.factor().enable(&pending.secret, code).await?;
            let ok = enabled != SecondFactorEnableResult::InvalidCode;
            result.replace(enabled);
            Ok(ok)
        };
        if self.code_guarded(request, reply, CodeScope::Management, check).await?.is_none() {
            return Ok(Payload::Reply);
        }
        let recovery_codes = match result.into_inner() {
            SecondFactorEnableResult::InvalidCode => return invalid_proof(reply, ProofField::Code),
            SecondFactorEnableResult::Enabled => return enabled_already(reply),
            SecondFactorEnableResult::Codes(codes) => codes,
        };
        self.pending_setups.borrow_mut().shift_remove(&setup_key);
        // Sessions from before the factor go; the caller just proved password and code. API tokens stay. The factor is on, so its recovery codes are
        // answered whatever this does: the owner must never be left with a factor whose codes they have not seen.
        if let Err(error) = self.deps.store.revoke_devices_except(session_id(request).as_deref()).await {
            self.logger.error(&format!("auth: two-step sign-in is on, but signing out the other devices failed {}", error.name()));
        }
        Ok(Payload::json(&AuthRecoveryCodesResponse { recovery_codes }))
    }

    async fn recovery_codes(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        if self.factor().is_unavailable() {
            return factor_unavailable(reply);
        }
        if !self.factor().is_enabled() {
            return factor_disabled(reply);
        }
        if !self.prove_owner(request, reply, true).await? {
            return Ok(Payload::Reply);
        }
        match self.factor().regenerate_recovery_codes().await? {
            Some(recovery_codes) => Ok(Payload::json(&AuthRecoveryCodesResponse { recovery_codes })),
            None => factor_disabled(reply),
        }
    }

    async fn disable(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        if self.factor().is_unavailable() {
            return factor_unavailable(reply);
        }
        if !self.factor().is_enabled() {
            return factor_disabled(reply);
        }
        if !self.prove_owner(request, reply, true).await? {
            return Ok(Payload::Reply);
        }
        if !self.factor().disable().await? {
            return factor_disabled(reply);
        }
        reply.code(204).send(())
    }

    async fn verify_password(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        let body = request.body();
        let Some(password) = text(&body, "password").filter(|password| str16::len(password) <= PASSWORD_MAX) else {
            return refuse(reply, 400, "INVALID_REQUEST", "`password` must be a string.");
        };
        let credentials = (self.deps.credentials)();
        if non_empty(credentials.password_hash.as_deref()).is_none() {
            return Ok(Payload::json(&VerifyPasswordResponse { ok: false }));
        }
        // A wrong retype answers `ok: false`, never 401: the caller's session is still good.
        match self.guarded(request, reply, password_matches(&credentials, None, password), None).await? {
            None => Ok(Payload::Reply),
            Some(ok) => Ok(Payload::json(&VerifyPasswordResponse { ok })),
        }
    }

    async fn create_token(&self, request: &Request, reply: &Reply) -> Result<Payload> {
        let body = request.body();
        let Some(label) = text(&body, "label").filter(|label| !str16::trim(label).is_empty()) else {
            return refuse(reply, 400, "INVALID_REQUEST", "Name the token (`label`).");
        };
        // A stolen device session must not turn itself into a permanent credential: remotely the owner re-proves the password, and a code while the
        // factor is on.
        if self.deps.mode == AuthRouteMode::Remote && self.factor().is_unavailable() {
            return factor_unavailable(reply);
        }
        if !self.prove_owner(request, reply, self.factor().is_enabled()).await? {
            return Ok(Payload::Reply);
        }
        match self.deps.store.create(AuthSessionKind::Api, label, None).await {
            Ok(issued) => Ok(Payload::json(&issued)),
            Err(error) if error.is::<AuthSessionsUnavailableError>() => sessions_unavailable(reply),
            Err(error) => Err(error),
        }
    }
}

fn setup_key(request: &Request) -> String {
    session_id(request).unwrap_or_else(|| LOCAL_SETUP_KEY.to_owned())
}

/// Every route of `auth_routes`, on one transport's app.
pub fn register_auth_routes(app: &Fastify, deps: AuthRouteDeps) {
    let routes = Rc::new(AuthRoutes::new(deps));
    macro_rules! route {
        ($method:ident, $path:expr, |$routes:ident, $request:ident, $reply:ident| $run:expr) => {{
            let routes = routes.clone();
            app.$method($path, move |request, reply| {
                let routes = routes.clone();
                async move {
                    let ($routes, $request, $reply) = (&routes, &request, &reply);
                    $run
                }
            });
        }};
    }
    route!(get, auth_routes::INFO, |routes, _request, _reply| Ok(Payload::json(&routes.info())));
    route!(post, auth_routes::LOGIN, |routes, request, reply| routes.login(request, reply).await);
    route!(post, auth_routes::SECOND_FACTOR_LOGIN, |routes, request, reply| {
        routes.or_unavailable(reply, routes.second_factor_login(request, reply).await)
    });
    route!(get, auth_routes::SECOND_FACTOR, |routes, _request, _reply| Ok(Payload::json(&routes.factor().status())));
    route!(post, auth_routes::SECOND_FACTOR_SETUP, |routes, request, reply| routes.setup(request, reply).await);
    route!(post, auth_routes::SECOND_FACTOR_ENABLE, |routes, request, reply| routes.or_unavailable(reply, routes.enable(request, reply).await));
    route!(post, auth_routes::SECOND_FACTOR_RECOVERY_CODES, |routes, request, reply| {
        routes.or_unavailable(reply, routes.recovery_codes(request, reply).await)
    });
    route!(post, auth_routes::SECOND_FACTOR_DISABLE, |routes, request, reply| routes.or_unavailable(reply, routes.disable(request, reply).await));
    route!(post, auth_routes::SECOND_FACTOR_DISMISS_ALERT, |routes, _request, reply| {
        let dismissed = routes.factor().dismiss_alert().await;
        routes.or_unavailable(reply, dismissed.and_then(|()| reply.code(204).send(())))
    });
    route!(post, auth_routes::LOGOUT, |routes, request, reply| {
        let revoked = match session_id(request) {
            Some(id) => routes.deps.store.revoke(&id).await,
            None => Ok(false),
        };
        or_not_saved(reply, revoked.and_then(|_| reply.code(204).send(())))
    });
    route!(post, auth_routes::VERIFY_PASSWORD, |routes, request, reply| routes.verify_password(request, reply).await);
    route!(get, auth_routes::SESSIONS, |routes, request, _reply| {
        Ok(Payload::json(&AuthSessionsResponse { sessions: routes.deps.store.list(session_id(request).as_deref()) }))
    });
    route!(post, auth_routes::REVOKE_OTHERS, |routes, request, reply| {
        let revoked = routes.deps.store.revoke_all_except(session_id(request).as_deref()).await;
        or_not_saved(reply, revoked.map(|revoked| Payload::json(&RevokeAuthSessionsResponse { revoked })))
    });
    route!(delete, &format!("{}/:id", auth_routes::SESSIONS), |routes, request, reply| {
        let answer = match routes.deps.store.revoke(request.param("id")).await {
            Ok(true) => reply.code(204).send(()),
            Ok(false) => refuse(reply, 404, "NOT_FOUND", "No such session."),
            Err(error) => Err(error),
        };
        or_not_saved(reply, answer)
    });
    route!(post, auth_routes::TOKENS, |routes, request, reply| routes.or_unavailable(reply, routes.create_token(request, reply).await));
}
