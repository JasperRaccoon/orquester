//! Port of `toml-document.ts`: a document's syntax tree, to look at.
use crate::cst::Node;
use crate::decode_utf8::strip_leading_bom;
use crate::parse_toml::parse_all;
use rt_core::Result;

/// A parsed document. Not `Send`: its nodes are reference counted.
#[derive(Debug)]
pub struct TomlDocument {
    cst: Vec<Node>,
}

impl TomlDocument {
    /// `new TomlDocument(text)`.
    pub fn new(toml: impl AsRef<str>) -> Result<Self> {
        let source: Vec<u16> = strip_leading_bom(toml.as_ref()).encode_utf16().collect();
        Ok(Self { cst: parse_all(&source)? })
    }

    /// The blocks of the syntax tree, in document order: root key-values, comments, tables and entries of arrays of
    /// tables.
    pub fn cst(&self) -> &[Node] {
        &self.cst
    }
}
