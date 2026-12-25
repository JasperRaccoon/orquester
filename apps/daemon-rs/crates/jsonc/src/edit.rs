//! Port of `jsonc-parser/lib/umd/impl/edit.js`.
use crate::format::{FormattingOptions, UnitEdit, format_units, is_eol};
use crate::json::{stringify, stringify_str};
use crate::parser::{NodeType, ParseOptions, Segment, find_node_at_location, parse_tree_units};
use crate::text::{decode, encode, substring};
use crate::{Edit, EditResult, Range};
use rt_core::{Error, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;

/// How [`modify`] writes; the default writes compact JSON and overwrites array items. Usable in a `const`.
#[derive(Clone, Default)]
pub struct ModificationOptions {
    /// Formats the changed lines; without it the new text goes in unformatted.
    pub formatting_options: Option<FormattingOptions>,
    /// Inserts at an existing array index instead of overwriting the item.
    pub is_array_insertion: bool,
    /// Where a new property goes, given the object's property names; absent is last.
    pub get_insertion_index: Option<Rc<dyn Fn(&[String]) -> i64>>,
}

impl fmt::Debug for ModificationOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModificationOptions")
            .field("formatting_options", &self.formatting_options)
            .field("is_array_insertion", &self.is_array_insertion)
            .field("get_insertion_index", &self.get_insertion_index.is_some())
            .finish()
    }
}

/// What V8 says of `undefined.<property>`.
fn undefined_read(property: &str) -> Error {
    Error::type_error(format!("Cannot read properties of undefined (reading '{property}')"))
}

/// The edits that set the value at `path`, creating what is missing on the way; `None` removes it. Apply them with [`crate::apply_edits`].
/// Fails when the path does not fit the document: a key into an array, a removal from an empty text or of a missing array item.
pub fn modify(text: &str, path: &[Segment], value: Option<&Value>, options: &ModificationOptions) -> Result<EditResult> {
    let units = encode(text);
    let root = parse_tree_units(&units, None, ParseOptions::default())?;
    let mut value = value.map(Cow::Borrowed);
    let mut path = path;
    let mut parent = None;
    let mut last_segment = None;
    while let Some((last, rest)) = path.split_last() {
        last_segment = Some(last);
        path = rest;
        parent = root.as_ref().and_then(|root| find_node_at_location(root, path));
        match value.take() {
            Some(inner) if parent.is_none() => {
                value = Some(Cow::Owned(match last {
                    Segment::Key(key) => Value::Object(Map::from_iter([(key.clone(), inner.into_owned())])),
                    Segment::Index(_) => Value::Array(vec![inner.into_owned()]),
                }));
            }
            kept => {
                value = kept;
                break;
            }
        }
    }
    // `${JSON.stringify(value)}`
    let new_value = || value.as_deref().map_or_else(|| "undefined".to_owned(), stringify);
    let edit = |offset: i64, length: i64, content: String| with_formatting(&units, Edit { offset, length, content }, options);

    let Some(parent) = parent else {
        // empty document
        if value.is_none() {
            return Err(Error::new("Can not delete in empty document"));
        }
        let (offset, length) = root.map_or((0, 0), |root| (root.offset(), root.length()));
        return edit(offset, length, new_value());
    };
    let children = parent.children();
    let count = children.len() as i64;
    let child = |index: i64| usize::try_from(index).ok().and_then(|index| children.get(index));
    let end_of = |index: i64| child(index).map(|node| node.offset() + node.length()).ok_or_else(|| undefined_read("offset"));

    match (parent.node_type(), last_segment) {
        (NodeType::Object, Some(Segment::Key(key))) => {
            let Some(existing) = find_node_at_location(&parent, &[Segment::Key(key.clone())]) else {
                if value.is_none() {
                    return Ok(Vec::new()); // property does not exist, nothing to do
                }
                let new_property = format!("{}: {}", stringify_str(key), new_value());
                let index = match &options.get_insertion_index {
                    Some(get_insertion_index) => {
                        let name = |p: &crate::Node| p.child(0).and_then(|key| Some(key.value()?.as_str()?.to_owned())).unwrap_or_default();
                        get_insertion_index(&children.iter().map(name).collect::<Vec<_>>())
                    }
                    None => count,
                };
                return if index > 0 {
                    edit(end_of(index - 1)?, 0, format!(",{new_property}"))
                } else if count == 0 {
                    edit(parent.offset() + 1, 0, new_property)
                } else {
                    edit(parent.offset() + 1, 0, format!("{new_property},"))
                };
            };
            if value.is_some() {
                // set value of existing property
                return edit(existing.offset(), existing.length(), new_value());
            }
            let property = existing.parent().ok_or_else(|| Error::new("Malformed AST"))?;
            let property_index = children.iter().position(|child| *child == property).map_or(-1, |index| index as i64);
            let mut remove_end = property.offset() + property.length();
            let remove_begin = if property_index > 0 {
                // remove the comma of the previous node
                end_of(property_index - 1)?
            } else {
                if let Some(next) = child(1) {
                    // remove the comma of the next node
                    remove_end = next.offset();
                }
                parent.offset() + 1
            };
            edit(remove_begin, remove_end - remove_begin, String::new())
        }
        (NodeType::Array, Some(Segment::Index(-1))) => {
            // Insert
            if count == 0 { edit(parent.offset() + 1, 0, new_value()) } else { edit(end_of(count - 1)?, 0, format!(",{}", new_value())) }
        }
        (NodeType::Array, Some(Segment::Index(index))) if value.is_none() => {
            // Removal
            if count == 1 {
                // only item
                edit(parent.offset() + 1, parent.length() - 2, String::new())
            } else if count - 1 == *index {
                // last item
                let offset = end_of(index - 1)?;
                let parent_end_offset = parent.offset() + parent.length();
                edit(offset, parent_end_offset - 2 - offset, String::new())
            } else {
                let offset = child(*index).ok_or_else(|| undefined_read("offset"))?.offset();
                let next = child(index + 1).ok_or_else(|| undefined_read("offset"))?.offset();
                edit(offset, next - offset, String::new())
            }
        }
        (NodeType::Array, Some(Segment::Index(index))) => {
            if !options.is_array_insertion && count > *index {
                let to_modify = child(*index).ok_or_else(|| undefined_read("offset"))?;
                edit(to_modify.offset(), to_modify.length(), new_value())
            } else if count == 0 || *index == 0 {
                edit(parent.offset() + 1, 0, if count == 0 { new_value() } else { format!("{},", new_value()) })
            } else {
                edit(end_of((*index).min(count) - 1)?, 0, format!(",{}", new_value()))
            }
        }
        (parent_type, last_segment) => {
            // The original has the two words the wrong way round.
            let kind = if matches!(last_segment, Some(Segment::Index(_))) { "property" } else { "index" };
            Err(Error::new(format!("Can not add {kind} to parent of type {parent_type}")))
        }
    }
}

fn with_formatting(text: &[u16], edit: Edit, options: &ModificationOptions) -> Result<EditResult> {
    let Some(formatting_options) = &options.formatting_options else {
        return Ok(vec![edit]);
    };
    // apply the edit
    let content = encode(&edit.content);
    let content_length = content.len() as i64;
    let mut new_text = apply_edit(text, edit.offset, edit.length, &content);
    // format the new text
    let mut begin = edit.offset;
    let mut end = edit.offset + content_length;
    if edit.length == 0 || content_length == 0 {
        // insert or remove
        while begin > 0 && !is_eol(&new_text, begin - 1) {
            begin -= 1;
        }
        while end < new_text.len() as i64 && !is_eol(&new_text, end) {
            end += 1;
        }
    }
    let edits =
        format_units(&new_text, Some(Range { offset: begin, length: end - begin }), &FormattingOptions { keep_lines: false, ..formatting_options.clone() });
    // apply the formatting edits and track the begin and end offsets of the changes
    for edit in edits.iter().rev() {
        begin = begin.min(edit.offset);
        end = end.max(edit.offset + edit.length);
        end += edit.content.as_ref().ok_or_else(|| undefined_read("length"))?.len() as i64 - edit.length;
    }
    new_text = apply_ascending(new_text, &edits);
    // create a single edit with all changes
    let edit_length = text.len() as i64 - (new_text.len() as i64 - end) - begin;
    Ok(vec![Edit { offset: begin, length: edit_length, content: decode(substring(&new_text, begin, end)) }])
}

/// `text.substring(0, offset) + content + text.substring(offset + length)`.
fn apply_edit(text: &[u16], offset: i64, length: i64, content: &[u16]) -> Vec<u16> {
    let (before, after) = (substring(text, 0, offset), substring(text, offset + length, text.len() as i64));
    [before, content, after].concat()
}

/// An edit's place and its content.
pub(crate) trait AsUnits {
    fn place(&self) -> (i64, i64);
    fn content(&self) -> Cow<'_, [u16]>;
}
impl AsUnits for UnitEdit {
    fn place(&self) -> (i64, i64) {
        (self.offset, self.length)
    }
    fn content(&self) -> Cow<'_, [u16]> {
        Cow::Borrowed(self.content.as_deref().unwrap_or(&[]))
    }
}
impl AsUnits for &Edit {
    fn place(&self) -> (i64, i64) {
        (self.offset, self.length)
    }
    fn content(&self) -> Cow<'_, [u16]> {
        Cow::Owned(encode(&self.content))
    }
}

/// `applyEdit` with each edit, last to first. Edits in order and inside the text, the normal case, are applied in one pass.
pub(crate) fn apply_ascending<E: AsUnits>(text: Vec<u16>, edits: &[E]) -> Vec<u16> {
    let mut position = 0;
    let well_formed = edits.iter().map(AsUnits::place).all(|(offset, length)| {
        let in_order = offset >= position && length >= 0;
        position = offset + length;
        in_order
    });
    if !well_formed || position > text.len() as i64 {
        return edits.iter().rev().fold(text, |text, edit| {
            let (offset, length) = edit.place();
            apply_edit(&text, offset, length, &edit.content())
        });
    }
    let mut out = Vec::with_capacity(text.len());
    let mut position = 0;
    for edit in edits {
        let (offset, length) = edit.place();
        out.extend_from_slice(substring(&text, position, offset));
        out.extend_from_slice(&edit.content());
        position = offset + length;
    }
    out.extend_from_slice(substring(&text, position, text.len() as i64));
    out
}
