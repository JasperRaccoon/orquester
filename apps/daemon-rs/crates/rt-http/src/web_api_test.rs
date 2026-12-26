//! The programs of `tests/oracle/web-api.mjs`: the objects of `fetch` by themselves do what Node's do.
use crate::common::HeadersInit;
use crate::fetch::{
    BodyInit, Controller, Headers, ReadableStream, Reader, Redirect, Request, RequestInit, Response, ResponseInit, UnderlyingSource, fetch, fetch_fn, global_fetch,
    override_fetch,
};
use rt_core::promise::tick;
use rt_core::runtime::run_test;
use rt_core::{Error, Promise, Result, spawn};
use rt_js::url::UrlSearchParams;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}
fn from_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}
fn shape(e: &Error) -> Value {
    json!([e.name(), e.message(), e.code()])
}
fn attempt<T: Into<Value>>(r: Result<T>) -> Value {
    r.map_or_else(|e| json!({"error": shape(&e)}), Into::into)
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn text(v: &Value) -> String {
    v.as_str().unwrap().to_string()
}
fn repeated(v: &Value) -> HeadersInit {
    HeadersInit::List(pairs(v).into_iter().map(|(n, v)| (n, v.into())).collect())
}
fn pairs(v: &Value) -> Vec<(String, String)> {
    list(v).iter().map(|p| (text(&p[0]), text(&p[1]))).collect()
}

/// Until everything that can happen did.
async fn turn() {
    for _ in 0..20 {
        tick().await;
    }
}

type Now = Rc<RefCell<Vec<Value>>>;
fn act(c: &Controller, actions: &Value, now: &Now) -> Result<()> {
    for a in list(actions) {
        let arg = || text(&a[1]);
        let r = match a[0].as_str().unwrap() {
            "throw" => return Err(Error::new(arg())),
            "enqueue" => attempt(c.enqueue(arg())),
            "close" => attempt(c.close()),
            "error" => {
                c.error(Error::new(arg()));
                Value::Null
            }
            _ => json!(c.desired_size()),
        };
        now.borrow_mut().push(json!([a[0], r]));
    }
    Ok(())
}
async fn stream(p: Value) -> Value {
    let p = Rc::new(p);
    let now = Now::default();
    let mut log = vec![];
    let (controller, pulls) = (Rc::<RefCell<Option<Controller>>>::default(), Cell::new(0));
    let (c, q, n) = (controller.clone(), p.clone(), now.clone());
    let mut source = UnderlyingSource::new().start(move |made| {
        *c.borrow_mut() = Some(made.clone());
        act(made, &q["start"], &n).unwrap();
    });
    let (q, n) = (p.clone(), now.clone());
    source = source.pull_async(move |c| {
        let at = pulls.replace(pulls.get() + 1);
        n.borrow_mut().push(json!(["pull", at]));
        let steps = list(&q["pull"])[at.min(list(&q["pull"]).len() - 1)].clone();
        let (c, n, later) = (c.clone(), n.clone(), q["later"] == true);
        let first = (!later).then(|| act(&c, &steps, &n));
        async move {
            match first {
                Some(r) => r,
                None => {
                    tick().await;
                    act(&c, &steps, &n)
                }
            }
        }
    });
    let (fails, n) = (p["cancelFails"] == true, now.clone());
    source = source.cancel_async(move |reason| {
        n.borrow_mut().push(json!(["cancelled", reason.map(|e| e.message().to_string())]));
        async move { if fails { Err(Error::new("cancel failed")) } else { Ok(()) } }
    });
    if p["bytes"] == true {
        source = source.bytes();
    }
    if let Some(n) = p["mark"].as_i64() {
        source = source.high_water_mark(n);
    }
    let s = ReadableStream::new(source);
    let mut readers: Vec<Reader> = vec![];
    let mut flush = |sort: bool| {
        let mut l = now.take();
        if sort {
            l.sort_by_cached_key(|v| v.to_string().encode_utf16().collect::<Vec<_>>());
        }
        if !l.is_empty() {
            log.push(l);
        }
    };
    let settle = |what: String, answer: Promise<Result<Option<bytes::Bytes>>>| {
        let now = now.clone();
        // Seen in a microtask at the earliest.
        tokio::task::spawn_local(async move {
            let entry = match answer.await {
                Ok(v) => json!([what, "done", v.map(|b| from_latin1(&b))]),
                Err(e) => json!([what, "failed", shape(&e)]),
            };
            now.borrow_mut().push(entry);
        });
    };
    flush(false);
    let mut n = 0;
    for o in list(&p["ops"]) {
        let op = o[0].as_str().unwrap();
        let id = format!("{op} {n}");
        n += 1;
        let reader = readers.get(o[1].as_u64().unwrap_or(0) as usize).cloned();
        match op {
            "turn" => {
                turn().await;
                flush(true);
                continue;
            }
            "reader" => {
                let r = s.get_reader().map(|r| readers.push(r));
                now.borrow_mut().push(json!([id, attempt(r.map(|()| Value::Null))]));
            }
            "read" => {
                if let Some(r) = reader {
                    settle(id, r.read());
                }
            }
            "release" => {
                if let Some(r) = reader {
                    r.release_lock();
                }
            }
            "cancel" => {
                let reason = Some(Error::new("enough"));
                let gone = reader.map_or_else(|| s.cancel(reason.clone()), |r| r.cancel(reason.clone()));
                settle(id, spawn(async move { gone.await.map(|()| None) }));
            }
            "locked" => now.borrow_mut().push(json!([id, s.locked()])),
            _ => {
                let c = controller.borrow().clone().unwrap();
                act(&c, &json!([o]), &now).unwrap();
            }
        }
        flush(false);
    }
    turn().await;
    flush(true);
    json!(log)
}

fn headers(p: &Value) -> Value {
    let mut out = vec![];
    let made = Headers::new(repeated(&p["init"]));
    let mut h = made.clone().unwrap_or_default();
    out.push(attempt(made.map(|_| Value::Null)));
    for o in list(&p["ops"]) {
        let (name, value) = (o[1].as_str().unwrap(), o[2].as_str().unwrap_or_default());
        out.push(match o[0].as_str().unwrap() {
            "append" => attempt(h.append(name, value)),
            "set" => attempt(h.set(name, value)),
            "delete" => attempt(h.delete(name)),
            "get" => json!(h.get(name)),
            _ => json!(h.has(name)),
        });
    }
    out.push(h.iter().map(|(n, v)| json!([n, v])).collect());
    out.push(json!(h.get_set_cookie()));
    json!(out)
}

fn body(b: &Value) -> BodyInit {
    match b {
        Value::Null => BodyInit::None,
        Value::String(s) => s.as_str().into(),
        b if b["params"].is_array() => {
            let mut all = UrlSearchParams::default();
            pairs(&b["params"]).iter().for_each(|(n, v)| all.append(n, v));
            all.into()
        }
        b if b["bytes"].is_string() => latin1(b["bytes"].as_str().unwrap()).into(),
        b => {
            let b = b.clone();
            ReadableStream::new(UnderlyingSource::new().start(move |c| {
                list(&b["chunks"]).iter().for_each(|x| c.enqueue(latin1(x.as_str().unwrap())).unwrap());
                match b["error"].as_str() {
                    Some(e) => c.error(Error::new(e)),
                    None => c.close().unwrap(),
                }
            }))
            .into()
        }
    }
}
/// The reading that responses and requests have in common.
macro_rules! reads {
    ($first:expr, $ops:expr) => {{
        let (mut out, mut all, mut taken) = (vec![], vec![$first.clone()], vec![]);
        for o in list($ops) {
            let x = all.get(o[1].as_u64().unwrap() as usize).unwrap_or(&all[0]).clone();
            let mut one = std::pin::pin!(async {
                tick().await;
                Ok(Some(match o[0].as_str().unwrap() {
                    "clone" => {
                        all.push(x.duplicate()?);
                        json!("cloned")
                    }
                    "bytes" => json!(x.bytes().await?),
                    "cancel" => {
                        if let Some(b) = x.body() {
                            b.cancel(None).await?;
                        }
                        json!("cancelled")
                    }
                    "reader" => {
                        if let Some(b) = x.body() {
                            taken.push(b.get_reader()?);
                        }
                        json!("taken")
                    }
                    "first" => match x.body() {
                        Some(b) => {
                            let reader = b.get_reader()?;
                            // A reader that fails keeps its lock there.
                            taken.push(reader.clone());
                            let v = reader.read().await?;
                            reader.release_lock();
                            json!(v.map(|v| from_latin1(&v)))
                        }
                        None => return Ok(None),
                    },
                    "used" => json!([x.body_used(), x.body().map(|b| b.locked())]),
                    "json" => x.json().await?,
                    _ => json!(x.text().await?),
                }))
            });
            let r: Result<Option<Value>> = tokio::select! {
                biased;
                r = &mut one => r,
                // Half of a cloned body is cancelled once both are.
                () = turn() => Ok(Some(json!("pending"))),
            };
            match r {
                Ok(None) => {}
                Ok(Some(v)) => out.push(v),
                Err(e) => out.push(json!({"error": shape(&e)})),
            }
        }
        out
    }};
}
async fn response(p: &Value) -> Value {
    let init = || ResponseInit {
        status: p["init"]["status"].as_u64().unwrap_or(200) as u16,
        status_text: p["init"]["statusText"].as_str().unwrap_or_default().into(),
        headers: repeated(&p["init"]["headers"]),
    };
    let r = match p["kind"].as_str().unwrap() {
        "json" => Response::from_json(&p["value"], init()),
        "redirect" => Response::redirect(p["url"].as_str().unwrap(), p["status"].as_u64().unwrap() as u16),
        "error" => Ok(Response::error()),
        _ => Response::new(body(&p["body"]), init()),
    };
    let r = match r {
        Ok(r) => r,
        Err(e) => return json!({"error": shape(&e)}),
    };
    let facts = || {
        json!({"status": r.status(), "ok": r.ok(), "text": r.status_text(), "type": r.kind(), "url": r.url(), "redirected": r.redirected(),
            "headers": r.headers().iter().collect::<Vec<_>>(), "none": r.body().is_none(), "used": r.body_used()})
    };
    let before = facts();
    json!([before, reads!(r, &p["ops"]), facts()])
}
async fn request(p: &Value) -> Value {
    let init = RequestInit {
        method: p["init"]["method"].as_str().map(str::to_string),
        headers: repeated(&p["init"]["headers"]),
        redirect: p["init"]["redirect"].as_str().map(|r| match r {
            "error" => Redirect::Error,
            "manual" => Redirect::Manual,
            _ => Redirect::Follow,
        }),
        body: body(&p["body"]),
        ..Default::default()
    };
    let r = match Request::new(p["url"].as_str().unwrap(), init) {
        Ok(r) => r,
        Err(e) => return json!({"error": shape(&e)}),
    };
    let facts = || {
        json!({"url": r.url(), "method": r.method(), "headers": r.headers().iter().collect::<Vec<_>>(),
            "redirect": format!("{:?}", r.redirect()).to_lowercase(), "none": r.body().is_none(), "used": r.body_used()})
    };
    let before = facts();
    json!([before, reads!(r, &p["ops"]), facts()])
}

#[test]
fn objects_do_what_nodes_do() {
    let path = std::env::var("RT_HTTP_WEB_API").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/web-api.json").into());
    let all: Vec<(String, Value, Value)> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    run_test(false, async {
        let mut wrong = 0;
        for (kind, p, want) in &all {
            let got = match kind.as_str() {
                "stream" => stream(p.clone()).await,
                "headers" => headers(p),
                "response" => response(p).await,
                _ => request(p).await,
            };
            if got != *want {
                wrong += 1;
                if wrong <= 12 {
                    println!("--- {kind} {p}\n got {got}\nwant {want}\n");
                }
            }
        }
        assert_eq!(wrong, 0, "of {}", all.len());
    });
}

/// What tests do to `globalThis.fetch`: the last one put in its place answers, until it is taken out.
#[test]
fn fetch_can_be_replaced() {
    run_test(false, async {
        let name = |name: &'static str| {
            fetch_fn(move |url, init: RequestInit| async move { Response::new(format!("{name} {} {url}", init.method.unwrap_or_default()), 201) })
        };
        let asked = global_fetch();
        let ask = || async { asked("http://a.test/".into(), RequestInit { method: Some("POST".into()), ..Default::default() }).await?.text().await };
        let outer = override_fetch(name("outer"));
        assert_eq!(ask().await.unwrap(), "outer POST http://a.test/");
        let inner = override_fetch(name("inner"));
        assert_eq!(ask().await.unwrap(), "inner POST http://a.test/");
        drop(inner);
        assert_eq!(fetch("x", ()).await.unwrap().text().await.unwrap(), "outer  x");
        drop(outer);
        assert_eq!(fetch("x", ()).await.unwrap_err().message(), "Failed to parse URL from x");
    });
}
