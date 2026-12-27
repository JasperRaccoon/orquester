//! Port of apps/daemon/src/boxes/providers/fixtures/vm-replay.ts
//!
//! Test support for the VM provider adapters: a `fetch` that answers from recorded, redacted provider responses
//! (`fixtures/<provider>/*.json`) and records every request so tests can assert what the adapter sent.
use indexmap::IndexMap;
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{BoxBootstrap, ProviderCallOptions, ProviderCreateRequest};
use rt::abort::AbortSignal;
use rt::fetch::{BodyInit, FetchFn, FetchOverrideGuard, Headers, RequestInit, Response, ResponseInit, fetch_fn, override_fetch};
use rt::{Error, Regex, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// A recorded response body, parsed: `fixtures/<provider>/<name>.json`.
#[track_caller]
pub fn fixture(provider: &str, name: &str) -> Value {
    let text = rt::testing::fixture(&format!("boxes/providers/fixtures/{provider}/{name}.json"));
    rt::json::parse(&text).unwrap_or_else(|error| panic!("{provider}/{name}: {error}"))
}

/// TS `string | RegExp` of a route: pass `"…".into()` or `rt::re!(…).clone().into()`.
#[derive(Clone)]
pub enum RoutePattern {
    Text(String),
    Pattern(Regex),
}
impl Default for RoutePattern {
    fn default() -> Self {
        RoutePattern::Text(String::new())
    }
}
impl From<&str> for RoutePattern {
    fn from(text: &str) -> Self {
        RoutePattern::Text(text.to_owned())
    }
}
impl From<String> for RoutePattern {
    fn from(text: String) -> Self {
        RoutePattern::Text(text)
    }
}
impl From<Regex> for RoutePattern {
    fn from(pattern: Regex) -> Self {
        RoutePattern::Pattern(pattern)
    }
}
impl From<&Regex> for RoutePattern {
    fn from(pattern: &Regex) -> Self {
        RoutePattern::Pattern(pattern.clone())
    }
}

/// One answer of [`replay_fetch`]: `ReplayRoute { method: "GET".into(), url: url.into(), ..Default::default() }`.
#[derive(Clone, Default)]
pub struct ReplayRoute {
    pub method: String,
    /// Exact URL (query included), or a pattern tested against the full URL.
    pub url: RoutePattern,
    /// Default: 200.
    pub status: Option<u16>,
    /// JSON body (serialized) or, for a string, text body (sent as is). `None`: empty body.
    pub body: Option<Value>,
    pub headers: IndexMap<String, String>,
    /// How many requests this route answers; default 1. `f64::INFINITY` for repeated reads.
    pub times: Option<f64>,
}

/// A request [`replay_fetch`] saw.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    /// Names in lower case.
    pub headers: IndexMap<String, String>,
    /// Parsed JSON when the body was JSON, else the raw text; `Null` when there was none.
    pub body: Value,
    pub raw_body: Option<String>,
}

struct Remaining {
    route: ReplayRoute,
    left: f64,
}

/// What [`replay_fetch`] gives. A clone is the same replay.
#[derive(Clone)]
pub struct Replay {
    pub fetch: FetchFn,
    pub requests: Rc<RefCell<Vec<RecordedRequest>>>,
    remaining: Rc<RefCell<Vec<Remaining>>>,
}
impl Replay {
    /// Routes that still expect requests (`times` not used up, infinite ones excluded).
    pub fn pending(&self) -> Vec<ReplayRoute> {
        self.remaining.borrow().iter().filter(|entry| entry.left > 0.0 && entry.left.is_finite()).map(|entry| entry.route.clone()).collect()
    }
    /// `requests[index]`.
    #[track_caller]
    pub fn request(&self, index: usize) -> RecordedRequest {
        self.requests.borrow().get(index).cloned().unwrap_or_else(|| panic!("no request {index}"))
    }
}

/// A fetch that answers each request with the first route that matches its method and URL and still has uses left. Unmatched
/// requests fail, with the request line in the message.
pub fn replay_fetch(routes: Vec<ReplayRoute>) -> Replay {
    let remaining = routes.into_iter().map(|route| Remaining { left: route.times.unwrap_or(1.0), route }).collect();
    let (remaining, requests) = (Rc::new(RefCell::new(remaining)), Rc::new(RefCell::new(Vec::new())));
    let fetch = {
        let (remaining, requests) = (Rc::clone(&remaining), Rc::clone(&requests));
        fetch_fn(move |url, init| {
            let answer = answer(&remaining, &requests, url, init);
            async move { answer }
        })
    };
    Replay { fetch, requests, remaining }
}

fn answer(remaining: &RefCell<Vec<Remaining>>, requests: &RefCell<Vec<RecordedRequest>>, url: String, init: RequestInit) -> Result<Response> {
    let method = init.method.unwrap_or_else(|| "GET".to_owned()).to_uppercase();
    let headers = Headers::new(init.headers)?.iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
    let raw_body = match init.body {
        BodyInit::Text(text) => Some(text),
        _ => None,
    };
    let body = raw_body.as_ref().map_or(Value::Null, |text| rt::json::parse(text).unwrap_or_else(|_| text.as_str().into()));
    requests.borrow_mut().push(RecordedRequest { method: method.clone(), url: url.clone(), headers, body, raw_body });
    let mut remaining = remaining.borrow_mut();
    let entry = remaining.iter_mut().find(|entry| {
        entry.left > 0.0
            && entry.route.method.to_uppercase() == method
            && match &entry.route.url {
                RoutePattern::Text(text) => *text == url,
                RoutePattern::Pattern(pattern) => pattern.test(&url),
            }
    });
    let Some(entry) = entry else { return Err(Error::new(format!("replayFetch: no route for {method} {url}"))) };
    entry.left -= 1.0;
    let route = &entry.route;
    let text = match &route.body {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(body) => rt::json::stringify(body),
    };
    let status = route.status.unwrap_or(200);
    json_response(status, (status != 204 && status != 304).then_some(text), &route.headers)
}

/// `new Response(body, { status, headers: { "content-type": "application/json", ...headers } })`.
pub(crate) fn json_response(status: u16, body: Option<String>, headers: &IndexMap<String, String>) -> Result<Response> {
    let mut all = IndexMap::from([("content-type".to_owned(), "application/json".to_owned())]);
    all.extend(headers.clone());
    let headers = all.into_iter().collect::<Vec<_>>().into();
    Response::new(body, ResponseInit { status, headers, ..Default::default() })
}

/// The options of a call answered by `replay`: from now on the thread's global `fetch` is `replay.fetch`, until the next call of
/// this or [`call_options`](super::super::gpu_testing::call_options), or the end of the test's thread.
pub fn replay_options(replay: &Replay) -> ProviderCallOptions {
    install_fetch(&replay.fetch)
}

/// Replaces the global `fetch` for the rest of the test, and gives call options with TS's 10 s deadline.
pub(crate) fn install_fetch(fetch: &FetchFn) -> ProviderCallOptions {
    thread_local!(static MOCK: RefCell<Option<FetchOverrideGuard>> = const { RefCell::new(None) });
    let previous = MOCK.replace(Some(override_fetch(fetch.clone())));
    drop(previous);
    ProviderCallOptions { signal: AbortSignal::timeout(10_000) }
}

/// A bootstrap with recognizable bodies, so tests can find it in request payloads.
pub fn test_bootstrap() -> BoxBootstrap {
    BoxBootstrap {
        posix_script: "#!/bin/sh\necho orq-bootstrap-posix\n".into(),
        powershell_script: "Write-Output 'orq-bootstrap-ps1'\n".into(),
        container_command: vec!["/bin/sh".into(), "-c".into(), "echo orq-bootstrap-posix".into()],
        env: IndexMap::from([("ORQ_BOOTSTRAP".to_owned(), "1".to_owned())]),
        cloud_init: "#cloud-config\nruncmd:\n  - [sh, -c, 'echo orq-bootstrap-posix']\n".into(),
        staged_posix_script: None,
    }
}

pub const TEST_BOX_ID: &str = "0a1b2c3d4e5f";

/// The standard create request tests use; the other provider-specific fields come by struct update
/// (`ProviderCreateRequest { image: …, ..test_create_request(size, region) }`).
pub fn test_create_request(size: &str, region: &str) -> ProviderCreateRequest {
    ProviderCreateRequest {
        box_id: TEST_BOX_ID.to_owned(),
        name: format!("orq-{TEST_BOX_ID}"),
        kind: BoxKind::Linux,
        size: size.to_owned(),
        region: region.to_owned(),
        image: None,
        tags: IndexMap::from([("orquester-box".to_owned(), TEST_BOX_ID.to_owned())]),
        bootstrap: test_bootstrap(),
        ssh_public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOrqTestKeyOnlyForFixtures orq-box".into(),
        windows_password: None,
        lifetime_minutes: None,
        prepare: None,
    }
}
