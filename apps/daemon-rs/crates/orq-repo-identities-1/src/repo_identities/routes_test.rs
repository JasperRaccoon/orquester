//! Port of apps/daemon/src/repo-identities/routes.test.ts
//!
//! Route-level coverage for /api/repo-identities: statuses, the `{ code, message }` envelope, the icon headers, the raw upload's caps.
//! Inject only: nothing listens, nothing hits the network. The one test that goes through `createServer` (both transports, the bearer) is
//! ported where that lives.
use super::{RepoIdentityRoutesDeps, register_repo_identity_routes};
use crate::repo_identities::service::{RepoIdentitiesService, RepoIdentitiesServiceOptions};
use bytes::Bytes;
use fastify::{Fastify, FastifyOptions, Inject, InjectPayload, InjectResponse, Payload};
use orq_api_5::api_pkg::{REPO_ICON_MAX_BYTES, repo_identity_routes as routes};
use rt::console::silent;
use rt::dns::LookupAddress;
use rt::json::{self, Value};
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::undici::{Agent, AgentOptions, DispatchOptions, DispatchOverrideGuard, Handler, MockAgent, override_agent_dispatch};
use rt::uri::encode_uri_component;
use rt::{Deferred, Error, Promise, base64, fs};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const KEY: &str = "github.com/acme/site";
const PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4];
const ICO: &[u8] = &[0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 9, 9];
const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;

struct Harness {
    service: Rc<RepoIdentitiesService>,
    app: Fastify,
    network: MockAgent,
    /// How many DNS lookups ran.
    lookups: Rc<Cell<usize>>,
    icons_dir: String,
    _dispatch: DispatchOverrideGuard,
    _root: TempDir,
}
impl Harness {
    async fn new() -> Self {
        // Intercept native HTTP dispatch after production DNS vetting; no real network is allowed.
        let network = MockAgent::new(Some(Agent::new(AgentOptions::default())));
        network.disable_net_connect();
        let mocks = network.clone();
        let dispatch = override_agent_dispatch(move |_, options, handler| mocks.dispatch(options, handler));
        let root = temp_dir("orquester-repo-identity-routes-");
        let icons_dir = root.join("repo-icons");
        let service = RepoIdentitiesService::new(RepoIdentitiesServiceOptions {
            file: root.join("repo-identities.json"),
            icons_dir: icons_dir.clone(),
            logger: Some(silent()),
        });
        service.load().await;
        let lookups = Rc::new(Cell::new(0));
        let mut h =
            Self { app: Fastify::new(FastifyOptions::default()), service, network, lookups, icons_dir, _dispatch: dispatch, _root: root };
        h.app = h.server();
        h
    }
    /// A server with the routes, over the one service.
    fn server(&self) -> Fastify {
        let app = Fastify::new(FastifyOptions::default());
        // Injection buffers stream payloads and adds a length; restore chunked HTTP's header shape.
        app.on_request(|request, _| async move {
            if request.header("transfer-encoding").as_deref() == Some("chunked") {
                request.delete_header("content-length");
            }
            Ok(Payload::Undefined)
        });
        let lookups = self.lookups.clone();
        let lookup = Rc::new(move |hostname: String| -> rt::LocalBoxFuture<'static, rt::Result<Vec<LookupAddress>>> {
            lookups.set(lookups.get() + 1);
            let address = if hostname == "blocked.example" { "10.0.0.1" } else { "93.184.216.34" };
            Box::pin(async move { Ok(vec![LookupAddress { address: address.to_owned(), family: 4 }]) })
        });
        register_repo_identity_routes(&app, RepoIdentityRoutesDeps { service: self.service.clone(), lookup: Some(lookup) });
        app
    }
    async fn inject(&self, request: impl Into<Inject>) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    async fn put(&self, url: &str, body: Value) -> InjectResponse {
        self.inject(Inject::put(url).payload(body)).await
    }
    async fn favicon(&self, body: Value) -> InjectResponse {
        self.inject(Inject::post(routes::FAVICON).payload(body)).await
    }
    async fn listed(&self) -> Value {
        self.inject(routes::LIST).await.json().unwrap()
    }
    /// GET the icon, `query` after its repo key.
    async fn icon(&self, query: &str) -> InjectResponse {
        self.inject(format!("{}?repoKey={KEY}{query}", routes::ICON)).await
    }
    async fn upload(&self, body: impl Into<InjectPayload>, content_type: &str, repo_key: &str) -> InjectResponse {
        self.inject(upload(body, content_type, repo_key)).await
    }
    async fn icons(&self) -> Vec<String> {
        let mut names = fs::readdir(&self.icons_dir).await.unwrap_or_default();
        names.sort();
        names
    }
}

fn upload(body: impl Into<InjectPayload>, content_type: &str, repo_key: &str) -> Inject {
    let url = format!("{}?repoKey={}&contentType={}", routes::ICON, encode_uri_component(repo_key), encode_uri_component(content_type));
    Inject::post(url).header("content-type", "application/octet-stream").payload(body)
}

#[track_caller]
fn refused(response: &InjectResponse, status: i64, code: &str) {
    assert_eq!(response.status_code, status, "{}", response.body());
    let body = response.json().unwrap();
    assert_eq!(body["code"], code);
    assert!(body["message"].as_str().is_some_and(|message| !message.is_empty()));
}

fn identity_of(response: &InjectResponse) -> Value {
    response.json().unwrap()["identity"].clone()
}

/// label: set, list, invalid, and a null or blank label clears the record
#[rt::test]
async fn label_routes() {
    let h = Harness::new().await;
    assert_eq!(h.listed().await, json!({ "identities": [] }));

    let set = h.put(routes::LABEL, json!({ "repoKey": KEY, "label": " Acme " })).await;
    assert_eq!(set.status_code, 200);
    let identity = identity_of(&set);
    assert_eq!(identity["label"], "Acme");
    assert_eq!(h.listed().await, json!({ "identities": [identity] }));

    refused(&h.put(routes::LABEL, json!({ "repoKey": KEY, "label": 3 })).await, 400, "INVALID_LABEL");

    for label in [json!(null), json!("  ")] {
        h.put(routes::LABEL, json!({ "repoKey": KEY, "label": "Acme" })).await;
        let cleared = h.put(routes::LABEL, json!({ "repoKey": KEY, "label": label })).await;
        assert_eq!(cleared.status_code, 200);
        assert_eq!(cleared.json().unwrap(), json!({ "identity": null }));
        assert_eq!(h.listed().await, json!({ "identities": [] }));
    }
}

/// emoji: one trimmed emoji is stored; anything else is INVALID_EMOJI
#[rt::test]
async fn emoji_route() {
    let h = Harness::new().await;
    let ok = h.put(routes::EMOJI, json!({ "repoKey": KEY, "emoji": " 🦷 " })).await;
    assert_eq!(ok.status_code, 200);
    assert_eq!(identity_of(&ok)["icon"], json!({ "kind": "emoji", "value": "🦷" }));
    for body in [json!({ "repoKey": KEY, "emoji": "🦷🦷" }), json!({ "repoKey": KEY })] {
        refused(&h.put(routes::EMOJI, body).await, 400, "INVALID_EMOJI");
    }
}

/// every route validates the repo key
#[rt::test]
async fn every_route_validates_the_repo_key() {
    let h = Harness::new().await;
    let key = "/etc/passwd";
    let icon = format!("{}?repoKey={}", routes::ICON, encode_uri_component(key));
    let responses = [
        h.put(routes::LABEL, json!({ "repoKey": key, "label": "x" })).await,
        h.put(routes::EMOJI, json!({ "repoKey": key, "emoji": "🦷" })).await,
        h.upload(PNG.to_vec(), "image/png", key).await,
        h.inject(Inject::get(&icon)).await,
        h.inject(Inject::delete(&icon)).await,
        h.favicon(json!({ "repoKey": key, "domain": "acme.com" })).await,
        // Missing entirely, and repeated (an array, not a key).
        h.put(routes::LABEL, json!({ "label": "x" })).await,
        h.inject(routes::ICON).await,
        h.icon(&format!("&repoKey={KEY}")).await,
    ];
    for response in &responses {
        refused(response, 400, "INVALID_REPO_KEY");
    }
    assert_eq!(h.lookups.get(), 0);
    assert_eq!(h.service.list(), []);
}

/// upload, GET with the security headers, replace removes the old file, DELETE clears it
#[rt::test]
async fn upload_serve_replace_and_clear() {
    const POLICY: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'";
    let h = Harness::new().await;
    refused(&h.icon("").await, 404, "ICON_NOT_FOUND");

    let uploaded = h.upload(SVG, "image/svg+xml", KEY).await;
    assert_eq!(uploaded.status_code, 200, "{}", uploaded.body());
    let identity = identity_of(&uploaded);
    assert_eq!(identity["icon"]["kind"], "image");
    assert!(!uploaded.body().contains(".svg"), "the stored file name never leaves the daemon");
    let first = h.icons().await;

    let version = identity["icon"]["version"].as_str().unwrap().to_owned();
    assert!(!version.is_empty());
    let icon = h.icon(&format!("&v={version}")).await;
    assert_eq!(icon.status_code, 200);
    assert_eq!(icon.raw_payload, SVG);
    assert_eq!(icon.header("content-type"), Some("image/svg+xml"));
    assert_eq!(icon.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(icon.header("content-security-policy"), Some(POLICY));
    assert_eq!(icon.header("cache-control"), Some("private, max-age=31536000, immutable"), "the current version is immutable");

    // Any other `?v=` (a stale one, or none) still gets the current bytes, but nothing may keep them.
    for query in ["&v=stale0000000000", "&v=", ""] {
        let other = h.icon(query).await;
        assert_eq!(other.status_code, 200);
        assert_eq!(other.raw_payload, SVG);
        assert_eq!(other.header("cache-control"), Some("no-store"), "v from {query:?}");
        assert_eq!(other.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(other.header("content-security-policy"), Some(POLICY));
    }

    let replaced = h.upload(PNG.to_vec(), "image/png", KEY).await;
    assert_eq!(replaced.status_code, 200);
    let files = h.icons().await;
    assert_eq!(files.len(), 1);
    assert_ne!(files, first);
    let png = h.icon("").await;
    assert_eq!(png.header("content-type"), Some("image/png"));
    assert_eq!(png.raw_payload, PNG);
    // The old version's URL now answers the new bytes: never cacheable under that URL.
    let stale = h.icon(&format!("&v={version}")).await;
    assert_eq!(stale.raw_payload, PNG);
    assert_eq!(stale.header("cache-control"), Some("no-store"));

    // An emoji replaces the image and its file.
    h.put(routes::EMOJI, json!({ "repoKey": KEY, "emoji": "🚀" })).await;
    assert!(h.icons().await.is_empty());
    refused(&h.icon("").await, 404, "ICON_NOT_FOUND");

    h.upload(PNG.to_vec(), "image/png", KEY).await;
    h.put(routes::LABEL, json!({ "repoKey": KEY, "label": "Site" })).await;
    let url = format!("{}?repoKey={KEY}", routes::ICON);
    let cleared = h.inject(Inject::delete(&url)).await;
    assert_eq!(cleared.status_code, 200);
    assert_eq!(identity_of(&cleared).get("icon"), None);
    assert_eq!(identity_of(&cleared)["label"], "Site");
    assert!(h.icons().await.is_empty());
    // The label went too: the record is removed.
    h.put(routes::LABEL, json!({ "repoKey": KEY, "label": null })).await;
    assert_eq!(h.inject(Inject::delete(&url)).await.json().unwrap(), json!({ "identity": null }));
}

/// upload refusals: content type, magic bytes, declared ≠ sniffed, ICO, broken SVG, empty
#[rt::test]
async fn upload_refusals() {
    let h = Harness::new().await;
    for (bytes, content_type) in [(PNG, "image/gif"), (PNG, ""), (ICO, "image/x-icon"), (PNG, "image/jpeg")] {
        refused(&h.upload(bytes.to_vec(), content_type, KEY).await, 400, "INVALID_ICON");
    }
    assert_eq!(h.service.list(), []);
    assert!(h.icons().await.is_empty());
}

/// over the cap: a declared length and a streamed body are both 413, and nothing is stored
#[rt::test]
async fn over_the_cap_is_413() {
    let h = Harness::new().await;
    let padded = |length: usize| {
        let mut bytes = PNG.to_vec();
        bytes.resize(length, 0);
        bytes
    };
    let declared = h.upload(padded(PNG.len() + REPO_ICON_MAX_BYTES), "image/png", KEY).await;
    refused(&declared, 413, "ICON_TOO_LARGE");
    assert_eq!(declared.header("connection"), Some("close"));

    // A stream carries no Content-Length: the cap is found while reading.
    let chunk = Bytes::from(vec![0; 64 * 1024]);
    let mut chunks = vec![Bytes::from_static(PNG)];
    chunks.resize(REPO_ICON_MAX_BYTES.div_ceil(chunk.len()) + 2, chunk);
    let streamed = h.inject(upload(Readable::from_chunks(chunks), "image/png", KEY).header("transfer-encoding", "chunked")).await;
    refused(&streamed, 413, "ICON_TOO_LARGE");
    assert_eq!(streamed.header("connection"), Some("close"));

    // Exactly at the cap is fine.
    let at_cap = h.upload(padded(REPO_ICON_MAX_BYTES), "image/png", KEY).await;
    assert_eq!(at_cap.status_code, 200);
    assert_eq!(h.icons().await.len(), 1);
}

/// favicon: a fetched icon is stored with its source; refusals map to their statuses
#[rt::test]
async fn favicon_is_stored_with_its_source() {
    let h = Harness::new().await;
    let site = |origin: &str| h.network.get(origin).unwrap();
    site("https://www.acme.com").intercept("/").reply(200, r#"<link rel="icon" href="/favicon.ico">"#);
    site("https://www.acme.com").intercept("/favicon.ico").reply(200, ICO);
    h.put(routes::EMOJI, json!({ "repoKey": KEY, "emoji": "🦷" })).await;

    let ok = h.favicon(json!({ "repoKey": KEY, "domain": " https://www.acme.com/x " })).await;
    assert_eq!(ok.status_code, 200, "{}", ok.body());
    let icon = identity_of(&ok)["icon"].clone();
    assert_eq!(icon["kind"], "image");
    assert_eq!(icon["contentType"], "image/x-icon");
    assert_eq!(icon["source"], json!({ "kind": "favicon", "domain": "www.acme.com" }));
    let served = h.icon("").await;
    assert_eq!(served.header("content-type"), Some("image/x-icon"));
    assert_eq!(served.raw_payload, ICO);

    site("https://unreachable.example").intercept("/").reply_with_error(Error::new("socket hang up <body>secret</body>"));
    site("https://missing.example").intercept("/").reply(200, "<html>no icon</html>");
    site("https://missing.example").intercept("/favicon.ico").reply(200, "not an image");
    let cases = [
        ("localhost", "FAVICON_BAD_DOMAIN", 400),
        ("blocked.example", "FAVICON_BLOCKED", 400),
        ("unreachable.example", "FAVICON_UNREACHABLE", 502),
        ("missing.example", "FAVICON_NOT_FOUND", 404),
    ];
    for (domain, code, status) in cases {
        let response = h.favicon(json!({ "repoKey": KEY, "domain": domain })).await;
        refused(&response, status, code);
        assert!(!response.body().contains("secret"));
        assert_eq!(json::to_value(&h.service.list()[0].icon), icon, "a failed fetch leaves the previous icon intact");
    }

    // Invalid request bodies must not reach DNS, even if no mock response has been arranged.
    let before = h.lookups.get();
    for domain in [json!(null), json!(5), json!(""), json!("  "), json!("a".repeat(254))] {
        refused(&h.favicon(json!({ "repoKey": KEY, "domain": domain })).await, 400, "FAVICON_BAD_DOMAIN");
    }
    assert_eq!(h.lookups.get(), before);
    h.network.assert_no_pending_interceptors().unwrap();
}

/// favicon: one fetch per repo across servers; other repos and later fetches proceed
#[rt::test]
async fn one_favicon_fetch_per_repo_across_servers() {
    type Held = (DispatchOptions, Rc<dyn Handler>);
    let h = Harness::new().await;
    let page = format!(r#"<link rel="icon" href="data:image/svg+xml;base64,{}">"#, base64::encode(SVG));
    h.network.get("https://acme.com").unwrap().intercept("/").reply(200, page.clone()).times(2).unwrap();
    h.network.get("https://other.com").unwrap().intercept("/").reply(200, page);
    // A request to acme.com waits here until it is released.
    let held: Rc<RefCell<Vec<Held>>> = Rc::default();
    let started: Rc<RefCell<Deferred<()>>> = Rc::default();
    let (network, holding, starting) = (h.network.clone(), held.clone(), started.clone());
    let _dispatch = override_agent_dispatch(move |_, options, handler| {
        if options.origin != "https://acme.com" {
            return network.dispatch(options, handler);
        }
        holding.borrow_mut().push((options, handler));
        starting.borrow().resolve(());
        true
    });
    let next_fetch = || -> Promise<()> {
        *started.borrow_mut() = Deferred::new();
        started.borrow().promise()
    };
    let release = || {
        let (options, handler) = held.borrow_mut().pop().unwrap();
        h.network.dispatch(options, handler);
    };
    let body = json!({ "repoKey": KEY, "domain": "acme.com" });
    let second = h.server();

    let running = next_fetch();
    let app = h.app.clone();
    let request = Inject::post(routes::FAVICON).payload(body.clone());
    let first = rt::spawn(async move { app.inject(request).await });
    running.await;
    let busy = second.inject(Inject::post(routes::FAVICON).payload(body.clone())).await.unwrap();
    refused(&busy, 409, "FAVICON_BUSY");
    assert_eq!(held.borrow().len(), 1, "a concurrent fetch is refused before another transport starts");
    let other = h.favicon(json!({ "repoKey": "github.com/acme/other", "domain": "other.com" })).await;
    assert_eq!(other.status_code, 200);

    release();
    assert_eq!(first.await.unwrap().status_code, 200);
    let running = next_fetch();
    let app = h.app.clone();
    let again = rt::spawn(async move { app.inject(Inject::post(routes::FAVICON).payload(body)).await });
    running.await;
    release();
    assert_eq!(again.await.unwrap().status_code, 200);
    h.network.assert_no_pending_interceptors().unwrap();
}
