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
use rt::json;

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

#[derive(Clone, Debug, PartialEq, Default)]
pub struct MarkdownDocument {
    /// The YAML mapping; empty when there is none or it is empty.
    pub frontmatter: Frontmatter,
    pub body: String,
    /// Whether the text opened with a (possibly empty) `---` block.
    pub had_frontmatter: bool,
}

/// Splits `text` into frontmatter and body. A leading BOM is dropped; CRLF is accepted. An opening `---` with no closing fence is not
/// frontmatter: the whole text is the body. Fails with an `Error` naming the problem when the block is not valid YAML or not a mapping (a list,
/// a bare string).
pub fn parse_markdown_document(text: &str, options: FrontmatterYamlOptions) -> rt::Result<MarkdownDocument> {
    todo!()
}

/// The document text: a `---` block with `frontmatter` in its own key order (values that need quoting are quoted; long strings are never
/// folded), then `body` as it is. An empty frontmatter writes no block, unless the body itself starts with a `---` line, which would read
/// back as a fence, and so gets an empty block in front of it.
pub fn serialize_markdown_document(frontmatter: &Frontmatter, body: &str, options: FrontmatterYamlOptions) -> rt::Result<String> {
    todo!()
}

/// The frontmatter an edit writes (spec: unknown keys on disk survive an edit): `existing` in its order, each key the draft sets overridden in
/// place, new keys appended, keys the draft sets to `null` removed. Keys the draft does not mention (or leaves `undefined`) are kept.
pub fn merge_frontmatter(existing: &Frontmatter, draft: &Frontmatter) -> Frontmatter {
    todo!()
}
