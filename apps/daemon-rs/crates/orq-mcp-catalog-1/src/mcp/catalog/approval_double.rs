//! Port of apps/daemon/src/mcp/catalog/approval-double.ts
//!
//! A test double of the [`ApprovalPort`]: records every card and grant query, answers cards with a scripted outcome, and honours
//! grants by the config package's real `find_grant` rules over an in-memory `agent-tools.json`. For the executor's tests and
//! every tool family's.
use super::contract::{ApprovalOutcome, ApprovalPort, ApprovalRequest, Grant, GrantQuery, ThreadCaller, WorkflowInGrant};
use async_trait::async_trait;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_config_3::config_pkg::agent_tools::{AgentToolsFile, create_default_agent_tools_file, find_grant};
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;

/// The chat `me` of the tool tests: Claude on the host in full access, in no project, its call neither planned, workflow-owned nor caused by an exchange.
pub fn test_caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: "Me".into(),
        project_path: String::new(),
        workspace: String::new(),
        cwd: "/".into(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "call-1".into(),
        runtime_mode: RuntimeMode::FullAccess,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

/// [`CardAnswer::Answer`]'s function.
pub type CardAnswerFn = Rc<dyn Fn(ApprovalRequest, AbortSignal) -> LocalBoxFuture<'static, Result<ApprovalOutcome>>>;

/// How the double answers a card. An outcome with an empty `approval_id` gets the card's own.
#[derive(Clone)]
pub enum CardAnswer {
    Outcome(ApprovalOutcome),
    Answer(CardAnswerFn),
}

impl CardAnswer {
    /// `(card) => outcome`.
    pub fn with(answer: impl Fn(&ApprovalRequest) -> ApprovalOutcome + 'static) -> Self {
        Self::Answer(Rc::new(move |card, _signal| {
            let outcome = answer(&card);
            Box::pin(async move { Ok(outcome) })
        }))
    }

    /// `async (card, signal) => outcome`.
    pub fn with_async<F: Future<Output = Result<ApprovalOutcome>> + 'static>(answer: impl Fn(ApprovalRequest, AbortSignal) -> F + 'static) -> Self {
        Self::Answer(Rc::new(move |card, signal| Box::pin(answer(card, signal))))
    }
}

impl From<ApprovalOutcome> for CardAnswer {
    fn from(outcome: ApprovalOutcome) -> Self {
        Self::Outcome(outcome)
    }
}

/// The double. Its records are public, as in TS: borrow them between calls, never across an await.
pub struct FakeApprovalPort {
    /// Every card opened, in order.
    pub cards: RefCell<Vec<ApprovalRequest>>,
    /// Every grant query, in order.
    pub grant_queries: RefCell<Vec<GrantQuery>>,
    /// Every `record_workflow_in_grant` call.
    pub recorded: RefCell<Vec<WorkflowInGrant>>,
    /// The grants `find_grant` honours (config's rules).
    pub file: RefCell<AgentToolsFile>,
    answer: RefCell<CardAnswer>,
    next_id: Cell<i64>,
}

impl FakeApprovalPort {
    /// A port that approves every card (TS's `new FakeApprovalPort()`).
    pub fn new() -> Rc<Self> {
        Self::answering(ApprovalOutcome::approved(""))
    }

    /// A port that answers every card with `answer` (TS's `new FakeApprovalPort(answer)`).
    pub fn answering(answer: impl Into<CardAnswer>) -> Rc<Self> {
        Rc::new(Self {
            cards: RefCell::default(),
            grant_queries: RefCell::default(),
            recorded: RefCell::default(),
            file: RefCell::new(create_default_agent_tools_file()),
            answer: RefCell::new(answer.into()),
            next_id: Cell::new(0),
        })
    }

    /// Answer every later card with `answer`.
    pub fn answer_with(self: &Rc<Self>, answer: impl Into<CardAnswer>) -> Rc<Self> {
        let answer = answer.into();
        *self.answer.borrow_mut() = answer;
        self.clone()
    }

    /// Add a grant record (config shape) the port will honour where the rules allow. An empty `id` or `created_at` (TS: left
    /// out) gets `g_<n>` and `2026-10-15T00:00:00.000Z`.
    pub fn grant(self: &Rc<Self>, mut grant: Grant) -> Rc<Self> {
        let mut file = self.file.borrow_mut();
        if grant.id.is_empty() {
            grant.id = format!("g_{}", file.grants.len() + 1);
        }
        if grant.created_at.is_empty() {
            grant.created_at = "2026-10-15T00:00:00.000Z".to_owned();
        }
        file.grants.push(grant);
        drop(file);
        self.clone()
    }
}

#[async_trait(?Send)]
impl ApprovalPort for FakeApprovalPort {
    async fn find_grant(&self, query: &GrantQuery) -> Result<Option<Grant>> {
        self.grant_queries.borrow_mut().push(query.clone());
        Ok(find_grant(&self.file.borrow(), query).cloned())
    }

    async fn request(&self, card: ApprovalRequest, signal: AbortSignal) -> Result<ApprovalOutcome> {
        self.cards.borrow_mut().push(card.clone());
        self.next_id.set(self.next_id.get() + 1);
        let approval_id = format!("a_{}", self.next_id.get());
        if signal.aborted() {
            return Ok(ApprovalOutcome::Cancelled { approval_id, reason: None });
        }
        let answer = self.answer.borrow().clone();
        let outcome = match answer {
            CardAnswer::Answer(answer) => answer(card, signal).await?,
            CardAnswer::Outcome(outcome) => outcome,
        };
        Ok(if outcome.approval_id().is_empty() { outcome.with_approval_id(approval_id) } else { outcome })
    }

    async fn record_workflow_in_grant(&self, input: WorkflowInGrant) -> Result<()> {
        self.recorded.borrow_mut().push(input);
        Ok(())
    }
}

#[cfg(test)]
#[path = "approval_double_test.rs"]
mod approval_double_test;
