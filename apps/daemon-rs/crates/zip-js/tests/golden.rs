//! Replays `tests/oracle/zip.mjs`: yauzl's own entries, bytes and errors, over the same zips.
use base64::Engine;
use bytes::Bytes;
use futures::StreamExt;
use rt_core::Error;
use serde_json::{Value, json};
use sha2::Digest;
use std::cell::Cell;
use std::rc::Rc;
use zip_js::*;

const GOLDEN: &str = include_str!("golden/zip.json");

fn fail(e: &Error) -> Value {
    json!({ "name": e.name(), "message": e.message(), "code": e.code() })
}

struct Chunks(Bytes, Rc<Cell<u32>>);
#[async_trait::async_trait(?Send)]
impl RandomAccessReader for Chunks {
    fn read_stream_for_range(&self, start: u64, end: u64) -> ReadStream {
        let len = self.0.len() as u64;
        let data = self.0.slice(start.min(len) as usize..end.min(len) as usize);
        let chunks: Vec<_> = data.chunks(1000).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        futures::stream::iter(chunks).boxed_local()
    }
    fn close(&self) {
        self.1.set(self.1.get() + 1);
    }
}

async fn collect(stream: Result<ReadStream, Error>) -> Value {
    let read = async {
        let mut stream = stream?;
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok::<_, Error>(out)
    };
    match read.await {
        Ok(data) => json!({ "length": data.len(), "sha256": hex::encode(sha2::Sha256::digest(&data)) }),
        Err(e) => json!({ "error": fail(&e) }),
    }
}

async fn run(data: &[u8], mode: &str, options: Options, streams: &[ReadStreamOptions]) -> Value {
    let zip = match mode {
        "buffer" => from_buffer(data.to_vec(), options).await,
        "file" => {
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), data).unwrap();
            open(file.path().to_str().unwrap(), options).await
        }
        _ => from_random_access_reader(Chunks(Bytes::copy_from_slice(data), Rc::default()), data.len() as u64, options).await,
    };
    let zip = match zip {
        Ok(zip) => zip,
        Err(e) => return json!({ "openError": fail(&e) }),
    };
    let text = |s: &str| if options.decode_strings { json!(s) } else { Value::Null };
    let mut out = json!({ "entries": [], "entryCount": zip.entry_count(), "comment": text(zip.comment()), "fileSize": zip.file_size() });
    let mut entries = zip.each_entry().unwrap();
    loop {
        let e = match entries.next().await {
            Ok(None) => break,
            Ok(Some(e)) => e,
            Err(e) => {
                out["error"] = fail(&e);
                break;
            }
        };
        let mut read = Vec::new();
        for options in streams {
            read.push(collect(zip.open_read_stream(&e, *options).await).await);
        }
        let local = match zip.read_local_file_header(&e).await {
            Ok(h) => json!([
                h.file_data_start, h.version_needed_to_extract, h.general_purpose_bit_flag, h.compression_method, h.last_mod_file_time,
                h.last_mod_file_date, h.crc32, h.compressed_size, h.uncompressed_size, h.file_name_length, h.extra_field_length,
                hex::encode(&h.file_name), hex::encode(&h.extra_field)
            ]),
            Err(e) => json!({ "error": fail(&e) }),
        };
        out["entries"].as_array_mut().unwrap().push(json!({
            "fields": [e.version_made_by, e.version_needed_to_extract, e.general_purpose_bit_flag, e.compression_method, e.last_mod_file_time,
                e.last_mod_file_date, e.crc32, e.file_name_length, e.extra_field_length, e.file_comment_length, e.internal_file_attributes,
                e.external_file_attributes],
            "sizes": [e.compressed_size, e.uncompressed_size, e.relative_offset_of_local_header],
            "name": text(&e.file_name), "comment": text(&e.file_comment),
            "raw": [hex::encode(&e.file_name_raw), hex::encode(&e.extra_field_raw), hex::encode(&e.file_comment_raw)],
            "extra": e.extra_fields.iter().map(|f| json!([f.id, hex::encode(&f.data)])).collect::<Vec<_>>(),
            "flags": [e.is_encrypted(), e.is_compressed(), e.can_decode_file_data()],
            "date": e.get_last_mod_date(), "dos": e.get_last_mod_dos_date(Timezone::Local), "utc": e.get_last_mod_dos_date(Timezone::Utc),
            "streams": read, "local": local,
        }));
    }
    out["entriesRead"] = json!(zip.entries_read());
    zip.close();
    zip.close();
    out["isOpen"] = json!(zip.is_open());
    out
}

/// Numbers compare as doubles; where yauzl hung, any error will do.
fn same(ours: &Value, theirs: &Value) -> bool {
    match (ours, theirs) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Object(_), Value::Object(b)) if b.get("message") == Some(&json!("HANG")) => true,
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| same(a, b))),
        _ => ours == theirs,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn replays_yauzl() {
    // SAFETY: the only test in this process that touches the environment or reads the zone.
    unsafe { std::env::set_var("TZ", "America/New_York") };
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let mut zips = std::collections::HashMap::new();
    for (name, data) in golden["zips"].as_object().unwrap() {
        let data = base64::engine::general_purpose::STANDARD.decode(data.as_str().unwrap()).unwrap();
        zips.insert(name.as_str(), rt_zlib::inflate_sync(&data, Default::default()).unwrap());
    }
    let streams: Vec<ReadStreamOptions> = (golden["streams"].as_array().unwrap().iter())
        .map(|s| ReadStreamOptions {
            decode_file_data: s["decodeFileData"].as_bool(),
            decrypt: s["decrypt"].as_bool(),
            decompress: s["decompress"].as_bool(),
            start: s["start"].as_u64(),
            end: s["end"].as_u64(),
        })
        .collect();
    let cases = golden["cases"].as_array().unwrap();
    let mut wrong = 0;
    for case in cases {
        let mode = case["mode"].as_str().unwrap();
        let mut data = zips[case["zip"].as_str().unwrap()].clone();
        if let Some(flip) = case["flip"].as_array() {
            data[flip[0].as_u64().unwrap() as usize] ^= flip[1].as_u64().unwrap() as u8;
        }
        let given = &case["options"];
        let options = Options {
            auto_close: false,
            decode_strings: given["decodeStrings"].as_bool().unwrap_or(true),
            validate_entry_sizes: given["validateEntrySizes"].as_bool().unwrap_or(true),
            strict_file_names: given["strictFileNames"].as_bool().unwrap_or(false),
        };
        let stream = case["stream"].as_u64().map_or(ReadStreamOptions::default(), |i| streams[i as usize]);
        let ours = run(&data, mode, options, &[stream]).await;
        let theirs = &golden["results"][case["result"].as_u64().unwrap() as usize];
        if !same(&ours, theirs) {
            wrong += 1;
            if wrong < 6 {
                eprintln!("{case}\n  ours   {ours}\n  theirs {theirs}");
            }
        }
    }
    assert_eq!(wrong, 0, "of {}", cases.len());
}

#[tokio::test(flavor = "current_thread")]
async fn reports_files_that_do_not_open() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (path, theirs) in golden["failures"].as_object().unwrap() {
        let e = open(&path.replace("$DIR", dir.path().to_str().unwrap()), Options::default()).await.err().unwrap();
        assert_eq!((json!(e.name()), json!(e.code())), (theirs["name"].clone(), theirs["code"].clone()));
        if !path.contains('\0') {
            assert_eq!(json!(e.message()), theirs["message"]);
        }
    }
}

fn mixed() -> Vec<u8> {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let data = base64::engine::general_purpose::STANDARD.decode(golden["zips"]["mixed"].as_str().unwrap()).unwrap();
    rt_zlib::inflate_sync(&data, Default::default()).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn closes_the_reader_once_the_last_stream_is_done() {
    let (data, closed) = (Bytes::from(mixed()), Rc::new(Cell::new(0)));
    let size = data.len() as u64;
    let zip = from_random_access_reader(Chunks(data, closed.clone()), size, Options::default()).await.unwrap();
    let mut entries = zip.each_entry().unwrap();
    assert_eq!(zip.each_entry().err().unwrap().message(), "eachEntry() must only be called once per ZipFile");
    entries.next().await.unwrap();
    let entry = entries.next().await.unwrap().unwrap();
    let stream = zip.open_read_stream(&entry, ReadStreamOptions::default()).await.unwrap();
    drop(entries); // `break`: auto_close
    assert!(!zip.is_open());
    assert_eq!(zip.open_read_stream(&entry, ReadStreamOptions::default()).await.err().unwrap().message(), "closed");
    assert_eq!(closed.get(), 0);
    assert_eq!(collect(Ok(stream)).await["length"], 480);
    assert_eq!(closed.get(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_closed_file_reads_no_more_entries_and_an_error_is_final() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), mixed()).unwrap();
    let zip = from_file(file.reopen().unwrap(), Options { auto_close: false, ..Options::default() }).await.unwrap();
    assert_eq!(zip.read_entry().await.unwrap().unwrap().file_name, "dir/");
    zip.close();
    for _ in 0..2 {
        assert_eq!(zip.read_entry().await.err().unwrap().message(), "EBADF: bad file descriptor, read");
    }
}
