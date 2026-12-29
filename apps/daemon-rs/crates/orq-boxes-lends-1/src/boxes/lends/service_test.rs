//! Port of apps/daemon/src/boxes/lends/service.test.ts
//!
//! Lending, through the service with a real broker, a real box store and files on a local "VM": what reaches the VM, that it stays current with nothing
//! asking, and every way a lend ends.
use super::super::testing::{BOX, HOUR, ID_TOKEN_MARKER, LendWorld, MIN, NOW, REFRESH_MARKER, chat, claude_login, codex_login, lend_world, session_row};
use super::*;
use orq_api_5::api_pkg::BoxLentAccount;
use orq_boxes_1::boxes::contracts::{AgentTokenRequest, LentTokenRequest};
use orq_boxes_github_1::boxes::broker::testing::{RefreshImpl, settle, stored_box};
use orq_config_3::config_pkg::{AgentAccountDefaults, AgentAccountsIndex, StoredBoxProject, parse_agent_accounts, parse_stored_account_lends};
use orq_root_4::agent_accounts::AccountRefreshOutcome;
use rt::abort::AbortSignal;
use rt::fs::{self, MkdirOptions};
use rt::re;
use rt::time::now_ms;
use serde_json::json;

const CLAUDE: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_CLAUDE: &str = "44444444-4444-4444-8444-444444444444";
const CODEX: &str = "22222222-2222-4222-8222-222222222222";
const THIRD: &str = "33333333-3333-4333-8333-333333333333";
const STALE_LOGIN: &str = r#"{"claudeAiOauth":{"accessToken":"stale"},"lentBy":"orquester"}"#;

async fn world_with(change: impl FnOnce(&mut StoredBox)) -> LendWorld {
    let w = lend_world(change).await;
    w.add_account(BoxLendAgent::Claude, CLAUDE, "ana@example.com", NOW + 8 * HOUR);
    w.add_account(BoxLendAgent::Codex, CODEX, "bo@example.com", NOW + 240 * HOUR);
    w
}
async fn world() -> LendWorld {
    world_with(|_| {}).await
}
/// A temporary box of `owner`'s chat, instead of the project's.
fn temporary(owner: &str) -> impl FnOnce(&mut StoredBox) + '_ {
    move |record| {
        record.purpose = "temporary".into();
        record.project = Some(None);
        record.thread_id = Some(Some(owner.into()));
    }
}

fn pick(agent: &str, id: &str) -> Value {
    json!({ "agent": agent, "accountId": id })
}
/// An approved lend of `accounts`.
fn lend_of(accounts: &[Value], minutes: i64) -> Value {
    json!({ "accounts": accounts, "minutes": minutes, "purposeNote": "paid evals" })
}
/// TS `{ ...LEND_CLAUDE, minutes }`.
fn claude_for(minutes: i64) -> Value {
    lend_of(&[pick("claude", CLAUDE)], minutes)
}
/// TS `LEND_CLAUDE`.
fn lend_claude() -> Value {
    claude_for(240)
}
/// TS `LEND_BOTH`.
fn lend_both() -> Value {
    lend_of(&[pick("claude", CLAUDE), pick("codex", CODEX)], 240)
}
fn lend_codex() -> Value {
    lend_of(&[pick("codex", CODEX)], 240)
}
fn chat_1() -> CallerPrincipal {
    chat("chat-1", None)
}

/// `t.mock.timers.tick(ms)`: the clock moves at once, so what fell due meanwhile fires once, at the new time.
async fn advance(ms: i64) {
    tokio::time::advance(std::time::Duration::from_millis(ms as u64)).await;
    for _ in 0..8 {
        tick().await;
    }
}
/// `t.mock.timers.setTime(at)` and the `tick(0)` after it.
async fn advance_to(at: i64) {
    advance(at - now_ms()).await;
}

fn claude_path(w: &LendWorld) -> String {
    w.vm_path(BoxLendAgent::Claude, CLAUDE)
}
fn codex_path(w: &LendWorld) -> String {
    w.vm_path(BoxLendAgent::Codex, CODEX)
}
fn host_claude(w: &LendWorld) -> String {
    w.host_path(BoxLendAgent::Claude, CLAUDE)
}
/// The host's login of the Claude account, with no watcher hearing of it.
fn set_host_login(w: &LendWorld, text: String) {
    w.files.texts.borrow_mut().insert(host_claude(w), text);
}
async fn vm_oauth(w: &LendWorld) -> Value {
    json::parse(&w.read_vm(&claude_path(w)).await.unwrap()).unwrap()["claudeAiOauth"].clone()
}
async fn vm_token(w: &LendWorld) -> String {
    vm_oauth(w).await["accessToken"].as_str().unwrap().to_owned()
}
fn shown_lends(w: &LendWorld) -> Option<Vec<BoxLentAccount>> {
    w.registry.summary(BOX).unwrap().lent_accounts
}
fn lent_row(w: &LendWorld) -> BoxLentAccount {
    shown_lends(w).unwrap().into_iter().find(|lent| lent.account_id == CLAUDE).unwrap()
}
fn stored_lends(w: &LendWorld) -> Vec<StoredAccountLend> {
    parse_stored_account_lends(w.registry.get(BOX).unwrap().account_lends.as_ref())
}
async fn index_on_vm(w: &LendWorld) -> AgentAccountsIndex {
    parse_agent_accounts(&json::parse(&w.read_vm(&w.vm_index_path).await.unwrap()).unwrap()).unwrap()
}
async fn indexed_ids(w: &LendWorld) -> Vec<String> {
    index_on_vm(w).await.accounts.into_iter().map(|account| account.id).collect()
}
async fn all_files(dir: &str) -> Vec<String> {
    let entries = fs::readdir_types_recursive(dir).await.unwrap();
    entries.iter().filter(|entry| entry.is_file()).map(|entry| join(&[&entry.parent_path, &entry.name])).collect()
}
async fn boxes_json(w: &LendWorld) -> String {
    let files = all_files(&w.base).await;
    fs::read_file_to_string(files.iter().find(|file| file.ends_with("boxes.json")).unwrap()).await.unwrap()
}
async fn plant(path: &str, content: &str) {
    fs::mkdir(&dirname(path), MkdirOptions::new().recursive(true)).await.unwrap();
    fs::write_file(path, content).await.unwrap();
}
/// The calls made to the VM so far, by method.
fn calls(w: &LendWorld) -> Vec<String> {
    w.connection.calls.borrow().iter().map(|call| call.method.clone()).collect()
}
/// Every folder the VM was asked for.
fn folders(w: &LendWorld) -> Vec<String> {
    let calls = w.connection.calls.borrow();
    let asked = calls.iter().filter(|call| call.method == "agent.ensurePaths");
    asked.flat_map(|call| call.params["paths"].as_array().unwrap().iter().map(|path| path.as_str().unwrap().to_owned())).collect()
}
fn refused<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("not refused"),
        Err(error) => error,
    }
}
fn code<T>(result: Result<T>) -> String {
    refused(result).code().unwrap().to_owned()
}
fn token_request() -> LentTokenRequest {
    LentTokenRequest { box_id: BOX.into(), agent: token_agent(BoxLendAgent::Claude), account_id: CLAUDE.into(), min_valid_seconds: None }
}
/// A refresh the provider answers at once.
fn answers(outcome: AccountRefreshOutcome) -> RefreshImpl {
    Rc::new(move |_, _| Box::pin(async move { Ok(outcome) }))
}
/// A refresh that writes the Claude login `label` for `hours` more.
fn renews(w: &LendWorld, label: &'static str, hours: i64) -> RefreshImpl {
    let (files, path) = (w.files.clone(), host_claude(w));
    Rc::new(move |_, _| {
        let (files, path) = (files.clone(), path.clone());
        Box::pin(async move {
            files.write(&path, &claude_login(label, now_ms() + hours * HOUR));
            Ok(AccountRefreshOutcome::Refreshed)
        })
    })
}
/// A refresh that waits for `finish` before it writes the login `label`; `asked` resolves when it was started.
fn held_refresh(w: &LendWorld, label: &'static str) -> (Promise<()>, Deferred<()>) {
    let (asked, finish) = (Deferred::new(), Deferred::new());
    let renew = renews(w, label, 8);
    let (started, wait) = (asked.clone(), finish.promise());
    w.refresh_impl.replace(Rc::new(move |agent, id| {
        started.resolve(());
        let (renew, wait) = (renew.clone(), wait.clone());
        Box::pin(async move {
            wait.await;
            renew(agent, id).await
        })
    }));
    (asked.promise(), finish)
}
/// Every path the VM is asked to write from now on.
fn record_writes(w: &LendWorld) -> Rc<RefCell<Vec<String>>> {
    let written: Rc<RefCell<Vec<String>>> = Rc::default();
    let (write, seen) = (w.connection.write_file.borrow().clone(), written.clone());
    w.connection.write_file.replace(Rc::new(move |path, data, options| {
        seen.borrow_mut().push(path.clone());
        write(path, data, options)
    }));
    written
}
async fn restart(w: &LendWorld) -> Rc<AccountLends> {
    let restarted = w.new_service();
    restarted.start().await;
    restarted.settled().await;
    restarted
}
fn reconnect(w: &LendWorld) {
    w.set_connected(false);
    w.set_connected(true);
}

/// "a host renewal mid-run reaches the VM's file with nothing asking"
#[rt::test(paused)]
async fn a_host_renewal_mid_run_reaches_the_vms_file() {
    let w = world().await;
    let result = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    assert_eq!(result.appdir, w.base);
    assert_eq!(vm_token(&w).await, format!("{CLAUDE}-access"));
    let lent = &result.lent[0];
    assert_eq!(lent.status, BoxLentAccountStatus::Active);
    assert_eq!(lent.token_expires_at, Some(date::iso(NOW + 8 * HOUR)));
    assert_eq!(lent.home, join(&[&w.base, "daemon", "agent-accounts", "claude", CLAUDE, "home"]));

    let published = w.published.get();
    w.files.write(&host_claude(&w), &claude_login("renewed-by-the-host", NOW + 9 * HOUR));
    w.lends.settled().await;

    assert_eq!(vm_token(&w).await, "renewed-by-the-host");
    assert_eq!(w.refresh_calls.borrow().len(), 0, "the host's renewal is adopted, never a second refresh");
    assert_eq!(lent_row(&w).token_expires_at, Some(date::iso(NOW + 9 * HOUR)));
    assert!(w.published.get() > published, "clients hear of the new token's expiry");
}

/// "a token running short is renewed by the timer before it goes stale, with no request from the VM"
#[rt::test(paused)]
async fn a_token_running_short_is_renewed_by_the_timer() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &claude_for(1440)).await.unwrap();
    // Stale 30 minutes before the 8 hours are up; the delay is capped at 6 hours, so this takes two looks.
    advance(6 * HOUR).await;
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), 0);
    advance(90 * MIN + 1).await;
    w.lends.settled().await;
    assert_eq!(*w.refresh_calls.borrow(), [CLAUDE]);
    assert!(vm_token(&w).await.starts_with("refreshed-"));
}

/// "nothing a VM receives or the store records holds a refresh token or the real id token"
#[rt::test(paused)]
async fn nothing_a_vm_receives_or_the_store_records_holds_a_refresh_token() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &lend_both()).await.unwrap();
    // Renewals write the file too.
    w.files.write(&w.host_path(BoxLendAgent::Codex, CODEX), &codex_login("renewed", NOW + 240 * HOUR));
    w.lends.settled().await;

    let files = all_files(&w.base).await;
    for expected in [&claude_path(&w), &codex_path(&w), &w.vm_index_path] {
        assert!(files.contains(expected), "{expected}");
    }
    for file in &files {
        let text = fs::read_file_to_string(file).await.unwrap();
        assert!(!text.contains(REFRESH_MARKER) && !text.contains(ID_TOKEN_MARKER), "{file}");
        if *file == codex_path(&w) {
            let login = json::parse(&text).unwrap();
            let id_token = login["tokens"]["id_token"].as_str().unwrap();
            let claims = rt::base64::decode(id_token.split('.').nth(1).unwrap_or(""));
            assert!(!String::from_utf8_lossy(&claims).contains(ID_TOKEN_MARKER));
        }
    }
    let token = format!("{CLAUDE}-access");
    assert!(!boxes_json(&w).await.contains(&token), "a record holds names and times, not a token");
    let summary = json::stringify(&w.registry.summary(BOX));
    assert!(!summary.contains(&token) && !summary.contains(REFRESH_MARKER));
}

/// "login and index files are 0600, and the index passes parseAgentAccounts and names only lent accounts"
#[rt::test(paused)]
async fn login_and_index_files_are_private_and_name_only_lent_accounts() {
    let w = world().await;
    w.add_account(BoxLendAgent::Claude, THIRD, "not-lent@example.com", NOW + 8 * HOUR);
    w.lends.lend(&chat_1(), BOX, &lend_both()).await.unwrap();
    for path in [claude_path(&w), codex_path(&w), w.vm_index_path.clone()] {
        assert_eq!(fs::stat(&path).await.unwrap().mode & 0o777, 0o600, "{path}");
    }
    let index = index_on_vm(&w).await;
    let rows: Vec<_> = index.accounts.iter().map(|account| (&*account.id, account.agent.as_str(), &*account.label, account.needs_reauth)).collect();
    assert_eq!(rows, [(CLAUDE, "claude", "ana@example.com", false), (CODEX, "codex", "bo@example.com", false)]);
    assert_eq!(index.defaults, AgentAccountDefaults::default());
    assert!(!w.read_vm(&w.vm_index_path).await.unwrap().contains("not-lent"));
    // The folders are made through the box agent, for its working user.
    assert!(folders(&w).contains(&join(&[&w.base, "daemon"])));
}

/// "a lent-only account gets no token over token.get, and none from the keeper's route once the lend ended"
#[rt::test(paused)]
async fn a_lent_only_account_gets_no_token_over_token_get() {
    let w = world().await;
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    let request = token_request();
    let own = AgentTokenRequest {
        box_id: request.box_id.clone(),
        agent: request.agent,
        account_id: request.account_id.clone(),
        min_valid_seconds: None,
        rejected_access_token: None,
    };
    assert_eq!(code(w.broker.get_token(own, AbortSignal::never()).await), "TOKEN_FORBIDDEN");
    assert_eq!(w.broker.get_lent_token(request.clone(), AbortSignal::never()).await.unwrap().access_token, format!("{CLAUDE}-access"));
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert_eq!(code(w.broker.get_lent_token(request, AbortSignal::never()).await), "TOKEN_FORBIDDEN");
}

/// "ending a lend keeps the login while another lend of the account is on the box"
#[rt::test(paused)]
async fn ending_a_lend_keeps_the_login_while_another_lend_uses_it() {
    let w = world().await;
    let chat_2 = chat("chat-2", None);
    let first = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    let second = w.lends.lend(&chat_2, BOX, &lend_claude()).await.unwrap().lent;
    assert_ne!(first[0].id, second[0].id, "each chat has its own");

    w.lends.end_one(&chat_1(), BOX, &first[0].id).await.unwrap();
    assert!(w.read_vm(&claude_path(&w)).await.is_some(), "the other chat's lend still uses it");
    assert_eq!(indexed_ids(&w).await, [CLAUDE]);

    w.lends.end_one(&chat_2, BOX, &second[0].id).await.unwrap();
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
}

/// "a refused login stops every attempt until the host's login file changes"
#[rt::test(paused)]
async fn a_refused_login_stops_every_attempt_until_the_hosts_file_changes() {
    let w = world().await;
    set_host_login(&w, claude_login("short", NOW + 2 * HOUR));
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    w.refresh_impl.replace(answers(AccountRefreshOutcome::InvalidGrant));

    advance(90 * MIN + 1).await;
    w.lends.settled().await;
    assert_eq!(*w.refresh_calls.borrow(), [CLAUDE]);
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::NeedsLogin);
    assert!(index_on_vm(&w).await.accounts[0].needs_reauth);
    assert_eq!(vm_token(&w).await, "short", "the VM keeps what it has");

    // Time passing and a rewrite with the same content ask nothing more.
    advance(HOUR).await;
    w.files.write(&host_claude(&w), &claude_login("short", NOW + 2 * HOUR));
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), 1);

    // The owner signed in again.
    w.files.write(&host_claude(&w), &claude_login("signed-in-again", now_ms() + 8 * HOUR));
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), 1);
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    assert_eq!(vm_token(&w).await, "signed-in-again");
    assert!(!index_on_vm(&w).await.accounts[0].needs_reauth);
}

/// "a transient failure keeps the VM's token, says so, and retries"
#[rt::test(paused)]
async fn a_transient_failure_keeps_the_vms_token_and_retries() {
    let w = world().await;
    set_host_login(&w, claude_login("short", NOW + 2 * HOUR));
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    w.refresh_impl.replace(answers(AccountRefreshOutcome::Failed));
    // Past the token's last usable minutes, so the broker has nothing to fall back on.
    advance(90 * MIN + 1).await;
    w.lends.settled().await;
    advance_to(NOW + 2 * HOUR).await;
    w.lends.settled().await;
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::RenewalFailing);
    assert_eq!(vm_token(&w).await, "short");

    let asked = w.refresh_calls.borrow().len();
    w.refresh_impl.replace(renews(&w, "back", 8));
    advance(MIN).await;
    w.lends.settled().await;
    assert!(w.refresh_calls.borrow().len() > asked);
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    assert_eq!(vm_token(&w).await, "back");
}

/// "an offline VM is not asked for anything; on reconnect its file is always rewritten, then the timer re-armed"
#[rt::test(paused)]
async fn an_offline_vm_is_not_asked_for_anything_and_rewritten_on_reconnect() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &claude_for(1440)).await.unwrap();
    fs::write_file(&claude_path(&w), STALE_LOGIN).await.unwrap();

    w.set_connected(false);
    w.lends.settled().await;
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::WaitingForVm);
    let before = calls(&w).len();
    advance(7 * HOUR + 31 * MIN).await;
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), 0, "the token ran short, and nothing was spent on a VM that is away");
    assert_eq!(calls(&w).len(), before);

    w.files.write(&host_claude(&w), &claude_login("while-away", now_ms() + 8 * HOUR));
    w.lends.settled().await;
    w.set_connected(true);
    w.lends.settled().await;
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    assert_eq!(vm_token(&w).await, "while-away");

    // The same token, a stale file: still rewritten.
    fs::write_file(&claude_path(&w), STALE_LOGIN).await.unwrap();
    reconnect(&w);
    w.lends.settled().await;
    assert_eq!(vm_token(&w).await, "while-away");

    advance(6 * HOUR).await;
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), 0, "the capped look only");
    advance(90 * MIN + 1).await;
    w.lends.settled().await;
    assert_eq!(*w.refresh_calls.borrow(), [CLAUDE], "re-armed");
}

/// "a lend reaches its time limit: the files go and the timers stop"
#[rt::test(paused)]
async fn a_lend_reaches_its_time_limit() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &claude_for(60)).await.unwrap();
    advance(60 * MIN).await;
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(w.read_vm(&w.vm_index_path).await, None);
    assert_eq!(stored_lends(&w), []);
    assert_eq!(shown_lends(&w), None);
    assert_eq!(w.files.watcher_count(&host_claude(&w)), 0);

    let made = calls(&w).len();
    advance(24 * HOUR).await;
    w.files.write(&host_claude(&w), &claude_login("later", now_ms() + 8 * HOUR));
    w.lends.settled().await;
    assert_eq!(calls(&w).len(), made);
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(w.refresh_calls.borrow().len(), 0);
}

/// "a closed chat's lends end; another chat's stay"
#[rt::test(paused)]
async fn a_closed_chats_lends_end_and_another_chats_stay() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    w.lends.lend(&chat("chat-2", None), BOX, &lend_codex()).await.unwrap();
    w.lends.chat_closed("chat-1");
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert!(w.read_vm(&codex_path(&w)).await.is_some());
    assert_eq!(indexed_ids(&w).await, [CODEX]);
}

/// "a restart resumes live lends and rewrites their files; it ends those past their limit or whose chat is gone"
#[rt::test(paused)]
async fn a_restart_resumes_live_lends_and_ends_the_others() {
    let w = world().await;
    w.add_account(BoxLendAgent::Claude, THIRD, "cy@example.com", NOW + 8 * HOUR);
    let kept = chat("kept", None);
    w.lends.lend(&kept, BOX, &claude_for(600)).await.unwrap();
    w.lends.lend(&chat("closed-while-down", None), BOX, &lend_of(&[pick("codex", CODEX)], 600)).await.unwrap();
    w.lends.lend(&kept, BOX, &lend_of(&[pick("claude", THIRD)], 10)).await.unwrap();
    w.lends.stop().await;

    w.closed_chats.borrow_mut().insert("closed-while-down".into());
    fs::write_file(&claude_path(&w), STALE_LOGIN).await.unwrap();
    advance(30 * MIN).await;

    let restarted = restart(&w).await;

    assert_eq!(stored_lends(&w).iter().map(|lend| &*lend.account_id).collect::<Vec<_>>(), [CLAUDE]);
    assert_eq!(w.read_vm(&codex_path(&w)).await, None);
    assert_eq!(w.read_vm(&w.vm_path(BoxLendAgent::Claude, THIRD)).await, None);
    assert_eq!(vm_token(&w).await, format!("{CLAUDE}-access"));
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    assert_eq!(indexed_ids(&w).await, [CLAUDE]);

    w.files.write(&host_claude(&w), &claude_login("after-restart", now_ms() + 8 * HOUR));
    restarted.settled().await;
    assert_eq!(vm_token(&w).await, "after-restart");

    advance(570 * MIN).await;
    restarted.settled().await;
    assert_eq!(stored_lends(&w), [], "its time limit came back with it");
}

/// "a restart finds a VM still away: the lend waits, and the ended one is cleaned up when it returns"
#[rt::test(paused)]
async fn a_restart_finds_a_vm_still_away_and_cleans_up_when_it_returns() {
    let w = world().await;
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    w.set_connected(false);
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();

    let stored = &stored_lends(&w)[0];
    assert_eq!(stored.end_reason, Some(Some("returned".into())), "the record stays until its files are gone");
    assert!(has_ended(stored));
    assert_eq!(shown_lends(&w), None, "an ended lend is not shown");
    assert!(w.read_vm(&claude_path(&w)).await.is_some());

    w.lends.stop().await;
    let restarted = restart(&w).await;
    assert_eq!(stored_lends(&w).len(), 1);

    w.set_connected(true);
    restarted.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(w.read_vm(&w.vm_index_path).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "an install is all or nothing: records first, a failure ends every lend of the call and names the account"
#[rt::test(paused)]
async fn an_install_is_all_or_nothing() {
    let w = world().await;
    let untouched = w.lends.lend(&chat_1(), BOX, &lend_codex()).await.unwrap().lent;
    w.add_account(BoxLendAgent::Claude, THIRD, "dee@example.com", NOW + 10 * MIN);
    w.refresh_impl.replace(answers(AccountRefreshOutcome::InvalidGrant));

    let seen: Rc<RefCell<Vec<usize>>> = Rc::default();
    let request = w.connection.request.borrow().clone();
    let (counts, registry) = (seen.clone(), w.registry.clone());
    w.connection.request.replace(Rc::new(move |method, params, options| {
        if method == "agent.ensurePaths" {
            counts.borrow_mut().push(parse_stored_account_lends(registry.get(BOX).unwrap().account_lends.as_ref()).len());
        }
        request(method, params, options)
    }));

    let error = refused(w.lends.lend(&chat_1(), BOX, &lend_of(&[pick("claude", CLAUDE), pick("claude", THIRD)], 240)).await);
    assert_eq!(error.code(), Some("ACCOUNT_NEEDS_LOGIN"));
    assert!(error.message().contains("dee@example.com"), "{}", error.message());
    assert_eq!(*seen.borrow(), [3], "persisted before the VM is touched");
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None, "the first account's login was taken back");
    assert_eq!(stored_lends(&w).iter().map(|lend| &lend.id).collect::<Vec<_>>(), [&untouched[0].id]);
    assert_eq!(indexed_ids(&w).await, [CODEX]);
    assert!(w.read_vm(&codex_path(&w)).await.is_some());
}

/// "a VM refusing a write fails the install, with nothing left behind"
#[rt::test(paused)]
async fn a_vm_refusing_a_write_fails_the_install() {
    let w = world().await;
    let (write, index) = (w.connection.write_file.borrow().clone(), w.vm_index_path.clone());
    w.connection.write_file.replace(Rc::new(move |path, data, options| {
        if path == index {
            return Box::pin(async { Err(Error::new("disk full")) });
        }
        write(path, data, options)
    }));
    assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_claude()).await), "LEND_INSTALL_FAILED");
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "a renewal racing an end writes nothing after the cleanup"
#[rt::test(paused)]
async fn a_renewal_racing_an_end_writes_nothing_after_the_cleanup() {
    let w = world().await;
    set_host_login(&w, claude_login("short", NOW + 2 * HOUR));
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    let (refreshing, finish) = held_refresh(&w, "too-late");
    advance(90 * MIN + 1).await;
    refreshing.await;

    let written = record_writes(&w);
    let recorded = Deferred::new();
    let changed = recorded.promise();
    w.store.events.once(move |_| {
        recorded.resolve(());
    });
    let (lends, id) = (w.lends.clone(), lent[0].id.clone());
    let ending = rt::spawn(async move { lends.end_one(&chat_1(), BOX, &id).await });
    changed.await;
    finish.resolve(());
    ending.await.unwrap();
    w.lends.settled().await;
    assert!(!written.borrow().contains(&claude_path(&w)), "the new token was never written");
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
}

/// "an end aborts a wait in the broker"
#[rt::test(paused)]
async fn an_end_aborts_a_wait_in_the_broker() {
    let w = world().await;
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    // A host CLI is renewing right now and leaves no usable token: the keeper's request waits for it.
    let path = host_claude(&w);
    w.host_local.borrow_mut().insert(CLAUDE.into());
    w.files.lock_ages.borrow_mut().insert(join(&[&path, "..", ".oauth_refresh.lock"]), 0);
    w.files.write(&path, &claude_login("nearly-gone", NOW + MIN));
    // The broker's own watch on the file, beside the keeper's, says the request has started waiting on it.
    let (files, watched) = (w.files.clone(), path.clone());
    while files.watcher_count(&watched) < 2 {
        fs::stat(&w.base).await.unwrap();
    }

    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.files.watcher_count(&path), 0);
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
}

/// "approving an account the chat already has replaces its end time and leaves the token alone"
#[rt::test(paused)]
async fn approving_an_account_again_replaces_its_end_time() {
    let w = world().await;
    let first = w.lends.lend(&chat_1(), BOX, &claude_for(60)).await.unwrap().lent;
    fs::write_file(&claude_path(&w), STALE_LOGIN).await.unwrap();

    let preview = w.lends.preview(&chat_1(), BOX, &json!({ "claude": [CLAUDE] })).await.unwrap();
    assert!(preview.accounts[0].already_lent);

    let second = w.lends.lend(&chat_1(), BOX, &claude_for(120)).await.unwrap().lent;
    assert_eq!(second[0].id, first[0].id);
    assert_eq!(second[0].expires_at, date::iso(NOW + 120 * MIN));
    assert_eq!(w.read_vm(&claude_path(&w)).await.as_deref(), Some(STALE_LOGIN));

    advance(60 * MIN).await;
    w.lends.settled().await;
    assert_eq!(stored_lends(&w).len(), 1, "the old limit no longer applies");
    advance(60 * MIN).await;
    w.lends.settled().await;
    assert_eq!(stored_lends(&w), []);
}

/// "a temporary box's time limit clamps a lend"
#[rt::test(paused)]
async fn a_temporary_boxs_time_limit_clamps_a_lend() {
    let w = world_with(|record| {
        temporary("chat-1")(record);
        record.deadline_at = Some(Some(date::iso(NOW + 30 * MIN)));
    })
    .await;
    let owner = chat("chat-1", Some(""));
    let preview = w.lends.preview(&owner, BOX, &json!({ "claude": ["ana"], "minutes": 240 })).await.unwrap();
    assert_eq!(preview.minutes, 30);
    assert_eq!(preview.expires_at, date::iso(NOW + 30 * MIN));
    let lent = w.lends.lend(&owner, BOX, &lend_claude()).await.unwrap().lent;
    assert_eq!(lent[0].expires_at, date::iso(NOW + 30 * MIN));

    advance_to(NOW + 30 * MIN - 1).await;
    assert_eq!(code(w.lends.preview(&owner, BOX, &json!({ "claude": ["ana"] })).await), "BOX_NOT_READY");
}

/// "a preview resolves names and defaults the time, and changes nothing"
#[rt::test(paused)]
async fn a_preview_resolves_names_and_changes_nothing() {
    let w = world().await;
    w.add_account(BoxLendAgent::Claude, "ab111111-0000-4000-8000-000000000000", "cy@example.com", NOW + HOUR);
    let asked = json!({ "claude": ["ana", "ANA@example.com", "ab11"], "codex": [CODEX[..8]] });
    let preview = w.lends.preview(&chat_1(), BOX, &asked).await.unwrap();
    let rows: Vec<_> = preview.accounts.iter().map(|account| (&*account.label, account.already_lent, account.token_expires_at.clone().unwrap())).collect();
    assert_eq!(
        rows,
        [
            ("ana@example.com", false, date::iso(NOW + 8 * HOUR)),
            ("cy@example.com", false, date::iso(NOW + HOUR)),
            ("bo@example.com", false, date::iso(NOW + 240 * HOUR)),
        ]
    );
    assert_eq!(preview.minutes, 240);
    assert_eq!(preview.box_label, "p");
    assert_eq!(stored_lends(&w), []);
    assert_eq!(w.read_vm(&w.vm_index_path).await, None);
    let mut made = calls(&w);
    made.dedup();
    assert_eq!(made, ["fs.stat"], "it only looks");
}

/// "what cannot be lent is refused before any card, naming the fix"
#[rt::test(paused)]
async fn what_cannot_be_lent_is_refused_before_any_card() {
    let w = world().await;
    w.add_account(BoxLendAgent::Claude, "ab111111-0000-4000-8000-000000000000", "dup@a.example", NOW + HOUR);
    w.add_account(BoxLendAgent::Claude, "ab222222-0000-4000-8000-000000000000", "dup@b.example", NOW + HOUR);
    w.add_account(BoxLendAgent::Codex, "cc111111-0000-4000-8000-000000000000", "flagged@example.com", NOW + HOUR);
    w.accounts.borrow_mut().last_mut().unwrap().needs_reauth = true;
    w.accounts.borrow_mut().push(LendAccountRow {
        id: "dd111111-0000-4000-8000-000000000000".into(),
        agent: "claude".into(),
        label: "nologin@example.com".into(),
        needs_reauth: false,
    });
    let preview = async |body: Value, code: &str, text: &str| {
        let error = refused(w.lends.preview(&chat_1(), BOX, &body).await);
        assert_eq!(error.code(), Some(code), "{body}");
        assert!(error.message().contains(text), "{}", error.message());
    };
    preview(json!({ "claude": ["nobody"] }), "ACCOUNT_NOT_FOUND", "ana@example.com").await;
    preview(json!({ "claude": ["dup"] }), "ACCOUNT_AMBIGUOUS", "dup@a.example").await;
    preview(json!({ "claude": ["system"] }), "ACCOUNT_NOT_LENDABLE", "").await;
    preview(json!({ "codex": ["flagged"] }), "ACCOUNT_NEEDS_LOGIN", "flagged@example.com").await;
    preview(json!({ "claude": ["nologin"] }), "ACCOUNT_NEEDS_LOGIN", "nologin@example.com").await;
    preview(json!({}), "BOX_INVALID_REQUEST", "").await;
    preview(json!({ "claude": ["a", "b", "c", "d", "e", "f", "g"] }), "BOX_INVALID_REQUEST", "").await;
    // Grok is refused, and an account is only lent as its own agent's.
    for (account, expected) in [
        (pick("grok", CLAUDE), "BOX_INVALID_REQUEST"),
        (pick("claude", "system"), "ACCOUNT_NOT_LENDABLE"),
        (pick("codex", CLAUDE), "ACCOUNT_NOT_FOUND"),
    ] {
        assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_of(&[account], 240)).await), expected);
    }

    w.set_connected(false);
    preview(json!({ "claude": ["ana"] }), "BOX_NOT_READY", "").await;
    w.set_connected(true);
    w.enabled.set(false);
    preview(json!({ "claude": ["ana"] }), "BOXES_DISABLED", "").await;
    assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_claude()).await), "BOXES_DISABLED");
    assert_eq!(stored_lends(&w), []);
}

/// "with the plugin off, an existing lend can still be ended"
#[rt::test(paused)]
async fn with_the_plugin_off_an_existing_lend_can_still_be_ended() {
    let w = world().await;
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    w.enabled.set(false);
    w.lends.end_one(&CallerPrincipal::User, BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
}

/// "a destroyed box's lends are dropped with no cleanup, and its keepers stop"
#[rt::test(paused)]
async fn a_destroyed_boxs_lends_are_dropped_with_no_cleanup() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    let made = calls(&w).len();
    let destroying = |record: &mut StoredBox| {
        record.state = "destroying".into();
        Ok(())
    };
    w.store.update(BOX, destroying).await.unwrap();
    w.lends.settled().await;
    assert_eq!(stored_lends(&w), []);
    assert_eq!(calls(&w).len(), made);
    assert!(w.read_vm(&claude_path(&w)).await.is_some());
    assert_eq!(w.files.watcher_count(&host_claude(&w)), 0);
}

/// "a machine released to its owner stays up, so its lent logins are removed"
#[rt::test(paused)]
async fn a_machine_released_to_its_owner_loses_its_lent_logins() {
    let w = world_with(|record| record.provider = "byo".into()).await;
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    let released = |record: &mut StoredBox| {
        record.purpose = "machine".into();
        record.project = Some(None);
        Ok(())
    };
    w.store.update(BOX, released).await.unwrap();
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "a login kept for a live chat goes when its machine is released, with no session changing"
#[rt::test(paused)]
async fn a_kept_login_goes_when_its_machine_is_released() {
    let w = world_with(|record| record.provider = "byo".into()).await;
    w.sessions.borrow_mut().push(session_row(CLAUDE));
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert!(w.read_vm(&claude_path(&w)).await.is_some());
    let released = |record: &mut StoredBox| {
        record.purpose = "machine".into();
        record.project = Some(None);
        Ok(())
    };
    w.store.update(BOX, released).await.unwrap();
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "unknown fields survive every rewrite, and a lend of an unknown agent is ignored, not crashed on"
#[rt::test(paused)]
async fn unknown_fields_survive_every_rewrite_and_an_unknown_agent_is_ignored() {
    let w = world().await;
    let future = json!({
        "id": "future", "accountId": "gem-1", "agent": "gemini", "label": "g", "createdAt": date::iso(NOW), "expiresAt": date::iso(NOW - HOUR),
        "futureField": "kept",
    });
    let stored = json!([future]);
    let kept = stored.clone();
    let newer = move |record: &mut StoredBox| {
        record.extra.insert("boxFuture".into(), "kept".into());
        record.account_lends = Some(stored);
        Ok(())
    };
    w.store.update(BOX, newer).await.unwrap();
    w.lends.stop().await;
    let restarted = restart(&w).await;
    assert_eq!(shown_lends(&w), None);

    let lent = restarted.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    let id = lent[0].id.clone();
    let mark = move |record: &mut StoredBox| {
        let lends = record.account_lends.as_mut().unwrap().as_array_mut().unwrap();
        let mine = lends.iter_mut().find(|lend| lend["id"] == *id).unwrap();
        mine["futureField"] = "mine".into();
        Ok(())
    };
    w.store.update(BOX, mark).await.unwrap();
    restarted.lend(&chat_1(), BOX, &claude_for(300)).await.unwrap();
    let mine = stored_lends(&w).into_iter().find(|lend| lend.id == lent[0].id).unwrap();
    assert_eq!(mine.extra.get("futureField"), Some(&json!("mine")));
    assert_eq!(indexed_ids(&w).await, [CLAUDE], "not listed for a VM's eval");

    restarted.end_all(&CallerPrincipal::User, BOX, None).await.unwrap();
    assert_eq!(w.registry.get(BOX).unwrap().account_lends, Some(kept), "kept for the build that knows it");
    assert_eq!(json::parse(&boxes_json(&w).await).unwrap()["boxes"][BOX]["boxFuture"], "kept");
}

/// "a live Claude chat in the project box keeps the login and the ended record; the file goes when the chat does"
#[rt::test(paused)]
async fn a_live_claude_chat_keeps_the_login_until_it_goes() {
    let w = world().await;
    w.sessions.borrow_mut().push(session_row(CLAUDE));
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert!(w.read_vm(&claude_path(&w)).await.is_some(), "that chat's CLI reads this very file");
    assert_eq!(w.read_vm(&w.vm_index_path).await, None, "the index goes with the last lend");
    assert_eq!(stored_lends(&w).len(), 1, "the record is what still owes the cleanup");

    // An unrelated session change leaves it alone.
    w.sessions_changed();
    w.lends.settled().await;
    assert!(w.read_vm(&claude_path(&w)).await.is_some());

    w.sessions.borrow_mut().clear();
    w.sessions_changed();
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "a kept login whose chat went while the VM was away goes on reconnect"
#[rt::test(paused)]
async fn a_kept_login_whose_chat_went_while_the_vm_was_away_goes_on_reconnect() {
    let w = world().await;
    w.sessions.borrow_mut().push(session_row(CLAUDE));
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    w.set_connected(false);
    w.sessions.borrow_mut().clear();
    w.sessions_changed();
    w.lends.settled().await;
    assert_eq!(stored_lends(&w).len(), 1);
    w.set_connected(true);
    w.lends.settled().await;
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "a temporary box's owning chat runs on the host, so it keeps nothing on the VM"
#[rt::test(paused)]
async fn a_temporary_boxs_owning_chat_keeps_nothing_on_the_vm() {
    let w = world_with(temporary("owner")).await;
    w.sessions.borrow_mut().push(LendSession { id: "owner".into(), project_path: "/ws/host/project".into(), ..session_row(CLAUDE) });
    let owner = chat("owner", Some(""));
    let lent = w.lends.lend(&owner, BOX, &lend_claude()).await.unwrap().lent;
    w.lends.end_one(&owner, BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "a Codex chat never reads auth.json, and an exited terminal or a tab with no CLI reads nothing: none keeps the file"
#[rt::test(paused)]
async fn a_codex_chat_a_terminal_and_a_tab_with_no_cli_keep_no_file() {
    let w = world().await;
    let pty = |id: &str, status| LendSession { id: id.into(), kind: RegistryKind::Agent, status, chat_session_status: None, ..session_row(CLAUDE) };
    let tab = |id: &str, status| LendSession { id: id.into(), chat_session_status: Some(status), ..session_row(CLAUDE) };
    w.sessions.borrow_mut().extend([
        LendSession { ref_id: "codex".into(), ..session_row(CODEX) },
        pty("exited-pty", SessionStatus::Exited),
        pty("running-pty", SessionStatus::Running),
        tab("idle-tab", ThreadSessionStatus::Idle),
        tab("stopped-tab", ThreadSessionStatus::Stopped),
    ]);
    let lent = w.lends.lend(&chat_1(), BOX, &lend_both()).await.unwrap().lent;
    w.lends.end_all(&chat_1(), BOX, None).await.unwrap();
    assert_eq!(lent.len(), 2);
    assert_eq!(w.read_vm(&codex_path(&w)).await, None);
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "a boot whose session index failed to load ends no lend and removes no login"
#[rt::test(paused)]
async fn a_boot_whose_session_index_failed_to_load_ends_no_lend() {
    let w = world().await;
    w.sessions.borrow_mut().push(session_row(CLAUDE));
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    w.lends.stop().await;

    w.closed_chats.borrow_mut().insert("chat-1".into()); // what `chat.has` says of every chat then
    w.sessions.borrow_mut().clear();
    w.sessions_loaded.set(false);
    let restarted = restart(&w).await;
    assert_eq!(stored_lends(&w)[0].ended_at, None);
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);

    // A person ends it: with no session list, a chat may still read the file.
    restarted.end_one(&CallerPrincipal::User, BOX, &lent[0].id).await.unwrap();
    assert!(w.read_vm(&claude_path(&w)).await.is_some());
    assert_eq!(stored_lends(&w).len(), 1);
}

/// A real install at the lend's paths: what a bring-your-own machine, or this very host, may hold.
fn real_index() -> String {
    let index = json!({ "accounts": [{ "id": CLAUDE, "agent": "claude", "label": "real", "createdAt": "x", "importedAt": "x" }] });
    format!("{}\n", json::stringify(&index))
}
fn real_claude() -> String {
    json::stringify(&json!({ "claudeAiOauth": { "accessToken": "real", "refreshToken": REFRESH_MARKER } }))
}

/// "a real index or login refuses the preview and the lend, and is left byte for byte"
#[rt::test(paused)]
async fn a_real_index_or_login_refuses_the_preview_and_the_lend() {
    type File = fn(&LendWorld) -> String;
    let index: File = |w| w.vm_index_path.clone();
    let cases: [(&str, File, String); 6] = [
        ("index", index, real_index()),
        ("claude", claude_path, real_claude()),
        ("codex", codex_path, json::stringify(&json!({ "tokens": { "access_token": "real", "refresh_token": REFRESH_MARKER } }))),
        ("api key", codex_path, json::stringify(&json!({ "OPENAI_API_KEY": "sk-real" }))),
        ("mcp login", claude_path, json::stringify(&json!({ "mcpOAuth": { "s": { "refreshToken": REFRESH_MARKER } } }))),
        ("unreadable", index, "not json".into()),
    ];
    for (describe, file, content) in cases {
        let w = world().await;
        let path = file(&w);
        plant(&path, &content).await;
        let preview = refused(w.lends.preview(&chat_1(), BOX, &json!({ "claude": ["ana"], "codex": ["bo"] })).await);
        let lend = refused(w.lends.lend(&chat_1(), BOX, &lend_both()).await);
        for error in [preview, lend] {
            assert_eq!(error.code(), Some("LEND_APPDIR_IN_USE"), "{describe}");
            assert!(error.message().contains(&path), "{describe}: {}", error.message());
        }
        w.lends.settled().await;
        assert_eq!(w.read_vm(&path).await.as_ref(), Some(&content), "{describe}");
        assert_eq!(stored_lends(&w), [], "{describe}: no record");
        assert!(!calls(&w).iter().any(|method| method == "agent.ensurePaths" || method == "fs.rm"), "{describe}");
    }
}

/// "an access-token-only real login holds no refresh token and is still not ours: not overwritten, not deleted on end"
#[rt::test(paused)]
async fn an_access_token_only_real_login_is_still_not_ours() {
    let real = json::stringify(&json!({ "claudeAiOauth": { "accessToken": "real", "expiresAt": NOW + HOUR }, "mcpOAuth": { "server": { "accessToken": "mcp" } } }));
    let w = world().await;
    let path = claude_path(&w);
    plant(&path, &real).await;
    assert_eq!(code(w.lends.preview(&chat_1(), BOX, &json!({ "claude": ["ana"] })).await), "LEND_APPDIR_IN_USE");
    assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_claude()).await), "LEND_APPDIR_IN_USE");
    assert_eq!(w.read_vm(&path).await.as_ref(), Some(&real));

    // It appears under a stored active record.
    fs::write_file(&path, STALE_LOGIN).await.unwrap();
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    fs::write_file(&path, &*real).await.unwrap();
    reconnect(&w);
    w.lends.settled().await;
    assert_eq!(w.read_vm(&path).await.as_ref(), Some(&real));
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.read_vm(&path).await.as_ref(), Some(&real));
}

/// "a file with the very bytes of the host's login is that login, on a machine paired on this host"
#[rt::test(paused)]
async fn a_file_with_the_very_bytes_of_the_hosts_login_is_that_login() {
    let w = world().await;
    let same_shape = json::stringify(&json!({ "claudeAiOauth": { "accessToken": "real", "expiresAt": NOW + HOUR, "scopes": [] } }));
    set_host_login(&w, same_shape.clone());
    plant(&claude_path(&w), &same_shape).await;
    assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_claude()).await), "LEND_APPDIR_IN_USE");
    assert_eq!(w.read_vm(&claude_path(&w)).await, Some(same_shape));
}

/// "a reconnect gives no folder to the box's working user before ownership is checked"
#[rt::test(paused)]
async fn a_reconnect_gives_no_folder_before_ownership_is_checked() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &lend_both()).await.unwrap();

    // A real login on one account: that home stays out, the other's is still prepared.
    fs::write_file(&claude_path(&w), real_claude()).await.unwrap();
    let before = folders(&w).len();
    reconnect(&w);
    w.lends.settled().await;
    let prepared = folders(&w).split_off(before);
    assert!(prepared.contains(&dirname(&codex_path(&w))));
    assert!(!prepared.contains(&dirname(&claude_path(&w))));

    // A real index: nothing at all.
    fs::write_file(&w.vm_index_path, real_index()).await.unwrap();
    let after = folders(&w).len();
    reconnect(&w);
    w.lends.settled().await;
    assert_eq!(folders(&w).len(), after);
}

/// "a symlink at a login's path is not ours: refused, its target untouched"
#[rt::test(paused)]
async fn a_symlink_at_a_logins_path_is_not_ours() {
    let w = world().await;
    let target = join(&[&w.base, "real-login.json"]);
    fs::write_file(&target, real_claude()).await.unwrap();
    fs::mkdir(&dirname(&claude_path(&w)), MkdirOptions::new().recursive(true)).await.unwrap();
    fs::symlink(&target, &claude_path(&w)).await.unwrap();
    assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_claude()).await), "LEND_APPDIR_IN_USE");
    assert_eq!(fs::read_file_to_string(&target).await.unwrap(), real_claude());
}

/// "a file that outgrows the size limit after it was checked is not ours: read no further, and refused"
#[rt::test(paused)]
async fn a_file_that_outgrows_the_size_limit_after_it_was_checked_is_not_ours() {
    let w = world().await;
    let path = claude_path(&w);
    let grown = format!("{STALE_LOGIN}{}", " ".repeat(1024 * 1024));
    plant(&path, &grown).await;
    let request = w.connection.request.borrow().clone();
    let checked = path.clone();
    *w.connection.request.borrow_mut() = Rc::new(move |method, params, options| {
        let of_login = method == "fs.stat" && params["path"] == checked.as_str();
        let answer = request(method, params, options);
        Box::pin(async move {
            let mut stats = answer.await?;
            if of_login {
                stats["size"] = json!(STALE_LOGIN.len());
            }
            Ok(stats)
        })
    });
    assert_eq!(code(w.lends.lend(&chat_1(), BOX, &lend_claude()).await), "LEND_APPDIR_IN_USE");
    assert_eq!(w.read_vm(&path).await, Some(grown));
}

/// "a real login that appears during a lend is never overwritten or removed: the lend says why and stops asking"
#[rt::test(paused)]
async fn a_real_login_that_appears_during_a_lend_is_never_overwritten_or_removed() {
    let w = world().await;
    let path = claude_path(&w);
    let lent = w.lends.lend(&chat_1(), BOX, &claude_for(1440)).await.unwrap().lent;
    fs::write_file(&path, real_claude()).await.unwrap();

    // A host renewal, a reconnect, and the time passing would each rewrite it.
    w.files.write(&host_claude(&w), &claude_login("renewed", NOW + 9 * HOUR));
    w.lends.settled().await;
    assert_eq!(w.read_vm(&path).await, Some(real_claude()));
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::RenewalFailing);
    assert!(re!("real login").test(&lent_row(&w).status_message.unwrap()));

    advance(10 * HOUR).await;
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), 0, "nothing is spent on a login that could not be written");
    reconnect(&w);
    w.lends.settled().await;
    assert_eq!(w.read_vm(&path).await, Some(real_claude()));

    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.read_vm(&path).await, Some(real_claude()), "and a return leaves it");
    assert_eq!(stored_lends(&w), [], "nothing of ours is left to clean up");
}

/// "a real index that appears during a lend survives the rewrite and the return"
#[rt::test(paused)]
async fn a_real_index_that_appears_during_a_lend_survives() {
    let w = world().await;
    let lent = w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    fs::write_file(&w.vm_index_path, real_index()).await.unwrap();
    reconnect(&w);
    w.lends.settled().await;
    assert_eq!(w.read_vm(&w.vm_index_path).await, Some(real_index()));
    w.lends.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.read_vm(&w.vm_index_path).await, Some(real_index()));
}

/// "our own index carries the marker, and a second lend and the last return handle it"
#[rt::test(paused)]
async fn our_own_index_carries_the_marker() {
    let w = world().await;
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    assert_eq!(json::parse(&w.read_vm(&w.vm_index_path).await.unwrap()).unwrap()["lentBy"], "orquester");
    w.lends.lend(&chat("chat-2", None), BOX, &lend_codex()).await.unwrap();
    assert_eq!(indexed_ids(&w).await.len(), 2);
    w.lends.end_all(&CallerPrincipal::User, BOX, None).await.unwrap();
    assert_eq!(w.read_vm(&w.vm_index_path).await, None);
}

/// A stored lend of chat-1, for another hour.
fn entry(id: &str, account_id: &str) -> Value {
    json!({
        "label": "x", "createdAt": date::iso(NOW), "expiresAt": date::iso(NOW + HOUR), "threadId": "chat-1", "id": id, "accountId": account_id,
        "agent": "claude",
    })
}
/// The box's record holds exactly these lends.
async fn store_lends(w: &LendWorld, lends: Value) {
    let mutate = move |record: &mut StoredBox| {
        record.account_lends = Some(lends);
        Ok(())
    };
    w.store.update(BOX, mutate).await.unwrap();
}

/// "one malformed lend does not lose its box, goes back verbatim on rewrite, and a traversal id reaches no file"
#[rt::test(paused)]
async fn one_malformed_lend_does_not_lose_its_box_and_a_traversal_id_reaches_no_file() {
    let w = world().await;
    let traversal = entry("66666666-6666-4666-8666-666666666666", "../../../../home/me");
    let stored = json!([{ "id": 7, "nonsense": true }, "not even an object", traversal, entry("../../evil", CLAUDE)]);
    store_lends(&w, stored.clone()).await;
    // A fresh read of the file: the store's own parse must keep the box.
    w.store.load().await;
    assert!(w.registry.get(BOX).is_some(), "the box is still there");

    w.lends.stop().await;
    let restarted = restart(&w).await;
    assert_eq!(shown_lends(&w), None);
    assert!(!has_active_lend(w.registry.get(BOX).as_deref(), CLAUDE, NOW));
    assert!(!calls(&w).iter().any(|method| method == "fs.rm" || method == "agent.ensurePaths"));
    assert_eq!(w.files.watcher_count(&host_claude(&w)), 0);

    reconnect(&w);
    restarted.settled().await;
    let lent = restarted.lend(&chat_1(), BOX, &lend_claude()).await.unwrap().lent;
    restarted.end_one(&chat_1(), BOX, &lent[0].id).await.unwrap();
    assert_eq!(w.registry.get(BOX).unwrap().account_lends, Some(stored));
    for call in w.connection.calls.borrow().iter() {
        let params = json::stringify(&call.params);
        assert!(!params.contains("home/me") && !params.contains("evil"), "{params}");
    }
    assert_eq!(code(restarted.lend(&chat_1(), BOX, &lend_of(&[pick("claude", "../../../x")], 240)).await), "ACCOUNT_NOT_FOUND");
}

/// "a duplicate record of one lend gets one keeper, so nothing stray stays behind"
#[rt::test(paused)]
async fn a_duplicate_record_of_one_lend_gets_one_keeper() {
    let w = world().await;
    let id = "77777777-7777-4777-8777-777777777777";
    w.lends.stop().await;
    store_lends(&w, json!([entry(id, CLAUDE), entry(id, CLAUDE)])).await;
    let restarted = restart(&w).await;
    assert_eq!(w.files.watcher_count(&host_claude(&w)), 1);
    restarted.end_one(&chat_1(), BOX, id).await.unwrap();
    assert_eq!(w.files.watcher_count(&host_claude(&w)), 0);
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(stored_lends(&w), []);
}

/// "an account the host already flags stops a restarted keeper before any provider post, until its login changes"
#[rt::test(paused)]
async fn an_account_the_host_already_flags_stops_a_restarted_keeper() {
    let w = world().await;
    set_host_login(&w, claude_login("short", NOW + 2 * HOUR));
    w.lends.lend(&chat_1(), BOX, &lend_claude()).await.unwrap();
    w.lends.stop().await;
    w.accounts.borrow_mut().iter_mut().find(|account| account.id == CLAUDE).unwrap().needs_reauth = true;
    w.refresh_impl.replace(answers(AccountRefreshOutcome::InvalidGrant));
    advance(90 * MIN + 1).await;

    for _ in 0..2 {
        let restarted = restart(&w).await;
        assert_eq!(lent_row(&w).status, BoxLentAccountStatus::NeedsLogin);
        restarted.stop().await;
    }
    assert_eq!(w.refresh_calls.borrow().len(), 0);

    let restarted = restart(&w).await;
    assert!(index_on_vm(&w).await.accounts[0].needs_reauth);
    w.files.write(&host_claude(&w), &claude_login("signed-in", now_ms() + 8 * HOUR));
    restarted.settled().await;
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    assert_eq!(vm_token(&w).await, "signed-in");
    assert_eq!(w.refresh_calls.borrow().len(), 0);
}

/// "failed renewals back off from a minute to 15, a host change looks at once, and a success resets it"
#[rt::test(paused)]
async fn failed_renewals_back_off_and_a_host_change_looks_at_once() {
    let w = world().await;
    set_host_login(&w, claude_login("gone", NOW + 2 * HOUR));
    w.lends.lend(&chat_1(), BOX, &claude_for(1440)).await.unwrap();
    w.refresh_impl.replace(answers(AccountRefreshOutcome::Failed));
    let asked_after = async |ms: i64| {
        advance(ms).await;
        w.lends.settled().await;
        w.refresh_calls.borrow().len()
    };
    // Past the last usable minutes, so the broker has nothing to fall back on. The timer armed at install fires once.
    let mut asked = asked_after(3 * HOUR - 4 * MIN).await;
    assert!(asked >= 1);
    for wait in [1, 2, 4, 8, 15, 15] {
        // Just short of the wait, nothing; at the wait, one more attempt.
        assert_eq!(asked_after(wait * MIN - 1).await, asked, "{wait} min");
        let now = asked_after(1).await;
        assert!(now > asked, "{wait} min");
        asked = now;
    }
    assert_eq!(asked_after(10 * MIN).await, asked, "still 15 minutes apart");

    w.refresh_impl.replace(renews(&w, "short-again", 2));
    w.files.write(&host_claude(&w), &claude_login("gone", now_ms() + MIN));
    w.lends.settled().await;
    assert_eq!(w.refresh_calls.borrow().len(), asked + 1, "a host change does not wait");
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
}

/// "a token of unknown expiry: the file is rewritten before the hour it claims runs out, with no refresh"
#[rt::test(paused)]
async fn a_token_of_unknown_expiry_is_rewritten_with_no_refresh() {
    let w = world().await;
    w.host_local.borrow_mut().insert(CLAUDE.into()); // a host CLI owns it, so the broker answers as is
    set_host_login(&w, json::stringify(&json!({ "claudeAiOauth": { "accessToken": "no-expiry", "refreshToken": REFRESH_MARKER } })));
    w.lends.lend(&chat_1(), BOX, &claude_for(1440)).await.unwrap();
    assert_eq!(vm_oauth(&w).await["expiresAt"], NOW + HOUR);
    for look in 1..=3 {
        advance(30 * MIN).await;
        w.lends.settled().await;
        assert_eq!(vm_oauth(&w).await["expiresAt"], NOW + look * 30 * MIN + HOUR);
    }
    assert_eq!(w.refresh_calls.borrow().len(), 0);
}

/// "a token of unknown expiry whose planned rewrite fails is written again by the retry"
#[rt::test(paused)]
async fn a_failed_rewrite_of_a_token_of_unknown_expiry_is_written_by_the_retry() {
    let w = world().await;
    w.host_local.borrow_mut().insert(CLAUDE.into());
    set_host_login(&w, json::stringify(&json!({ "claudeAiOauth": { "accessToken": "no-expiry", "refreshToken": REFRESH_MARKER } })));
    w.lends.lend(&chat_1(), BOX, &claude_for(1440)).await.unwrap();
    let write = w.connection.write_file.replace(Rc::new(|_, _, _| Box::pin(async { Err(Error::new("disk full")) })));
    advance(30 * MIN).await;
    w.lends.settled().await;
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::RenewalFailing);
    w.connection.write_file.replace(write);
    advance(MIN).await;
    w.lends.settled().await;
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    assert_eq!(vm_oauth(&w).await["expiresAt"], NOW + 31 * MIN + HOUR);
}

/// "the old deadline firing does not end a lend whose end time moved"
#[rt::test(paused)]
async fn the_old_deadline_firing_does_not_end_a_lend_whose_end_time_moved() {
    let w = world().await;
    let lent = w.lends.lend(&chat_1(), BOX, &claude_for(60)).await.unwrap().lent;
    // The extension has landed in the record; its re-arm has not run yet.
    let extend = |record: &mut StoredBox| {
        record.account_lends.as_mut().unwrap()[0]["expiresAt"] = date::iso(NOW + 120 * MIN).into();
        Ok(())
    };
    w.store.update(BOX, extend).await.unwrap();
    advance(60 * MIN).await;
    w.lends.settled().await;
    assert_eq!(lent_row(&w).id, lent[0].id);
    assert_eq!(lent_row(&w).status, BoxLentAccountStatus::Active);
    advance(60 * MIN).await;
    w.lends.settled().await;
    assert_eq!(stored_lends(&w), []);
}

/// "a time limit reached while a call that extends the lend still installs: the new end time holds, or the old one when the call fails"
#[rt::test(paused)]
async fn a_time_limit_reached_during_an_extending_call_waits_for_its_outcome() {
    for succeeds in [true, false] {
        let w = world().await;
        w.add_account(BoxLendAgent::Claude, OTHER_CLAUDE, "cy@example.com", NOW + 8 * HOUR);
        let first = w.lends.lend(&chat_1(), BOX, &claude_for(60)).await.unwrap().lent;
        // The new account's token needs a refresh, which is still running when the old limit comes.
        let other = w.host_path(BoxLendAgent::Claude, OTHER_CLAUDE);
        w.files.texts.borrow_mut().insert(other.clone(), claude_login("short", NOW + 10 * MIN));
        let (asked, finish) = (Deferred::new(), Deferred::<()>::new());
        let (refreshing, wait, files, path) = (asked.promise(), finish.promise(), w.files.clone(), other.clone());
        w.refresh_impl.replace(Rc::new(move |_, _| {
            asked.resolve(());
            let (wait, files, path) = (wait.clone(), files.clone(), path.clone());
            Box::pin(async move {
                wait.await;
                files.write(&path, &claude_login("fresh", now_ms() + 8 * HOUR));
                Ok(AccountRefreshOutcome::Refreshed)
            })
        }));
        advance(59 * MIN + 30_000).await;
        w.lends.settled().await;
        let lending = w.lends.lend(&chat_1(), BOX, &lend_of(&[pick("claude", CLAUDE), pick("claude", OTHER_CLAUDE)], 120));
        refreshing.await;
        advance(MIN).await;
        if succeeds {
            finish.resolve(());
            let lent = lending.await.unwrap().lent;
            assert_eq!(lent.len(), 2);
            let kept = lent.iter().find(|lend| lend.id == first[0].id).unwrap();
            assert_eq!(kept.expires_at, date::iso(NOW + 59 * MIN + 30_000 + 120 * MIN));
            assert_eq!(vm_token(&w).await, format!("{CLAUDE}-access"));
            continue;
        }
        let write = w.connection.write_file.borrow().clone();
        w.connection.write_file.replace(Rc::new(move |path, data, options| {
            if path == other {
                return Box::pin(async { Err(Error::new("disk full")) });
            }
            write(path, data, options)
        }));
        finish.resolve(());
        assert_eq!(code(lending.await), "LEND_INSTALL_FAILED");
        advance(1).await;
        w.lends.settled().await;
        assert_eq!(w.read_vm(&claude_path(&w)).await, None);
        assert_eq!(stored_lends(&w), []);
    }
}

/// "two lends of one account at once: the second waits for the first's install and answers with the login there"
#[rt::test(paused)]
async fn two_lends_of_one_account_at_once_run_one_after_the_other() {
    let w = world().await;
    set_host_login(&w, claude_login("short", NOW + 10 * MIN));
    let (refreshing, finish) = held_refresh(&w, "fresh");
    let first = w.lends.lend(&chat_1(), BOX, &lend_claude());
    refreshing.await;
    w.enabled_reads.set(0);
    let second = w.lends.lend(&chat_1(), BOX, &claude_for(300));
    tick().await;
    tick().await;
    assert_eq!(w.enabled_reads.get(), 0, "the second call starts nothing while the first installs");
    finish.resolve(());
    let (installed, repeated) = (first.await.unwrap(), second.await.unwrap());
    assert_eq!(repeated.lent[0].id, installed.lent[0].id);
    assert_eq!(repeated.lent[0].status, BoxLentAccountStatus::Active);
    assert_eq!(repeated.lent[0].expires_at, date::iso(NOW + 300 * MIN));
    assert_eq!(vm_token(&w).await, "fresh");
    assert_eq!(stored_lends(&w).len(), 1);
}

/// "a lend in flight across stop writes nothing after it and leaves no watcher; the next start cleans up"
#[rt::test(paused)]
async fn a_lend_in_flight_across_stop_writes_nothing_after_it() {
    let w = world().await;
    set_host_login(&w, claude_login("short", NOW + 10 * MIN));
    let (refreshing, finish) = held_refresh(&w, "late");
    let lending = w.lends.lend(&chat_1(), BOX, &lend_claude());
    refreshing.await;
    let lends = w.lends.clone();
    let stopping = rt::spawn(async move { lends.stop().await });
    finish.resolve(());
    stopping.await;
    refused(lending.await);
    assert_eq!(w.read_vm(&claude_path(&w)).await, None);
    assert_eq!(w.read_vm(&w.vm_index_path).await, None);
    assert_eq!(w.files.watcher_count(&host_claude(&w)), 0);
    assert!(has_ended(&stored_lends(&w)[0]), "all or nothing, across a restart too");

    restart(&w).await;
    assert_eq!(stored_lends(&w), []);
}

/// "a symlinked workspaces root: a chat naming its project canonically still lends and returns"
#[rt::test(paused)]
async fn a_symlinked_workspaces_root_still_lends_and_returns() {
    let w = world().await;
    let real = join(&[&w.base, "real-workspaces", "w", "p"]);
    fs::mkdir(&real, MkdirOptions::new().recursive(true)).await.unwrap();
    fs::symlink(&join(&[&w.base, "real-workspaces"]), &join(&[&w.base, "workspaces"])).await.unwrap();
    let path = join(&[&w.base, "workspaces", "w", "p"]);
    let moved = move |record: &mut StoredBox| {
        record.project = Some(Some(StoredBoxProject { workspace: "w".into(), name: "p".into(), path, ..Default::default() }));
        Ok(())
    };
    w.store.update(BOX, moved).await.unwrap();
    let canonical = chat("chat-1", Some(&real));
    let lent = w.lends.lend(&canonical, BOX, &lend_claude()).await.unwrap().lent;
    assert_eq!(lent.len(), 1);
    assert!(matches!(w.registry.locate(&real), ProjectLocation::Box { .. }), "so a chat's `projectBoxId` finds it too");
    assert_eq!(w.lends.end_one(&canonical, BOX, &lent[0].id).await.unwrap().lends, []);
    let elsewhere = chat("other", Some(&join(&[&w.base, "elsewhere"])));
    assert_eq!(code(w.lends.preview(&elsewhere, BOX, &json!({ "claude": ["ana"] })).await), "BOX_NOT_FOUND");
}

/// "an offline Windows box's home is its own path, from the OS on its record"
#[rt::test(paused)]
async fn an_offline_windows_boxs_home_is_its_own_path() {
    let w = world().await;
    let mut record = StoredBox {
        id: "box-win".into(),
        kind: "windows".into(),
        os: Some(Some("win32".into())),
        account_lends: Some(json!([entry("88888888-8888-4888-8888-888888888888", CLAUDE)])),
        ..stored_box()
    };
    temporary("chat-1")(&mut record);
    w.store.insert(record).await.unwrap();
    let home = w.registry.summary("box-win").unwrap().lent_accounts.unwrap().remove(0).home;
    assert!(re!(r"^[A-Za-z]:\\").test(&home), "{home}");
    assert!(!home.contains('/'), "{home}");
}
