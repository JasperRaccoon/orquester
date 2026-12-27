//! Running queries: the scenarios of `tests/oracle/query.mjs`, played on this crate and compared with what the SDK did.
use crate::golden_test::{golden, list, problem};
use crate::testing::FakeCli;
use crate::*;
use futures::StreamExt;
use futures::stream;
use indexmap::IndexMap;
use mcp_sdk::shared::transport::{Transport, TransportSendOptions};
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Map, Value};
use rt::process::Signal;
use rt::promise::{Deferred, Promise};
use rt::{Error, LocalBoxFuture, Result};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// What the `$fn`s of recorded options do.
pub(crate) trait Callbacks {
    /// `name(...args, { signal })`; the options without their signal are the last of `args`.
    fn call(&self, name: &str, args: Vec<Value>, signal: AbortSignal) -> LocalBoxFuture<'static, Result<Value>>;
    fn connect(&self, name: &str, transport: Rc<dyn Transport>) -> LocalBoxFuture<'static, Result<()>>;
}
struct Instance(String, Rc<dyn Callbacks>);
impl SdkMcpInstance for Instance {
    fn connect(self: Rc<Self>, transport: Rc<dyn Transport>) -> LocalBoxFuture<'static, Result<()>> {
        self.1.connect(&self.0, transport)
    }
}
fn servers(given: &Value, callbacks: &Rc<dyn Callbacks>) -> IndexMap<String, McpServerConfig> {
    let one = |config: &Value| match json::get_str(config, &["instance"]) {
        Some(name) => McpServerConfig::Sdk(McpSdkServerConfigWithInstance {
            name: config["name"].as_str().unwrap().into(),
            timeout: json::get_int(config, &["timeout"]),
            instance: Rc::new(Instance(name.into(), callbacks.clone())),
        }),
        None => McpServerConfig::Process(config.clone()),
    };
    given.as_object().unwrap().iter().map(|(name, config)| (name.clone(), one(config))).collect()
}
/// The options a generator wrote down, with `callbacks` in place of the `$fn`s.
pub(crate) fn real(given: &Value, callbacks: Rc<dyn Callbacks>) -> Options {
    let mut options: Options = json::from_ref(given).unwrap();
    let c = callbacks.clone();
    options.can_use_tool = given.get("canUseTool").map(|_| {
        can_use_tool(move |name, input, options| {
            let (signal, options) = (options.signal.clone(), json::to_value(&options));
            let answer = c.call("canUseTool", vec![name.into(), input, options], signal);
            async move { answer.await.map(|r| json::from_value(r).unwrap()) }
        })
    });
    let c = callbacks.clone();
    options.on_user_dialog = given.get("onUserDialog").map(|_| {
        on_user_dialog(move |request, DialogOptions { signal, request_id }| {
            let answer = c.call("onUserDialog", vec![json::to_value(&request), json!({ "requestId": request_id })], signal);
            async move { answer.await.map(|r| json::from_value(r).unwrap()) }
        })
    });
    let c = callbacks.clone();
    options.on_elicitation = given.get("onElicitation").map(|_| {
        on_elicitation(move |request, DialogOptions { signal, request_id }| c.call("onElicitation", vec![json::to_value(&request), json!({ "requestId": request_id })], signal))
    });
    options.stderr = given.get("stderr").map(|_| Rc::new(|_: &str| {}) as Rc<_>);
    let mut number = 0;
    let mut hook = || {
        let (c, name) = (callbacks.clone(), format!("hook_{number}"));
        number += 1;
        hook_callback(move |input, id, o| c.call(&name, vec![input, id.into(), json!({})], o.signal))
    };
    options.hooks = given.get("hooks").map(|hooks| {
        let mut matcher = |m: &Value| HookCallbackMatcher {
            matcher: json::get_str(m, &["matcher"]).map(String::from),
            hooks: list(&m["hooks"]).iter().map(|_| hook()).collect(),
            timeout: json::get_int(m, &["timeout"]),
        };
        hooks.as_object().unwrap().iter().map(|(event, m)| (HookEvent::parse(event).unwrap(), list(m).iter().map(&mut matcher).collect())).collect()
    });
    options.mcp_servers = given.get("mcpServers").map(|given| servers(given, &callbacks));
    options
}

#[derive(Default)]
struct Scene {
    log: RefCell<IndexMap<String, Vec<String>>>,
    step: RefCell<String>,
    since: Cell<f64>,
    ids: RefCell<HashMap<String, usize>>,
    asked: RefCell<HashMap<String, Value>>,
    gates: RefCell<Vec<Deferred<()>>>,
    transports: RefCell<HashMap<String, Rc<dyn Transport>>>,
    connect: Map<String, Value>,
    answers: RefCell<HashMap<String, VecDeque<Value>>>,
    auto: HashMap<String, Value>,
    prompt: RefCell<VecDeque<Value>>,
    wake: RefCell<Deferred<()>>,
}
impl Scene {
    fn note(&self, channel: &str, what: &[Value]) {
        let late = ((now() - self.since.get()) / 100.0).round() / 10.0;
        let step = self.step.borrow();
        let at = if late > 0.0 { format!("{step}+{late}s") } else { step.clone() };
        let entry: Vec<Value> = std::iter::once(at.into()).chain(what.iter().cloned()).collect();
        self.log.borrow_mut().entry(channel.into()).or_default().push(json::stringify(&entry));
    }
    fn settled<T: Clone + 'static>(self: &Rc<Self>, channel: &'static str, label: &Value, promise: Promise<Result<T>>, show: impl Fn(T) -> Option<Value> + 'static) {
        let (me, label) = (self.clone(), label.clone());
        rt::spawn(async move {
            let settled = match promise.await {
                Ok(value) => show(value).filter(|v| !v.is_null()).map_or_else(|| json!({}), |v| json!({ "ok": v })),
                Err(e) => described(&e),
            };
            me.note(channel, &[label, settled]);
        })
        .detach();
    }
    fn settle(&self, cli: &FakeCli, frame: &Value, how: &Value) {
        let mut response = if let Some(ok) = how.get("ok") {
            json!({ "subtype": "success", "response": ok })
        } else if let Some(error) = how.get("fail") {
            json!({ "subtype": "error", "error": error })
        } else {
            how["raw"].clone()
        };
        response["request_id"] = frame["request_id"].clone();
        if let Some(beside) = how.get("beside") {
            json::spread(response.as_object_mut().unwrap(), beside);
        }
        cli.send(&json!({ "type": "control_response", "response": response }));
    }
    fn frame(&self, cli: &FakeCli, frame: &Value) {
        if frame["type"] != "control_request" {
            return self.note("stdin", std::slice::from_ref(frame));
        }
        let subtype = frame["request"]["subtype"].as_str().unwrap().to_string();
        self.asked.borrow_mut().insert(subtype.clone(), frame.clone());
        let id = frame["request_id"].as_str().unwrap().to_string();
        let known = self.ids.borrow().len() + 1;
        let number = *self.ids.borrow_mut().entry(id).or_insert(known);
        let mut shown = frame.clone();
        shown["request_id"] = format!("#{number}").into();
        self.note("stdin", &[shown]);
        let how = self.auto.get(&subtype).unwrap_or(&self.auto["*"]);
        if !how.is_null() {
            self.settle(cli, frame, how);
        }
    }
}
struct Played(Rc<Scene>);
impl Callbacks for Played {
    fn call(&self, name: &str, args: Vec<Value>, signal: AbortSignal) -> LocalBoxFuture<'static, Result<Value>> {
        let (me, name) = (self.0.clone(), name.to_string());
        Box::pin(async move {
            let mut said = vec![Value::from(name.as_str())];
            said.extend(args);
            if signal.aborted() {
                said.push("already aborted".into());
            }
            me.note("callback", &said);
            let (heard, of) = (me.clone(), format!("{name} aborted"));
            signal.on_abort(move |e| heard.note("callback", &[of.as_str().into(), format!("{}: {}", e.name(), e.message()).into()]));
            let how = me.answers.borrow_mut().get_mut(&name).and_then(VecDeque::pop_front).unwrap_or_else(|| json!({ "value": {} }));
            match json::get_str(&how, &["until"]) {
                Some("go") => {
                    let gate = Deferred::new();
                    me.gates.borrow_mut().push(gate.clone());
                    gate.promise().await;
                }
                Some(_) => {
                    signal.wait().await;
                }
                None => {}
            }
            match json::get_str(&how, &["throw"]) {
                Some(text) => Err(Error::new(text)),
                None => Ok(how["value"].clone()),
            }
        })
    }
    fn connect(&self, name: &str, transport: Rc<dyn Transport>) -> LocalBoxFuture<'static, Result<()>> {
        let me = self.0.clone();
        me.note("mcp", &[name.into(), "connect".into()]);
        me.transports.borrow_mut().insert(name.into(), transport.clone());
        let (heard, of) = (me.clone(), Value::from(name));
        transport.callbacks().set_onmessage(move |message, _| heard.note("mcp", &[of.clone(), "message".into(), message]));
        let (heard, of) = (me.clone(), Value::from(name));
        transport.callbacks().set_onclose(move || heard.note("mcp", &[of.clone(), "onclose".into()]));
        match me.connect.get(name).and_then(Value::as_str) {
            Some("fails") => Box::pin(async { Err(Error::new("no connect")) }),
            Some(_) => Box::pin(std::future::pending()),
            None => Box::pin(async { Ok(()) }),
        }
    }
}

/// Milliseconds on the paused clock.
fn now() -> f64 {
    thread_local!(static START: tokio::time::Instant = tokio::time::Instant::now());
    START.with(|s| tokio::time::Instant::now().saturating_duration_since(*s).as_secs_f64() * 1000.0)
}
fn described(e: &Error) -> Value {
    let mut problem = problem(e);
    if let Some(code) = e.code() {
        problem["error"]["code"] = code.into();
    }
    if e.is::<AbortError>() {
        problem["error"]["abort"] = true.into();
    }
    problem
}
fn failure(of: &Value) -> Error {
    let text = |key: &str| json::get_str(of, &[key]);
    let mut e = Error::named(text("name").unwrap_or("Error").to_string(), text("message").unwrap());
    for key in ["syscall", "errno"] {
        if let Some(value) = of.get(key) {
            e = e.with_prop(key, value.clone());
        }
    }
    match text("code") {
        Some(code) => e.with_code(code),
        None => e,
    }
}
fn signal(of: Option<&Value>) -> Option<Signal> {
    of.and_then(Value::as_str).and_then(Signal::from_name)
}

async fn play(scene: &Value) -> IndexMap<String, Vec<String>> {
    let object = |key: &str| scene.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
    let mut auto = HashMap::from([("initialize".to_string(), json!({ "ok": golden("query")["init"] })), ("*".to_string(), json!({ "ok": {} }))]);
    auto.extend(object("auto"));
    let me = Rc::new(Scene {
        step: RefCell::new("0".into()),
        since: Cell::new(now()),
        connect: object("connect"),
        answers: RefCell::new(object("answers").into_iter().map(|(k, v)| (k, list(&v).iter().cloned().collect())).collect()),
        auto,
        ..Scene::default()
    });
    let callbacks: Rc<dyn Callbacks> = Rc::new(Played(me.clone()));
    let mut given = json!({ "pathToClaudeCodeExecutable": "/x/claude", "env": {} });
    json::spread(given.as_object_mut().unwrap(), &Value::Object(object("options")));
    let mut options = real(&given, callbacks.clone());
    let controller = AbortController::new();
    let heard = me.clone();
    controller.signal().on_abort(move |e| heard.note("controller", &["aborted".into(), e.message().into()]));
    if scene.get("aborted").is_some() {
        controller.abort();
    }
    options.abort_controller = Some(controller.clone());
    let cli: Rc<RefCell<Option<Rc<FakeCli>>>> = Rc::default();
    let (started, heard, throws) = (cli.clone(), me.clone(), scene.get("spawnThrows").is_some());
    let on_frame = me.clone();
    let spawner = FakeCli::spawner(
        move |cli| {
            heard.note("process", &["spawned".into()]);
            let me = heard.clone();
            cli.options.signal.on_abort(move |_| me.note("process", &["signal aborted".into()]));
            let me = heard.clone();
            cli.on_kill.on(move |signal| me.note("process", &["kill".into(), signal.name().into()]));
            let me = heard.clone();
            cli.stdin_end.on(move |()| me.note("stdin", &["EOF".into()]));
            *started.borrow_mut() = Some(cli.clone());
        },
        move |cli, frame| on_frame.frame(cli, frame),
    );
    options.spawn_claude_code_process = Some(Rc::new(move |o| if throws { Err(Error::new("cannot spawn")) } else { spawner(o) }));

    let prompt = match scene.get("prompt") {
        Some(Value::String(text)) => Prompt::from(text.as_str()),
        given => {
            let items = given.and_then(|p| p.get("items")).map(|i| list(i).iter().map(|v| json!({ "value": v })).collect::<Vec<_>>());
            me.prompt.borrow_mut().extend(items.into_iter().flatten());
            match given.and_then(|p| json::get_str(p, &["then"])) {
                Some("end") => me.prompt.borrow_mut().push_back(json!({ "end": true })),
                Some("fail") => me.prompt.borrow_mut().push_back(json!({ "fail": "stream failed" })),
                _ => {}
            }
            Prompt::try_stream(stream::unfold(me.clone(), |me| async move {
                me.note("prompt", &["pull".into()]);
                loop {
                    let item = me.prompt.borrow_mut().pop_front();
                    let Some(item) = item else {
                        let wake = Deferred::new();
                        *me.wake.borrow_mut() = wake.clone();
                        wake.promise().await;
                        continue;
                    };
                    if let Some(text) = json::get_str(&item, &["fail"]) {
                        return Some((Err(Error::new(text)), me));
                    }
                    return item.get("value").map(|v| (Ok(v.clone().into()), me));
                }
            }))
        }
    };
    let push = |item: Value| {
        me.prompt.borrow_mut().push_back(item);
        let wake = me.wake.borrow().clone();
        wake.resolve(());
    };

    let q = match query(QueryParams { prompt, options }) {
        Ok(q) => q,
        Err(e) => {
            me.note("query", &[described(&e)]);
            rt::time::sleep(9000).await;
            return me.log.take();
        }
    };
    let cli = cli.borrow().clone().unwrap();
    for (number, step) in list(&scene["steps"]).iter().enumerate() {
        *me.step.borrow_mut() = (number + 1).to_string();
        me.since.set(now());
        let step = list(step);
        if step[0] == "wait" {
            rt::time::sleep(step[1].as_i64().unwrap()).await;
            continue;
        }
        let together: Vec<Vec<Value>> = if step[0] == "together" { step[1..].iter().map(|s| list(s).clone()).collect() } else { vec![step.clone()] };
        for op in together {
            let args = &op[1..];
            let label = args.first().cloned().unwrap_or_default();
            let word = |at: usize| args.get(at).and_then(Value::as_str);
            match op[0].as_str().unwrap() {
                "send" => args.iter().for_each(|frame| cli.send(frame)),
                "write" => cli.write(word(0).unwrap()),
                "bytes" => cli.write(args.iter().map(|b| b.as_u64().unwrap() as u8).collect::<Vec<_>>()),
                "settle" => {
                    let frame = me.asked.borrow()[word(0).unwrap()].clone();
                    me.settle(&cli, &frame, &args[1]);
                }
                "exit" => cli.exit(label.as_i64(), signal(args.get(1))),
                "exit-event" => cli.emit_exit(label.as_i64(), signal(args.get(1))),
                "exit-on-eof" => {
                    let (cli, ms, code) = (cli.clone(), label.as_i64().unwrap(), args[1].as_i64());
                    cli.clone().stdin_end.on(move |()| {
                        let cli = cli.clone();
                        rt::time::set_timeout(ms, move || cli.exit(code, None));
                    });
                }
                "stdout-end" => cli.end_stdout(),
                "stdout-fails" => cli.stdout().destroy_with(failure(&label)),
                "process-error" => cli.emit_error(failure(&label)),
                "set" => {
                    cli.set_exit(label["exitCode"].as_i64(), None);
                    cli.set_killed(label["killed"] == true);
                }
                "stdin-breaks" => cli.break_stdin(),
                "call" => call(&me, &q, &label, word(1).unwrap(), &args[2..]),
                "set-servers" => me.settled("calls", &label, q.set_mcp_servers(servers(&args[1], &callbacks)), Some),
                "stream-input" => {
                    let items: Vec<_> = args[1..].iter().map(|v| Ok(v.clone().into())).collect();
                    me.settled("calls", &label, q.stream_input(stream::iter(items).boxed_local()), |()| None);
                }
                "read" => {
                    let (me, q) = (me.clone(), q.clone());
                    rt::spawn(async move {
                        loop {
                            match q.next().await {
                                Ok(Some(message)) => me.note("messages", &["message".into(), message.into()]),
                                Ok(None) => return me.note("messages", &["done".into()]),
                                Err(e) => return me.note("messages", &[described(&e)]),
                            }
                        }
                    })
                    .detach();
                }
                "next" => me.settled("calls", &label, q.next(), |m| Some(m.map_or("done".into(), Value::from))),
                "return" => me.settled("calls", &label, q.return_(), |()| None),
                "throw" => me.settled("calls", &label, q.throw(Error::new("thrown in")), |()| None),
                "close" => q.close(),
                "abort" => match word(0) {
                    Some(reason) => controller.abort_with(Error::new(reason)),
                    None => controller.abort(),
                },
                "go" => me.gates.take().iter().for_each(|gate| {
                    gate.resolve(());
                }),
                "push" => push(json!({ "value": label })),
                "push-end" => push(json!({ "end": true })),
                "push-fail" => push(json!({ "fail": label })),
                "mcp-send" => {
                    let transport = me.transports.borrow()[word(0).unwrap()].clone();
                    let message = args[1].clone();
                    let sent = rt::spawn(async move { transport.send(message, TransportSendOptions::default()).await });
                    me.settled("mcp", &format!("{} sent", word(0).unwrap()).into(), sent, |()| None);
                }
                "mcp-close" => {
                    let transport = me.transports.borrow()[word(0).unwrap()].clone();
                    let closed = rt::spawn(async move { transport.close().await });
                    me.settled("mcp", &format!("{} closed", word(0).unwrap()).into(), closed, |()| None);
                }
                other => panic!("{other}"),
            }
        }
        rt::time::sleep(15).await;
    }
    *me.step.borrow_mut() = "end".into();
    me.since.set(now());
    q.close();
    cli.exit(Some(0), None);
    rt::time::sleep(15).await;
    // What is left of its timers.
    rt::time::sleep(20_000).await;
    me.log.take()
}

fn call(me: &Rc<Scene>, q: &Rc<dyn Query>, label: &Value, method: &str, args: &[Value]) {
    let text = |at: usize| args.get(at).and_then(Value::as_str);
    let of = |key: &str| args.last().and_then(|o| o.get(key));
    let flag = |key: &str| of(key) == Some(&Value::Bool(true));
    let json = |p: Promise<Result<Value>>| me.settled("calls", label, p, Some);
    let void = |p: Promise<Result<()>>| me.settled("calls", label, p, |()| None);
    match method {
        "interrupt" => me.settled("calls", label, q.interrupt(), |r| r.map(|r| json::to_value(&r))),
        "setPermissionMode" => void(q.set_permission_mode(PermissionMode::parse(text(0).unwrap()).unwrap())),
        "setMcpPermissionModeOverride" => json(q.set_mcp_permission_mode_override(text(0).unwrap(), text(1))),
        "setModel" => void(q.set_model(text(0))),
        "setMaxThinkingTokens" => void(q.set_max_thinking_tokens(args[0].as_i64(), text(1))),
        "applyFlagSettings" => void(q.apply_flag_settings(args[0].clone())),
        "updateSettings" => void(q.update_settings(text(0).unwrap(), args[1].clone())),
        "initializationResult" => json(q.initialization_result()),
        "reinitialize" => json(q.reinitialize()),
        "supportedCommands" => json(q.supported_commands()),
        "supportedModels" => json(q.supported_models()),
        "supportedAgents" => json(q.supported_agents()),
        "accountInfo" => json(q.account_info()),
        "mcpServerStatus" => json(q.mcp_server_status()),
        "getContextUsage" => json(q.get_context_usage(of("detail").and_then(Value::as_str))),
        "usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET" => json(q.usage_experimental(flag("skipBehaviors"))),
        "readFile" => {
            let options = ReadFileOptions { max_bytes: of("maxBytes").and_then(Value::as_i64), encoding: of("encoding").map(json::string) };
            me.settled("calls", label, q.read_file(text(0).unwrap(), options), |r| r);
        }
        "reloadPlugins" => json(q.reload_plugins(flag("holdOnCacheImpact"))),
        "reloadSkills" => json(q.reload_skills()),
        "reloadOutputStyles" => json(q.reload_output_styles()),
        "rewindFiles" => json(q.rewind_files(text(0).unwrap(), of("dryRun").and_then(Value::as_bool))),
        "seedReadState" => void(q.seed_read_state(text(0).unwrap(), args[1].as_f64().unwrap())),
        "reconnectMcpServer" => void(q.reconnect_mcp_server(text(0).unwrap())),
        "toggleMcpServer" => void(q.toggle_mcp_server(text(0).unwrap(), args[1].as_bool().unwrap())),
        "stopTask" => void(q.stop_task(text(0).unwrap())),
        "backgroundTasks" => me.settled("calls", label, q.background_tasks(text(0)), |b| Some(b.into())),
        other => panic!("{other}"),
    }
}

#[rt::test(paused)]
async fn queries_run_as_the_sdks_do() {
    let only = std::env::var("CLAUDE_SDK_SCENE").ok();
    let mut wrong = vec![];
    for scene in list(&golden("query")["scenes"]) {
        let name = scene["name"].as_str().unwrap();
        if only.as_ref().is_some_and(|only| only != name) {
            continue;
        }
        let got = play(scene).await;
        let want: IndexMap<String, Vec<String>> = scene["log"].as_object().unwrap().iter().map(|(channel, log)| {
            let entry = |e: &Value| {
                let mut e = e.clone();
                // Nothing tells `null` from `undefined` here.
                if let Some(settled) = e.as_array_mut().and_then(|e| e.last_mut()).and_then(Value::as_object_mut)
                    && settled.get("ok") == Some(&Value::Null)
                {
                    settled.clear();
                }
                json::stringify(&e)
            };
            (channel.clone(), list(log).iter().map(entry).collect())
        }).collect();
        let channels: Vec<&String> = want.keys().chain(got.keys().filter(|c| !want.contains_key(*c))).collect();
        for channel in channels {
            let (mut got, mut want) = (got.get(channel).cloned().unwrap_or_default(), want.get(channel).cloned().unwrap_or_default());
            if channel == "calls" {
                // Which of several promises of a step settles first is not to be relied on.
                got.sort();
                want.sort();
            }
            if got != want {
                let at = got.iter().zip(&want).take_while(|(a, b)| a == b).count();
                wrong.push(format!("{name}: {channel}\n  got  {}\n  want {}", got[at..].join(" "), want[at..].join(" ")));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}

/// A `Query` with nothing but `close`, as a test of a caller may write one.
struct Bare;
impl Query for Bare {}
#[rt::test]
async fn a_stand_in_lacks_what_it_does_not_define() {
    let bare: Rc<dyn Query> = Rc::new(Bare);
    bare.close();
    let e = bare.get_context_usage(Some("summary")).await.unwrap_err();
    assert_eq!((e.name(), e.message()), ("TypeError", "query.getContextUsage is not a function"));
}

fn started(prompt: Prompt, mut options: Options) -> (Rc<dyn Query>, Rc<FakeCli>) {
    let cli: Rc<RefCell<Option<Rc<FakeCli>>>> = Rc::default();
    let seen = cli.clone();
    let init = golden("query")["init"].clone();
    options.path_to_claude_code_executable = Some("/x/claude".into());
    options.spawn_claude_code_process = Some(FakeCli::spawner(move |cli| *seen.borrow_mut() = Some(cli.clone()), FakeCli::agreeable(init)));
    let q = query(QueryParams { prompt, options }).unwrap();
    let cli = cli.take().unwrap();
    (q, cli)
}

/// What the CLI said to the capture harness comes out of here as it went in.
#[rt::test(paused)]
async fn recorded_sessions_come_through_whole() {
    for name in ["01-init-plain-text", "07-subagent-task", "12-compact", "16-errors", "17-workflow"] {
        let recorded: Vec<Value> = rt::testing::fixture(&format!("claude/{name}.ndjson")).lines().map(|l| json::parse(l).unwrap()).collect();
        let said: Vec<&Value> = recorded.iter().filter(|l| l["kind"] == "sdk-message").map(|l| &l["data"]).collect();
        assert!(said.len() > 3, "{name}");
        let (q, cli) = started(Prompt::never(), Options::default());
        said.iter().for_each(|m| cli.send(m));
        cli.exit(Some(0), None);
        let mut heard = vec![];
        while let Some(message) = q.next().await.unwrap() {
            heard.push(json::stringify(&message));
        }
        assert_eq!(heard, said.iter().copied().map(json::stringify).collect::<Vec<_>>(), "{name}");
    }
}

/// The CLI writes a tool's stream events and the request to run it in one go. A reader that keeps up has the events
/// first; a request does not wait for one that does not. Both orders are the SDK's own, seen with the same chunk.
#[rt::test(paused)]
async fn lines_of_one_chunk_are_taken_one_at_a_time() {
    for (reads, want) in [(true, "m1 m2 ask1 ask2 m3 answer m4 abort1 m5 ask3 m6"), (false, "ask1 ask2 answer abort1 ask3 m1 m2 m3 m4 m5 m6")] {
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let asked = log.clone();
        let options = Options {
            can_use_tool: Some(can_use_tool(move |_, _, options| {
                let log = asked.clone();
                async move {
                    log.borrow_mut().push(format!("ask{}", options.tool_use_id));
                    options.signal.wait().await;
                    log.borrow_mut().push(format!("abort{}", options.tool_use_id));
                    Ok(None)
                }
            })),
            ..Options::default()
        };
        let cli: Rc<RefCell<Option<Rc<FakeCli>>>> = Rc::default();
        let started = cli.clone();
        let spawner = FakeCli::spawner(move |cli| *started.borrow_mut() = Some(cli.clone()), |_, _| {});
        let options = Options { path_to_claude_code_executable: Some("/x/claude".into()), spawn_claude_code_process: Some(spawner), ..options };
        let q = query(QueryParams { prompt: Prompt::never(), options }).unwrap();
        let cli = cli.take().unwrap();
        let read = {
            let (q, log) = (q.clone(), log.clone());
            move || {
                rt::spawn(async move {
                    while let Ok(Some(message)) = q.next().await {
                        log.borrow_mut().push(format!("m{}", Value::from(message)["n"]));
                    }
                })
                .detach();
            }
        };
        let read = if reads {
            read();
            None
        } else {
            Some(read)
        };
        let (usage, answered) = (q.get_context_usage(None), log.clone());
        rt::spawn(async move {
            if usage.await.is_ok() {
                answered.borrow_mut().push("answer".into());
            }
        })
        .detach();
        rt::time::sleep(1).await;
        let request = cli.frames().last().unwrap()["request_id"].clone();
        let message = |n: u8| json!({ "type": "stream_event", "n": n });
        let ask = |n: u8| json!({ "type": "control_request", "request_id": format!("r{n}"), "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {}, "tool_use_id": n.to_string() } });
        let answer = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request, "response": {} } });
        let cancel = json!({ "type": "control_cancel_request", "request_id": "r1" });
        let said = [message(1), message(2), ask(1), ask(2), message(3), answer, message(4), cancel, message(5), ask(3), message(6)];
        cli.write(said.iter().map(|line| json::stringify(line) + "\n").collect::<String>());
        rt::time::sleep(1).await;
        if let Some(read) = read {
            read();
        }
        rt::time::sleep(1).await;
        assert_eq!(log.borrow().join(" "), want);
        q.close();
        cli.exit(Some(0), None);
        rt::time::sleep(1).await;
    }
}

/// An answer goes out as many turns of the loop after its callback as the SDK takes: an `interrupt()` two turns after the user's answer is
/// still first, one three turns after it is not (measured on the SDK).
#[rt::test(paused)]
async fn an_interrupt_right_behind_an_answer_overtakes_it_as_in_the_sdk() {
    for (turns, want) in [(2, ["interrupt", "answer"]), (3, ["answer", "interrupt"])] {
        let decided = Deferred::<()>::new();
        let of = decided.clone();
        let options = Options {
            can_use_tool: Some(can_use_tool(move |_, _, _| {
                let decided = of.promise();
                async move {
                    decided.await;
                    Ok(Some(PermissionResult::deny("no")))
                }
            })),
            ..Options::default()
        };
        let (q, cli) = started(Prompt::never(), options);
        cli.send(&json!({ "type": "control_request", "request_id": "r", "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {}, "tool_use_id": "t" } }));
        rt::time::sleep(1).await;
        decided.resolve(());
        let asks = q.clone();
        rt::spawn(async move {
            rt::promise::after_microtasks(turns).await;
            asks.interrupt().detach();
        })
        .detach();
        rt::time::sleep(1).await;
        let frames = cli.frames();
        let said: Vec<&str> = frames.iter().skip(1).map(|f| if f["type"] == "control_response" { "answer" } else { f["request"]["subtype"].as_str().unwrap() }).collect();
        assert_eq!(said, want, "{turns}");
        q.close();
    }
}

/// The daemon's session tools: a real `McpServer` whose tools change under a running query.
#[rt::test(paused)]
async fn an_mcp_server_of_this_process_serves_the_cli() {
    use mcp_sdk::server::ServerOptions;
    use mcp_sdk::server::mcp::{McpServer, ToolConfig};
    use mcp_sdk::types::{CallToolResult, Implementation};
    let server = McpServer::new(Implementation::new("orquester", "1.0.0"), ServerOptions::default());
    let config = ToolConfig {
        input_schema: Some(zod::mcp::object_from_shape(&[("text".to_string(), zod::z::string())].into_iter().collect())),
        ..ToolConfig::default()
    };
    server.register_tool("echo", config, |args, _| async move { Ok(CallToolResult::text(args["text"].as_str().unwrap_or_default())) }).unwrap();
    let options = Options {
        mcp_servers: Some([("orquester".to_string(), McpSdkServerConfigWithInstance::new("orquester", server.clone()).into())].into_iter().collect()),
        ..Options::default()
    };
    let (q, cli) = started(Prompt::never(), options);
    q.initialization_result().await.unwrap();
    assert!(server.is_connected());
    let say = |id: &str, message: Value| cli.send(&json!({ "type": "control_request", "request_id": id, "request": { "subtype": "mcp_message", "server_name": "orquester", "message": message } }));
    let client = json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "claude", "version": "2" } });
    say("1", json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": client }));
    say("2", json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    say("3", json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "echo", "arguments": { "text": "é" } } }));
    rt::time::sleep(1).await;
    server.send_tool_list_changed();
    rt::time::sleep(1).await;
    let frames = cli.frames();
    let answer = |id: &str| frames.iter().find(|f| f["response"]["request_id"] == id).map(|f| f["response"]["response"]["mcp_response"]["result"].clone());
    assert_eq!(answer("1").unwrap()["serverInfo"], json!({ "name": "orquester", "version": "1.0.0" }));
    assert_eq!(answer("3").unwrap()["content"], json!([{ "type": "text", "text": "é" }]));
    assert_eq!(frames.last().unwrap()["request"]["message"], json!({ "method": "notifications/tools/list_changed", "jsonrpc": "2.0" }));
    q.close();
    rt::time::sleep(1).await;
    assert!(!server.is_connected());
}

/// Nothing of a query is left once it ended: its options and its callbacks are let go.
#[rt::test(paused)]
async fn a_finished_query_is_let_go() {
    for leave in ["exit", "close", "abort"] {
        let held = Rc::new(());
        let of = held.clone();
        let controller = AbortController::new();
        let options = Options {
            abort_controller: Some(controller.clone()),
            can_use_tool: Some(can_use_tool(move |_, _, options| {
                let of = of.clone();
                async move {
                    options.signal.wait().await;
                    drop(of);
                    Ok(None)
                }
            })),
            ..Options::default()
        };
        let (q, cli) = started(Prompt::stream(stream::iter([SDKMessage::user("hi")]).chain(stream::pending())), options);
        cli.send(&json!({ "type": "control_request", "request_id": "r", "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {}, "tool_use_id": "t" } }));
        rt::time::sleep(1).await;
        match leave {
            "exit" => cli.exit(Some(0), None),
            "close" => q.close(),
            _ => controller.abort(),
        }
        cli.exit(Some(0), None);
        let _ = q.next().await;
        rt::time::sleep(10_000).await;
        drop(q);
        assert_eq!(Rc::strong_count(&held), 1, "{leave}");
    }
}
