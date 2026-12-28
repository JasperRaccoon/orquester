//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! Account and profile switches of a running chat, and the launch a profile thread asks for before every provider session start.
use super::create::requested_profile_id;
use super::launch::{available, explicit_account, host_home_kind, profile_refusal, resolve_home_kind};
use super::{AgentChatService, ChatSessionError, ProfileSwitch, as_chat_error};
use orq_agent_chat_2::agent_chat::host_client::{HostJsonInit, HostUnavailableError};
use orq_agent_chat_3::agent_chat::busy_switch::{BusySwitchAccountInput, BusySwitchRequest, ChatBusySwitch};
use orq_agent_chat_3::agent_chat::proxy_routes::SwitchProfileInput;
use orq_agent_host_support_1::agent_host::host_protocol::{
    HostThreadBox, HostThreadProfile, HostThreadProfileFallback, SetThreadIdentityRequest, SetThreadIdentityResponse, ThreadLaunchProfileResponse,
    agent_host_routes,
};
use orq_api_5::api_pkg::{RegistryEntry, SYSTEM_ACCOUNT_ID, SessionProfileErrorCode, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountCommandBody, AgentAdapterId, CommandReceiptResponse};
use orq_root_3::session_profiles::errors::SessionProfileError;
use orq_root_6::sessions::SessionExtraEnvContext;
use orq_session_profiles_3::session_profiles::launch::{ChatLaunchFields, ProfileLaunchRequest, deleted_profile_notice};
use rt::json::{self, Value};
use rt::{Deferred, Promise, Result, str16};
use std::rc::Rc;

/// How many profile switches [`AgentChatService::switch_profile`] remembers by commandId.
const PROFILE_SWITCH_RECORDS: usize = 256;

fn invalid_command(message: impl Into<String>) -> rt::Error {
    ChatSessionError::with_code(message, "INVALID_COMMAND").into()
}
fn no_chat_session() -> rt::Error {
    ChatSessionError::with_code("No chat session with that id.", "THREAD_NOT_FOUND").into()
}

/// A command id: trimmed, 1 to 200 characters.
fn command_id_of(command_id: &str) -> Result<String> {
    let command_id = str16::trim(command_id);
    if command_id.is_empty() || str16::len(command_id) > 200 {
        return Err(invalid_command("commandId is required."));
    }
    Ok(command_id.to_owned())
}

/// What an account switch works with once nothing refuses it.
struct AccountSwitch {
    summary: SessionSummary,
    entry: RegistryEntry,
    adapter: AgentAdapterId,
    command_id: String,
    requested_account_id: String,
}

/// `{commandId, accountId, home, ...launchFields, ...boxField}`.
fn identity_request(command_id: String, account_id: &str, launch: ChatLaunchFields, box_: Option<HostThreadBox>) -> SetThreadIdentityRequest {
    let ChatLaunchFields { launch_env, unset_env, home_path, server_pool } = launch;
    SetThreadIdentityRequest {
        command_id,
        account_id: Some(account_id.to_owned()),
        home: Some(host_home_kind(account_id)),
        launch_env: Some(launch_env),
        unset_env,
        home_path,
        server_pool,
        box_,
        ..SetThreadIdentityRequest::default()
    }
}

impl AgentChatService {
    /// The switch of a busy chat, once everything that can refuse the account itself has passed.
    pub(super) async fn run_busy_switch(&self, busy_switch: &Rc<ChatBusySwitch>, id: &str, input: &AccountCommandBody) -> Result<CommandReceiptResponse> {
        let AccountSwitch { command_id, requested_account_id, .. } = self.check_account_switch(id, &input.command_id, &input.account_id)?;
        busy_switch.run(id, BusySwitchRequest { command_id, account_id: requested_account_id }).await
    }

    /// What an account switch checks before anything happens: the tab, the command id, the registry entry and its adapter, and an account of the
    /// entry's family.
    fn check_account_switch(&self, id: &str, command_id: &str, account_id: &str) -> Result<AccountSwitch> {
        let summary = self.chat.get(id).ok_or_else(no_chat_session)?;
        let command_id = command_id_of(command_id)?;
        let requested_account_id = str16::trim(account_id).to_owned();
        if requested_account_id.is_empty() {
            return Err(invalid_command("accountId is required."));
        }
        let (entry, adapter) = self.launchable_entry(&summary.ref_id)?;
        if adapter == AgentAdapterId::Antigravity {
            return Err(invalid_command("Antigravity uses the CLI login on this host."));
        }
        // OpenCode runs ONE server per project under the daemon's own identity and refuses a non-system home; there is no per-thread account to
        // move.
        if adapter == AgentAdapterId::Opencode {
            return Err(invalid_command("OpenCode threads always run under the server's own identity."));
        }
        // The family gate. `resolve_launch_env` answers `None` for an account of the wrong family (which would SILENTLY launch the system identity),
        // so a mismatched id is refused here rather than degraded there.
        if requested_account_id != SYSTEM_ACCOUNT_ID && !self.family_has_account(&entry.id, &requested_account_id) {
            return Err(invalid_command(format!("That account cannot run \"{}\".", entry.name)));
        }
        Ok(AccountSwitch { summary, entry, adapter, command_id, requested_account_id })
    }

    /// The installed entry of a chat and its adapter.
    fn launchable_entry(&self, ref_id: &str) -> Result<(RegistryEntry, AgentAdapterId)> {
        let Some(entry) = available((self.opts.registry_entry)(ref_id)) else {
            return Err(invalid_command(format!("Registry entry \"{ref_id}\" is not available.")));
        };
        match super::adapter_of(&entry) {
            Some(adapter) => Ok((entry, adapter)),
            None => Err(invalid_command(format!("\"{}\" has no chat adapter.", entry.name))),
        }
    }

    /// One account or profile switch per chat at a time, in arrival order: each sends the host the chat's whole identity, so one composed from what
    /// the chat ran on before the other would undo it. `switch` runs to its end whether or not its answer is awaited.
    pub(super) fn identity_switch_turn(
        self: &Rc<Self>,
        id: &str,
        switch: impl Future<Output = Result<CommandReceiptResponse>> + 'static,
    ) -> Promise<Result<CommandReceiptResponse>> {
        let before = self.identity_switches.borrow().get(id).cloned();
        let turn = rt::spawn(async move {
            if let Some(before) = before {
                let _ = before.await;
            }
            switch.await
        });
        self.identity_switches.borrow_mut().insert(id.to_owned(), turn.clone());
        let (service, id, done) = (self.clone(), id.to_owned(), turn.clone());
        rt::spawn(async move {
            let _ = done.clone().await;
            let mut switches = service.identity_switches.borrow_mut();
            if switches.get(&id).is_some_and(|last| last.ptr_eq(&done)) {
                switches.shift_remove(&id);
            }
        })
        .detach();
        turn
    }

    /// [`Self::switch_account_now`], in its turn.
    pub(super) async fn apply_account_switch(&self, id: &str, input: BusySwitchAccountInput) -> Result<CommandReceiptResponse> {
        let AccountSwitch { summary, entry, adapter, command_id, requested_account_id } =
            self.check_account_switch(id, &input.command_id, &input.account_id)?;
        if !self.supervisor.is_healthy() {
            return Err(self.host_unavailable());
        }
        // ALWAYS explicit: an omitted id makes `resolve_launch_env` fall back to the family default, so "switch to System" would silently pick whatever
        // account happens to be the default instead.
        let launch = self.resolve_launch(&entry, Some(requested_account_id)).await?;
        let account_id = launch.as_ref().and_then(|launch| launch.account_id.clone()).unwrap_or_default();
        let mut launch_fields = Self::account_launch_fields(&entry, adapter, launch.as_ref());
        // A profile chat keeps its profile, prepared for the NEW account (Codex prepares one home per account). A profile deleted meanwhile is left to
        // the next session start's refresh, which falls back to Global with the notice (or fails an unattended chat): the switch names no profile then,
        // so the host keeps the thread's. Any other refusal refuses the switch.
        let mut profile = None;
        if let Some(profile_id) = self.chat.profile_of(id).flatten() {
            match self.profile_launch(profile_id, adapter, &account_id, &summary.project_path, launch_fields.clone()).await {
                Ok(resolved) => {
                    launch_fields = resolved.fields;
                    profile = Some(resolved.profile);
                }
                Err(error) if error.downcast_ref::<ChatSessionError>().is_some_and(|refusal| refusal.code == "PROFILE_NOT_FOUND") => {}
                Err(error) => return Err(error),
            }
        }
        // boxes: a launch field like the others (it replaces `launch.json`'s); the System account is refused for a box project here.
        let box_field = self.box_launch_for(&summary.project_path, adapter, &account_id)?;
        // The new home may never have been used for this project.
        self.prepare_home(adapter, &launch_fields, &summary.project_path).await;

        // Every launch field REPLACES `launch.json`'s on the host, `serverPool` included: leaving it out would move a keyed thread to the global server.
        let body = SetThreadIdentityRequest {
            profile_id: profile.as_ref().map(|profile| Some(profile.profile_id.clone())),
            profile: profile.map(Some),
            busy_switch: input.busy_switch,
            ..identity_request(command_id, &account_id, launch_fields, box_field)
        };
        let receipt = self.post_identity(id, &body, "The agent host refused the account switch.").await?;
        // Only after the host accepted: `sessions.json`, the tab badge and `live_account_ids()` must never name an identity the thread does not have.
        self.chat.set_account(id, &account_id, resolve_home_kind(&account_id));
        Ok(CommandReceiptResponse { seq: receipt.seq })
    }

    /// `POST /threads/:id/identity` on the host, its refusals as [`ChatSessionError`]s.
    async fn post_identity(&self, id: &str, body: &SetThreadIdentityRequest, refused: &str) -> Result<SetThreadIdentityResponse> {
        let path = agent_host_routes::set_thread_identity(id);
        let response = match self.client.json("POST", &path, Some(json::to_value(body)), HostJsonInit::default()).await {
            Ok(response) => response,
            Err(error) if error.is::<HostUnavailableError>() => return Err(self.host_unavailable()),
            Err(error) => return Err(as_chat_error(error)),
        };
        let value = response.value.unwrap_or_default();
        if response.status >= 400 {
            let message = json::get_str(&value, &["error", "message"]).unwrap_or(refused);
            let code = json::get_str(&value, &["error", "code"]).unwrap_or("SESSION_UNAVAILABLE");
            return Err(ChatSessionError::with_code(message, code).into());
        }
        Ok(SetThreadIdentityResponse {
            seq: json::get_int(&value, &["seq"]).unwrap_or(0),
            // What the host's thread names now; an older host omits it.
            profile_id: match value.get("profileId") {
                Some(Value::Null) => Some(None),
                Some(Value::String(profile_id)) => Some(Some(profile_id.clone())),
                _ => None,
            },
        })
    }

    /// [`Self::switch_profile`]; `Err`: refused before anything started.
    pub(super) fn start_profile_switch(self: &Rc<Self>, id: &str, input: SwitchProfileInput) -> Result<Promise<Result<CommandReceiptResponse>>> {
        if !self.chat.has(id) {
            return Err(no_chat_session());
        }
        let command_id = command_id_of(&input.command_id)?;
        let Some(profile_id) = requested_profile_id(input.profile_id.as_ref(), true)? else {
            return Err(invalid_command("profileId is required (null for Global)."));
        };
        // A busy account switch in flight owns the chat's launch until it ends.
        if self.chat.account_switch_of(id).is_some() {
            let message = "This chat is moving to another account. Switch the profile once the switch is done.";
            return Err(ChatSessionError::with_code(message, "COMMAND_REJECTED").into());
        }
        let key = format!("{id}\0{command_id}");
        let known = self.profile_switches.borrow().get(&key).cloned();
        if let Some(known) = known {
            if known.profile_id == profile_id {
                return Ok(known.answer);
            }
            let message = "That commandId switched to another profile: send a new commandId.";
            return Err(ChatSessionError::with_code(message, "COMMAND_ID_CONFLICT").into());
        }
        let settling = Deferred::new();
        let answer = settling.promise();
        {
            let mut switches = self.profile_switches.borrow_mut();
            switches.insert(key.clone(), ProfileSwitch { profile_id: profile_id.clone(), answer: answer.clone() });
            if switches.len() > PROFILE_SWITCH_RECORDS {
                switches.shift_remove_index(0);
            }
        }
        let (service, chat) = (self.clone(), id.to_owned());
        let switch = self.identity_switch_turn(id, async move { service.switch_profile_now(&chat, command_id, profile_id).await });
        let service = self.clone();
        rt::spawn(async move {
            let outcome = switch.await;
            // A refusal is not remembered: the same commandId may be retried once the reason is gone. Forgotten before the answer settles, so
            // whoever awaited it finds the id free.
            if outcome.is_err() {
                let mut switches = service.profile_switches.borrow_mut();
                if switches.get(&key).is_some_and(|switch| switch.answer.ptr_eq(&settling.promise())) {
                    switches.shift_remove(&key);
                }
            }
            settling.resolve(outcome);
        })
        .detach();
        Ok(answer)
    }

    async fn switch_profile_now(&self, id: &str, command_id: String, profile_id: Option<String>) -> Result<CommandReceiptResponse> {
        let summary = self.chat.get(id).ok_or_else(no_chat_session)?;
        let (entry, adapter) = self.launchable_entry(&summary.ref_id)?;
        if !self.supervisor.is_healthy() {
            return Err(self.host_unavailable());
        }
        self.require_session_profiles()?;
        // The chat's own account, pinned (System included): a profile switch never moves the account.
        let account_id = summary.account_id.clone().unwrap_or_default();
        let launch = self.resolve_launch(&entry, Some(explicit_account(&account_id))).await?;
        if launch.as_ref().and_then(|launch| launch.account_id.as_deref()).unwrap_or_default() != account_id {
            return Err(ChatSessionError::with_code("The account this chat runs under is no longer available.", "COMMAND_REJECTED").into());
        }
        let mut launch_fields = Self::account_launch_fields(&entry, adapter, launch.as_ref());
        let mut profile: Option<HostThreadProfile> = None;
        if let Some(profile_id) = &profile_id {
            let resolved = self.profile_launch(profile_id.clone(), adapter, &account_id, &summary.project_path, launch_fields).await?;
            launch_fields = resolved.fields;
            profile = Some(resolved.profile);
        }
        // boxes: the switch's launch fields replace `launch.json`'s, the box included.
        let box_field = self.box_launch_for(&summary.project_path, adapter, &account_id)?;
        self.prepare_home(adapter, &launch_fields, &summary.project_path).await;
        let body = SetThreadIdentityRequest {
            profile_id: Some(profile.as_ref().map(|profile| profile.profile_id.clone())),
            profile: Some(profile),
            ..identity_request(command_id, &account_id, launch_fields, box_field)
        };
        let receipt = self.post_identity(id, &body, "The agent host refused the profile switch.").await?;
        // Only after the host accepted, as the account switch, and only the profile it applied: a `commandId` this daemon forgot (a restart) may be
        // answered by the host's receipt of an earlier command, which left the thread on another profile. Mirror the host's then, and refuse.
        if let Some(applied) = receipt.profile_id.filter(|applied| *applied != profile_id) {
            self.chat.set_profile(id, applied.as_deref());
            let message = "That commandId already switched this chat to another profile: send a new commandId.";
            return Err(ChatSessionError::with_code(message, "COMMAND_ID_CONFLICT").into());
        }
        self.chat.set_profile(id, profile_id.as_deref());
        Ok(CommandReceiptResponse { seq: receipt.seq })
    }

    /// [`Self::thread_launch_profile`].
    pub(super) async fn resolve_thread_launch(
        &self,
        thread_id: &str,
        profile_id: &str,
        host_account_id: Option<&str>,
    ) -> Result<ThreadLaunchProfileResponse> {
        let summary = self.chat.get(thread_id).ok_or_else(no_chat_session)?;
        let Some(profiles) = self.profiles() else {
            return Err(ChatSessionError::with_code("Orquester is still starting. Try again in a moment.", "PROFILES_UNAVAILABLE").into());
        };
        let unavailable = |message: &str| rt::Error::from(ChatSessionError::with_code(message, "LAUNCH_UNAVAILABLE"));
        let entry = (self.opts.registry_entry)(&summary.ref_id);
        let Some((entry, adapter)) = entry.and_then(|entry| super::adapter_of(&entry).map(|adapter| (entry, adapter))) else {
            return Err(unavailable(&format!("Registry entry \"{}\" is not available.", summary.ref_id)));
        };
        // The host's thread is the record of the account (its log): a tab that lags it (the host accepted an account switch and the daemon died before
        // recording it) would hand every start the OLD account's credentials. Launch with the host's, and realign the tab.
        let tab_account_id = summary.account_id.clone().unwrap_or_default();
        let account_id = host_account_id.unwrap_or(&tab_account_id).to_owned();
        let ctx = SessionExtraEnvContext { account_id: Some(explicit_account(&account_id)) };
        let launch = (self.opts.resolve_launch_env)(entry.clone(), ctx).await.map_err(|error| unavailable(error.message()))?;
        if launch.as_ref().and_then(|launch| launch.account_id.as_deref()).unwrap_or_default() != account_id {
            return Err(unavailable("The account this chat runs under is no longer available."));
        }
        if account_id != tab_account_id {
            self.log(&format!(
                "agent chat: {thread_id} runs under account \"{account_id}\" on the host; realigning its tab (was \"{tab_account_id}\")"
            ));
            self.chat.set_account(thread_id, &account_id, resolve_home_kind(&account_id));
        }
        let base = Self::account_launch_fields(&entry, adapter, launch.as_ref());
        let request = ProfileLaunchRequest {
            profile_id: profile_id.to_owned(),
            agent: adapter.as_str().to_owned(),
            account_id,
            project_path: summary.project_path,
            base: base.clone(),
        };
        let error = match (profiles.resolve)(request).await {
            Ok(resolved) => {
                self.chat.set_profile(thread_id, Some(profile_id));
                return Ok(launch_answer(Some(resolved.profile), resolved.fields, None));
            }
            Err(error) => error,
        };
        let deleted = error.downcast_ref::<SessionProfileError>().is_some_and(|refusal| refusal.code == SessionProfileErrorCode::ProfileNotFound);
        if !deleted {
            return Err(profile_refusal(error));
        }
        if self.chat.is_unattended(thread_id) {
            let message = "This chat's Agent Profile was deleted. An unattended chat never falls back to Global, so the agent was not started.";
            return Err(ChatSessionError::with_code(message, "PROFILE_NOT_FOUND").into());
        }
        self.log(&format!("agent chat: {thread_id}'s Agent Profile {profile_id} was deleted; it falls back to Global"));
        self.chat.set_profile(thread_id, None);
        let name = self.deleted_profile_name(profile_id).await;
        let fallback = HostThreadProfileFallback { previous_profile_id: profile_id.to_owned(), notice: deleted_profile_notice(name.as_deref()) };
        Ok(launch_answer(None, base, Some(fallback)))
    }
}

fn launch_answer(profile: Option<HostThreadProfile>, fields: ChatLaunchFields, fallback: Option<HostThreadProfileFallback>) -> ThreadLaunchProfileResponse {
    let ChatLaunchFields { launch_env, unset_env, home_path, server_pool } = fields;
    ThreadLaunchProfileResponse { profile, launch_env: Some(launch_env), unset_env, home_path, server_pool, fallback }
}
