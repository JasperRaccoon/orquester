//! `hyparquet` 1.26 with `hyparquet-compressors` (MIT, Kenny Daniel): parquet files, read in ranges.
//!
//! ```ignore
//! let file = async_buffer_from_file(path).await?;                         // or cached_async_buffer(source, None)
//! let metadata = parquet_metadata_async(&file, Default::default()).await?;
//! let names: Vec<_> = parquet_schema(&metadata)?.children.iter().map(|c| c.element.name.clone()).collect();
//! let options = ReadOptions { metadata: Some(&metadata), row_end: Some(200), compressors: Some(compressors), ..Default::default() };
//! for row in parquet_read_objects(&file, options).await? { let cell: &Value = row.get(&names[0]); … }
//! ```
//!
//! Left out, as the daemon has no use for them: `parquetQuery`, filters and bloom filters, page indexes
//! (`useOffsetIndex`), `onChunk`/`onPage`, custom `parsers`, URLs.
mod assemble;
mod buffer;
mod compressors;
mod convert;
mod decoded;
mod encoding;
mod metadata;
mod page;
mod read;
mod reader;
mod schema;
mod thrift;
mod value;
mod variant;

pub use buffer::{AsyncBuffer, CachedAsyncBuffer, FileBuffer, async_buffer_from_file, cached_async_buffer};
pub use compressors::{Compressors, Decompressor, compressors};
pub use metadata::*;
pub use read::{ReadOptions, parquet_read_objects};
pub use schema::SchemaTree;
pub use thrift::{Fields, Thrift};
pub use value::{Object, Value};
