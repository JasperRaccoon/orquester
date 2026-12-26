//! `approval-double.ts` has no test of its own: these hold what the executor's and the tool families' tests rely on.
use super::super::contract::{ApprovalFamily, ApprovalKind, ApprovalOutcome, ApprovalPort, ApprovalRequest, ApprovedOutcome, Grant, GrantQuery};
use super::{CardAnswer, FakeApprovalPort};
use orq_api_5::api_pkg::ToolApprovalScope;
use rt::abort::AbortController;

fn card() -> ApprovalRequest {
    ApprovalRequest {
        thread_id: "t1".into(),
        caller_project_path: "/w/p".into(),
        tool: "create_workflow".into(),
        kind: ApprovalKind::Admin,
        family: ApprovalFamily::Workflows,
        title: "A card".into(),
        scope: ToolApprovalScope { label: "p".into(), projects: None },
        reason: None,
        sections: vec![],
        secret_fields: vec![],
        grant_options: vec![],
        workflow_id: None,
        target_project_path: None,
        workflow_referenced_prompt: None,
        pending_projects: None,
        workspace_targets: None,
        remember_option: None,
        delivered: None,
    }
}

/// Cards get their own ids unless the answer names one; an aborted call is cancelled without asking the answer.
#[rt::test]
async fn cards_are_recorded_and_answered_as_scripted() {
    let signal = AbortController::new().signal();
    let port = FakeApprovalPort::new();
    assert_eq!(port.request(card(), signal.clone()).await.unwrap(), ApprovalOutcome::approved("a_1"));

    // The answer may use the port it answers for.
    let inner = std::rc::Rc::downgrade(&port);
    port.answer_with(CardAnswer::with(move |_card| {
        inner.upgrade().unwrap().answer_with(ApprovalOutcome::TimedOut { approval_id: String::new() });
        ApprovedOutcome { approval_id: "mine".into(), grant_id: Some("g_1".into()), ..ApprovedOutcome::default() }.into()
    }));
    let named = port.request(card(), signal.clone()).await.unwrap();
    assert_eq!(named, ApprovedOutcome { approval_id: "mine".into(), grant_id: Some("g_1".into()), ..ApprovedOutcome::default() }.into());
    assert_eq!(port.request(card(), signal).await.unwrap(), ApprovalOutcome::TimedOut { approval_id: "a_3".into() });

    port.answer_with(CardAnswer::with(|_card| panic!("an aborted call's card is not answered")));
    let gone = AbortController::new();
    gone.abort();
    let cancelled = ApprovalOutcome::Cancelled { approval_id: "a_4".into(), reason: None };
    assert_eq!(port.request(card(), gone.signal()).await.unwrap(), cancelled);
    assert_eq!(port.cards.borrow().len(), 4);
}

/// Grants are honoured by the config package's rules, with the ids and dates TS fills in.
#[rt::test]
async fn grants_are_filled_in_and_honoured_by_the_config_rules() {
    let grant = |scope: &str, id: &str| Grant {
        id: id.into(),
        family: "desktops".into(),
        scope: scope.into(),
        project_path: "/w/p".into(),
        thread_id: (scope == "chat").then(|| "other".to_owned()),
        ..Grant::default()
    };
    let port = FakeApprovalPort::new().grant(grant("chat", "named")).grant(grant("project", ""));
    let query = GrantQuery {
        family: "desktops".into(),
        caller_runtime_mode: "full-access".into(),
        thread_id: "t1".into(),
        project_path: "/w/p".into(),
        ..GrantQuery::default()
    };
    let found = port.find_grant(&query).await.unwrap().unwrap();
    assert_eq!((found.id.as_str(), found.created_at.as_str()), ("g_2", "2026-10-15T00:00:00.000Z"));
    let below = GrantQuery { caller_runtime_mode: "approval-required".into(), ..query.clone() };
    assert_eq!(port.find_grant(&below).await.unwrap(), None);
    assert_eq!(*port.grant_queries.borrow(), [query, below]);
}
