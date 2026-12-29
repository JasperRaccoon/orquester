//! TodoListManager persistence: a file this build cannot use, wholly or in part, is never written over, and overlapping changes are
//! written one after another through the one tmp file, so none fails and the file on disk ends with every change (the shared `<index_path>.tmp` race).
use super::*;
use futures::future::try_join_all;
use rt::re;
use rt::testing::temp_dir;
use serde_json::json;

#[derive(Default)]
struct Errors(RefCell<Vec<String>>);
impl Logger for Errors {
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.into());
    }
}

/// "overlapping persists never share the tmp file: every change reaches the file, nothing fails, no tmp is left"
#[rt::test]
async fn overlapping_persists_never_share_the_tmp_file() {
    let dir = temp_dir("todos-persist-");
    let index_path = dir.join("todos.json");
    let errors = Rc::new(Errors::default());
    let todos = TodoListManager::new(&index_path, Some(errors.clone()));
    let names: Vec<String> = (0..25).map(|i| format!("T{i}")).collect();
    let created = try_join_all(names.iter().map(|name| todos.create("project", "/w/acme/api", Some(name)))).await.unwrap();
    let patch = |i| TodoPatch { body: Some(format!("- [x] item {i}")), name: None };
    try_join_all(created.iter().enumerate().map(|(i, record)| todos.update(&record.id, patch(i)))).await.unwrap();
    assert_eq!(errors.0.take(), Vec::<String>::new(), "no write failed (a shared tmp renamed twice fails ENOENT)");
    let reloaded = TodoListManager::new(&index_path, None);
    reloaded.load().await;
    let listed = reloaded.list("project", "/w/acme/api");
    assert_eq!(listed.len(), 25);
    assert!(listed.iter().all(|record| re!(r"^- \[x\] item \d+$").test(&record.body)), "the newest state is on disk");
    assert_eq!(fs::readdir(dir.path()).await.unwrap(), ["todos.json"]);
}

/// Swallows the warnings.
struct Quiet;
impl Logger for Quiet {
    fn warn(&self, _line: &str) {}
}
fn stored(id: &str) -> Value {
    let at = "2026-01-01T00:00:00.000Z";
    json!({ "id": id, "name": id, "scope": "project", "refKey": "/w/acme/api", "body": "", "createdAt": at, "updatedAt": at })
}
async fn load(index_path: &str) -> Rc<TodoListManager> {
    let todos = TodoListManager::new(index_path, Some(Rc::new(Quiet)));
    todos.load().await;
    todos
}
async fn read(path: &str) -> Value {
    rt::json::parse(&fs::read_file_to_string(path).await.unwrap()).unwrap()
}

/// "a list this build cannot read does not hide the others, and every rewrite puts it back"
#[rt::test]
async fn an_unreadable_list_is_kept_and_hides_no_other() {
    let dir = temp_dir("todos-tolerant-");
    let mut newer = stored("newer");
    newer["scope"] = "organization".into();
    newer["colour"] = "red".into();
    dir.write("todos.json", json!({ "version": 1, "todos": [stored("a"), newer, stored("b")], "theme": "kept" }).to_string());
    let todos = load(&dir.join("todos.json")).await;
    let ids: Vec<String> = todos.list("project", "/w/acme/api").into_iter().map(|todo| todo.id).collect();
    assert_eq!(ids, ["a", "b"]);
    todos.delete("b").await.unwrap();
    assert_eq!(read(&dir.join("todos.json")).await, json!({ "version": 1, "todos": [stored("a"), newer], "theme": "kept" }));
}

/// "an index that does not parse is moved aside before the first change is written"
#[rt::test]
async fn an_index_that_does_not_parse_is_moved_aside() {
    let dir = temp_dir("todos-corrupt-");
    dir.write("todos.json", "{ not json");
    let todos = load(&dir.join("todos.json")).await;
    todos.create("project", "/w/acme/api", Some("new")).await.unwrap();
    let mut aside = fs::readdir(dir.path()).await.unwrap();
    aside.retain(|name| name.starts_with("todos.json.corrupt-"));
    assert_eq!(aside.len(), 1);
    assert_eq!(fs::read_file_to_string(&dir.join(&aside[0])).await.unwrap(), "{ not json");
    assert_eq!(read(&dir.join("todos.json")).await["todos"].as_array().unwrap().len(), 1);
}

/// "an index that cannot be read refuses every change until the next start"
#[rt::test]
async fn an_index_that_cannot_be_read_refuses_every_change() {
    let dir = temp_dir("todos-unreadable-");
    // A directory in the file's place: every read fails, for root too.
    fs::mkdir(&dir.join("todos.json"), MkdirOptions::default()).await.unwrap();
    let todos = load(&dir.join("todos.json")).await;
    let refused = [
        todos.create("project", "/w/acme/api", Some("new")).await.unwrap_err(),
        todos.update("a", TodoPatch { name: Some("x".into()), body: None }).await.unwrap_err(),
        todos.delete("a").await.unwrap_err(),
    ];
    assert_eq!(refused.map(|error| error.downcast_ref::<TodoError>().map(|error| error.status)), [Some(503); 3]);
    assert_eq!(todos.list("project", "/w/acme/api"), []);
}
