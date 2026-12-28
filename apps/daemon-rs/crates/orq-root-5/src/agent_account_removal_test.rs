use super::*;
use orq_api_5::api_pkg::{AgentAccount, AgentAccountDefaults, SessionActivity, SessionAttention};
use rt::re;
use std::cell::{Cell, RefCell};

fn account(id: &str) -> AgentAccount {
    AgentAccount { id: id.into(), agent: AgentAccountAgent::Claude, label: id.into(), ..Default::default() }
}

fn chat(id: &str, account_id: &str, state: SessionActivityState, attention: Option<SessionAttention>) -> SessionSummary {
    SessionSummary {
        id: id.into(),
        kind: RegistryKind::AgentChat,
        ref_id: "claude".into(),
        account_id: Some(account_id.into()),
        title: id.into(),
        project_path: "/p".into(),
        cwd: "/p".into(),
        created_at: "2026-11-01T00:00:00.000Z".into(),
        activity: Some(SessionActivity { state, attention, ..Default::default() }),
        ..Default::default()
    }
}
fn idle(id: &str, account_id: &str) -> SessionSummary {
    chat(id, account_id, SessionActivityState::Idle, Some(SessionAttention::Finished))
}

fn defaults(claude: &str, codex: Option<&str>) -> AgentAccountDefaults {
    AgentAccountDefaults { claude: Some(claude.into()), codex: codex.map(Into::into), grok: None }
}

/// The outcome, and the switches made: `(session, account)`.
async fn run(id: &str, sessions: Vec<SessionSummary>, accounts: Vec<AgentAccount>, defaults: AgentAccountDefaults) -> (std::result::Result<(), String>, Vec<(String, String)>) {
    let switches = Rc::new(RefCell::new(Vec::new()));
    let (seen, n) = (switches.clone(), Cell::new(0));
    let deps = AccountReleaseDeps {
        sessions,
        accounts: AgentAccountsResponse { accounts, defaults },
        switch_account: Rc::new(move |session_id, input| {
            seen.borrow_mut().push((session_id, input.account_id));
            Box::pin(async { Ok(()) })
        }),
        new_command_id: Rc::new(move || format!("cmd-{}", n.replace(n.get() + 1))),
    };
    let outcome = release_account_for_removal(id, &deps).await;
    (outcome, switches.take())
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(session, account)| (session.to_string(), account.to_string())).collect()
}

/// "a chat whose status light reads working refuses the removal and moves no chat"
#[rt::test]
async fn a_working_chat_refuses_the_removal_and_moves_no_chat() {
    let sessions = vec![
        idle("idle", "a"),
        chat("working", "a", SessionActivityState::Working, None),
        chat("waiting", "a", SessionActivityState::Waiting, Some(SessionAttention::NeedsInput)),
    ];
    let (outcome, switches) = run("a", sessions, vec![account("a"), account("b")], defaults("b", None)).await;
    let error = outcome.unwrap_err();
    assert!(re!(r#"still working: "working"\. "#).test(&error), "{error}");
    assert_eq!(switches, vec![]);
}

/// "an open terminal tab refuses the removal and moves no chat, a finished one does not"
#[rt::test]
async fn an_open_terminal_tab_refuses_the_removal_and_moves_no_chat() {
    let accounts = vec![account("a"), account("b")];
    let terminal = SessionSummary { kind: RegistryKind::Agent, ..idle("terminal", "a") };
    let (outcome, switches) = run("a", vec![idle("idle", "a"), terminal.clone()], accounts.clone(), defaults("b", None)).await;
    assert_eq!(outcome, Err("This account is still in use by \"terminal\". Close that tab first, then remove it.".to_owned()));
    assert_eq!(switches, vec![]);

    let finished = SessionSummary { status: SessionStatus::Exited, ..terminal };
    let (outcome, switches) = run("a", vec![idle("idle", "a"), finished], accounts, defaults("b", None)).await;
    assert!(outcome.is_ok());
    assert_eq!(switches, pairs(&[("idle", "b")]));
}

/// "idle chats move to the agent's default, or another signed-in account when the removed one is the default"
#[rt::test]
async fn idle_chats_move_to_the_default_or_another_signed_in_account() {
    let sessions = vec![idle("one", "a"), idle("two", "a"), idle("other", "b")];
    let accounts = vec![account("a"), AgentAccount { needs_reauth: true, ..account("stale") }, account("b"), account("c")];

    let (outcome, switches) = run("a", sessions.clone(), accounts.clone(), defaults("c", None)).await;
    assert!(outcome.is_ok());
    assert_eq!(switches, pairs(&[("one", "c"), ("two", "c")]));

    let (_, switches) = run("a", sessions, accounts, defaults("a", None)).await;
    assert_eq!(switches, pairs(&[("one", "b"), ("two", "b")]));
}

/// "the last account of its agent hands its idle chats to the server's own login"
#[rt::test]
async fn the_last_account_hands_its_idle_chats_to_the_servers_own_login() {
    let accounts = vec![account("a"), AgentAccount { agent: AgentAccountAgent::Codex, ..account("x") }];
    let (_, switches) = run("a", vec![idle("one", "a")], accounts, defaults("a", Some("x"))).await;
    assert_eq!(switches, pairs(&[("one", SYSTEM_ACCOUNT_ID)]));
}
