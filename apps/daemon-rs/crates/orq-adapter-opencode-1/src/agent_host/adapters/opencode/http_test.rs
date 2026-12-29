//! The client over a fake `fetch`: what it sends, and what it makes of the answers of the `opencode` fixtures.
use super::*;
use rt::fetch::{BodyInit, Headers, fetch_fn};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

type Calls = Rc<RefCell<Vec<(String, RequestInit)>>>;

fn client(status: u16, body: &'static str) -> (OpenCodeClient, Calls) {
    let calls = Calls::default();
    let seen = calls.clone();
    let fetch_impl = fetch_fn(move |url, init| {
        seen.borrow_mut().push((url, init));
        async move { if status == 204 { Response::new((), status) } else { Response::new(body, status) } }
    });
    let options = OpenCodeClientOptions {
        base_url: "http://opencode.test//".to_owned(),
        directory: "/repo a".to_owned(),
        server_password: Some("pw".to_owned()),
        signal: None,
        fetch_impl: Some(fetch_impl),
    };
    (OpenCodeClient::new(options), calls)
}

async fn failure(status: u16, body: &'static str) -> Error {
    client(status, body).0.get::<Value>("/session/ses_1", OpenCodeRequestOptions::new(1_000)).await.unwrap_err()
}

/// a request carries the directory, the credential and its JSON body
#[rt::test]
async fn request_carries_directory_credential_and_body() {
    let (client, calls) = client(200, r#"{"id":"ses_1"}"#);
    let options = OpenCodeRequestOptions::new(1_000).body(&json!({ "title": "t" }));
    assert_eq!(client.post::<Value>("/session", options).await.unwrap(), json!({ "id": "ses_1" }));

    let calls = calls.borrow();
    let (url, init) = &calls[0];
    assert_eq!(url, "http://opencode.test/session?directory=%2Frepo+a");
    assert_eq!(init.method.as_deref(), Some("POST"));
    assert!(matches!(&init.body, BodyInit::Text(text) if text == r#"{"title":"t"}"#));
    // base64("opencode:pw")
    let expected = [("accept", "application/json"), ("authorization", "Basic b3BlbmNvZGU6cHc="), ("content-type", "application/json")];
    assert_eq!(Headers::new(init.headers.clone()).unwrap().iter().collect::<Vec<_>>(), expected);
}

/// an answer without a body reads as nothing
#[rt::test]
async fn empty_answer_reads_as_null() {
    for (status, body) in [(204, ""), (200, "")] {
        let answer = client(status, body).0.post::<Value>("/session/ses_1/prompt_async", OpenCodeRequestOptions::new(1_000)).await;
        assert_eq!(answer.unwrap(), Value::Null);
    }
}

/// each of the server's error envelopes gives its own words
#[rt::test]
async fn error_envelopes_give_their_message() {
    let cases = [
        (r#"{"name":"NotFoundError","data":{"message":" Session not found "}}"#, "Session not found"),
        (r#"{"_tag":"NotFound","requestID":"per_1","message":"no such request"}"#, "no such request"),
        (r#"{"name":"UnknownError","data":{}}"#, "UnknownError"),
        (r#"" flat ""#, "flat"),
        ("<html>", "<html>"),
        (r#"{"other":1}"#, r#"{"other":1}"#),
    ];
    for (body, detail) in cases {
        let error = failure(500, body).await;
        assert_eq!(error.message(), format!("opencode GET /session/ses_1 -> 500: {detail}"));
        assert_eq!(error.name(), "OpenCodeHttpError");
    }
}

/// only a 404 says the session is gone
#[rt::test]
async fn only_a_confirmed_404_is_not_found() {
    let not_found = r#"{"name":"NotFoundError","data":{"message":"gone"}}"#;
    assert!(is_open_code_not_found(&failure(404, not_found).await));
    // A malformed id answers 500, whatever it is named.
    assert!(!is_open_code_not_found(&failure(500, not_found).await));
    assert!(!is_open_code_not_found(&Error::new("socket hang up")));
}

/// a transport failure names the call and keeps its cause
#[rt::test]
async fn transport_failure_names_the_call() {
    let fetch_impl = fetch_fn(|_, _| async { Err(Error::type_error("fetch failed ")) });
    let client = OpenCodeClient::new(OpenCodeClientOptions {
        base_url: "http://opencode.test".to_owned(),
        directory: "/repo".to_owned(),
        fetch_impl: Some(fetch_impl),
        ..Default::default()
    });
    let error = client.get::<Value>("/global/health", OpenCodeRequestOptions::new(1_000)).await.unwrap_err();
    assert_eq!(error.message(), "opencode GET /global/health failed: fetch failed");
    assert_eq!(error.cause().map(Error::name), Some("TypeError"));
}

/// a host that is already shutting down aborts the call
#[rt::test]
async fn aborted_host_aborts_the_call() {
    let host = AbortController::new();
    host.abort();
    let fetch_impl = fetch_fn(|_, init| async move { Err(init.signal.and_then(|signal| signal.reason()).unwrap_or_else(|| Error::new("not aborted"))) });
    let client = OpenCodeClient::new(OpenCodeClientOptions {
        base_url: "http://opencode.test".to_owned(),
        directory: "/repo".to_owned(),
        signal: Some(host.signal()),
        fetch_impl: Some(fetch_impl),
        ..Default::default()
    });
    let error = client.get::<Value>("/event", OpenCodeRequestOptions::new(1_000)).await.unwrap_err();
    assert_eq!(error.cause().map(Error::name), Some("AbortError"));
}
