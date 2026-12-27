//! What every adapter relies on in `http.ts`, `vm-common.ts` and `gpu-common.ts` and no TS test covers: retries, waits, error
//! texts, odd timestamps.
use super::super::{gpu_common::checked_iso_time, vastai::vastai_adapter, vultr::vultr_adapter};
use super::{ProviderHttpError, ProviderRequest, provider_error_message, provider_request};
use orq_api_5::api_pkg::BoxKind;
use orq_boxes_1::boxes::contracts::{ProviderCallOptions, ProviderCreateRequest, ProviderCredentials};
use rt::abort::AbortController;
use rt::fetch::{FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

type Seen = Rc<RefCell<Vec<(i64, String, String)>>>;

/// Answers the nth request with `answer(n, url)`; records when each came, its method and its URL.
fn answering(answer: impl Fn(usize, &str) -> Result<Response> + 'static) -> (Seen, FetchOverrideGuard) {
    rt::time::mock_now(1_760_000_000_000);
    let seen = Seen::default();
    let record = seen.clone();
    let guard = override_fetch(fetch_fn(move |url, init| {
        let n = record.borrow().len();
        record.borrow_mut().push((rt::time::now_ms(), init.method.unwrap_or_default(), url.clone()));
        let answer = answer(n, &url);
        async move { answer }
    }));
    (seen, guard)
}
fn reply(status: u16, body: &str, headers: &[(&str, &str)]) -> Result<Response> {
    Response::new(body, ResponseInit { status, headers: headers.to_vec().into(), ..Default::default() })
}
fn options() -> (AbortController, ProviderCallOptions) {
    let controller = AbortController::new();
    let options = ProviderCallOptions { signal: controller.signal() };
    (controller, options)
}
fn read() -> ProviderRequest {
    ProviderRequest { url: "https://api.example/x".into(), ..Default::default() }
}
fn waits(seen: &Seen) -> Vec<i64> {
    seen.borrow().windows(2).map(|pair| pair[1].0 - pair[0].0).collect()
}

#[rt::test(paused)]
async fn retries_wait_what_the_provider_asks_and_back_off_otherwise() {
    let (seen, _fetch) = answering(|n, _| match n {
        0 => reply(429, "", &[("Retry-After", "3")]),
        1 => reply(503, "", &[("Retry-After", "3600")]),
        2 => Err(Error::type_error("fetch failed")),
        _ => reply(200, r#"{"ok":true}"#, &[]),
    });
    let (_controller, options) = options();
    let answer = provider_request("Acme", read(), &options).await.unwrap();
    assert_eq!(answer.data, json!({ "ok": true }));
    assert_eq!(waits(&seen), [3_000, 20_000, 2_000]);
}

#[rt::test(paused)]
async fn the_last_failure_carries_the_status_and_the_body() {
    let (seen, _fetch) = answering(|_, _| reply(500, "  down for maintenance \n", &[]));
    let (_controller, options) = options();
    let error = provider_request("Acme", read(), &options).await.unwrap_err();
    assert_eq!(waits(&seen), [500, 1_000, 2_000]);
    let expected = ProviderHttpError::new("Acme", 500, "Acme: down for maintenance", json!("  down for maintenance \n"));
    assert_eq!(error.downcast_ref::<ProviderHttpError>(), Some(&expected));
}

#[rt::test(paused)]
async fn one_attempt_is_not_retried_and_no_answer_is_status_0() {
    let (seen, _fetch) = answering(|_, _| Err(Error::type_error("fetch failed")));
    let (_controller, options) = options();
    let error = provider_request("Acme", ProviderRequest { attempts: Some(1), ..read() }, &options).await.unwrap_err();
    assert_eq!(seen.borrow().len(), 1);
    assert_eq!(error.downcast_ref::<ProviderHttpError>(), Some(&ProviderHttpError::new("Acme", 0, "Acme: fetch failed", Value::Null)));
}

#[rt::test(paused)]
async fn an_abort_ends_the_wait_with_its_own_reason() {
    let (seen, _fetch) = answering(|_, _| reply(503, "", &[]));
    let (controller, options) = options();
    let call = rt::spawn(async move { provider_request("Acme", read(), &options).await.map(|_| ()) });
    rt::time::sleep(100).await;
    controller.abort_with(Error::new("the owner left"));
    assert_eq!(call.await.unwrap_err().message(), "the owner left");
    assert_eq!(seen.borrow().len(), 1);
}

#[test]
fn error_messages_come_from_the_common_body_shapes() {
    for (body, expected) in [
        (json!({ "error": { "message": " bad key " }, "message": "other" }), "bad key"),
        (json!({ "error": "  ", "message": "other" }), "other"),
        (json!({ "detail": 5, "title": "Forbidden" }), "Forbidden"),
        (json!({ "errors": ["first", "second"] }), "first"),
        (json!({ "errors": [{ "detail": "quota" }] }), "quota"),
        (json!({ "errors": { "name": ["taken"] } }), "HTTP 422"),
        (json!("   "), "HTTP 422"),
        (json!(["text"]), "HTTP 422"),
        (Value::Null, "HTTP 422"),
    ] {
        assert_eq!(provider_error_message(&body, "HTTP 422"), expected, "{body}");
    }
    assert_eq!(provider_error_message(&json!("é".repeat(301)), ""), "é".repeat(300));
}

/// `new Date(value).toISOString()` throws out of a date's range: the listing fails, no box loses its creation time silently.
#[rt::test]
async fn a_start_date_out_of_range_fails_the_listing() {
    assert_eq!(checked_iso_time(&json!(1_760_000_000)).unwrap().as_deref(), Some("2025-10-09T08:53:20.000Z"));
    assert_eq!(checked_iso_time(&json!(0)).unwrap(), None);
    let (_seen, _fetch) = answering(|_, _| {
        reply(200, r#"{"instances":[{"id":1,"label":"orq-box-000001","start_date":1760000000000000000}],"next_token":null}"#, &[])
    });
    let (_controller, options) = options();
    let error = vastai_adapter().list_managed(&key(), &options).await.unwrap_err();
    assert_eq!((error.name(), error.message()), ("RangeError", "Invalid time value"));
}

/// Vultr answering a script without an id (`null`) leaves nothing to delete when the instance is refused.
#[rt::test]
async fn a_refused_instance_without_a_script_id_deletes_nothing() {
    let (seen, _fetch) = answering(|_, url| {
        if url.ends_with("/startup-scripts") {
            reply(201, r#"{"startup_script":{"id":null}}"#, &[])
        } else if url.ends_with("/instances") {
            reply(400, r#"{"error":"no capacity"}"#, &[])
        } else {
            reply(200, "{}", &[])
        }
    });
    let request = ProviderCreateRequest {
        box_id: "box-000001".into(),
        name: "orq-box-000001".into(),
        kind: BoxKind::Windows,
        size: "vc2-2c-4gb".into(),
        region: "ewr".into(),
        image: Some("501".into()),
        tags: Default::default(),
        bootstrap: Default::default(),
        ssh_public_key: String::new(),
        windows_password: None,
        lifetime_minutes: None,
        prepare: None,
    };
    let (_controller, options) = options();
    let error = vultr_adapter().create(&key(), &request, &options).await.unwrap_err();
    assert_eq!(error.message(), "Vultr: no capacity");
    assert_eq!(seen.borrow().iter().map(|(_, method, _)| method.clone()).collect::<Vec<_>>(), ["GET", "POST", "POST"]);
}

fn key() -> ProviderCredentials {
    ProviderCredentials::from([("apiKey".to_owned(), "key".to_owned())])
}
