//! The context-window catalogue of a server (`modelContextLimits` of index.ts), which the TS suite does not cover on its own: what is cached, and
//! what is a failure.
use super::project_key_test::context;
use super::*;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeClientOptions};
use rt::Env;
use rt::abort::AbortSignal;
use rt::fetch::{Response, ResponseInit, fetch_fn};

/// A server whose `GET /provider` answers `answers` in turn (`None`: the call fails), at once.
fn server(answers: Vec<Option<&'static str>>, reads: Rc<Cell<usize>>) -> Rc<OpenCodeServerHandle> {
    let answers = Rc::new(answers);
    let transport = fetch_fn(move |_, _| {
        let answer = answers.get(reads.get()).copied().flatten();
        reads.set(reads.get() + 1);
        async move {
            let body = answer.ok_or_else(|| Error::new("connection reset"))?;
            Response::new(body, ResponseInit { status: 200, ..Default::default() })
        }
    });
    Rc::new(OpenCodeServerHandle {
        url: "http://127.0.0.1:1".to_owned(),
        version: "1.18.32".to_owned(),
        project_dir: "/repo".to_owned(),
        pool_key: "global".to_owned(),
        pid: None,
        context_maximums: Rc::default(),
        client: Rc::new(move |directory, _| {
            OpenCodeClient::new(OpenCodeClientOptions {
                base_url: "http://127.0.0.1:1".to_owned(),
                directory: directory.to_owned(),
                fetch_impl: Some(transport.clone()),
                ..Default::default()
            })
        }),
        exited: Deferred::new().promise(),
        has_exited: Rc::new(|| false),
        release: Rc::new(|| {}),
    })
}

fn adapter() -> (Rc<OpenCodeAdapter>, Rc<RefCell<Vec<Value>>>) {
    let warnings: Rc<RefCell<Vec<Value>>> = Rc::default();
    let told = warnings.clone();
    let warn = Rc::new(move |message: &str, detail: Value| told.borrow_mut().push(json!([message, detail])));
    (OpenCodeAdapter::new(context("/tmp", "/usr/bin/opencode", Env::new, warn, AbortSignal::never())), warnings)
}

/// A failed read names no window, is said once, and is tried again; the map the retry read is the server's from then on.
#[rt::test]
async fn a_failed_catalogue_read_is_retried_and_a_good_one_is_kept() {
    let (adapter, warnings) = adapter();
    let reads = Rc::new(Cell::new(0));
    let catalogue = r#"{"all":[{"id":"p","models":{"m":{"id":"m","limit":{"context":200000}}}}]}"#;
    let server = server(vec![None, Some(catalogue)], reads.clone());
    assert!(adapter.model_context_limits(&server, "/repo").await.is_empty());
    for _ in 0..2 {
        assert_eq!(adapter.model_context_limits(&server, "/repo").await.get("p/m"), Some(&200_000));
    }
    assert_eq!(reads.get(), 2, "one read failed, one is shared");
    let warned = warnings.borrow();
    assert_eq!(warned.len(), 1);
    assert_eq!(warned[0][0], "opencode context-window catalogue read failed");
    assert_eq!(warned[0][1]["url"], "http://127.0.0.1:1");
}

/// TS only casts the answer: one that is no catalogue names no window, and is neither a failure nor read again.
#[rt::test]
async fn an_answer_that_is_no_catalogue_is_no_failure() {
    for body in ["", "null", r#""starting""#, "[[1],[2]]", r#"{"all":{"p":1}}"#] {
        let (adapter, warnings) = adapter();
        let reads = Rc::new(Cell::new(0));
        let server = server(vec![Some(body)], reads.clone());
        for _ in 0..2 {
            assert!(adapter.model_context_limits(&server, "/repo").await.is_empty(), "{body}");
        }
        assert_eq!((reads.get(), warnings.borrow().len()), (1, 0), "{body}");
    }
}
