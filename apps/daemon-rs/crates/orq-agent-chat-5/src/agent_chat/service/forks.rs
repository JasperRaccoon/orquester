//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! Forks and continuations, their idempotency by `commandId`, and the reconcile of every tab the host has not
//! answered for.
use super::create::requested_profile_id;
use super::launch::{available, explicit_account, host_home_kind, lay_launch, resolve_home_kind};
use super::lineage::with_lineage_stamps;
use super::{
    AgentChatService, ChatSessionError, FORK_CONFIRM_FIRST_BACKOFF_MS, FORK_CONFIRM_MAX_BACKOFF_MS, FORK_CONFIRM_MAX_REFUSALS, ForkRecord, ForkRefusal,
};
use orq_agent_chat_2::agent_chat::host_client::{HostJsonInit, HostUnavailableError};
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionCreateInput;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AgentHostCapability, ForkContinuation, ForkHostThreadRequest, HostThreadBox, HostThreadCreateFields, HostThreadProfile, HostThreadProfileFallback,
    agent_host_routes,
};
use orq_api_5::api_pkg::{ForkSessionResponse, SYSTEM_ACCOUNT_ID, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, ModelSelection, ProviderOptionSelection, ProviderOptionSelectionValue, ThreadForkRole, ThreadForkStrategy, ThreadForkTarget,
    ThreadLineage, ThreadLineageRelation, agent_adapter_label, continuation_title, fork_title, parse_thread_lineage,
};
use orq_root_6::sessions::SessionExtraEnvContext;
use orq_session_profiles_3::session_profiles::launch::{ChatLaunchFields, deleted_profile_notice};
use rt::error::ErrorClass;
use rt::json::{self, Value};
use rt::{Promise, Result, str16};
use std::borrow::Cow;
use std::rc::Rc;

/// How many fork keys [`AgentChatService::fork_session`] remembers.
const FORK_RECORDS: usize = 512;
/// The longest model id a fork request may name.
const MAX_FORK_MODEL_CHARS: usize = 200;
/// The most options a fork request's model selection may carry.
const MAX_FORK_MODEL_OPTIONS: usize = 32;

/// The host never answered a fork: whether it created the child is unknown.
#[derive(Clone, Copy, Debug)]
struct ForkOutcomeUnknown;
impl ErrorClass for ForkOutcomeUnknown {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        "The agent host did not answer the fork.".to_owned()
    }
    fn class_name(&self) -> Cow<'static, str> {
        "ForkOutcomeUnknown".into()
    }
}

/// `ForkHostThreadRequest`'s profile fields. Absent: the host gives the child the parent's own (its `launch.json`), for a continuation Global.
#[derive(Default)]
struct ForkProfileFields {
    profile: Option<Option<HostThreadProfile>>,
    profile_id: Option<Option<String>>,
    fallback: Option<HostThreadProfileFallback>,
}
impl ForkProfileFields {
    fn global() -> Self {
        Self { profile: Some(None), profile_id: Some(None), fallback: None }
    }
    fn of(profile: HostThreadProfile) -> Self {
        Self { profile_id: Some(Some(profile.profile_id.clone())), profile: Some(Some(profile)), fallback: None }
    }
}

/// The fork tab's id a `commandId` names on a parent: a UUID-shaped digest, so a repeat of the same fork (even after a daemon restart forgot the
/// first) lands on the same tab and thread.
fn fork_id_for(parent_id: &str, command_id: &str) -> String {
    let hex = rt::crypto::sha256_hex(format!("fork\0{parent_id}\0{command_id}"));
    // RFC 4122 layout, version nibble 5 and the variant bits, as a name-based UUID has.
    let variant = (rt::num::parse_int(&hex[16..17], 16) as u8 & 0x3) | 0x8;
    format!("{}-{}-5{}-{variant:x}{}-{}", &hex[..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..32])
}

/// A fork request's cut, for telling a repeat from a reuse of its key, and, for a continuation in another agent or account, its target: the same key
/// aimed elsewhere is another fork. An ordinary fork's fingerprint keeps its three-element spelling, so tabs recorded before continuations compare as
/// they always did.
fn fork_fingerprint(req: &Value) -> String {
    let field = |key: &str| req.get(key).cloned().unwrap_or(Value::Null);
    let mut parts = vec![field("messageId"), field("turnId"), field("role")];
    let target = [field("refId"), field("accountId")];
    if !target.iter().all(Value::is_null) {
        parts.extend(target);
    }
    json::stringify(&parts)
}

/// A fork request's `modelSelection`: absent, or a model id and options the host can read.
fn fork_model_selection(value: Option<&Value>) -> Result<Option<ModelSelection>> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok(None) };
    let invalid = || ChatSessionError::with_code("modelSelection must name a model, with options as [{ id, value }].", "INVALID_COMMAND");
    let selection = value.as_object().ok_or_else(invalid)?;
    let model = selection.get("model").and_then(Value::as_str);
    let model = model.filter(|model| rt::re!(r"\S").test(model) && str16::len(model) <= MAX_FORK_MODEL_CHARS).ok_or_else(invalid)?;
    let options = match selection.get("options") {
        None => None,
        Some(options) => {
            let options = options.as_array().filter(|options| options.len() <= MAX_FORK_MODEL_OPTIONS).ok_or_else(invalid)?;
            let option = |option: &Value| {
                let id = json::get_str(option, &["id"]).filter(|id| !id.is_empty() && str16::len(id) <= 64)?;
                let value = match option.get("value")? {
                    Value::String(value) => ProviderOptionSelectionValue::String(value.clone()),
                    Value::Bool(value) => ProviderOptionSelectionValue::Boolean(*value),
                    _ => return None,
                };
                Some(ProviderOptionSelection { id: id.to_owned(), value, origin: rt::Origin::new() })
            };
            Some(options.iter().map(option).collect::<Option<Vec<_>>>().ok_or_else(invalid)?)
        }
    };
    let instance_id = selection.get("instanceId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned);
    Ok(Some(ModelSelection { instance_id, model: str16::trim(model).to_owned(), options, origin: rt::Origin::new() }))
}

/// The fork point a recorded [`fork_fingerprint`] names, for re-sending the fork.
fn fork_target_of(fingerprint: Option<&str>) -> ThreadForkTarget {
    let recorded = fingerprint.and_then(|fingerprint| json::parse(fingerprint).ok()).unwrap_or_default();
    let part = |index: &str| json::get_str(&recorded, &[index]);
    if !recorded.is_array() {
        return ThreadForkTarget::default();
    }
    ThreadForkTarget {
        message_id: part("0").map(str::to_owned),
        turn_id: part("1").map(str::to_owned),
        role: part("2").and_then(ThreadForkRole::from_name),
    }
}

/// After a restart, with only the tab left to go by: does its recorded fork point match the request's? A message names it; else a turn; else "the
/// latest finished turn", which records none.
fn same_fork_point(tab: &SessionSummary, recorded: Option<&str>, req: &Value) -> bool {
    // The tab records what its key asked for: compared exactly (message, turn, role, or "latest").
    if let Some(recorded) = recorded {
        return recorded == fork_fingerprint(req);
    }
    // A tab from before that record: its resolved fork point is all there is.
    let point = tab.lineage.as_ref().and_then(|lineage| lineage.forked_from.as_ref());
    if let Some(message_id) = json::get_str(req, &["messageId"]) {
        return point.is_some_and(|point| point.message_id == message_id);
    }
    match json::get_str(req, &["turnId"]) {
        Some(turn_id) => point.is_none_or(|point| point.turn_id == turn_id),
        None => point.is_none(),
    }
}

fn fork_conflict(what: &str) -> rt::Error {
    ChatSessionError::with_code(format!("That commandId {what}: send a new commandId to fork again."), "COMMAND_ID_CONFLICT").into()
}

/// A fork request's optional strings: absent, or a non-blank string of at most `max` characters.
fn optional_field<'v>(req: &'v Value, name: &str, max: usize) -> Result<Option<&'v str>> {
    let Some(value) = req.get(name).filter(|value| !value.is_null()) else { return Ok(None) };
    match value.as_str().filter(|value| str16::len(value) <= max && rt::re!(r"\S").test(value)) {
        Some(value) => Ok(Some(value)),
        None => Err(ChatSessionError::with_code(format!("{name} must be a non-empty string of at most {max} characters."), "INVALID_COMMAND").into()),
    }
}

/// A 4xx the host gave a fork, as the caller's refusal.
fn fork_refusal(status: i64, value: &Value) -> rt::Error {
    let message = json::get_str(value, &["error", "message"]).unwrap_or("The agent host refused the fork.");
    // A host from before forks answers its generic route miss until its drain-restart.
    if status == 404 && message.starts_with("No route for") {
        let message = "Forking needs the updated agent host, which starts once no turn is running. Try again then.";
        return ChatSessionError::with_code(message, "COMMAND_REJECTED").into();
    }
    let code = json::get_str(value, &["error", "code"]).filter(|code| matches!(*code, "THREAD_NOT_FOUND" | "INVALID_COMMAND" | "COMMAND_REJECTED"));
    ChatSessionError::with_code(message, code.unwrap_or("SESSION_UNAVAILABLE")).into()
}

impl AgentChatService {
    /// [`Self::fork_session`], run to its end.
    pub(super) async fn fork(self: &Rc<Self>, parent_id: &str, req: Value, order: i64) -> Result<ForkSessionResponse> {
        let Some(command_id) = optional_field(&req, "commandId", 200)? else {
            return self.fork_session_now(parent_id, &req, order, &rt::crypto::random_uuid(), None).await;
        };
        let fingerprint = fork_fingerprint(&req);
        let key = format!("{parent_id}\0{command_id}");
        let id = fork_id_for(parent_id, command_id);
        loop {
            // COMMAND_ID_CONFLICT, as a command answers a reused id: the same key with another fork point, or a key whose fork was closed
            // meanwhile: never the first fork in its place, and never a closed one back.
            let record = self.fork_records.borrow().get(&key).cloned();
            if let Some(record) = record {
                if record.fingerprint != fingerprint {
                    return Err(fork_conflict("names another fork point"));
                }
                if record.closed {
                    return Err(fork_conflict("opened a fork that was closed since"));
                }
            } else {
                if self.chat.pending_thread_deletes().contains(&id) {
                    return Err(fork_conflict("opened a fork that was closed since"));
                }
                let existing = self.chat.get(&id);
                if existing.is_some_and(|tab| !same_fork_point(&tab, self.chat.fork_fingerprint(&id).as_deref(), &req)) {
                    return Err(fork_conflict("names another fork point"));
                }
            }
            // Idempotent by `commandId` (the receipts pattern): a repeat while the first is in flight shares its answer, and a repeat after it landed
            // (a daemon restart included) finds the tab under the id the key names and has the host answer for it again (the host's fork of an
            // existing child is idempotent), so a double submit never opens a second fork.
            let running = self.forks_in_flight.borrow().get(&key).cloned();
            if let Some(running) = running {
                return running.await;
            }
            // A reconcile of this very tab is asking the host: its outcome (confirmed, or taken back) decides what this repeat finds, so it is waited
            // for and the request read afresh.
            let confirming = self.forks_confirming.borrow().get(&id).cloned();
            match confirming {
                Some(confirming) => confirming.await,
                None => break,
            }
        }
        self.remember_fork(&key, ForkRecord { fingerprint: fingerprint.clone(), child_id: id.clone(), closed: false });
        let run = {
            let (service, key, parent_id, req) = (self.clone(), key.clone(), parent_id.to_owned(), req.clone());
            rt::spawn(async move {
                let answer = service.fork_session_now(&parent_id, &req, order, &id, Some(fingerprint)).await;
                // A fork that never landed leaves the key free for a retry; one the user closed does not.
                let closed = service.fork_records.borrow().get(&key).is_some_and(|record| record.closed);
                if answer.is_err() && !service.chat.has(&id) && !closed {
                    service.fork_records.borrow_mut().shift_remove(&key);
                }
                service.forks_in_flight.borrow_mut().shift_remove(&key);
                answer
            })
        };
        // One that settled at once already cleaned up after itself.
        if !run.is_settled() {
            self.forks_in_flight.borrow_mut().insert(key, run.clone());
        }
        run.await
    }

    fn remember_fork(&self, key: &str, record: ForkRecord) {
        let mut records = self.fork_records.borrow_mut();
        records.shift_remove(key);
        records.insert(key.to_owned(), record);
        if records.len() > FORK_RECORDS {
            records.shift_remove_index(0);
        }
    }

    /// `fingerprint`: a keyed fork's fork point, recorded on its tab; absent for an unkeyed fork.
    async fn fork_session_now(self: &Rc<Self>, parent_id: &str, req: &Value, order: i64, id: &str, fingerprint: Option<String>) -> Result<ForkSessionResponse> {
        // Marked from the first moment, so a reconcile never asks about (or takes back) this tab while its own fork decides it.
        self.fork_children_in_flight.borrow_mut().insert(id.to_owned());
        let answer = self.fork_session_attempt(parent_id, req, order, id, fingerprint).await;
        self.fork_children_in_flight.borrow_mut().shift_remove(id);
        answer
    }

    async fn fork_session_attempt(
        self: &Rc<Self>,
        parent_id: &str,
        req: &Value,
        order: i64,
        id: &str,
        fingerprint: Option<String>,
    ) -> Result<ForkSessionResponse> {
        let refuse = |message: String, code: &str| rt::Error::from(ChatSessionError::with_code(message, code));
        let keyed = fingerprint.is_some();
        let Some(parent) = self.chat.get(parent_id) else {
            return Err(refuse("No chat session with that id.".into(), "THREAD_NOT_FOUND"));
        };
        let message_id = optional_field(req, "messageId", 200)?.map(str::to_owned);
        let turn_id = optional_field(req, "turnId", 200)?.map(str::to_owned);
        let role = match req.get("role").filter(|role| !role.is_null()) {
            None => None,
            Some(role) => Some(
                role.as_str()
                    .and_then(ThreadForkRole::from_name)
                    .ok_or_else(|| refuse("role must be \"user\" or \"assistant\".".into(), "INVALID_COMMAND"))?,
            ),
        };
        let title = optional_field(req, "title", 200)?.map(str16::trim).filter(|title| !title.is_empty()).map(str::to_owned);
        // PRINCIPAL-GATED (`ForkSessionRequest.agentCreated`): the fork route removed it unless the request's principal is the forked chat's own
        // agent, so a `true` here is one. A repeat of a keyed fork keeps what the first recorded.
        let recorded = self.chat.get(id).and_then(|tab| tab.lineage).map(|lineage| lineage.agent_created);
        let agent_created = recorded.unwrap_or_else(|| json::get_bool(req, &["agentCreated"]) == Some(true));
        // "Continue in another agent": the agent and account the request names. Another adapter, or another account of this one, is a CONTINUATION:
        // never a native fork (a provider's resume identity stays in the home that created it), but a budgeted transcript handoff.
        let parent_adapter = self.adapter_of_ref(&parent.ref_id);
        let ref_id = optional_field(req, "refId", 64)?.map_or_else(|| parent.ref_id.clone(), |ref_id| str16::trim(ref_id).to_owned());
        let entry = (self.opts.registry_entry)(&ref_id);
        let name = entry.as_ref().map(|entry| entry.name.clone());
        let Some((entry, adapter)) = available(entry).and_then(|entry| super::adapter_of(&entry).map(|adapter| (entry, adapter))) else {
            return Err(if ref_id == parent.ref_id {
                ChatSessionError::new(format!("Registry entry \"{}\" is not available.", parent.ref_id)).into()
            } else {
                let name = name.unwrap_or(ref_id);
                refuse(format!("\"{name}\" is not available to continue in (not installed, disabled, or no chat)."), "INVALID_COMMAND")
            });
        };
        let cross_agent = parent_adapter.map_or_else(|| ref_id != parent.ref_id, |parent_adapter| adapter != parent_adapter);
        let parent_account = parent.account_id.clone().unwrap_or_default();
        let requested_account = optional_field(req, "accountId", 200)?.map(str16::trim);
        let requested_account_id = requested_account.map(|account| if account == SYSTEM_ACCOUNT_ID { "" } else { account });
        let continuation = cross_agent || requested_account_id.is_some_and(|account| account != parent_account);
        let model_selection = fork_model_selection(req.get("modelSelection"))?;
        if cross_agent && model_selection.is_none() {
            let message = format!("modelSelection is required to continue in {}: a model from its own catalogue.", entry.name);
            return Err(refuse(message, "INVALID_COMMAND"));
        }
        if let Some(account_id) = requested_account_id.filter(|account| continuation && !account.is_empty()) {
            // The family gate, as an account switch has it: `resolve_launch_env` answers the system identity for an account of another family, so a
            // mismatched id is refused here.
            if matches!(adapter, AgentAdapterId::Opencode | AgentAdapterId::Antigravity) || !self.family_has_account(&entry.id, account_id) {
                return Err(refuse(format!("That account cannot run \"{}\".", entry.name), "INVALID_COMMAND"));
            }
        }
        if !self.supervisor.is_healthy() {
            return Err(self.host_unavailable());
        }
        if continuation && !self.supervisor.host_supports(AgentHostCapability::CrossAgentFork, 1) {
            let message = "Continuing in another agent or account needs the updated agent host, which starts once no turn is running. Try again then.";
            return Err(refuse(message.into(), "COMMAND_REJECTED"));
        }
        // An ordinary fork is pinned to the parent's account. A continuation runs under the one it names, else (another agent) that agent's default
        // account.
        let account = if continuation { requested_account.map(str::to_owned) } else { Some(explicit_account(&parent_account)) };
        let launch = self.resolve_launch(&entry, account).await?;
        let child_account = launch.as_ref().and_then(|launch| launch.account_id.clone()).unwrap_or_default();
        if !continuation && child_account != parent_account {
            let message = "The account this conversation runs under is no longer available, so it cannot be forked.";
            return Err(refuse(message.into(), "SESSION_UNAVAILABLE"));
        }
        if continuation && requested_account_id.is_some_and(|account| account != child_account) {
            return Err(refuse(format!("That account is not available to \"{}\" any more.", entry.name), "INVALID_COMMAND"));
        }
        // The child's Agent Profile: the parent's unless the request names one (`null` = Global). A fork of an unattended chat
        // is unattended too.
        let requested_profile = requested_profile_id(req.get("profileId"), true)?;
        let unattended = json::get_bool(req, &["unattended"]) == Some(true) || self.chat.is_unattended(parent_id);
        let mut child_profile_id = requested_profile.clone().unwrap_or_else(|| self.chat.profile_of(parent_id).flatten());
        let mut launch_fields = Self::account_launch_fields(&entry, adapter, launch.as_ref());
        let mut profile_fields = if requested_profile == Some(None) { ForkProfileFields::global() } else { ForkProfileFields::default() };
        if let Some(profile_id) = child_profile_id.clone() {
            match self.profile_launch(profile_id.clone(), adapter, &child_account, &parent.project_path, launch_fields.clone()).await {
                Ok(resolved) => {
                    launch_fields = resolved.fields;
                    profile_fields = ForkProfileFields::of(resolved.profile);
                }
                Err(error) => {
                    // The parent's profile was deleted: an interactive fork goes ahead as Global under the account's launch, SAID explicitly
                    // (inheriting would hand the child the parent's `launch.json` version, which the delete may have collected), with the notice
                    // on the child. A continuation whose inherited profile has nothing for its new agent goes Global the same way. A profile the
                    // request named, an unattended fork, or any other refusal fails.
                    let code = error.downcast_ref::<ChatSessionError>().map(|refusal| refusal.code.as_str());
                    let deleted = code == Some("PROFILE_NOT_FOUND");
                    let unusable = deleted || (cross_agent && code == Some("PROFILE_UNSUPPORTED_AGENT"));
                    if !unusable || requested_profile.is_some() || unattended {
                        return Err(error);
                    }
                    let name = self.deleted_profile_name(&profile_id).await;
                    let notice = if deleted {
                        deleted_profile_notice(name.as_deref())
                    } else {
                        let profile = name.map_or_else(|| "This chat's Agent Profile".to_owned(), |name| format!("Agent Profile \"{name}\""));
                        format!("{profile} has nothing for {}, so this chat uses Global.", agent_adapter_label(adapter.as_str()))
                    };
                    let fallback = HostThreadProfileFallback { previous_profile_id: profile_id, notice };
                    profile_fields = ForkProfileFields { fallback: Some(fallback), ..ForkProfileFields::global() };
                    child_profile_id = None;
                }
            }
        }
        // boxes: the child runs where its parent's conversation lives.
        let box_field = self.box_launch_for(&parent.project_path, adapter, &child_account)?;
        self.prepare_home(adapter, &launch_fields, &parent.project_path).await;
        // The project's `git status --short`, handed over with a continuation's transcript (the workflow handoff's reader); a failure costs the handoff
        // that section, never the fork.
        let git_status = match self.opts.git_status_short.as_ref().filter(|_| continuation && !parent.project_path.is_empty()) {
            Some(git_status_short) => git_status_short(parent.project_path.clone()).await.ok(),
            None => None,
        };

        let existing = self.chat.get(id);
        if existing.as_ref().is_some_and(|tab| tab.lineage.as_ref().map(|lineage| lineage.parent_thread_id.as_str()) != Some(parent_id)) {
            return Err(fork_conflict("already names another session"));
        }
        let created = existing.is_none();
        let depth = || self.delegation_depth_of(parent.lineage.as_ref());
        let workflow_owned = || self.inherits_workflow_ownership(parent.owner.as_ref(), parent.lineage.as_ref());
        let summary = match existing {
            Some(existing) => existing,
            None => {
                let default_title = || {
                    if cross_agent { continuation_title(&parent.title, agent_adapter_label(adapter.as_str())) } else { fork_title(&parent.title) }
                };
                let mut lineage = ThreadLineage::new(parent_id, ThreadLineageRelation::Fork, rt::date::now_iso());
                if continuation {
                    lineage.source_agent = Some(parent_adapter.map_or_else(|| parent.ref_id.clone(), |adapter| adapter.as_str().to_owned()));
                }
                self.chat.create(ChatSessionCreateInput {
                    id: id.to_owned(),
                    ref_id: entry.id.clone(),
                    title: title.unwrap_or_else(default_title),
                    project_path: parent.project_path.clone(),
                    cwd: parent.cwd.clone(),
                    order,
                    account_id: child_account.clone(),
                    home: resolve_home_kind(&child_account),
                    created_at: None,
                    owner: None,
                    // Provisional until the host answers with the fork point it resolved.
                    lineage: Some(with_lineage_stamps(lineage, depth(), agent_created, workflow_owned())),
                    // Recorded for every fork (an unkeyed one too): it tells a keyed repeat from a reuse, and it is the cut a reconcile re-sends.
                    fork_fingerprint: Some(fingerprint.unwrap_or_else(|| fork_fingerprint(req))),
                    // Until the host's answer is in: a daemon gone before it, or an answer lost, leaves the tab for `reconcile_forks`.
                    fork_unconfirmed: true,
                    pending: false,
                    // A mirror of the head's: the child's own (or the parent's, inherited), else Global.
                    profile_id: child_profile_id,
                    unattended,
                })?
            }
        };
        let mut request = ForkHostThreadRequest {
            fields: HostThreadCreateFields {
                thread_id: id.to_owned(),
                project_path: summary.project_path.clone(),
                cwd: summary.cwd.clone(),
                title: summary.title.clone(),
                ref_id: entry.id,
                home: Some(host_home_kind(&child_account)),
                account_id: child_account,
                // Absent: the parent's, chosen by the host from its head (same agent only).
                model_selection: model_selection.as_ref().map(json::to_value),
                ..HostThreadCreateFields::default()
            },
            fork: ThreadForkTarget { message_id, turn_id, role },
            profile: profile_fields.profile,
            profile_id: profile_fields.profile_id,
            profile_fallback: profile_fields.fallback,
            confirm_only: None,
            continuation: continuation.then_some(ForkContinuation { git_status }),
        };
        lay_launch(&mut request.fields, launch_fields, box_field);
        let result = match self.post_fork(parent_id, &request).await {
            Ok(result) => result,
            Err(error) => {
                // Only a tab this call created is rolled back (a repeat leaves the first one's as it was), and how depends on what the host did:
                // - it refused (a 4xx: nothing was created): the tab goes without a host delete, and as no close of the user's, so a retry under the
                //   same key forks afresh;
                // - its answer never came (unknown outcome: it may hold the child): under a key the tab STAYS, so the caller's retry converges on it
                //   (the host answers an existing child) and no queued delete can later kill a child that retry then returns; without a key nothing can
                //   retry, so the tab goes everywhere, host thread included.
                let definite = error.is::<ChatSessionError>();
                if created && definite {
                    self.chat.discard(id);
                } else if created && !keyed {
                    self.chat.close(id);
                }
                return Err(if definite {
                    error
                } else if error.is::<HostUnavailableError>() || error.is::<ForkOutcomeUnknown>() {
                    self.host_unavailable()
                } else {
                    refuse(error.message().to_owned(), "HOST_UNAVAILABLE")
                });
            }
        };
        // The host resolves the fork point; the depth is the daemon's, from the parent's record.
        // TS only casts the answer: without a lineage its destructuring throws, and one that cannot be read leaves what the tab recorded.
        let answered = result.get("lineage").filter(|lineage| !lineage.is_null()).ok_or_else(|| {
            let what = if result.get("lineage").is_some() { "null" } else { "undefined" };
            rt::Error::type_error(format!("Cannot destructure property 'delegationDepth' of 'lineage' as it is {what}."))
        })?;
        let provisional = || summary.lineage.clone().unwrap_or_else(|| ThreadLineage::new(parent_id, ThreadLineageRelation::Fork, rt::date::now_iso()));
        let resolved = parse_thread_lineage(answered).unwrap_or_else(provisional);
        let lineage = with_lineage_stamps(resolved, depth(), agent_created, workflow_owned());
        let Some(session) = self.chat.set_lineage(id, &lineage) else {
            // Closed while the host forked. A host that answered the close's delete before it had the child holds it now, so it is deleted again; a
            // delete still queued does that by itself.
            if !self.chat.pending_thread_deletes().iter().any(|pending| pending == id) {
                self.chat.adopt_pending_deletes(&[id.to_owned()]);
                self.request_persist();
                let (service, id) = (self.clone(), id.to_owned());
                rt::spawn(async move { service.attempt_thread_delete(&id).await }).detach();
            }
            return Err(refuse("The fork's tab was closed before the fork was ready.".into(), "COMMAND_REJECTED"));
        };
        Ok(ForkSessionResponse {
            session,
            lineage,
            strategy: json::get_str(&result, &["strategy"]).map(ThreadForkStrategy::from).unwrap_or(ThreadForkStrategy::Native),
            handoff: result.get("handoff").and_then(|handoff| json::from_ref(handoff).ok()),
        })
    }

    /// The host's `POST /threads/:parentId/fork`: its answer's body. A refusal is a [`ChatSessionError`]; anything else leaves the outcome unknown.
    async fn post_fork(&self, parent_id: &str, request: &ForkHostThreadRequest) -> Result<Value> {
        let path = agent_host_routes::fork_thread(parent_id);
        let response = self.client.json("POST", &path, Some(json::to_value(request)), HostJsonInit::default()).await?;
        let value = response.value.unwrap_or_default();
        if response.status >= 500 || (response.status < 400 && !json::truthy_opt(value.get("head"))) {
            // The host could not answer, or answered a success without the child's head: whether it forked is unknown (a success says it may well hold
            // the child), never a refusal.
            return Err(ForkOutcomeUnknown.into());
        }
        if response.status >= 400 {
            return Err(fork_refusal(response.status, &value));
        }
        Ok(value)
    }

    /// Whether a managed account with this id belongs to the family of the registry entry `entry_id` (an entry draws its accounts from its own id's).
    pub(super) fn family_has_account(&self, entry_id: &str, account_id: &str) -> bool {
        let accounts = self.opts.list_managed_accounts.as_ref().map(|list| list().accounts).unwrap_or_default();
        accounts.iter().find(|account| account.id == account_id).is_some_and(|account| account.agent.as_str() == entry_id)
    }

    /// [`Self::reconcile_forks`].
    pub(super) fn reconcile_unanswered(self: &Rc<Self>) -> Promise<()> {
        if self.stopped.get() {
            return Promise::resolved(());
        }
        let running = self.reconciling.borrow().clone();
        if let Some(running) = running {
            return running;
        }
        let service = self.clone();
        // Never fails: callers fire this from timers and status changes.
        let run = rt::spawn(async move {
            service.reconcile_pass().await;
            service.reconciling.take();
        });
        if !run.is_settled() {
            self.reconciling.replace(Some(run.clone()));
        }
        run
    }

    async fn reconcile_pass(self: &Rc<Self>) {
        if !self.supervisor.is_healthy() {
            return;
        }
        self.reconcile_creates().await;
        for id in self.chat.unconfirmed_forks() {
            if self.stopped.get() {
                return;
            }
            if self.fork_children_in_flight.borrow().contains(&id) || self.forks_confirming.borrow().contains_key(&id) {
                continue;
            }
            let retry_at = self.fork_refusals.borrow().get(&id).map_or(0, |refusal| refusal.retry_at);
            if retry_at > self.now() {
                continue;
            }
            let confirm = {
                let (service, id) = (self.clone(), id.clone());
                rt::spawn(async move {
                    service.confirm_fork(&id).await;
                    service.forks_confirming.borrow_mut().shift_remove(&id);
                })
            };
            if !confirm.is_settled() {
                self.forks_confirming.borrow_mut().insert(id, confirm.clone());
            }
            confirm.await;
        }
    }

    /// One unconfirmed fork tab, asked of the host ([`Self::reconcile_forks`]). Never fails.
    async fn confirm_fork(self: &Rc<Self>, id: &str) {
        let Some(tab) = self.chat.get(id) else { return };
        let Some(recorded) = tab.lineage.clone().filter(|lineage| lineage.relation == ThreadLineageRelation::Fork) else { return };
        // The WHOLE original request (its cut and its launch environment, recomposed as the fork composed them) with `confirmOnly`. A host that knows
        // `confirmOnly` creates nothing; one that does not (only builds of this feature before it) forks exactly as the lost request asked, which
        // converges just as the same key's retry does.
        let account_id = tab.account_id.clone().unwrap_or_default();
        let (launch, profile_fields) = self.recompose_fork_launch(id, &tab, &account_id).await.unwrap_or_else(|error| {
            // The account (or the profile) went: a host that knows `confirmOnly` needs none of it to answer.
            self.warn(&format!("agent chat: no launch environment for fork {id}'s reconcile {error:?}"));
            Default::default()
        });
        let mut request = ForkHostThreadRequest {
            fields: HostThreadCreateFields {
                thread_id: id.to_owned(),
                project_path: tab.project_path,
                cwd: tab.cwd,
                title: tab.title,
                ref_id: tab.ref_id,
                home: Some(host_home_kind(&account_id)),
                account_id,
                ..HostThreadCreateFields::default()
            },
            fork: fork_target_of(self.chat.fork_fingerprint(id).as_deref()),
            profile: profile_fields.profile,
            profile_id: profile_fields.profile_id,
            profile_fallback: None,
            confirm_only: Some(true),
            continuation: None,
        };
        if let Some((launch_fields, box_field)) = launch {
            lay_launch(&mut request.fields, launch_fields, box_field);
        }
        let path = agent_host_routes::fork_thread(&recorded.parent_thread_id);
        let response = match self.client.json("POST", &path, Some(json::to_value(&request)), HostJsonInit::default()).await {
            Ok(response) => response,
            Err(error) => return self.warn(&format!("agent chat: could not confirm fork {id} with the host; will retry {error:?}")),
        };
        // A fork in flight for this tab took over meanwhile: its answer is the one that counts.
        if self.fork_children_in_flight.borrow().contains(id) || !self.chat.has(id) {
            return;
        }
        let value = response.value.unwrap_or_default();
        let head = value.get("head").filter(|head| json::truthy(head));
        if let Some(head) = head.filter(|_| response.status < 400) {
            self.fork_refusals.borrow_mut().shift_remove(id);
            let resolved = [value.get("lineage"), head.get("lineage")].into_iter().flatten().find_map(parse_thread_lineage);
            // The stamps: what the tab recorded at creation (the parent may have closed since).
            let (depth, agent_created, workflow_owned) = (recorded.delegation_depth.unwrap_or(0), recorded.agent_created, recorded.workflow_owned);
            self.chat.set_lineage(id, &with_lineage_stamps(resolved.unwrap_or(recorded), depth, agent_created, workflow_owned));
            return;
        }
        // Only "no such thread" (the host's own 404) says the child was never created. Any other refusal (a child still being deleted, a body it would
        // not take) says nothing of the kind: the tab stays unconfirmed for a later reconcile.
        let message = json::get_str(&value, &["error", "message"]);
        if response.status == 404 && json::get_str(&value, &["error", "code"]) == Some("THREAD_NOT_FOUND") {
            self.warn(&format!("agent chat: the host holds no fork {id} ({}); its tab is taken back", message.unwrap_or("not found")));
            self.fork_refusals.borrow_mut().shift_remove(id);
            self.chat.discard(id);
            return;
        }
        if response.status < 500 {
            // Not "no such thread", but not a confirmation either: asked again with a doubling backoff (never every tick, never forever, and the
            // launch environment recomposed only then); after FORK_CONFIRM_MAX_REFUSALS the tab is taken back like a fork the host never created: no
            // host delete is queued, so a child the host does hold is never deleted by this.
            let count = self.fork_refusals.borrow().get(id).map_or(0, |refusal| refusal.count) + 1;
            let reason = format!("{} {}", response.status, message.unwrap_or_default());
            let reason = str16::trim(&reason);
            if count >= FORK_CONFIRM_MAX_REFUSALS {
                // Deliberate: the tab goes, but a child thread the host DOES hold stays on the host, tabless (a delete queued here could kill a child a
                // retry under the same key would converge on). It keeps only the forked conversation and starts nothing by itself; the user loses only
                // a tab that never confirmed.
                self.warn(&format!("agent chat: the host refused to confirm fork {id} {count} times ({reason}); its tab is taken back"));
                self.fork_refusals.borrow_mut().shift_remove(id);
                self.chat.discard(id);
                return;
            }
            let delay = FORK_CONFIRM_MAX_BACKOFF_MS.min(FORK_CONFIRM_FIRST_BACKOFF_MS << (count - 1));
            let retry_at = self.now() + delay;
            self.fork_refusals.borrow_mut().insert(id.to_owned(), ForkRefusal { count, retry_at });
            if count == 1 {
                self.warn(&format!("agent chat: the host would not confirm fork {id} ({reason}); asking again with backoff"));
            }
        }
    }

    /// The launch of the lost fork, recomposed as the fork composed it. Nothing when its agent or its account is gone.
    async fn recompose_fork_launch(&self, id: &str, tab: &SessionSummary, account_id: &str) -> Result<RecomposedLaunch> {
        let Some(entry) = (self.opts.registry_entry)(&tab.ref_id) else { return Ok(RecomposedLaunch::default()) };
        let Some(adapter) = super::adapter_of(&entry) else { return Ok(RecomposedLaunch::default()) };
        let ctx = SessionExtraEnvContext { account_id: Some(explicit_account(account_id)) };
        let launch = (self.opts.resolve_launch_env)(entry.clone(), ctx).await?;
        if launch.as_ref().and_then(|launch| launch.account_id.as_deref()).unwrap_or_default() != account_id {
            return Ok(RecomposedLaunch::default());
        }
        let mut fields = Self::account_launch_fields(&entry, adapter, launch.as_ref());
        let mut profile_fields = ForkProfileFields::default();
        // The child's profile, recomposed as the fork composed it (the tab mirrors it).
        if let Some(profile_id) = self.chat.profile_of(id).flatten() {
            let resolved = self.profile_launch(profile_id, adapter, account_id, &tab.project_path, fields).await?;
            fields = resolved.fields;
            profile_fields = ForkProfileFields::of(resolved.profile);
        } else if self.host_supports_session_profiles() {
            // A Global child (asked for, or a deleted profile's fallback): never the parent's.
            profile_fields = ForkProfileFields::global();
        }
        self.prepare_home(adapter, &fields, &tab.project_path).await;
        // boxes: the reconcile re-sends the box the fork named.
        let box_field = self.box_launch_for(&tab.project_path, adapter, account_id)?;
        Ok((Some((fields, box_field)), profile_fields))
    }

    /// Plain chat tabs whose host create never answered because the daemon restarted in between (`chat.createUnconfirmed`, persisted; the tab reads as
    /// starting meanwhile): the host holds the thread → confirmed; the host never got it ("no such thread") → the tab is taken back, as a fork the host
    /// never created is. Anything else leaves it for a later reconcile. Never fails.
    async fn reconcile_creates(&self) {
        for id in self.chat.unconfirmed_creates() {
            if self.stopped.get() {
                return;
            }
            if self.creates_in_flight.borrow().contains(&id) {
                continue;
            }
            let response = match self.client.json("GET", &agent_host_routes::read(&id), None, HostJsonInit::default()).await {
                Ok(response) => response,
                Err(error) => {
                    self.warn(&format!("agent chat: could not ask the host about tab {id}; will retry {error:?}"));
                    continue;
                }
            };
            if self.creates_in_flight.borrow().contains(&id) || !self.chat.has(&id) {
                continue;
            }
            let code = response.value.as_ref().and_then(|value| json::get_str(value, &["error", "code"]));
            if response.status < 400 {
                self.chat.confirm_created(&id);
            } else if response.status == 404 && code == Some("THREAD_NOT_FOUND") {
                self.warn(&format!("agent chat: the host never got chat {id} (the daemon restarted mid-create); its tab is taken back"));
                self.chat.discard(&id);
            }
        }
    }
}

/// The launch fields and box of a fork, when they could be recomposed, and its profile fields.
type RecomposedLaunch = (Option<(ChatLaunchFields, Option<HostThreadBox>)>, ForkProfileFields);
