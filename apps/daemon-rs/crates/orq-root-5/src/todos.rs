//! Port of apps/daemon/src/todos.ts
use indexmap::IndexMap;
use orq_config_3::config_pkg::{TodoRecord, TodoScope, parse_todos_config};
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::fs::{self, MkdirOptions};
use rt::json::{Map, Value};
use rt::{ErrorClass, Promise, Result, date, path, str16};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A refusal the routes answer with `status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoError {
    pub status: i64,
    pub message: String,
}
impl TodoError {
    pub fn new(status: i64, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}
impl ErrorClass for TodoError {
    fn name(&self) -> Cow<'static, str> {
        "TodoError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
}

/// The events of [`TodoListManager::lifecycle`], each with the record, after the change is written.
#[derive(Clone, Default)]
pub struct TodoLifecycle {
    pub created: Emitter<TodoRecord>,
    pub updated: Emitter<TodoRecord>,
    /// The record as it was at deletion.
    pub deleted: Emitter<TodoRecord>,
}

/// [`TodoListManager::update`]'s patch: only the fields to change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TodoPatch {
    /// Trimmed; "Untitled" when nothing is left.
    pub name: Option<String>,
    pub body: Option<String>,
}

/// A live record: a change made while an earlier one is being written shows in that one's answer too, as in TS.
type SharedRecord = Rc<RefCell<TodoRecord>>;

/// Daemon-owned to-do lists. In-memory map mirrored to `todos.json` with an atomic tmp+rename write and reloaded on boot: the same
/// durability model as the session index.
///
/// Every change replaces its record synchronously, before its method first waits, and its write is started then: it lands even when the
/// future is dropped.
pub struct TodoListManager {
    pub lifecycle: TodoLifecycle,
    index_path: String,
    logger: Rc<dyn Logger>,
    todos: RefCell<IndexMap<String, SharedRecord>>,
    /// The file's `todos` entries this build cannot use, written back verbatim after the lists.
    rejected: RefCell<Vec<Value>>,
    /// The file's unknown top-level keys, written back verbatim.
    extra: RefCell<Map<String, Value>>,
    /// True when the file may hold lists and could not be read or moved aside: changes are refused this run.
    blocked: Cell<bool>,
    /// The write in flight (or the last one): every persist runs after it, never beside it, and reads the map when it starts, so two
    /// writes never share the tmp file and the last write on disk holds the newest state.
    writing: RefCell<Promise<()>>,
}
impl TodoListManager {
    /// `index_path`: `<appdir>/daemon/todos.json`. `logger`: `console` when `None`; only `warn` is used.
    pub fn new(index_path: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self {
            lifecycle: TodoLifecycle::default(),
            index_path: index_path.into(),
            logger: logger.unwrap_or_else(console),
            todos: RefCell::default(),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            blocked: Cell::new(false),
            writing: RefCell::new(Promise::resolved(())),
        })
    }

    /// Reads the index. A missing file is the first run, a record this build cannot read stays in the file, a file that does not parse is
    /// moved aside, and one that cannot be read or moved makes the lists read-only for this run.
    pub async fn load(&self) {
        let text = match fs::read_file_to_string(&self.index_path).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => {
                self.blocked.set(true);
                return self.logger.warn(&format!("Failed to read todos index; to-do lists are read-only until the next start: {error}"));
            }
        };
        let parsed = match rt::json::parse(&text).and_then(|value| parse_todos_config(&value)) {
            Ok(parsed) => parsed,
            Err(error) => return self.quarantine(error.message()).await,
        };
        let records = parsed.todos.into_iter().map(|record| (record.id.clone(), Rc::new(RefCell::new(record))));
        *self.todos.borrow_mut() = records.collect();
        let unread = parsed.rejected.len();
        *self.rejected.borrow_mut() = parsed.rejected;
        *self.extra.borrow_mut() = parsed.extra;
        if unread > 0 {
            self.logger.warn(&format!("todos.json: {unread} list(s) this build cannot read are not listed; they stay in the file untouched."));
        }
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.index_path, date::now_iso().replace([':', '.'], "-"));
        if fs::rename(&self.index_path, &aside).await.is_ok() {
            self.logger.warn(&format!("todos.json did not parse ({detail}); it was moved to {aside}, and the lists start empty."));
        } else {
            self.blocked.set(true);
            self.logger.warn(&format!(
                "todos.json did not parse ({detail}) and could not be moved aside; to-do lists are read-only until the next start."
            ));
        }
    }

    /// 503 [`TodoError`] when the lists are read-only in this run.
    pub fn require_writable(&self) -> Result<()> {
        if self.blocked.get() {
            return Err(TodoError::new(503, "The to-do lists file could not be read, so nothing can be changed until the daemon restarts.").into());
        }
        Ok(())
    }

    /// Write the index. Serialized: overlapping changes (an agent's toggles, a UI edit) each queue one write behind the previous, which
    /// reads the map when it starts.
    fn persist(self: &Rc<Self>) -> Promise<()> {
        let (this, previous) = (self.clone(), self.writing.borrow().clone());
        let next = rt::spawn(async move {
            previous.await;
            if let Err(error) = this.write_index().await {
                // TS writes this one to `console`, the logger the daemon passes.
                this.logger.error(&format!("Failed to persist todos index {error:?}"));
            }
        });
        *self.writing.borrow_mut() = next.clone();
        next
    }

    async fn write_index(&self) -> Result<()> {
        let tmp_path = format!("{}.tmp", self.index_path);
        fs::mkdir(&path::dirname(&self.index_path), MkdirOptions::RECURSIVE).await?;
        let mut todos: Vec<Value> = self.todos.borrow().values().map(|record| rt::json::to_value(&*record.borrow())).collect();
        todos.extend(self.rejected.borrow().iter().cloned());
        let mut data = Map::from_iter([("version".to_owned(), 1.into()), ("todos".to_owned(), todos.into())]);
        data.extend(self.extra.borrow().clone());
        fs::write_file(&tmp_path, format!("{}\n", rt::json::stringify_pretty(&data, 2))).await?;
        fs::rename(&tmp_path, &self.index_path).await
    }

    /// Persists, then tells `event` of `records` as they are by then, whether or not the caller still waits.
    fn persist_and_emit(self: &Rc<Self>, event: &Emitter<TodoRecord>, records: Vec<SharedRecord>) -> Promise<()> {
        let (written, event) = (self.persist(), event.clone());
        rt::spawn(async move {
            written.await;
            for record in records {
                let record = record.borrow().clone();
                event.emit(&record);
            }
        })
    }

    /// The lists of one workspace (`scope` "workspace", its name) or project ("project", its path), oldest first.
    pub fn list(&self, scope: &str, ref_key: &str) -> Vec<TodoRecord> {
        let mut listed: Vec<TodoRecord> = self.todos.borrow().values().map(|record| record.borrow().clone()).collect();
        listed.retain(|record| record.scope.as_str() == scope && record.ref_key == ref_key);
        rt::sort::sort_by(&mut listed, |a, b| str16::compare(&a.created_at, &b.created_at).then_with(|| str16::compare(&a.id, &b.id)));
        listed
    }

    /// The list, as it is now.
    pub fn get(&self, id: &str) -> Option<TodoRecord> {
        self.todos.borrow().get(id).map(|record| record.borrow().clone())
    }

    /// A new, empty list; "Untitled" without a name. 400 [`TodoError`] on an unknown scope or an empty `ref_key`; 503 when the lists are
    /// read-only, like every change.
    pub async fn create(self: &Rc<Self>, scope: &str, ref_key: &str, name: Option<&str>) -> Result<TodoRecord> {
        self.require_writable()?;
        let scope = TodoScope::from_name(scope).ok_or_else(|| TodoError::new(400, "invalid scope"))?;
        if ref_key.is_empty() {
            return Err(TodoError::new(400, "refKey required").into());
        }
        let now = date::now_iso();
        let record = TodoRecord {
            id: rt::crypto::random_uuid(),
            name: list_name(name.unwrap_or_default()),
            scope,
            ref_key: ref_key.into(),
            body: String::new(),
            created_at: now.clone(),
            updated_at: now,
            extra: Map::new(),
        };
        let id = record.id.clone();
        let record = Rc::new(RefCell::new(record));
        self.todos.borrow_mut().insert(id, record.clone());
        self.persist_and_emit(&self.lifecycle.created, vec![record.clone()]).await;
        let created = record.borrow().clone();
        Ok(created)
    }

    /// Changes a list. 404 [`TodoError`] when there is none.
    pub async fn update(self: &Rc<Self>, id: &str, patch: TodoPatch) -> Result<TodoRecord> {
        self.require_writable()?;
        let record = self.todos.borrow().get(id).cloned().ok_or_else(|| TodoError::new(404, "todo not found"))?;
        {
            let mut record = record.borrow_mut();
            if let Some(name) = patch.name {
                record.name = list_name(&name);
            }
            if let Some(body) = patch.body {
                record.body = body;
            }
            record.updated_at = date::now_iso();
        }
        self.persist_and_emit(&self.lifecycle.updated, vec![record.clone()]).await;
        let updated = record.borrow().clone();
        Ok(updated)
    }

    /// Removes a list. 404 [`TodoError`] when there is none.
    pub async fn delete(self: &Rc<Self>, id: &str) -> Result<()> {
        self.require_writable()?;
        let record = self.todos.borrow_mut().shift_remove(id).ok_or_else(|| TodoError::new(404, "todo not found"))?;
        self.persist_and_emit(&self.lifecycle.deleted, vec![record]).await;
        Ok(())
    }

    /// Removes the lists of the project at `path`.
    pub async fn delete_by_project_path(self: &Rc<Self>, path: &str) {
        self.delete_where(|todo| todo.scope == TodoScope::Project && todo.ref_key == path).await;
    }

    async fn delete_where(self: &Rc<Self>, matches: impl Fn(&TodoRecord) -> bool) {
        let mut removed = Vec::new();
        self.todos.borrow_mut().retain(|_, record| {
            let gone = matches(&record.borrow());
            if gone {
                removed.push(record.clone());
            }
            !gone
        });
        if !removed.is_empty() {
            self.persist_and_emit(&self.lifecycle.deleted, removed).await;
        }
    }

    /// Removes the lists of the workspace `name` and of every project in it.
    pub async fn delete_by_workspace(self: &Rc<Self>, name: &str, workspace_path: &str) {
        let prefix = format!("{workspace_path}/");
        self.delete_where(|todo| match todo.scope {
            TodoScope::Workspace => todo.ref_key == name,
            TodoScope::Project => todo.ref_key == workspace_path || todo.ref_key.starts_with(&prefix),
        })
        .await;
    }
}

/// `name?.trim() || "Untitled"`.
fn list_name(name: &str) -> String {
    let name = str16::trim(name);
    if name.is_empty() { "Untitled".into() } else { name.into() }
}

#[cfg(test)]
#[path = "todos_test.rs"]
mod todos_test;
