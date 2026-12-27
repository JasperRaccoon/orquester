//! `tests/golden/transcripts.json`: what a server and a client send, answer and tell in programs run on the original.
use crate::client::{Client, ClientOptions, ListChangedHandlers, ListChangedOptions};
use crate::shared::protocol::{Protocol, ProtocolOptions, RequestOptions};
use crate::shared::transport::{Callbacks, MessageExtraInfo, Transport, TransportSendOptions};
use crate::testing::{error_json, golden, make_server, settle};
use crate::types::*;
use crate::zod4::Schema;
use async_trait::async_trait;
use rt::abort::AbortController;
use rt::json::{self, Value, stringify};
use rt::promise::after_microtasks;
use rt::{Error, Result, spawn};
use serde::Serialize;
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<Value>>>;
struct Bare {
    log: Log,
    callbacks: Callbacks,
    session_id: Option<String>,
    send_fails: bool,
}
#[async_trait(?Send)]
impl Transport for Bare {
    async fn start(&self) -> Result<()> {
        self.log.borrow_mut().push(json!(["start"]));
        Ok(())
    }
    async fn send(&self, message: JSONRPCMessage, options: TransportSendOptions) -> Result<()> {
        self.log.borrow_mut().push(match options.related_request_id {
            Some(id) => json!(["send", message, { "related": id }]),
            None => json!(["send", message]),
        });
        if self.send_fails { Err(Error::new("pipe broke")) } else { Ok(()) }
    }
    async fn close(&self) -> Result<()> {
        self.log.borrow_mut().push(json!(["transport closed"]));
        self.callbacks.onclose();
        Ok(())
    }
    fn callbacks(&self) -> &Callbacks {
        &self.callbacks
    }
    fn session_id(&self) -> Option<String> {
        self.session_id.clone()
    }
    fn set_protocol_version(&self, version: &str) {
        self.log.borrow_mut().push(json!(["version", version]));
    }
}

/// What is no `Error` in the original: it prints as it is.
fn thrown(text: &str) -> Error {
    Error::named("", text)
}
fn track<T: Serialize + 'static>(log: &Log, id: &str, f: impl Future<Output = Result<T>> + 'static) {
    let (log, id) = (log.clone(), id.to_string());
    spawn(async move {
        let done = f.await;
        after_microtasks(3).await;
        let entry = match done {
            Ok(v) => json!(["result", id, json::to_value(&v)]),
            Err(e) if e.name().is_empty() => json!(["error", id, { "thrown": "before" }]),
            Err(e) => json!(["error", id, error_json(&e)]),
        };
        log.borrow_mut().push(entry);
    })
    .detach();
}
fn list_changed<T: Serialize>(log: &Log, options: &Value, name: &'static str) -> Option<ListChangedOptions<T>> {
    let (o, log) = (json::get(options, &["listChanged", name])?, log.clone());
    Some(ListChangedOptions {
        auto_refresh: o["autoRefresh"].as_bool(),
        debounce_ms: o["debounceMs"].as_i64(),
        on_changed: Rc::new(move |e, items: Option<Vec<T>>| {
            log.borrow_mut().push(json!(["changed", name, e.map(|e| error_json(&e)), items]));
        }),
    })
}
fn schema(name: Option<&str>) -> Schema {
    match name {
        None => ResultSchema,
        Some("ListRootsResultSchema") => ListRootsResultSchema,
        Some(other) => panic!("{other}"),
    }
}
fn notification(v: &Value) -> Notification {
    Notification::new(v["method"].as_str().unwrap(), v.get("params").cloned())
}

async fn run(program: &Value) -> Value {
    let (log, none) = (Log::default(), json!({}));
    let options = program.get("options").unwrap_or(&none);
    let strs = |v: &Value| v.as_array().map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect()).unwrap_or_default();
    let transport = Rc::new(Bare {
        log: log.clone(),
        callbacks: Callbacks::default(),
        session_id: options["sessionId"].as_str().map(str::to_string),
        send_fails: options["sendFails"] == true,
    });
    let l = log.clone();
    let server = (program["side"] == "server").then(|| make_server(move |text| l.borrow_mut().push(json!(["note", text]))));
    let client = Client::new(
        Implementation::new("raw", "0"),
        ClientOptions {
            capabilities: options.get("capabilities").cloned(),
            protocol: ProtocolOptions { enforce_strict_capabilities: options["strict"] == true, debounced_notification_methods: strs(&options["debounced"]) },
            list_changed: ListChangedHandlers {
                tools: list_changed(&log, options, "tools"),
                prompts: list_changed(&log, options, "prompts"),
                resources: list_changed(&log, options, "resources"),
            },
        },
    );
    if server.is_none() {
        let (a, b) = (log.clone(), log.clone());
        client.set_onerror(move |e| a.borrow_mut().push(json!(["onerror", e.message()])));
        client.set_onclose(move || b.borrow_mut().push(json!(["onclose"])));
    }
    let mut aborts: HashMap<String, AbortController> = HashMap::new();
    for step in program["steps"].as_array().unwrap() {
        let protocol = |f: &dyn Fn(&Protocol)| match &server {
            Some(s) => f(&s.server),
            None => f(&client),
        };
        let id = step["id"].as_str().unwrap_or_default().to_string();
        let o = step.get("options").unwrap_or(&none);
        let mut asked = RequestOptions {
            timeout: o["timeout"].as_i64(),
            reset_timeout_on_progress: o["resetTimeoutOnProgress"] == true,
            max_total_timeout: o["maxTotalTimeout"].as_i64(),
            ..RequestOptions::default()
        };
        if o["onprogress"] == true {
            let (log, id) = (log.clone(), id.clone());
            asked.onprogress = Some(Rc::new(move |p| log.borrow_mut().push(json!(["progress", id, p]))));
        }
        if o["signal"] == true {
            let abort = AbortController::new();
            if o["aborted"] == true {
                abort.abort_with(thrown("before"));
            }
            asked.signal = Some(abort.signal());
            aborts.insert(id.clone(), abort);
        }
        match step["op"].as_str().unwrap() {
            "connect" => {
                let id = if id.is_empty() { "connect" } else { &id };
                match &server {
                    Some(s) => {
                        let (s, t) = (s.clone(), transport.clone());
                        track(&log, id, async move { s.connect(t).await });
                    }
                    None => {
                        let (c, t) = (client.clone(), transport.clone());
                        track(&log, id, async move { c.connect(t).await });
                    }
                }
            }
            "recv" => transport.callbacks.onmessage(step["message"].clone(), MessageExtraInfo::default()),
            "request" => {
                let request = Request::new(step["request"]["method"].as_str().unwrap(), step["request"].get("params").cloned());
                let schema = schema(step["schema"].as_str());
                protocol(&|p| track(&log, &id, p.request(request.clone(), schema, asked.clone())));
            }
            "notify" => {
                let (server, client, n) = (server.clone(), client.clone(), notification(&step["notification"]));
                track(&log, &id, async move {
                    match server {
                        Some(s) => s.server.notification(n).await,
                        None => client.notification(n).await,
                    }
                });
            }
            "listTools" => {
                let (c, params) = (client.clone(), step.get("params").cloned());
                track(&log, &id, async move { c.list_tools_with(params, asked).await });
            }
            "callTool" => {
                let (c, params) = (client.clone(), json::from_value(step["params"].clone()).unwrap());
                track(&log, &id, async move { c.call_tool_with(params, asked).await });
            }
            "ping" => {
                let c = client.clone();
                track(&log, &id, async move { c.ping(asked).await });
            }
            "setLevel" => {
                let (c, level) = (client.clone(), json::from_value(step["level"].clone()).unwrap());
                track(&log, &id, async move { c.set_logging_level(level, asked).await });
            }
            "rootsChanged" => {
                let c = client.clone();
                track(&log, &id, async move { c.send_roots_list_changed().await });
            }
            "info" => {
                let entry = json!(["info", client.get_server_capabilities(), client.get_server_version(), client.get_instructions()]);
                log.borrow_mut().push(entry);
            }
            "onRoots" => {
                let set = client.set_request_handler(ListRootsRequestSchema, |_, _| async { Ok(json!({ "roots": [{ "uri": "file:///r" }] })) });
                log.borrow_mut().push(set.map_or_else(|e| json!(["refused", error_json(&e)]), |()| json!(["set"])));
            }
            "register" => {
                let done = client.register_capabilities(step["capabilities"].clone());
                log.borrow_mut().push(done.map_or_else(|e| json!(["refused", error_json(&e)]), |()| json!(["registered"])));
            }
            "abort" => match step["reason"].as_str() {
                Some(reason) => aborts[&id].abort_with(thrown(reason)),
                None => aborts[&id].abort(),
            },
            "advance" => rt::time::advance(step["ms"].as_u64().unwrap()).await,
            "close" => {
                let (server, client) = (server.clone(), client.clone());
                track(&log, "close", async move {
                    match server {
                        Some(s) => s.close().await,
                        None => client.close().await,
                    }?;
                    // What it ends is heard of first.
                    after_microtasks(5).await;
                    Ok(())
                });
            }
            other => panic!("{other}"),
        }
        settle().await;
    }
    Value::Array(log.take())
}

#[rt::test(paused)]
async fn both_sides_say_what_they_say_in_node() {
    rt::time::mock_now(0);
    let programs = golden("transcripts");
    let mut wrong = vec![];
    for p in programs.as_array().unwrap() {
        let got = run(p).await;
        let (got, want) = (got.as_array().unwrap(), p["log"].as_array().unwrap());
        for i in 0..got.len().max(want.len()) {
            let text = |v: &[Value]| v.get(i).map_or("nothing".into(), stringify);
            if text(got) != text(want) {
                wrong.push(format!("{} {} [{i}]\n  node {}\n  rust {}", p["side"], p["name"], text(want), text(got)));
            }
        }
    }
    assert!(wrong.is_empty(), "{} lines differ:\n{}", wrong.len(), wrong.iter().take(30).cloned().collect::<Vec<_>>().join("\n"));
}
