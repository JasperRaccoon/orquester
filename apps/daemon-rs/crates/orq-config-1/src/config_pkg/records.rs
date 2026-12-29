//! Port of packages/config/src/records.ts, and what else the tolerant stores share.
//!
//! How the tolerant stores of `@orquester/config` read a list: record by record, so one record another build wrote costs that
//! record and never the file.
use rt::Error;
use rt::json::{self, Map as JsonMap, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::collections::HashSet;
use zod::{DatetimeOptions, Schema, Val, ZodError, z};

type Map = JsonMap<String, Value>;

/// `z.string().datetime({ offset: true })`.
pub fn iso_datetime() -> Schema {
    z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })
}

/// A list read record by record: those that read and that `fresh` accepts (it is asked once per readable record, in order), and the
/// others exactly as found. No list, no records.
pub fn read_records<T: DeserializeOwned>(items: Option<&Value>, schema: &Schema, mut fresh: impl FnMut(&T) -> bool) -> (Vec<T>, Vec<Value>) {
    let mut read = vec![];
    let mut unread = vec![];
    for item in items.and_then(Value::as_array).into_iter().flatten() {
        match schema.safe_parse_as::<T>(item) {
            Ok(record) if fresh(&record) => read.push(record),
            _ => unread.push(item.clone()),
        }
    }
    (read, unread)
}

/// A version-1 store whose list `key` is read by [`read_records`]: its records, the entries it could not use, and every other
/// top-level key, both exactly as found. A bad OUTER shape is an error, a `version` other than 1 included.
pub fn read_record_store<T: DeserializeOwned>(
    raw: &Value,
    what: &str,
    key: &str,
    schema: &Schema,
    fresh: impl FnMut(&T) -> bool,
) -> rt::Result<(Vec<T>, Vec<Value>, Map)> {
    let outer = z::object([("version", z::literal(1).default(1)), (key, z::array(z::unknown()).default(json!([])))])
        .safe_parse(raw)
        .map_err(|error| Error::new(format!("Not a version-1 {what} file ({})", first_problem(&error))))?;
    let (records, rejected) = read_records(outer.get(key), schema, fresh);
    let extra = raw.as_object().map(|record| without_keys(record, &["version", key])).unwrap_or_default();
    Ok((records, rejected, extra))
}

/// A stored repo key as the daemon builds it today: GitLab's SSH-over-443 host is gitlab.com.
pub fn canonical_repo_key(repo_key: &str) -> String {
    repo_key.strip_prefix("altssh.gitlab.com/").map_or_else(|| repo_key.to_owned(), |path| format!("gitlab.com/{path}"))
}

/// `z.string().transform(canonicalRepoKey)`.
pub fn repo_key_string() -> Schema {
    z::string().transform(|key| Val(Some(canonical_repo_key(key.str()).into())))
}

/// A store with the `repoKey` of each record of its list `key` made canonical. A record keeps its own key when another one with the
/// same `identity` fields has the canonical one: neither may hide the other.
pub fn with_canonical_repo_keys(raw: &Value, key: &str, identity: &[&str]) -> Value {
    let id_of = |record: &Value, repo_key: Option<&Value>| {
        let parts = identity.iter().map(|field| record.get(field)).chain([repo_key]);
        json::stringify(&parts.map(|part| part.cloned().unwrap_or_default()).collect::<Value>())
    };
    let mut raw = raw.clone();
    let Some(list) = raw.get_mut(key).and_then(Value::as_array_mut) else { return raw };
    let taken: HashSet<String> = list.iter().map(|record| id_of(record, record.get("repoKey"))).collect();
    for record in list {
        let Some(repo_key) = json::get_str(record, &["repoKey"]).map(|key| Value::from(canonical_repo_key(key))) else { continue };
        if !taken.contains(&id_of(record, Some(&repo_key))) {
            record["repoKey"] = repo_key;
        }
    }
    raw
}

/// `[...read, ...unread]`.
pub fn with_unread<T: Serialize>(read: &[T], unread: &[Value]) -> Value {
    read.iter().map(json::to_value).chain(unread.iter().cloned()).collect()
}

/// Every entry of `record` but those under `keys`, in order.
pub fn without_keys(record: &Map, keys: &[&str]) -> Map {
    record.iter().filter(|(key, _)| !keys.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// The file's `version` as JSON when it has one that is not `version`; `None`: it has none, or that one.
pub fn other_version(record: &Map, version: i64) -> Option<String> {
    record.get("version").filter(|found| json::num(found) != Some(version as f64)).map(json::stringify)
}

/// `<where>: <message>` of the first issue; an issue with no path is about "the file".
pub fn first_problem(error: &ZodError) -> String {
    let issue = error.first();
    let place = issue.map(|issue| issue.path_join(".")).filter(|path| !path.is_empty()).unwrap_or_else(|| "the file".into());
    format!("{place}: {}", issue.map_or("invalid", |issue| &issue.message))
}
