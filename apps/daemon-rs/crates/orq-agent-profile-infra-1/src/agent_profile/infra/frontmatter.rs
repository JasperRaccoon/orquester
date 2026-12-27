//! Port of apps/daemon/src/agent-profile/infra/frontmatter.ts
//!
//! YAML frontmatter of the markdown items every agent shares (`SKILL.md`, commands). A document is an optional `---` block of YAML mapping at
//! the very top, then the body:
//!
//! ```text
//! ---
//! name: review
//! description: "Review: the current diff"
//! ---
//! Body text…
//! ```
//!
//! Parsing is byte-faithful for the body (its line endings and leading blank lines are kept), so parse → serialize of an unchanged document
//! only normalizes the YAML block. Frontmatter is validated before any write (spec §4.5: OpenCode loses its whole config over a bad command
//! frontmatter).
use rt::{Regex, json, str16};
use std::sync::Arc;
use yaml_js::{CustomTags, Options, Tag, TagDefault, Value, Version};

/// TS `Record<string, unknown>` of a frontmatter. YAML values, not JSON ones: a YAML 1.1 date survives a parse → serialize only here.
pub type Frontmatter = yaml_js::Object;

/// A JSON object (a draft's frontmatter) as a [`Frontmatter`].
pub fn frontmatter_from_json(object: &json::Map<String, json::Value>) -> Frontmatter {
    yaml_js::Value::from(object).as_object().cloned().unwrap_or_default()
}

/// A [`Frontmatter`] as it goes over the wire (`JSON.stringify`: a date becomes its ISO string).
pub fn frontmatter_to_json(frontmatter: &Frontmatter) -> json::Map<String, json::Value> {
    match yaml_js::Value::object(frontmatter.clone()).to_json() {
        json::Value::Object(object) => object,
        _ => json::Map::new(),
    }
}

rt::string_enum! {
    /// TS `FrontmatterYamlOptions["yaml"]`.
    pub enum FrontmatterYaml { V1_1 = "1.1" }
}

/// Which YAML the file's reader speaks. The default is YAML 1.2 (the `yaml` package). `"1.1"` is YAML 1.1 as js-yaml 3 reads it (gray-matter,
/// and so OpenCode): `2024-01-01` is a date, `1:30` and `1_000` are numbers, but only `true`/`false` are booleans. Writing for it quotes every
/// string such a reader would take for something else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FrontmatterYamlOptions {
    pub yaml: Option<FrontmatterYaml>,
}
impl FrontmatterYamlOptions {
    /// `{ yaml: "1.1" }`.
    pub const V1_1: Self = Self { yaml: Some(FrontmatterYaml::V1_1) };
}

/// js-yaml 3's booleans: `yes`/`no`/`on`/`off` stay strings.
fn js_yaml_bool() -> Tag {
    Tag {
        identify: Some(Arc::new(|value| matches!(value, Value::Bool(_)))),
        default: TagDefault::True,
        test: Some(Arc::new(|source| matches!(source, "true" | "True" | "TRUE" | "false" | "False" | "FALSE"))),
        resolve: Some(Arc::new(|source, _| Ok(Value::Bool(source.starts_with(['t', 'T']))))),
        ..Tag::new(JS_YAML_BOOL_TAG)
    }
}
const JS_YAML_BOOL_TAG: &str = "tag:yaml.org,2002:bool";

fn yaml_parse_options(options: FrontmatterYamlOptions) -> Options {
    if options.yaml != Some(FrontmatterYaml::V1_1) {
        return Options::default();
    }
    let custom_tags = CustomTags::Map(Arc::new(|tags| {
        let rest = tags.into_iter().filter(|tag| tag.tag() != Some(JS_YAML_BOOL_TAG));
        std::iter::once(js_yaml_bool().into()).chain(rest).collect()
    }));
    Options { version: Version::V1_1, custom_tags: Some(custom_tags), ..Options::default() }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MarkdownDocument {
    /// The YAML mapping; empty when there is none or it is empty.
    pub frontmatter: Frontmatter,
    pub body: String,
    /// Whether the text opened with a (possibly empty) `---` block.
    pub had_frontmatter: bool,
}

const BOM: char = '\u{feff}';
/// The opening fence: `---` alone on the first line.
fn open_re() -> &'static Regex {
    rt::re!(r"^---[ \t]*\r?\n")
}
/// A closing fence line: `---` alone, then a line ending or the end of the text.
fn close_re() -> &'static Regex {
    rt::re!(r"^---[ \t]*(?:\r?\n|$)", "m")
}

/// Splits `text` into frontmatter and body. A leading BOM is dropped; CRLF is accepted. An opening `---` with no closing fence is not
/// frontmatter: the whole text is the body. Fails with an `Error` naming the problem when the block is not valid YAML or not a mapping (a list,
/// a bare string).
pub fn parse_markdown_document(text: &str, options: FrontmatterYamlOptions) -> rt::Result<MarkdownDocument> {
    let source = text.strip_prefix(BOM).unwrap_or(text);
    let whole = || MarkdownDocument { frontmatter: Frontmatter::new(), body: source.to_owned(), had_frontmatter: false };
    let Some(open) = open_re().exec(source) else { return Ok(whole()) };
    let rest = open.after();
    let Some(close) = close_re().exec(rest) else { return Ok(whole()) };
    let block = close.before();
    let body = close.after().to_owned();
    let parsed = if str16::trim(block).is_empty() {
        Value::Null
    } else {
        yaml_js::parse(block, &yaml_parse_options(options)).map_err(|error| rt::Error::new(format!("Invalid YAML frontmatter: {}", error.message())))?
    };
    let frontmatter = match parsed {
        Value::Null | Value::Undefined => Frontmatter::new(),
        Value::Object(object) => (*object).clone(),
        // Objects to `typeof` too: what they have for own keys.
        Value::Date(_) | Value::Map(_) | Value::Set(_) => Frontmatter::new(),
        Value::Bytes(bytes) => bytes.iter().enumerate().map(|(i, byte)| (i.to_string(), Value::from(i64::from(*byte)))).collect(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            return Err(rt::Error::new("Invalid YAML frontmatter: it must be a mapping of keys to values."));
        }
    };
    Ok(MarkdownDocument { frontmatter, body, had_frontmatter: true })
}

/// The document text: a `---` block with `frontmatter` in its own key order (values that need quoting are quoted; long strings are never
/// folded), then `body` as it is. An empty frontmatter writes no block, unless the body itself starts with a `---` line, which would read
/// back as a fence, and so gets an empty block in front of it.
pub fn serialize_markdown_document(frontmatter: &Frontmatter, body: &str, options: FrontmatterYamlOptions) -> rt::Result<String> {
    if frontmatter.values().all(Value::is_undefined) {
        return Ok(if open_re().test(body) { format!("---\n---\n{body}") } else { body.to_owned() });
    }
    let version = if options.yaml == Some(FrontmatterYaml::V1_1) { Version::V1_1 } else { Version::default() };
    let yaml = yaml_js::stringify(Value::object(frontmatter.clone()), &Options { line_width: 0, version, ..Options::default() })?;
    let end = if yaml.ends_with('\n') { "" } else { "\n" };
    Ok(format!("---\n{yaml}{end}---\n{body}"))
}

/// The frontmatter an edit writes (spec: unknown keys on disk survive an edit): `existing` in its order, each key the draft sets overridden in
/// place, new keys appended, keys the draft sets to `null` removed. Keys the draft does not mention (or leaves `undefined`) are kept.
pub fn merge_frontmatter(existing: &Frontmatter, draft: &Frontmatter) -> Frontmatter {
    let mut merged = existing.clone();
    for (key, value) in draft {
        // `merged["__proto__"] = value` sets the prototype of an object without such a key of its own: nothing to write.
        let sets_prototype = key == "__proto__" && !merged.contains_key(key);
        if value.is_null() {
            merged.shift_remove(key);
        } else if !value.is_undefined() && !sets_prototype {
            merged.insert(key.clone(), value.clone());
        }
    }
    merged
}

#[cfg(test)]
#[path = "frontmatter_test.rs"]
mod frontmatter_test;
