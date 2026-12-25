//! Port of `toml-document.ts`: a document that keeps its syntax tree between edits.
use crate::cst::Node;
use crate::cst_source::{ParentLinks, attach_sources};
use crate::date_format::DateKind;
use crate::decode_utf8::{UTF8_BOM, decode_utf8_bytes, has_leading_bom, strip_leading_bom};
use crate::location::{pos, zero};
use crate::parse_toml::{Blocks, parse_all};
use crate::patch::{Explicit, patch_cst};
use crate::to_js::{ParseOptions, items_to_js};
use crate::toml_format::{FormatArg, PartialTomlFormat, TomlFormat, detect_newline};
use crate::truncate::truncate_cst;
use crate::value::{ToTomlTable, TomlTable, TomlValue};
use rt_core::Result;
use std::borrow::Cow;
use std::rc::Rc;

/// A parsed document that can be patched or replaced. Not `Send`: its nodes are reference counted.
#[derive(Debug)]
pub struct TomlDocument {
    cst: Vec<Node>,
    text: String,
    format: TomlFormat,
    options: ParseOptions,
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

impl TomlDocument {
    /// `new TomlDocument(text)`.
    pub fn new(toml: impl AsRef<str>) -> Result<Self> {
        Self::with_options(toml, ParseOptions::default())
    }
    /// `new TomlDocument(text, options)`.
    pub fn with_options(toml: impl AsRef<str>, options: ParseOptions) -> Result<Self> {
        let source = toml.as_ref();
        let text = strip_leading_bom(source).to_owned();
        let cst = parse_all(&utf16(&text))?;
        let format = TomlFormat::auto_detect_with(source, Some(&cst));
        Ok(Self { cst, text, format, options })
    }
    /// `new TomlDocument(bytes, options)`; invalid UTF-8 is a `TypeError`.
    pub fn from_bytes(toml: &[u8], options: ParseOptions) -> Result<Self> {
        Self::with_options(decode_utf8_bytes(toml)?, options)
    }

    /// The document's text.
    pub fn to_toml_string(&self) -> String {
        if self.format.leading_bom { format!("{UTF8_BOM}{}", self.text) } else { self.text.clone() }
    }

    /// The document's value. Its dates are plain ones (`DateKind::Date`), unlike those of `parse`.
    pub fn to_js_object(&self) -> Result<TomlTable> {
        fn strip(value: &mut TomlValue) {
            match value {
                TomlValue::Date(date) => *date = date.to_plain(),
                TomlValue::Array(items) => items.iter_mut().for_each(strip),
                TomlValue::Table(table) => strip_table(table),
                _ => {}
            }
        }
        fn strip_table(table: &mut TomlTable) {
            // Assigning it on a plain object sets the prototype instead.
            table.remove("__proto__");
            table.iter_mut().for_each(|(_, value)| strip(value));
        }
        let mut value = items_to_js(&self.cst, &utf16(&self.text), self.options)?;
        strip_table(&mut value);
        Ok(value)
    }

    /// The blocks of the syntax tree, in document order: root key-values, comments, tables and entries of arrays of
    /// tables.
    pub fn cst(&self) -> &[Node] {
        &self.cst
    }

    /// Makes the document hold `updated`, keeping the formatting and comments of what does not change.
    pub fn patch(&mut self, updated: &(impl ToTomlTable + ?Sized)) -> Result<()> {
        self.patch_with(updated, PartialTomlFormat::default())
    }
    /// `patch(updated, format)`; options left out are those of the document. They are kept for later patches.
    pub fn patch_with(&mut self, updated: &(impl ToTomlTable + ?Sized), format: impl Into<FormatArg>) -> Result<()> {
        let format = format.into();
        let explicit = Explicit::of(&format);
        let format = format.resolve(|| self.format.clone());
        let mut updated = updated.to_toml_table()?;
        if updated.values().any(has_plain_date) {
            let original =
                items_to_js(&self.cst, &utf16(&self.text), ParseOptions { temporal: false, ..self.options })?;
            let mut restored = updated.into_owned();
            restore_dates(&mut restored, &original);
            updated = Cow::Owned(restored);
        }
        let _links = ParentLinks::start();
        attach_sources(&self.cst, &Rc::new(utf16(&self.text)));
        let text = patch_cst(self.cst.clone(), &updated, &format, explicit)?;
        self.cst = parse_all(&utf16(&text))?;
        self.format = format;
        self.text = text;
        Ok(())
    }

    /// Takes over an edited version of the text, parsing only from the first block that changed.
    pub fn update(&mut self, toml: &str) -> Result<()> {
        let content = strip_leading_bom(toml);
        if content == self.text {
            self.format.leading_bom = has_leading_bom(toml);
            return Ok(());
        }
        let new_line = self.format.new_line.as_str();
        let old_lines: Vec<&str> = self.text.split(new_line).collect();
        let new_lines: Vec<&str> = content.split(detect_newline(content).as_str()).collect();
        let line = old_lines.iter().zip(&new_lines).take_while(|(old, new)| old == new).count();
        let mut column = 0;
        if let (Some(old), Some(new)) = (old_lines.get(line), new_lines.get(line)) {
            let same = old.encode_utf16().zip(new.encode_utf16()).take_while(|(old, new)| old == new).count();
            column = same as i64;
        }

        let (kept, end) = truncate_cst(&self.cst, pos(line as i64 + 1, column));
        let start = end.map_or(zero(), |end| pos(end.line, end.column + 1));
        let rest = new_lines.get(start.line as usize - 1..).unwrap_or(&[]).join(new_line);
        // The first line continues after the last block kept.
        let first_len = new_lines.get(start.line as usize - 1).map_or(0, |first| first.encode_utf16().count());
        let rest = utf16(&rest);
        let rest = rest.get(first_len.min(start.column as usize)..).unwrap_or(&[]);

        // A failure leaves the document as it was.
        let mut cst = kept;
        for block in Blocks::rebased(rest, start) {
            cst.push(block?);
        }
        self.format = TomlFormat::auto_detect_with(toml, Some(&cst));
        self.cst = cst;
        self.text = content.to_owned();
        Ok(())
    }

    /// Takes over another text whole.
    pub fn overwrite(&mut self, toml: &str) -> Result<()> {
        let content = strip_leading_bom(toml);
        if content == self.text {
            self.format.leading_bom = has_leading_bom(toml);
            return Ok(());
        }
        self.cst = parse_all(&utf16(content))?;
        self.text = content.to_owned();
        self.format = TomlFormat::auto_detect_with(toml, Some(&self.cst));
        Ok(())
    }
}

fn has_plain_date(value: &TomlValue) -> bool {
    match value {
        TomlValue::Date(date) => date.kind() == DateKind::Date,
        TomlValue::Array(items) => items.iter().any(has_plain_date),
        TomlValue::Table(table) => table.values().any(has_plain_date),
        _ => false,
    }
}

/// `to_js_object` hands out plain dates, which would be written as full offset date-times: one that still has its
/// instant gets its original representation back.
fn restore_dates(updated: &mut TomlTable, original: &TomlTable) {
    fn restore(updated: &mut TomlValue, original: Option<&TomlValue>) {
        match (updated, original) {
            (TomlValue::Date(date), Some(TomlValue::Date(old))) => {
                if date.kind() == DateKind::Date && old.get_time() == date.get_time() {
                    *date = old.clone();
                }
            }
            (TomlValue::Array(items), Some(TomlValue::Array(old))) => {
                items.iter_mut().enumerate().for_each(|(i, item)| restore(item, old.get(i)));
            }
            (TomlValue::Table(table), Some(TomlValue::Table(old))) => restore_dates(table, old),
            _ => {}
        }
    }
    updated.iter_mut().for_each(|(key, value)| restore(value, original.get(key)));
}
