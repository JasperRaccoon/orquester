//! Port of apps/daemon/src/todo-items.ts
//!
//! Task items of a todo list's markdown body ("- [ ] item" / "- [x] item" lines) and the ATOMIC toggle route
//! `POST /api/todos/:id/toggle`. The route reads the stored list, edits that one item's mark and hands the store the new body without
//! yielding between the read and the write ([`TodoListManager::update`] replaces the record synchronously before it persists), so no
//! other write can land in between and be lost.
use crate::todos::{TodoListManager, TodoPatch};
use fastify::Fastify;
use orq_api_5::api_pkg::{TodoItemRef, ToggleTodoItemResponse};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use rt::{ErrorClass, Result, json, num, re, str16};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::rc::Rc;

struct BodyLine<'a> {
    text: &'a str,
    newline: &'a str,
}

struct TaskLine<'a> {
    index: usize,
    line_index: usize,
    prefix: &'a str,
    after_mark: &'a str,
    suffix: &'a str,
    item: &'a str,
    checked: bool,
}

fn split_body_lines(body: &str) -> Vec<BodyLine<'_>> {
    let mut lines = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(['\r', '\n']) {
        let (text, after) = rest.split_at(at);
        let (newline, next) = after.split_at(if after.starts_with("\r\n") { 2 } else { 1 });
        lines.push(BodyLine { text, newline });
        rest = next;
    }
    if !rest.is_empty() {
        lines.push(BodyLine { text: rest, newline: "" });
    }
    lines
}

fn task_lines<'a>(lines: &[BodyLine<'a>]) -> Vec<TaskLine<'a>> {
    let mut tasks = Vec::new();
    for (line_index, line) in lines.iter().enumerate() {
        let Some(found) = re!(r"^(\s*[-*]\s+\[)( |x|X)(\]\s*)(.*)$").exec(line.text) else { continue };
        let suffix = found.str(4);
        tasks.push(TaskLine {
            index: tasks.len() + 1,
            line_index,
            prefix: found.str(1),
            after_mark: found.str(3),
            suffix,
            item: str16::trim(suffix),
            checked: found.str(2).eq_ignore_ascii_case("x"),
        });
    }
    tasks
}

/// How many of a list's items a refusal names, and the most of each: the list's own text, of any length and count. 70, not more: beside a
/// quote escaped at its longest (602 characters), the longest refusal, the ambiguous one, stays under MAX_ERROR_MESSAGE_CHARS
/// (`mcp/result.rs`), so its tail is never cut whatever the input.
const MAX_LISTED_ITEMS: usize = 40;
const MAX_LISTED_ITEM_CHARS: i64 = 70;

fn available_items(tasks: &[TaskLine]) -> String {
    let listed: Vec<_> =
        tasks.iter().take(MAX_LISTED_ITEMS).map(|task| format!("{}. {}", task.index, clip_text(task.item, MAX_LISTED_ITEM_CHARS))).collect();
    let listed = listed.join(", ");
    if tasks.len() > MAX_LISTED_ITEMS { format!("{listed}, … ({} items)", tasks.len()) } else { listed }
}

/// A caller's value (a list id, an item's text) as a refusal quotes it: capped, quoted and escaped onto one line. The cap is in code
/// points and comes BEFORE the escaping, so a control character costs six characters: a quote is at most 602.
fn quoted(text: &str) -> String {
    json::quote(&clip_text(text, MAX_ECHO_CHARS))
}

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
    let lines = split_body_lines(body);
    let tasks = task_lines(&lines);
    if tasks.is_empty() {
        return Err(TodoItemError::new("No task items in todo.").into());
    }
    let task = resolve_task(&tasks, item)?;
    let next_checked = checked.unwrap_or(!task.checked);
    if next_checked == task.checked {
        return Ok(ToggledTaskItem { item: task.item.into(), checked: task.checked, body: body.into(), changed: false });
    }
    let mut next = String::with_capacity(body.len());
    for (at, line) in lines.iter().enumerate() {
        if at == task.line_index {
            next.extend([task.prefix, if next_checked { "x" } else { " " }, task.after_mark, task.suffix]);
        } else {
            next.push_str(line.text);
        }
        next.push_str(line.newline);
    }
    Ok(ToggledTaskItem { item: task.item.into(), checked: next_checked, body: next, changed: true })
}

fn resolve_task<'t, 'a>(tasks: &'t [TaskLine<'a>], item: &TodoItemRef) -> Result<&'t TaskLine<'a>, TodoItemError> {
    let refusal = |what: String| TodoItemError::new(format!("{what} Available items: {}.", available_items(tasks)));
    let item = match item {
        TodoItemRef::Index(index) => {
            let task = if num::is_integer(*index) && *index >= 1.0 { tasks.get(*index as usize - 1) } else { None };
            return task.ok_or_else(|| refusal(format!("No task item at index {}.", num::to_string(*index))));
        }
        TodoItemRef::Text(item) => item,
    };

    let needle = str16::trim(item);
    if needle.is_empty() {
        return Err(refusal("Task item text is required.".into()));
    }

    // Lowercased ONCE: the caller's text can be megabytes, and lowercasing it per item blocked the event loop for seconds on a long list.
    let wanted = needle.to_lowercase();
    let mut matches = tasks.iter().filter(|task| task.item.to_lowercase() == wanted);
    match (matches.next(), matches.next()) {
        (Some(task), None) => Ok(task),
        (None, _) => Err(refusal(format!("No task item matching {}.", quoted(item)))),
        (Some(_), Some(_)) => Err(refusal(format!("Task item {} is ambiguous; use index.", quoted(item)))),
    }
}

/// `POST /api/todos/:id/toggle` (both transports, like the other todo routes).
pub fn register_todo_toggle_route(app: &Fastify, todos: Rc<TodoListManager>) {
    app.post("/api/todos/:id/toggle", move |request, reply| {
        let todos = todos.clone();
        async move {
            let refuse = |status: i64, message: &str| reply.code(status).send(json!({ "code": "TODO_ERROR", "message": message }));
            let body = request.body();
            let item = match body.get("item") {
                Some(Value::String(text)) => Some(TodoItemRef::Text(text.clone())),
                Some(Value::Number(index)) => index.as_f64().filter(|index| num::is_integer(*index) && *index >= 1.0).map(TodoItemRef::Index),
                _ => None,
            };
            let checked = body.get("checked");
            let (Some(item), true) = (item, checked.is_none_or(Value::is_boolean)) else {
                return refuse(400, "item (a 1-based index or the item's text) is required; checked must be a boolean.");
            };
            let Some(todo) = todos.get(request.param("id")) else { return refuse(404, "todo not found") };
            let toggled = match toggle_task_item(&todo.body, &item, checked.and_then(Value::as_bool)) {
                Ok(toggled) => toggled,
                Err(error) if error.is::<TodoItemError>() => return refuse(400, error.message()),
                Err(error) => return Err(error),
            };
            // No await between the read above and this call: update() replaces the record before it yields.
            let record =
                if toggled.changed { todos.update(&todo.id, TodoPatch { body: Some(toggled.body), name: None }).await? } else { todo };
            reply.send_json(&ToggleTodoItemResponse { id: record.id, item: toggled.item, checked: toggled.checked, body: record.body })
        }
    });
}
