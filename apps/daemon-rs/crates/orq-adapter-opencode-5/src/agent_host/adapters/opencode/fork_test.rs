//! Port of apps/daemon/src/agent-host/adapters/opencode/fork.test.ts
//!
//! Thread lineage, OpenCode's native fork (spec 2026-10-14 §6): where the cut lands in the message list, and the fork call against a fake client.
use super::*;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::OpenCodeClientOptions;
use rt::fetch::{Response, ResponseInit, fetch_fn};
use rt::url::Url;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug)]
struct Call {
    method: String,
    path: String,
    body: Option<Value>,
}

struct Fake {
    client: OpenCodeClient,
    calls: Rc<RefCell<Vec<Call>>>,
}

fn messages() -> Vec<Value> {
    let entry = |(id, role): (&str, &str)| json!({ "info": { "id": id, "role": role }, "parts": [] });
    [("u1", "user"), ("a1", "assistant"), ("u2", "user"), ("a2", "assistant"), ("a2b", "assistant")].map(entry).to_vec()
}

impl Fake {
    /// The fork it makes holds the first `forked_count` messages.
    fn new(forked_count: usize) -> Self {
        Self::with(forked_count, |_| None)
    }

    /// `fails` answers the calls that fail, and with what.
    fn with(forked_count: usize, fails: impl Fn(&Call) -> Option<&'static str> + 'static) -> Self {
        let calls: Rc<RefCell<Vec<Call>>> = Rc::default();
        let (seen, fails) = (calls.clone(), Rc::new(fails));
        let transport = fetch_fn(move |url, init| {
            let (seen, fails) = (seen.clone(), fails.clone());
            async move {
                let call = Call {
                    method: init.method.clone().unwrap(),
                    path: Url::parse(&url)?.pathname().to_owned(),
                    body: if init.body.is_none() { None } else { Some(init.body.json()?) },
                };
                seen.borrow_mut().push(call.clone());
                if let Some(failure) = fails(&call) {
                    return Err(Error::new(failure));
                }
                let answer = match call.method.as_str() {
                    "GET" if call.path.contains("forked-1") => messages()[..forked_count].to_vec().into(),
                    "GET" => messages().into(),
                    "POST" => json!({ "id": "forked-1" }),
                    _ => json!(true),
                };
                Response::new(json::stringify(&answer), ResponseInit { status: 200, ..Default::default() })
            }
        });
        let client = OpenCodeClient::new(OpenCodeClientOptions {
            base_url: "http://127.0.0.1:1".to_owned(),
            directory: "/work/project".to_owned(),
            fetch_impl: Some(transport),
            ..Default::default()
        });
        Self { client, calls }
    }

    async fn fork(&self, first_removed: Option<&str>) -> Result<String> {
        fork_open_code_session(ForkOpenCodeSessionInput {
            client: self.client.clone(),
            source_session_id: "ses-1".to_owned(),
            first_removed_message_id: first_removed.map(str::to_owned),
            directory: "/work/project".to_owned(),
        })
        .await
    }

    async fn refusal(&self, first_removed: &str) -> String {
        self.fork(Some(first_removed)).await.expect_err("the fork must be refused").message().to_owned()
    }

    fn sent(&self, method: &str) -> Vec<Call> {
        self.calls.borrow().iter().filter(|call| call.method == method).cloned().collect()
    }
}

/// refuses a boundary the source no longer holds before creating a fork
#[rt::test]
async fn refuses_a_boundary_the_source_no_longer_holds() {
    let fake = Fake::new(2);
    let refusal = fake.refusal("missing").await;
    assert!(refusal.contains("message to fork from is no longer in this conversation"), "{refusal}");
    assert!(fake.sent("POST").is_empty(), "an unknown cut creates no session");
}

/// forks with the cut's messageID and the thread's directory, then checks the count
#[rt::test]
async fn forks_with_the_cuts_message_id_and_directory() {
    let fake = Fake::new(2);
    assert_eq!(fake.fork(Some("a2")).await.unwrap(), "forked-1");
    let post = fake.sent("POST").remove(0);
    assert!(post.path.ends_with("/session/ses-1/fork"), "{}", post.path);
    assert_eq!(post.body, Some(json!({ "messageID": "u2", "directory": "/work/project" })));
    assert!(fake.sent("DELETE").is_empty(), "the source survives a successful fork");
}

/// refuses a fork that did not keep exactly the cut, and deletes the session it made
#[rt::test]
async fn refuses_and_deletes_a_fork_that_did_not_keep_the_cut() {
    let fake = Fake::new(3);
    let refusal = fake.refusal("u2").await;
    assert!(refusal.contains("did not preserve"), "{refusal}");
    let deleted: Vec<String> = fake.sent("DELETE").into_iter().map(|call| call.path).collect();
    assert_eq!(deleted, ["/session/forked-1"], "no orphan session is left behind, and the source is never deleted");
}

/// deletes the fork it cannot read back, and still refuses with the read's failure
#[rt::test]
async fn deletes_the_fork_it_cannot_read_back() {
    let fake = Fake::with(2, |call| match call.method.as_str() {
        "GET" if call.path.contains("forked-1") => Some("opencode GET timed out"),
        "DELETE" => Some("server gone"),
        _ => None,
    });
    let refusal = fake.refusal("u2").await;
    assert!(refusal.contains("timed out"), "a delete that fails too never masks why the fork was refused: {refusal}");
    assert_eq!(fake.sent("DELETE").len(), 1);
}

/// forks the whole session without a messageID
#[rt::test]
async fn forks_the_whole_session_without_a_message_id() {
    let fake = Fake::new(5);
    fake.fork(None).await.unwrap();
    assert_eq!(fake.sent("POST")[0].body, Some(json!({ "directory": "/work/project" })));
}
