//! Port of apps/daemon/src/knowledge/transfer/zip-writer.test.ts
use super::{ZipFileWriter, ZipFileWriterOptions, ZipItem, ZipTooLargeError};
use futures::StreamExt;
use indexmap::IndexMap;
use rt::fs::{stat, write_file};
use rt::testing::temp_dir;
use rt::{Result, crypto};
use zip_js::ReadStreamOptions;

/// Every entry of a zip as `zip_js` (the importer's reader) reads it: how many, and name → content of the `wanted` ones (`None`: all).
async fn read(path: &str, wanted: Option<&str>) -> (usize, IndexMap<String, Vec<u8>>) {
    let zip = zip_js::open(path, zip_js::Options { validate_entry_sizes: true, ..Default::default() }).await.unwrap();
    let mut files = IndexMap::new();
    let mut count = 0;
    let mut entries = zip.each_entry().unwrap();
    while let Some(entry) = entries.next().await.unwrap() {
        count += 1;
        if wanted.is_some_and(|wanted| entry.file_name != wanted) {
            continue;
        }
        let mut content = Vec::new();
        let mut stream = zip.open_read_stream(&entry, ReadStreamOptions::default()).await.unwrap();
        while let Some(chunk) = stream.next().await {
            content.extend_from_slice(&chunk.unwrap());
        }
        files.insert(entry.file_name.clone(), content);
    }
    zip.close();
    (count, files)
}

async fn create(path: &str, max_bytes: i64) -> ZipFileWriter {
    ZipFileWriter::create(path, ZipFileWriterOptions { max_bytes, when: None }).await.unwrap()
}
const TEN_MB: i64 = 10 * 1024 * 1024;

#[track_caller]
fn already_holds(result: Result<()>) {
    assert!(result.unwrap_err().message().contains("already holds"));
}
#[track_caller]
fn too_large(result: Result<()>, max_bytes: i64) {
    assert_eq!(result.unwrap_err().downcast_ref::<ZipTooLargeError>(), Some(&ZipTooLargeError { max_bytes }));
}

/// "a zip written file by file reads back whole: compressible, incompressible and empty files, nested and non-ASCII names"
#[rt::test]
async fn a_zip_written_file_by_file_reads_back_whole() {
    let dir = temp_dir("kg-zip-");
    let path = dir.join("out.zip");
    let zip = create(&path, TEN_MB).await;
    let text = "the same line again\n".repeat(5000).into_bytes();
    let noise = crypto::random_bytes(4096);
    let nodes = "mykg/mykg_sessions/2026-10-27T03-33-47/output/nodes.jsonl";
    zip.add("entries/ke_aaaaaaaaaaaa.md", &text).await.unwrap();
    zip.add(nodes, &noise).await.unwrap();
    zip.add("vacío.json", b"").await.unwrap();
    already_holds(zip.add("vacío.json", b"again").await);
    let bytes = zip.finish().await.unwrap();
    assert_eq!(stat(&path).await.unwrap().size as i64, bytes);
    assert!(bytes < text.len() as i64 / 10, "the text was deflated");
    let (_, files) = read(&path, None).await;
    assert_eq!(files.keys().collect::<Vec<_>>(), ["entries/ke_aaaaaaaaaaaa.md", nodes, "vacío.json"]);
    assert!(files["entries/ke_aaaaaaaaaaaa.md"] == text);
    assert!(files[nodes] == noise);
    assert!(files["vacío.json"].is_empty());
}

/// "a zip of more files than the plain format counts (65,535) still reads back, last file included"
#[rt::test]
async fn a_zip_of_more_files_than_the_plain_format_counts_still_reads_back_last_file_included() {
    let dir = temp_dir("kg-zip-");
    let path = dir.join("many.zip");
    let zip = create(&path, 64 * 1024 * 1024).await;
    let total = 66_000;
    let last = format!("inbox/{}.done", total - 1);
    zip.add_many((0..total - 1).map(|i| data(&format!("inbox/{i}.done"), b"")).collect()).await.unwrap();
    zip.add(&last, b"last").await.unwrap();
    zip.finish().await.unwrap();
    let (count, files) = read(&path, Some(&last)).await;
    assert_eq!(count, total);
    assert_eq!(files[&last], b"last");
}

/// "a zip that would pass its ceiling refuses the file that takes it there, and the finished zip never weighs more"
#[rt::test]
async fn a_zip_that_would_pass_its_ceiling_refuses_the_file_that_takes_it_there_and_never_weighs_more() {
    let dir = temp_dir("kg-zip-");
    let tight = create(&dir.join("tight.zip"), 1200).await;
    let noise = crypto::random_bytes(500);
    tight.add("a.bin", &noise).await.unwrap();
    too_large(tight.add("b.bin", &noise).await, 1200);
    tight.abort().await;
    // One file fits under the same ceiling, end records included.
    let fits = create(&dir.join("fits.zip"), 1200).await;
    fits.add("a.bin", &noise).await.unwrap();
    assert!(fits.finish().await.unwrap() <= 1200);
}

fn data(name: &str, data: &[u8]) -> ZipItem {
    ZipItem::Data { name: name.to_owned(), data: data.to_vec() }
}

/// "many files at once (read from disk or given) land between files added one by one, in order, and read back whole; a file gone
/// meanwhile is skipped"
#[rt::test]
async fn many_files_at_once_land_between_files_added_one_by_one_in_order_and_read_back_whole_a_file_gone_meanwhile_is_skipped() {
    let dir = temp_dir("kg-zip-");
    let path = dir.join("batch.zip");
    let text = "una línea más\n".repeat(3000).into_bytes();
    let noise = crypto::random_bytes(8192);
    write_file(&dir.join("text.md"), &text).await.unwrap();
    write_file(&dir.join("noise.bin"), &noise).await.unwrap();
    let zip = create(&path, TEN_MB).await;
    zip.add("first.json", b"{}").await.unwrap();
    let from_disk = |name: &str, file: &str| ZipItem::Path { name: name.to_owned(), path: dir.join(file) };
    let mut items = vec![from_disk("entries/text.md", "text.md"), from_disk("gone.bin", "not-there.bin"), from_disk("noise.bin", "noise.bin")];
    let many: Vec<ZipItem> = (0..40).map(|i| data(&format!("inbox/{i:02}.task.json"), format!("{{\"task\":{i}}}").as_bytes())).collect();
    items.extend(many.clone());
    items.push(data("empty.json", b""));
    zip.add_many(items).await.unwrap();
    already_holds(zip.add_many(vec![data("noise.bin", b"x")]).await);
    zip.add("orquester-export.json", b"{\"last\":true}").await.unwrap();
    let bytes = zip.finish().await.unwrap();
    assert_eq!(stat(&path).await.unwrap().size as i64, bytes);
    let (_, files) = read(&path, None).await;
    let names = ["first.json", "entries/text.md", "noise.bin"].into_iter().chain(many.iter().map(ZipItem::name)).chain(["empty.json", "orquester-export.json"]);
    assert_eq!(files.keys().map(String::as_str).collect::<Vec<_>>(), names.collect::<Vec<_>>());
    assert!(files["entries/text.md"] == text);
    assert!(files["noise.bin"] == noise);
    assert_eq!(files["inbox/39.task.json"], b"{\"task\":39}");
    assert_eq!(files["orquester-export.json"], b"{\"last\":true}");
}

#[rt::test]
async fn many_files_at_once_refuse_the_one_that_would_pass_the_ceiling() {
    let dir = temp_dir("kg-zip-");
    let zip = create(&dir.join("tight.zip"), 1200).await;
    let noise = crypto::random_bytes(500);
    too_large(zip.add_many(vec![data("a.bin", &noise), data("b.bin", &noise)]).await, 1200);
    zip.abort().await;
}

/// a zip the disk has no room for fails wherever it is cut short: a file, many files at once, or the end records (this test runs itself again
/// in a process whose files may not grow past a few KiB: the write that crosses the limit is cut short without an error)
#[rt::test]
async fn a_zip_the_disk_has_no_room_for_fails_wherever_it_is_cut_short() {
    const LIMITED: &str = "ORQ_ZIP_WRITER_TEST_LIMITED";
    let mut env = rt::process::env();
    if env.insert(LIMITED.into(), "1".into()).is_none() {
        let this = format!("{}::a_zip_the_disk_has_no_room_for_fails_wherever_it_is_cut_short", module_path!().split_once("::").unwrap().1);
        let args = ["-c", r#"trap "" XFSZ; ulimit -f 12; exec "$0" --exact "$1""#, &rt::process::exec_path(), &this];
        let ran = rt::process::exec_file_sync("sh", &args, rt::process::SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap();
        assert!(ran.contains("1 passed"), "{ran}");
        return;
    }
    #[track_caller]
    fn no_room<T>(result: Result<T>) {
        let error = result.map(|_| ()).unwrap_err();
        assert!(error.message().starts_with("EFBIG"), "{}", error.message());
    }
    let dir = temp_dir("kg-zip-");
    let noise = crypto::random_bytes(10_000);
    no_room(create(&dir.join("one.zip"), TEN_MB).await.add("a", &noise).await);
    no_room(create(&dir.join("many.zip"), TEN_MB).await.add_many(vec![ZipItem::Data { name: "a".into(), data: noise }]).await);
    // Long names, so the end records alone cross the limit.
    let end = create(&dir.join("end.zip"), TEN_MB).await;
    for i in 10..24 {
        end.add(&i.to_string().repeat(100), b"").await.unwrap();
    }
    no_room(end.finish().await);
}
