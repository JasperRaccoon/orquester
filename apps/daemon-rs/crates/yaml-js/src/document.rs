//! `Document`: the parsed or created tree, its directives and errors.
use crate::create_node::Creator;
use crate::directives::Directives;
use crate::errors::{YAMLParseError, YAMLWarning};
use crate::node::{Node, Visit};
use crate::options::{Options, Version};
use crate::stringify;
use crate::tags::Schema;
use crate::to_js;
use crate::value::Value;
use rt_core::{Error, Result};
use std::collections::HashSet;

/// A YAML document.
#[derive(Clone, Debug)]
pub struct Document {
    /// A comment at the very beginning, before the directives.
    pub comment_before: Option<String>,
    /// A comment at the end.
    pub comment: Option<String>,
    /// The root node; a null plain value when there is none.
    pub contents: Node,
    /// What failed while parsing; a document with errors cannot be written.
    pub errors: Vec<YAMLParseError>,
    pub warnings: Vec<YAMLWarning>,
    pub directives: Directives,
    pub schema: Schema,
    pub options: DocumentOptions,
    /// `[start, contents end, document end]` offsets in the source, in UTF-16 units.
    pub range: Option<[i64; 3]>,
}

/// The options the document was made with.
pub type DocumentOptions = Options;
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options").field("version", &self.version).field("schema", &self.schema).field("line_width", &self.line_width).finish_non_exhaustive()
    }
}

impl Document {
    /// `new Document(value, options)`; an `undefined` value makes an empty document.
    pub fn new(value: impl Into<Value>, options: &Options) -> Result<Self> {
        let mut doc = Self::with_directives(options, Directives::new(options.version.as_str()))?;
        let value = value.into();
        if !value.is_undefined() {
            doc.contents = doc.create_node(value, options)?;
        }
        Ok(doc)
    }
    pub(crate) fn with_directives(options: &Options, directives: Directives) -> Result<Self> {
        let version = if directives.yaml_explicit {
            match directives.yaml_version.as_str() {
                "1.1" => Version::V1_1,
                "next" => Version::Next,
                _ => Version::V1_2,
            }
        } else {
            options.version
        };
        let mut doc = Document {
            comment_before: None,
            comment: None,
            contents: Node::default(),
            errors: Vec::new(),
            warnings: Vec::new(),
            directives,
            schema: schema_for(version, options)?,
            options: options.clone(),
            range: None,
        };
        doc.directives.yaml_version = version.as_str().into();
        Ok(doc)
    }
    /// `doc.toJS()`
    pub fn to_js(&self) -> Result<Value> {
        self.to_js_with(&Options::default())
    }
    /// `doc.toJS({ mapAsMap, maxAliasCount })`: reads `map_as_map` and `max_alias_count`.
    pub fn to_js_with(&self, options: &Options) -> Result<Value> {
        to_js::to_js(self, &self.contents, options)
    }
    /// `doc.toString(options)`: an error when the document has errors. Reads the `ToStringOptions` members only.
    pub fn to_string_with(&self, options: &Options) -> Result<String> {
        if !self.errors.is_empty() {
            return Err(Error::new("Document with errors cannot be stringified"));
        }
        if options.indent == 0 {
            return Err(Error::new("\"indent\" option must be a positive integer, not 0"));
        }
        stringify::stringify_document(self, options)
    }

    /// `doc.createNode(value, options)`: the value as nodes of this document's schema.
    pub fn create_node(&self, value: impl Into<Value>, options: &Options) -> Result<Node> {
        let (mut node, _) = Creator::new(&self.schema, &self.contents, options).create_root(&value.into(), options.tag.as_deref())?;
        if options.flow
            && let Node::Collection(c) = &mut node
        {
            c.flow = Some(true);
        }
        Ok(node)
    }
}

fn schema_for(version: Version, options: &Options) -> Result<Schema> {
    match version {
        Version::V1_1 => Schema::new(options, "yaml-1.1", false),
        Version::V1_2 | Version::Next => Schema::new(options, "core", true),
    }
}

pub(crate) fn anchor_names(root: &Node) -> HashSet<String> {
    let mut names = HashSet::new();
    root.visit(&mut |node| {
        names.extend(node.anchor().map(str::to_owned));
        Visit::Continue
    });
    names
}
/// The prefix with the first number that makes it new.
pub(crate) fn find_new_anchor(prefix: &str, exclude: &HashSet<String>) -> String {
    let mut i = 1;
    loop {
        let name = format!("{prefix}{i}");
        if !exclude.contains(&name) {
            return name;
        }
        i += 1;
    }
}
