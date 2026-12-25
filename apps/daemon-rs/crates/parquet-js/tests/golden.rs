//! What hyparquet reads, replayed: see `oracle/parquet.mjs`.
use base64::Engine;
use bytes::Bytes;
use parquet_js::*;
use rt_core::Error;
use sha2::Digest;
use std::fmt::Write;

type Json = serde_json::Value;

fn golden(name: &str) -> Json {
    serde_json::from_slice(&std::fs::read(path(name)).unwrap()).unwrap()
}
fn path(name: &str) -> String {
    format!("{}/tests/golden/{name}", env!("CARGO_MANIFEST_DIR"))
}
fn parquet(name: &str) -> Bytes {
    std::fs::read(path(&format!("files/{name}.parquet"))).unwrap().into()
}
fn base64(v: &Json) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(v.as_str().unwrap()).unwrap()
}
fn hash(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))[..10].to_string()
}
fn failure(e: &Error) -> String {
    format!("{}: {}", e.name(), e.message())
}

fn list<T>(items: impl IntoIterator<Item = T>, f: impl Fn(T) -> String) -> String {
    format!("[{}]", items.into_iter().map(f).collect::<Vec<_>>().join(","))
}
fn quoted(s: &str) -> String {
    Value::string(s).json_stringify(&|_| None).unwrap().unwrap()
}
fn dump(v: &Value) -> String {
    match v {
        Value::Undefined => "u".into(),
        Value::Null => "n".into(),
        Value::Number(n) if *n == 0.0 && n.is_sign_negative() => "-0".into(),
        Value::Bool(_) | Value::Number(_) => v.to_js_string(),
        Value::BigInt(n) => format!("{n}n"),
        Value::Date(ms) => format!("D{}", Value::Number(*ms).to_js_string()),
        Value::String(s) => quoted(s),
        Value::Bytes(b) => format!("x{}", hex::encode(b)),
        Value::Array(a) => list(a.iter(), dump),
        Value::Object(o) => dump_object(o),
    }
}
fn dump_object(o: &Object) -> String {
    format!("{{{}}}", o.iter().map(|(k, v)| format!("{}:{}", quoted(k), dump(v))).collect::<Vec<_>>().join(","))
}
fn dump_rows(rows: &[Object]) -> String {
    list(rows, dump_object)
}

/// A field of the footer as the oracle prints it; nothing when it is absent.
trait Meta {
    fn meta(&self) -> Option<String>;
}
impl Meta for i64 {
    fn meta(&self) -> Option<String> {
        Some(self.to_string())
    }
}
impl Meta for u32 {
    fn meta(&self) -> Option<String> {
        Some(self.to_string())
    }
}
impl Meta for f64 {
    fn meta(&self) -> Option<String> {
        Some(dump(&Value::Number(*self)))
    }
}
impl Meta for bool {
    fn meta(&self) -> Option<String> {
        Some(self.to_string())
    }
}
impl Meta for String {
    fn meta(&self) -> Option<String> {
        Some(quoted(self))
    }
}
impl Meta for &'static str {
    fn meta(&self) -> Option<String> {
        Some(quoted(self))
    }
}
impl Meta for Bytes {
    fn meta(&self) -> Option<String> {
        Some(format!("x{}", hex::encode(self)))
    }
}
impl Meta for Value {
    fn meta(&self) -> Option<String> {
        (*self != Value::Undefined).then(|| dump(self))
    }
}
impl Meta for Thrift {
    fn meta(&self) -> Option<String> {
        match self {
            Thrift::Bool(b) => b.meta(),
            Thrift::Number(n) => n.meta(),
            Thrift::BigInt(n) => Some(n.to_string()),
            Thrift::Bytes(b) => b.meta(),
            Thrift::List(l) => l.meta(),
            Thrift::Struct(s) => Some(format!("{{{}}}", s.iter().map(|(k, v)| format!("\"field_{k}\":{}", v.meta().unwrap())).collect::<Vec<_>>().join(","))),
        }
    }
}
impl<T: Meta> Meta for Option<T> {
    fn meta(&self) -> Option<String> {
        self.as_ref()?.meta()
    }
}
impl<T: Meta> Meta for Vec<T> {
    fn meta(&self) -> Option<String> {
        Some(list(self, |item| item.meta().unwrap_or("u".into())))
    }
}
macro_rules! meta {
    ($type:ty: $($field:ident $(as $name:literal)?),*) => {
        impl Meta for $type {
            fn meta(&self) -> Option<String> {
                let mut out = String::from("{");
                $(if let Some(value) = self.$field.meta() {
                    let name = [$($name,)? stringify!($field)][0].trim_start_matches("r#");
                    write!(out, "{}\"{name}\":{value}", if out.len() > 1 { "," } else { "" }).unwrap();
                })*
                Some(out + "}")
            }
        }
    };
}
meta!(FileMetaData: version, schema, num_rows, row_groups, key_value_metadata, created_by, metadata_length);
meta!(SchemaElement: r#type, type_length, repetition_type, name, num_children, converted_type, scale, precision, field_id, logical_type);
meta!(LogicalType: r#type, scale, precision, is_adjusted_to_utc as "isAdjustedToUTC", unit, bit_width as "bitWidth", is_signed as "isSigned", specification_version, crs, algorithm);
meta!(KeyValue: key, value);
meta!(RowGroup: columns, total_byte_size, num_rows, sorting_columns, file_offset, total_compressed_size, ordinal);
meta!(SortingColumn: column_idx, descending, nulls_first);
meta!(ColumnChunk: file_path, file_offset, meta_data, offset_index_offset, offset_index_length, column_index_offset, column_index_length, crypto_metadata, encrypted_column_metadata);
meta!(
    ColumnMetaData: r#type, encodings, path_in_schema, codec, num_values, total_uncompressed_size, total_compressed_size, key_value_metadata, data_page_offset, index_page_offset,
    dictionary_page_offset, statistics, encoding_stats, bloom_filter_offset, bloom_filter_length, size_statistics, geospatial_statistics
);
meta!(Statistics: max, min, null_count, distinct_count, max_value, min_value, is_max_value_exact, is_min_value_exact);
meta!(EncodingStat: page_type, encoding, count);
meta!(SizeStatistics: unencoded_byte_array_data_bytes, repetition_level_histogram, definition_level_histogram);
meta!(GeospatialStatistics: bbox, geospatial_types);
meta!(BoundingBox: xmin, xmax, ymin, ymax, zmin, zmax, mmin, mmax);

/// The original's text, or the hash of it when it was long.
fn told(ours: Result<String, Error>, theirs: &Json) -> (bool, String) {
    let ours = ours.unwrap_or_else(|e| failure(&e));
    let theirs = theirs.as_str().unwrap();
    let same = ours == theirs || theirs.strip_prefix('=') == Some(&hash(ours.as_bytes())) || theirs.strip_suffix('?').is_some_and(|start| ours.starts_with(start));
    (same, ours)
}
fn cut(s: &str) -> String {
    s.chars().take(600).collect()
}
#[derive(Default)]
struct Report {
    cases: usize,
    /// How many may differ, and whether two failures are as good as equal.
    allowed: usize,
    failures_match: bool,
    wrong: Vec<String>,
}
impl Report {
    fn check(&mut self, what: impl std::fmt::Display, ours: Result<String, Error>, theirs: &Json) {
        let (same, ours) = told(ours, theirs);
        self.cases += 1;
        let failed = |text: &str| text == "HANG" || text.split_once(": ").is_some_and(|(name, _)| name.ends_with("Error") && !name.contains(' '));
        if !(same || self.failures_match && failed(&ours) && failed(theirs.as_str().unwrap())) {
            self.wrong.push(format!("{what}\n   ours: {}\n theirs: {}", cut(&ours), cut(theirs.as_str().unwrap())));
        }
    }
    fn end(self) {
        for wrong in &self.wrong {
            println!("{wrong}");
        }
        assert!(self.wrong.len() <= self.allowed, "{} of {} differ", self.wrong.len(), self.cases);
    }
}

fn dump_tree(t: &SchemaTree) -> String {
    format!("{{{},{},{},{}}}", quoted(&t.element.name), t.count, list(&t.path, |p| quoted(p)), list(&t.children, dump_tree))
}
async fn read(file: &dyn AsyncBuffer, options: &Json) -> Result<String, Error> {
    let geoparquet = options["meta"]["geoparquet"].as_bool().unwrap_or(true);
    let metadata = parquet_metadata_async(file, MetadataOptions { geoparquet, ..Default::default() }).await?;
    let columns: Option<Vec<&str>> = options["columns"].as_array().map(|c| c.iter().filter_map(Json::as_str).collect());
    let options = ReadOptions {
        metadata: Some(&metadata),
        columns: columns.as_deref(),
        row_start: options["rowStart"].as_u64(),
        row_end: options["rowEnd"].as_u64(),
        compressors: (options["compressors"] != false).then_some(compressors),
        utf8: options["utf8"].as_bool(),
    };
    Ok(dump_rows(&parquet_read_objects(file, options).await?))
}

async fn show(file: &dyn AsyncBuffer, dates: bool) -> Result<String, Error> {
    let metadata = parquet_metadata_async(file, Default::default()).await?;
    let rows = parquet_read_objects(file, ReadOptions { metadata: Some(&metadata), compressors: Some(compressors), ..Default::default() }).await?;
    let seen = |v: &Value| match v {
        Value::BigInt(n) => Some(Value::string(n.to_string())),
        Value::Bytes(b) => Some(Value::string(format!("0x…({}B)", b.len()))),
        _ => None,
    };
    let mut lines = Vec::new();
    for row in &rows {
        let json = row.iter().map(|(_, v)| Ok(v.json_stringify(&seen)?.map_or("null".into(), |s| quoted(&s)))).collect::<Result<Vec<_>, Error>>()?;
        let text = |v: &Value| match v {
            Value::Date(ms) if !dates => Value::Number(*ms).to_js_string(),
            _ => v.to_js_string(),
        };
        let text: Vec<_> = row.iter().map(|(_, v)| text(v)).collect();
        lines.push(format!("[{}]{}", json.join(","), text.join(",")));
    }
    Ok(lines.join("\n"))
}

#[tokio::test(flavor = "local")]
async fn reads_every_type_encoding_and_codec() {
    let mut report = Report::default();
    let all = golden("cases.json");
    for case in all["cases"].as_array().unwrap() {
        let name = case["file"].as_str().unwrap();
        let bytes = parquet(name);
        let metadata = parquet_metadata_async(&bytes, MetadataOptions::default()).await;
        let schema = metadata.as_ref().map_err(Clone::clone).and_then(|m| Ok(dump_tree(&parquet_schema(m)?)));
        report.check(format!("{name} metadata"), metadata.map(|m| m.meta().unwrap()), &case["metadata"]);
        report.check(format!("{name} schema"), schema, &case["schema"]);
        report.check(format!("{name} cells"), show(&bytes, false).await, &case["cells"]);
        if rt_js::intl::local_time_zone() == "UTC" {
            report.check(format!("{name} cells in UTC"), show(&bytes, true).await, &case["cellsInUtc"]);
        }
        for one in case["reads"].as_array().unwrap() {
            report.check(format!("{name} {}", one["options"]), read(&bytes, &one["options"]).await, &one["rows"]);
        }
        let file = async_buffer_from_file(&path(&format!("files/{name}.parquet"))).await.unwrap();
        report.check(format!("{name} from a file"), read(&file, &Json::Null).await, &case["fromFile"]);
        report.check(format!("{name} cached"), read(&cached_async_buffer(file, Some(0)), &Json::Null).await, &case["cached"]);
    }
    for case in all["broken"].as_array().unwrap() {
        let bytes: Bytes = base64(&case["bytes"]).into();
        report.check(&case["what"], read(&bytes, &Json::Null).await, &case["async"]);
        report.check(&case["what"], parquet_metadata(bytes, MetadataOptions::default()).map(|m| m.meta().unwrap()), &case["sync"]);
    }
    let bytes = parquet("groups");
    for case in all["fetches"].as_array().unwrap() {
        let options = MetadataOptions { initial_fetch_size: case["initialFetchSize"].as_u64().unwrap(), ..Default::default() };
        report.check(&case["initialFetchSize"], parquet_metadata_async(&bytes, options).await.map(|m| m.meta().unwrap()), &case["metadata"]);
    }
    report.end();
}

#[tokio::test(flavor = "local")]
async fn a_changed_byte_changes_what_the_original_would() {
    // Where the byte turns a header's field into another type (a count into `true`), JavaScript computes on with it
    // and this port takes the field as absent; which of the two then complains first differs too.
    let mut report = Report { allowed: 32, failures_match: true, ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    let temp = dir.path().join("one.parquet");
    for case in golden("mutations.json").as_array().unwrap() {
        let name = case["file"].as_str().unwrap();
        let bytes = parquet(name);
        for (at, theirs) in case["at"].as_array().unwrap().iter().zip(case["results"].as_array().unwrap()) {
            let (at, xor) = (at[0].as_u64().unwrap() as usize, at[1].as_u64().unwrap() as u8);
            let mut changed = bytes.to_vec();
            changed[at] ^= xor;
            std::fs::write(&temp, changed).unwrap();
            let ours = read(&async_buffer_from_file(temp.to_str().unwrap()).await.unwrap(), &Json::Null).await;
            report.check(format!("{name} {at} {xor}"), ours, theirs);
        }
    }
    report.end();
}

#[test]
fn codecs_read_what_the_original_reads() {
    // Two streams name a match length code that does not exist: the original writes garbage, this port says so.
    let mut report = Report { allowed: 2, ..Default::default() };
    for (i, case) in golden("streams.json").as_array().unwrap().iter().enumerate() {
        let codec = case["codec"].as_str().unwrap();
        let decompress = compressors(codec).unwrap();
        let input = base64(&case["input"]);
        for run in case["runs"].as_array().unwrap() {
            let n = |i: usize| run[i].as_u64().unwrap() as usize;
            let mut bytes = input[..n(3)].to_vec();
            if n(2) != 0 {
                bytes[n(1)] ^= n(2) as u8;
            }
            let ours = decompress(&bytes, n(0) as i64).map(|page| format!("{}={}", page.len(), hash(&page)));
            report.check(format!("{codec} #{i} {run}"), ours, &run[4]);
        }
    }
    report.end();
}

/// A file that counts what is read of it.
struct Counted {
    bytes: Bytes,
    slices: std::rc::Rc<std::cell::RefCell<Vec<(u64, u64)>>>,
    fail: bool,
}
#[async_trait::async_trait(?Send)]
impl AsyncBuffer for Counted {
    fn byte_length(&self) -> u64 {
        self.bytes.len() as u64
    }
    async fn slice(&self, start: u64, end: u64) -> Result<Bytes, Error> {
        self.slices.borrow_mut().push((start, end));
        if self.fail { Err(Error::new("the box is gone")) } else { AsyncBuffer::slice(&self.bytes, start, end).await }
    }
}

#[tokio::test(flavor = "local")]
async fn a_cached_file_is_read_once() {
    let bytes = parquet("groups");
    let size = bytes.len() as u64;
    let source = |fail| {
        let slices = std::rc::Rc::<std::cell::RefCell<Vec<_>>>::default();
        (Counted { bytes: bytes.clone(), slices: slices.clone(), fail }, slices)
    };
    // Small files are fetched whole, before anyone asks.
    let (file, slices) = source(false);
    let cached = cached_async_buffer(file, None);
    rt_core::promise::tick().await;
    assert_eq!(*slices.borrow(), [(0, size)]);
    read(&cached, &Json::Null).await.unwrap();
    assert_eq!(slices.borrow().len(), 1);

    // Others by the ranges asked for, each once: here the footer and one column of one row group.
    let (file, slices) = source(false);
    let cached = cached_async_buffer(file, Some(0));
    let metadata = parquet_metadata_async(&cached, MetadataOptions { initial_fetch_size: 4000, ..Default::default() }).await.unwrap();
    let options = ReadOptions { metadata: Some(&metadata), columns: Some(&["id"]), row_start: Some(25), row_end: Some(30), ..Default::default() };
    let (first, second) = futures::join!(parquet_read_objects(&cached, options), parquet_read_objects(&cached, options));
    assert_eq!(first.unwrap(), second.unwrap());
    let chunk = metadata.row_groups[1].columns[0].meta_data.as_ref().unwrap();
    let start = chunk.dictionary_page_offset.or(chunk.data_page_offset).unwrap() as u64;
    assert_eq!(slices.borrow().last(), Some(&(start, start + chunk.total_compressed_size.unwrap() as u64)));
    assert_eq!(slices.borrow().len(), if metadata.metadata_length + 8 > 4000 { 3 } else { 2 });

    // A failure is remembered as well.
    let (file, slices) = source(true);
    let cached = cached_async_buffer(file, None);
    for _ in 0..2 {
        assert_eq!(parquet_metadata_async(&cached, Default::default()).await.unwrap_err().message(), "the box is gone");
    }
    assert_eq!(slices.borrow().len(), 1);
}

#[tokio::test(flavor = "local")]
async fn a_missing_file_says_so_like_node() {
    let e = async_buffer_from_file("/nonexistent/x.parquet").await.unwrap_err();
    assert_eq!((e.code(), e.message()), (Some("ENOENT"), "ENOENT: no such file or directory, stat '/nonexistent/x.parquet'"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.parquet");
    std::fs::write(&path, b"PAR1").unwrap();
    let file = async_buffer_from_file(path.to_str().unwrap()).await.unwrap();
    std::fs::remove_file(&path).unwrap();
    let e = file.slice(0, 4).await.unwrap_err();
    assert_eq!(e.message(), format!("ENOENT: no such file or directory, open '{}'", path.display()));
}

/// As in JavaScript, not a crash; the `_deep` fixtures say the same of geometries and variants.
#[tokio::test(flavor = "local")]
async fn endless_nesting_is_an_error() {
    let mut footer = b"PAR1".to_vec();
    footer.extend([0x1c; 100_000]);
    let length = footer.len() as u32 - 4;
    footer.extend(length.to_le_bytes());
    footer.extend(b"PAR1");
    let e = parquet_metadata(footer.into(), Default::default()).unwrap_err();
    assert_eq!(failure(&e), "RangeError: Maximum call stack size exceeded");
}
