//! Port of apps/daemon/src/parquet.ts
//!
//! Parquet schema + row-window reader for the file browser preview. Random-access reads: footer + only the touched row groups, never the
//! whole file, so there is no file-size cap. Data-level failures (corrupt file, exotic codec) degrade to `supported: false`; only bad
//! requests fail ([`ParquetRequestError`] → HTTP 400 in the route).
use async_trait::async_trait;
use orq_api_5::api_pkg::FsParquetResponse;
use parquet_js::AsyncBuffer;
use rt::{ErrorClass, Result};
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
    rows: Rc<Vec<parquet_js::Object>>,
}

thread_local! {
    static SORT_SLOT: RefCell<Option<SortSlot>> = const { RefCell::new(None) };
    static ROW_GROUP_SLOT: RefCell<Option<RowGroupSlot>> = const { RefCell::new(None) };
}

/// A window of the rows of the file at `abs_path`, or of `source` when given. Fails only with a [`ParquetRequestError`].
pub async fn read_parquet_window(abs_path: &str, opts: ParquetWindowOptions, source: Option<&dyn ParquetSource>) -> Result<FsParquetResponse> {
    todo!()
}
