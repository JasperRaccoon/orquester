//! Port of `to-js.ts`: the syntax tree as plain data, with TOML's rules about redefining keys.
use crate::cst::{Leaf, Node, NodeType};
use crate::date_format::TomlDate;
use crate::parse_error::err;
use crate::parse_toml::{js_number, too_deep};
use crate::value::{BigInt, TomlTable, TomlValue};
use indexmap::IndexMap;
use rt_core::{Error, Result};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// How `parse` returns integers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntegersAsBigInt {
    /// `'asNeeded'`: a number within ±(2^53−1), a bigint beyond.
    #[default]
    AsNeeded,
    /// `true`: always a bigint.
    Always,
    /// `false`: always a number, losing precision beyond the safe range.
    Never,
}

/// `ParseOptions`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseOptions {
    /// `integersAsBigInt`.
    pub integers_as_big_int: IntegersAsBigInt,
    /// Asks for Temporal values, which Node 24 does not have: any date then fails with the package's error.
    pub temporal: bool,
}

/// Deeper dotted paths fail like a JS stack overflow.
const MAX_PATH: usize = 400;

type Table = Rc<RefCell<IndexMap<String, Slot>>>;

/// What a key of the document under construction holds.
enum Slot {
    /// A primitive, a static array or an inline table: complete once assigned.
    Value(TomlValue),
    /// A JS `Date` takes properties like any object; they are lost with it.
    Date(TomlDate, Table),
    Table(Table),
    Tables(Vec<Table>),
}

/// Consumes blocks as they are parsed, so whichever error comes first in the source wins.
pub(crate) struct ToJs<'a> {
    input: &'a [u16],
    options: ParseOptions,
    result: Table,
    active: Table,
    active_path: Vec<String>,
    tables: HashSet<Vec<String>>,
    table_arrays: HashSet<Vec<String>>,
    defined: HashSet<Vec<String>>,
    implicit_tables: HashSet<Vec<String>>,
    inline_tables: HashSet<Vec<String>>,
}

pub(crate) fn to_js(
    blocks: impl IntoIterator<Item = Result<Node>>,
    input: &[u16],
    options: ParseOptions,
) -> Result<TomlTable> {
    let mut state = ToJs::new(input, options);
    for block in blocks {
        state.add(&block?)?;
    }
    Ok(state.finish())
}

/// The data of an already parsed tree.
pub(crate) fn items_to_js(items: &[Node], input: &[u16], options: ParseOptions) -> Result<TomlTable> {
    to_js(items.iter().cloned().map(Ok), input, options)
}

impl<'a> ToJs<'a> {
    pub fn new(input: &'a [u16], options: ParseOptions) -> Self {
        let result = Table::default();
        Self {
            input,
            options,
            active: result.clone(),
            result,
            active_path: Vec::new(),
            tables: HashSet::new(),
            table_arrays: HashSet::new(),
            defined: HashSet::new(),
            implicit_tables: HashSet::new(),
            inline_tables: HashSet::new(),
        }
    }

    pub fn finish(self) -> TomlTable {
        drop(self.active);
        into_table(self.result)
    }

    pub fn add(&mut self, block: &Node) -> Result<()> {
        if block.is_kv() {
            return self.key_value(block);
        }
        if !block.is_section() {
            return Ok(());
        }
        let key = block.path();
        if key.len() > MAX_PATH {
            return Err(too_deep());
        }
        if let Err(error) = self.validate_key(&self.result, &[], &key, block.ty()) {
            return err(self.input, block.k().start(), error.message());
        }
        self.defined.insert(key.to_vec());
        let (last, parents) = key.split_last().ok_or_else(|| Error::new("Empty table key"))?;
        let target = ensure(&self.result, parents);
        self.active = if block.is_table() {
            self.tables.insert(key.to_vec());
            ensure(&target, std::slice::from_ref(last))
        } else {
            self.table_arrays.insert(key.to_vec());
            let next = Table::default();
            let mut target = target.borrow_mut();
            if let Slot::Tables(entries) = target.entry(last.clone()).or_insert_with(|| Slot::Tables(Vec::new())) {
                entries.push(next.clone());
            }
            next
        };
        self.active_path = key.to_vec();
        for item in block.items_ref().iter() {
            if item.is_kv() {
                self.key_value(item)?;
            }
        }
        Ok(())
    }

    fn key_value(&mut self, node: &Node) -> Result<()> {
        let key = node.path();
        if let Err(error) = self.validate_key(&self.active, &self.active_path, &key, NodeType::KeyValue) {
            return err(self.input, node.k().start(), error.message());
        }
        let full: Vec<String> = self.active_path.iter().chain(key.iter()).cloned().collect();
        if full.len() > MAX_PATH {
            return Err(too_deep());
        }
        // Tables a dotted key creates on its way.
        for end in self.active_path.len() + 1..full.len() {
            self.implicit_tables.insert(full[..end].to_vec());
            self.defined.insert(full[..end].to_vec());
        }
        let value_node = node.v();
        let value = match value_at(&value_node, self.options, full.len()) {
            Ok(value) => value,
            Err(error) => return err(self.input, value_node.start(), error.message()),
        };
        if value_node.is_inline_table() {
            self.inline_tables.insert(full.clone());
            self.track_nested_inline_tables(&value_node, &full);
        }
        let (last, parents) = key.split_last().ok_or_else(|| Error::new("Empty key"))?;
        let target = ensure(&self.active, parents);
        let slot = match value {
            TomlValue::Date(date) => Slot::Date(date, Table::default()),
            value => Slot::Value(value),
        };
        target.borrow_mut().insert(last.clone(), slot);
        self.defined.insert(full);
        Ok(())
    }

    /// Inline tables are immutable, nested ones included.
    fn track_nested_inline_tables(&mut self, table: &Node, base: &[String]) {
        for item in table.items_ref().iter() {
            let kv = item.it();
            let value = kv.v();
            if value.is_inline_table() {
                let full: Vec<String> = base.iter().chain(kv.path().iter()).cloned().collect();
                self.track_nested_inline_tables(&value, &full);
                self.inline_tables.insert(full);
            }
        }
    }

    fn validate_key(&self, object: &Table, prefix: &[String], key: &[String], ty: NodeType) -> Result<()> {
        let full: Vec<String> = prefix.iter().chain(key).cloned().collect();
        // The path up to and including the key's segment `i`.
        let upto = |i: usize| &full[..prefix.len() + i + 1];
        let fail = |text: &str, i: usize| Err(Error::new(format!("{text}{}", upto(i).join("."))));
        let last = key.len().saturating_sub(1);
        let is_kv = ty == NodeType::KeyValue;

        if !is_kv && self.inline_tables.contains(&full) {
            return fail("Cannot extend inline table at ", last);
        }
        for i in 0..last {
            if self.inline_tables.contains(upto(i)) {
                return fail("Cannot extend inline table at ", i);
            }
        }
        // Which element of the array would a dotted key mean?
        if is_kv {
            for i in 0..last {
                if self.table_arrays.contains(upto(i)) {
                    return fail("Cannot traverse Array of Tables at ", i);
                }
            }
        }
        if self.implicit_tables.contains(&full) {
            return fail(if is_kv { "Table already defined: " } else { "Implicit table already defined: " }, last);
        }
        if is_kv && key.len() > 1 {
            for i in 0..key.len() {
                if self.tables.contains(upto(i)) {
                    return Err(Error::new(format!(
                        "Cannot extend explicit table {} with dotted keys",
                        upto(i).join(".")
                    )));
                }
            }
        }

        let mut object = object.clone();
        for (i, part) in key.iter().enumerate() {
            let next = match object.borrow().get(part) {
                None => return Ok(()),
                Some(Slot::Value(TomlValue::Array(_))) => return fail("Cannot add to static array at ", i),
                Some(Slot::Value(TomlValue::Table(_))) => Table::default(),
                Some(Slot::Value(_)) => return fail("Value already defined for ", i),
                Some(Slot::Date(_, table) | Slot::Table(table)) => table.clone(),
                Some(Slot::Tables(entries)) => entries.last().cloned().unwrap_or_default(),
            };
            object = next;
        }
        if ty == NodeType::Table && self.defined.contains(&full) {
            return fail("Table already defined: ", last);
        }
        if is_kv && key.len() == 1 && self.defined.contains(&full) {
            return fail("Table already defined: ", last);
        }
        if ty == NodeType::TableArray && !self.table_arrays.contains(&full) {
            return fail("Cannot add Array of Tables to table at ", last);
        }
        Ok(())
    }
}

/// The table at `keys`, created where missing; the last entry of an array of tables.
fn ensure(object: &Table, keys: &[String]) -> Table {
    let mut active = object.clone();
    for key in keys {
        let next = match active.borrow_mut().entry(key.clone()).or_insert_with(|| Slot::Table(Table::default())) {
            Slot::Table(table) | Slot::Date(_, table) => table.clone(),
            Slot::Tables(entries) => entries.last().cloned().unwrap_or_default(),
            // `validate_key` rejects paths through a finished value.
            Slot::Value(_) => Table::default(),
        };
        active = next;
    }
    active
}

fn into_table(table: Table) -> TomlTable {
    let entries = std::mem::take(&mut *table.borrow_mut());
    entries
        .into_iter()
        .map(|(key, slot)| {
            let value = match slot {
                Slot::Value(value) => value,
                Slot::Date(date, _) => TomlValue::Date(date),
                Slot::Table(table) => TomlValue::Table(into_table(table)),
                Slot::Tables(entries) => {
                    TomlValue::Array(entries.into_iter().map(|t| TomlValue::Table(into_table(t))).collect())
                }
            };
            (key, value)
        })
        .collect()
}

fn integer_from_raw(raw: &str, mode: IntegersAsBigInt) -> TomlValue {
    let compact = raw.replace('_', "");
    // A generated integer can be in scientific notation (`5e+22`), which `BigInt()` does not read.
    let Some(big) = BigInt::parse(&compact) else {
        return TomlValue::Number(js_number(&compact));
    };
    match mode {
        IntegersAsBigInt::Always => TomlValue::BigInt(big),
        IntegersAsBigInt::AsNeeded if !big.is_safe() => TomlValue::BigInt(big),
        _ => TomlValue::Number(big.to_f64()),
    }
}

/// The data a value node stands for; `depth` keys lead to it from the document's root.
fn value_at(node: &Node, options: ParseOptions, depth: usize) -> Result<TomlValue> {
    match node.ty() {
        NodeType::InlineTable => inline_table_to_value(node, options, depth).map(TomlValue::Table),
        NodeType::InlineArray => {
            let items = node.items_ref();
            Ok(TomlValue::Array(items.iter().map(|i| value_at(&i.it(), options, depth)).collect::<Result<_>>()?))
        }
        NodeType::Integer => Ok(integer_from_raw(&node.raw(), options.integers_as_big_int)),
        ty => match node.leaf() {
            Leaf::Date(_) if options.temporal => Err(Error::new(
                "Temporal API is not available in this runtime. \
                 Set temporal: false or use a runtime with Temporal support.",
            )),
            Leaf::Date(date) => Ok(TomlValue::Date(date)),
            Leaf::Str(text) => Ok(TomlValue::String(text.to_string())),
            Leaf::Num(number) => Ok(TomlValue::Number(number)),
            Leaf::Big(big) => Ok(TomlValue::BigInt(big)),
            Leaf::Bool(flag) => Ok(TomlValue::Bool(flag)),
            Leaf::None => Err(Error::new(format!("Unrecognized value type \"{}\"", ty.as_str()))),
        },
    }
}

fn inline_table_to_value(node: &Node, options: ParseOptions, depth: usize) -> Result<TomlTable> {
    let result = Table::default();
    let mut defined: HashSet<Vec<String>> = HashSet::new();
    // Each prefix with one of the full keys that uses it.
    let mut prefixes: HashMap<Vec<String>, String> = HashMap::new();
    for item in node.items_ref().iter() {
        let kv = item.it();
        let key = kv.path();
        let depth = depth + key.len();
        if depth > MAX_PATH {
            return Err(too_deep());
        }
        let value = value_at(&kv.v(), options, depth)?;
        let full = key.join(".");
        if defined.contains(&**key) {
            return Err(Error::new(format!("Duplicate key \"{full}\" in inline table")));
        }
        for i in 1..key.len() {
            if defined.contains(&key[..i]) {
                return Err(Error::new(format!("Key \"{full}\" conflicts with key: \"{}\"", key[..i].join("."))));
            }
        }
        if let Some(existing) = prefixes.get(&**key) {
            return Err(Error::new(format!("Key \"{full}\" conflicts with key: \"{existing}\"")));
        }
        defined.insert(key.to_vec());
        for i in 1..key.len() {
            prefixes.entry(key[..i].to_vec()).or_insert_with(|| full.clone());
        }
        let (last, parents) = key.split_last().ok_or_else(|| Error::new("Empty key"))?;
        ensure(&result, parents).borrow_mut().insert(last.clone(), Slot::Value(value));
    }
    Ok(into_table(result))
}
