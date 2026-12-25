//! The option objects of the package, as one struct.
use crate::node::{Pair, ScalarType};
use crate::tags::TagSpec;
use std::cmp::Ordering;
use std::sync::Arc;

/// The YAML version of documents without a `%YAML` directive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Version {
    /// `"1.1"`: `yes`/`no`/`on`/`off` booleans, dates, sexagesimals, `_` in numbers, `<<` merges.
    V1_1,
    /// `"1.2"`, the core schema.
    #[default]
    V1_2,
    /// `"next"`.
    Next,
}
impl Version {
    pub fn as_str(self) -> &'static str {
        match self {
            Version::V1_1 => "1.1",
            Version::V1_2 => "1.2",
            Version::Next => "next",
        }
    }
}

/// `logLevel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogLevel {
    /// Errors are not thrown and several documents are not an error.
    Silent,
    Error,
    /// Warnings go to `process.emitWarning`.
    #[default]
    Warn,
    Debug,
}

/// `customTags: (tags) => tags`.
pub type TagsFn = Arc<dyn Fn(Vec<TagSpec>) -> Vec<TagSpec> + Send + Sync>;
/// `customTags`.
#[derive(Clone)]
pub enum CustomTags {
    /// Added after the schema's own tags.
    List(Vec<TagSpec>),
    /// `(tags) => tags`: gets the schema's tags and returns the ones to use.
    Map(TagsFn),
}
/// `compat`.
#[derive(Clone)]
pub enum Compat {
    /// The name of a schema.
    Schema(String),
    Tags(Vec<TagSpec>),
}
/// `sortMapEntries: (a, b) => number`.
pub type ComparePairs = Arc<dyn Fn(&Pair, &Pair) -> Ordering + Send + Sync>;
/// `sortMapEntries`.
#[derive(Clone, Default)]
pub enum SortMapEntries {
    #[default]
    No,
    /// By comparing the keys with `<`.
    Yes,
    By(ComparePairs),
}
/// `blockQuote`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlockQuote {
    #[default]
    True,
    False,
    Folded,
    Literal,
}
/// `collectionStyle`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CollectionStyle {
    #[default]
    Any,
    Block,
    Flow,
}

/// `ParseOptions & DocumentOptions & SchemaOptions & CreateNodeOptions & ToJSOptions & ToStringOptions`.
/// Set the members the TypeScript sets, `..Default::default()` for the rest.
#[derive(Clone)]
pub struct Options {
    // ParseOptions
    /// Put the line, column and source line in error messages.
    pub pretty_errors: bool,
    /// Report errors the spec requires for unambiguous content.
    pub strict: bool,
    /// Parse all mapping keys as strings; other keys are errors.
    pub string_keys: bool,
    /// Report duplicate mapping keys.
    pub unique_keys: bool,
    // DocumentOptions
    pub log_level: LogLevel,
    pub version: Version,
    // SchemaOptions
    pub compat: Option<Compat>,
    pub custom_tags: Option<CustomTags>,
    /// Support `<<` merge keys (always on with 1.1).
    pub merge: bool,
    /// Support the 1.1 tags when they are explicit; `None`: true for 1.2, false for 1.1.
    pub resolve_known_tags: Option<bool>,
    /// `core`, `failsafe`, `json` or `yaml-1.1`; `None`: the version's.
    pub schema: Option<String>,
    pub sort_map_entries: SortMapEntries,
    // CreateNodeOptions
    /// Write the second occurrence of the same object as an alias.
    pub alias_duplicate_objects: bool,
    pub anchor_prefix: String,
    /// Flow style for the top-level collection.
    pub flow: bool,
    pub keep_undefined: bool,
    /// The tag of the top-level node, e.g. `"!!omap"`.
    pub tag: Option<String>,
    // ToJSOptions
    /// Mappings become [`crate::Value::Map`].
    pub map_as_map: bool,
    /// Limit on alias expansion; `-1` disables it, `0` disallows aliases.
    pub max_alias_count: i64,
    // ToStringOptions
    pub block_quote: BlockQuote,
    pub collection_style: CollectionStyle,
    /// The type of implicit keys; `None`: `default_string_type`.
    pub default_key_type: Option<ScalarType>,
    pub default_string_type: ScalarType,
    /// `true` forces a `---`, `false` leaves directives out, `None` writes them when there are any.
    pub directives: Option<bool>,
    pub double_quoted_as_json: bool,
    pub double_quoted_min_multi_line_length: i64,
    pub false_str: String,
    pub flow_collection_padding: bool,
    /// Spaces of one indentation level; at least 1.
    pub indent: usize,
    pub indent_seq: bool,
    /// Fold flow scalars and folded blocks at this width; `0` never folds.
    pub line_width: i64,
    pub min_content_width: i64,
    pub null_str: String,
    /// Error on keys that need the explicit `? key` form.
    pub simple_keys: bool,
    /// Prefer (`true`) or avoid (`false`) single quotes.
    pub single_quote: Option<bool>,
    pub trailing_comma: bool,
    pub true_str: String,
    pub verify_alias_order: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            pretty_errors: true,
            strict: true,
            string_keys: false,
            unique_keys: true,
            log_level: LogLevel::Warn,
            version: Version::V1_2,
            compat: None,
            custom_tags: None,
            merge: false,
            resolve_known_tags: None,
            schema: None,
            sort_map_entries: SortMapEntries::No,
            alias_duplicate_objects: true,
            anchor_prefix: "a".into(),
            flow: false,
            keep_undefined: false,
            tag: None,
            map_as_map: false,
            max_alias_count: 100,
            block_quote: BlockQuote::True,
            collection_style: CollectionStyle::Any,
            default_key_type: None,
            default_string_type: ScalarType::Plain,
            directives: None,
            double_quoted_as_json: false,
            double_quoted_min_multi_line_length: 40,
            false_str: "false".into(),
            flow_collection_padding: true,
            indent: 2,
            indent_seq: true,
            line_width: 80,
            min_content_width: 20,
            null_str: "null".into(),
            simple_keys: false,
            single_quote: None,
            trailing_comma: false,
            true_str: "true".into(),
            verify_alias_order: true,
        }
    }
}
