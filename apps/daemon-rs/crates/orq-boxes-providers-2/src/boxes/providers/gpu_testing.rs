//! Port of apps/daemon/src/boxes/providers/gpu-testing.ts
//!
//! Test doubles for the GPU adapter tests: a routed `fetch` stub that answers from recorded fixtures (`fixtures/<provider>/`) and
//! records every request it saw, plus a sample [`ProviderCreateRequest`]. Nothing here reaches a provider.
pub use super::fixtures::vm_replay::RoutePattern;
use super::fixtures::vm_replay::{install_fetch, json_response};
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{BoxBootstrap, ProviderCallOptions, ProviderCreateRequest};
use rt::fetch::{FetchFn, Headers, RequestInit, Response, fetch_fn};
use rt::url::Url;
use rt::{Error, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::LazyLock;

/// A fixture file's text (`fixture("runpod", "pod-get-running.json")`).
#[track_caller]
pub fn fixture(provider: &str, name: &str) -> String {
    rt::testing::fixture(&format!("boxes/providers/fixtures/{provider}/{name}"))
}

/// A request [`routed_fetch`] saw.
#[derive(Clone, Debug, PartialEq)]
pub struct SeenRequest {
    pub method: String,
    pub url: String,
    /// Names in lower case.
    pub headers: IndexMap<String, String>,
    /// Parsed JSON when the body was JSON, else the raw string; `Null` without one.
    pub body: Value,
}

/// One answer of a [`Route`].
#[derive(Clone, Debug, Default)]
pub struct Reply {
    /// Default: 200.
    pub status: Option<u16>,
    pub body: Option<String>,
    pub headers: IndexMap<String, String>,
}

/// One route of [`routed_fetch`].
#[derive(Clone, Default)]
pub struct Route {
    /// Default: `GET`.
    pub method: Option<String>,
    /// Matched against `pathname + search` (string = exact prefix of it).
    pub path: RoutePattern,
    /// Replies in order; the last one repeats.
    pub replies: Vec<Reply>,
}

/// What [`routed_fetch`] gives.
#[derive(Clone)]
pub struct RoutedFetch {
    pub fetch: FetchFn,
    pub seen: Rc<RefCell<Vec<SeenRequest>>>,
}

/// A `fetch` that answers each request from the first matching route. Unmatched requests fail.
pub fn routed_fetch(routes: Vec<Route>) -> RoutedFetch {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let counters = RefCell::new(vec![0_usize; routes.len()]);
    let fetch = {
        let seen = Rc::clone(&seen);
        fetch_fn(move |url, init| {
            let answer = answer(&routes, &counters, &seen, &url, init);
            async move { answer }
        })
    };
    RoutedFetch { fetch, seen }
}

fn answer(routes: &[Route], counters: &RefCell<Vec<usize>>, seen: &RefCell<Vec<SeenRequest>>, url: &str, init: RequestInit) -> Result<Response> {
    let url = Url::parse(url)?;
    let method = init.method.unwrap_or_else(|| "GET".to_owned()).to_uppercase();
    let headers = Headers::new(init.headers)?.iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
    let body = if init.body.is_none() {
        Value::Null
    } else {
        let text = init.body.text();
        rt::json::parse(&text).unwrap_or(Value::String(text))
    };
    seen.borrow_mut().push(SeenRequest { method: method.clone(), url: url.to_string(), headers, body });
    let target = format!("{}{}", url.pathname(), url.search());
    let found = routes.iter().enumerate().find(|(_, route)| {
        route.method.as_deref().unwrap_or("GET").to_uppercase() == method
            && match &route.path {
                RoutePattern::Text(prefix) => target.starts_with(prefix.as_str()),
                RoutePattern::Pattern(pattern) => pattern.test(&target),
            }
    });
    let Some((at, route)) = found else { return Err(Error::new(format!("unexpected request {method} {url}"))) };
    let index = {
        let mut counters = counters.borrow_mut();
        let index = counters[at];
        counters[at] += 1;
        index
    };
    let Some(reply) = route.replies.get(index).or(route.replies.last()) else {
        return Err(Error::type_error("Cannot read properties of undefined (reading 'status')"));
    };
    let status = reply.status.unwrap_or(200);
    json_response(status, reply.body.clone().filter(|_| status != 204), &reply.headers)
}

/// The options of a call answered by `fetch`: from now on it is the thread's global `fetch`, until the next call of this or
/// [`replay_options`](super::fixtures::vm_replay::replay_options), or the end of the test's thread.
pub fn call_options(fetch: &FetchFn) -> ProviderCallOptions {
    install_fetch(fetch)
}

pub static SAMPLE_BOOTSTRAP: LazyLock<BoxBootstrap> = LazyLock::new(|| BoxBootstrap {
    posix_script: "#!/bin/sh\nset -eu\ncurl -fsSL \"$ORQ_DAEMON_URL/api/boxes/agent/linux-x64\" -o /tmp/orq-agent && exec /tmp/orq-agent\n".into(),
    powershell_script: "Invoke-WebRequest $env:ORQ_DAEMON_URL -OutFile C:\\orq\\orq-agent.exe; & C:\\orq\\orq-agent.exe".into(),
    container_command: vec![
        "/bin/sh".into(),
        "-c".into(),
        "curl -fsSL \"$ORQ_DAEMON_URL/api/boxes/agent/linux-x64\" -o /tmp/orq-agent && exec /tmp/orq-agent".into(),
    ],
    env: IndexMap::from([
        ("ORQ_DAEMON_URL".to_owned(), "https://daemon.example.invalid".to_owned()),
        ("ORQ_BOOTSTRAP_TOKEN".to_owned(), "bootstrap-token-redacted".to_owned()),
    ]),
    cloud_init: "#cloud-config\nruncmd:\n  - [sh, -c, 'curl -fsSL https://daemon.example.invalid/x | sh']\n".into(),
    staged_posix_script: None,
});

/// The create request tests use, for `box_id` (default: `box-0123abcd`); TS's other overrides come by struct update
/// (`ProviderCreateRequest { size: …, ..sample_create_request(None) }`).
pub fn sample_create_request(box_id: Option<&str>) -> ProviderCreateRequest {
    let box_id = box_id.unwrap_or("box-0123abcd");
    ProviderCreateRequest {
        box_id: box_id.to_owned(),
        name: format!("orq-{box_id}"),
        kind: BoxKind::LinuxGpu,
        size: String::new(),
        region: String::new(),
        image: None,
        tags: IndexMap::from([("orquester-box".to_owned(), box_id.to_owned())]),
        bootstrap: SAMPLE_BOOTSTRAP.clone(),
        ssh_public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyOnlyForTests orq".into(),
        windows_password: None,
        lifetime_minutes: None,
        prepare: None,
    }
}

/// Shorthands of the adapter tests.
#[cfg(test)]
pub(crate) mod shorthand {
    use super::{Reply, Route, RoutePattern, SeenRequest};
    use orq_boxes_1::boxes::contracts::{ProviderCredentials, ProviderInstanceRef};
    use rt::Result;
    use serde::Serialize;
    use serde_json::{Value, json};
    use std::fmt::Debug;

    pub(crate) fn credentials<const N: usize>(fields: [(&str, &str); N]) -> ProviderCredentials {
        fields.into_iter().map(|(id, value)| (id.to_owned(), value.to_owned())).collect()
    }
    pub(crate) fn route(method: &str, path: impl Into<RoutePattern>, replies: impl IntoIterator<Item = Reply>) -> Route {
        Route { method: Some(method.to_owned()), path: path.into(), replies: replies.into_iter().collect() }
    }
    /// A reply with a status and a body.
    pub(crate) fn answer(status: u16, body: impl Into<String>) -> Reply {
        Reply { status: Some(status), body: Some(body.into()), ..Default::default() }
    }
    pub(crate) fn ok(body: impl Into<String>) -> Reply {
        answer(200, body)
    }
    /// A 429 that may be retried at once.
    pub(crate) fn throttled(body: &str) -> Reply {
        Reply { headers: [("retry-after".to_owned(), "0".to_owned())].into(), ..answer(429, body) }
    }
    pub(crate) fn plain(status: u16, body: &str) -> Reply {
        Reply { headers: [("content-type".to_owned(), "text/plain".to_owned())].into(), ..answer(status, body) }
    }
    /// The value as JSON, to compare with a `json!` literal.
    #[track_caller]
    pub(crate) fn js(value: &(impl Serialize + ?Sized)) -> Value {
        rt::json::to_value(value)
    }
    /// `items.map(row)` as a JSON array.
    pub(crate) fn rows<T>(items: &[T], row: impl Fn(&T) -> Value) -> Value {
        let rows: Vec<Value> = items.iter().map(|item| js(&row(item))).collect();
        json!(rows)
    }
    pub(crate) fn instance(fields: Value) -> ProviderInstanceRef {
        fields.as_object().cloned().unwrap()
    }
    /// `{ ...base, ...fields }`.
    pub(crate) fn with(base: &Value, fields: Value) -> Value {
        let mut all = base.as_object().cloned().unwrap();
        rt::json::spread(&mut all, &fields);
        Value::Object(all)
    }
    /// `assert.rejects(result, /…text…/)`.
    #[track_caller]
    pub(crate) fn assert_fails<T: Debug>(result: Result<T>, text: &str) {
        let error = result.unwrap_err();
        assert!(error.message().contains(text), "{error}");
    }
    pub(crate) fn of_method(seen: &[SeenRequest], method: &str) -> Vec<SeenRequest> {
        seen.iter().filter(|call| call.method == method).cloned().collect()
    }
    /// `<METHOD> <pathname>` of every request.
    pub(crate) fn lines(seen: &[SeenRequest]) -> Vec<String> {
        seen.iter().map(|call| format!("{} {}", call.method, rt::url::Url::parse(&call.url).unwrap().pathname())).collect()
    }
}
