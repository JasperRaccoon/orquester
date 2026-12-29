//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 201-216, 1667-1998): opening the thread. The name our MCP server takes, the
//! box's login and its MCP servers, a profile's skills, then `thread/resume` or `thread/start`. Called by `start` only.
use super::super::modes::runtime_mode_to_thread_config;
use super::super::profile::{CodexProfileLaunch, codex_profile_skill_disables, codex_profile_skills_config};
use super::state::{object, parse_resume_cursor};
use super::{CodexBoxLaunch, CodexSession};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::SkillsListResponse;
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{
    CodexBridgedMcpServer, CodexSessionToolsLaunch, codex_box_mcp_overrides, codex_deny_config, codex_session_tools_config,
    codex_session_tools_server_name,
};
use orq_adapter_opencode_1::agent_host::adapters::codex::probe::skills_from_list;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::{McpBridgeHttpTransport, McpBridgeTarget};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpBridgedServer, McpServerSpec, McpServerTransport, toml_mcp_spec};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeErrorClass, RuntimeErrorPayload, RuntimeEventBody};
use rt::{Error, Result, fs, json, path::join, str16};
use serde_json::{Map, Value, json};
use std::rc::Rc;
use toml_patch::TomlValue;

/// A brokered token in Codex's `chatgptAuthTokens` shape.
pub(super) struct BoxTokens {
    pub access_token: String,
    pub chatgpt_account_id: String,
    pub chatgpt_plan_type: Option<String>,
}

/// `config/read`'s `mcp_servers`, by name.
fn mcp_servers_of(read: &Value) -> Option<&Map<String, Value>> {
    json::get_object(read, &["config", "mcp_servers"])
}

impl CodexSession {
    /// The name our server takes in this thread (`session_tools.rs`): `orquester`, unless the thread's effective config (the account home and
    /// every trusted project layer down to the cwd, as `config/read` with the cwd answers) already has one, a user's own, which an override of
    /// the same name would be merged into. Without a grant nothing of ours is registered: "" (no row is ours). A read that fails keeps
    /// `orquester` (logged).
    pub(super) async fn resolve_session_tools_server_name(&self) {
        let options = &self.options;
        let deny = options.session_tools.as_ref().and_then(|tools| tools.launch.deny.as_ref()).unwrap_or(&options.denied_mcp_servers);
        if options.session_tools.is_some() || !deny.is_empty() {
            let mut configured = IndexSet::new();
            match self.request("config/read", json!({ "cwd": options.cwd }), AGENT_HOST_DEADLINES.session_open_ms).await {
                Ok(read) => {
                    configured.extend(mcp_servers_of(&read).into_iter().flat_map(Map::keys).cloned());
                    self.effective_mcp_servers.replace(Some(configured.clone()));
                }
                Err(error) => self.log_warn("codex: could not read the thread's MCP servers; Orquester's keeps the name `orquester`", &error),
            }
            if options.session_tools.is_some() {
                let name = codex_session_tools_server_name(&configured);
                self.session_tools_server_name.replace(Some(name.clone()));
                self.normaliser.set_session_tools_server_name(Some(name));
            }
        }
        if options.session_tools.is_none() {
            // No grant: nothing of ours is registered, so no live row is ours: a user's `orquester` (or `orquester_session`) server is never taken
            // for Orquester's.
            self.session_tools_server_name.replace(Some(String::new()));
            self.normaliser.set_session_tools_server_name(Some(String::new()));
        }
    }

    /// `logger.warn(message, { threadId, error })`.
    pub(super) fn log_warn(&self, message: &str, error: &Error) {
        self.options.context.logger.warn(message, Some(json!({ "threadId": self.thread_id, "error": error.message() }).into()));
    }

    /// boxes: `account/login/start` with `chatgptAuthTokens`: the broker's access token and the account's
    /// `chatgptAccountId` (`AgentTokenGrant::extra`). Codex keeps them in memory and asks `account/chatgptAuthTokens/refresh` when they stop
    /// working. A failure fails the start: an app-server without a login cannot run a turn.
    pub(super) async fn login_box(&self, box_: &CodexBoxLaunch) -> Result<()> {
        let login = self.box_tokens(box_, None, None).await?;
        let params = json!({
            "type": "chatgptAuthTokens",
            "accessToken": login.access_token,
            "chatgptAccountId": login.chatgpt_account_id,
            "chatgptPlanType": login.chatgpt_plan_type,
        });
        self.request("account/login/start", params, AGENT_HOST_DEADLINES.handshake_ms).await?;
        Ok(())
    }

    /// A brokered token, remembered as the one the app-server now holds. `rejected`: the token the app-server was refused with (a refresh
    /// request).
    pub(super) async fn box_tokens(&self, box_: &CodexBoxLaunch, previous_account_id: Option<&str>, rejected: Option<&str>) -> Result<BoxTokens> {
        let grant = box_.launch.token(rejected).await?;
        let extra = |key: &str| grant.extra.as_ref().and_then(|extra| extra.get(key)).cloned();
        let chatgpt_account_id = extra("chatgptAccountId").or_else(|| previous_account_id.map(str::to_owned)).unwrap_or_default();
        if chatgpt_account_id.is_empty() {
            return Err(Error::new("Orquester's login for this Codex account names no ChatGPT workspace, so it cannot be used in a box."));
        }
        self.box_access_token.replace(Some(grant.access_token.clone()));
        Ok(BoxTokens { chatgpt_plan_type: extra("chatgptPlanType"), access_token: grant.access_token, chatgpt_account_id })
    }

    /// boxes: the thread's effective MCP servers (`config/read` with its cwd) planned for the box: every one that must
    /// run, or be reached, on the host is bridged. A read that fails leaves them as the box's config has them (logged), never the start failed.
    pub(super) async fn resolve_box_mcp_servers(&self, box_: &CodexBoxLaunch) -> Result<()> {
        let read = match self.request("config/read", json!({ "cwd": self.options.cwd }), AGENT_HOST_DEADLINES.session_open_ms).await {
            Ok(read) => read,
            Err(error) => {
                self.log_warn("codex: could not read the thread's MCP servers; they run in the box as configured there", &error);
                return Ok(());
            }
        };
        let ours = self.session_tools_server_name.borrow().clone();
        // The NAMES are the box's effective set; each DEFINITION is the host's `config.toml` table when it has one (the box's copy is the sync's,
        // every secret blanked), else the box's own (a project's `.codex/config.toml`, which lives in the box).
        let host_servers = self.read_host_mcp_servers(box_).await;
        // Variables are read where the server runs: the host's own definitions on the host, "Run in box" ones in the box. A box file never names a
        // variable the box env leaves out (the host's credentials).
        let mut in_box_specs: IndexMap<String, McpServerSpec> = IndexMap::new();
        let specs: Vec<_> = mcp_servers_of(&read)
            .into_iter()
            .flatten()
            .filter(|(name, entry)| ours.as_ref() != Some(name) && entry.get("enabled") != Some(&Value::Bool(false)))
            .filter_map(|(name, entry)| {
                let hosted = host_servers.get(name).filter(|definition| !definition.is_null());
                let in_box = toml_mcp_spec(name, hosted.unwrap_or(entry), &self.options.env)?;
                in_box_specs.insert(name.clone(), in_box.clone());
                hosted.and_then(|definition| toml_mcp_spec(name, definition, &box_.host_env)).or(Some(in_box))
            })
            .collect();
        let plan = box_.launch.bridge_mcp_servers(&specs).await?;
        let bridged: Vec<CodexBridgedMcpServer> = plan.bridged.into_iter().map(bridged_server).collect();
        let in_box: Vec<McpServerSpec> =
            plan.in_box.into_iter().map(|server| in_box_specs.get(&server.name).cloned().unwrap_or(server)).collect();
        self.box_mcp_overrides.replace(Some(codex_box_mcp_overrides(&bridged, &in_box)));
        Ok(())
    }

    /// The `mcp_servers` tables of the host's `config.toml` behind the box's CODEX_HOME. A missing file is an empty set; one that does not read or
    /// parse is logged and an empty set too (the box's definitions are used, as before).
    async fn read_host_mcp_servers(&self, box_: &CodexBoxLaunch) -> Map<String, Value> {
        let Some(host_codex_home) = &box_.host_codex_home else { return Map::new() };
        let text = match fs::read_file_to_string(&join(&[host_codex_home, "config.toml"])).await {
            Ok(text) => text,
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.log_warn("codex: could not read this account's config.toml for the box's MCP servers", &error);
                }
                return Map::new();
            }
        };
        match toml_patch::parse(text) {
            Ok(config) => {
                let servers = config.get("mcp_servers").and_then(TomlValue::as_table).into_iter().flatten();
                servers.map(|(name, definition)| (name.clone(), plain_definition(definition))).collect()
            }
            Err(error) => {
                self.log_warn("codex: this account's config.toml does not parse; the box's MCP server definitions are used", &Error::new(toml_patch::error_text(&error)));
                Map::new()
            }
        }
    }

    /// The session's own server, under the name it has in this thread.
    pub(super) fn session_tools_launch(&self) -> Option<CodexSessionToolsLaunch> {
        let mut launch = self.options.session_tools.as_ref()?.launch.clone();
        if let Some(name) = self.session_tools_server_name.borrow().as_ref().filter(|name| !name.is_empty()) {
            launch.server_name = Some(name.clone());
        }
        if let Some(configured) = &*self.effective_mcp_servers.borrow() {
            launch.configured = Some(configured.clone());
        }
        Some(launch)
    }

    /// A profile thread: which skills of this cwd are not the profile's (`profile.rs`), from a fresh `skills/list`. Run at every session start, so
    /// `thread/resume` re-sends them too (thread config is not persisted). A list that fails fails the start: the thread would load global skills.
    pub(super) async fn resolve_profile_skills(&self, profile: &CodexProfileLaunch) -> Result<()> {
        let listed = self.request("skills/list", json!({ "cwds": [self.options.cwd] }), AGENT_HOST_DEADLINES.session_open_ms).await;
        let mut listed: SkillsListResponse = listed.and_then(profile_skill_list).map_err(|error| {
            let detail = error.message().to_owned();
            Error::new(format!(
                "This chat's Agent Profile could not be applied: Codex did not list its skills ({detail}), so the agent was not started."
            ))
        })?;
        let disabled = codex_profile_skill_disables(&listed.data, profile);
        self.profile_skills_config.replace(codex_profile_skills_config(&disabled));
        // What this thread loads, for its composer (`catalog()`): the listing minus the switched-off ones, filtered BEFORE the by-name dedupe so a
        // Global skill never shadows the profile's.
        let off: IndexSet<String> = disabled.into_iter().collect();
        for entry in &mut listed.data {
            entry.skills.retain(|skill| !off.contains(&skill.path));
        }
        self.profile_skills.replace(Some(skills_from_list(&listed, Some(&self.options.cwd))));
        Ok(())
    }

    /// `config` for `thread/start`/`thread/resume`: the `orquester` server (or the denials), a profile thread's skill switch-offs and the model's
    /// context limit, or nothing.
    pub(super) fn session_tools_thread_config(&self) -> Option<Value> {
        let overrides = self.box_mcp_overrides.borrow();
        // Every denied name is addressed, whatever its characters, and harmlessly where this thread's config does not have it
        // (`session_tools.rs`).
        let mut config = match self.session_tools_launch() {
            Some(launch) => codex_session_tools_config(&launch, overrides.as_ref()),
            None => codex_deny_config(&self.options.denied_mcp_servers, "", self.effective_mcp_servers.borrow().as_ref(), overrides.as_ref()),
        };
        // Its own top-level key (`skills`), never one of the `mcp_servers` ones above.
        config.extend(self.profile_skills_config.borrow().clone());
        if let Some(limits) = self.options.auto_compact {
            config.insert("model_context_window".to_owned(), limits.model_context_window.into());
            config.insert("model_auto_compact_token_limit".to_owned(), limits.model_auto_compact_token_limit.into());
        }
        (!config.is_empty()).then(|| json::to_value(&config))
    }

    /// The fields every opened thread is given, `first` ones ahead of them.
    pub(super) fn thread_params<'a>(&self, first: impl IntoIterator<Item = (&'a str, Value)>) -> Map<String, Value> {
        let config = runtime_mode_to_thread_config(self.options.runtime_mode);
        let mut params: Map<String, Value> = first.into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
        json::spread(
            &mut params,
            &object([
                ("cwd", Some(self.options.cwd.clone().into())),
                ("config", self.session_tools_thread_config()),
                ("approvalPolicy", Some(json::to_value(&config.approval_policy))),
                ("approvalsReviewer", Some(json::to_value(&config.approvals_reviewer))),
                ("sandbox", Some(json::to_value(&config.sandbox))),
                ("model", Some(self.model_selection.borrow().model.clone().into())),
            ]),
        );
        params
    }

    pub(super) async fn open_thread(self: &Rc<Self>) -> Result<()> {
        // The one peer throughout: a child that dies during the resume fails the start with how it ended.
        let peer = self.require_peer()?;
        let cursor = parse_resume_cursor(self.options.resume_cursor.as_ref());
        if cursor.is_none() && self.options.require_resume {
            return Err(Error::new("Cannot rewind without a saved Codex conversation."));
        }

        let mut lost_conversation = None;
        if let Some(cursor) = cursor {
            // Every resume sends the thread's goal as a snapshot right after its reply (fixture 07), and it can be read off the wire before the
            // reply itself is, so the tracker is told first.
            self.goals.expect_resume_snapshot();
            let mut params = self.thread_params([("threadId", cursor.into())]);
            // The documented path for paginated threads: full-history hydration is deprecated (fixtures README observation 17).
            params.insert("excludeTurns".to_owned(), true.into());
            let resumed = self.request_on(&peer, "thread/resume", params.into(), AGENT_HOST_DEADLINES.session_open_ms).await;
            let error = match resumed.and_then(|resumed| self.adopt_thread(&resumed)) {
                Ok(()) => {
                    // A carry the snapshot asked for before this reply was read goes now.
                    self.maybe_carry_goal();
                    return Ok(());
                }
                Err(error) => error,
            };
            self.goals.cancel_resume_snapshot();
            if self.options.require_resume {
                return Err(error);
            }
            // A failed resume falls back to a FRESH thread whatever the error says: no message is known to mark it (fixtures README observation 17).
            // `runtime.error`, not a warning, which would read as info. Usual cause: another LIVE session holds the thread. Told only once the new
            // thread exists: a dead app-server fails the start instead.
            let mut payload = RuntimeErrorPayload::new(
                "Could not resume this Codex conversation — a NEW, empty one was started instead. The old conversation may still be open in another tab.",
                RuntimeErrorClass::ProviderError,
            );
            payload.detail = Some(error.message().into());
            lost_conversation = Some(RuntimeEventDraft::new(RuntimeEventBody::RuntimeError(payload)));
        }

        let started = self.request_on(&peer, "thread/start", self.thread_params([]).into(), AGENT_HOST_DEADLINES.session_open_ms).await;
        let started = started.map_err(|error| {
            // Codex names the server whose settings it refused (`… in \`mcp_servers.<name>\``): say what Orquester sent it for, and what to look at.
            let detail = error.message().to_owned();
            if !detail.contains("mcp_servers.") {
                return error;
            }
            let detail = str16::trim(&detail);
            Error::new(format!(
                "Codex refused the MCP settings Orquester sent for this chat ({detail}). Orquester switches off, in its chats, MCP servers that point at Orquester; check that server's definition in your Codex config (or the project's .codex/config.toml), then send your message again."
            ))
        })?;
        if let Some(lost) = lost_conversation {
            self.emit(lost);
        }
        self.adopt_thread(&started)?;
        // A new thread has no goal and sends no snapshot, so whatever goal
        // the fold still shows is gone, or, on an account switch, carried.
        self.emit_goal(self.goals.fresh_thread());
        self.maybe_carry_goal();
        self.release_goal_waiters(false);
        Ok(())
    }
}

/// A `skills/list` answer. One without its lists is an error, not an empty listing: nothing would be switched off, and the thread would load
/// the global skills.
fn profile_skill_list(answer: Value) -> Result<SkillsListResponse> {
    let entries = json::get_array(&answer, &["data"]);
    if !entries.is_some_and(|entries| entries.iter().all(|entry| json::get_array(entry, &["skills"]).is_some())) {
        return Err(Error::type_error("its answer holds no skill list"));
    }
    json::from_value(answer)
}

/// A server's TOML table as plain data. A field JSON cannot hold (an integer past 2^53, which nothing here reads) is left out alone, never the
/// server with it.
fn plain_definition(definition: &TomlValue) -> Value {
    match definition.as_table() {
        Some(table) => table.iter().filter_map(|(key, value)| Some((key.clone(), value.to_json().ok()?))).collect(),
        None => definition.to_json().unwrap_or_default(),
    }
}

/// A bridged server as the box's config is overridden with it.
fn bridged_server(server: McpBridgedServer) -> CodexBridgedMcpServer {
    let (transport, env_keys) = match server.target {
        McpBridgeTarget::Stdio(target) => (McpServerTransport::Stdio, target.env.into_keys().collect()),
        McpBridgeTarget::Http(target) => match target.transport {
            McpBridgeHttpTransport::Http => (McpServerTransport::Http, Vec::new()),
            McpBridgeHttpTransport::Sse => (McpServerTransport::Sse, Vec::new()),
        },
    };
    CodexBridgedMcpServer { name: server.name, command: server.command, args: server.args, transport, env_keys }
}
