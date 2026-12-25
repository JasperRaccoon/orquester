//! The file footer (`metadata.js`, `geoparquet.js`, `constants.js`). Enumerated fields hold the names the TypeScript
//! types have (`Some("INT32")`); `None` is `undefined`, an unknown number included.
use crate::buffer::AsyncBuffer;
use crate::convert;
use crate::reader::{Reader, decode, null_read, outside, undefined_read};
use crate::schema::{SchemaTree, schema_tree};
use crate::thrift::{Fields, FieldsExt, Thrift, deserialize};
use crate::value::Value;
use bytes::{Bytes, BytesMut};
use rt_core::{Error, Result};
use std::collections::HashMap;

const PARQUET_TYPES: &[&str] = &["BOOLEAN", "INT32", "INT64", "INT96", "FLOAT", "DOUBLE", "BYTE_ARRAY", "FIXED_LEN_BYTE_ARRAY"];
pub(crate) const ENCODINGS: &[&str] = &[
    "PLAIN",
    "GROUP_VAR_INT",
    "PLAIN_DICTIONARY",
    "RLE",
    "BIT_PACKED",
    "DELTA_BINARY_PACKED",
    "DELTA_LENGTH_BYTE_ARRAY",
    "DELTA_BYTE_ARRAY",
    "RLE_DICTIONARY",
    "BYTE_STREAM_SPLIT",
];
const REPETITION_TYPES: &[&str] = &["REQUIRED", "OPTIONAL", "REPEATED"];
const CONVERTED_TYPES: &[&str] = &[
    "UTF8",
    "MAP",
    "MAP_KEY_VALUE",
    "LIST",
    "ENUM",
    "DECIMAL",
    "DATE",
    "TIME_MILLIS",
    "TIME_MICROS",
    "TIMESTAMP_MILLIS",
    "TIMESTAMP_MICROS",
    "UINT_8",
    "UINT_16",
    "UINT_32",
    "UINT_64",
    "INT_8",
    "INT_16",
    "INT_32",
    "INT_64",
    "JSON",
    "BSON",
    "INTERVAL",
];
const CODECS: &[&str] = &["UNCOMPRESSED", "SNAPPY", "GZIP", "LZO", "BROTLI", "LZ4", "ZSTD", "LZ4_RAW"];
pub(crate) const PAGE_TYPES: &[&str] = &["DATA_PAGE", "INDEX_PAGE", "DICTIONARY_PAGE", "DATA_PAGE_V2"];
const EDGE_ALGORITHMS: &[&str] = &["SPHERICAL", "VINCENTY", "THOMAS", "ANDOYER", "KARNEY"];

/// The footer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileMetaData {
    pub version: Option<i64>,
    /// Every element, depth first, the root included; `parquet_schema` makes the tree.
    pub schema: Vec<SchemaElement>,
    pub num_rows: i64,
    pub row_groups: Vec<RowGroup>,
    pub key_value_metadata: Option<Vec<KeyValue>>,
    pub created_by: Option<String>,
    pub metadata_length: u32,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchemaElement {
    /// Physical type; none on a group.
    pub r#type: Option<&'static str>,
    pub type_length: Option<i64>,
    pub repetition_type: Option<&'static str>,
    pub name: String,
    pub num_children: Option<i64>,
    pub converted_type: Option<&'static str>,
    pub scale: Option<i64>,
    pub precision: Option<i64>,
    pub field_id: Option<i64>,
    pub logical_type: Option<LogicalType>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogicalType {
    /// `"STRING"`, `"TIMESTAMP"`…; empty for one this reader does not know.
    pub r#type: &'static str,
    pub scale: Option<i64>,
    pub precision: Option<i64>,
    pub is_adjusted_to_utc: Option<bool>,
    /// `"MILLIS"`, `"MICROS"` or `"NANOS"`.
    pub unit: Option<&'static str>,
    pub bit_width: Option<i64>,
    pub is_signed: Option<bool>,
    pub specification_version: Option<i64>,
    pub crs: Option<String>,
    pub algorithm: Option<&'static str>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyValue {
    pub key: Option<String>,
    pub value: Option<String>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowGroup {
    pub columns: Vec<ColumnChunk>,
    pub total_byte_size: Option<i64>,
    pub num_rows: i64,
    pub sorting_columns: Option<Vec<SortingColumn>>,
    pub file_offset: Option<i64>,
    pub total_compressed_size: Option<i64>,
    pub ordinal: Option<i64>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SortingColumn {
    pub column_idx: Option<i64>,
    pub descending: Option<bool>,
    pub nulls_first: Option<bool>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnChunk {
    pub file_path: Option<String>,
    pub file_offset: Option<i64>,
    pub meta_data: Option<ColumnMetaData>,
    pub offset_index_offset: Option<i64>,
    pub offset_index_length: Option<i64>,
    pub column_index_offset: Option<i64>,
    pub column_index_length: Option<i64>,
    pub crypto_metadata: Option<Thrift>,
    pub encrypted_column_metadata: Option<Bytes>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnMetaData {
    pub r#type: Option<&'static str>,
    pub encodings: Option<Vec<Option<&'static str>>>,
    pub path_in_schema: Vec<String>,
    pub codec: Option<&'static str>,
    pub num_values: Option<i64>,
    pub total_uncompressed_size: Option<i64>,
    pub total_compressed_size: Option<i64>,
    pub key_value_metadata: Option<Vec<KeyValue>>,
    pub data_page_offset: Option<i64>,
    pub index_page_offset: Option<i64>,
    pub dictionary_page_offset: Option<i64>,
    pub statistics: Option<Statistics>,
    pub encoding_stats: Option<Vec<EncodingStat>>,
    pub bloom_filter_offset: Option<i64>,
    pub bloom_filter_length: Option<i64>,
    pub size_statistics: Option<SizeStatistics>,
    pub geospatial_statistics: Option<GeospatialStatistics>,
}
/// Bounds are `Undefined` when absent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Statistics {
    pub max: Value,
    pub min: Value,
    pub null_count: Option<i64>,
    pub distinct_count: Option<i64>,
    pub max_value: Value,
    pub min_value: Value,
    pub is_max_value_exact: Option<bool>,
    pub is_min_value_exact: Option<bool>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EncodingStat {
    pub page_type: Option<&'static str>,
    pub encoding: Option<&'static str>,
    pub count: Option<i64>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SizeStatistics {
    pub unencoded_byte_array_data_bytes: Option<i64>,
    pub repetition_level_histogram: Option<Vec<i64>>,
    pub definition_level_histogram: Option<Vec<i64>>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GeospatialStatistics {
    pub bbox: Option<BoundingBox>,
    pub geospatial_types: Option<Vec<i64>>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoundingBox {
    pub xmin: Option<f64>,
    pub xmax: Option<f64>,
    pub ymin: Option<f64>,
    pub ymax: Option<f64>,
    pub zmin: Option<f64>,
    pub zmax: Option<f64>,
    pub mmin: Option<f64>,
    pub mmax: Option<f64>,
}

/// `parquetMetadataAsync`'s options.
#[derive(Clone, Copy, Debug)]
pub struct MetadataOptions {
    /// Bytes read from the end of the file before the footer's length is known.
    pub initial_fetch_size: u64,
    /// Give GeoParquet's columns their logical type.
    pub geoparquet: bool,
}
impl Default for MetadataOptions {
    fn default() -> Self {
        Self { initial_fetch_size: DEFAULT_INITIAL_FETCH_SIZE, geoparquet: true }
    }
}
pub(crate) const DEFAULT_INITIAL_FETCH_SIZE: u64 = 1 << 19;

const MAGIC: u32 = 0x31524150;

fn footer_u32(footer: &[u8], from_end: usize) -> Result<u32> {
    footer.len().checked_sub(from_end).and_then(|at| footer.get(at..at + 4)?.try_into().ok()).map(u32::from_le_bytes).ok_or_else(outside)
}
fn invalid_footer() -> Error {
    Error::new("parquet file invalid (footer != PAR1)")
}
fn too_long(length: u32, available: u64) -> Error {
    Error::new(format!("parquet metadata length {length} exceeds available buffer {available}"))
}

/// `parquetMetadataAsync(file, options)`: reads the end of the file, and the rest of the footer if that was short.
pub async fn parquet_metadata_async(file: &dyn AsyncBuffer, options: MetadataOptions) -> Result<FileMetaData> {
    let size = file.byte_length();
    let footer_offset = size.saturating_sub(options.initial_fetch_size);
    let footer = file.slice(footer_offset, size).await?;
    if footer_u32(&footer, 4)? != MAGIC {
        return Err(invalid_footer());
    }
    let length = footer_u32(&footer, 8)?;
    let available = size.checked_sub(8).ok_or_else(outside)?;
    if u64::from(length) > available {
        return Err(too_long(length, available));
    }
    if u64::from(length) + 8 <= options.initial_fetch_size {
        return parquet_metadata(footer, options);
    }
    let metadata_offset = available - u64::from(length);
    let head = file.slice(metadata_offset, footer_offset).await?;
    let mut combined = BytesMut::with_capacity(length as usize + 8);
    // A file read may end a byte late (`async_buffer_from_file`).
    combined.extend_from_slice(head.get(..(footer_offset - metadata_offset) as usize).unwrap_or(&head));
    combined.resize((footer_offset - metadata_offset) as usize, 0);
    combined.extend_from_slice(&footer);
    parquet_metadata(combined.freeze(), options)
}

/// `parquetMetadata(buffer, options)`: the footer of a file whose end (or whole) is `buffer`.
pub fn parquet_metadata(buffer: Bytes, options: MetadataOptions) -> Result<FileMetaData> {
    if buffer.len() < 8 {
        return Err(Error::new("parquet file is too short"));
    }
    if footer_u32(&buffer, 4)? != MAGIC {
        return Err(invalid_footer());
    }
    let metadata_length = footer_u32(&buffer, 8)?;
    let available = buffer.len() - 8;
    if metadata_length as usize > available {
        return Err(too_long(metadata_length, available as u64));
    }
    let mut reader = Reader::new(buffer);
    reader.offset = (available - metadata_length as usize) as i64;
    let metadata = deserialize(&mut reader)?;

    let mut schema = metadata.required_list(2, "metadata.field_2")?.iter().map(|f| schema_element(f.as_fields())).collect::<Result<Vec<_>>>()?;
    // One element per column chunk of a row group.
    let columns: Vec<SchemaElement> = schema.iter().filter(|e| e.r#type.is_some()).cloned().collect();
    let row_groups = metadata.required_list(4, "metadata.field_4")?.iter().map(|g| row_group(g.as_fields(), &columns)).collect::<Result<_>>()?;
    let key_value_metadata = key_values(&metadata, 5, "metadata.field_5")?;
    let created_by = metadata.string(6)?;
    if options.geoparquet {
        mark_geo_columns(&mut schema, key_value_metadata.as_deref())?;
    }
    Ok(FileMetaData {
        version: metadata.int(1),
        schema,
        num_rows: metadata.int(3).unwrap_or(0),
        row_groups,
        key_value_metadata,
        created_by,
        metadata_length,
    })
}

/// `parquetSchema(metadata)`: the schema as a tree; its children are the file's columns.
pub fn parquet_schema(metadata: &FileMetaData) -> Result<SchemaTree> {
    schema_tree(&metadata.schema, 0, Vec::new())
}

fn schema_element(field: &Fields) -> Result<SchemaElement> {
    Ok(SchemaElement {
        r#type: field.name(1, PARQUET_TYPES),
        type_length: field.int(2),
        repetition_type: field.name(3, REPETITION_TYPES),
        name: field.string(4)?.unwrap_or_default(),
        num_children: field.int(5),
        converted_type: field.name(6, CONVERTED_TYPES),
        scale: field.int(7),
        precision: field.int(8),
        field_id: field.int(9),
        logical_type: field.fields(10).map(logical_type).transpose()?,
    })
}

fn key_values(fields: &Fields, id: i32, what: &str) -> Result<Option<Vec<KeyValue>>> {
    let Some(list) = fields.list(id, what)? else { return Ok(None) };
    list.iter().map(|kv| Ok(KeyValue { key: kv.as_fields().string(1)?, value: kv.as_fields().string(2)? })).collect::<Result<_>>().map(Some)
}

fn row_group(group: &Fields, schema: &[SchemaElement]) -> Result<RowGroup> {
    let columns = group.required_list(1, "rowGroup.field_1")?;
    Ok(RowGroup {
        columns: columns.iter().enumerate().map(|(i, c)| column_chunk(c.as_fields(), schema.get(i))).collect::<Result<_>>()?,
        total_byte_size: group.int(2),
        num_rows: group.int(3).unwrap_or(0),
        sorting_columns: group.list(4, "rowGroup.field_4?")?.map(|list| {
            let one = |s: &Thrift| SortingColumn { column_idx: s.as_fields().int(1), descending: s.as_fields().bool(2), nulls_first: s.as_fields().bool(3) };
            list.iter().map(one).collect()
        }),
        file_offset: group.int(5),
        total_compressed_size: group.int(6),
        ordinal: group.int(7),
    })
}

fn column_chunk(column: &Fields, schema: Option<&SchemaElement>) -> Result<ColumnChunk> {
    Ok(ColumnChunk {
        file_path: column.string(1)?,
        file_offset: column.int(2),
        meta_data: column.fields(3).map(|m| column_metadata(m, schema)).transpose()?,
        offset_index_offset: column.int(4),
        offset_index_length: column.int(5),
        column_index_offset: column.int(6),
        column_index_length: column.int(7),
        crypto_metadata: column.get(&8).cloned(),
        encrypted_column_metadata: column.bytes(9).cloned(),
    })
}

fn column_metadata(meta: &Fields, schema: Option<&SchemaElement>) -> Result<ColumnMetaData> {
    let encoding = |e: &Thrift| ENCODINGS.get(usize::try_from(e.int()?).ok()?).copied();
    Ok(ColumnMetaData {
        r#type: meta.name(1, PARQUET_TYPES),
        encodings: meta.list(2, "column.field_3.field_2?")?.map(|l| l.iter().map(encoding).collect()),
        path_in_schema: meta.required_list(3, "column.field_3.field_3")?.iter().map(Thrift::text).collect::<Result<_>>()?,
        codec: meta.name(4, CODECS),
        num_values: meta.int(5),
        total_uncompressed_size: meta.int(6),
        total_compressed_size: meta.int(7),
        key_value_metadata: key_values(meta, 8, "column.field_3.field_8?")?,
        data_page_offset: meta.int(9),
        index_page_offset: meta.int(10),
        dictionary_page_offset: meta.int(11),
        statistics: meta.fields(12).map(|s| statistics(s, schema)).transpose()?,
        encoding_stats: meta.list(13, "column.field_3.field_13?")?.map(|list| {
            let one = |s: &Thrift| EncodingStat { page_type: s.as_fields().name(1, PAGE_TYPES), encoding: s.as_fields().name(2, ENCODINGS), count: s.as_fields().int(3) };
            list.iter().map(one).collect()
        }),
        bloom_filter_offset: meta.int(14),
        bloom_filter_length: meta.int(15),
        size_statistics: meta.fields(16).map(|s| SizeStatistics {
            unencoded_byte_array_data_bytes: s.int(1),
            repetition_level_histogram: s.ints(2),
            definition_level_histogram: s.ints(3),
        }),
        geospatial_statistics: meta.fields(17).map(|g| GeospatialStatistics {
            bbox: g.fields(1).map(|b| BoundingBox {
                xmin: b.number(1),
                xmax: b.number(2),
                ymin: b.number(3),
                ymax: b.number(4),
                zmin: b.number(5),
                zmax: b.number(6),
                mmin: b.number(7),
                mmax: b.number(8),
            }),
            geospatial_types: g.ints(2),
        }),
    })
}

fn logical_type(logical: &Fields) -> Result<LogicalType> {
    let of = |r#type| LogicalType { r#type, ..LogicalType::default() };
    let truthy = |id| logical.get(&id).filter(|v| !matches!(v, Thrift::Bool(false) | Thrift::Number(0.0) | Thrift::BigInt(0))).map(Thrift::as_fields);
    for (id, name) in [(1, "STRING"), (2, "MAP"), (3, "LIST"), (4, "ENUM")] {
        if truthy(id).is_some() {
            return Ok(of(name));
        }
    }
    if let Some(f) = truthy(5) {
        return Ok(LogicalType { scale: f.int(1), precision: f.int(2), ..of("DECIMAL") });
    }
    if truthy(6).is_some() {
        return Ok(of("DATE"));
    }
    for (id, name) in [(7, "TIME"), (8, "TIMESTAMP")] {
        if let Some(f) = truthy(id) {
            return Ok(LogicalType { is_adjusted_to_utc: f.bool(1), unit: Some(time_unit(f.get(&2))?), ..of(name) });
        }
    }
    if let Some(f) = truthy(10) {
        return Ok(LogicalType { bit_width: f.int(1), is_signed: f.bool(2), ..of("INTEGER") });
    }
    for (id, name) in [(11, "NULL"), (12, "JSON"), (13, "BSON"), (14, "UUID"), (15, "FLOAT16")] {
        if truthy(id).is_some() {
            return Ok(of(name));
        }
    }
    if let Some(f) = truthy(16) {
        return Ok(LogicalType { specification_version: f.int(1), ..of("VARIANT") });
    }
    if let Some(f) = truthy(17) {
        return Ok(LogicalType { crs: f.string(1)?, ..of("GEOMETRY") });
    }
    if let Some(f) = truthy(18) {
        return Ok(LogicalType { crs: f.string(1)?, algorithm: f.name(2, EDGE_ALGORITHMS), ..of("GEOGRAPHY") });
    }
    Ok(of(""))
}

fn time_unit(unit: Option<&Thrift>) -> Result<&'static str> {
    let unit = unit.ok_or_else(|| undefined_read("field_1"))?.as_fields();
    let names = [(1, "MILLIS"), (2, "MICROS"), (3, "NANOS")];
    names.into_iter().find(|(id, _)| unit.contains_key(id)).map(|(_, name)| name).ok_or_else(|| Error::new("parquet time unit required"))
}

fn statistics(stats: &Fields, schema: Option<&SchemaElement>) -> Result<Statistics> {
    let schema = schema.ok_or_else(|| Error::type_error("Cannot destructure property 'type' of 'schema' as it is undefined."))?;
    let bound = |id| stats.bytes(id).map_or(Ok(Value::Undefined), |b| convert_metadata(b, schema));
    Ok(Statistics {
        max: bound(1)?,
        min: bound(2)?,
        null_count: stats.int(3),
        distinct_count: stats.int(4),
        max_value: bound(5)?,
        min_value: bound(6)?,
        is_max_value_exact: stats.bool(7),
        is_min_value_exact: stats.bool(8),
    })
}

/// A bound of a column's statistics as its type says.
fn convert_metadata(value: &Bytes, schema: &SchemaElement) -> Result<Value> {
    let logical = schema.logical_type.as_ref();
    let logical_type = logical.map(|l| l.r#type);
    let mut view = Reader::new(value.clone());
    Ok(match (schema.r#type, value.len()) {
        (Some("BOOLEAN"), _) => Value::Bool(value.first() == Some(&1)),
        (Some("BYTE_ARRAY"), _) => Value::String(decode(value)),
        (Some("FLOAT"), 4) => Value::Number(f32::from_le_bytes(view.read()?).into()),
        (Some("DOUBLE"), 8) => Value::Number(f64::from_le_bytes(view.read()?)),
        (Some("INT32"), _) if schema.converted_type == Some("DATE") => convert::date_from_days(i32::from_le_bytes(view.read()?).into()),
        (Some("INT64"), _) if matches!(schema.converted_type, Some("TIMESTAMP_MILLIS" | "TIMESTAMP_MICROS")) || logical_type == Some("TIMESTAMP") => {
            let unit = match schema.converted_type {
                Some("TIMESTAMP_MILLIS") => Some("MILLIS"),
                Some("TIMESTAMP_MICROS") => Some("MICROS"),
                _ => logical.and_then(|l| l.unit),
            };
            convert::timestamp(i64::from_le_bytes(view.read()?).into(), unit)
        }
        (Some("INT32"), 4) => Value::Number(i32::from_le_bytes(view.read()?).into()),
        (Some("INT64"), 8) => Value::BigInt(i64::from_le_bytes(view.read()?).into()),
        _ if schema.converted_type == Some("DECIMAL") => Value::Number(convert::parse_decimal(value) * convert::pow10(-schema.scale.unwrap_or(0))),
        _ if logical_type == Some("FLOAT16") => Value::Number(convert::parse_float16(value)),
        _ if logical_type == Some("UUID") => Value::string(convert::uuid(value)),
        _ => Value::Bytes(value[..].into()),
    })
}

/// `markGeoColumns`: GeoParquet names its columns in the file's `geo` key.
fn mark_geo_columns(schema: &mut [SchemaElement], key_values: Option<&[KeyValue]>) -> Result<()> {
    let geo = key_values.and_then(|kv| kv.iter().find(|kv| kv.key.as_deref() == Some("geo"))).and_then(|kv| kv.value.as_deref()).filter(|v| !v.is_empty());
    let parsed = geo.map(rt_js::json::parse).transpose()?.unwrap_or_default();
    let mut columns = HashMap::new();
    for (name, column) in parsed.get("columns").and_then(serde_json::Value::as_object).into_iter().flatten() {
        if column.is_null() {
            return Err(null_read("encoding"));
        }
        if column["encoding"] != "WKB" {
            continue;
        }
        let id = Some(&column["crs"]["id"]).filter(|id| !id.is_null()).unwrap_or(&column["crs"]["ids"][0]);
        let text = |v: &serde_json::Value| Value::from(v.clone()).to_js_string();
        let crs = if rt_js::json::truthy(id) {
            let code = id.get("code").ok_or_else(|| undefined_read("toString"))?;
            if code.is_null() {
                return Err(null_read("toString"));
            }
            Some(format!("{}:{}", id.get("authority").map_or("undefined".into(), text), text(code)))
        } else {
            None
        };
        let r#type = if column["edges"] == "spherical" { "GEOGRAPHY" } else { "GEOMETRY" };
        columns.insert(name.as_str(), LogicalType { r#type, crs, ..LogicalType::default() });
    }
    // Only the root's own columns: a group is skipped with its children.
    let mut i = 1;
    while let Some(element) = schema.get_mut(i) {
        let children = element.num_children.unwrap_or(0);
        if children != 0 {
            i += usize::try_from(children).unwrap_or(0);
        } else if element.r#type == Some("BYTE_ARRAY") && element.logical_type.is_none() {
            element.logical_type = columns.get(element.name.as_str()).cloned();
        }
        i += 1;
    }
    Ok(())
}
