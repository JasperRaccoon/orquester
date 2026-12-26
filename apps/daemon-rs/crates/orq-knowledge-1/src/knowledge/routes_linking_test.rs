//! Port of apps/daemon/src/knowledge/routes-linking.test.ts
use super::*;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{KnowledgeLinkingState, KnowledgeRelinkProgress, KnowledgeSessionOwner, KnowledgeTokenCount, KnowledgeTokens, knowledge_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::AgentPrincipal;
use rt::json::to_value;
use std::cell::RefCell;

/// One call the fake linking service took: its method and arguments.
type Calls = Rc<RefCell<Vec<Vec<String>>>>;

fn snapshot() -> KnowledgeLinkingSnapshot {
    KnowledgeLinkingSnapshot {
        linking: KnowledgeLinkingState::Idle,
        tokens: KnowledgeTokens { week: KnowledgeTokenCount { r#in: 1, out: 2 }, total: KnowledgeTokenCount { r#in: 3, out: 4 } },
        ..KnowledgeLinkingSnapshot::default()
    }
}

const COUNTS: KnowledgeStatusCounts = KnowledgeStatusCounts {
    enabled: true,
    installed: true,
    entries: 5,
    concepts: 9,
    edges: 4,
    collections: 2,
    failed_entries: 0,
    embedding_model_ready: None,
    concept_merges: None,
};

struct FakeLinking {
    calls: Calls,
    rebuild_error: Option<Error>,
}
impl FakeLinking {
    fn called(&self, call: &[&str]) {
        self.calls.borrow_mut().push(call.iter().map(|part| (*part).to_owned()).collect());
    }
}
#[async_trait(?Send)]
impl KnowledgeLinkingRouteService for FakeLinking {
    fn snapshot(&self) -> KnowledgeLinkingSnapshot {
        snapshot()
    }
    async fn rebuild(&self) -> Result<KnowledgeRebuildRequested> {
        self.called(&["rebuild"]);
        match &self.rebuild_error {
            Some(error) => Err(error.clone()),
            None => Ok(KnowledgeRebuildRequested { queued: false, running: true }),
        }
    }
    async fn rebuild_estimate(&self) -> Result<KnowledgeRebuildEstimate> {
        Ok(rt::json::from_value(json!({ "entries": 2, "tasks": 7 }))?)
    }
    fn is_active_worker(&self, owner: Option<&SessionOwner>) -> bool {
        matches!(owner, Some(SessionOwner::KnowledgeIndexer(owner)) if owner.run_id == "kr_live")
    }
    async fn worker_next(&self, session_id: &str, _signal: Option<AbortSignal>, task_id: Option<&str>) -> Result<KnowledgeWorkerNextResponse> {
        self.called(&[&["next", session_id], task_id.as_slice()].concat());
        if task_id == Some("not-mine") {
            return Err(KnowledgeError::new(KnowledgeErrorCode::Invalid, "You do not hold task \"not-mine\".").into());
        }
        rt::json::from_value(json!({ "kind": "done", "reason": "run-finished" }))
    }
    async fn worker_submit(&self, session_id: &str, task_id: &str, answer: &str, _signal: Option<AbortSignal>) -> Result<KnowledgeWorkerSubmitResponse> {
        self.called(&["submit", session_id, task_id, answer]);
        Ok(KnowledgeWorkerSubmitResponse::Refused { error: "nope".to_owned() })
    }
}

#[derive(Default)]
struct Setup {
    counts: Option<KnowledgeStatusCounts>,
    owners: Vec<(&'static str, SessionOwner)>,
    rebuild_error: Option<Error>,
}

fn setup(options: Setup) -> (Fastify, Calls) {
    let calls = Calls::default();
    let app = Fastify::default();
    // The daemon stamps `request.principal` server-side; the test reads it off a header.
    app.decorate_request("principal");
    app.on_request(|request, _reply| {
        let principal = match request.header("x-test-agent") {
            Some(thread) => CallerPrincipal::Agent(AgentPrincipal { thread_id: thread.to_owned(), ..AgentPrincipal::default() }),
            None => CallerPrincipal::User,
        };
        request.set("principal", principal);
        async { Ok(()) }
    });
    let (counts, owners) = (options.counts.unwrap_or(COUNTS), options.owners);
    register_knowledge_linking_routes(
        &app,
        KnowledgeLinkingRoutesDeps {
            linking: Rc::new(FakeLinking { calls: calls.clone(), rebuild_error: options.rebuild_error }),
            counts: Rc::new(move |_| Ok(counts)),
            status: None,
            session_owner: Rc::new(move |id| owners.iter().find(|(owned, _)| *owned == id).map(|(_, owner)| owner.clone())),
            worker_routes: true,
            logger: None,
        },
    );
    (app, calls)
}

fn worker() -> SessionOwner {
    SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: "kr_live".to_owned() })
}

fn with_worker() -> (Fastify, Calls) {
    setup(Setup { owners: vec![("worker", worker())], ..Setup::default() })
}

async fn send(app: &Fastify, request: Inject) -> InjectResponse {
    app.inject(request).await.unwrap()
}

/// `POST` as the chat `agent`.
async fn post(app: &Fastify, url: &str, agent: &str, payload: Value) -> InjectResponse {
    send(app, Inject::post(url).header("x-test-agent", agent).json(&payload)).await
}

fn code(response: &InjectResponse) -> String {
    response.json().unwrap()["code"].as_str().unwrap().to_owned()
}

/// status is the linking snapshot plus the injected counts
#[rt::test]
async fn status_is_the_linking_snapshot_plus_the_injected_counts() {
    let (app, _) = setup(Setup::default());
    let res = send(&app, Inject::get(knowledge_routes::STATUS)).await;
    assert_eq!(res.status_code, 200);
    let expected = json!({
        "enabled": true,
        "installed": true,
        "entries": 5,
        "concepts": 9,
        "edges": 4,
        "collections": 2,
        "failedEntries": 0,
        "linking": { "state": "idle" },
        "lastRun": null,
        "recentRuns": [],
        "workers": [],
        "tokens": { "week": { "in": 1, "out": 2 }, "total": { "in": 3, "out": 4 } },
        "lastError": null
    });
    assert_eq!(res.json().unwrap(), expected);
}

/// rebuild is refused while the plugin is off or not installed, else starts and answers the status
#[rt::test]
async fn rebuild_is_refused_while_the_plugin_is_off_or_not_installed() {
    let (off, _) = setup(Setup { counts: Some(KnowledgeStatusCounts { enabled: false, ..COUNTS }), ..Setup::default() });
    let refused = send(&off, Inject::post(knowledge_routes::REBUILD)).await;
    assert_eq!(refused.status_code, 409);
    assert_eq!(code(&refused), "KNOWLEDGE_DISABLED");
    let (missing, _) = setup(Setup { counts: Some(KnowledgeStatusCounts { installed: false, ..COUNTS }), ..Setup::default() });
    assert_eq!(code(&send(&missing, Inject::post(knowledge_routes::REBUILD)).await), "KNOWLEDGE_NOT_INSTALLED");
    let (on, calls) = setup(Setup::default());
    let res = send(&on, Inject::post(knowledge_routes::REBUILD)).await;
    assert_eq!(res.status_code, 200);
    assert_eq!(res.json().unwrap()["entries"], 5);
    assert_eq!(*calls.borrow(), [["rebuild"]]);
    assert_eq!(send(&on, Inject::get(knowledge_routes::REBUILD_ESTIMATE)).await.json().unwrap(), json!({ "entries": 2, "tasks": 7 }));
}

/// a refusal from the linking module keeps its code and message; an unexpected failure is 500 KNOWLEDGE_ERROR
#[rt::test]
async fn a_refusal_from_the_linking_module_keeps_its_code_and_message() {
    let error = KnowledgeError::new(KnowledgeErrorCode::Disabled, "The Knowledge Graph plugin is off.").into();
    let (disabled, _) = setup(Setup { rebuild_error: Some(error), ..Setup::default() });
    let off = send(&disabled, Inject::post(knowledge_routes::REBUILD)).await;
    assert_eq!(off.status_code, 409);
    assert_eq!(off.json().unwrap(), json!({ "code": "KNOWLEDGE_DISABLED", "message": "The Knowledge Graph plugin is off." }));
    let error = Error::new("The knowledge linking service is not started.");
    let (broken, _) = setup(Setup { rebuild_error: Some(error), ..Setup::default() });
    let failed = send(&broken, Inject::post(knowledge_routes::REBUILD)).await;
    assert_eq!(failed.status_code, 500);
    assert_eq!(code(&failed), "KNOWLEDGE_ERROR");
}

/// worker routes refuse any session that is not a worker chat of the run in flight
#[rt::test]
async fn worker_routes_refuse_any_session_that_is_not_a_worker_chat() {
    let workflow = rt::json::from_value(json!({ "kind": "workflow", "workflowId": "w", "runId": "kr_live", "nodeId": "n" })).unwrap();
    let owners = vec![("old", SessionOwner::KnowledgeIndexer(KnowledgeSessionOwner { run_id: "kr_old".to_owned() })), ("wf", workflow)];
    let (app, calls) = setup(Setup { owners, ..Setup::default() });
    for session_id in ["plain", "old", "wf"] {
        let res = post(&app, knowledge_routes::WORKER_NEXT, session_id, json!({})).await;
        assert_eq!(res.status_code, 403, "{session_id}");
        assert_eq!(code(&res), "KNOWLEDGE_NOT_A_WORKER");
    }
    let submit = post(&app, knowledge_routes::WORKER_SUBMIT, "plain", json!({ "taskId": "t", "answer": "{}" })).await;
    assert_eq!(code(&submit), "KNOWLEDGE_NOT_A_WORKER");
    assert!(calls.borrow().is_empty());
}

/// the calling chat is the agent principal's, never a session id the body claims
#[rt::test]
async fn the_calling_chat_is_the_agent_principals() {
    let (app, calls) = with_worker();
    let spoof = post(&app, knowledge_routes::WORKER_NEXT, "intruder", json!({ "sessionId": "worker" })).await;
    assert_eq!(spoof.status_code, 403);
    let own = post(&app, knowledge_routes::WORKER_NEXT, "worker", json!({})).await;
    assert_eq!(own.status_code, 200);
    assert_eq!(own.json().unwrap(), json!({ "kind": "done", "reason": "run-finished" }));
    let body_only = send(&app, Inject::post(knowledge_routes::WORKER_NEXT).json(&json!({ "sessionId": "worker" }))).await;
    assert_eq!(body_only.status_code, 403, "a session id in the body alone never makes a worker");
    assert_eq!(*calls.borrow(), [["next", "worker"]]);
}

/// next with a taskId reads the held task (a later part): the id is checked first, and a task not held is a 400
#[rt::test]
async fn next_with_a_task_id_reads_the_held_task() {
    let (app, calls) = with_worker();
    for task_id in [json!(""), json!("   "), json!(7), json!("x".repeat(201))] {
        let res = post(&app, knowledge_routes::WORKER_NEXT, "worker", json!({ "taskId": task_id })).await;
        assert_eq!(res.status_code, 400, "{task_id}");
        assert_eq!(code(&res), "KNOWLEDGE_INVALID");
    }
    assert!(calls.borrow().is_empty(), "nothing invalid reaches the broker");
    assert_eq!(post(&app, knowledge_routes::WORKER_NEXT, "worker", json!({ "taskId": " t1 " })).await.status_code, 200);
    let not_mine = post(&app, knowledge_routes::WORKER_NEXT, "worker", json!({ "taskId": "not-mine" })).await;
    assert_eq!(not_mine.status_code, 400);
    assert_eq!(not_mine.json().unwrap(), json!({ "code": "KNOWLEDGE_INVALID", "message": "You do not hold task \"not-mine\"." }));
    assert_eq!(*calls.borrow(), [["next", "worker", "t1"], ["next", "worker", "not-mine"]]);
}

/// submit checks its body before the broker sees it
#[rt::test]
async fn submit_checks_its_body_before_the_broker_sees_it() {
    let (app, calls) = with_worker();
    let no_task = post(&app, knowledge_routes::WORKER_SUBMIT, "worker", json!({ "answer": "{}" })).await;
    assert_eq!(no_task.status_code, 400);
    let no_answer = post(&app, knowledge_routes::WORKER_SUBMIT, "worker", json!({ "taskId": "t" })).await;
    assert_eq!(no_answer.status_code, 400);
    let answer = "x".repeat(KNOWLEDGE_WORKER_ANSWER_MAX + 1);
    let huge = post(&app, knowledge_routes::WORKER_SUBMIT, "worker", json!({ "taskId": "t", "answer": answer })).await;
    assert_eq!(huge.status_code, 413);
    assert_eq!(code(&huge), "KNOWLEDGE_TOO_LARGE");
    let ok = post(&app, knowledge_routes::WORKER_SUBMIT, "worker", json!({ "taskId": "t", "answer": "{}" })).await;
    assert_eq!(ok.json().unwrap(), json!({ "accepted": false, "error": "nope" }));
    assert_eq!(*calls.borrow(), [["submit", "worker", "t", "{}"]]);
}

/// carries the snapshot's relink as it is (null when nothing is left), and omits it when linking has none
#[rt::test]
async fn the_status_carries_the_snapshots_relink_as_it_is() {
    let with = |relink| KnowledgeLinkingSnapshot { relink: Some(relink), ..snapshot() };
    let progress = KnowledgeRelinkProgress { pending: 89, done: 37, total: 126 };
    assert_eq!(build_knowledge_status(with(Some(progress)), COUNTS).relink, Some(Some(progress)));
    assert_eq!(to_value(&build_knowledge_status(with(None), COUNTS))["relink"], Value::Null);
    assert_eq!(build_knowledge_status(with(None), COUNTS).relink, Some(None));
    assert!(to_value(&build_knowledge_status(snapshot(), COUNTS)).get("relink").is_none());
    let progress = KnowledgeRelinkProgress { pending: 1, done: 0, total: 1 };
    let both = build_knowledge_status(with(Some(progress)), KnowledgeStatusCounts { concept_merges: Some(3), ..COUNTS });
    assert_eq!((both.concept_merges, both.relink), (Some(3), Some(Some(progress))), "concept merges and re-linking side by side");
}
