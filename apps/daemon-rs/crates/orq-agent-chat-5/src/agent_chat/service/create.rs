//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! The create body and a plain chat's creation (§6.1).
use super::launch::{available, host_home_kind, lay_launch, resolve_home_kind};
use super::lineage::{CreatedChildLink, created_child_lineage};
use super::{AgentChatService, ChatSessionError, CreateAgentChatRequest, CreateBodyFields, as_chat_error};
use crate::agent_chat::owner::parse_session_owner;
use orq_agent_chat_2::agent_chat::host_client::{HostJsonInit, HostUnavailableError};
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionCreateInput;
use orq_agent_host_support_1::agent_host::host_protocol::{CreateHostThreadRequest, HostThreadCreateFields, HostThreadResume, agent_host_routes};
use orq_api_5::api_pkg::{CreateSessionRequest, RegistryKind, SYSTEM_ACCOUNT_ID, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHomeKind, AgentAdapterId, CONVERSATION_ALREADY_OPEN, ThreadLineageRelation};
use rt::json::{self, Value};
use rt::{Result, str16};
use std::rc::Rc;

/// A profile id off a request: `None` when absent, `Some(None)` for `null` (Global, where allowed), or a non-blank id of at most 128 characters.
pub(super) fn requested_profile_id(value: Option<&Value>, allow_null: bool) -> Result<Option<Option<String>>> {
    let id = match value {
        None => return Ok(None),
        Some(Value::Null) if allow_null => return Ok(Some(None)),
        Some(value) => value.as_str().filter(|id| !str16::trim(id).is_empty() && str16::len(id) <= 128),
    };
    match id {
        Some(id) => Ok(Some(Some(str16::trim(id).to_owned()))),
        None => {
            let message =
                if allow_null { "profileId must be an Agent Profile id or null for Global." } else { "profileId must be an Agent Profile id." };
            Err(ChatSessionError::with_code(message, "INVALID_COMMAND").into())
        }
    }
}

/// §6.1: an id the adapter cannot use is refused at creation, never degraded. A conversation id may only ever be a real history-file name: the shape
/// `resume_launch_args` enforces for a terminal launch, whose leading character excludes `-` so an id can never arrive at a provider as a flag.
fn is_usable_conversation_id(value: Option<&Value>) -> bool {
    let id = str16::trim(value.and_then(Value::as_str).unwrap_or_default());
    !id.is_empty() && rt::re!(r"^[\w.][\w.\-/]*$").test(id) && !id.split('/').any(|part| part == "..")
}

impl CreateAgentChatRequest {
    /// A create body as the route received it. TS casts it (`body as CreateAgentChatRequest`), so an odd field is read as `create_session` reads
    /// it there: ignored, or the same refusal at the same point (`profileId` `INVALID_COMMAND`, `resume.conversationId` `RESUME_UNAVAILABLE`,
    /// `lineage` `INVALID_LINEAGE`, `owner` `INVALID_OWNER`), kept for it in [`Self::body`].
    pub fn from_body(body: &Value) -> Self {
        let chat = body.get("chat");
        // `...(req.chat ?? {})`: a key the nested block carries wins, whatever it holds.
        let field = |key: &str| chat.and_then(|chat| chat.get(key)).or_else(|| body.get(key)).cloned();
        // `req.key ?? chat.key`.
        let shared = |key: &str| body.get(key).filter(|value| !value.is_null()).or_else(|| chat.and_then(|chat| chat.get(key))).cloned();
        let text = |value: Option<Value>| value.and_then(|value| value.as_str().map(str::to_owned));
        let own = |key: &str| text(body.get(key).cloned());
        fn typed<T: serde::de::DeserializeOwned>(value: Option<&Value>) -> Option<T> {
            json::from_ref(value?).ok()
        }
        let fields = CreateBodyFields {
            owner: body.get("owner").cloned(),
            profile_id: shared("profileId"),
            unattended: field("unattended"),
            model_selection: field("modelSelection"),
            runtime_mode: field("runtimeMode"),
            resume: field("resume"),
            lineage: field("lineage"),
        };
        Self {
            session: CreateSessionRequest {
                kind: typed(body.get("kind")).unwrap_or(RegistryKind::AgentChat),
                ref_id: body.get("refId").map_or_else(|| "undefined".to_owned(), json::string),
                project_path: own("projectPath"),
                cwd: own("cwd"),
                title: own("title"),
                account_id: text(shared("accountId")),
                profile_id: text(fields.profile_id.clone()),
                owner: typed(fields.owner.as_ref()),
                ..CreateSessionRequest::default()
            },
            unattended: typed(fields.unattended.as_ref()),
            model_selection: typed(fields.model_selection.as_ref()),
            runtime_mode: typed(fields.runtime_mode.as_ref()),
            resume: typed(fields.resume.as_ref()),
            lineage: typed(fields.lineage.as_ref()),
            body: Some(fields),
        }
    }

    /// What [`AgentChatService::create_session`] validates, from either spelling, nested first.
    fn fields(&self) -> CreateBodyFields {
        if let Some(fields) = &self.body {
            return fields.clone();
        }
        fn pick<T: serde::Serialize>(nested: Option<&T>, own: Option<&T>) -> Option<Value> {
            nested.or(own).map(json::to_value)
        }
        let chat = self.session.chat.as_ref();
        CreateBodyFields {
            owner: self.session.owner.as_ref().map(json::to_value),
            profile_id: pick(self.session.profile_id.as_ref(), chat.and_then(|chat| chat.profile_id.as_ref())),
            unattended: pick(chat.and_then(|chat| chat.unattended.as_ref()), self.unattended.as_ref()),
            model_selection: pick(chat.and_then(|chat| chat.model_selection.as_ref()), self.model_selection.as_ref()),
            runtime_mode: pick(chat.and_then(|chat| chat.runtime_mode.as_ref()), self.runtime_mode.as_ref()),
            resume: pick(chat.and_then(|chat| chat.resume.as_ref()), self.resume.as_ref()),
            lineage: pick(chat.and_then(|chat| chat.lineage.as_ref()), self.lineage.as_ref()),
        }
    }
}

impl AgentChatService {
    /// [`Self::create_session`], run to its end.
    pub(super) async fn create(self: &Rc<Self>, req: CreateAgentChatRequest, order: i64) -> Result<SessionSummary> {
        let fields = req.fields();
        let mut req = req.session;
        let Some(entry) = available((self.opts.registry_entry)(&req.ref_id)) else {
            return Err(ChatSessionError::new(format!("Registry entry \"{}\" is not available.", req.ref_id)).into());
        };
        // §5.3: an agent row without `chat` cannot open a chat tab.
        let Some(adapter) = super::adapter_of(&entry) else {
            return Err(ChatSessionError::new(format!("\"{}\" has no chat adapter.", entry.name)).into());
        };
        // workflows §5.10: the route already refused a bad owner; this keeps a direct caller honest.
        let owner = parse_session_owner(fields.owner.as_ref()).map_err(|refusal| ChatSessionError::with_code(refusal.message, refusal.code))?;
        // Spec 2026-10-14 §6, unified MCP design 2026-10-15 §4.1: a `delegate` (a task) or an `opened` chat names its parent, a chat tab of any
        // project. A fork carries the parent's conversation and is created by `fork_session`, never here.
        let mut lineage = None;
        if let Some(asked) = &fields.lineage {
            let parent = json::get_str(asked, &["parentThreadId"]).and_then(|id| self.chat.get(id));
            let relation = match json::get_str(asked, &["relation"]) {
                Some("delegate") => Some(ThreadLineageRelation::Delegate),
                Some("opened") => Some(ThreadLineageRelation::Opened),
                _ => None,
            };
            let (Some(relation), Some(parent)) = (relation, parent) else {
                return Err(ChatSessionError::with_code(
                    "lineage must name a chat session as parent, with relation \"delegate\" or \"opened\".",
                    "INVALID_LINEAGE",
                )
                .into());
            };
            // Compared as the daemon resolves a project everywhere else (realpath inside the workspaces sandbox, else a plain resolve), so `/w/p/`
            // and `/w/./p` are one project. A child of the parent's project groups with its tabs under the parent's own spelling of the path.
            if self.same_project(&parent.project_path, req.project_path.as_deref().unwrap_or_default()).await {
                req.project_path = Some(parent.project_path.clone());
            }
            // PRINCIPAL-GATED (`principal.rs`): the route removed `agentCreated` unless the request's principal is the parent's own agent, so a
            // `true` here is one.
            let agent_created = json::get_bool(asked, &["agentCreated"]) == Some(true);
            let link = CreatedChildLink { relation, agent_created };
            lineage = Some(created_child_lineage(&parent, link, &|id| self.chat.get(id), &rt::date::now_iso()));
        }
        let resume = fields.resume.as_ref().filter(|resume| json::truthy(resume));
        if resume.is_some_and(|resume| !is_usable_conversation_id(resume.get("conversationId"))) {
            return Err(ChatSessionError::with_code("That conversation cannot be resumed with this agent.", "RESUME_UNAVAILABLE").into());
        }
        if !self.supervisor.is_healthy() {
            return Err(self.host_unavailable());
        }

        // Agent Profiles (spec 2026-10-18 §5.5): carried at the top level like `accountId`; `chat.profileId` is the host-side spelling. Omitted =
        // Global.
        let profile_id = requested_profile_id(fields.profile_id.as_ref(), false)?.flatten();
        let unattended = fields.unattended == Some(Value::Bool(true));
        // The account rides the top level, shared with the terminal path; `chat.accountId` is the host-side spelling and is only a fallback.
        let requested_account = req.account_id.clone().or_else(|| req.chat.as_ref()?.account_id.clone());
        let managed = requested_account.as_ref().is_some_and(|account| !account.is_empty() && account != SYSTEM_ACCOUNT_ID);
        if adapter == AgentAdapterId::Antigravity && (profile_id.is_some() || managed) {
            return Err(ChatSessionError::with_code("Antigravity requires a Global chat and the CLI login on this host.", "INVALID_COMMAND").into());
        }

        let launch = self.resolve_launch(&entry, requested_account).await?;
        let account_id = launch.as_ref().and_then(|launch| launch.account_id.clone()).unwrap_or_default();
        let project_path = req.project_path.unwrap_or_default();
        let cwd = req.cwd.filter(|cwd| !cwd.is_empty()).or_else(|| Some(project_path.clone()).filter(|path| !path.is_empty()));
        let cwd = cwd.unwrap_or_else(rt::os::homedir);
        // EXACTLY the env a terminal launch composes today, with the profile's contribution on top. A create naming a profile that is gone or not
        // ready FAILS (interactive or not): nothing has run Global yet to fall back from, and the user (or the caller) is told why.
        let mut launch_fields = Self::account_launch_fields(&entry, adapter, launch.as_ref());
        let mut profile = None;
        if let Some(profile_id) = profile_id {
            let resolved = self.profile_launch(profile_id, adapter, &account_id, &project_path, launch_fields).await?;
            launch_fields = resolved.fields;
            profile = Some(resolved.profile);
        }
        // boxes: a box project's chat runs its CLI in the box (refused here when it cannot).
        let box_field = self.box_launch_for(&project_path, adapter, &account_id)?;
        let id = rt::crypto::random_uuid();

        // Prepare Claude trust before the thread exists so its first turn sees the project settings.
        self.prepare_home(adapter, &launch_fields, &project_path).await;

        self.creates_in_flight.borrow_mut().insert(id.clone());
        let summary = self.chat.create(ChatSessionCreateInput {
            id: id.clone(),
            ref_id: entry.id.clone(),
            title: req.title.filter(|title| !title.is_empty()).unwrap_or(entry.name),
            project_path,
            cwd: cwd.clone(),
            order,
            account_id: account_id.clone(),
            home: resolve_home_kind(&account_id),
            created_at: None,
            owner,
            lineage: lineage.clone(),
            fork_fingerprint: None,
            fork_unconfirmed: false,
            // Announced before the host has the thread: a view that opens its stream now must show it as starting, not as gone
            // (`SessionSummary.chat_pending`).
            pending: true,
            profile_id: profile.as_ref().map(|profile| profile.profile_id.clone()),
            unattended,
        })?;

        let mut body = CreateHostThreadRequest {
            fields: HostThreadCreateFields {
                thread_id: id.clone(),
                project_path: summary.project_path.clone(),
                cwd,
                title: summary.title.clone(),
                ref_id: entry.id,
                home: Some(host_home_kind(&account_id)),
                account_id,
                // Passed through as the client sent it. An empty `modelSelection.model` means "the provider's own default" (the launcher had no
                // catalog to pick from) and is never a refusal here.
                model_selection: fields.model_selection.clone(),
                runtime_mode: fields.runtime_mode.clone(),
                resume: resume.map(|resume| HostThreadResume {
                    home: json::get_str(resume, &["home"]).and_then(AccountHomeKind::from_name).unwrap_or(AccountHomeKind::System),
                    conversation_id: json::get_str(resume, &["conversationId"]).unwrap_or_default().to_owned(),
                }),
                lineage,
                ..HostThreadCreateFields::default()
            },
            profile_id: profile.as_ref().map(|profile| Some(profile.profile_id.clone())),
            profile: profile.map(Some),
        };
        lay_launch(&mut body.fields, launch_fields, box_field);
        let created = self.post_create(&body).await;
        if created.is_err() {
            self.chat.close(&id);
        }
        self.creates_in_flight.borrow_mut().shift_remove(&id);
        match created {
            // The host has the thread: said, so a view waiting on it connects again.
            Ok(()) => Ok(self.chat.confirm_created(&id).unwrap_or(summary)),
            Err(error) if error.is::<HostUnavailableError>() => Err(self.host_unavailable()),
            Err(error) => Err(as_chat_error(error)),
        }
    }

    async fn post_create(&self, body: &CreateHostThreadRequest) -> Result<()> {
        let response = self.client.json("POST", agent_host_routes::CREATE_THREAD, Some(json::to_value(body)), HostJsonInit::default()).await?;
        if response.status < 400 {
            return Ok(());
        }
        let value = response.value.unwrap_or_default();
        let message = json::get_str(&value, &["error", "message"]);
        // The conversation is already open in another tab (the host names it). Its own code, so the client can switch to that tab instead of
        // reporting a failure: a second click on a slow resume is exactly this.
        if let Some(owner) = json::get_str(&value, &["error", "detail", "ownerThreadId"]).filter(|id| !id.is_empty()) {
            let message = message.unwrap_or("That conversation is already open in another tab.");
            return Err(ChatSessionError::with_code(message, CONVERSATION_ALREADY_OPEN).owned_by(owner).into());
        }
        let unavailable = json::get_str(&value, &["error", "code"]) == Some("RESUME_UNAVAILABLE");
        let code = if unavailable { "RESUME_UNAVAILABLE" } else { "SESSION_UNAVAILABLE" };
        Err(ChatSessionError::with_code(message.unwrap_or("The agent host refused the thread."), code).into())
    }

    /// Two project paths name one project once resolved (realpath in the sandbox, else `resolve`).
    async fn same_project(&self, a: &str, b: &str) -> bool {
        if a.is_empty() || b.is_empty() {
            return a == b;
        }
        let canonical = |path: &str| {
            let (trusted, path) = ((self.opts.resolve_trusted_project_dir)(path.to_owned()), path.to_owned());
            async move { trusted.await.ok().flatten().unwrap_or_else(|| rt::path::resolve(&[&path])) }
        };
        let paths = rt::promise::all_settled([canonical(a), canonical(b)]).await;
        paths[0] == paths[1]
    }
}
