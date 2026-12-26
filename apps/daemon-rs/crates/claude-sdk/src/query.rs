//! `query()` and the `Query` it gives.
use crate::errors::{classed, unreadable};
use crate::hooks::{DialogOptions, ElicitationRequest, HookCallback, HookCallbackOptions, OnElicitation, OnUserDialog, UserDialogRequest};
use crate::launch::{self, Initialize};
use crate::mcp_servers::{Bridges, McpServerConfig};
use crate::messages::{SDKMessage, SDKUserMessage};
use crate::options::Options;
use crate::permissions::{CanUseTool, CanUseToolOptions, PermissionMode};
use crate::process::{LocalProcess, SpawnOptions, SpawnedProcess};
use crate::transport::{GRACE_MS, ProcessTransport, Program, unready};
use futures::StreamExt;
use futures::stream::{LocalBoxStream, Stream};
use indexmap::IndexMap;
use rt::abort::AbortController;
use rt::json::{self, Map, Value};
use rt::promise::{Deferred, Promise};
use rt::{Error, Result, str16};
use serde::de::DeserializeOwned;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;

/// `prompt: string | AsyncIterable<SDKUserMessage>`.
pub enum Prompt {
    /// One user message. The CLI's stdin closes at the first `result`, and the CLI ends.
    Text(String),
    /// Messages as they come, asked for from the start. When it ends, stdin closes (after the
    /// first `result`, if there are callbacks or SDK MCP servers to answer for). An `Err` aborts the query,
    /// and so does a message that comes when the query is over: end the stream with it.
    Stream(LocalBoxStream<'static, Result<SDKUserMessage>>),
    /// See [`Prompt::never`].
    Never,
}
impl Prompt {
    pub fn stream(messages: impl Stream<Item = SDKUserMessage> + 'static) -> Self {
        Self::Stream(messages.map(Ok).boxed_local())
    }
    /// One that may fail.
    pub fn try_stream(messages: impl Stream<Item = Result<SDKUserMessage>> + 'static) -> Self {
        Self::Stream(messages.boxed_local())
    }
    /// An iterable that never gives anything: a query for its control methods, until it is closed.
    pub fn never() -> Self {
        Self::Never
    }
}
impl From<&str> for Prompt {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}
impl From<String> for Prompt {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

/// The argument of [`query`].
pub struct QueryParams {
    pub prompt: Prompt,
    pub options: Options,
}

/// `SDKControlInterruptResponse`.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InterruptReceipt {
    /// The uuids of the user messages that will still run.
    pub still_queued: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<Vec<String>>,
}

/// The second argument of [`Query::read_file`].
#[derive(Clone, Debug, Default)]
pub struct ReadFileOptions {
    pub max_bytes: Option<i64>,
    /// `utf-8` or `base64`.
    pub encoding: Option<String>,
}

fn absent<T: Clone>(name: &str) -> Promise<Result<T>> {
    Promise::resolved(Err(Error::type_error(format!("query.{name} is not a function"))))
}

/// `Query`, used as `Rc<dyn Query>`.
///
/// Every method acts at once and gives a promise that may be dropped. The control methods ask the CLI and settle with its
/// answer, however long that takes (there is no deadline); they fail with the error the query ends with, or
/// `Query closed before response received`. An answer given as `Value` is the CLI's JSON, `Null` when it gave none.
///
/// Every method has a default that fails as a missing one does (`query.setModel is not a function`), so that a test's
/// stand-in implements only what it needs.
pub trait Query {
    /// `next()`: the next message, `None` at the end; what the query fails with comes once, in place of the end.
    /// `while let Some(message) = query.next().await? { … }` is `for await`, but a `break` out of it needs `return_()`.
    fn next(&self) -> Promise<Result<Option<SDKMessage>>> {
        absent("next")
    }
    /// `return()`: closes the query, and settles once the process is gone (or has had 2 s).
    fn return_(&self) -> Promise<Result<()>> {
        absent("return")
    }
    /// `throw(error)`: as `return_`, but fails with `error`.
    fn throw(&self, _error: Error) -> Promise<Result<()>> {
        absent("throw")
    }
    /// `close()`: ends the query and its process. Messages already there can still be read.
    fn close(&self) {}

    /// Ends the turn at hand. `None` from a CLI that sends no receipt.
    fn interrupt(&self) -> Promise<Result<Option<InterruptReceipt>>> {
        absent("interrupt")
    }
    fn set_permission_mode(&self, _mode: PermissionMode) -> Promise<Result<()>> {
        absent("setPermissionMode")
    }
    /// `mode`: `default`, `auto`, or `None` to clear it. Gives `{ warning? }`.
    fn set_mcp_permission_mode_override(&self, _server_name: &str, _mode: Option<&str>) -> Promise<Result<Value>> {
        absent("setMcpPermissionModeOverride")
    }
    /// `None` is the default model.
    fn set_model(&self, _model: Option<&str>) -> Promise<Result<()>> {
        absent("setModel")
    }
    /// `None` is no limit.
    fn set_max_thinking_tokens(&self, _max_thinking_tokens: Option<i64>, _thinking_display: Option<&str>) -> Promise<Result<()>> {
        absent("setMaxThinkingTokens")
    }
    /// Sets keys of the flag settings (`{ effortLevel }`); `null` takes one away.
    fn apply_flag_settings(&self, _settings: Value) -> Promise<Result<()>> {
        absent("applyFlagSettings")
    }
    /// `source`: `localSettings` or `userSettings`.
    fn update_settings(&self, _source: &str, _settings: Value) -> Promise<Result<()>> {
        absent("updateSettings")
    }
    /// `SDKControlInitializeResponse`: the answer to the `initialize` every query begins with; asks nothing.
    fn initialization_result(&self) -> Promise<Result<Value>> {
        absent("initializationResult")
    }
    /// Sends `initialize` again; `initialization_result` keeps the first answer.
    fn reinitialize(&self) -> Promise<Result<Value>> {
        absent("reinitialize")
    }
    /// `commands` of the initialization result, a `SlashCommand[]`.
    fn supported_commands(&self) -> Promise<Result<Value>> {
        absent("supportedCommands")
    }
    /// `models` of the initialization result, a `ModelInfo[]`.
    fn supported_models(&self) -> Promise<Result<Value>> {
        absent("supportedModels")
    }
    /// `agents` of the initialization result, an `AgentInfo[]`.
    fn supported_agents(&self) -> Promise<Result<Value>> {
        absent("supportedAgents")
    }
    /// `account` of the initialization result, an `AccountInfo`.
    fn account_info(&self) -> Promise<Result<Value>> {
        absent("accountInfo")
    }
    /// `McpServerStatus[]`.
    fn mcp_server_status(&self) -> Promise<Result<Value>> {
        absent("mcpServerStatus")
    }
    /// `getContextUsage({ detail })`, `detail` being `summary` or `full`.
    fn get_context_usage(&self, _detail: Option<&str>) -> Promise<Result<Value>> {
        absent("getContextUsage")
    }
    /// `usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET({ skipBehaviors })`.
    fn usage_experimental(&self, _skip_behaviors: bool) -> Promise<Result<Value>> {
        absent("usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET")
    }
    /// A file as the CLI sees it (`{ contents, … }`); `None` for any failure.
    fn read_file(&self, _path: &str, _options: ReadFileOptions) -> Promise<Result<Option<Value>>> {
        absent("readFile")
    }
    fn reload_plugins(&self, _hold_on_cache_impact: bool) -> Promise<Result<Value>> {
        absent("reloadPlugins")
    }
    fn reload_skills(&self) -> Promise<Result<Value>> {
        absent("reloadSkills")
    }
    fn reload_output_styles(&self) -> Promise<Result<Value>> {
        absent("reloadOutputStyles")
    }
    /// Files back to where they were at that user message. Needs `enable_file_checkpointing`.
    fn rewind_files(&self, _user_message_id: &str, _dry_run: Option<bool>) -> Promise<Result<Value>> {
        absent("rewindFiles")
    }
    /// Counts the file, as of `mtime`, as read by the model.
    fn seed_read_state(&self, _path: &str, _mtime: f64) -> Promise<Result<()>> {
        absent("seedReadState")
    }
    fn reconnect_mcp_server(&self, _server_name: &str) -> Promise<Result<()>> {
        absent("reconnectMcpServer")
    }
    fn toggle_mcp_server(&self, _server_name: &str, _enabled: bool) -> Promise<Result<()>> {
        absent("toggleMcpServer")
    }
    /// Replaces the servers added so. An SDK server whose name stays is kept, not replaced. Gives `McpSetServersResult`.
    fn set_mcp_servers(&self, _servers: IndexMap<String, McpServerConfig>) -> Promise<Result<Value>> {
        absent("setMcpServers")
    }
    /// Sends these messages too, then closes stdin as the end of a prompt stream does.
    fn stream_input(&self, _messages: LocalBoxStream<'static, Result<SDKUserMessage>>) -> Promise<Result<()>> {
        absent("streamInput")
    }
    fn stop_task(&self, _task_id: &str) -> Promise<Result<()>> {
        absent("stopTask")
    }
    /// Sends the running tools (or that one) to the background; whether it did.
    fn background_tasks(&self, _tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        absent("backgroundTasks")
    }
}

/// `query({ prompt, options })`: starts a CLI and gives its conversation. It runs at once, read or not, until its process
/// ends or it is closed or aborted; dropping the `Query` does not end it.
///
/// `Err` is what the SDK throws at once: options that exclude each other, a spawn that throws, a text `prompt` with
/// `abort_controller` already aborted. Every other failure comes from `next()`.
pub fn query(QueryParams { prompt, options }: QueryParams) -> Result<Rc<dyn Query>> {
    launch::check(&options)?;
    let launch = launch::launch(&options)?;
    launch::warn(&options);
    let controller = options.abort_controller.clone().unwrap_or_default();
    let forwarded = AbortController::new();
    let start = SpawnOptions { command: launch.command, args: launch.args, cwd: options.cwd.clone(), env: launch.env, signal: forwarded.signal() };
    let mut program = Program { path: launch.path, script: launch.script, stderr_tail: None };
    let process: Rc<dyn SpawnedProcess> = match &options.spawn_claude_code_process {
        Some(spawn) => spawn(start)?,
        None => {
            let local = LocalProcess::spawn(start, options.stderr.clone())?;
            let of = local.clone();
            program.stderr_tail = Some(Box::new(move || of.stderr_tail()));
            local
        }
    };
    let transport = ProcessTransport::new(process, program, controller.signal(), forwarded);
    let (hooks, hook_callbacks) = launch::hooks(&options);
    let core = Rc::new(Core {
        bridges: Bridges::new(transport.clone()),
        transport,
        controller,
        initialize: Initialize::new(&options, hooks),
        answers_for: options.can_use_tool.is_some() || options.on_user_dialog.is_some() || options.on_elicitation.is_some() || options.hooks.as_ref().is_some_and(|h| !h.is_empty()),
        can_use_tool: options.can_use_tool,
        on_user_dialog: options.on_user_dialog,
        on_elicitation: options.on_elicitation,
        hook_callbacks,
        initialized: RefCell::new(None),
        pending: RefCell::default(),
        in_flight: RefCell::default(),
        messages: RefCell::default(),
        readers: RefCell::default(),
        end: RefCell::new(None),
        ended: Deferred::new(),
        first_result: Deferred::new(),
        single_turn: matches!(prompt, Prompt::Text(_)),
        closed: Deferred::new(),
        over: Cell::new(false),
    });
    for (name, server) in options.mcp_servers.into_iter().flatten() {
        if let McpServerConfig::Sdk(server) = server {
            core.bridges.connect(&name, server);
        }
    }
    let me = core.clone();
    rt::spawn(async move { me.run().await }).detach();
    core.initialized.replace(Some(core.initialize()));
    match prompt {
        Prompt::Text(text) => core.transport.write_json(&serde_json::json!({
            "type": "user",
            "session_id": "",
            "message": { "role": "user", "content": [{ "type": "text", "text": text }] },
            "parent_tool_use_id": null,
        }))?,
        Prompt::Stream(messages) => {
            let (me, controller) = (core.clone(), core.controller.clone());
            rt::spawn(async move {
                if let Err(e) = me.pump(messages).await {
                    controller.abort_with(e);
                }
            })
            .detach();
        }
        Prompt::Never => {}
    }
    Ok(Rc::new(Handle(core)))
}

/// The answer to a request: `None` where the CLI gave no `response`.
type Answer = Option<Value>;

struct Core {
    transport: Rc<ProcessTransport>,
    controller: AbortController,
    bridges: Rc<Bridges>,
    initialize: Initialize,
    /// There are callbacks: the CLI needs its stdin until it has a result.
    answers_for: bool,
    can_use_tool: Option<CanUseTool>,
    on_user_dialog: Option<OnUserDialog>,
    on_elicitation: Option<OnElicitation>,
    hook_callbacks: Vec<HookCallback>,
    initialized: RefCell<Option<Promise<Result<Answer>>>>,
    /// Our requests the CLI has not answered, by id.
    pending: RefCell<IndexMap<String, Pending>>,
    /// The CLI's requests we have not answered, by id.
    in_flight: RefCell<IndexMap<String, AbortController>>,
    messages: RefCell<VecDeque<SDKMessage>>,
    /// The `next()`s that wait.
    readers: RefCell<VecDeque<Deferred<Result<Option<SDKMessage>>>>>,
    /// Nothing more comes; the error is for the next reader.
    end: RefCell<Option<Option<Error>>>,
    ended: Deferred<()>,
    first_result: Deferred<()>,
    single_turn: bool,
    /// `close()` was called.
    closed: Deferred<()>,
    /// Everything of it was let go.
    over: Cell<bool>,
}
struct Pending {
    subtype: String,
    answer: Deferred<Result<Answer>>,
}

impl Core {
    /// Reads the CLI's output to its end, and tells the readers how it ended.
    async fn run(self: Rc<Self>) {
        let output = rt::readline::create_interface(&self.transport.stdout);
        let mut lines = output.lines();
        // The text of the last message, if that was an error result.
        let mut error_result: Option<String> = None;
        let failed = self.transport.failed();
        let closed = self.closed.promise();
        let read = async {
            loop {
                let line = tokio::select! {
                    biased;
                    _ = closed.clone() => return Ok(()),
                    _ = failed.clone() => break,
                    line = lines.next() => match line {
                        Some(line) => line?,
                        None => break,
                    },
                };
                if let Some(message) = self.take(&line, &mut error_result)? {
                    self.deliver(message);
                }
                // Lines that came together are still taken one at a time, as a `for await` takes them: a reader that
                // waits has each message before the request on the next line is asked of the callbacks.
                rt::promise::after_microtasks(1).await;
            }
            tokio::select! {
                biased;
                _ = closed.clone() => Ok(()),
                outcome = self.transport.outcome() => outcome,
            }
        };
        let mut result = read.await;
        // The CLI says what went wrong before it exits for it.
        if let (Err(e), Some(text)) = (&result, error_result) {
            let class = e.prop("errorClass").and_then(Value::as_str);
            if class.is_some_and(|c| c != "aborted") {
                let error = Error::new(format!("Claude Code returned an error result: {text}"));
                result = Err(classed(error, "Claude Code returned an error result", "error_result"));
            }
        }
        output.close();
        // Nobody reads on; what still comes is let through.
        self.transport.stdout.on_error(|_| {});
        self.transport.stdout.resume();
        self.let_go(result.clone().err());
        let _ = rt::time::timeout(GRACE_MS, self.transport.gone()).await;
        *self.end.borrow_mut() = Some(None);
        let mut error = result.err();
        for reader in self.readers.take() {
            reader.resolve(error.take().map_or(Ok(None), Err));
        }
        if error.is_some() {
            *self.end.borrow_mut() = Some(error);
        }
        self.ended.resolve(());
    }
    fn deliver(&self, message: SDKMessage) {
        let reader = self.readers.borrow_mut().pop_front();
        match reader {
            Some(reader) => {
                reader.resolve(Ok(Some(message)));
            }
            None => self.messages.borrow_mut().push_back(message),
        }
    }
    /// One line of output: the message in it, if it is one for the reader.
    fn take(self: &Rc<Self>, line: &str, error_result: &mut Option<String>) -> Result<Option<SDKMessage>> {
        let Ok(message) = json::parse(line) else { return Ok(None) };
        if message.is_null() {
            return Err(unreadable(Some(&message), "type"));
        }
        match json::get_str(&message, &["type"]).unwrap_or_default() {
            "keep_alive" | "transcript_mirror" => return Ok(None),
            "control_response" => {
                let response = message.get("response").filter(|r| !r.is_null()).ok_or_else(|| unreadable(message.get("response"), "request_id"))?;
                self.answered(response);
                return Ok(None);
            }
            "control_request" => {
                self.asked(message);
                return Ok(None);
            }
            "control_cancel_request" => {
                let of = message.get("request_id").map(json::string).unwrap_or_default();
                let controller = self.in_flight.borrow().get(&of).cloned();
                if let Some(controller) = controller {
                    controller.abort();
                }
                return Ok(None);
            }
            "result" => {
                *error_result = error_text(&message)?;
                self.first_result.resolve(());
                if self.single_turn {
                    self.transport.end_input();
                }
            }
            "system" if json::get_str(&message, &["subtype"]) == Some("session_state_changed") => {}
            _ => *error_result = None,
        }
        Ok(Some(message.into()))
    }
    /// Takes leave of the CLI and of everyone who waits on it.
    fn let_go(&self, error: Option<Error>) {
        if self.over.replace(true) {
            return;
        }
        self.transport.close();
        for controller in self.in_flight.take().into_values() {
            controller.abort();
        }
        let error = error.unwrap_or_else(|| Error::new("Query closed before response received"));
        for pending in self.pending.take().into_values() {
            pending.answer.resolve(Err(error.clone()));
        }
        self.bridges.close();
        self.first_result.resolve(());
    }
    fn close(&self) {
        if self.closed.is_settled() {
            return;
        }
        self.closed.resolve(());
        self.let_go(None);
    }

    /// Asks the CLI something: the request goes out at once.
    fn request(&self, request: Value) -> Promise<Result<Answer>> {
        let id: String = rt::crypto::random_uuid().replace('-', "").chars().take(13).collect();
        let answer = Deferred::new();
        let subtype = json::get_str(&request, &["subtype"]).unwrap_or_default().to_string();
        self.pending.borrow_mut().insert(id.clone(), Pending { subtype, answer: answer.clone() });
        let frame = serde_json::json!({ "request_id": id, "type": "control_request", "request": request });
        if let Err(e) = self.transport.write_json(&frame) {
            self.pending.borrow_mut().shift_remove(&id);
            answer.resolve(Err(e));
        }
        answer.promise()
    }
    fn initialize(&self) -> Promise<Result<Answer>> {
        self.request(self.initialize.request(&self.bridges))
    }
    /// The answer to the first `initialize`.
    fn initialized(&self) -> Promise<Result<Answer>> {
        self.initialized.borrow().clone().unwrap_or_else(|| Deferred::new().promise())
    }
    fn answered(self: &Rc<Self>, response: &Value) {
        let id = response.get("request_id").map(json::string).unwrap_or_default();
        let pending = self.pending.borrow_mut().shift_remove(&id);
        let Some(Pending { subtype, answer }) = pending else { return };
        if json::get_str(response, &["subtype"]) != Some("success") {
            let error = Error::new(response.get("error").filter(|e| json::truthy(e)).map(json::string).unwrap_or_default());
            answer.resolve(Err(classed(error, &format!("Claude Code control request failed ({subtype})"), "control_request_failed")));
            return;
        }
        // A CLI that is taken up again asks anew what was not answered yet.
        for waiting in ["pending_permission_requests", "pending_user_dialog_requests"] {
            for request in json::get_array(response, &[waiting]).into_iter().flatten() {
                self.asked(request.clone());
            }
        }
        answer.resolve(Ok(response.get("response").cloned()));
    }

    /// A request of the CLI: answers it when the answer is there.
    fn asked(self: &Rc<Self>, frame: Value) {
        let id = frame.get("request_id").cloned();
        let key = id.as_ref().map(json::string).unwrap_or_default();
        let controller = AbortController::new();
        if self.in_flight.borrow().contains_key(&key) {
            return;
        }
        self.in_flight.borrow_mut().insert(key.clone(), controller.clone());
        let me = self.clone();
        rt::spawn(async move {
            let answer = me.answer(&key, frame.get("request"), &controller).await;
            me.in_flight.borrow_mut().shift_remove(&key);
            // As many turns of the loop as the SDK takes to write a callback's answer: an `interrupt()` within them goes out first.
            rt::promise::after_microtasks(2).await;
            let mut response = Map::new();
            let mut put = |key: &str, value: Option<Value>| {
                if let Some(value) = value {
                    response.insert(key.into(), value);
                }
            };
            match answer {
                Ok(None) => return,
                Ok(Some(answer)) => {
                    put("subtype", Some("success".into()));
                    put("request_id", id);
                    put("response", Some(answer));
                }
                Err(e) => {
                    put("subtype", Some("error".into()));
                    put("request_id", id);
                    put("error", Some(e.message().into()));
                }
            }
            // A query that ended meanwhile has nobody to tell.
            let _ = me.transport.write_json(&serde_json::json!({ "type": "control_response", "response": response }));
        })
        .detach();
    }
    /// What to answer a request with; `None`: nothing.
    async fn answer(&self, id: &str, request: Option<&Value>, controller: &AbortController) -> Result<Option<Value>> {
        let Some(request) = request.filter(|r| !r.is_null()) else { return Err(unreadable(request, "subtype")) };
        let signal = controller.signal();
        let text = |key: &str| request.get(key).and_then(Value::as_str).map(String::from);
        let dialog = || DialogOptions { signal: signal.clone(), request_id: id.into() };
        match json::get_str(request, &["subtype"]).unwrap_or_default() {
            "can_use_tool" => {
                let ask = self.can_use_tool.as_ref().ok_or_else(|| Error::new("canUseTool callback is not provided."))?;
                let options = CanUseToolOptions {
                    signal: signal.clone(),
                    suggestions: typed(request, "permission_suggestions"),
                    blocked_path: text("blocked_path"),
                    mcp_server: typed(request, "mcp_server"),
                    decision_reason: text("decision_reason"),
                    title: text("title"),
                    display_name: text("display_name"),
                    description: text("description"),
                    default_to_no: json::get_bool(request, &["default_to_no"]),
                    suppress_always_allow_rule: json::get_bool(request, &["suppress_always_allow_rule"]),
                    tool_use_id: text("tool_use_id").unwrap_or_default(),
                    agent_id: text("agent_id"),
                    request_id: id.into(),
                    matched_ask_rule: typed(request, "matched_ask_rule"),
                };
                let input = request.get("input").cloned().unwrap_or_default();
                let Some(result) = ask(text("tool_name").unwrap_or_default(), input, options).await? else { return Ok(None) };
                let mut answer = json::to_value(&result);
                if let (Value::Object(answer), Some(tool)) = (&mut answer, request.get("tool_use_id")) {
                    answer.insert("toolUseID".into(), tool.clone());
                }
                Ok(Some(answer))
            }
            "hook_callback" => {
                let of = text("callback_id").unwrap_or_default();
                let number = of.strip_prefix("hook_").and_then(|n| n.parse::<usize>().ok());
                let hook = number.and_then(|n| self.hook_callbacks.get(n)).ok_or_else(|| Error::new(format!("No hook callback found for ID: {of}")))?;
                let input = request.get("input").cloned().unwrap_or_default();
                hook(input, text("tool_use_id"), HookCallbackOptions { signal: signal.clone() }).await.map(Some)
            }
            "request_user_dialog" => match &self.on_user_dialog {
                Some(ask) => Ok(ask(read::<UserDialogRequest>(request), dialog()).await?.map(|r| json::to_value(&r))),
                None => Ok(None),
            },
            "elicitation" => match &self.on_elicitation {
                Some(ask) => ask(read::<ElicitationRequest>(request), dialog()).await.map(Some),
                None => Ok(Some(serde_json::json!({ "action": "decline" }))),
            },
            "mcp_message" => self.bridges.receive(request).await,
            other => Err(Error::new(format!("Unsupported control request subtype: {other}"))),
        }
    }

    /// Sends the messages as they come, then closes stdin.
    async fn pump(self: Rc<Self>, mut messages: LocalBoxStream<'static, Result<SDKUserMessage>>) -> Result<()> {
        let mut any = false;
        let ended = self.ended.promise();
        loop {
            let message = tokio::select! {
                biased;
                message = messages.next() => message,
                () = ended.clone() => {
                    // A message that still comes fails; the query is not kept for it.
                    drop(self);
                    return match messages.next().await {
                        Some(message) => message.and_then(|_| Err(unready())),
                        None => Ok(()),
                    };
                }
            };
            // Not before `query()` has returned.
            rt::promise::tick().await;
            let Some(message) = message.transpose()? else { break };
            if self.controller.signal().aborted() {
                break;
            }
            self.transport.write_json(&message)?;
            any = true;
        }
        if any && (self.answers_for || !self.bridges.is_empty()) {
            self.first_result.promise().await;
        }
        self.transport.end_input();
        Ok(())
    }
}

/// A field the CLI sends as `T`; `None` if it is not there, or is something else.
fn typed<T: DeserializeOwned>(request: &Value, key: &str) -> Option<T> {
    request.get(key).and_then(|v| json::from_ref(v).ok())
}
fn read<T: DeserializeOwned + Default>(request: &Value) -> T {
    json::from_ref(request).unwrap_or_default()
}

/// What an error result says went wrong.
fn error_text(result: &Value) -> Result<Option<String>> {
    if !json::truthy_opt(result.get("is_error")) {
        return Ok(None);
    }
    let text = if json::get_str(result, &["subtype"]) == Some("success") {
        result.get("result").filter(|r| json::truthy(r)).map(json::string)
    } else {
        let errors = result.get("errors").filter(|e| !e.is_null()).ok_or_else(|| unreadable(result.get("errors"), "map"))?;
        let errors: Vec<String> = errors.as_array().into_iter().flatten().map(|e| str16::trim(&json::string(e)).to_string()).filter(|e| !e.is_empty()).collect();
        Some(errors.join("; "))
    };
    Ok(text.filter(|t| !t.is_empty()))
}

/// A request without a field that is `None`.
fn request(subtype: &str, fields: &[(&str, Option<Value>)]) -> Value {
    let given = fields.iter().filter_map(|(key, value)| Some(((*key).to_string(), value.clone()?)));
    Value::Object(std::iter::once(("subtype".to_string(), Value::from(subtype))).chain(given).collect())
}

/// What `query()` gives.
struct Handle(Rc<Core>);
impl Handle {
    /// `request(…).then(pick)`.
    fn ask<T: Clone + 'static>(&self, body: Value, pick: impl FnOnce(Answer) -> Result<T> + 'static) -> Promise<Result<T>> {
        let answer = self.0.request(body);
        rt::spawn(async move { pick(answer.await?) })
    }
    fn tell(&self, body: Value) -> Promise<Result<()>> {
        self.ask(body, |_| Ok(()))
    }
    fn json(&self, body: Value) -> Promise<Result<Value>> {
        self.ask(body, |answer| Ok(answer.unwrap_or_default()))
    }
    fn of_init(&self, key: &'static str) -> Promise<Result<Value>> {
        let answer = self.0.initialized();
        rt::spawn(async move {
            match answer.await? {
                Some(Value::Null) | None if key == "commands" => {
                    Err(Error::type_error("Cannot destructure property 'commands' of '(intermediate value)' as it is undefined."))
                }
                answer => field(answer, key).map(Option::unwrap_or_default),
            }
        })
    }
    fn leave<T: Clone + 'static>(&self, then: impl Future<Output = T> + 'static) -> Promise<T> {
        let core = self.0.clone();
        core.close();
        rt::spawn(async move {
            core.ended.promise().await;
            core.messages.borrow_mut().clear();
            core.end.replace(Some(None));
            then.await
        })
    }
}
/// `answer.key`.
fn field(answer: Answer, key: &str) -> Result<Option<Value>> {
    match answer {
        Some(answer) if !answer.is_null() => Ok(answer.get(key).cloned()),
        answer => Err(unreadable(answer.as_ref(), key)),
    }
}
fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    Some(value?.as_array()?.iter().filter_map(|v| v.as_str().map(String::from)).collect())
}

impl Query for Handle {
    fn next(&self) -> Promise<Result<Option<SDKMessage>>> {
        let core = &self.0;
        let message = core.messages.borrow_mut().pop_front();
        if let Some(message) = message {
            return Promise::resolved(Ok(Some(message)));
        }
        if let Some(error) = core.end.borrow_mut().as_mut() {
            return Promise::resolved(error.take().map_or(Ok(None), Err));
        }
        let reader = Deferred::new();
        core.readers.borrow_mut().push_back(reader.clone());
        reader.promise()
    }
    fn return_(&self) -> Promise<Result<()>> {
        self.leave(async { Ok(()) })
    }
    fn throw(&self, error: Error) -> Promise<Result<()>> {
        self.leave(async { Err(error) })
    }
    fn close(&self) {
        self.0.close();
    }

    fn interrupt(&self) -> Promise<Result<Option<InterruptReceipt>>> {
        self.ask(request("interrupt", &[]), |answer| {
            let Some(answer) = answer else { return Ok(None) };
            let still_queued = strings(answer.get("still_queued"));
            Ok(still_queued.map(|still_queued| InterruptReceipt { still_queued, cancelled: strings(answer.get("cancelled")) }))
        })
    }
    fn set_permission_mode(&self, mode: PermissionMode) -> Promise<Result<()>> {
        self.tell(request("set_permission_mode", &[("mode", Some(mode.as_str().into()))]))
    }
    fn set_mcp_permission_mode_override(&self, server_name: &str, mode: Option<&str>) -> Promise<Result<Value>> {
        let body = request("set_mcp_permission_mode_override", &[("serverName", Some(server_name.into())), ("mode", Some(mode.into()))]);
        self.ask(body, |answer| Ok(answer.filter(|a| !a.is_null()).unwrap_or_else(|| Value::Object(Map::new()))))
    }
    fn set_model(&self, model: Option<&str>) -> Promise<Result<()>> {
        self.tell(request("set_model", &[("model", model.map(Value::from))]))
    }
    fn set_max_thinking_tokens(&self, max_thinking_tokens: Option<i64>, thinking_display: Option<&str>) -> Promise<Result<()>> {
        let fields = [("max_thinking_tokens", Some(max_thinking_tokens.into())), ("thinking_display", thinking_display.map(Value::from))];
        self.tell(request("set_max_thinking_tokens", &fields))
    }
    fn apply_flag_settings(&self, settings: Value) -> Promise<Result<()>> {
        self.tell(request("apply_flag_settings", &[("settings", Some(settings))]))
    }
    fn update_settings(&self, source: &str, settings: Value) -> Promise<Result<()>> {
        self.tell(request("update_settings", &[("source", Some(source.into())), ("settings", Some(settings))]))
    }
    fn initialization_result(&self) -> Promise<Result<Value>> {
        let answer = self.0.initialized();
        rt::spawn(async move { Ok(answer.await?.unwrap_or_default()) })
    }
    fn reinitialize(&self) -> Promise<Result<Value>> {
        let answer = self.0.initialize();
        rt::spawn(async move { Ok(answer.await?.unwrap_or_default()) })
    }
    fn supported_commands(&self) -> Promise<Result<Value>> {
        self.of_init("commands")
    }
    fn supported_models(&self) -> Promise<Result<Value>> {
        self.of_init("models")
    }
    fn supported_agents(&self) -> Promise<Result<Value>> {
        self.of_init("agents")
    }
    fn account_info(&self) -> Promise<Result<Value>> {
        self.of_init("account")
    }
    fn mcp_server_status(&self) -> Promise<Result<Value>> {
        self.ask(request("mcp_status", &[]), |answer| field(answer, "mcpServers").map(Option::unwrap_or_default))
    }
    fn get_context_usage(&self, detail: Option<&str>) -> Promise<Result<Value>> {
        self.json(request("get_context_usage", &[("detail", detail.map(Value::from))]))
    }
    fn usage_experimental(&self, skip_behaviors: bool) -> Promise<Result<Value>> {
        self.json(request("get_usage", &[("skip_behaviors", skip_behaviors.then_some(Value::Bool(true)))]))
    }
    fn read_file(&self, path: &str, options: ReadFileOptions) -> Promise<Result<Option<Value>>> {
        let fields = [("path", Some(path.into())), ("max_bytes", options.max_bytes.map(Value::from)), ("encoding", options.encoding.map(Value::from))];
        let answer = self.0.request(request("read_file", &fields));
        rt::spawn(async move { Ok(answer.await.ok().flatten().filter(|a| !a.is_null())) })
    }
    fn reload_plugins(&self, hold_on_cache_impact: bool) -> Promise<Result<Value>> {
        self.json(request("reload_plugins", &[("hold_on_cache_impact", hold_on_cache_impact.then_some(Value::Bool(true)))]))
    }
    fn reload_skills(&self) -> Promise<Result<Value>> {
        self.json(request("reload_skills", &[]))
    }
    fn reload_output_styles(&self) -> Promise<Result<Value>> {
        self.json(request("reload_output_styles", &[]))
    }
    fn rewind_files(&self, user_message_id: &str, dry_run: Option<bool>) -> Promise<Result<Value>> {
        self.json(request("rewind_files", &[("user_message_id", Some(user_message_id.into())), ("dry_run", dry_run.map(Value::from))]))
    }
    fn seed_read_state(&self, path: &str, mtime: f64) -> Promise<Result<()>> {
        self.tell(request("seed_read_state", &[("path", Some(path.into())), ("mtime", Some(json::number(mtime)))]))
    }
    fn reconnect_mcp_server(&self, server_name: &str) -> Promise<Result<()>> {
        self.tell(request("mcp_reconnect", &[("serverName", Some(server_name.into()))]))
    }
    fn toggle_mcp_server(&self, server_name: &str, enabled: bool) -> Promise<Result<()>> {
        self.tell(request("mcp_toggle", &[("serverName", Some(server_name.into())), ("enabled", Some(enabled.into()))]))
    }
    fn set_mcp_servers(&self, servers: IndexMap<String, McpServerConfig>) -> Promise<Result<Value>> {
        let bridges = &self.0.bridges;
        let mut all = Map::new();
        let mut of_sdk = vec![];
        for (name, server) in servers {
            match server {
                McpServerConfig::Process(config) => {
                    all.insert(name, config);
                }
                McpServerConfig::Sdk(server) => of_sdk.push((name, server)),
            }
        }
        bridges.retain(|name| of_sdk.iter().any(|(kept, _)| kept == name));
        for (name, server) in &of_sdk {
            if !bridges.has(name) {
                bridges.connect(name, server.clone());
            }
        }
        for (name, server) in of_sdk {
            let timeout = bridges.timeouts().into_iter().find(|(of, _)| *of == name).map(|(_, t)| t);
            let timeout = if bridges.has(&name) { timeout } else { server.timeout };
            let mut entry = Map::from_iter([("type".to_string(), Value::from("sdk")), ("name".to_string(), name.as_str().into())]);
            if let Some(timeout) = timeout {
                entry.insert("timeout".into(), timeout.into());
            }
            all.insert(name, entry.into());
        }
        self.json(request("mcp_set_servers", &[("servers", Some(all.into()))]))
    }
    fn stream_input(&self, messages: LocalBoxStream<'static, Result<SDKUserMessage>>) -> Promise<Result<()>> {
        let core = self.0.clone();
        rt::spawn(async move { core.pump(messages).await })
    }
    fn stop_task(&self, task_id: &str) -> Promise<Result<()>> {
        self.tell(request("stop_task", &[("task_id", Some(task_id.into()))]))
    }
    fn background_tasks(&self, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        self.ask(request("background_tasks", &[("tool_use_id", tool_use_id.map(Value::from))]), |answer| {
            Ok(field(answer, "backgrounded")?.is_none_or(|b| b.is_null() || json::truthy(&b)))
        })
    }
}
