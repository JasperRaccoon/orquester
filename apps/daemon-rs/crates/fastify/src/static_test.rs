//! The files of `tests/golden/static.json`, sent as `@fastify/static` sent them.
use crate::golden_test::exchange;
use crate::*;
use rt::fs::sync as fs;
use rt::testing::temp_dir;
use serde::Deserialize;
use rt::{Error, json};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Deserialize)]
struct Golden {
    at: f64,
    tree: indexmap::IndexMap<String, String>,
    setups: indexmap::IndexMap<String, Setup>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Setup {
    roots: Vec<String>,
    allowed: Option<bool>,
    headers: Option<bool>,
    page: Option<bool>,
    vanishes: Option<bool>,
    wire: Vec<Wire>,
}
#[derive(Deserialize)]
struct Wire {
    send: String,
    got: String,
}

async fn run(name: &str) {
    let mut golden: Golden = serde_json::from_str(include_str!("../tests/golden/static.json")).unwrap();
    let setup = golden.setups.shift_remove(name).unwrap();
    let dir = temp_dir("static");
    let root = dir.path().to_string();
    for (file, text) in &golden.tree {
        let file = dir.write(file, text);
        fs::utimes(&file, golden.at, golden.at).unwrap();
    }
    fs::symlink("../outside.txt", &format!("{root}/live/link.txt")).unwrap();

    let app = Fastify::default();
    let roots: Vec<String> = setup.roots.iter().map(|r| format!("{root}/{r}")).collect();
    let second = roots.get(1).cloned();
    app.register_static(StaticOptions {
        root: roots,
        allowed_path: setup.allowed.map(|_| Rc::new(move |path: &str, r: &str, _: &Request| Some(r) != second.as_deref() || path.starts_with("/assets/")) as _),
        set_headers: setup.headers.map(|_| {
            let gone = setup.vanishes.map(|_| format!("{root}/live/"));
            Rc::new(move |res: &Reply, path: &str, _: &rt::fs::Stats| {
                if gone.as_ref().is_some_and(|live| path.starts_with(live)) {
                    fs::unlink(path).unwrap();
                }
                if path.contains("/assets/") {
                    res.header("cache-control", "immutable");
                }
            }) as _
        }),
    });
    if setup.page.is_some() {
        app.set_not_found_handler(|request, reply| async move {
            if request.method() != "GET" || request.url().starts_with("/secret") {
                return reply.code(404).send(json!({ "code": "NOT_FOUND" }));
            }
            reply.send_file("index.html")
        });
    }
    app.listen((0, "127.0.0.1")).await.unwrap();
    let mut failures = vec![];
    for w in setup.wire {
        let got = exchange(app.server().port(), &w.send).await.replace(&root, "ROOT");
        if got != w.got {
            failures.push(format!("{:?}\n  want {:?}\n  got  {got:?}", w.send, w.got));
        }
    }
    app.close().await.unwrap();
    assert!(failures.is_empty(), "{} differ:\n{}", failures.len(), failures.join("\n"));
}

#[rt::test]
async fn files_ranges_and_conditions() {
    run("plain").await;
}
#[rt::test]
async fn a_second_root_and_a_page_for_the_rest() {
    run("fallback").await;
}
/// Removed after it was looked at and before it is opened.
#[rt::test]
async fn a_file_that_goes_away_is_looked_for_in_the_second_root() {
    run("vanishing").await;
}
#[rt::test]
async fn a_root_must_be_an_absolute_directory() {
    for (root, message) in [
        (vec![], "\"root\" option is required"),
        (vec!["x".to_string()], "\"root\" option must be an absolute path"),
        (vec!["/a".into(), "/a".into()], "\"root\" option array contains one or more duplicate paths"),
        (vec!["/dev/null".into()], "\"root\" option must point to a directory"),
    ] {
        let app = Fastify::default();
        app.register_static(StaticOptions { root, ..Default::default() });
        assert_eq!(app.ready().await.unwrap_err().message(), message);
    }
}

/// Recorded of fastify 4.29 and `@fastify/static` 7: `http-errors` has its status on the prototype, where its `name` is not enumerable.
#[rt::test]
async fn a_refused_file_is_logged_as_pino_writes_the_error() {
    let dir = temp_dir("static-log");
    dir.write("a.txt", "hello");
    let logged: Rc<RefCell<Vec<Value>>> = Rc::default();
    let seen = logged.clone();
    let write = move |line: &str| seen.borrow_mut().extend(json::parse(line).unwrap().get("err").cloned());
    let logger = Some(LoggerOptions { level: Level::Trace, stream: Some(Rc::new(write)), ..Default::default() });
    let app = Fastify::new(FastifyOptions { logger, ..Default::default() });
    app.register_static(StaticOptions { root: vec![dir.path().into()], ..Default::default() });
    app.get("/many", |_, _| async { Err::<(), _>(Error::aggregate(vec![Error::new("a").with_code("X")], "many")) });
    app.inject(Inject::get("/a.txt").header("range", "bytes=99-")).await.unwrap();
    app.inject("/..%2foutside.txt").await.unwrap();
    app.inject("/many").await.unwrap();
    let mut lines: Vec<String> = logged.take().iter().map(json::stringify).collect();
    lines.dedup();
    assert_eq!(
        lines,
        [
            r#"{"type":"RangeNotSatisfiableError","message":"Range Not Satisfiable","stack":"RangeNotSatisfiableError: Range Not Satisfiable","headers":{"Content-Range":"bytes */5"},"status":416,"statusCode":416,"expose":true}"#,
            r#"{"type":"ForbiddenError","message":"Forbidden","stack":"ForbiddenError: Forbidden","status":403,"statusCode":403,"expose":true}"#,
            r#"{"type":"AggregateError","message":"many","stack":"AggregateError: many","aggregateErrors":[{"type":"Error","message":"a","stack":"Error: a","code":"X"}]}"#,
        ]
    );
}
