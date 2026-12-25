//! Reading rows (`read.js`, `plan.js`, `rowgroup.js`).
use crate::assemble::{Subcolumns, assemble_nested};
use crate::buffer::AsyncBuffer;
use crate::compressors::Compressors;
use crate::convert::Column;
use crate::decoded::Decoded;
use crate::metadata::{FileMetaData, MetadataOptions, parquet_metadata_async, parquet_schema};
use crate::page::{ColumnData, ColumnDecoder, read_column};
use crate::reader::{array_buffer_slice, bad_array, mixed_bigint};
use crate::schema::{SchemaTree, schema_path};
use crate::value::{Object, Value, key_set};
use bytes::Bytes;
use rt_core::{Error, Result};

/// `parquetReadObjects`'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReadOptions<'a> {
    /// The file's footer; read first when it is not given.
    pub metadata: Option<&'a FileMetaData>,
    /// Top-level columns to read; all by default.
    pub columns: Option<&'a [&'a str]>,
    pub row_start: Option<u64>,
    /// Exclusive; the end of the file by default.
    pub row_end: Option<u64>,
    /// `Some(compressors)` reads every codec; without it only uncompressed and snappy pages are read.
    pub compressors: Option<Compressors>,
    /// `Some(false)` leaves a BYTE_ARRAY of no declared kind as bytes instead of text.
    pub utf8: Option<bool>,
}

/// Column chunks closer than this are read together.
const RUN_LIMIT: i64 = 1 << 21;

/// A byte range of the file.
type Range = (i64, i64);
struct Chunk {
    path: Vec<String>,
    kind: Option<&'static str>,
    codec: Option<&'static str>,
    range: Range,
}
struct Group {
    chunks: Vec<Chunk>,
    select_start: i64,
    select_end: i64,
}

/// `parquetPlan`: the row groups that hold the rows, and the ranges to read for them.
fn parquet_plan(metadata: &FileMetaData, options: &ReadOptions) -> Result<(Vec<Group>, Vec<Range>)> {
    let row_start = options.row_start.unwrap_or(0).min(i64::MAX as u64) as i64;
    let row_end = options.row_end.map_or(i64::MAX, |end| end.min(i64::MAX as u64) as i64);
    let (mut groups, mut fetches) = (Vec::new(), Vec::new());
    let mut group_start = 0i64;
    for row_group in &metadata.row_groups {
        let rows = row_group.num_rows;
        let group_end = group_start.saturating_add(rows);
        if rows > 0 && group_end > row_start && group_start < row_end {
            let mut chunks = Vec::new();
            for column in &row_group.columns {
                if column.file_path.as_ref().is_some_and(|p| !p.is_empty()) {
                    return Err(Error::new("parquet file_path not supported"));
                }
                let meta = column.meta_data.as_ref().ok_or_else(|| Error::new("parquet column metadata is undefined"))?;
                let wanted = |columns: &[&str]| meta.path_in_schema.first().is_some_and(|name| columns.contains(&name.as_str()));
                if options.columns.is_none_or(wanted) {
                    let offset = meta.dictionary_page_offset.filter(|o| *o != 0).or(meta.data_page_offset);
                    let (start, size) = match (offset, meta.total_compressed_size) {
                        (Some(start), Some(size)) => (start, size),
                        (None, None) => return Err(out_of_range("start", "an integer", "NaN")),
                        _ => return Err(mixed_bigint()),
                    };
                    chunks.push(Chunk { path: meta.path_in_schema.clone(), kind: meta.r#type, codec: meta.codec, range: (start, start.saturating_add(size)) });
                }
            }
            let mut run: Option<Range> = None;
            for Chunk { range, .. } in &chunks {
                match &mut run {
                    _ if options.columns.is_some() => fetches.push(*range),
                    Some(run) if range.1 - run.0 <= RUN_LIMIT => run.1 = range.1,
                    _ => fetches.extend(run.replace(*range)),
                }
            }
            fetches.extend(run);
            groups.push(Group { chunks, select_start: row_start.saturating_sub(group_start).max(0), select_end: rows.min(row_end.saturating_sub(group_start)) });
        }
        group_start = group_end;
    }
    Ok((groups, fetches))
}

fn out_of_range(name: &str, range: &str, received: impl std::fmt::Display) -> Error {
    Error::range_error(format!("The value of \"{name}\" is out of range. It must be {range}. Received {received}")).with_code("ERR_OUT_OF_RANGE")
}
/// What the file is asked for, in the numbers it takes.
fn checked((start, end): Range) -> Result<(u64, u64)> {
    let of = |name: &str, n: i64| u64::try_from(n).map_err(|_| out_of_range(name, ">= 0 && <= 9007199254740991", n));
    Ok((of("start", start)?, of("end", end)?))
}

/// `parquetReadObjects({ file, … })`: rows `row_start..row_end` as objects, one key per top-level column. Reads
/// only the row groups and columns asked for; all their ranges at once.
pub async fn parquet_read_objects(file: &dyn AsyncBuffer, options: ReadOptions<'_>) -> Result<Vec<Object>> {
    let loaded;
    let metadata = match options.metadata {
        Some(metadata) => metadata,
        None => {
            loaded = parquet_metadata_async(file, MetadataOptions::default()).await?;
            &loaded
        }
    };
    let (groups, fetches) = parquet_plan(metadata, &options)?;
    let ranges = fetches.iter().map(|r| checked(*r)).collect::<Result<Vec<_>>>()?;
    let tree = parquet_schema(metadata)?;
    let mut paths = Vec::new();
    for group in &groups {
        paths.push(group.chunks.iter().map(|c| schema_path(&tree, &c.path)).collect::<Result<Vec<_>>>()?);
    }
    let fetched = futures::future::join_all(ranges.into_iter().map(|(start, end)| file.slice(start, end))).await;

    let mut rows = Vec::new();
    for (group, paths) in groups.iter().zip(&paths) {
        let mut names = Vec::new();
        let mut columns: Vec<ColumnData> = Vec::new();
        for child in &tree.children {
            let name = child.element.name.as_str();
            let mut chunks = group.chunks.iter().zip(paths).filter(|(chunk, _)| chunk.path.first().is_some_and(|p| p == name));
            let Some(first) = chunks.next() else { continue };
            let read = async |(chunk, path): (&Chunk, &Vec<&SchemaTree>)| {
                // Decoding is long: let the event loop turn between columns.
                rt_core::promise::tick().await;
                let buffer = prefetched(file, &fetches, &fetched, chunk.range).await?;
                let element = &path.last().ok_or_else(|| Error::new("parquet schema element not found: "))?.element;
                let column = Column { element, schema_path: path, utf8: options.utf8 != Some(false) };
                let decoder = ColumnDecoder { column, kind: chunk.kind, codec: chunk.codec, compressors: options.compressors };
                read_column(buffer, group.select_start, group.select_end, &decoder)
            };
            let first_data = read(first).await?;
            names.push(name);
            if child.children.is_empty() {
                columns.push(first_data);
                continue;
            }
            let mut leaves = vec![(first.0.path.join("."), flatten(first_data))];
            for chunk in chunks {
                leaves.push((chunk.0.path.join("."), flatten(read(chunk).await?)));
            }
            let shortest = leaves.iter().map(|(_, values)| values.len()).min().unwrap_or(0);
            let mut subcolumns = Subcolumns::new();
            for (path, mut values) in leaves {
                values.truncate(shortest);
                subcolumns.insert(path, values);
            }
            assemble_nested(&mut subcolumns, child, 0)?;
            let assembled = subcolumns.remove(name).ok_or_else(|| Error::new("parquet column data not assembled"))?;
            columns.push(ColumnData { chunks: vec![Decoded::Values(assembled)], skipped: 0 });
        }
        let keys = key_set(&names);
        let mut cursors: Vec<_> = names.iter().zip(&columns).filter_map(|(name, data)| Some((keys.get_index_of(*name)?, Cursor::new(data, group.select_start)))).collect();
        if group.select_end < group.select_start {
            return Err(bad_array());
        }
        for _ in group.select_start..group.select_end {
            let mut values = vec![Value::Undefined; keys.len()];
            for (slot, cursor) in &mut cursors {
                values[*slot] = cursor.next();
            }
            rows.push(Object { keys: keys.clone(), values });
        }
    }
    Ok(rows)
}

/// `prefetchAsyncBuffer`'s `slice`: the range out of the read that covers it.
async fn prefetched(file: &dyn AsyncBuffer, fetches: &[Range], fetched: &[Result<Bytes>], range: Range) -> Result<Bytes> {
    let covering = fetches.iter().zip(fetched).find(|(fetch, _)| fetch.0 <= range.0 && range.1 <= fetch.1);
    let Some((fetch, buffer)) = covering else {
        let (start, end) = checked(range)?;
        return file.slice(start, end).await;
    };
    let buffer = buffer.clone()?;
    // The very range read may hold more than was asked for, and is used whole.
    Ok(if *fetch == range { buffer } else { array_buffer_slice(&buffer, (range.0 - fetch.0) as u64, (range.1 - fetch.0).max(0) as u64) })
}

fn flatten(data: ColumnData) -> Vec<Value> {
    data.chunks.into_iter().map(Decoded::into_values).reduce(|mut all, more| {
        all.extend(more);
        all
    }).unwrap_or_default()
}

/// Walks a column's rows from `row`; `Undefined` outside what was read.
struct Cursor<'a> {
    chunks: std::slice::Iter<'a, Decoded>,
    chunk: Option<&'a Decoded>,
    at: i64,
}
impl<'a> Cursor<'a> {
    fn new(data: &'a ColumnData, row: i64) -> Self {
        let mut chunks = data.chunks.iter();
        Cursor { chunk: chunks.next(), chunks, at: row - data.skipped }
    }
    fn next(&mut self) -> Value {
        while let Some(chunk) = self.chunk
            && self.at >= chunk.len() as i64
        {
            self.at -= chunk.len() as i64;
            self.chunk = self.chunks.next();
        }
        let value = usize::try_from(self.at).ok().and_then(|i| self.chunk.map(|c| c.get(i)));
        self.at += 1;
        value.unwrap_or_default()
    }
}
