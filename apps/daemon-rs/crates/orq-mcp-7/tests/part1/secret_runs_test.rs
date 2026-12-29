//! Port of apps/daemon/src/mcp/tools/secret-runs.test.ts
//!
//! `list_secrets`, `run_with_secrets`, `get_secret_run` and `cancel_secret_run` through the executor, against a fake DaemonApi: an allowed
//! command runs without a card; any other raises the owner's Admin card (command, secrets, machine, the Always allow option) and starts only
//! once approved, telling the run engine whether to remember it; a workflow-owned chat cannot raise one; a name that resolves to nothing is
//! refused by the engine without a card.
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{ApprovalFamily, ApprovalKind, ApprovalPreviewSection, SecretRunStatus, SecretRunSummary};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonOutcome, DaemonRefusal, SecretRunApproval, SecretRunStartRequest};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_7::mcp::executor::ExecutorDeps;
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ApprovedOutcome, ThreadCaller};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

fn summary(status: SecretRunStatus) -> SecretRunSummary {
    SecretRunSummary {
        run_id: "srun_1".into(),
        thread_id: Some("thread-1".into()),
        secrets: vec!["KS_PASS".into()],
        command: "./sign.sh".into(),
        machine_id: None,
        machine_name: "Orquester host".into(),
        cwd: None,
        status,
        exit_code: (status == SecretRunStatus::Succeeded).then_some(0),
        signal: None,
        started_at: "2026-12-19T10:00:00.000Z".into(),
        finished_at: Some("2026-12-19T10:00:01.000Z".into()),
        deadline_at: "2026-12-19T12:00:00.000Z".into(),
        output: "signed with «secret:KS_PASS»\n".into(),
        output_bytes: 25,
        problem: None,
        remembered: None,
    }
}

struct Rig {
    _root: Root,
    project: String,
    api: Rc<FakeDaemonApi>,
    starts: Rc<RefCell<Vec<SecretRunStartRequest>>>,
    reads: Rc<RefCell<Vec<(String, i64)>>>,
    cancels: Rc<RefCell<Vec<String>>>,
    /// What the engine answers a start with, instead of a run that succeeded.
    next: Rc<RefCell<Option<DaemonOutcome<SecretRunSummary>>>>,
}
impl Rig {
    fn new() -> Self {
        let root = Root::new("mcp-secret-runs-", &["acme/app"]);
        let project = root.join("acme/app");
        let api = FakeDaemonApi::new();
        api.set_roots(&root.path);
        let starts: Rc<RefCell<Vec<SecretRunStartRequest>>> = Rc::default();
        let reads: Rc<RefCell<Vec<(String, i64)>>> = Rc::default();
        let cancels: Rc<RefCell<Vec<String>>> = Rc::default();
        let next: Rc<RefCell<Option<DaemonOutcome<SecretRunSummary>>>> = Rc::default();
        {
            let (starts, next) = (starts.clone(), next.clone());
            let mut optional = api.optional.borrow_mut();
            optional.secret_run_start = Some(Rc::new(move |request, _| {
                starts.borrow_mut().push(request);
                let answer = next.borrow().clone().unwrap_or_else(|| Ok(summary(SecretRunStatus::Succeeded)));
                Box::pin(async move { Ok(answer) })
            }));
            let (reads, cancels) = (reads.clone(), cancels.clone());
            optional.secret_run_read = Some(Rc::new(move |run_id, wait_ms, _| {
                reads.borrow_mut().push((run_id, wait_ms));
                Box::pin(async { Ok(Ok(summary(SecretRunStatus::Succeeded))) })
            }));
            optional.secret_run_cancel = Some(Rc::new(move |run_id, _| {
                cancels.borrow_mut().push(run_id);
                Box::pin(async { Ok(Ok(summary(SecretRunStatus::Cancelled))) })
            }));
        }
        let at = "2026-12-19T10:00:00.000Z";
        let secret = |name: &str, project_path: Option<&str>, allowed: Value| {
            let id = format!("sec_{}aaaaaaaa", name.to_lowercase());
            json!({ "id": id, "name": name, "projectPath": project_path, "repoKey": null, "createdAt": at, "updatedAt": at, "allowed": allowed })
        };
        let bundle = json!([{
            "id": "cmd_0aaaaaaaaa", "cwd": null, "envNames": ["W"], "command": "./gradlew bundleRelease *", "machineId": "ts:pc", "createdAt": at, "source": "user",
        }]);
        let secrets = json!({ "secrets": [secret("KS_PASS", Some(&project), bundle), secret("NPM_TOKEN", None, json!([]))] });
        api.serve("GET", "/api/secrets", 200, secrets)
            .serve("GET", "/api/machines/ts%3Apc", 200, json!({ "machine": { "id": "ts:pc", "name": "jasper-pc" } }));
        Self { _root: root, project, api, starts, reads, cancels, next }
    }
    fn chat(&self) -> ThreadCaller {
        ThreadCaller { thread_id: "thread-1".into(), title: "Release".into(), agent_id: AgentAdapterId::Codex, ..chat_of(&self.project) }
    }
    async fn exec(&self, name: &str, args: Value, port: Option<&Rc<FakeApprovalPort>>) -> CallToolResult {
        self.exec_as(self.chat(), name, args, port).await
    }
    async fn exec_as(&self, who: ThreadCaller, name: &str, args: Value, port: Option<&Rc<FakeApprovalPort>>) -> CallToolResult {
        let deps = ExecutorDeps { now: Some(Rc::new(|| 0)), ..approvals(port) };
        execute(&deps, &self.api, who, name, args).await
    }
    fn started(&self) -> usize {
        self.starts.borrow().len()
    }
    fn last_approved(&self) -> Option<SecretRunApproval> {
        self.starts.borrow().last().unwrap().approved
    }
}

fn denying() -> Rc<FakeApprovalPort> {
    FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: None })
}
/// `args` of the release build.
fn bundle_release(extra: Value) -> Value {
    let mut args = json!({ "secrets": ["KS_PASS"], "command": "./gradlew bundleRelease --info" });
    rt::json::spread(args.as_object_mut().unwrap(), &extra);
    args
}
fn npm_publish() -> Value {
    json!({ "secrets": ["NPM_TOKEN"], "command": "npm publish" })
}

/// list_secrets: names, scopes and allowed commands, never a value
#[rt::test]
async fn list_secrets_names_scopes_and_allowed_commands() {
    let r = Rig::new();
    let listed = ok(&r.exec("list_secrets", json!({}), None).await);
    let allowed = json!([{ "command": "./gradlew bundleRelease *", "machine": "ts:pc", "machine_id": "ts:pc", "env_names": ["W"] }]);
    let expected = json!([
        { "name": "KS_PASS", "scope": "project", "allowed_commands": allowed },
        { "name": "NPM_TOKEN", "scope": "global", "allowed_commands": [] },
    ]);
    assert_eq!(listed["secrets"], expected);
}

/// an allowed command on its machine starts at once, without a card and without an approval
#[rt::test]
async fn an_allowed_command_starts_at_once() {
    let (r, port) = (Rig::new(), FakeApprovalPort::new());
    let args = bundle_release(json!({ "machine_id": "ts:pc", "env": { "W": "/tmp/w" } }));
    let result = ok(&r.exec("run_with_secrets", args, Some(&port)).await);
    assert_eq!(card_count(&port), 0);
    let body = json!({ "secrets": ["KS_PASS"], "command": "./gradlew bundleRelease --info", "machineId": "ts:pc", "env": { "W": "/tmp/w" } });
    assert_eq!(*r.starts.borrow(), [SecretRunStartRequest { body, approved: None }]);
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["output"], "signed with «secret:KS_PASS»\n");
}

/// a plain variable the allowed command does not name, or another directory, raises the card
#[rt::test]
async fn another_variable_or_directory_raises_the_card() {
    let (r, port) = (Rig::new(), denying());
    let variable = bundle_release(json!({ "machine_id": "ts:pc", "env": { "GIT_CONFIG_COUNT": "1" } }));
    r.exec("run_with_secrets", variable, Some(&port)).await;
    r.exec("run_with_secrets", bundle_release(json!({ "machine_id": "ts:pc", "cwd": "/tmp/planted" })), Some(&port)).await;
    assert_eq!((card_count(&port), r.started()), (2, 0));
}

/// any other command waits for the owner's card; Always allow reaches the run engine, a denial starts nothing
#[rt::test]
async fn any_other_command_waits_for_the_card() {
    let r = Rig::new();
    let port = FakeApprovalPort::answering(ApprovalOutcome::from(ApprovedOutcome { remember: true, ..Default::default() }));
    let result = ok(&r.exec("run_with_secrets", bundle_release(json!({})), Some(&port)).await);
    let shown = card(&port, 0);
    assert_eq!((shown.kind, shown.family), (ApprovalKind::Admin, ApprovalFamily::Secrets));
    assert_eq!(shown.grant_options, []);
    assert!(shown.remember_option.is_some());
    let command = |section: &ApprovalPreviewSection| matches!(section, ApprovalPreviewSection::Code { text, .. } if text == "./gradlew bundleRelease --info");
    assert!(shown.sections.iter().any(command));
    assert_eq!(r.last_approved(), Some(SecretRunApproval { remember: true }));
    // The engine says whether it was kept; the tool says so only then.
    assert_eq!(result.get("remembered"), None);
    r.next.replace(Some(Ok(SecretRunSummary { remembered: Some(true), ..summary(SecretRunStatus::Succeeded) })));
    let kept = ok(&r.exec("run_with_secrets", bundle_release(json!({})), Some(&port)).await);
    assert!(rt::json::truthy(&kept["remembered"]));
    r.next.replace(None);

    ok(&r.exec("run_with_secrets", npm_publish(), Some(&FakeApprovalPort::new())).await);
    assert_eq!(r.last_approved(), Some(SecretRunApproval { remember: false }));

    let starts = r.started();
    assert!(is_error(&r.exec("run_with_secrets", npm_publish(), Some(&denying())).await));
    assert_eq!(r.started(), starts);
}

/// a workflow-owned chat runs allowed commands only; a name that resolves to nothing is the engine's refusal, with no card
#[rt::test]
async fn a_workflow_owned_chat_runs_allowed_commands_only() {
    let (r, port) = (Rig::new(), FakeApprovalPort::new());
    let owned = ThreadCaller { workflow_owned: true, ..r.chat() };
    refused(&r.exec_as(owned, "run_with_secrets", npm_publish(), Some(&port)).await, "ADMIN_NOT_AVAILABLE");
    assert_eq!(r.started(), 0);

    r.next.replace(Some(Err(DaemonRefusal::new("SECRET_NOT_FOUND", "No secret named MISSING."))));
    let missing = r.exec("run_with_secrets", json!({ "secrets": ["MISSING"], "command": "true" }), Some(&port)).await;
    refused(&missing, "SECRET_NOT_FOUND");
    assert_eq!(card_count(&port), 0);
}

/// get_secret_run reads the named run, waiting as long as asked; cancel_secret_run stops it, neither with a card
#[rt::test]
async fn get_secret_run_reads_and_cancel_secret_run_stops_the_named_run() {
    let (r, port) = (Rig::new(), FakeApprovalPort::new());
    let read = ok(&r.exec("get_secret_run", json!({ "run_id": "srun_1", "wait_seconds": 5 }), Some(&port)).await);
    assert_eq!((&read["status"], &read["output"]), (&json!("succeeded"), &json!("signed with «secret:KS_PASS»\n")));
    assert_eq!(*r.reads.borrow(), [("srun_1".to_owned(), 5_000)]);
    let cancelled = ok(&r.exec("cancel_secret_run", json!({ "run_id": "srun_1" }), Some(&port)).await);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!((r.cancels.borrow().as_slice(), card_count(&port)), (["srun_1".to_owned()].as_slice(), 0));
}
