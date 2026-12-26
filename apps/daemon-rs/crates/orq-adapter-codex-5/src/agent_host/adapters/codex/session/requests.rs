//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 1044-1069, 2342-2809, 3162-3260, 3448-3659): the server→client
//! requests, their cards, and every way a card is settled.
use super::CodexSession;
use super::state::{ParkedAbout, ParkedRequest, Settlement, object};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::codex::decisions::{
    DEFAULT_APPROVAL_OPTIONS, approval_options_from_available_decisions, to_command_decision, to_elicitation_action, to_file_change_decision,
    to_permissions_response, unknown_available_decisions,
};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::ServerRequestMethod;
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::{
    CommandExecutionApprovalDecision, RequestPermissionProfile, ToolRequestUserInputQuestion,
};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{CodexRequestRefusal, CodexRequestWithdrawn, CodexServerRequest};
use orq_adapter_codex_4::agent_host::adapters::codex::child_routing::child_item_id;
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::{CODEX_RAW_REQUEST, RuntimeEventDraft, canonical_request_type};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, ApprovalOption, ProviderRefs, RequestOpenedPayload, RequestResolvedPayload, RuntimeEventBody, RuntimeEventRaw,
    UserInputQuestion, UserInputQuestionOption, UserInputRequestedPayload, UserInputResolvedPayload,
};
use rt::{Deferred, Error, Promise, Result, json, str16};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::rc::Rc;

/// [`CodexSession::park_approval`]'s input.
struct ParkApproval<'a> {
    method: &'a str,
    /// The thread the request is about: this one, or a collab child's (§4.5).
    thread_id: Option<&'a str>,
    turn_id: Option<&'a str>,
    item_id: Option<&'a str>,
    provider_request_id: String,
    detail: Option<String>,
    reason: Option<String>,
    app_name: Option<String>,
    options: Vec<ApprovalOption>,
    args: Value,
    raw: RuntimeEventRaw,
}

impl CodexSession {
    /// Answer one parked approval. Unknown ids are ignored, never an error.
    pub fn respond_to_approval(&self, request_id: &str, decision: ApprovalDecision) {
        let pending = self.pending_approvals.borrow_mut().shift_remove(request_id);
        let Some(pending) = pending else { return };
        // The window is "paused entirely while a request is pending" (§3.1), and a pause has to move the clock: without this, answering a card that was
        // open longer than the window leaves the remainder at its 50 ms floor and the watchdog kills the turn the user just approved (Q1 finding 16).
        self.note_activity();
        self.disarm_if_idle();
        (pending.settle)(Settlement::Answered(decision));
    }

    /// Answer one parked question, by question id. Unknown ids are ignored, never an error.
    pub fn respond_to_user_input(&self, request_id: &str, answers: Map<String, Value>) {
        let pending = self.pending_user_inputs.borrow_mut().shift_remove(request_id);
        let Some(pending) = pending else { return };
        // Same pause rule as `respond_to_approval` (Q1 finding 16).
        self.note_activity();
        self.disarm_if_idle();
        (pending.settle)(Settlement::Answered(answers));
    }

    /// The five server→client requests §4.5 names, and nothing else.
    ///
    /// Everything unhandled, `item/fileRead/requestApproval` and (on the host) `account/chatgptAuthTokens/refresh` included, is refused `-32601`, which
    /// the server treats as "the model was refused", never as a protocol violation (fixtures README observation 14).
    pub(super) async fn handle_server_request(self: Rc<Self>, request: CodexServerRequest) -> Result<Value> {
        self.note_activity();
        let params = request.params.unwrap_or_default();
        let method = request.method.as_str();
        let provider_request_id = request.id.to_string();
        let raw = RuntimeEventRaw { source: CODEX_RAW_REQUEST, method: Some(method.to_owned()), message_type: None, payload: params.clone() };
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        let field = |key: &str| params.get(key).cloned();
        let approval = ParkApproval {
            method,
            thread_id: text("threadId"),
            turn_id: text("turnId"),
            item_id: text("itemId"),
            provider_request_id: provider_request_id.clone(),
            detail: None,
            reason: None,
            app_name: None,
            options: DEFAULT_APPROVAL_OPTIONS.to_vec(),
            args: Value::Null,
            raw: raw.clone(),
        };

        match &request.method {
            ServerRequestMethod::ItemCommandExecutionRequestApproval => {
                let available: Option<Vec<CommandExecutionApprovalDecision>> = json::get_array(&params, &["availableDecisions"])
                    .map(|decisions| decisions.iter().filter_map(|decision| json::from_ref(decision).ok()).collect());
                let unknown = unknown_available_decisions(available.as_deref());
                if !unknown.is_empty() {
                    self.warn(format!("codex advertised unknown approval decisions: {}", unknown.join(", ")), None);
                }
                let decision = self
                    .park_approval(ParkApproval {
                        detail: text("command").map(str::to_owned),
                        // Codex's own "why" (a request for network access, say): the card's reason line.
                        reason: text("reason").map(str16::trim).filter(|reason| !reason.is_empty()).map(str::to_owned),
                        options: approval_options_from_available_decisions(available.as_deref()).unwrap_or(approval.options),
                        args: object(["command", "cwd", "commandActions", "reason", "kind"].map(|key| (key, field(key)))),
                        ..approval
                    })
                    .await?;
                // A proposed amendment goes back in the server's own words, whatever its shape.
                let amendment = params.get("proposedExecpolicyAmendment").filter(|amendment| !amendment.is_null());
                let amended = amendment.filter(|_| decision == ApprovalDecision::AcceptAlways);
                Ok(match amended {
                    Some(amendment) => json!({ "decision": { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": amendment } } }),
                    None => json!({ "decision": to_command_decision(decision, None) }),
                })
            }

            ServerRequestMethod::ItemFileChangeRequestApproval => {
                // Much thinner than the command shape and carries NO diff: the diff is on the `item/started` `fileChange` item that precedes it, so a card
                // must be rendered by joining on `itemId` (fixtures README obs. 2).
                //
                // THE JOIN (E2E E7): without it the card renders its own type name and the user approves a write they cannot see. A collab child's item is
                // remembered in the child's own bookkeeping, under its namespaced id.
                let row_item_id = self.row_item_id(approval.thread_id, approval.item_id.unwrap_or_default());
                let changes = self.with_requests_of(approval.thread_id, false, |_, file_changes| file_changes.shift_remove(&row_item_id));
                let changes = changes.flatten().unwrap_or_default();
                let decision = self
                    .park_approval(ParkApproval {
                        detail: Some(file_change_detail(&changes, text("reason"))),
                        // The card renders the diff from here; `changes` is the same shape the `file_change` item carries, so one renderer serves both.
                        args: object([
                            ("changes", Some(changes.into())),
                            ("grantRoot", field("grantRoot")),
                            ("reason", field("reason").filter(|reason| !reason.is_null())),
                        ]),
                        ..approval
                    })
                    .await?;
                Ok(json!({ "decision": to_file_change_decision(decision) }))
            }

            ServerRequestMethod::McpServerElicitationRequest => {
                let declined = || Ok(json!({ "action": "decline", "content": null, "_meta": null }));
                let mode = params.get("mode").map_or_else(|| "undefined".to_owned(), json::string);
                if !["form", "openai/form", "openaiForm"].contains(&mode.as_str()) {
                    // `openai/userVerification` and `url` modes are real MCP forms, not approvals, and nothing in this UI can render them. Declining is the
                    // documented-safe answer.
                    self.warn(format!("Declined an unsupported MCP elicitation ({mode})."), None);
                    return declined();
                }
                // `mode: "form"` alone does NOT mean "approval": it is also how a genuine MCP form arrives. `_meta.codex_approval_kind` is what tells the two
                // apart (fixtures README obs. 12). Rendering a real form as Approve/Decline would answer it `content: null`, i.e. the MCP server gets an
                // *accepted* elicitation with none of the fields it asked for (R3 finding 11). We can only answer the approval flavour.
                let server_name = params.get("serverName").map_or_else(|| "undefined".to_owned(), json::string);
                let elicitation = describe_elicitation(&params);
                if !elicitation.is_approval {
                    self.warn(
                        format!(
                            "Declined an MCP form from \"{server_name}\": Orquester cannot render provider forms, only approvals."
                        ),
                        Some(json!({ "mode": mode })),
                    );
                    return declined();
                }
                let decision = self
                    .park_approval(ParkApproval {
                        item_id: None,
                        // `message` is the provider's own wording and is the card's title.
                        detail: text("message").map(str::to_owned),
                        app_name: text("serverName").map(str::to_owned),
                        // `_meta.persist` is the provider telling us which scopes it would accept, so the card never offers one the server would refuse
                        // (fixtures README obs. 12; R3 finding 11).
                        options: elicitation.options,
                        args: object([("meta", field("_meta")), ("serverName", field("serverName"))]),
                        ..approval
                    })
                    .await?;
                Ok(json!({ "action": to_elicitation_action(decision), "content": null, "_meta": null }))
            }

            ServerRequestMethod::ItemPermissionsRequestApproval => {
                let decision = self
                    .park_approval(ParkApproval {
                        detail: text("reason").map(str::to_owned),
                        args: object(["permissions", "cwd"].map(|key| (key, field(key)))),
                        ..approval
                    })
                    .await?;
                // What was asked is granted in the server's own words: the typed profile says only which parts there are.
                let requested = |part| json::get(&params, &["permissions", part]).filter(|part| !part.is_null());
                let profile = RequestPermissionProfile {
                    network: requested("network").map(|_| Default::default()),
                    file_system: requested("fileSystem").map(|_| Default::default()),
                };
                let mut response = json::to_value(&to_permissions_response(decision, &profile));
                if let Some(granted) = response.get_mut("permissions").and_then(Value::as_object_mut) {
                    for (part, granted) in granted {
                        *granted = requested(part).cloned().unwrap_or_default();
                    }
                }
                Ok(response)
            }

            ServerRequestMethod::ItemToolRequestUserInput => self.ask_user(&params, provider_request_id, raw).await,

            // boxes (spec 2026-10-19 §7): the box's app-server was logged in with `chatgptAuthTokens` and its token stopped working: a fresh one from the
            // broker, which renews the token the app-server holds rather than answering it again. On the host it is still refused (`-32601`): a host
            // app-server refreshes its own login.
            ServerRequestMethod::AccountChatgptAuthTokensRefresh => {
                let Some(box_) = &self.options.box_ else { return Err(CodexRequestRefusal::method_not_found(method).into()) };
                let held = self.box_access_token.borrow().clone();
                let tokens = self.box_tokens(box_, text("previousAccountId"), held.as_deref()).await?;
                Ok(json!({
                    "accessToken": tokens.access_token,
                    "chatgptAccountId": tokens.chatgpt_account_id,
                    "chatgptPlanType": tokens.chatgpt_plan_type,
                }))
            }

            _ => Err(CodexRequestRefusal::method_not_found(method).into()),
        }
    }

    /// `item/tool/requestUserInput`: a question card, and its answer in Codex's shape.
    async fn ask_user(&self, params: &Value, provider_request_id: String, raw: RuntimeEventRaw) -> Result<Value> {
        let asked: Vec<ToolRequestUserInputQuestion> = json::from_value(params.get("questions").cloned().unwrap_or_default())?;
        let questions = to_user_input_questions(&asked);
        // §4.5 maps a **per-question** validation failure to `invalidParams`. Answering a partially filtered request would tell the model the dropped
        // question simply did not exist, and it would then proceed on an answer it never got (R3 finding 12). Refusing the whole request is
        // documented-safe: the server reads it as "the model was refused" (fixtures README obs. 14), never as a protocol violation.
        if questions.len() != asked.len() {
            return Err(CodexRequestRefusal::invalid_params(if questions.is_empty() {
                "no answerable questions in the request".to_owned()
            } else {
                format!("{} of {} questions could not be rendered", asked.len() - questions.len(), asked.len())
            })
            .into());
        }
        let thread_id = json::get_str(params, &["threadId"]);
        let provider_turn_id = json::get_str(params, &["turnId"]).map(str::to_owned);
        let item_id = json::get_str(params, &["itemId"]).map(str::to_owned);
        let is_blocking = json::get_bool(params, &["isBlocking"]);
        let request_id = self.next_request_id();
        let child_thread_id = self.child_thread(thread_id).map(str::to_owned);
        // Stamped once, so the request and its resolution agree: a collab child's question rides NO turn; the provider's turn stays its ref either way.
        //
        // Unlike an approval, a question is settled by its turn: when a turn ends, the host dismisses every native-callback question on it
        // (`settle_stranded_questions` in the orchestrator, §6.2: the provider's request died with the turn, and the card must not block the composer), in
        // the log only, never answering the adapter. A child's request does not die with the PARENT's turn: a parent whose `wait` returned settles its turn
        // while the child's card is still open, and on the parent's turn that sweep took the card away while the child stayed blocked on
        // `item/tool/requestUserInput` until a Stop. The child's own turn is no answer either: a turn this thread never had, which every rewind drops.
        // Turnless, the card is answered or cancelled like any other, and a Stop, the exit, a host's first load or the end of the child's own wait
        // (`withdraw_requests`) settles it.
        let turn_id = if child_thread_id.is_some() { None } else { provider_turn_id.clone() };

        let answer = Deferred::<Result<Map<String, Value>>>::new();
        let answers = answer.promise();
        let settle = {
            let (me, turn_id, request_id, raw) = (self.me.clone(), turn_id.clone(), request_id.clone(), raw.clone());
            move |settlement| {
                let (answers, withdrawn, outcome) = match settlement {
                    Settlement::Answered(answers) => (Map::clone(&answers), false, Ok(answers)),
                    Settlement::Cancelled => (Map::new(), true, Ok(Map::new())),
                    Settlement::Withdrawn(reason) => (Map::new(), true, Err(CodexRequestWithdrawn::new(reason).into())),
                    Settlement::Failed(error) => (Map::new(), true, Err(error)),
                };
                // The ONE emitter of the card's resolution row, exactly as `park_approval` has it: `settle_pending_requests` must not emit a second row for
                // the same request id (Q1 finding 17).
                if let Some(session) = me.upgrade() {
                    let body = RuntimeEventBody::UserInputResolved(UserInputResolvedPayload { answers, withdrawn });
                    session.emit(RuntimeEventDraft { turn_id, request_id: Some(request_id), raw: Some(raw), ..RuntimeEventDraft::new(body) });
                }
                answer.resolve(outcome);
            }
        };
        let about = ParkedAbout { provider_request_id: provider_request_id.clone(), child_thread_id, provider_turn_id: provider_turn_id.clone() };
        self.pending_user_inputs.borrow_mut().insert(request_id.clone(), ParkedRequest { about, settle: Box::new(settle) });

        let payload = UserInputRequestedPayload {
            questions: questions.clone(),
            response_mode: None,
            dismissible: is_blocking != Some(true),
            // The provider's own signal, beside our derivation of it.
            is_blocking,
        };
        self.emit(RuntimeEventDraft {
            turn_id,
            item_id: item_id.clone(),
            request_id: Some(request_id),
            provider_refs: Some(ProviderRefs { provider_turn_id, provider_item_id: item_id, provider_request_id: Some(provider_request_id) }),
            raw: Some(raw),
            ..RuntimeEventDraft::new(RuntimeEventBody::UserInputRequested(payload))
        });
        self.disarm_if_idle();
        Ok(json!({ "answers": to_codex_answers(&questions, &answers.await?) }))
    }

    /// Open an approval card. The card is up when this returns; the answer resolves with the decision, and fails once the wait on it ended with nobody's.
    fn park_approval(&self, input: ParkApproval<'_>) -> Promise<Result<ApprovalDecision>> {
        let request_id = self.next_request_id();
        let request_type = canonical_request_type(input.method);
        // A collab child's card ends with the child's wait (`withdraw_requests`).
        let child_thread_id = self.child_thread(input.thread_id).map(str::to_owned);
        let provider_turn_id = input.turn_id.map(str::to_owned);
        let item_id = input.item_id.map(str::to_owned);
        // The turn the card's rows ride: its own for this thread's requests; for a collab child's, the PARENT turn live as it arrives, or none between parent
        // turns, as the child's call rides the parent turn it started in (`normalise.rs`). Stamped with the child's own turn, a turn this thread never had,
        // `read_transcript` placed the card in no turn and any rewind dropped it (a revert keeps a row only on a kept turn or on none). Safe on the parent's
        // turn because nothing settles an approval by the turn it is stamped with: the fold derives pending approvals without one (`pending.rs`), only a Stop,
        // the exit or a host's first load closes them on the host, and the adapter ends a card with the turn that RAISED it (the child's own, for a child's
        // card) or its thread's close, or the server's resolution, always with this same stamp (`withdraw_requests`). The card stays the parent's (no owner);
        // the provider's turn stays in its refs. A QUESTION is different: `ask_user`.
        let turn_id = if child_thread_id.is_some() { self.active_turn_id.borrow().clone() } else { provider_turn_id.clone() };

        let answer = Deferred::<Result<ApprovalDecision>>::new();
        let decided = answer.promise();
        let settle = {
            let (me, turn_id, item_id, request_id, raw) =
                (self.me.clone(), turn_id.clone(), item_id.clone(), request_id.clone(), input.raw.clone());
            move |settlement| {
                let (decision, withdrawn, outcome) = match settlement {
                    Settlement::Answered(decision) => (decision, false, Ok(decision)),
                    Settlement::Cancelled => (ApprovalDecision::Cancel, true, Ok(ApprovalDecision::Cancel)),
                    Settlement::Withdrawn(reason) => (ApprovalDecision::Cancel, true, Err(CodexRequestWithdrawn::new(reason).into())),
                    Settlement::Failed(error) => (ApprovalDecision::Cancel, true, Err(error)),
                };
                // The card's one resolution row, answered or withdrawn, with the stamps it was opened with.
                if let Some(session) = me.upgrade() {
                    let payload = RequestResolvedPayload { decision: Some(decision), withdrawn, ..RequestResolvedPayload::new(request_type) };
                    session.emit(RuntimeEventDraft {
                        turn_id,
                        item_id,
                        request_id: Some(request_id),
                        raw: Some(raw),
                        ..RuntimeEventDraft::new(RuntimeEventBody::RequestResolved(payload))
                    });
                }
                answer.resolve(outcome);
            }
        };
        let about = ParkedAbout {
            provider_request_id: input.provider_request_id.clone(),
            child_thread_id,
            provider_turn_id: provider_turn_id.clone(),
        };
        self.pending_approvals.borrow_mut().insert(request_id.clone(), ParkedRequest { about, settle: Box::new(settle) });
        if let Some(item_id) = &item_id {
            // Remember that the USER was asked about this item, so its `declined` completion is not mistaken for a CLI-side policy deny, in the bookkeeping of
            // the thread the item is, under the id its rows carry (a collab child's namespaced one). The card itself stays the parent's: no owner, and the
            // provider's own ids in its refs.
            let row_item_id = self.row_item_id(input.thread_id, item_id);
            self.with_requests_of(input.thread_id, true, |asked, _| asked.insert(row_item_id));
        }

        let mut payload = RequestOpenedPayload::new(
            request_type,
            // False for every native-callback approval: the provider is blocked waiting on a reply and it must be answered or cancelled (§4.2).
            false,
        );
        payload.detail = input.detail;
        payload.reason = input.reason;
        payload.app_name = input.app_name;
        payload.options = Some(input.options);
        payload.args = Some(input.args);
        self.emit(RuntimeEventDraft {
            turn_id,
            item_id: item_id.clone(),
            request_id: Some(request_id),
            provider_refs: Some(ProviderRefs { provider_turn_id, provider_item_id: item_id, provider_request_id: Some(input.provider_request_id) }),
            raw: Some(input.raw),
            ..RuntimeEventDraft::new(RuntimeEventBody::RequestOpened(payload))
        });
        // A turn waiting on a human is not a stalled turn (§3.1).
        self.disarm_if_idle();
        decided
    }

    // --- Settling ---

    /// Cancel every open request: the session's own teardown, §4.1 "Settle before interrupt": each card's one `request.resolved` /
    /// `user-input.resolved`, marked `withdrawn` (nobody answered it: "Request cancelled" / "Question cancelled", as Claude's, Grok's and OpenCode's
    /// teardowns write), and the server's request answered as a cancel. The card owns the emit, so cancelling here does NOT also emit.
    pub(super) fn settle_pending_requests(&self) {
        let approvals = self.pending_approvals.take();
        for approval in approvals.into_values() {
            (approval.settle)(Settlement::Cancelled);
        }
        let inputs = self.pending_user_inputs.take();
        for input in inputs.into_values() {
            (input.settle)(Settlement::Cancelled);
        }
        // The watchdog was paused while these were open; resume the clock from now rather than from when the cards opened (Q1 finding 16).
        self.note_activity();
    }

    /// Settle every parked card `matches` names that nobody answered, as a Stop settles one, once, on the stamps it was opened with ("Request cancelled" /
    /// "Question cancelled": `withdrawn`, ingestion's rule), but answering nothing on the wire.
    ///
    /// What ends the wait on a card, and whose cards it reaches:
    ///
    /// - A turn's end, whatever the status, this thread's own or a collab child's, for the cards THAT turn raised: the turn that asked is over. A card asked
    ///   outside any turn (an MCP elicitation with `turnId: null`) is not ended by a turn's end.
    /// - A thread's close, with or without a turn end: every card of that thread: a closed thread takes no answer.
    /// - `serverRequest/resolved` naming a card: that card, whoever's. A card still parked cannot be the ack of our own answer: every path that answers takes
    ///   the card out before it writes.
    ///
    /// Left parked, a card paused the watchdog for every later turn, held one of the 32 in-flight slots, kept an approval blocking the composer, and a later
    /// Stop answered a request nothing waited on. A child's end is settled before the rows it writes (its call closures, its task row); this thread's own turn
    /// end after the turn's end is written, so the host's own dismissal of a stranded question on it (§6.2) is that question's one row.
    ///
    /// Why nothing is written back (fixtures README observation 20: read, not captured): the installed app-server's binary carries "client request resolved
    /// because the turn state was changed", which reads as the server resolving a thread's pending requests itself when that thread's turn ends, though
    /// "client request" could also name a client→server request, and fixture 06 shows a `serverRequest/resolved` 1 ms after an interrupted turn's end. In that
    /// reading an answer lands on a request the server no longer holds; in the other, the server holds it for a turn or thread that is over and nothing
    /// consumes the answer. Dropping it is safe in both; answering is wrong in the first.
    ///
    /// A card the user answered first is no longer parked, so nothing is settled twice. A message-mode question is never parked here (Codex's async questions
    /// are the normaliser's, and a child's message items stay ticks), so §6.2's rule that one may outlive its turn holds by construction.
    pub(super) fn withdraw_requests(&self, reason: &str, matches: impl Fn(&ParkedAbout) -> bool) {
        // Approvals, then questions, as `settle_pending_requests` settles them.
        let approvals = withdraw_matching(&self.pending_approvals, reason, &matches);
        let questions = withdraw_matching(&self.pending_user_inputs, reason, &matches);
        if approvals || questions {
            // The watchdog was paused while the cards were open (§3.1); resume it from now, not from when they opened (Q1 finding 16).
            self.note_activity();
            self.disarm_if_idle();
        }
    }

    /// Fail every parked request outright, used when the transport is gone. Each card writes its own one row: `withdrawn`, on the stamps it was opened with.
    pub(super) fn fail_pending_requests(&self, reason: &str) {
        let error = Error::new(reason);
        let approvals = self.pending_approvals.take();
        for approval in approvals.into_values() {
            (approval.settle)(Settlement::Failed(error.clone()));
        }
        let inputs = self.pending_user_inputs.take();
        for input in inputs.into_values() {
            (input.settle)(Settlement::Failed(error.clone()));
        }
    }

    // --- Whose an item is ---

    /// `thread_id` when it is a collab child's, never this thread's.
    fn child_thread<'a>(&self, thread_id: Option<&'a str>) -> Option<&'a str> {
        let own = self.provider_thread_id.borrow();
        let own = own.as_deref()?;
        thread_id.filter(|thread_id| *thread_id != own)
    }

    /// The id an item's rows carry: the provider's own for this thread's items, a collab child's namespaced by its thread (`child_item_id`, as the
    /// normaliser names the child's rows). A request names the provider's ids, so the bookkeeping that joins a request to its item goes through here.
    fn row_item_id(&self, thread_id: Option<&str>, item_id: &str) -> String {
        match self.child_thread(thread_id) {
            Some(child) => child_item_id(child, item_id),
            None => item_id.to_owned(),
        }
    }

    /// `use_them` on the request bookkeeping of `thread_id`'s items, `(asked, file_changes)`: this thread's own, or a collab child's (`create` makes a
    /// child's on first use; `None` when it has none). Kept apart so the parent's settling turn never clears what a child's card still needs.
    pub(super) fn with_requests_of<R>(
        &self,
        thread_id: Option<&str>,
        create: bool,
        use_them: impl FnOnce(&mut IndexSet<String>, &mut IndexMap<String, Vec<Value>>) -> R,
    ) -> Option<R> {
        let Some(child) = self.child_thread(thread_id) else {
            return Some(use_them(&mut self.asked_item_ids.borrow_mut(), &mut self.file_changes_by_item.borrow_mut()));
        };
        let mut children = self.child_requests.borrow_mut();
        let requests = if create { children.entry(child.to_owned()).or_default() } else { children.get_mut(child)? };
        Some(use_them(&mut requests.asked, &mut requests.file_changes))
    }

    /// A request id unique across every session this THREAD ever had (R2-1).
    ///
    /// The epoch is what carries that: the counter alone restarts at 1 with each new provider session, and the host's resolved-request tombstones outlive the
    /// session.
    fn next_request_id(&self) -> String {
        let seq = self.request_seq.get() + 1;
        self.request_seq.set(seq);
        format!("codex-{}-{}-{seq}", self.thread_id, self.request_epoch)
    }
}

/// Take out and withdraw every card `matches` names; whether there was one.
fn withdraw_matching<T>(cards: &RefCell<IndexMap<String, ParkedRequest<T>>>, reason: &str, matches: &impl Fn(&ParkedAbout) -> bool) -> bool {
    let ids: Vec<String> = cards.borrow().iter().filter(|(_, card)| matches(&card.about)).map(|(id, _)| id.clone()).collect();
    let mut withdrew = false;
    for id in ids {
        // Settling one may have settled another.
        let card = cards.borrow_mut().shift_remove(&id);
        if let Some(card) = card {
            (card.settle)(Settlement::Withdrawn(reason.to_owned()));
            withdrew = true;
        }
    }
    withdrew
}

// --- File-change approvals (E2E E7) ---

/// How many added/removed lines a unified diff hunk declares.
fn count_diff_lines(diff: &str) -> (usize, usize) {
    let lines = || diff.split('\n').filter(|line| !line.starts_with("+++") && !line.starts_with("---"));
    (lines().filter(|line| line.starts_with('+')).count(), lines().filter(|line| line.starts_with('-')).count())
}

/// The approval card's body: the path(s) and the size of the change, joined from the `fileChange` item because the request itself carries neither (fixtures
/// README obs. 2; E2E E7).
///
/// The full diff rides `args.changes`; this is the one-line summary, so a card with no room for a diff still names the file rather than its own type.
fn file_change_detail(changes: &[Value], reason: Option<&str>) -> String {
    if changes.is_empty() {
        // The join found nothing: say so plainly rather than inventing a path.
        return reason.unwrap_or("Apply a file change (the provider sent no file list).").to_owned();
    }
    let parts: Vec<String> = changes
        .iter()
        .map(|change| {
            let path = json::get_str(change, &["path"]).unwrap_or_default();
            let (added, removed) = count_diff_lines(json::get_str(change, &["diff"]).unwrap_or_default());
            if added > 0 || removed > 0 { format!("{path} +{added} −{removed}") } else { path.to_owned() }
        })
        .collect();
    let summary = parts.join("\n");
    match reason.filter(|reason| !reason.is_empty()) {
        Some(reason) => format!("{reason}\n{summary}"),
        None => summary,
    }
}

// --- MCP elicitation (§4.5 the five handlers; R3 finding 11) ---

struct ElicitationShape {
    /// True when this elicitation is an **approval** rather than a real MCP form.
    ///
    /// `mode: "form"` is used for both. `_meta.codex_approval_kind` is what tells them apart (fixtures README obs. 12); an empty
    /// `requestedSchema.properties` is the corroborating signal, since an approval asks for no fields. Only the approval flavour can be answered by an
    /// Approve/Decline card: answering a genuine form that way would accept it with `content: null`, handing the MCP server none of the fields it asked for.
    is_approval: bool,
    /// The option set, narrowed by `_meta.persist` when the server states it.
    options: Vec<ApprovalOption>,
}

fn describe_elicitation(params: &Value) -> ElicitationShape {
    let has_approval_kind = json::get_str(params, &["_meta", "codex_approval_kind"]).is_some_and(|kind| !kind.is_empty());
    let schema_is_empty = json::get(params, &["requestedSchema", "properties"]).is_none_or(|properties| match properties {
        Value::Object(properties) => properties.is_empty(),
        Value::Array(properties) => properties.is_empty(),
        _ => true,
    });

    // Absent `persist` means the server did not say; offer the default four. Present means it enumerated what it accepts, so drop what it did not.
    // Cancel, Decline and a one-shot Approve are always available.
    let persist = json::get_array(params, &["_meta", "persist"]);
    let accepts = |scope: &str| persist.is_none_or(|scopes| scopes.iter().any(|entry| entry.as_str() == Some(scope)));
    let options = DEFAULT_APPROVAL_OPTIONS.iter().filter(|option| match option.decision {
        ApprovalDecision::AcceptForSession => accepts("session"),
        ApprovalDecision::AcceptAlways => accepts("always"),
        _ => true,
    });
    ElicitationShape { is_approval: has_approval_kind || schema_is_empty, options: options.cloned().collect() }
}

// --- Question filtering (§4.5 "Two question paths") ---

/// The RPC path's filter.
///
/// §4.5 describes T3's filter as keying on `prompt` and requiring "at least one option whose label *and* description are both non-empty". On 0.154.0:
///
/// - the prompt field is **`question`**: a filter keyed on `prompt` drops every question;
/// - `options` is `Array<{label, description}> | null`, with **no `value`**, so §4.1's `value` is always absent for Codex and the answer must be the *label*;
/// - `isOther` maps onto `allowCustomAnswer`, and an `isOther` question with no options is a legitimate free-text-only question, so **"at least one option" is
///   not required when `isOther` is set**;
/// - `multiSelect` does not exist on the wire, and `answers` is an array anyway, so T3's hard-coded `false` is still right.
///
/// (fixtures README observation 11.)
fn to_user_input_questions(questions: &[ToolRequestUserInputQuestion]) -> Vec<UserInputQuestion> {
    let read = |question: &ToolRequestUserInputQuestion| {
        let [id, header, prompt] = [&question.id, &question.header, &question.question].map(|text| str16::trim(text).to_owned());
        if id.is_empty() || header.is_empty() || prompt.is_empty() {
            return None;
        }
        let options: Vec<UserInputQuestionOption> = question
            .options
            .iter()
            .flatten()
            .map(|option| (str16::trim(&option.label), str16::trim(&option.description)))
            .filter(|(label, description)| !label.is_empty() && !description.is_empty())
            .map(|(label, description)| UserInputQuestionOption {
                label: label.to_owned(),
                description: description.to_owned(),
                ..Default::default()
            })
            .collect();
        if options.is_empty() && !question.is_other {
            return None;
        }
        Some(UserInputQuestion {
            id,
            header,
            question: prompt,
            options,
            // `isOther` is carried through in the provider's own spelling as well as the canonical `allowCustomAnswer`, so the composer can render Codex's
            // free-text affordance exactly (W13's request).
            allow_custom_answer: question.is_other.then_some(true),
            is_other: question.is_other.then_some(true),
            // A secret answer is masked by the composer and never reaches a draft.
            is_secret: question.is_secret.then_some(true),
            multi_select: Some(false),
            origin: rt::Origin::ordered(&["id", "header", "question", "options", "allowCustomAnswer", "isOther", "isSecret"]),
        })
    };
    questions.iter().filter_map(read).collect()
}

/// `{answers: {<questionId>: {answers: [<label>]}}}`: exactly T3's shape, and accepted by the server verbatim. A question the user did not answer is omitted
/// rather than sent empty.
fn to_codex_answers(questions: &[UserInputQuestion], answers: &Map<String, Value>) -> Map<String, Value> {
    let answered = questions.iter().filter_map(|question| {
        let list = normalise_answer(answers.get(&question.id)?);
        (!list.is_empty()).then(|| (question.id.clone(), json!({ "answers": list })))
    });
    answered.collect()
}

fn normalise_answer(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(entries) => entries.iter().filter_map(Value::as_str).filter(|entry| !entry.is_empty()).collect(),
        value => value.as_str().filter(|value| !value.is_empty()).into_iter().collect(),
    }
}
