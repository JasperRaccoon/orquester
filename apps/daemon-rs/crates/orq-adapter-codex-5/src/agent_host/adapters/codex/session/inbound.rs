//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 2047-2340, 3094-3160, 3236-3248, 3666-3679): every notification, the MCP App
//! and image captures that hold the ones behind them, and the bookkeeping kept in step with what the normaliser emitted.
use super::CodexSession;
use super::state::{LiveTask, required_str};
use orq_adapter_codex_4::agent_host::adapters::codex::child_routing::{child_item_id, notification_thread_id};
use orq_adapter_codex_4::agent_host::adapters::codex::image_generation::{
    CodexImageGenerationItem, CodexImageOutcome, IMAGE_NOT_SAVED, NO_IMAGE, StoreCodexImageInput, has_image_source, store_codex_image,
    with_image_outcome,
};
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::{RuntimeEventDraft, presentable_error};
use orq_adapters_1::agent_host::adapters::mcp_app_capture::{
    McpAppCaptureInput, McpAppReferenceCall, capture_mcp_app, mcp_app_reference_for_call,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CanonicalItemType, MCP_APP_RESOURCE_SCHEME, McpAppReference, ProviderSessionStatus, RuntimeEventBody, RuntimeItemStatus,
    SESSION_TOOLS_SERVER_NAME, ToolDeniedPayload, is_session_tools_server_name,
};
use rt::{Result, json};
use serde_json::{Value, json};
use std::rc::Rc;

/// How many stored images a session remembers.
const MAX_STORED_IMAGES: usize = 256;

/// What a held completion's row gets on its way out.
type DraftPatch = Rc<dyn Fn(RuntimeEventDraft) -> RuntimeEventDraft>;

/// The app a completed call names.
struct AppCall {
    item_id: String,
    server: String,
    tool: String,
    resource_uri: String,
    provider_thread_id: String,
}

/// A completed image item, and whose it is.
struct GeneratedImage {
    item: CodexImageGenerationItem,
    item_id: String,
    provider_thread_id: String,
}

impl CodexSession {
    /// One notification, through the MCP App hold. A completed `mcpToolCall` of this thread whose tool names a `ui://` resource is the one exception to
    /// "handled as it arrives": its resource is read first (bounded), and the call's completion is written with the app; every frame behind it waits
    /// meanwhile ([`McpAppFrameHold`]). So does a completed image.
    ///
    /// [`McpAppFrameHold`]: orq_adapters_1::agent_host::adapters::mcp_app_capture::McpAppFrameHold
    pub(super) fn receive_notification(self: &Rc<Self>, method: &str, params: Rc<Value>) -> Result<()> {
        if self.frames.is_holding() {
            let (me, method) = (self.me.clone(), method.to_owned());
            self.frames.offer(move || me.upgrade().map_or(Ok(()), |session| session.receive_notification(&method, params)));
            return Ok(());
        }
        if let Some(image) = image_generation_of(method, &params) {
            return self.receive_generated_image(method, params, image);
        }
        let Some(app) = self.app_call_of(method, &params) else { return self.handle_notification(method, &params, None) };
        // Read moments ago in this session: the same snapshot, without a pause.
        let read_key = format!("{}\0{}", app.server, app.resource_uri);
        if let Some(recent) = self.app_reads.get(&read_key) {
            let call = McpAppReferenceCall { server: &app.server, tool: &app.tool, resource_uri: &app.resource_uri };
            return self.handle_notification(method, &params, Some(with_mcp_app(&app.item_id, mcp_app_reference_for_call(&recent, call))));
        }
        let (session, me, method, item_id) = (self.clone(), self.me.clone(), method.to_owned(), app.item_id.clone());
        self.frames.hold(
            move |signal| async move {
                let context = &session.options.context;
                let request = json!({
                    "threadId": app.provider_thread_id,
                    // The originating call: Codex selects the resource's app by it.
                    "originCallId": app.item_id,
                    "server": app.server,
                    "uri": app.resource_uri,
                });
                let reader = session.clone();
                let input = McpAppCaptureInput {
                    context: context.into(),
                    snapshots: session.options.mcp_app_snapshots.clone(),
                    thread_id: session.thread_id.clone(),
                    server: app.server,
                    tool: app.tool,
                    resource_uri: app.resource_uri,
                    signal,
                    read: Rc::new(move || {
                        let (session, request) = (reader.clone(), request.clone());
                        Box::pin(async move {
                            let mut answer = session.require_peer()?.request_raw("mcpServer/resource/read", Some(request)).await?;
                            Ok(answer.get_mut("contents").map(Value::take).unwrap_or_default())
                        })
                    }),
                };
                Ok(capture_mcp_app(input).await)
            },
            move |mcp_app: Option<McpAppReference>| {
                let Some(session) = me.upgrade() else { return Ok(()) };
                if let Some(mcp_app) = &mcp_app {
                    session.app_reads.set(read_key, mcp_app.clone());
                }
                session.handle_notification(&method, &params, mcp_app.map(|mcp_app| with_mcp_app(&item_id, mcp_app)))
            },
        );
        Ok(())
    }

    /// Codex's own image: store the picture as a thread attachment behind the frame hold (every later frame waits, so the row
    /// keeps its place ahead of the reply and the turn's end), then write the completion with the reference (`data.imageRef`), or `failed` with the
    /// reason. The bytes never reach the event.
    fn receive_generated_image(self: &Rc<Self>, method: &str, params: Rc<Value>, image: GeneratedImage) -> Result<()> {
        let GeneratedImage { item, item_id, provider_thread_id } = image;
        let key = format!("{provider_thread_id}\0{item_id}");
        let ids = [child_item_id(&provider_thread_id, &item_id), item_id];
        let patch = move |outcome| Some(with_image_outcome(ids.into_iter().collect(), outcome));
        let known = self.stored_images.borrow().get(&key).cloned();
        if let Some(known) = known {
            return self.handle_notification(method, &params, patch(known));
        }
        if !has_image_source(&item) {
            return self.handle_notification(method, &params, patch(CodexImageOutcome::Failure(NO_IMAGE.to_owned())));
        }
        if !self.frames.can_capture() {
            // The session is closing: nothing may wait, and the picture is not kept.
            return self.handle_notification(method, &params, patch(CodexImageOutcome::Failure(IMAGE_NOT_SAVED.to_owned())));
        }
        let options = &self.options;
        let context = (&options.context).into();
        let thread_id = self.thread_id.clone();
        // A box's CODEX_HOME is the box's path, never readable here.
        let codex_home = options.codex_home.clone().filter(|_| options.box_.is_none());
        let (me, method) = (self.me.clone(), method.to_owned());
        self.frames.hold(
            move |signal| async move { Ok(Some(store_codex_image(StoreCodexImageInput { context, thread_id, item, codex_home, signal }).await)) },
            move |outcome: Option<CodexImageOutcome>| {
                let Some(session) = me.upgrade() else { return Ok(()) };
                let settled = outcome.unwrap_or_else(|| CodexImageOutcome::Failure(IMAGE_NOT_SAVED.to_owned()));
                if matches!(settled, CodexImageOutcome::ImageRef(_)) {
                    let mut stored = session.stored_images.borrow_mut();
                    stored.insert(key, settled.clone());
                    while stored.len() > MAX_STORED_IMAGES {
                        stored.shift_remove_index(0);
                    }
                }
                session.handle_notification(&method, &params, patch(settled))
            },
        );
        Ok(())
    }

    /// The app a notification's completed call names, when it is one to capture: this thread's own (a collab child's calls are rows of the child's), the
    /// call succeeded, and its tool names a `ui://` resource, on `appContext.resourceUri` or the deprecated `mcpAppResourceUri`. A session-tools server's
    /// call (Orquester's own `orquester`) is never one: its pages are `visual` rows, not apps.
    fn app_call_of(&self, method: &str, params: &Value) -> Option<AppCall> {
        if method != "item/completed" || !self.frames.can_capture() || self.options.context.store_attachment.is_none() {
            return None;
        }
        let item = params.get("item")?;
        let field = |key: &str| item.get(key).filter(|value| !value.is_null());
        let text = |key: &str| item.get(key).and_then(Value::as_str);
        if text("type") != Some("mcpToolCall")
            || text("status") != Some("completed")
            || item.get("result").is_some_and(Value::is_null)
            || !item.get("error").is_some_and(Value::is_null)
        {
            return None;
        }
        let server = text("server")?;
        let ours = match &*self.session_tools_server_name.borrow() {
            Some(name) => server == name,
            None => is_session_tools_server_name(server),
        };
        let provider_thread_id = self.provider_thread_id.borrow().clone()?;
        if ours || json::get_str(params, &["threadId"]) != Some(&provider_thread_id) {
            return None;
        }
        let from_context = json::get(item, &["appContext", "resourceUri"]).filter(|uri| !uri.is_null());
        let resource_uri = from_context.or_else(|| field("mcpAppResourceUri"))?.as_str()?;
        if !resource_uri.starts_with(MCP_APP_RESOURCE_SCHEME) {
            return None;
        }
        Some(AppCall {
            item_id: text("id")?.to_owned(),
            server: server.to_owned(),
            tool: text("tool")?.to_owned(),
            resource_uri: resource_uri.to_owned(),
            provider_thread_id,
        })
    }

    fn handle_notification(self: &Rc<Self>, method: &str, params: &Value, patch: Option<DraftPatch>) -> Result<()> {
        // Any observable progress refreshes the liveness window. A frame that ends the wait on a card resumes the paused watchdog below, from now and
        // not from when the card opened.
        self.note_activity();

        // The SESSION's own stateful branches below must be gated on the thread too, not just the normaliser's: a collab child's `turn/started` would
        // otherwise overwrite the active turn and flip the session to `running` even though the child's events never reach the parent's timeline.
        let about = notification_thread_id(method, params);
        // A collab child's: never while this thread's own id is unknown.
        let child = about.filter(|about| self.provider_thread_id.borrow().as_deref().is_some_and(|own| own != *about));

        // What ends the wait on a card nobody answered (`withdraw_requests`). A collab child's end is settled before anything else it writes (its
        // abandoned calls, its task row) as a Stop settles cards first: its own turn's end for the cards that turn raised, its thread's close for all of
        // its cards. The server naming a card resolved ends that card, the parent's own included. The parent's own end is below, after its drafts.
        match (method, child) {
            ("turn/completed", Some(child)) => {
                let ended = required_str(params, &["turn", "id"])?;
                self.withdraw_requests("the child's turn ended", |card| {
                    card.child_thread_id.as_deref() == Some(child) && card.provider_turn_id.as_deref() == Some(ended)
                });
            }
            ("thread/closed", Some(child)) => {
                self.withdraw_requests("the child's thread closed", |card| card.child_thread_id.as_deref() == Some(child));
            }
            ("serverRequest/resolved", _) => {
                if let Some(resolved) = params.get("requestId").filter(|id| id.is_number() || id.is_string()) {
                    let resolved = json::string(resolved);
                    self.withdraw_requests("the server resolved it", |card| card.provider_request_id == resolved);
                }
            }
            _ => {}
        }

        for raw in self.normaliser.notification(method, params)? {
            let draft = match &patch {
                Some(patch) => patch(raw),
                None => raw,
            };
            if let RuntimeEventBody::ThreadStarted(payload) = &draft.body {
                self.announce_thread(&payload.provider_thread_id);
                continue;
            }
            self.track_task(&draft);
            self.remember_file_change(&draft);
            // Read off the draft before it goes; the item's asked mark is consumed after, as its row is written first.
            self.emit(draft.clone());
            if let Some(denied) = self.tool_denied_for(draft) {
                self.emit(denied);
            }
        }

        match (method, child) {
            ("turn/started", None) => {
                let turn_id = required_str(params, &["turn", "id"])?;
                self.active_turn_id.replace(Some(turn_id.to_owned()));
                // An error belongs to the turn it came in: a later crash is not its doing.
                self.last_error.take();
                self.set_status(ProviderSessionStatus::Running);
                self.arm_liveness_watchdog();
                // The resume's goal snapshot goes out before any turn (the server sends it ahead of its own idle continuation), so a snapshot that has
                // not come by now is not coming.
                self.goals.cancel_resume_snapshot();
                if self.pending_compaction.take().is_some_and(|compaction| compaction.get()) {
                    self.stop_started_compaction(turn_id);
                }
            }
            ("turn/completed", None) => {
                let ended = required_str(params, &["turn", "id"])?;
                let ends_active = self.active_turn_id.borrow().as_deref() == Some(ended);
                if ends_active {
                    self.active_turn_id.take();
                    self.last_error.take();
                    self.set_status(ProviderSessionStatus::Ready);
                    self.disarm_liveness_watchdog();
                    // A settled turn's per-item bookkeeping is dead weight: the asked ids are otherwise pruned only when an item completes `declined`, so
                    // every APPROVED command left a permanent entry. This thread's own only: a collab child's card can outlive this turn.
                    self.asked_item_ids.take();
                    self.file_changes_by_item.take();
                }
                // The wait on this turn's own cards ended with it. After the turn's end is written, so the host's own dismissal of a stranded question on
                // it is that question's one row (the host writes no second) and an approval gets its "Request cancelled".
                self.withdraw_requests("the turn ended", |card| card.child_thread_id.is_none() && card.provider_turn_id.as_deref() == Some(ended));
            }
            // A closed thread takes no answer: every card of its own still parked.
            ("thread/closed", None) => self.withdraw_requests("the thread closed", |card| card.child_thread_id.is_none()),
            // A collab child's own turn ended, or its thread closed: every call it asked about has ended with it, so its bookkeeping is dead weight now.
            ("turn/completed" | "thread/closed", Some(child)) => {
                self.child_requests.borrow_mut().shift_remove(child);
            }
            ("error", None) => {
                if json::get_bool(params, &["willRetry"]) != Some(true) {
                    self.last_error.replace(Some(presentable_error(required_str(params, &["error", "message"])?)));
                }
            }
            ("mcpServer/startupStatus/updated", _) => {
                // Pure noise on the timeline (190 across the captures), but it is the one live signal that MCP is configured, which gates the before-turn
                // reload. The thread's own `orquester` server is not the user's config and needs no reload (a reload keeps it, verified on
                // 0.159.0, but it would cost every turn a round trip for nothing).
                let ours = self.options.session_tools.is_some() && {
                    let name = self.session_tools_server_name.borrow();
                    let name = name.as_deref().filter(|name| !name.is_empty()).unwrap_or(SESSION_TOOLS_SERVER_NAME);
                    json::get_str(params, &["name"]) == Some(name)
                };
                if !ours {
                    self.saw_mcp_server.set(true);
                }
                // A server (re)started: its tools may have changed.
                self.app_tools.clear();
            }
            _ => {}
        }

        // A resume snapshot read after the thread opened may have asked for a carry; a goal that stopped being active hands a running turn
        // back to the watchdog; and a `/goal` waiting for this home's goal to settle may go now.
        self.maybe_carry_goal();
        self.refresh_liveness_watchdog();
        self.release_goal_waiters(false);
        Ok(())
    }

    /// A policy/hook deny with no user approval behind it (`tool.denied`).
    ///
    /// Codex has no dedicated signal for one: a command or patch the CLI refuses on its own completes as an ordinary item with `status: "declined"`,
    /// exactly like one the user declined. The only thing that tells them apart is whether we ever opened a request for that item id, so the timeline can
    /// render a CLI denial AS a denial even though no `request.*` event exists.
    fn tool_denied_for(&self, draft: RuntimeEventDraft) -> Option<RuntimeEventDraft> {
        let RuntimeEventBody::ItemCompleted(payload) = draft.body else { return None };
        if payload.status != Some(RuntimeItemStatus::Declined) {
            return None;
        }
        let item_id = draft.item_id?;
        // A collab child's call was asked about in the child's own bookkeeping.
        if self.with_requests_of(draft.agent_id.as_deref(), false, |asked, _| asked.shift_remove(&item_id)) == Some(true) {
            return None;
        }
        let denied = ToolDeniedPayload {
            tool_name: payload.title.unwrap_or_else(|| payload.item_type.as_str().to_owned()),
            tool_use_id: Some(item_id.clone()),
            reason: Some("Denied by Codex's own policy; you were not asked.".to_owned()),
            // A collab child's call: the deny is a row of the child's, as the call is.
            agent_id: draft.agent_id.clone(),
        };
        Some(RuntimeEventDraft {
            turn_id: draft.turn_id,
            item_id: Some(item_id),
            agent_id: draft.agent_id,
            provider_refs: draft.provider_refs,
            ..RuntimeEventDraft::new(RuntimeEventBody::ToolDenied(denied))
        })
    }

    /// Remember a `fileChange` item's declared changes so the approval that follows can be joined to them by `itemId`.
    ///
    /// Bounded by construction: an entry is dropped the moment its approval is answered or its item completes (an approval always comes before the end it
    /// decides, fixture `04-…`) and the whole map goes when its turn ends: this thread's own settling turn for its items; for a collab child's, which sit
    /// in the child's own bookkeeping (a child's `agent_id` is its thread id), the child's own turn end, its thread's close, a Stop or the exit.
    fn remember_file_change(&self, draft: &RuntimeEventDraft) {
        let (payload, completed) = match &draft.body {
            RuntimeEventBody::ItemStarted(payload) => (payload, false),
            RuntimeEventBody::ItemCompleted(payload) => (payload, true),
            _ => return,
        };
        let Some(item_id) = draft.item_id.as_ref().filter(|_| payload.item_type == CanonicalItemType::FileChange) else { return };
        if completed {
            self.with_requests_of(draft.agent_id.as_deref(), false, |_, file_changes| file_changes.shift_remove(item_id));
            return;
        }
        let changes = payload.data.as_ref().and_then(|data| json::get_array(data, &["changes"])).filter(|changes| !changes.is_empty());
        if let Some(changes) = changes {
            self.with_requests_of(draft.agent_id.as_deref(), true, |_, file_changes| file_changes.insert(item_id.clone(), changes.clone()));
        }
    }

    /// Keep the live-task registry in step with what the normaliser emitted.
    fn track_task(&self, draft: &RuntimeEventDraft) {
        match &draft.body {
            RuntimeEventBody::TaskStarted(payload) => {
                let task = LiveTask {
                    task_id: payload.task_id.clone(),
                    agent_id: payload.linkage.agent_id.clone(),
                    agent_path: payload.linkage.agent_path.clone(),
                };
                self.live_tasks.borrow_mut().insert(payload.task_id.clone(), task);
            }
            RuntimeEventBody::TaskCompleted(payload) => {
                self.live_tasks.borrow_mut().shift_remove(&payload.task_id);
            }
            _ => {}
        }
    }
}

/// A completed `imageGeneration` item that is not a failure the provider reported (that one's row is classified whole): its picture is stored before its
/// row is written. Any thread's: a collab child's image is a row of the child's, under its namespaced id.
fn image_generation_of(method: &str, params: &Value) -> Option<GeneratedImage> {
    if method != "item/completed" {
        return None;
    }
    let item = params.get("item")?;
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    if text("type") != Some("imageGeneration") || !item.get("failure").is_some_and(Value::is_null) || text("status") == Some("failed") {
        return None;
    }
    Some(GeneratedImage {
        item: item.clone(),
        item_id: text("id")?.to_owned(),
        provider_thread_id: json::get_str(params, &["threadId"])?.to_owned(),
    })
}

/// The completion of call `item_id` with its app: the reference goes on the row's data (`data.mcpApp`, which `slim.rs` and the timeline read). Any other
/// draft passes through.
fn with_mcp_app(item_id: &str, mcp_app: McpAppReference) -> DraftPatch {
    let (item_id, mcp_app) = (item_id.to_owned(), json::to_value(&mcp_app));
    Rc::new(move |mut draft| {
        if draft.item_id.as_deref() == Some(&item_id)
            && let RuntimeEventBody::ItemCompleted(payload) = &mut draft.body
            && payload.item_type == CanonicalItemType::McpToolCall
        {
            let mut data = json::record(payload.data.as_ref()).cloned().unwrap_or_default();
            data.insert("mcpApp".to_owned(), mcp_app.clone());
            payload.data = Some(data.into());
        }
        draft
    })
}
