//! The daemon's services as the narrow ports other modules ask for.
use async_trait::async_trait;
use orq_agent_chat_1::agent_chat::delegates::DelegateStopCascade;
use orq_agent_chat_2::agent_chat::secret_requests::SecretRequestRegistry;
use orq_agent_chat_2::agent_chat::supervisor::contract::{NewServiceSessionOptions, SupervisorTmux};
use orq_agent_chat_2::agent_chat::tool_approvals::PendingToolApprovalTitle;
use orq_agent_chat_3::agent_chat::session_router::{ChatAwareSessionManager, ChatSessionLifecycle};
use orq_agent_chat_4::agent_chat::summary::{SummarySecretRequest, SummarySecretRequests};
use orq_agent_chat_5::agent_chat::service::AgentChatService;
use orq_agent_profile_infra_1::agent_profile::adapters::types::ProfileLogger;
use orq_api_5::api_pkg::{AgentAccountsResponse, CreateSessionRequest, SessionSummary, UsageResponse};
use orq_auth_1::agent_tools::approval_port::AgentToolsRuntime;
use orq_knowledge_linking_1::knowledge::linking::inbox::KnowledgeLinkingLogger;
use orq_root_4::agent_accounts::AgentAccountsService;
use orq_root_5::tmux::{self, Tmux};
use orq_root_6::sessions::RenameSessionOptions;
use orq_workflows_1::workflows::contracts::{AccountsReader, UsageReader};
use rt::json::Value;
use rt::{Error, Result, console};
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

/// The sessions' tmux server, as the agent host's supervisor uses it.
pub(super) struct ServiceTmux(pub Rc<Tmux>);

#[async_trait(?Send)]
impl SupervisorTmux for ServiceTmux {
    async fn has_service_session(&self, name: &str) -> Result<bool> {
        self.0.has_service_session(name).await
    }
    async fn list_service_sessions(&self, prefix: &str) -> Result<Option<Vec<String>>> {
        self.0.list_service_sessions(prefix).await.map(Some)
    }
    async fn kill_service_session(&self, name: &str) -> Result<()> {
        self.0.kill_service_session(name).await;
        Ok(())
    }
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        let NewServiceSessionOptions { name, cwd, env, bin, args } = opts;
        self.0.new_service_session(tmux::NewServiceSessionOptions { name, cwd, env, bin, args, window_name: None }).await
    }
}

/// What the session list does when a chat tab is created, closed or renamed through it.
pub(super) struct ChatTabs {
    pub agent_chat: Rc<AgentChatService>,
    pub delegate_stops: Rc<DelegateStopCascade>,
    /// The session list these hooks belong to.
    pub sessions: Rc<OnceCell<Rc<ChatAwareSessionManager>>>,
}

#[async_trait(?Send)]
impl ChatSessionLifecycle for ChatTabs {
    async fn create(&self, req: CreateSessionRequest) -> Result<SessionSummary> {
        let sessions = self.sessions.get().ok_or_else(|| Error::new("the session list does not exist yet"))?;
        let order = sessions.next_order(req.project_path.as_deref().unwrap_or(""));
        self.agent_chat.create_session(req.into(), order).await
    }
    fn on_close(&self, id: &str) {
        self.delegate_stops.closing(id);
        self.agent_chat.delete_thread(id);
    }
    fn on_rename(&self, id: &str, title: &str, opts: RenameSessionOptions) {
        self.agent_chat.rename_thread(id, title, opts.seed);
    }
}

/// The usage service's latest reading, read synchronously by account selection.
#[derive(Default)]
pub(super) struct LatestUsage(pub RefCell<UsageResponse>);

impl UsageReader for LatestUsage {
    fn snapshot(&self) -> UsageResponse {
        self.0.borrow().clone()
    }
}

/// The managed agent accounts, listed.
pub(super) struct AccountList(pub Rc<AgentAccountsService>);

impl AccountsReader for AccountList {
    fn list(&self) -> AgentAccountsResponse {
        self.0.list()
    }
}

/// What a chat waits on its user for: the pending secret cards and the pending approval cards.
pub(super) struct PendingCards {
    pub secrets: Rc<SecretRequestRegistry>,
    pub tools: Rc<AgentToolsRuntime>,
}

impl SummarySecretRequests for PendingCards {
    fn list(&self, thread_id: &str) -> Vec<SummarySecretRequest> {
        SummarySecretRequests::list(&*self.secrets, thread_id)
    }
    fn approvals(&self, thread_id: &str) -> Vec<PendingToolApprovalTitle> {
        self.tools.approvals.pending_titles(thread_id)
    }
}

/// `console`, as the agent profile and knowledge linking modules log.
pub(super) struct ConsoleLog;

impl ProfileLogger for ConsoleLog {
    fn info(&self, message: &str) {
        console::info(message);
    }
    fn warn(&self, message: &str) {
        console::warn(message);
    }
}

impl KnowledgeLinkingLogger for ConsoleLog {
    fn info(&self, message: &str, meta: Value) {
        console::info(&with_meta(message, &meta));
    }
    fn warn(&self, message: &str, meta: Value) {
        console::warn(&with_meta(message, &meta));
    }
}

/// The line `console` prints for `(message, meta)`; null is no meta.
fn with_meta(message: &str, meta: &Value) -> String {
    if meta.is_null() { message.to_owned() } else { format!("{message} {}", console::inspect(meta)) }
}
