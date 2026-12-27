//! Port of apps/daemon/src/knowledge/store/entry-file.ts
use orq_api_5::api_pkg::{KnowledgeEntryMeta, KnowledgeEntrySource, KnowledgeLinkState, KnowledgeSavedBy};
use orq_config_3::config_pkg::{KNOWLEDGE_ENTRY_FRONTMATTER_KEYS, KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA, KnowledgeEntryFrontmatterConfig};
use rt::{Error, Result, json, str16};
use yaml_js::{Object, Options, Value};

/// `entries/<entryId>.md`: `---`, the YAML frontmatter, `---`, then the verbatim body. The frontmatter is a flat mapping (spec "Storage");
/// unknown keys are returned in `extra` and written back after the known ones.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedEntryFile {
    pub meta: KnowledgeEntryMeta,
    /// What this build cannot carry in `meta`, verbatim: the frontmatter keys it does not know and, under `savedFrom`, the `savedFrom`
    /// mapping as found when it holds keys this build does not know or a `by` it does not know (a newer build's). Both are written back on
    /// every rewrite. YAML values, not JSON: JSON cannot hold all of them.
    pub extra: Object,
    pub body: String,
}

/// `meta.savedFrom` over the stored mapping (if kept in `extra`): its unknown keys and an unknown `by` survive.
fn saved_from_frontmatter(source: &KnowledgeEntrySource, stored: Option<&Value>) -> Object {
    let stored = stored.and_then(Value::as_object);
    let unknown_by = stored.and_then(|stored| stored.get("by")).and_then(Value::as_str).filter(|by| KnowledgeSavedBy::from_name(by).is_none());
    let by = unknown_by.unwrap_or(source.by.as_str());
    let mut out = stored.cloned().unwrap_or_default();
    out.insert("by".to_owned(), by.into());
    if let Some(session_id) = json::non_empty(source.session_id.as_deref()) {
        out.insert("sessionId".to_owned(), session_id.into());
    }
    out
}

const OPEN: &str = "---\n";
const CLOSE: &str = "\n---\n";

/// The file's text.
pub fn serialize_entry_file(meta: &KnowledgeEntryMeta, extra: &Object, body: &str) -> Result<String> {
    let mut front = Object::from_iter([
        ("id".to_owned(), Value::from(&meta.id)),
        ("title".to_owned(), Value::from(&meta.title)),
        ("kind".to_owned(), Value::from(&meta.kind)),
        ("author".to_owned(), nullable(&meta.author)),
        ("handle".to_owned(), nullable(&meta.handle)),
        ("url".to_owned(), nullable(&meta.url)),
        ("postedAt".to_owned(), nullable(&meta.posted_at)),
        ("savedAt".to_owned(), Value::from(&meta.saved_at)),
        ("updatedAt".to_owned(), Value::from(&meta.updated_at)),
        ("savedFrom".to_owned(), Value::object(saved_from_frontmatter(&meta.saved_from, extra.get("savedFrom")))),
        ("collections".to_owned(), Value::array(meta.collections.iter().map(Value::from).collect())),
        ("contentHash".to_owned(), Value::from(&meta.content_hash)),
        ("linkState".to_owned(), Value::from(meta.link_state.as_str())),
    ]);
    for (key, value) in extra {
        // Assigned to a JS object, `__proto__` sets the prototype: no frontmatter is written for it.
        if key != "__proto__" && !KNOWLEDGE_ENTRY_FRONTMATTER_KEYS.contains(&key.as_str()) {
            front.insert(key.clone(), value.clone());
        }
    }
    let yaml = yaml_js::stringify(Value::object(front), &Options { line_width: 0, ..Options::default() })?;
    Ok(format!("{OPEN}{yaml}---\n{body}"))
}

fn nullable(text: &Option<String>) -> Value {
    text.as_ref().map_or(Value::Null, Value::from)
}

/// Strict: the file must open with a frontmatter block that is one YAML mapping the schema accepts, and whose `id` is `expected_id` (the
/// file stem). Fails with a short reason otherwise.
pub fn parse_entry_file(text: &str, expected_id: &str) -> Result<ParsedEntryFile> {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !normalized.starts_with(OPEN) {
        return Err(Error::new("no frontmatter"));
    }
    let from = OPEN.len() - 1;
    let Some(end) = normalized[from..].find(CLOSE).map(|at| at + from) else {
        return Err(Error::new("unterminated frontmatter"));
    };
    // `slice(OPEN.length, end + 1)`: "" when the block closes at once.
    let yaml_text = normalized.get(OPEN.len()..end + 1).unwrap_or_default();
    let body = &normalized[end + CLOSE.len()..];
    let doc = yaml_js::parse_document(yaml_text, &Options { unique_keys: true, pretty_errors: false, ..Options::default() })?;
    if let Some(error) = doc.errors.first() {
        let line = error.message.split('\n').next().unwrap_or_default();
        return Err(Error::new(format!("frontmatter is not valid YAML ({line})")));
    }
    let raw = doc.to_js()?;
    let Some(raw) = raw.as_object() else {
        return Err(Error::new("frontmatter is not a mapping"));
    };
    let front = KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA.safe_parse(&Value::object(raw.clone()).to_json()).map_err(|error| {
        let issue = error.issues.first();
        let path = issue.map(|issue| issue.path.iter().map(ToString::to_string).collect::<Vec<_>>().join(".")).unwrap_or_default();
        let message = issue.map_or("invalid", |issue| issue.message.as_str());
        Error::new(format!("frontmatter {}: {message}", if path.is_empty() { "shape" } else { &path }))
    })?;
    let front: KnowledgeEntryFrontmatterConfig = json::from_value(front)?;
    if front.id != expected_id {
        return Err(Error::new("frontmatter id does not match the file name"));
    }
    let session_id = front.saved_from.session_id.clone().filter(|id| !id.is_empty());
    // An unknown `by` (a newer build's) reads as what the entry shows it is: saved by a chat when it names one, by the user otherwise. The
    // stored value stays in `extra` for the rewrite.
    let by = KnowledgeSavedBy::from_name(&front.saved_from.by).unwrap_or(if session_id.is_some() { KnowledgeSavedBy::Agent } else { KnowledgeSavedBy::User });
    let mut collections: Vec<String> = Vec::with_capacity(front.collections.len());
    for collection in front.collections {
        if !collections.contains(&collection) {
            collections.push(collection);
        }
    }
    let meta = KnowledgeEntryMeta {
        id: front.id,
        title: front.title,
        kind: front.kind,
        author: front.author,
        handle: front.handle,
        url: front.url,
        posted_at: front.posted_at,
        updated_at: front.updated_at.unwrap_or_else(|| front.saved_at.clone()),
        saved_at: front.saved_at,
        saved_from: KnowledgeEntrySource { by, session_id },
        collections,
        content_hash: front.content_hash,
        link_state: KnowledgeLinkState::from_name(front.link_state.as_str()).unwrap_or(KnowledgeLinkState::Pending),
    };
    let mut extra: Object =
        raw.iter().filter(|(key, _)| !KNOWLEDGE_ENTRY_FRONTMATTER_KEYS.contains(&key.as_str())).map(|(key, value)| (key.clone(), value.clone())).collect();
    if let Some(value) = raw.get("savedFrom")
        && let Some(stored) = value.as_object()
        && (by.as_str() != front.saved_from.by || stored.keys().any(|key| key != "by" && key != "sessionId"))
    {
        extra.insert("savedFrom".to_owned(), value.clone());
    }
    Ok(ParsedEntryFile { meta, extra, body: body.to_owned() })
}

/// The myKG input copy: a plain header line, the title, the verbatim body. No collections, no frontmatter. Reads `meta`'s `author`, `handle`,
/// `kind`, `posted_at` and `title`.
pub fn render_mykg_input(meta: &KnowledgeEntryMeta, body: &str) -> String {
    fn trimmed(text: &Option<String>) -> Option<&str> {
        json::non_empty(text.as_deref().map(str16::trim))
    }
    let mut parts: Vec<String> = Vec::new();
    match (trimmed(&meta.author), trimmed(&meta.handle)) {
        (Some(author), Some(handle)) => parts.push(format!("Author: {author} (@{handle})")),
        (Some(author), None) => parts.push(format!("Author: {author}")),
        (None, Some(handle)) => parts.push(format!("Author: @{handle}")),
        (None, None) => {}
    }
    let kind = str16::trim(&meta.kind);
    if !kind.is_empty() {
        parts.push(kind.to_owned());
    }
    if let Some(posted_at) = trimmed(&meta.posted_at) {
        parts.push(posted_at.to_owned());
    }
    let title = rt::re!(r"\s+", "g").replace(&meta.title, " ");
    let title = str16::trim(&title);
    let title = if title.is_empty() { String::new() } else { format!("# {title}") };
    let header = parts.join(" · ");
    let sections: Vec<&str> = [header.as_str(), &title, str16::trim_end(body)].into_iter().filter(|part| !part.is_empty()).collect();
    format!("{}\n", sections.join("\n\n"))
}

#[cfg(test)]
#[path = "entry_file_test.rs"]
mod entry_file_test;
