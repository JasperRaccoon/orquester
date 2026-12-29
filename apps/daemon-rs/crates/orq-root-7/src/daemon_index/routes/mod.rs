//! The API of one app, one file per area. Each `register` declares its area's routes, in `create_server`'s order.
use super::server::ServerContext;
use fastify::{Payload, Reply, Request};
use orq_config_3::config_pkg::fs::FsSandboxError;
use orq_root_3::git::GitError;
use rt::json::{Value, not_a_string};
use rt::{Error, ErrorClass, Result, json};
use serde_json::json;
use std::borrow::Cow;
use std::future::Future;
use std::rc::Rc;

pub(super) mod agent_accounts;
pub(super) mod browsers;
pub(super) mod config;
pub(super) mod files;
pub(super) mod git;
pub(super) mod git_accounts;
pub(super) mod library;
pub(super) mod projects;
pub(super) mod sessions;
pub(super) mod streams;
pub(super) mod system;
pub(super) mod web;

/// Answer an error of a git route: a field of the wrong type is 400 INVALID_REQUEST, a sandbox escape 403 FS_FORBIDDEN, a `GitError` its
/// status and code (GIT_ERROR without one), anything else 500 GIT_ERROR.
pub(super) fn git_error(reply: &Reply, error: &Error) -> Result<Payload> {
    if error.is::<RequestFieldError>() {
        return refuse(reply, 400, "INVALID_REQUEST", error.message());
    }
    if error.is::<FsSandboxError>() {
        return refuse(reply, 403, "FS_FORBIDDEN", error.message());
    }
    let git = error.downcast_ref::<GitError>();
    // A box project's git panel learns BOX_NOT_READY (its box is away) rather than GIT_ERROR.
    let code = git.and_then(|git| json::non_empty(git.code.as_deref())).unwrap_or("GIT_ERROR");
    refuse(reply, git.map_or(500, |git| git.status), code, error.message())
}

/// `run` as a route handler over `ctx`.
fn on<F>(ctx: &Rc<ServerContext>, run: impl Fn(Rc<ServerContext>, Request, Reply) -> F + 'static) -> impl Fn(Request, Reply) -> F + 'static
where
    F: Future<Output = Result<Payload>> + 'static,
{
    let ctx = ctx.clone();
    move |request, reply| run(ctx.clone(), request, reply)
}

/// A handler's plain answer.
fn answer<T: serde::Serialize + ?Sized>(value: &T) -> Result<Payload> {
    Ok(Payload::json(value))
}

/// `reply.code(status).send({ code, message })`.
fn refuse(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.code(status).send(json!({ "code": code, "message": message }))
}

/// `reply.code(status).send()`.
fn end(reply: &Reply, status: i64) -> Result<Payload> {
    reply.code(status).send(())
}

/// Answer an error of a file route: a sandbox escape is 403 FS_FORBIDDEN, anything else 400 FS_ERROR.
fn fs_error(reply: &Reply, error: &Error) -> Result<Payload> {
    if error.is::<FsSandboxError>() { refuse(reply, 403, "FS_FORBIDDEN", error.message()) } else { refuse(reply, 400, "FS_ERROR", error.message()) }
}

/// `request.body ?? {}`. A body that is no object has no fields.
fn body(request: &Request) -> Value {
    request.body_value().filter(|body| !body.is_null()).unwrap_or_else(|| json!({}))
}

/// `request.query`: a parameter given several times is a list, which passes for a value until something reads it as a string.
fn query(request: &Request) -> Value {
    request.query().to_value()
}

/// `body[name]`, `None` when it is missing or null (`??`).
fn given<'a>(body: &'a Value, name: &str) -> Option<&'a Value> {
    body.get(name).filter(|value| !value.is_null())
}

/// `body[name]` when it is a string.
fn text<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.get(name).and_then(Value::as_str)
}

/// `body[name]` when it is a string that is not empty.
fn filled<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    json::non_empty(text(body, name))
}

/// A field of a request's body or query that holds another type than its own.
struct RequestFieldError {
    name: &'static str,
    kind: &'static str,
}
impl RequestFieldError {
    fn no_text(name: &'static str) -> Self {
        Self { name, kind: "a string" }
    }
    fn no_text_list(name: &'static str) -> Self {
        Self { name, kind: "a list of strings" }
    }
}
impl ErrorClass for RequestFieldError {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        format!("{} must be {}.", self.name, self.kind)
    }
}

/// `from[name]`, `None` when it is missing or null; a [`RequestFieldError`] for anything but a string.
fn text_field<'a>(from: &'a Value, name: &'static str) -> Result<Option<&'a str>> {
    given(from, name).map(|value| value.as_str().ok_or_else(|| RequestFieldError::no_text(name).into())).transpose()
}

/// `from[name]`, `None` when it is missing or null; a [`RequestFieldError`] for anything but a list of strings.
fn text_list_field(from: &Value, name: &'static str) -> Result<Option<Vec<String>>> {
    let texts = |value: &Value| value.as_array()?.iter().map(|item| item.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>();
    given(from, name).map(|value| texts(value).ok_or_else(|| RequestFieldError::no_text_list(name).into())).transpose()
}

/// Answer a [`RequestFieldError`] as 400 INVALID_REQUEST; anything else is thrown on.
fn field_error(reply: &Reply, error: Error) -> Result<Payload> {
    if !error.is::<RequestFieldError>() {
        return Err(error);
    }
    refuse(reply, 400, "INVALID_REQUEST", error.message())
}

/// A path a file route is given: `resolve(value)`, which throws for anything but a string.
fn path_argument(value: Option<&Value>) -> Result<String> {
    value.and_then(Value::as_str).map(str::to_owned).ok_or_else(|| not_a_string("paths[0]", value))
}
