//! The token broker's rules: only access tokens leave, box sessions never count as refreshers, concurrent
//! requests share one refresh, a host-local holder's CLI re-reads the file (the daemon refreshes above the floor, or with no usable
//! token left; a Claude CLI holding its refresh lock is waited for), invalid_grant reaches the box.
use super::*;
use crate::boxes::broker::testing::*;
use orq_api_5::api_pkg::BoxTokenAgent::{Claude, Codex, Grok};
use rt::abort::AbortController;
use serde_json::json;
use std::collections::HashSet;

const CLAUDE_ID: &str = "11111111-1111-4111-8111-111111111111";
const CODEX_ID: &str = "22222222-2222-4222-8222-222222222222";
const GROK_ID: &str = "33333333-3333-4333-8333-333333333333";

fn claude_path() -> String {
    format!("{}/.credentials.json", home_of(Claude, CLAUDE_ID))
}
fn codex_path() -> String {
    format!("{}/auth.json", home_of(Codex, CODEX_ID))
}
fn grok_path() -> String {
    format!("{}/auth.json", home_of(Grok, GROK_ID))
}
fn claude_lock() -> String {
    format!("{}/.oauth_refresh.lock", home_of(Claude, CLAUDE_ID))
}
fn claude(access_token: &str, expires_at: i64) -> String {
    claude_creds(access_token, expires_at, None)
}

fn session(id: &str, project_path: &str, account_id: &str) -> TokenBrokerSession {
    TokenBrokerSession { id: id.into(), project_path: project_path.into(), account_id: Some(account_id.into()) }
}

fn world() -> BrokerWorld {
    let w = broker_world();
    for (id, agent) in [(CLAUDE_ID, Claude), (CODEX_ID, Codex), (GROK_ID, Grok)] {
        w.accounts.borrow_mut().insert(id.into(), BrokerWorldAccount { id: id.into(), agent });
    }
    // One chat per account in the box's project.
    *w.sessions.borrow_mut() =
        vec![session("chat-claude", "/ws/w/p", CLAUDE_ID), session("chat-codex", "/ws/w/p", CODEX_ID), session("chat-grok", "/ws/w/p/sub", GROK_ID)];
    w
}

fn request(agent: BoxAgentId, account_id: &str) -> AgentTokenRequest {
    AgentTokenRequest { box_id: "box-1".into(), agent, account_id: account_id.into(), min_valid_seconds: None, rejected_access_token: None }
}
fn rejecting(agent: BoxAgentId, account_id: &str, token: &str) -> AgentTokenRequest {
    AgentTokenRequest { rejected_access_token: Some(token.into()), ..request(agent, account_id) }
}
fn lent_request() -> LentTokenRequest {
    LentTokenRequest { box_id: "box-1".into(), agent: Claude, account_id: CLAUDE_ID.into(), min_valid_seconds: None }
}

/// `broker.getToken(request, signal)` without awaiting it.
fn start(broker: &Rc<dyn AgentTokenBroker>, request: AgentTokenRequest, signal: AbortSignal) -> Promise<Result<AgentTokenGrant>> {
    let broker = broker.clone();
    rt::spawn(async move { broker.get_token(request, signal).await })
}

fn assert_refused<T: std::fmt::Debug>(result: Result<T>, code: AgentTokenErrorCode, status: i64) {
    let error = result.unwrap_err();
    let refused = error.downcast_ref::<AgentTokenError>().unwrap_or_else(|| panic!("expected AgentTokenError, got {error}"));
    assert_eq!((refused.code, refused.status), (code, status));
}

fn call(agent: BoxAgentId, id: &str, allow_held: bool) -> RefreshCall {
    RefreshCall { agent, id: id.into(), allow_held }
}
fn calls(w: &BrokerWorld) -> Vec<RefreshCall> {
    w.refresh_calls.borrow().clone()
}

async fn turns(count: usize) {
    for _ in 0..count {
        rt::promise::tick().await;
    }
}

/// Every refresh waits for the gate, then does what it did before.
fn gate_refreshes(w: &BrokerWorld) -> Deferred<()> {
    let gate = Deferred::new();
    let (opened, original) = (gate.promise(), w.refresh_impl.borrow().clone());
    *w.refresh_impl.borrow_mut() = Rc::new(move |agent, id| {
        let (opened, original) = (opened.clone(), original.clone());
        Box::pin(async move {
            opened.await;
            original(agent, id).await
        })
    });
    gate
}
fn refresh_answers(w: &BrokerWorld, outcome: AccountRefreshOutcome) {
    *w.refresh_impl.borrow_mut() = Rc::new(move |_, _| Box::pin(async move { Ok(outcome) }));
}
/// A refresh that writes the Claude account a login named by `name` (given how many refreshes ran) living `minutes`.
fn refresh_writes(w: &BrokerWorld, name: impl Fn(usize) -> String + 'static, minutes: i64) {
    let (files, clock, calls) = (w.files.clone(), w.clock.clone(), w.refresh_calls.clone());
    *w.refresh_impl.borrow_mut() = Rc::new(move |_, id| {
        let path = format!("{}/.credentials.json", home_of(Claude, &id));
        files.write(&path, &claude(&name(calls.borrow().len()), clock.get() + minutes * MIN));
        Box::pin(async { Ok(AccountRefreshOutcome::Refreshed) })
    });
}

/// a fresh token is handed out as is, with only the access token and non-secret facts
#[rt::test]
async fn a_fresh_token_is_handed_out_as_is() {
    let w = world();
    w.files.write(&claude_path(), &claude("claude-access-A", NOW + 5 * 60 * MIN));
    w.files.write(&codex_path(), &codex_auth((NOW + 10 * 24 * 60 * MIN) / 1000, None));
    w.files.write(&grok_path(), &grok_auth("grok-access-A", NOW + 3 * 60 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());

    let claude = json::to_value(&broker.get_token(request(Claude, CLAUDE_ID), AbortSignal::never()).await.unwrap());
    assert_eq!(
        claude,
        json!({
            "accessToken": "claude-access-A",
            "expiresAt": NOW + 5 * 60 * MIN,
            "extra": {
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_20x",
                "scopes": "user:inference user:profile user:sessions:claude_code",
            },
        })
    );
    let codex = json::to_value(&broker.get_token(request(Codex, CODEX_ID), AbortSignal::never()).await.unwrap());
    let mut keys: Vec<&String> = codex.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["accessToken", "expiresAt", "extra"]);
    assert_eq!(codex["extra"], json!({ "chatgptAccountId": "ws-1" }), "tokens.account_id wins over the claim");
    let grok = json::to_value(&broker.get_token(request(Grok, GROK_ID), AbortSignal::never()).await.unwrap());
    assert_eq!(grok, json!({ "accessToken": "grok-access-A", "expiresAt": NOW + 3 * 60 * MIN }));

    for grant in [claude, codex, grok] {
        assert!(!json::stringify(&grant).contains("SECRET"), "no refresh token, id token or MCP secret in a grant");
    }
    assert_eq!(calls(&w), []);
    assert_eq!(w.files.watcher_count(&claude_path()), 0, "the watch ends with the request");
}

/// a token below minValidSeconds is refreshed when no host-local session holds the account
#[rt::test]
async fn a_short_token_is_refreshed_when_nothing_holds_the_account() {
    let w = world();
    w.files.write(&claude_path(), &claude("claude-access-OLD", NOW + (DEFAULT_MIN_VALID_SECONDS * 1000 - MIN)));
    let broker = create_agent_token_broker(w.deps.clone());
    let grant = broker.get_token(request(Claude, CLAUDE_ID), AbortSignal::never()).await.unwrap();
    assert_eq!(grant.access_token, "claude-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, false)]);

    // A caller asking for less life does not trigger one.
    w.files.write(&claude_path(), &claude("claude-access-SHORT", NOW + 20 * MIN));
    let short = AgentTokenRequest { min_valid_seconds: Some(10.0 * 60.0), ..request(Claude, CLAUDE_ID) };
    assert_eq!(broker.get_token(short, AbortSignal::never()).await.unwrap().access_token, "claude-access-SHORT");
    assert_eq!(calls(&w).len(), 1);
}

async fn three_share_one_refresh(w: &BrokerWorld, request: AgentTokenRequest) {
    let gate = gate_refreshes(w);
    let broker = create_agent_token_broker(w.deps.clone());
    let requests: Vec<_> = (0..3).map(|_| start(&broker, request.clone(), AbortSignal::never())).collect();
    settle(|| !w.refresh_calls.borrow().is_empty()).await.unwrap();
    gate.resolve(());
    let grants = rt::promise::all(requests).await.unwrap();
    assert_eq!(calls(w).len(), 1, "one refresh for three requests");
    assert_eq!(grants.iter().map(|grant| grant.access_token.as_str()).collect::<HashSet<_>>(), HashSet::from(["grok-access-NEW"]));
}

/// concurrent requests for one account share one refresh
#[rt::test]
async fn concurrent_requests_share_one_refresh() {
    let w = world();
    w.files.write(&grok_path(), &grok_auth("grok-access-OLD", NOW + MIN));
    three_share_one_refresh(&w, request(Grok, GROK_ID)).await;
}

/// a host-local Codex or Grok holder: refreshed above the floor; below it a usable token goes out, and with none the daemon refreshes
#[rt::test]
async fn a_host_local_codex_or_grok_holder() {
    type Write = fn(i64, &str) -> String;
    let codex: Write = |at, label| codex_auth(at.div_euclid(1000), Some(label));
    let grok: Write = |at, label| grok_auth(&format!("grok-access-{label}"), at);
    for (agent, account_id, path, write) in [(Codex, CODEX_ID, codex_path(), codex), (Grok, GROK_ID, grok_path(), grok)] {
        let w = world();
        w.host_local.borrow_mut().insert(account_id.into());
        let broker = create_agent_token_broker(w.deps.clone());
        let ask = async || broker.get_token(request(agent, account_id), AbortSignal::never()).await.unwrap().expires_at;

        // 37 min left: short of minValidSeconds, far outside the CLI's own 5-minute window, and the CLI re-reads its file before
        // spending its own refresh token.
        w.files.write(&path, &write(NOW + 37 * MIN, "old"));
        assert_eq!(ask().await, Some(NOW + 8 * 60 * MIN), "{agent}");
        assert_eq!(calls(&w), [call(agent, account_id, true)]);

        // Below the floor, still good for 8 minutes: handed out as is, as the CLI may be renewing.
        w.refresh_calls.borrow_mut().clear();
        w.files.write(&path, &write(NOW + 8 * MIN, "left"));
        assert_eq!(ask().await, Some(NOW + 8 * MIN), "{agent}");
        assert_eq!(calls(&w), []);

        // Nearly spent, or already expired: the box fails without a renewal, so the daemon renews it.
        for at in [NOW + 4 * MIN, NOW - 60 * MIN] {
            w.refresh_calls.borrow_mut().clear();
            w.files.write(&path, &write(at, "spent"));
            assert_eq!(ask().await, Some(NOW + 8 * 60 * MIN), "{agent}");
            assert_eq!(calls(&w), [call(agent, account_id, true)]);
        }
    }
}

/// a host-local Claude holder: refreshed above the floor or with nothing usable left, never while its CLI holds the refresh lock
#[rt::test]
async fn a_host_local_claude_holder() {
    let w = world();
    w.host_local.borrow_mut().insert(CLAUDE_ID.into());
    let broker = create_agent_token_broker(w.deps.clone());
    let ask = async || broker.get_token(request(Claude, CLAUDE_ID), AbortSignal::never()).await.unwrap().access_token;
    let write = |token: &str, left: i64| w.files.write(&claude_path(), &claude(token, NOW + left));

    // 30 min left: the CLI cannot be refreshing (it does inside the last 5) and it adopts the file.
    write("claude-access-OLD", 30 * MIN);
    assert_eq!(ask().await, "claude-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, true)]);

    // Below the floor: no refresh; the token, still good for 9 minutes, is handed out as is.
    w.refresh_calls.borrow_mut().clear();
    write("claude-access-OLD", 9 * MIN);
    assert_eq!(ask().await, "claude-access-OLD");
    assert_eq!(calls(&w), []);

    // Below the floor and nearly spent: refreshed.
    write("claude-access-OLD", 4 * MIN);
    assert_eq!(ask().await, "claude-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, true)]);

    // The CLI holds its refresh lock (fresh mtime): no refresh. A usable token goes out...
    w.refresh_calls.borrow_mut().clear();
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 2_000);
    write("claude-access-OLD", 30 * MIN);
    assert_eq!(ask().await, "claude-access-OLD");
    // ...and with none the request waits for the CLI's rewrite.
    write("claude-access-OLD", 4 * MIN);
    let locked = start(&broker, request(Claude, CLAUDE_ID), AbortSignal::never());
    settle(|| w.files.watcher_count(&claude_path()) == 1).await.unwrap();
    turns(20).await;
    assert!(!locked.is_settled(), "still waiting");
    // An unrelated rewrite (still short) does not end the wait.
    write("claude-access-OLD2", 3 * MIN);
    turns(20).await;
    assert!(!locked.is_settled());
    w.files.write(&claude_path(), &claude_creds("claude-access-CLI", NOW + 8 * 60 * MIN, Some("claude-refresh-CLI-SECRET")));
    assert_eq!(locked.await.unwrap().access_token, "claude-access-CLI");
    assert_eq!(calls(&w), [], "the daemon spent nothing");
    assert_eq!(w.files.watcher_count(&claude_path()), 0);

    // A stale lock (a crashed CLI) does not block.
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 5 * MIN);
    write("claude-access-OLD", 30 * MIN);
    assert_eq!(ask().await, "claude-access-NEW");
}

/// a waiting request whose CLI releases its refresh lock without a new token, or leaves it to go stale: the daemon refreshes then
#[rt::test(paused)]
async fn a_wait_ends_with_the_refresh_lock() {
    let w = world();
    w.host_local.borrow_mut().insert(CLAUDE_ID.into());
    let broker = create_agent_token_broker(w.deps.clone());
    // A request that found the lock 2 s old, once it waits.
    let waiting = async || {
        w.refresh_calls.borrow_mut().clear();
        w.files.lock_ages.borrow_mut().insert(claude_lock(), 2_000);
        w.files.write(&claude_path(), &claude("claude-access-OLD", NOW + 4 * MIN));
        let pending = start(&broker, request(Claude, CLAUDE_ID), AbortSignal::never());
        settle(|| w.files.watcher_count(&claude_lock()) == 1).await.unwrap();
        turns(20).await;
        pending
    };

    // Its refresh failed: the lock is gone, the file as it was.
    let released = waiting().await;
    assert_eq!(calls(&w), [], "the CLI may be renewing");
    w.files.release_lock(&claude_lock());
    assert_eq!(released.await.unwrap().access_token, "claude-access-NEW");

    // It crashed: nothing touches the lock again.
    let crashed = waiting().await;
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 60_000);
    rt::time::advance(57_999).await;
    assert_eq!(calls(&w), []);
    rt::time::advance(1).await;
    assert_eq!(crashed.await.unwrap().access_token, "claude-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, true)]);
    assert_eq!(w.files.watcher_count(&claude_lock()), 0);
}

/// a waiting request whose holder's session ends: the daemon refreshes then
#[rt::test]
async fn a_wait_ends_with_the_holders_session() {
    let w = world();
    w.host_local.borrow_mut().insert(CLAUDE_ID.into());
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 2_000);
    w.files.write(&claude_path(), &claude("claude-access-OLD", NOW + 2 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let pending = start(&broker, request(Claude, CLAUDE_ID), AbortSignal::never());
    settle(|| w.files.watcher_count(&claude_path()) == 1).await.unwrap();
    turns(20).await;
    assert_eq!(calls(&w), []);

    w.host_local.borrow_mut().shift_remove(CLAUDE_ID);
    w.sessions_changed();
    assert_eq!(pending.await.unwrap().access_token, "claude-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, false)]);
}

/// a wait ends with TOKEN_WAIT_TIMEOUT when the request's signal aborts
#[rt::test]
async fn a_wait_ends_with_the_requests_signal() {
    let w = world();
    w.host_local.borrow_mut().insert(CLAUDE_ID.into());
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 2_000);
    w.files.write(&claude_path(), &claude("claude-access-OLD", NOW + MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let controller = AbortController::new();
    let pending = start(&broker, request(Claude, CLAUDE_ID), controller.signal());
    settle(|| w.files.watcher_count(&claude_path()) == 1).await.unwrap();
    controller.abort();
    assert_refused(pending.await, AgentTokenErrorCode::WaitTimeout, 504);
    assert_eq!(w.files.watcher_count(&claude_path()), 0);
    assert_eq!(calls(&w), []);
}

/// invalid_grant reaches the box as TOKEN_NEEDS_REAUTH; other refresh failures as TOKEN_UNAVAILABLE
#[rt::test]
async fn refresh_failures_reach_the_box() {
    let w = world();
    w.files.write(&claude_path(), &claude("claude-access-OLD", NOW - MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    for (outcome, code, status) in [
        (AccountRefreshOutcome::InvalidGrant, AgentTokenErrorCode::NeedsReauth, 409),
        (AccountRefreshOutcome::Failed, AgentTokenErrorCode::Unavailable, 503),
        (AccountRefreshOutcome::Unavailable, AgentTokenErrorCode::Unavailable, 503),
    ] {
        refresh_answers(&w, outcome);
        assert_refused(broker.get_token(request(Claude, CLAUDE_ID), AbortSignal::never()).await, code, status);
    }
}

/// no renewal possible (no refresh token, service unreachable): a still-usable token is handed out, never a rejected or nearly spent one
#[rt::test]
async fn without_a_renewal_a_still_usable_token_is_handed_out() {
    let w = world();
    let broker = create_agent_token_broker(w.deps.clone());
    for outcome in [AccountRefreshOutcome::Unavailable, AccountRefreshOutcome::Failed] {
        refresh_answers(&w, outcome);
        // Below minValidSeconds but with 20 min left: the box gets it.
        w.files.write(&grok_path(), &grok_auth("grok-access-LEFT", NOW + 20 * MIN));
        let grant = broker.get_token(request(Grok, GROK_ID), AbortSignal::never()).await.unwrap();
        assert_eq!(grant.access_token, "grok-access-LEFT", "{outcome}");
        // The provider refused it already: never handed out again.
        let again = broker.get_token(rejecting(Grok, GROK_ID, "grok-access-LEFT"), AbortSignal::never()).await;
        assert_refused(again, AgentTokenErrorCode::Unavailable, 503);
        // Too little life left to be worth handing out.
        w.files.write(&grok_path(), &grok_auth("grok-access-SPENT", NOW + COOLDOWN_MIN_LIFE_MS - MIN));
        assert_refused(broker.get_token(request(Grok, GROK_ID), AbortSignal::never()).await, AgentTokenErrorCode::Unavailable, 503);
    }
}

/// a refresh that finds the account newly held waits for that CLI instead of spinning
#[rt::test]
async fn a_newly_held_account_is_waited_for() {
    let w = world();
    w.files.write(&codex_path(), &codex_auth((NOW + MIN) / 1000, None));
    let host_local = w.host_local.clone();
    *w.refresh_impl.borrow_mut() = Rc::new(move |_, _| {
        host_local.borrow_mut().insert(CODEX_ID.into()); // a host chat started in the sub-second window
        Box::pin(async { Ok(AccountRefreshOutcome::Held) })
    });
    let broker = create_agent_token_broker(w.deps.clone());
    let pending = start(&broker, request(Codex, CODEX_ID), AbortSignal::never());
    settle(|| w.refresh_calls.borrow().len() == 1).await.unwrap();
    turns(40).await;
    assert_eq!(calls(&w).len(), 1, "no retry loop");
    let fresh = (NOW + 9 * 24 * 60 * MIN) / 1000;
    w.files.write(&codex_path(), &codex_auth(fresh, None));
    assert_eq!(pending.await.unwrap().expires_at, Some(fresh * 1000));
}

/// authorization: managed accounts the box's own launches use, live boxes only
#[rt::test]
async fn authorization() {
    use AgentTokenErrorCode::{AccountNotFound, Forbidden, InvalidRequest, Unavailable};
    let w = world();
    w.files.write(&claude_path(), &claude("claude-access-A", NOW + 5 * 60 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let ask = async |request: AgentTokenRequest| broker.get_token(request, AbortSignal::never()).await;
    let own = || request(Claude, CLAUDE_ID);

    assert_refused(ask(request(Claude, "system")).await, Forbidden, 403);
    assert_refused(ask(AgentTokenRequest { box_id: "box-unknown".into(), ..own() }).await, Forbidden, 403);
    assert_refused(ask(request(Claude, "44444444-4444-4444-8444-444444444444")).await, AccountNotFound, 404);
    assert_refused(ask(request(Codex, CLAUDE_ID)).await, Forbidden, 403);
    let opencode = parse_token_request(&json!({ "boxId": "box-1", "agent": "opencode", "accountId": CLAUDE_ID }));
    assert_refused(opencode.map(|_| ()).map_err(rt::Error::from), InvalidRequest, 400);
    assert_refused(ask(AgentTokenRequest { min_valid_seconds: Some(-1.0), ..own() }).await, InvalidRequest, 400);

    // A host chat using the account is not this box's launch.
    *w.sessions.borrow_mut() = vec![session("chat-host", "/ws/w/other", CLAUDE_ID)];
    assert_refused(ask(own()).await, Forbidden, 403);

    // A temporary box: its owning chat's account.
    let temporary = |state: &str| StoredBox {
        id: "tmp-1".into(),
        purpose: "temporary".into(),
        project: Some(None),
        thread_id: Some(Some("chat-host".into())),
        state: state.into(),
        ..stored_box()
    };
    let from_temporary = || AgentTokenRequest { box_id: "tmp-1".into(), ..own() };
    w.boxes.borrow_mut().insert("tmp-1".into(), Rc::new(temporary("ready")));
    assert_eq!(ask(from_temporary()).await.unwrap().access_token, "claude-access-A");

    // Destroyed boxes get nothing.
    w.boxes.borrow_mut().insert("tmp-1".into(), Rc::new(temporary("destroyed")));
    assert_refused(ask(from_temporary()).await, Forbidden, 403);

    // A home that fails assert_owned_account_home is never read.
    w.sessions.borrow_mut().push(session("chat-box", "/ws/w/p", CLAUDE_ID));
    *w.files.owned_home_error.borrow_mut() = Some(AgentAccountError::new("Account home is a symlink: claude/x").into());
    assert_refused(ask(own()).await, Unavailable, 503);
}

/// a rejected access token that is still current is renewed, not handed out again
#[rt::test]
async fn a_rejected_current_token_is_renewed() {
    let w = world();
    // Days of life left, but the provider refused it (Codex's refresh request after a 401).
    w.files.write(&codex_path(), &codex_auth((NOW + 10 * 24 * 60 * MIN) / 1000, Some("refused")));
    let broker = create_agent_token_broker(w.deps.clone());
    let current = broker.get_token(request(Codex, CODEX_ID), AbortSignal::never()).await.unwrap();
    assert_eq!(calls(&w), [], "a long-lived token is handed out as is");

    let renewed = broker.get_token(rejecting(Codex, CODEX_ID, &current.access_token), AbortSignal::never()).await.unwrap();
    assert_ne!(renewed.access_token, current.access_token);
    assert_eq!(calls(&w), [call(Codex, CODEX_ID, false)]);

    // A rejected token that is no longer current (another request renewed it meanwhile): the current one, no refresh.
    let again = broker.get_token(rejecting(Codex, CODEX_ID, &current.access_token), AbortSignal::never()).await.unwrap();
    assert_eq!(again.access_token, renewed.access_token);
    assert_eq!(calls(&w).len(), 1);
}

/// the refresh cooldown: right after a refresh, asking for more life or rejecting the new token does not refresh again
#[rt::test]
async fn the_refresh_cooldown() {
    let w = world();
    // A provider whose tokens live one hour: a 60-minute minValidSeconds can never be met.
    refresh_writes(&w, |count| format!("claude-access-{count}"), 60);
    w.files.write(&claude_path(), &claude("claude-access-OLD", NOW + 20 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let ask = async |rejected: Option<&str>| {
        let request = AgentTokenRequest {
            min_valid_seconds: Some(60.0 * 60.0),
            rejected_access_token: rejected.map(str::to_owned),
            ..request(Claude, CLAUDE_ID)
        };
        broker.get_token(request, AbortSignal::never()).await.unwrap().access_token
    };

    assert_eq!(ask(None).await, "claude-access-1");
    assert_eq!(calls(&w).len(), 1);
    // 59.9 minutes left < the asked 60: without the cooldown, every call would refresh.
    w.clock.set(w.clock.get() + 6_000);
    for _ in 0..5 {
        assert_eq!(ask(None).await, "claude-access-1");
    }
    assert_eq!(ask(Some("claude-access-1")).await, "claude-access-1");
    assert_eq!(calls(&w).len(), 1, "one refresh, however often the box asks");

    // Past the cooldown, a short token is renewed again.
    w.clock.set(NOW + REFRESH_COOLDOWN_MS);
    assert_eq!(ask(None).await, "claude-access-2");
    assert_eq!(calls(&w).len(), 2);

    // Inside the cooldown but with under 5 minutes left: renewed, the cooldown never hands out a dying token.
    refresh_writes(&w, |_| "claude-access-SHORT".into(), 4);
    w.clock.set(w.clock.get() + COOLDOWN_MIN_LIFE_MS * 12);
    assert_eq!(ask(None).await, "claude-access-SHORT");
    assert_eq!(calls(&w).len(), 3);
    refresh_writes(&w, |_| "claude-access-LONG".into(), 60);
    w.clock.set(w.clock.get() + MIN);
    assert_eq!(ask(None).await, "claude-access-LONG");
    assert_eq!(calls(&w).len(), 4);
}

/// concurrent requests rejecting the same token share one refresh
#[rt::test]
async fn concurrent_rejections_share_one_refresh() {
    let w = world();
    w.files.write(&grok_path(), &grok_auth("grok-access-REFUSED", NOW + 3 * 60 * MIN));
    three_share_one_refresh(&w, rejecting(Grok, GROK_ID, "grok-access-REFUSED")).await;
}

/// a rejected token of a host-held account is renewed by the daemon, above the floor or below it
#[rt::test]
async fn a_rejected_token_of_a_held_account_is_renewed() {
    let w = world();
    w.host_local.borrow_mut().extend([CLAUDE_ID, CODEX_ID, GROK_ID].map(str::to_owned));
    w.files.write(&claude_path(), &claude("claude-access-REFUSED", NOW + 5 * 60 * MIN));
    w.files.write(&codex_path(), &codex_auth((NOW + 10 * 24 * 60 * MIN) / 1000, Some("refused")));
    w.files.write(&grok_path(), &grok_auth("grok-access-REFUSED", NOW + 8 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let ask = async |request: AgentTokenRequest| broker.get_token(request, AbortSignal::never()).await.unwrap().access_token;
    assert_eq!(ask(rejecting(Claude, CLAUDE_ID, "claude-access-REFUSED")).await, "claude-access-NEW");
    let refused = ask(request(Codex, CODEX_ID)).await;
    assert_ne!(ask(rejecting(Codex, CODEX_ID, &refused)).await, refused);
    // Below the floor: a refused token is no usable one.
    assert_eq!(ask(rejecting(Grok, GROK_ID, "grok-access-REFUSED")).await, "grok-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, true), call(Codex, CODEX_ID, true), call(Grok, GROK_ID, true)]);
}

/// a rejected token of a held Claude account whose CLI holds the refresh lock: the request waits for that CLI's rewrite
#[rt::test]
async fn a_rejected_token_waits_for_the_cli_that_holds_the_lock() {
    let w = world();
    w.host_local.borrow_mut().insert(CLAUDE_ID.into());
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 2_000);
    w.files.write(&claude_path(), &claude("claude-access-REFUSED", NOW + 5 * 60 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let pending = start(&broker, rejecting(Claude, CLAUDE_ID, "claude-access-REFUSED"), AbortSignal::never());
    settle(|| w.files.watcher_count(&claude_path()) == 1).await.unwrap();
    turns(20).await;
    assert!(!pending.is_settled(), "the refused token is not handed out again");
    assert_eq!(calls(&w), [], "the CLI is refreshing");

    w.files.write(&claude_path(), &claude("claude-access-CLI", NOW + 8 * 60 * MIN));
    assert_eq!(pending.await.unwrap().access_token, "claude-access-CLI");
    assert_eq!(calls(&w), []);
}

/// rejectedAccessToken must be a non-empty string of bounded length
#[rt::test]
async fn the_rejected_token_is_checked() {
    let w = world();
    w.files.write(&claude_path(), &claude("claude-access-A", NOW + 5 * 60 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    for rejected in [String::new(), "x".repeat(MAX_REJECTED_TOKEN_LENGTH + 1)] {
        let result = broker.get_token(rejecting(Claude, CLAUDE_ID, &rejected), AbortSignal::never()).await;
        assert_refused(result, AgentTokenErrorCode::InvalidRequest, 400);
    }
    // The typed request cannot carry a number: the check of the entry points' untyped one refuses it.
    let number = parse_token_request(&json!({ "boxId": "box-1", "agent": "claude", "accountId": CLAUDE_ID, "rejectedAccessToken": 42 }));
    assert_refused(number.map(|_| ()).map_err(rt::Error::from), AgentTokenErrorCode::InvalidRequest, 400);
    assert_eq!(calls(&w), []);
}

/// getLentToken needs the lend, not a session in the box; getToken is not widened by a lend
#[rt::test]
async fn get_lent_token_needs_the_lend() {
    use AgentTokenErrorCode::Forbidden;
    let w = world();
    w.sessions.borrow_mut().clear();
    w.files.write(&claude_path(), &claude("claude-access", NOW + 8 * 60 * MIN));
    let broker = create_agent_token_broker(w.deps.clone());
    let lent = async |request: LentTokenRequest| broker.get_lent_token(request, AbortSignal::never()).await;
    assert_refused(lent(lent_request()).await, Forbidden, 403);

    w.lent.borrow_mut().insert(format!("box-1 {CLAUDE_ID}"));
    assert_eq!(lent(lent_request()).await.unwrap().access_token, "claude-access");
    assert_refused(broker.get_token(request(Claude, CLAUDE_ID), AbortSignal::never()).await, Forbidden, 403);

    // Every other rule of get_token's holds: wrong agent, a box on its way out, the System account.
    assert_refused(lent(LentTokenRequest { agent: Codex, ..lent_request() }).await, Forbidden, 403);
    w.lent.borrow_mut().insert("box-1 system".into());
    assert_refused(lent(LentTokenRequest { account_id: "system".into(), ..lent_request() }).await, Forbidden, 403);
    w.boxes.borrow_mut().insert("box-1".into(), Rc::new(StoredBox { state: "destroying".into(), ..stored_box() }));
    assert_refused(lent(lent_request()).await, Forbidden, 403);
}

/// getLentToken refuses an agent that is not lendable
#[rt::test]
async fn get_lent_token_refuses_an_agent_that_is_not_lendable() {
    let w = world();
    w.files.write(&grok_path(), &grok_auth("grok-access", NOW + 8 * 60 * MIN));
    w.lent.borrow_mut().insert(format!("box-1 {GROK_ID}"));
    let broker = create_agent_token_broker(w.deps.clone());
    let request = LentTokenRequest { agent: Grok, account_id: GROK_ID.into(), ..lent_request() };
    assert_refused(broker.get_lent_token(request, AbortSignal::never()).await, AgentTokenErrorCode::Forbidden, 403);
}

/// a refused token named to getLentToken cannot force a renewal
#[rt::test]
async fn a_refused_token_named_to_get_lent_token_forces_nothing() {
    let w = world();
    w.files.write(&claude_path(), &claude("claude-access", NOW + 8 * 60 * MIN));
    w.lent.borrow_mut().insert(format!("box-1 {CLAUDE_ID}"));
    let broker = create_agent_token_broker(w.deps.clone());
    let forged = json!({ "boxId": "box-1", "agent": "claude", "accountId": CLAUDE_ID, "rejectedAccessToken": "claude-access" });
    let grant = broker.get_lent_token(json::from_value(forged).unwrap(), AbortSignal::never()).await.unwrap();
    assert_eq!(grant.access_token, "claude-access");
    assert_eq!(calls(&w), []);
}

/// getLentToken shares the loop: an expiring token is refreshed once, and a wait on a holder's CLI ends with the signal
#[rt::test]
async fn get_lent_token_shares_the_loop() {
    let w = world();
    w.files.write(&claude_path(), &claude("claude-old", NOW + 10 * MIN));
    w.lent.borrow_mut().insert(format!("box-1 {CLAUDE_ID}"));
    let broker = create_agent_token_broker(w.deps.clone());
    let grant = broker.get_lent_token(lent_request(), AbortSignal::never()).await.unwrap();
    assert_eq!(grant.access_token, "claude-access-NEW");
    assert_eq!(calls(&w).len(), 1);

    // A Claude CLI on this host is renewing right now and no token is usable: the request waits for it.
    w.files.write(&claude_path(), &claude("claude-gone", NOW));
    w.host_local.borrow_mut().insert(CLAUDE_ID.into());
    w.files.lock_ages.borrow_mut().insert(claude_lock(), 0);
    let end = AbortController::new();
    let (lender, signal) = (broker.clone(), end.signal());
    let waiting = rt::spawn(async move { lender.get_lent_token(lent_request(), signal).await });
    settle(|| w.files.watcher_count(&claude_path()) == 1).await.unwrap();
    end.abort();
    assert_refused(waiting.await, AgentTokenErrorCode::WaitTimeout, 504);
    assert_eq!(w.files.watcher_count(&claude_path()), 0);
}

/// Not in TS: an expiry far out of a number's integer range counts as long past, and never as life left
#[rt::test]
async fn an_expiry_out_of_range_is_long_past() {
    let w = world();
    w.files.write(&claude_path(), r#"{"claudeAiOauth":{"accessToken":"claude-access-ODD","expiresAt":-1e300}}"#);
    let broker = create_agent_token_broker(w.deps.clone());
    let grant = broker.get_token(request(Claude, CLAUDE_ID), AbortSignal::never()).await.unwrap();
    assert_eq!(grant.access_token, "claude-access-NEW");
    assert_eq!(calls(&w), [call(Claude, CLAUDE_ID, false)]);
}
