//! TodoListManager persistence: overlapping changes are written one after another through the one tmp file, so none fails and the file on
//! disk ends with every change (final review: the shared `<index_path>.tmp` race).
use super::*;
use futures::future::try_join_all;
use rt::re;
use rt::testing::temp_dir;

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
