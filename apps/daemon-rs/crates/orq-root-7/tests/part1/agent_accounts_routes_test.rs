//! Port of apps/daemon/src/agent-accounts-routes.test.ts
//!
//! `DELETE /api/agent-accounts/:id` refuses while a session still runs under the account: that session would re-create the deleted home as an
//! orphan. The Claude sign-in's code route maps the link's verdicts to statuses.
use crate::support::{FakeSessions, LOCAL, call, resolved, send, server, session};
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::AgentAccount;
use orq_root_4::agent_accounts::ImportAccountInput;
use orq_root_4::claude_oauth_link::{ClaudeLinkErrorCode, ClaudeLinkRefusal, ClaudeLinkSubmitResult};
use orq_root_7::daemon_index::{AgentAccountHomes, ClaudeSignIn, Services};
use rt::Result;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

#[derive(Default)]
struct Homes {
    removed: RefCell<Vec<String>>,
    imported: RefCell<Vec<ImportAccountInput>>,
}
#[async_trait(?Send)]
impl AgentAccountHomes for Homes {
    async fn remove_account(&self, id: &str) -> Result<()> {
        self.removed.borrow_mut().push(id.to_owned());
        Ok(())
    }
    async fn import_account(&self, input: ImportAccountInput) -> Result<AgentAccount> {
        self.imported.borrow_mut().push(input);
        Ok(AgentAccount::default())
    }
}

fn accounts_route(live: &[&str], homes: Rc<Homes>, claude_link: Option<Rc<dyn ClaudeSignIn>>) -> (Fastify, TempDir) {
    accounts_route_with(live, &[], homes, claude_link)
}
fn accounts_route_with(live: &[&str], unclaimed: &[&str], homes: Rc<Homes>, claude_link: Option<Rc<dyn ClaudeSignIn>>) -> (Fastify, TempDir) {
    let appdir = temp_dir("orq-accounts-route-");
    let sessions = FakeSessions {
        live: live.iter().map(|id| (*id).to_owned()).collect(),
        unclaimed: RefCell::new(unclaimed.iter().map(|id| (*id).to_owned()).collect()),
        rows: vec![
            session(json!({ "id": "s1", "title": "Fix the build", "accountId": "acc-busy" })),
            session(json!({ "id": "s2", "title": "Other", "accountId": "acc-other" })),
        ],
        ..FakeSessions::default()
    };
    let services =
        Services { sessions: Some(Rc::new(sessions)), agent_accounts: Some(homes), claude_oauth_link: claude_link, ..Services::default() };
    (server(resolved(&appdir.join("daemon"), &appdir.join("ws")), services, LOCAL), appdir)
}

/// an account a live session runs under is not deleted, and the tab is named
#[rt::test]
async fn an_account_a_live_session_runs_under_is_not_deleted_and_the_tab_is_named() {
    let homes = Rc::new(Homes::default());
    let (app, _appdir) = accounts_route(&["acc-busy"], homes.clone(), None);
    let refused = call(&app, "DELETE", "/api/agent-accounts/acc-busy").await;
    assert_eq!(refused.status_code, 409);
    assert!(refused.json().unwrap()["error"].as_str().unwrap().contains("\"Fix the build\""));
    assert_eq!(*homes.removed.borrow(), [""; 0]);

    let ok = call(&app, "DELETE", "/api/agent-accounts/acc-idle").await;
    assert_eq!(ok.status_code, 200);
    assert_eq!(*homes.removed.borrow(), ["acc-idle"]);
    app.close().await.unwrap();
}

/// an account a terminal without its tab may run under is not deleted until that terminal ends
#[rt::test]
async fn an_account_a_terminal_without_its_tab_may_run_under_is_not_deleted_until_it_ends() {
    let homes = Rc::new(Homes::default());
    let (app, _appdir) = accounts_route_with(&[], &["acc-held", "acc-ended"], homes.clone(), None);
    let refused = call(&app, "DELETE", "/api/agent-accounts/acc-held").await;
    assert_eq!(refused.status_code, 409);
    assert!(refused.json().unwrap()["error"].as_str().unwrap().contains("lost its tab"));
    assert_eq!(*homes.removed.borrow(), [""; 0]);

    let ended = call(&app, "DELETE", "/api/agent-accounts/acc-ended").await;
    assert_eq!(ended.status_code, 200);
    assert_eq!(*homes.removed.borrow(), ["acc-ended"]);
    app.close().await.unwrap();
}

/// the host's own grok login is imported whatever else the request carries
#[rt::test]
async fn the_hosts_own_grok_login_is_imported_whatever_else_the_request_carries() {
    let homes = Rc::new(Homes::default());
    let (app, _appdir) = accounts_route(&[], homes.clone(), None);
    let res = send(&app, "POST", "/api/agent-accounts", &json!({ "fromSystem": "grok", "from": 5, "label": 5 })).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let imported = homes.imported.borrow();
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].from.as_deref().map(rt::path::basename).as_deref(), Some("auth.json"));
    assert_eq!(imported[0].label, None);
    app.close().await.unwrap();
}

/// an import or a default account of the wrong type is a 400 that says so
#[rt::test]
async fn an_import_or_a_default_account_of_the_wrong_type_is_a_400_that_says_so() {
    let (app, _appdir) = accounts_route(&[], Rc::default(), None);
    for name in ["from", "content", "label"] {
        let mut given = json!({ "content": "{}" });
        given[name] = 5.into();
        let res = send(&app, "POST", "/api/agent-accounts", &given).await;
        assert_eq!((res.status_code, res.json().unwrap()), (400, json!({ "error": format!("{name} must be a string.") })));
    }
    let res = send(&app, "PUT", "/api/agent-accounts/defaults", &json!(5)).await;
    assert_eq!((res.status_code, res.json().unwrap()), (400, json!({ "error": "The body must be an object." })));
    app.close().await.unwrap();
}

struct Link {
    submitted: RefCell<Vec<String>>,
    verdicts: RefCell<VecDeque<ClaudeLinkSubmitResult>>,
}
#[async_trait(?Send)]
impl ClaudeSignIn for Link {
    async fn submit(&self, code: &str) -> Result<ClaudeLinkSubmitResult> {
        self.submitted.borrow_mut().push(code.to_owned());
        Ok(self.verdicts.borrow_mut().pop_front().unwrap())
    }
}

/// the Claude sign-in code route answers the account, or the link's refusal as a status
#[rt::test]
async fn the_claude_sign_in_code_route_answers_the_account_or_the_refusal_as_a_status() {
    let refusal = |code, error: &str| Err(ClaudeLinkRefusal { code, error: error.to_owned() });
    let link = Rc::new(Link {
        submitted: RefCell::default(),
        verdicts: RefCell::new(VecDeque::from([
            Ok(AgentAccount { id: "acc-new".into(), ..AgentAccount::default() }),
            refusal(ClaudeLinkErrorCode::Invalid, "That code was not accepted"),
            refusal(ClaudeLinkErrorCode::Idle, "No Claude sign-in is in progress"),
            refusal(ClaudeLinkErrorCode::Upstream, "Claude token exchange failed"),
        ])),
    });
    let (app, _appdir) = accounts_route(&[], Rc::default(), Some(link.clone()));
    let post = async |code: &str| send(&app, "POST", "/api/agent-accounts/claude/link/code", &json!({ "code": code })).await;
    let empty = post("  ").await;
    assert_eq!(empty.status_code, 400);
    assert!(link.submitted.borrow().is_empty(), "an empty paste never reaches the link");

    let ok = post("abc#state").await;
    assert_eq!(ok.status_code, 200);
    assert_eq!(ok.json().unwrap()["id"], "acc-new");
    assert_eq!(post("abc#state").await.status_code, 400);
    assert_eq!(post("abc#state").await.status_code, 409);
    let upstream = post("abc#state").await;
    assert_eq!(upstream.status_code, 502);
    assert!(upstream.json().unwrap()["error"].as_str().unwrap().contains("token exchange failed"));
    app.close().await.unwrap();
}
