//! `Document`: the parsed or created tree, its directives, errors, and edits by key or path.
use crate::create_node::{self, Creator};
use crate::directives::Directives;
use crate::errors::{YAMLParseError, YAMLWarning};
use crate::js;
use crate::node::{Alias, Collection, CollectionKind, Node, Pair, Visit};
use crate::options::{Options, SortMapEntries, Version};
use crate::stringify;
use crate::tags::Schema;
use crate::to_js;
use crate::value::Value;
use rt_core::{Error, Result};
use std::collections::HashSet;

/// A YAML document. Keys and paths are JS values: `doc.set_in(&["a".into(), 0.into()], "x")`.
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
    /// `doc.setSchema(version, options)`: the version and schema to write and resolve with from now on.
    pub fn set_schema(&mut self, version: Version, options: &Options) -> Result<()> {
        self.schema = schema_for(version, options)?;
        self.directives.yaml_version = version.as_str().into();
        Ok(())
    }

    /// `doc.toJS()`
    pub fn to_js(&self) -> Result<Value> {
        self.to_js_with(&Options::default())
    }
    /// `doc.toJS({ mapAsMap, maxAliasCount })`: reads `map_as_map` and `max_alias_count`.
    pub fn to_js_with(&self, options: &Options) -> Result<Value> {
        to_js::to_js(self, &self.contents, options)
    }
    /// `doc.toJSON()`, as `serde_json`.
    pub fn to_json(&self) -> Result<serde_json::Value> {
        Ok(self.to_js()?.to_json())
    }
    /// `node.toJS(doc)`: the value of one of this document's nodes.
    pub fn node_to_js(&self, node: &Node) -> Result<Value> {
        to_js::to_js(self, node, &Options::default())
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
    /// `doc.createPair(key, value, options)`
    pub fn create_pair(&self, key: impl Into<Value>, value: impl Into<Value>, options: &Options) -> Result<Pair> {
        Ok(Pair { key: self.create_node(key, options)?, value: self.create_node(value, options)? })
    }
    /// `doc.createAlias(node, name)` for the node at `path`: gives it an anchor when it has none (`name`, made unique).
    pub fn create_alias(&mut self, path: &[Value], name: Option<&str>) -> Result<Alias> {
        let names = anchor_names(&self.contents);
        let node = self.get_in_mut(path).ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'anchor')"))?;
        let Some(base) = node.base_mut() else { return Err(Error::type_error("Cannot create property 'anchor' on a plain value")) };
        let source = match base.anchor() {
            Some(a) => a.to_owned(),
            None => match name.filter(|n| !n.is_empty()) {
                Some(n) if !names.contains(n) => n.to_owned(),
                name => find_new_anchor(name.unwrap_or("a"), &names),
            },
        };
        base.anchor = Some(source.clone());
        Ok(Alias { source, ..Alias::default() })
    }

    fn collection(&mut self) -> Result<&mut Collection> {
        self.contents.as_collection_mut().ok_or_else(|| Error::new("Expected a YAML collection as document contents"))
    }
    /// `doc.get(key, true)`: the node at a root key or index.
    pub fn get(&self, key: impl Into<Value>) -> Option<&Node> {
        self.contents.as_collection()?.get(key)
    }
    /// `doc.getIn(path, true)`: the node at a path, the root for an empty one.
    pub fn get_in(&self, path: &[Value]) -> Option<&Node> {
        path.iter().try_fold(&self.contents, |node, key| node.as_collection()?.get(key))
    }
    /// The node at a path, for editing its comments, style, anchor or value.
    pub fn get_in_mut(&mut self, path: &[Value]) -> Option<&mut Node> {
        path.iter().try_fold(&mut self.contents, |node, key| node.as_collection_mut()?.get_mut(key))
    }
    /// `doc.has(key)`
    pub fn has(&self, key: impl Into<Value>) -> bool {
        self.contents.as_collection().is_some_and(|c| c.has(key))
    }
    /// `doc.hasIn(path)`
    pub fn has_in(&self, path: &[Value]) -> bool {
        match path.split_last() {
            None => !matches!(self.contents, Node::Value(Value::Undefined)),
            Some((key, parent)) => self.get_in(parent).and_then(Node::as_collection).is_some_and(|c| c.has(key)),
        }
    }
    /// `doc.set(key, value)`: a scalar's node, comments and anchor stay when its value is replaced by a primitive.
    pub fn set(&mut self, key: impl Into<Value>, value: impl Into<Node>) -> Result<()> {
        self.set_path(&[key.into()], value.into())
    }
    /// `doc.setIn(path, value)`: missing collections on the way are created (a sequence for an integer key).
    pub fn set_in(&mut self, path: &[Value], value: impl Into<Node>) -> Result<()> {
        self.set_path(path, value.into())
    }
    fn set_path(&mut self, path: &[Value], value: Node) -> Result<()> {
        let Some((key, rest)) = path.split_first() else {
            self.contents = value;
            return Ok(());
        };
        if self.contents.is_nullish() {
            self.contents = collection_from_path(&self.schema, &self.options, path, value)?;
            return Ok(());
        }
        let (schema, options) = (self.schema.clone(), self.options.clone());
        edit_in(self.collection()?, key, rest, value, false, &schema, &options)
    }
    /// `doc.add(value)`: a [`Pair`] for a mapping, any node or value for a sequence.
    pub fn add(&mut self, value: impl Into<Node>) -> Result<()> {
        let sort = self.sort();
        self.collection()?.add_node(value.into(), sort.as_ref())
    }
    /// `doc.addIn(path, value)`: adds to the collection at a path.
    pub fn add_in(&mut self, path: &[Value], value: impl Into<Node>) -> Result<()> {
        let value = value.into();
        let Some((key, rest)) = path.split_first() else { return self.add(value) };
        let (schema, options) = (self.schema.clone(), self.options.clone());
        edit_in(self.collection()?, key, rest, value, true, &schema, &options)
    }
    /// `doc.delete(key)`: whether there was one.
    pub fn delete(&mut self, key: impl Into<Value>) -> Result<bool> {
        Ok(self.collection()?.delete(key))
    }
    /// `doc.deleteIn(path)`: whether there was one.
    pub fn delete_in(&mut self, path: &[Value]) -> Result<bool> {
        let Some((last, parents)) = path.split_last() else {
            let had = !self.contents.is_nullish();
            if had {
                self.contents = Node::default();
            }
            return Ok(had);
        };
        let mut coll = self.collection()?;
        for (i, key) in parents.iter().enumerate() {
            coll = coll.get_mut(key).and_then(Node::as_collection_mut).ok_or_else(|| not_a_collection(key, &path[i + 1..]))?;
        }
        Ok(coll.delete(last))
    }
    /// `visit(doc, visitor)`, depth first.
    pub fn visit<'a>(&'a self, visitor: &mut dyn FnMut(&'a Node) -> Visit) {
        self.contents.visit(visitor);
    }
    /// [`Document::visit`] with nodes that can be edited or replaced.
    pub fn visit_mut(&mut self, visitor: &mut dyn FnMut(&mut Node) -> Visit) {
        self.contents.visit_mut(visitor);
    }
    fn sort(&self) -> Option<SortMapEntries> {
        crate::tags::sorts(&self.options).then(|| self.options.sort_map_entries.clone())
    }
}
/// `String(doc)`: `doc.toString()`, or its error.
impl std::fmt::Display for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.to_string_with(&Options::default()) {
            Ok(s) => f.write_str(&s),
            Err(e) => write!(f, "{e}"),
        }
    }
}

fn schema_for(version: Version, options: &Options) -> Result<Schema> {
    match version {
        Version::V1_1 => Schema::new(options, "yaml-1.1", false),
        Version::V1_2 | Version::Next => Schema::new(options, "core", true),
    }
}
fn not_a_collection(key: &Value, rest: &[Value]) -> Error {
    let rest = rest.iter().map(js::to_js_string).collect::<Vec<_>>().join(",");
    Error::new(format!("Expected YAML collection at {}. Remaining path: {rest}", js::to_js_string(key)))
}
/// `collection.setIn` and `collection.addIn`.
fn edit_in(coll: &mut Collection, key: &Value, rest: &[Value], value: Node, add: bool, schema: &Schema, options: &Options) -> Result<()> {
    let sort = crate::tags::sorts(options).then_some(&options.sort_map_entries);
    if rest.is_empty() && !add {
        return coll.set_node(key.clone(), value, sort);
    }
    // As in the original, an omap and a parsed set do not know the schema to make a collection with.
    let has_schema = match coll.kind {
        CollectionKind::OMap => false,
        CollectionKind::Set => coll.base.range.is_none(),
        _ => true,
    };
    match coll.get_mut(key) {
        None if has_schema => {
            let node = collection_from_path(schema, options, rest, value)?;
            coll.set_node(key.clone(), node, sort)
        }
        Some(Node::Collection(next)) => match rest.split_first() {
            None => next.add_node(value, sort),
            Some((key, rest)) => edit_in(next, key, rest, value, add, schema, options),
        },
        _ => Err(not_a_collection(key, rest)),
    }
}
/// The value inside new collections, one per key.
fn collection_from_path(schema: &Schema, options: &Options, path: &[Value], value: Node) -> Result<Node> {
    let empty = Node::default();
    let create = |v: &Value| {
        let options = Options { alias_duplicate_objects: false, keep_undefined: false, ..options.clone() };
        Creator::new(schema, &empty, &options).create_root(v, None).map(|r| r.0)
    };
    let mut skipped = matches!(value, Node::Value(Value::Undefined));
    let mut node = match value {
        Node::Value(v) => create(&v)?,
        Node::Pair(pair) => {
            let mut map = Collection::new(CollectionKind::Map);
            map.items.push(Node::Pair(pair));
            map.into()
        }
        node => node,
    };
    for key in path.iter().rev() {
        let undefined = std::mem::take(&mut skipped);
        node = match key {
            Value::Number(n) if n.fract() == 0.0 && (0.0..4_294_967_296.0).contains(n) => {
                let mut seq = Collection::new(CollectionKind::Seq);
                for _ in 0..*n as usize {
                    seq.items.push(create(&Value::Undefined)?);
                }
                seq.items.push(node);
                seq.into()
            }
            key => {
                let mut map = create_node::map_like(schema, options)?;
                if undefined {
                    node = map.into();
                    continue;
                }
                map.items.push(Pair { key: create(key)?, value: node }.into());
                map.into()
            }
        };
    }
    Ok(node)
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
