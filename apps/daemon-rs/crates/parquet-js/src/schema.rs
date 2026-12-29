//! The schema tree (`schema.js`).
use crate::metadata::SchemaElement;
use crate::reader::{MAX_DEPTH, too_deep};
use rt_core::{Error, Result};

/// A schema element with its children.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchemaTree {
    /// Schema elements in this subtree.
    pub count: usize,
    pub element: SchemaElement,
    pub children: Vec<SchemaTree>,
    /// Names from the root's child down to this one.
    pub path: Vec<String>,
}

pub(crate) fn schema_tree(schema: &[SchemaElement], root: usize, path: Vec<String>) -> Result<SchemaTree> {
    // Every level is a schema element, so only a corrupt file nests this deep.
    if path.len() > MAX_DEPTH {
        return Err(too_deep());
    }
    let element = schema.get(root).ok_or_else(|| Error::undefined_read("num_children"))?;
    let mut tree = SchemaTree { count: 1, element: element.clone(), children: Vec::new(), path };
    let wanted = element.num_children.unwrap_or(0);
    while (tree.children.len() as i64) < wanted {
        let at = root + tree.count;
        let name = schema.get(at).ok_or_else(|| Error::undefined_read("name"))?.name.clone();
        let mut path = tree.path.clone();
        path.push(name);
        let child = schema_tree(schema, at, path)?;
        tree.count += child.count;
        tree.children.push(child);
    }
    Ok(tree)
}

/// Elements from the root to the named one.
pub(crate) fn schema_path<'t>(root: &'t SchemaTree, name: &[String]) -> Result<Vec<&'t SchemaTree>> {
    let mut path = vec![root];
    let mut tree = root;
    for part in name {
        tree = tree.children.iter().find(|c| c.element.name == *part).ok_or_else(|| Error::new(format!("parquet schema element not found: {}", name.join(","))))?;
        path.push(tree);
    }
    Ok(path)
}

pub(crate) fn max_repetition_level(path: &[&SchemaTree]) -> usize {
    path.iter().filter(|t| t.element.repetition_type == Some("REPEATED")).count()
}
pub(crate) fn max_definition_level(path: &[&SchemaTree]) -> usize {
    path.iter().skip(1).filter(|t| t.element.repetition_type != Some("REQUIRED")).count()
}

pub(crate) fn is_list_like(schema: &SchemaTree) -> Result<bool> {
    if schema.element.converted_type != Some("LIST") || schema.children.len() > 1 {
        return Ok(false);
    }
    let child = schema.children.first().ok_or_else(|| Error::undefined_read("children"))?;
    Ok(child.children.len() <= 1 && child.element.repetition_type == Some("REPEATED"))
}
pub(crate) fn is_map_like(schema: &SchemaTree) -> Result<bool> {
    if schema.element.converted_type != Some("MAP") || schema.children.len() > 1 {
        return Ok(false);
    }
    let child = schema.children.first().ok_or_else(|| Error::undefined_read("children"))?;
    let repeated = |name: &str| child.children.iter().find(|c| c.element.name == name).is_some_and(|c| c.element.repetition_type == Some("REPEATED"));
    Ok(child.children.len() == 2 && child.element.repetition_type == Some("REPEATED") && !repeated("key") && !repeated("value"))
}
/// Not nested.
pub(crate) fn is_flat_column(path: &[&SchemaTree]) -> bool {
    matches!(path, [_, column] if column.element.repetition_type != Some("REPEATED") && column.children.is_empty())
}
