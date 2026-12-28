//! The double itself: what the ported tests of other crates rely on.
use super::*;
use orq_api_5::api_pkg::{BoxFsMkdirParams, BoxNoParams, box_methods};
use orq_boxes_1::boxes::contracts::BoxConnectionExt;
use serde_json::json;

#[rt::test]
async fn files_tars_and_requests() {
    let dir = rt::testing::temp_dir("local-box-");
    let root = dir.path();
    let connection = local_box_connection(LocalBoxConnectionOptions { watch: true, ..Default::default() });
    let mkdir = BoxFsMkdirParams { path: format!("{root}/watched"), ..Default::default() };
    connection.request(box_methods::FsMkdir, mkdir, BoxRequestOptions::default()).await.unwrap();
    let changed: Deferred<Value> = Deferred::new();
    let (change, unpacked) = (changed.clone(), format!("{root}/watched/a"));
    connection.on_event(
        "fs.change",
        Rc::new(move |data| {
            // The platform's watcher may report another path first.
            if data["changes"][0]["path"] == unpacked {
                change.resolve(data.clone());
            }
        }),
    );
    let watch = BoxFsWatchParams { watch_id: "w".into(), path: format!("{root}/watched"), recursive: false, ignore: None };
    connection.request(box_methods::FsWatch, watch, BoxRequestOptions::default()).await.unwrap();

    let file = format!("{root}/a/b/f.txt");
    connection.write_file(&file, "hello box".into(), BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) }).await.unwrap();
    let options = BoxReadFileOptions { offset: Some(6), length: Some(2), signal: None };
    assert_eq!(connection.read_file(&file, options).await.unwrap().collect_text().await.unwrap(), "bo");
    let stat = |path: String| connection.request(box_methods::FsStat, BoxFsStatParams { path, follow_symlinks: None }, BoxRequestOptions::default());
    let stats = stat(file.clone()).await.unwrap().unwrap();
    assert_eq!((stats.kind, stats.size, stats.mode & 0o777), (BoxFsKind::File, 9, 0o600));
    assert_eq!(stat(format!("{root}/nope")).await.unwrap(), None);

    let tar = connection.read_tar(&format!("{root}/a"), BoxReadTarOptions::default()).await.unwrap();
    connection.write_tar(&format!("{root}/watched"), tar, BoxWriteTarOptions::default()).await.unwrap();
    assert_eq!(rt::fs::read_file_to_string(&format!("{root}/watched/a/b/f.txt")).await.unwrap(), "hello box");
    let broken = connection.write_tar(&format!("{root}/c"), Readable::from_chunks(["not a tar"]), BoxWriteTarOptions::default()).await.unwrap_err();
    assert_eq!(broken.message(), if cfg!(target_os = "macos") { "tar exited 1" } else { "tar exited 2" });
    let change = changed.promise().await;
    assert_eq!(change["changes"][0], json!({ "path": format!("{root}/watched/a"), "type": "update" }));

    connection.set_connected(false);
    let error = connection.request(box_methods::SysInfo, BoxNoParams {}, BoxRequestOptions::default()).await.unwrap_err();
    assert_eq!((error.code(), error.message()), (Some("BOX_NOT_CONNECTED"), "Box is not connected"));
    assert_eq!(connection.calls.borrow().iter().map(|call| call.method.as_str()).collect::<Vec<_>>(), ["fs.mkdir", "fs.watch", "fs.stat", "fs.stat"]);
}
