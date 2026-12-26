//! `tests/golden/client-transports.json`: what the HTTP client transports ask for, and tell, when a scripted `fetch`
//! answers. `tests/golden/sse-parser.json`: `eventsource-parser` over streams cut anywhere.
use crate::client::sse::{SSEClientTransport, SSEClientTransportOptions};
use crate::client::streamable_http::{StreamableHTTPClientTransport, StreamableHTTPClientTransportOptions, StreamableHTTPReconnectionOptions};
use crate::eventsource_parser::{EventSourceParser, Parsed};
use crate::shared::transport::{Transport, TransportSendOptions};
use crate::testing::{error_json, golden, settle};
use rt::abort::abort_error;
use rt::fetch::{BodyInit, Controller, FetchFn, Headers, ReadableStream, Redirect, RequestInit, Response, ResponseInit, UnderlyingSource, fetch_fn};
use rt::http::HeadersInit;
use rt::json::{Value, stringify};
use rt::promise::after_microtasks;
use rt::url::Url;
use rt::{Deferred, Error, Result, spawn};
use serde_json::json;
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<Value>>>;
#[derive(Clone)]
struct Call {
    answer: Deferred<Result<Response>>,
    controller: Rc<RefCell<Option<Controller>>>,
}
fn scripted(log: &Log, calls: &Rc<RefCell<Vec<Call>>>) -> FetchFn {
    let (log, calls) = (log.clone(), calls.clone());
    fetch_fn(move |url, init: RequestInit| {
        let n = calls.borrow().len();
        let headers: Vec<Value> = Headers::new(init.headers).unwrap().iter().map(|(k, v)| json!([k, v])).collect();
        let body = if init.body.is_none() { Value::Null } else { init.body.text().into() };
        let redirect = init.redirect.map(|r| match r {
            Redirect::Follow => "follow",
            Redirect::Error => "error",
            Redirect::Manual => "manual",
        });
        let how = json!({ "signal": init.signal.is_some(), "redirect": redirect });
        log.borrow_mut().push(json!(["fetch", n, init.method.unwrap_or_else(|| "GET".into()), url, headers, body, how]));
        let call = Call { answer: Deferred::new(), controller: Rc::default() };
        calls.borrow_mut().push(call.clone());
        if let Some(signal) = init.signal {
            let (log, call) = (log.clone(), call.clone());
            signal.on_abort(move |reason| {
                log.borrow_mut().push(json!(["aborted", n]));
                call.answer.reject(reason.clone());
                if let Some(c) = &*call.controller.borrow() {
                    c.error(reason.clone());
                }
            });
        }
        call.answer.promise()
    })
}
fn headers(v: &Value) -> HeadersInit {
    HeadersInit::List(v.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap().into())).collect())
}
fn track(log: &Log, id: &str, f: impl Future<Output = Result<()>> + 'static) {
    let (log, id) = (log.clone(), id.to_string());
    spawn(async move {
        let done = f.await;
        after_microtasks(2).await;
        log.borrow_mut().push(match done {
            Ok(()) => json!(["done", id]),
            Err(e) => json!(["failed", id, error_json(&e)]),
        });
    })
    .detach();
}

async fn run(program: &Value) -> Value {
    let (log, calls) = (Log::default(), Rc::default());
    let options = &program["options"];
    let init = &options["requestInit"];
    let request_init = RequestInit {
        method: init["method"].as_str().map(str::to_string),
        headers: HeadersInit::Object(init["headers"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap())).collect()),
        body: init["body"].as_str().map_or(BodyInit::None, |b| BodyInit::Text(b.into())),
        redirect: init["redirect"].as_str().map(|r| if r == "manual" { Redirect::Manual } else { Redirect::Error }),
        ..RequestInit::default()
    };
    let (url, fetch) = (Url::parse("http://host/mcp").unwrap(), Some(scripted(&log, &calls)));
    let mut http = None;
    let transport: Rc<dyn Transport> = if program["kind"] == "sse" {
        SSEClientTransport::new(url, SSEClientTransportOptions { request_init, fetch })
    } else {
        let r = &options["reconnectionOptions"];
        let reconnection_options = r.as_object().map_or_else(Default::default, |_| StreamableHTTPReconnectionOptions {
            initial_reconnection_delay: r["initialReconnectionDelay"].as_f64().unwrap(),
            max_reconnection_delay: r["maxReconnectionDelay"].as_f64().unwrap(),
            reconnection_delay_grow_factor: r["reconnectionDelayGrowFactor"].as_f64().unwrap(),
            max_retries: r["maxRetries"].as_u64().unwrap() as u32,
        });
        let session_id = options["sessionId"].as_str().map(str::to_string);
        let options = StreamableHTTPClientTransportOptions { request_init, fetch, reconnection_options, session_id };
        http = Some(StreamableHTTPClientTransport::new(url, options));
        http.clone().unwrap()
    };
    let (a, b, c) = (log.clone(), log.clone(), log.clone());
    transport.callbacks().set_onmessage(move |m, _| a.borrow_mut().push(json!(["message", m])));
    transport.callbacks().set_onerror(move |e| b.borrow_mut().push(json!(["onerror", error_json(&e)])));
    transport.callbacks().set_onclose(move || c.borrow_mut().push(json!(["onclose"])));
    let tokens = || {
        let log = log.clone();
        Some(Rc::new(move |t: &str| log.borrow_mut().push(json!(["token", t]))) as Rc<dyn Fn(&str)>)
    };
    for s in program["steps"].as_array().unwrap() {
        let call = s["fetch"].as_u64().map(|n| calls.borrow()[n as usize].clone());
        let controller = || call.as_ref().unwrap().controller.borrow().clone().unwrap();
        let (t, h) = (transport.clone(), http.clone());
        match s["op"].as_str().unwrap() {
            "start" => track(&log, "start", async move { t.start().await }),
            "send" => {
                let options = TransportSendOptions {
                    resumption_token: s["options"]["resumptionToken"].as_str().map(str::to_string),
                    onresumptiontoken: if s["tokens"] == true { tokens() } else { None },
                    ..TransportSendOptions::default()
                };
                let message = s["message"].clone();
                track(&log, s["id"].as_str().unwrap(), async move { t.send(message, options).await });
            }
            "answer" => {
                let call = call.unwrap();
                let body = match s["body"].as_str() {
                    None => BodyInit::None,
                    Some("stream") => {
                        let (log, n) = (log.clone(), s["fetch"].clone());
                        let source = UnderlyingSource::new().cancel(move |_| log.borrow_mut().push(json!(["cancelled", n])));
                        let (stream, controller) = ReadableStream::with_controller(source);
                        *call.controller.borrow_mut() = Some(controller);
                        BodyInit::Stream(stream)
                    }
                    Some(text) => BodyInit::Text(text.into()),
                };
                let init = ResponseInit {
                    status: s["status"].as_u64().unwrap_or(200) as u16,
                    status_text: s["statusText"].as_str().unwrap_or_default().into(),
                    headers: headers(&s["headers"]),
                };
                call.answer.resolve(Response::new(body, init));
            }
            "fail" => {
                let failed = Error::type_error("fetch failed");
                call.unwrap().answer.reject(match (s["aborted"].as_bool(), s["many"].as_array(), s["cause"].as_str()) {
                    (Some(_), ..) => abort_error(),
                    (_, Some(many), _) => {
                        let errors: Vec<Value> = many.iter().map(|m| json!({ "message": m })).collect();
                        failed.with_cause(Error::named("AggregateError", "").with_prop("errors", errors))
                    }
                    (.., Some(cause)) => failed.with_cause(Error::new(cause)),
                    _ => failed,
                });
            }
            "chunk" => {
                let bytes = match s["bytes"].as_str() {
                    Some(b) => rt::base64::decode(b),
                    None => s["text"].as_str().unwrap().as_bytes().to_vec(),
                };
                controller().enqueue(bytes).unwrap();
            }
            "end" => controller().close().unwrap(),
            "break" => controller().error(Error::type_error("terminated")),
            "advance" => rt::time::advance(s["ms"].as_u64().unwrap()).await,
            "close" => track(&log, "close", async move { t.close().await }),
            "terminate" => track(&log, "terminate", async move { h.unwrap().terminate_session().await }),
            "resume" => {
                let (token, told) = (s["token"].as_str().unwrap().to_string(), tokens());
                track(&log, "resume", async move { h.unwrap().resume_stream(&token, told).await });
            }
            "version" => transport.set_protocol_version(s["version"].as_str().unwrap()),
            "info" => log.borrow_mut().push(json!(["info", transport.session_id(), h.unwrap().protocol_version()])),
            other => panic!("{other}"),
        }
        settle().await;
    }
    let seen = log.borrow().clone();
    transport.close().await.unwrap();
    settle().await;
    Value::Array(seen)
}

#[rt::test(paused)]
async fn the_transports_ask_and_tell_as_in_node() {
    let programs = golden("client-transports");
    let mut wrong = vec![];
    for p in programs.as_array().unwrap() {
        let got = run(p).await;
        let (got, want) = (got.as_array().unwrap(), p["log"].as_array().unwrap());
        for i in 0..got.len().max(want.len()) {
            let text = |v: &[Value]| v.get(i).map_or("nothing".into(), stringify);
            if text(got) != text(want) {
                wrong.push(format!("{} {} [{i}]\n  node {}\n  rust {}", p["kind"], p["name"], text(want), text(got)));
            }
        }
    }
    assert!(wrong.is_empty(), "{} lines differ:\n{}", wrong.len(), wrong.iter().take(40).cloned().collect::<Vec<_>>().join("\n"));
}

#[test]
fn a_stream_is_parsed_wherever_it_is_cut() {
    for case in golden("sse-parser").as_array().unwrap() {
        let mut parser = EventSourceParser::new();
        for (chunk, want) in case[0].as_array().unwrap().iter().zip(case[1].as_array().unwrap()) {
            let got: Vec<Value> = parser
                .feed(chunk.as_str().unwrap())
                .into_iter()
                .map(|p| match p {
                    Parsed::Event(e) => json!({ "id": e.id, "event": e.event, "data": e.data }),
                    Parsed::Retry(ms) => json!(ms),
                })
                .collect();
            assert_eq!(json!(got), *want, "{chunk} of {}", case[0]);
        }
    }
}
