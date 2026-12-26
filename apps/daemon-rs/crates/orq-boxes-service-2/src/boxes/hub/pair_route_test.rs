//! Port of apps/daemon/src/boxes/hub/pair-route.test.ts
//!
//! The pair route ([`box_routes::pair`]): outside the daemon's user auth, it answers a bring-your-own machine's pairing script for a live one-time code and
//! the same refusal for anything else.
use super::*;
use crate::boxes::hub::test_helpers::MemoryRecords;
use crate::boxes::service::byo::PairingRefusal;
use fastify::Inject;
use orq_boxes_service_1::boxes::hub::hub::{BoxHubDeps, create_box_hub};
use orq_root_2::devtools::redact_url_tokens;
use rt::testing::{TempDir, temp_dir};
use std::cell::RefCell;
use std::collections::VecDeque;

/// Answers `outcomes` in turn and keeps what it was asked.
struct Scripts {
    outcomes: RefCell<VecDeque<PairingScriptOutcome>>,
    seen: RefCell<Vec<(String, String)>>,
}
impl Scripts {
    fn new(outcomes: impl IntoIterator<Item = PairingScriptOutcome>) -> Rc<Self> {
        Rc::new(Self { outcomes: RefCell::new(outcomes.into_iter().collect()), seen: RefCell::default() })
    }
}
#[async_trait(?Send)]
impl BoxPairingScripts for Scripts {
    async fn pairing_script(&self, code: &str, client: &str) -> PairingScriptOutcome {
        self.seen.borrow_mut().push((code.into(), client.into()));
        self.outcomes.borrow_mut().pop_front().expect("an outcome")
    }
}

async fn app(pairing: Option<Rc<Scripts>>) -> (Fastify, TempDir) {
    let appdir = temp_dir("orq-pair-route-");
    let app = Fastify::default();
    app.register_websocket().await.unwrap();
    // The pair route never touches the hub.
    let hub = create_box_hub(BoxHubDeps::new(appdir.path(), MemoryRecords::new(), Rc::new(|_, _, _| panic!("the hub is not used")), Rc::new(Vec::new)));
    register_box_hub_routes(&app, hub, BoxHubRoutesOptions { pairing: pairing.map(|scripts| scripts as Rc<dyn BoxPairingScripts>) });
    (app, appdir)
}

fn refusal(status: u16, code: &str, message: &str, retry_after_seconds: Option<i64>) -> PairingScriptOutcome {
    PairingScriptOutcome::Refused(PairingRefusal { status, code: code.into(), message: message.into(), retry_after_seconds })
}

/// a live code answers the script, uncached; the code and the client reach the pairing source
#[rt::test]
async fn a_live_code_answers_the_script_uncached() {
    let script = "#!/bin/sh\necho paired\n";
    let scripts = Scripts::new([PairingScriptOutcome::Script { script: script.into(), content_type: "text/x-shellscript".into() }]);
    let (server, _appdir) = app(Some(scripts.clone())).await;
    let code = "abcdefghijklmnopqrstuvwx";
    let res = server.inject(Inject::get(box_routes::pair(code)).remote_address("203.0.113.7")).await.unwrap();
    assert_eq!(res.status_code, 200);
    assert_eq!(res.header("content-type"), Some("text/x-shellscript"));
    assert_eq!(res.header("cache-control"), Some("no-store"));
    assert_eq!(res.body(), script);
    assert_eq!(*scripts.seen.borrow(), [(code.to_owned(), "203.0.113.7".to_owned())]);
    server.close().await.unwrap();
}

/// refusals: 404 for any dead code, 429 with Retry-After when throttled, 404 without pairing at all
#[rt::test]
async fn refusals_say_nothing_about_the_code() {
    let scripts = Scripts::new([
        refusal(404, "PAIRING_NOT_FOUND", "This pairing command is not valid any more.", None),
        refusal(429, "PAIRING_THROTTLED", "Too many failed pairing attempts.", Some(120)),
    ]);
    let (server, _appdir) = app(Some(scripts)).await;
    let missing = server.inject(Inject::get(box_routes::pair("nope"))).await.unwrap();
    assert_eq!(missing.status_code, 404);
    assert_eq!(missing.json().unwrap()["code"], "PAIRING_NOT_FOUND");
    let throttled = server.inject(Inject::get(box_routes::pair("nope"))).await.unwrap();
    assert_eq!(throttled.status_code, 429);
    assert_eq!(throttled.header("retry-after"), Some("120"));
    server.close().await.unwrap();

    let (bare, _appdir) = app(None).await;
    assert_eq!(bare.inject(Inject::get(box_routes::pair(&"x".repeat(24)))).await.unwrap().status_code, 404);
    bare.close().await.unwrap();
}

/// pairing URLs use the public route and redact the secret code from logs
#[rt::test]
async fn pairing_urls_are_public_and_redacted() {
    assert_eq!(box_routes::pair("c0de"), "/api/boxes/pair/c0de");
    assert_eq!(redact_url_tokens("/api/boxes/pair/AbC_123-xyz?x=1"), "/api/boxes/pair/[redacted]?x=1");
    assert_eq!(redact_url_tokens("/api/boxes/agent/linux-x64"), "/api/boxes/agent/linux-x64");
}
