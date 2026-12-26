//! Against the original's own answers: `tests/oracle/transcripts.mjs`.
use super::*;
use crate::golden_test::{golden, list, problem};
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;
use std::collections::BTreeSet;

const S: &str = "11111111-1111-4111-8111-111111111111";
const DIR: &str = "/nonexistent/x";

#[derive(Default)]
struct Store {
    entries: Option<Vec<Value>>,
    log: RefCell<Vec<Value>>,
}
#[async_trait(?Send)]
impl SessionStore for Store {
    async fn append(&self, key: &SessionKey, entries: Vec<Value>) -> Result<()> {
        self.log.borrow_mut().push(json!(["append", key, entries]));
        Ok(())
    }
    async fn load(&self, key: &SessionKey) -> Result<Option<Vec<Value>>> {
        self.log.borrow_mut().push(json!(["load", key]));
        Ok(self.entries.clone())
    }
}
fn store(entries: &Value) -> Rc<Store> {
    Rc::new(Store { entries: entries.as_array().cloned(), log: RefCell::default() })
}
fn text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(String::from)
}
async fn read_store(entries: &Value, options: &Value, id: &str) -> Value {
    let options = GetSessionMessagesOptions { dir: Some(DIR.into()), session_store: Some(store(entries)), ..read_options(options) };
    get_session_messages(id, options).await.map_or_else(|e| problem(&e), |messages| json!(messages))
}
fn read_options(o: &Value) -> GetSessionMessagesOptions {
    GetSessionMessagesOptions { dir: text(o, "dir"), limit: o["limit"].as_i64(), offset: o["offset"].as_i64(), include_system_messages: o["includeSystemMessages"] == true, session_store: None }
}
fn uuids(messages: &Value) -> Value {
    messages.as_array().map_or(messages.clone(), |m| m.iter().map(|m| m["uuid"].as_str().unwrap()).collect::<Vec<_>>().join(" ").into())
}
/// New ids and times by the order they appear in, as the generator writes them.
fn normal(value: &Value) -> Value {
    let mut ids: Vec<String> = vec![];
    let text = rt::re!(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}", "g").replace_with(&json::stringify(value), |m| {
        if m.text() == S || m.text().starts_with("22222222") {
            return m.text().to_string();
        }
        let at = ids.iter().position(|id| id == m.text()).unwrap_or_else(|| {
            ids.push(m.text().to_string());
            ids.len() - 1
        });
        format!("#{at}")
    });
    let year = &rt::date::now_iso()[..4];
    json::parse(&rt::Regex::new(&format!(r"{year}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d\d\dZ"), "g").unwrap().replace(&text, "NOW")).unwrap()
}

#[rt::test]
async fn reads_the_conversation_the_original_reads() {
    let golden = golden("transcripts");
    for case in list(&golden["read"]) {
        let got = read_store(&case["entries"], &case["options"], case["id"].as_str().unwrap_or(S)).await;
        assert_eq!(json::stringify(&got), json::stringify(&case["got"]), "{}", case["name"]);
    }
}
#[rt::test]
async fn reads_any_tree_the_way_the_original_does() {
    let cases = match std::env::var("CLAUDE_SDK_FUZZ") {
        Ok(path) => json::parse(&std::fs::read_to_string(path).unwrap()).unwrap(),
        Err(_) => golden("transcripts")["fuzz"].clone(),
    };
    let mut wrong = 0;
    for case in list(&cases) {
        let got = uuids(&read_store(&case[0], &json!({ "includeSystemMessages": true }), S).await);
        if got != case[1] && case[1].is_string() {
            wrong += 1;
            if wrong < 6 {
                println!("{}\n   got {got}\n  want {}", list(&case[0]).iter().map(json::stringify).collect::<Vec<_>>().join("\n"), case[1]);
            }
        }
    }
    assert_eq!(wrong, 0, "of {}", list(&cases).len());
}
#[rt::test]
async fn forks_as_the_original_does() {
    let golden = golden("transcripts");
    for case in list(&golden["fork"]) {
        let store = store(&case["entries"]);
        let o = &case["options"];
        let options = ForkSessionOptions { dir: Some(DIR.into()), up_to_message_id: text(o, "upToMessageId"), title: text(o, "title"), session_store: Some(store.clone()) };
        let got = match fork_session(case["id"].as_str().unwrap_or(S), options).await {
            Ok(result) => normal(&json!({ "result": result, "appended": store.log.take() })),
            Err(e) => problem(&e),
        };
        assert_eq!(json::stringify(&got), json::stringify(&case["got"]), "{}", case["name"]);
    }
    for case in list(&golden["titles"]) {
        let store = store(&case["entries"]);
        fork_session(S, ForkSessionOptions { dir: Some(DIR.into()), session_store: Some(store.clone()), ..Default::default() }).await.unwrap();
        let title = store.log.borrow()[1][2].as_array().unwrap().last().unwrap()["customTitle"].clone();
        assert_eq!(title, case["title"], "{}", case["entries"]);
    }
}
#[rt::test]
async fn names_a_project_as_the_cli_does() {
    for case in list(&golden("transcripts")["keys"]) {
        let store = store(&Value::Null);
        get_session_messages(S, GetSessionMessagesOptions { dir: text(&json!({ "d": case[0] }), "d"), session_store: Some(store.clone()), ..Default::default() }).await.unwrap();
        assert_eq!(store.log.borrow()[0][1], case[1], "{}", case[0]);
    }
    assert_eq!(project_key("/a/é_b"), "-a---b");
}

struct Scene {
    root: String,
}
impl Scene {
    /// `$ROOT` and `$KEY201(path)`, the first 201 characters of the path's project key.
    fn real(&self, text: &str) -> String {
        let text = text.replace("$DASHED", &self.root.replace('/', "-")).replace("$ROOT", &self.root);
        rt::re!(r"\$KEY(\d*)\(([^)]*)\)", "g").replace_with(&text, |m| {
            let key = project_key(m.str(2));
            m.str(1).parse::<usize>().map_or(key.clone(), |n| key[..n].to_string())
        })
    }
    fn all(&self, value: &Value) -> Value {
        json::parse(&self.real(&json::stringify(value))).unwrap()
    }
}
#[rt::test]
async fn finds_reads_forks_and_imports_from_the_disk_as_the_original_does() {
    let _ = std::fs::create_dir_all(rt::os::tmpdir());
    for case in list(&golden("transcripts")["disk"]) {
        let name = &case["name"];
        let temp = temp_dir("sessions-");
        let scene = Scene { root: rt::fs::sync::realpath(temp.path()).unwrap() };
        let config = scene.real(if case["home"] == true { "$ROOT/.claude" } else { "$ROOT/cfg" });
        rt::env::set("HOME", &scene.root);
        match case["home"] == true {
            true => rt::env::delete("CLAUDE_CONFIG_DIR"),
            false => rt::env::set("CLAUDE_CONFIG_DIR", &config),
        }
        for dir in list(&case["dirs"]) {
            std::fs::create_dir_all(scene.real(dir.as_str().unwrap())).unwrap();
        }
        for args in list(&case["git"]) {
            let args: Vec<String> = list(args).iter().map(|a| scene.real(a.as_str().unwrap())).collect();
            assert!(std::process::Command::new("git").args(args).output().unwrap().status.success());
        }
        for link in list(&case["links"]) {
            std::os::unix::fs::symlink(scene.real(link[0].as_str().unwrap()), scene.real(link[1].as_str().unwrap())).unwrap();
        }
        for file in list(&case["files"]) {
            let path = format!("{config}/{}", scene.real(file[0].as_str().unwrap()));
            std::fs::create_dir_all(rt::path::dirname(&path)).unwrap();
            let data: Vec<u8> = list(file).iter().skip(1).flat_map(|part| match part {
                Value::String(s) => scene.real(s).into_bytes(),
                part if part["hex"] == "ff" => vec![0xff],
                part => part["repeat"].as_str().unwrap().repeat(part["times"].as_u64().unwrap() as usize).into_bytes(),
            }).collect();
            std::fs::write(path, data).unwrap();
        }
        for op in list(&case["got"]) {
            let (kind, options, id, want) = (op[0].as_str().unwrap(), scene.all(&op[1]), op[2].as_str().unwrap(), scene.all(&op[3]));
            let files = || BTreeSet::from_iter(rt::fs::sync::readdir_recursive(&config).unwrap_or_default());
            let before = files();
            let got = match kind {
                "read" => get_session_messages(id, read_options(&options)).await.map(|m| uuids(&json!(m))),
                "fork" | "title" => fork_session(id, ForkSessionOptions { dir: text(&options, "dir"), up_to_message_id: text(&options, "upToMessageId"), title: text(&options, "title"), session_store: None }).await.map(|made| {
                    let path = files().difference(&before).next().unwrap().clone();
                    let full = format!("{config}/{path}");
                    assert!(path.ends_with(&format!("{}.jsonl", made.session_id)));
                    let lines: Vec<Value> = std::fs::read_to_string(&full).unwrap().split('\n').map(|l| if l.is_empty() { "".into() } else { json::parse(l).unwrap() }).collect();
                    let mode = rt::fs::sync::stat(&full).unwrap().mode & 0o777;
                    std::fs::remove_file(full).unwrap();
                    match kind {
                        "title" => lines[lines.len() - 2]["customTitle"].clone(),
                        _ => json!([[path, format!("{mode:o}"), lines]]),
                    }
                }),
                _ => {
                    let store = store(&Value::Null);
                    let o = ImportSessionToStoreOptions { dir: text(&options, "dir"), include_subagents: options["includeSubagents"].as_bool(), batch_size: options["batchSize"].as_f64().map(|n| n.ceil() as i64) };
                    let done = import_session_to_store(id, store.clone(), o).await;
                    let shown = |b: &Value| json!([b[1], if kind == "sizes" { json!(list(&b[2]).len()) } else { b[2].clone() }]);
                    done.map(|()| store.log.borrow().iter().map(shown).collect())
                }
            };
            let got = got.map_or_else(|e| problem(&e), |v| normal(&v));
            assert_eq!(json::stringify(&got), json::stringify(&want), "{name}: {kind} {options}");
        }
    }
}
