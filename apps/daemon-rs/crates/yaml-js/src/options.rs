//! The option objects of the package, as one struct.
use crate::node::ScalarType;
use crate::tags::TagSpec;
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

/// The members of `ParseOptions & DocumentOptions & SchemaOptions & ToStringOptions` the daemon uses.
/// Set the members the TypeScript sets, `..Default::default()` for the rest.
#[derive(Clone)]
pub struct Options {
    // ParseOptions
    /// Put the line, column and source line in error messages.
    pub pretty_errors: bool,
    /// Report errors the spec requires for unambiguous content.
    pub strict: bool,
    /// Report duplicate mapping keys.
    pub unique_keys: bool,
    // DocumentOptions
    pub log_level: LogLevel,
    pub version: Version,
    // SchemaOptions
    pub custom_tags: Option<CustomTags>,
    // ToStringOptions
    /// The type of implicit keys; `None`: `default_string_type`.
    pub default_key_type: Option<ScalarType>,
    pub default_string_type: ScalarType,
    /// Spaces of one indentation level; at least 1.
    pub indent: usize,
    /// Fold flow scalars and folded blocks at this width; `0` never folds.
    pub line_width: i64,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            pretty_errors: true,
            strict: true,
            unique_keys: true,
            log_level: LogLevel::Warn,
            version: Version::V1_2,
            custom_tags: None,
            default_key_type: None,
            default_string_type: ScalarType::Plain,
            indent: 2,
            line_width: 80,
        }
    }
}
