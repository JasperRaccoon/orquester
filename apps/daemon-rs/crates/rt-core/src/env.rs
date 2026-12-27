//! `process.env`. A per-thread view (the daemon is one thread): read from the OS environment on
//! first use, then changed only by `set`/`delete`. Children get exactly what is passed to them, or
//! this view; the C `environ` is never written, so tests on parallel threads do not see each other.
use indexmap::IndexMap;
use std::cell::RefCell;

/// A process environment, in order.
pub type Env = IndexMap<String, String>;

thread_local!(static ENV: RefCell<Env> = RefCell::new(from_os()));

fn from_os() -> Env {
    std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect()
}
/// `{ ...process.env }`.
pub fn all() -> Env {
    ENV.with_borrow(Clone::clone)
}
/// `process.env[name]`.
pub fn get(name: &str) -> Option<String> {
    ENV.with_borrow(|e| e.get(name).cloned())
}
/// `process.env[name] || undefined`: an empty value counts as unset.
pub fn truthy(name: &str) -> Option<String> {
    get(name).filter(|v| !v.is_empty())
}
/// `process.env[name] = value`.
pub fn set(name: impl Into<String>, value: impl Into<String>) {
    let (name, value) = (name.into(), value.into());
    ENV.with_borrow_mut(|e| e.insert(name, value));
}
/// `delete process.env[name]`.
pub fn delete(name: &str) {
    ENV.with_borrow_mut(|e| e.shift_remove(name));
}
