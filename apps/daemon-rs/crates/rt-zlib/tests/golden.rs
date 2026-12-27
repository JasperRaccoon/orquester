//! Replays `tests/golden/zlib.json`, recorded from Node by `tests/oracle/zlib.mjs`.
use bytes::Bytes;
use futures::StreamExt;
use rt_core::{Error, Result};
use rt_zlib::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/zlib.json")).unwrap()
}
fn options(v: &Value) -> ZlibOptions {
    let int = |k: &str| v.get(k).and_then(Value::as_i64).map(|n| n as i32);
    ZlibOptions {
        flush: int("flush"),
        finish_flush: int("finishFlush"),
        chunk_size: int("chunkSize").map(|n| n as usize),
        window_bits: int("windowBits"),
        level: int("level"),
        mem_level: int("memLevel"),
        strategy: int("strategy"),
        dictionary: v.get("dictionary").map(|d| hex::decode(d.as_str().unwrap()).unwrap()),
        max_output_length: v.get("maxOutputLength").and_then(Value::as_u64),
        reject_garbage_after_end: v.get("rejectGarbageAfterEnd") == Some(&json!(true)),
        params: v.get("params").map(|p| p.as_object().unwrap().iter().map(|(k, v)| (k.parse().unwrap(), v.as_i64().unwrap() as i32)).collect()).unwrap_or_default(),
        pledged_src_size: v.get("pledgedSrcSize").and_then(Value::as_u64),
    }
}
fn error(e: &Error) -> Value {
    json!({ "name": e.name(), "message": e.message(), "code": e.code(), "errno": e.prop("errno") })
}
fn digest(b: &[u8]) -> Value {
    json!({ "length": b.len(), "sha256": hex::encode(Sha256::digest(b)) })
}
fn one_shot(name: &str, data: &[u8], o: ZlibOptions) -> Result<Vec<u8>> {
    match name {
        "gzip" => gzip_sync(data, o),
        "gunzip" => gunzip_sync(data, o),
        "deflate" => deflate_sync(data, o),
        "inflate" => inflate_sync(data, o),
        "inflateRaw" => inflate_raw_sync(data, o),
        "unzip" => unzip_sync(data, o),
        "brotliCompress" => brotli_compress_sync(data, o),
        "brotliDecompress" => brotli_decompress_sync(data, o),
        "zstdCompress" => zstd_compress_sync(data, o),
        "zstdDecompress" => zstd_decompress_sync(data, o),
        other => panic!("{other}"),
    }
}
fn create(name: &str, o: ZlibOptions) -> Zlib {
    match name {
        "gunzip" => create_gunzip(o),
        "inflate" => create_inflate(o),
        "inflateRaw" => create_inflate_raw(o),
        "unzip" => create_unzip(o),
        "brotliDecompress" => create_brotli_decompress(o),
        "zstdDecompress" => create_zstd_decompress(o),
        other => panic!("{other}"),
    }
    .unwrap()
}

/// Every one-shot call returns Node's bytes or throws Node's error.
#[test]
fn one_shot_calls() {
    let golden = golden();
    let mut wrong = Vec::new();
    for case in golden["sync"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let got = match one_shot(name, &hex::decode(case["input"].as_str().unwrap()).unwrap(), options(&case["options"])) {
            Ok(out) => json!({ "output": digest(&out) }),
            Err(e) => json!({ "error": error(&e) }),
        };
        let want = case.get("output").map(|o| json!({ "output": o })).unwrap_or_else(|| json!({ "error": case["error"] }));
        if got != want {
            wrong.push(format!("{name} {} {:.80}\n  got  {got}\n  want {want}", case["options"], case["input"].as_str().unwrap()));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}

/// Piped streams emit Node's chunks (sizes included), then its end or its error.
#[test]
fn streams() {
    let golden = golden();
    let mut wrong = Vec::new();
    for case in golden["streams"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let chunks: Vec<Result<Bytes>> = case["chunks"].as_array().unwrap().iter().map(|c| Ok(Bytes::from(hex::decode(c.as_str().unwrap()).unwrap()))).collect();
        let (mut out, mut lengths, mut failed) = (Vec::new(), Vec::new(), Value::Null);
        rt_core::runtime::run(async {
            let mut piped = create(name, options(&case["options"])).pipe(futures::stream::iter(chunks));
            while let Some(chunk) = piped.next().await {
                match chunk {
                    Ok(c) => {
                        lengths.push(c.len());
                        out.extend_from_slice(&c);
                    }
                    Err(e) => failed = error(&e),
                }
            }
        });
        let got = json!([lengths, digest(&out), failed]);
        let want = json!([case["lengths"], case["output"], case["error"]]);
        if got != want {
            wrong.push(format!("{name} {} {:.200}\n  got  {got}\n  want {want}", case["options"], case["chunks"].to_string()));
        }
    }
    assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn crc() {
    for case in golden()["crc"].as_array().unwrap() {
        assert_eq!(json!(crc32_from(case[0].as_str().unwrap(), case[1].as_u64().unwrap() as u32)), case[2]);
    }
}

fn noise(len: usize) -> Vec<u8> {
    let mut seed = 42u32;
    std::iter::repeat_with(|| {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fff_ffff;
        (seed >> 16) as u8 & if seed & 0x4000 == 0 { 0xff } else { 0x0f }
    })
    .take(len)
    .collect()
}

/// What each compressor writes, its decompressor reads: sync, on the pool, streamed, at every level.
#[test]
fn compression_round_trips() {
    rt_core::runtime::run(async {
        for data in [Vec::new(), b"x".to_vec(), vec![7; 300_000], noise(200_000)] {
            for level in -1..=9 {
                let o = || ZlibOptions::level(level);
                assert_eq!(gunzip_sync(gzip_sync(&data, o()).unwrap(), Default::default()).unwrap(), data);
                assert_eq!(inflate(deflate(data.clone(), o()).await.unwrap(), Default::default()).await.unwrap(), data);
                assert_eq!(inflate_raw(deflate_raw(data.clone(), o()).await.unwrap(), Default::default()).await.unwrap(), data);
            }
            for q in [0, 5, 11] {
                let c = brotli_compress(data.clone(), ZlibOptions::params(&[(constants::BROTLI_PARAM_QUALITY, q)])).await.unwrap();
                assert_eq!(brotli_decompress(c, Default::default()).await.unwrap(), data);
            }
            let c = zstd_compress(data.clone(), ZlibOptions::params(&[(constants::ZSTD_c_compressionLevel, 5)])).await.unwrap();
            assert_eq!(zstd_decompress(c, Default::default()).await.unwrap(), data);
            for (c, d) in [
                (create_gzip as fn(ZlibOptions) -> Result<Zlib>, create_gunzip as fn(ZlibOptions) -> Result<Zlib>),
                (create_brotli_compress, create_brotli_decompress),
                (create_zstd_compress, create_zstd_decompress),
            ] {
                let source = futures::stream::iter(data.chunks(70_000).map(|c| Ok(Bytes::copy_from_slice(c))).collect::<Vec<_>>());
                let piped = d(Default::default()).unwrap().pipe(c(Default::default()).unwrap().pipe(source));
                assert_eq!(piped.map(Result::unwrap).collect::<Vec<_>>().await.concat(), data);
            }
        }
    });
}

/// `createGzip({ flush: Z_SYNC_FLUSH })`: each line can be read as soon as it is written.
#[test]
fn sync_flush_sends_each_write() {
    let mut gzip = create_gzip(ZlibOptions::flush(constants::Z_SYNC_FLUSH)).unwrap();
    let mut gunzip = create_gunzip(Default::default()).unwrap();
    let mut whole = Vec::new();
    for line in ["{\"kind\":\"snapshot\"}\n", "{\"kind\":\"synchronized\"}\n", ":hb\n"] {
        let sent = gzip.write(line).unwrap().concat();
        whole.extend_from_slice(&sent);
        assert_eq!(gunzip.write(&sent).unwrap().concat(), line.as_bytes());
    }
    assert!(gunzip_sync(&whole, Default::default()).is_err(), "no trailer yet");
    whole.extend(gzip.end("").unwrap().concat());
    assert_eq!(gunzip_sync(&whole, Default::default()).unwrap().len(), 48);
    assert_eq!(gzip.bytes_written(), 48);
    assert!(gzip.ended());
}

/// Without a flush option a write is held back until `flush()`; `params` and `reset` keep the stream usable.
#[test]
fn flush_params_reset() {
    let mut deflate = create_deflate_raw(Default::default()).unwrap();
    let mut inflate = create_inflate_raw(Default::default()).unwrap();
    assert!(deflate.write("abc").unwrap().is_empty());
    let flushed = deflate.flush(None).unwrap().concat();
    assert_eq!(inflate.write(flushed).unwrap().concat(), b"abc");
    let mut rest = deflate.params(9, constants::Z_FILTERED).unwrap();
    rest.extend(deflate.end("def").unwrap());
    assert_eq!(inflate.end(rest.concat()).unwrap().concat(), b"def");

    let mut gzip = create_gzip(Default::default()).unwrap();
    gzip.write("lost").unwrap();
    gzip.reset().unwrap();
    assert_eq!(gunzip_sync(gzip.end("kept").unwrap().concat(), Default::default()).unwrap(), b"kept");
}

/// The source's error ends the transformed stream, after what was already out.
#[test]
fn a_failing_source() {
    rt_core::runtime::run(async {
        let packed = Bytes::from(gzip_sync("hello", Default::default()).unwrap());
        let source = futures::stream::iter([Ok(packed), Err(Error::new("cut").with_code("ECONNRESET"))]);
        let got: Vec<_> = create_gunzip(Default::default()).unwrap().pipe(source).collect().await;
        assert_eq!(got[0].as_ref().unwrap().as_ref(), b"hello");
        assert_eq!(got[1].as_ref().unwrap_err().code(), Some("ECONNRESET"));
        assert_eq!(got.len(), 2);
    });
}
