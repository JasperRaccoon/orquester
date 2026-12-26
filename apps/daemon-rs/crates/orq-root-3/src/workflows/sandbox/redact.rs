//! Port of apps/daemon/src/workflows/sandbox/redact.ts
//!
//! Automated workflows, secret redaction (spec §5.7).
//!
//! Every VALUE of every secret (≥ 4 characters; shorter ones are noise the UI warns about) is replaced by `«secret:NAME»` in
//! everything persisted or broadcast: block outputs, errors, logs and run events. Values only: object keys are left as written.
//! Longest values first, so a secret that contains another is replaced whole.
//!
//! Growing log files use byte-aware windows in `log_reader.rs`.
use indexmap::IndexMap;
use orq_workflows_1::workflows::contracts::Redactor;
use rt::Regex;
use rt::json::Value;
use std::rc::Rc;

/// Values shorter than this (UTF-16 units) are never redacted (spec §5.7).
pub const MIN_REDACTED_SECRET_LENGTH: usize = 4;

/// One occurrence of a secret; `end` is excluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretMatch {
    pub start: usize,
    pub end: usize,
    pub name: String,
}

/// A [`Redactor`] that also says where the secrets are. An `Rc<dyn SecretRedactor>` coerces to `Rc<dyn Redactor>`.
pub trait SecretRedactor: Redactor {
    /// The longest redacted value, in UTF-8 bytes (0 with nothing to redact).
    fn max_secret_bytes(&self) -> usize;
    /// Every occurrence in `text`, left to right, non-overlapping, the longest value at a position. Positions in UTF-16 units.
    fn matches(&self, text: &str) -> Vec<SecretMatch>;
    /// The same over raw bytes (UTF-8), positions in bytes: for log files, whose bytes need not be valid UTF-8 and whose offsets
    /// must never drift through a decode/encode round trip.
    fn byte_matches(&self, bytes: &[u8]) -> Vec<SecretMatch>;
}

/// What stands for a secret's value.
pub fn secret_placeholder(name: &str) -> String {
    format!("«secret:{name}»")
}

/// `createRedactor`'s object.
struct ValueRedactor {
    /// value → name; the first name (sorted) wins for a value shared by two secrets.
    by_value: IndexMap<String, String>,
    /// Every value, the longest first; `None` with nothing to redact.
    pattern: Option<Regex>,
    max_secret_bytes: usize,
}

impl Redactor for ValueRedactor {
    fn text(&self, value: &str) -> String {
        todo!("{}", value.len())
    }
    fn value(&self, value: Value) -> Value {
        todo!("{}", value.is_null())
    }
}
impl SecretRedactor for ValueRedactor {
    fn max_secret_bytes(&self) -> usize {
        self.max_secret_bytes
    }
    fn matches(&self, text: &str) -> Vec<SecretMatch> {
        todo!("{}", text.len())
    }
    fn byte_matches(&self, bytes: &[u8]) -> Vec<SecretMatch> {
        todo!("{}", bytes.len())
    }
}

/// A redactor of `secrets` (name → value).
pub fn create_redactor(secrets: &IndexMap<String, String>) -> Rc<dyn SecretRedactor> {
    let redactor: ValueRedactor = todo!("{}", secrets.len());
    Rc::new(redactor)
}

/// Every secret value in a context value replaced by its placeholder, in strings and in object keys, since `{{ trigger }}` renders
/// keys too.
pub fn redact_context_value(value: Value, redactor: &dyn SecretRedactor) -> Value {
    todo!("{} {}", value.is_null(), redactor.max_secret_bytes())
}
