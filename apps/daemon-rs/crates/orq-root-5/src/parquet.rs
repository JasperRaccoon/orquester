//! Port of apps/daemon/src/parquet.ts
//!
//! Parquet schema + row-window reader for the file browser preview. Random-access reads: footer + only the touched row groups, never the
//! whole file, so there is no file-size cap. Data-level failures (corrupt file, exotic codec) degrade to `supported: false`; only bad
//! requests fail ([`ParquetRequestError`] → HTTP 400 in the route).
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{FsParquetResponse, ParquetColumn};
use parquet_js::{
    AsyncBuffer, FileMetaData, MetadataOptions, Object, ReadOptions, SchemaTree, Value, async_buffer_from_file, compressors, parquet_metadata_async,
    parquet_read_objects, parquet_schema,
};
use rt::{Error, ErrorClass, Result, date::Date, fs, intl, json, num, str16};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

const DEFAULT_LIMIT: i64 = 200;
const MAX_LIMIT: i64 = 1000;
/// Sorting materializes one full column + an index permutation: cap the rows.
const MAX_SORT_ROWS: i64 = 2_000_000;
const CELL_MAX_CHARS: i64 = 500;
const BYTES_PREVIEW: usize = 32;

/// Bad request (unknown sort column, too many rows to sort) → HTTP 400.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParquetRequestError {
    pub message: String,
}
impl ParquetRequestError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for ParquetRequestError {
    /// The TS class sets no name of its own.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn class_name(&self) -> Cow<'static, str> {
        "ParquetRequestError".into()
    }
}

/// The window [`read_parquet_window`] reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParquetWindowOptions {
    /// 0 when `None` or not finite; floored and clamped to the file's rows.
    pub offset: Option<f64>,
    /// 200 when `None` or not finite; floored and clamped to 1..=1000.
    pub limit: Option<f64>,
    pub order_by: Option<String>,
    pub desc: bool,
}

/// boxes: a parquet file that is not on this host's disk (a box project's file, read in ranges over the box link).
#[async_trait(?Send)]
pub trait ParquetSource {
    /// Key of the sort and row-group caches; must never equal a host path.
    fn key(&self) -> String;
    async fn open(&self) -> Result<Rc<dyn AsyncBuffer>>;
    async fn mtime_ms(&self) -> Result<f64>;
}

/// Single-slot cache of a sorted row order, so scrolling under a sort only pays the column scan once. Keyed by path, mtime, column and
/// direction.
struct SortSlot {
    path: String,
    mtime_ms: f64,
    column: String,
    desc: bool,
    order: Rc<Vec<u32>>,
}

/// Single-slot cache of one decompressed row group: a sort permutation scatters indices, but they still land in a handful of row groups,
/// so paging under a warm sort reuses it. Keyed by path, mtime and row group.
struct RowGroupSlot {
    path: String,
    mtime_ms: f64,
    group_index: usize,
    rows: Rc<Vec<Object>>,
}

thread_local! {
    static SORT_SLOT: RefCell<Option<SortSlot>> = const { RefCell::new(None) };
    static ROW_GROUP_SLOT: RefCell<Option<RowGroupSlot>> = const { RefCell::new(None) };
}

/// A window of the rows of the file at `abs_path`, or of `source` when given. Fails only with a [`ParquetRequestError`].
pub async fn read_parquet_window(abs_path: &str, opts: ParquetWindowOptions, source: Option<&dyn ParquetSource>) -> Result<FsParquetResponse> {
    let opened = async {
        let file: Rc<dyn AsyncBuffer> = match source {
            Some(source) => source.open().await?,
            None => Rc::new(async_buffer_from_file(abs_path).await?),
        };
        let metadata = parquet_metadata_async(&*file, MetadataOptions::default()).await?;
        let columns = columns_of(&metadata)?;
        Ok::<_, Error>((file, metadata, columns))
    };
    let (file, metadata, columns) = match opened.await {
        Ok(opened) => opened,
        Err(error) => return Ok(unsupported(&error)),
    };
    let row_count = metadata.num_rows;
    let limit = clamp_int(opts.limit, DEFAULT_LIMIT, 1, MAX_LIMIT);
    let offset = clamp_int(opts.offset, 0, 0, row_count);
    let end = offset.saturating_add(limit).min(row_count);
    let read = async {
        let raw = if let Some(order_by) = &opts.order_by {
            if !columns.iter().any(|column| column.name == *order_by) {
                return Err(ParquetRequestError::new(format!("Unknown column: {order_by}")).into());
            }
            if row_count > MAX_SORT_ROWS {
                let (rows, most) = (intl::to_locale_string(row_count as f64), intl::to_locale_string(MAX_SORT_ROWS as f64));
                return Err(ParquetRequestError::new(format!("Too many rows to sort ({rows} > {most}).")).into());
            }
            let mtime_ms = match source {
                Some(source) => source.mtime_ms().await?,
                None => fs::stat(abs_path).await?.mtime_ms(),
            };
            let view = View { path: source.map_or_else(|| abs_path.to_owned(), ParquetSource::key), mtime_ms, file: &*file, metadata: &metadata };
            let order = view.sorted_order(order_by, opts.desc).await?;
            let window = order.get(offset as usize..end as usize).unwrap_or_default();
            view.read_rows_by_index(window, columns.first().map_or("", |column| &column.name)).await?
        } else {
            read_rows(&*file, &metadata, offset, end).await?
        };
        let rows = raw.iter().map(|row| columns.iter().map(|column| serialize_cell(row.get(&column.name))).collect()).collect();
        Ok::<Vec<Vec<json::Value>>, Error>(rows)
    };
    match read.await {
        Ok(rows) => Ok(FsParquetResponse { supported: true, row_count, columns, rows, offset, reason: None }),
        Err(error) if error.is::<ParquetRequestError>() => Err(error),
        Err(error) => Ok(unsupported(&error)),
    }
}

fn unsupported(error: &Error) -> FsParquetResponse {
    FsParquetResponse { supported: false, reason: Some(error.message().split('\n').next().unwrap_or_default().into()), ..Default::default() }
}

/// `max` wins over `min`.
fn clamp_int(v: Option<f64>, dflt: i64, min: i64, max: i64) -> i64 {
    v.filter(|v| v.is_finite()).map_or(dflt, |v| v.floor() as i64).max(min).min(max)
}

/// Top-level schema columns with human-readable type labels.
fn columns_of(metadata: &FileMetaData) -> Result<Vec<ParquetColumn>> {
    let root = parquet_schema(metadata)?;
    Ok(root.children.iter().map(|child| ParquetColumn { name: child.element.name.clone(), r#type: type_label(child).into() }).collect())
}

fn type_label(node: &SchemaTree) -> &'static str {
    let element = &node.element;
    let converted = element.converted_type;
    if !node.children.is_empty() {
        return match converted {
            Some("LIST") => "LIST",
            Some("MAP" | "MAP_KEY_VALUE") => "MAP",
            _ => "STRUCT",
        };
    }
    if let Some(logical @ ("TIMESTAMP" | "DATE" | "STRING" | "DECIMAL")) = element.logical_type.as_ref().map(|logical| logical.r#type) {
        return logical;
    }
    match converted {
        Some("UTF8") => "STRING",
        Some("DATE") => "DATE",
        Some(kind) if kind.starts_with("TIMESTAMP") => "TIMESTAMP",
        Some("DECIMAL") => "DECIMAL",
        _ => element.r#type.unwrap_or("UNKNOWN"),
    }
}

/// Rows `start..end`, every column.
async fn read_rows(file: &dyn AsyncBuffer, metadata: &FileMetaData, start: i64, end: i64) -> Result<Vec<Object>> {
    // A corrupt row count below zero reads nothing.
    let (start, end) = (start.max(0) as u64, end.max(0) as u64);
    let options = ReadOptions { metadata: Some(metadata), row_start: Some(start), row_end: Some(end), compressors: Some(compressors), ..Default::default() };
    parquet_read_objects(file, options).await
}

/// An open file, keyed for the caches.
struct View<'a> {
    path: String,
    mtime_ms: f64,
    file: &'a dyn AsyncBuffer,
    metadata: &'a FileMetaData,
}
impl View<'_> {
    /// Cached (or freshly computed) row order for a sorted view.
    async fn sorted_order(&self, column: &str, desc: bool) -> Result<Rc<Vec<u32>>> {
        let cached = SORT_SLOT.with_borrow(|slot| {
            let slot = slot.as_ref().filter(|slot| slot.path == self.path && slot.mtime_ms == self.mtime_ms && slot.column == column && slot.desc == desc);
            slot.map(|slot| slot.order.clone())
        });
        if let Some(order) = cached {
            return Ok(order);
        }
        let options = ReadOptions { metadata: Some(self.metadata), columns: Some(&[column]), compressors: Some(compressors), ..Default::default() };
        let values = parquet_read_objects(self.file, options).await?;
        let rows = self.metadata.num_rows;
        let rows = u32::try_from(rows).map_err(|_| Error::range_error(format!("Invalid typed array length: {rows}")))?;
        let mut order: Vec<u32> = (0..rows).collect();
        let cells: Vec<&Value> = values.iter().map(|row| row.get(column)).collect();
        let cell = |row: u32| cells.get(row as usize).copied().unwrap_or(&Value::Undefined);
        rt::sort::sort_by_num(&mut order, |a, b| {
            let (a, b) = (cell(*a), cell(*b));
            match (a.is_nullish(), b.is_nullish()) {
                (true, true) => 0.0,
                (true, false) => 1.0, // nulls always last
                (false, true) => -1.0,
                (false, false) if desc => -compare_values(a, b),
                (false, false) => compare_values(a, b),
            }
        });
        let order = Rc::new(order);
        SORT_SLOT.set(Some(SortSlot { path: self.path.clone(), mtime_ms: self.mtime_ms, column: column.into(), desc, order: order.clone() }));
        Ok(order)
    }

    /// Fetch scattered row indices by decompressing whole row groups.
    ///
    /// A sort permutation scatters indices across a row group, so one read per contiguous run would decompress the *entire* row group about
    /// `limit` times. Instead the window's indices are bucketed by row group and each touched group is decompressed at most once, only the
    /// rows needed are taken out of it, and the group is dropped before the next: peak memory is O(one row group + limit rows). The last
    /// group decompressed is retained across calls (the single-slot cache), so scrolling a contiguous sorted window is near-free.
    async fn read_rows_by_index(&self, indices: &[u32], first_column: &str) -> Result<Vec<Object>> {
        let missing = |key: &str| Error::type_error(format!("Cannot read properties of undefined (reading '{key}')"));
        // Cumulative row offsets so a row index maps to its row group.
        let mut bounds = Vec::new();
        let mut acc: i64 = 0;
        for group in &self.metadata.row_groups {
            let start = acc;
            // A corrupt footer can hold any count.
            acc = acc.saturating_add(group.num_rows);
            bounds.push((start, acc));
        }
        // Bucket the requested indices by their row group so each group is decompressed exactly once however the sort scattered them.
        let mut by_group: IndexMap<usize, Vec<i64>> = IndexMap::new();
        for row in indices.iter().map(|row| i64::from(*row)) {
            let group = bounds.iter().position(|(_, end)| row < *end).unwrap_or_else(|| bounds.len().saturating_sub(1));
            by_group.entry(group).or_default().push(row);
        }
        // At most one full group in flight at a time, plus the cross-call cached group seeded here.
        let seed = ROW_GROUP_SLOT.with_borrow(|slot| {
            let slot = slot.as_ref().filter(|slot| slot.path == self.path && slot.mtime_ms == self.mtime_ms);
            slot.map(|slot| (slot.group_index, slot.rows.clone()))
        });
        let mut result: IndexMap<i64, Option<Object>> = IndexMap::new();
        let mut last = None;
        for (group_index, rows) in by_group {
            let &(start, end) = bounds.get(group_index).ok_or_else(|| missing("start"))?;
            let group_rows = match &seed {
                Some((seeded, rows)) if *seeded == group_index => rows.clone(),
                _ => Rc::new(read_rows(self.file, self.metadata, start, end).await?),
            };
            for row in rows {
                result.insert(row, usize::try_from(row.saturating_sub(start)).ok().and_then(|at| group_rows.get(at)).cloned());
            }
            last = Some((group_index, group_rows));
        }
        if let Some((group_index, rows)) = last {
            ROW_GROUP_SLOT.set(Some(RowGroupSlot { path: self.path.clone(), mtime_ms: self.mtime_ms, group_index, rows }));
        }
        // A footer that promises more rows than its groups hold.
        indices.iter().map(|row| result.get(&i64::from(*row)).cloned().flatten().ok_or_else(|| missing(first_column))).collect()
    }
}

/// Negative: `a` first. NaN counts as 0.
fn compare_values(a: &Value, b: &Value) -> f64 {
    let by = |less: bool, more: bool| if less { -1.0 } else { f64::from(more) };
    match (a, b) {
        (Value::Number(_) | Value::BigInt(_), Value::Number(_) | Value::BigInt(_)) => {
            // A bigint may lose precision past 2^53: acceptable for view ordering.
            let (a, b) = (a.as_f64().unwrap_or(f64::NAN), b.as_f64().unwrap_or(f64::NAN));
            match (a.is_nan(), b.is_nan()) {
                (true, true) => 0.0,
                (true, false) => 1.0,
                (false, true) => -1.0,
                (false, false) => by(a < b, a > b),
            }
        }
        (Value::Date(a), Value::Date(b)) => a - b,
        (Value::Bool(a), Value::Bool(b)) => by(!a & b, a & !b),
        (Value::String(a), Value::String(b)) => str16::compare(a, b) as i8 as f64,
        _ => str16::compare(&a.to_js_string(), &b.to_js_string()) as i8 as f64,
    }
}

/// JSON-safe, size-capped cell value for the wire.
fn serialize_cell(value: &Value) -> json::Value {
    match value {
        Value::Undefined | Value::Null => json::Value::Null,
        // NaN/±Infinity are legal DOUBLE values but not legal JSON: send as strings.
        Value::Number(n) if n.is_finite() => json::number(*n),
        Value::Number(n) => num::to_string(*n).into(),
        Value::Bool(b) => (*b).into(),
        Value::String(s) => cap_string(s),
        Value::BigInt(n) => match i64::try_from(*n) {
            Ok(n) if (num::MIN_SAFE_INTEGER..=num::MAX_SAFE_INTEGER).contains(&n) => n.into(),
            _ => n.to_string().into(),
        },
        Value::Date(ms) => Date::new(*ms).to_iso_string().unwrap_or_else(|_| "Invalid Date".into()).into(),
        Value::Bytes(bytes) => {
            let hex = rt::buffer::to_hex(&bytes[..bytes.len().min(BYTES_PREVIEW)]);
            format!("0x{hex}{}", if bytes.len() > BYTES_PREVIEW { "…" } else { "" }).into()
        }
        Value::Array(_) | Value::Object(_) => {
            let text = value.json_stringify(&|part| match part {
                Value::BigInt(n) => Some(Value::string(n.to_string())),
                Value::Bytes(bytes) => Some(Value::string(format!("0x…({}B)", bytes.len()))),
                _ => None,
            });
            cap_string(&text.ok().flatten().unwrap_or_else(|| value.to_js_string()))
        }
    }
}

fn cap_string(s: &str) -> json::Value {
    if str16::len(s) as i64 > CELL_MAX_CHARS { format!("{}…", str16::slice(s, 0, CELL_MAX_CHARS)).into() } else { s.into() }
}

#[cfg(test)]
#[path = "parquet_test.rs"]
mod parquet_test;
