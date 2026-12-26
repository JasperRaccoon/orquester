//! Port of apps/daemon/src/todos.ts
use indexmap::IndexMap;
use orq_config_3::config_pkg::TodoRecord;
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::json::{Map, Value};
use rt::{ErrorClass, Promise, Result};
use std::borrow::Cow;
use std::cell::RefCell;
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
            writing: RefCell::new(Promise::resolved(())),
        })
    }

    /// Reads the index. A corrupt or unreadable one is logged and leaves the map as it was, and the file untouched.
    pub async fn load(&self) {
        todo!()
    }

    /// The lists of one workspace (`scope` "workspace", its name) or project ("project", its path), oldest first.
    pub fn list(&self, scope: &str, ref_key: &str) -> Vec<TodoRecord> {
        todo!()
    }

    /// The list, as it is now.
    pub fn get(&self, id: &str) -> Option<TodoRecord> {
        self.todos.borrow().get(id).map(|record| record.borrow().clone())
    }

    /// A new, empty list; "Untitled" without a name. 400 [`TodoError`] on an unknown scope or an empty `ref_key`.
    pub async fn create(self: &Rc<Self>, scope: &str, ref_key: &str, name: Option<&str>) -> Result<TodoRecord> {
        todo!()
    }

    /// Changes a list. 404 [`TodoError`] when there is none.
    pub async fn update(self: &Rc<Self>, id: &str, patch: TodoPatch) -> Result<TodoRecord> {
        todo!()
    }

    /// Removes a list. 404 [`TodoError`] when there is none.
    pub async fn delete(self: &Rc<Self>, id: &str) -> Result<()> {
        todo!()
    }

    /// Removes the lists of the project at `path`.
    pub async fn delete_by_project_path(self: &Rc<Self>, path: &str) {
        todo!()
    }

    /// Removes the lists of the workspace `name` and of every project in it.
    pub async fn delete_by_workspace(self: &Rc<Self>, name: &str, workspace_path: &str) {
        todo!()
    }
}
