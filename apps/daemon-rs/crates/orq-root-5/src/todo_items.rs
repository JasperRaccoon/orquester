//! Port of apps/daemon/src/todo-items.ts
//!
//! Task items of a todo list's markdown body ("- [ ] item" / "- [x] item" lines) and the ATOMIC toggle route
//! `POST /api/todos/:id/toggle`. The route reads the stored list, edits that one item's mark and hands the store the new body without
//! yielding between the read and the write ([`TodoListManager::update`] replaces the record synchronously before it persists), so no
//! other write can land in between and be lost.
use crate::todos::TodoListManager;
use fastify::Fastify;
use orq_api_5::api_pkg::TodoItemRef;
use rt::{ErrorClass, Result};
use std::borrow::Cow;
use std::rc::Rc;

/// How many of a list's items a refusal names, and the most of each: the list's own text, of any length and count. 70, not more: beside a
/// quote escaped at its longest (602 characters), the longest refusal, the ambiguous one, stays under MAX_ERROR_MESSAGE_CHARS
/// (`mcp/result.rs`), so its tail is never cut whatever the input.
const MAX_LISTED_ITEMS: usize = 40;
const MAX_LISTED_ITEM_CHARS: i64 = 70;

/// A refusal of the caller's item (400 on the route): the message names the list's items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoItemError {
    pub message: String,
}
impl TodoItemError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for TodoItemError {
    fn name(&self) -> Cow<'static, str> {
        "TodoItemError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// What [`toggle_task_item`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToggledTaskItem {
    /// The item as matched, trimmed.
    pub item: String,
    pub checked: bool,
    pub body: String,
    /// False when the item already had that state: `body` is as it was.
    pub changed: bool,
}

/// `body` with one task item checked or unchecked: by its 1-based index among the task items, or by its exact text (trimmed,
/// case-insensitive). `checked: None` flips it. Every other byte is kept. Fails with a [`TodoItemError`].
pub fn toggle_task_item(body: &str, item: &TodoItemRef, checked: Option<bool>) -> Result<ToggledTaskItem> {
    todo!()
}

/// `POST /api/todos/:id/toggle` (both transports, like the other todo routes).
pub fn register_todo_toggle_route(app: &Fastify, todos: Rc<TodoListManager>) {
    todo!()
}
