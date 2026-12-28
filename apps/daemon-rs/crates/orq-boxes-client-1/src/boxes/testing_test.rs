//! The double itself: what the ported tests of other crates rely on.
use super::*;
use orq_api_5::api_pkg::{BoxFsMkdirParams, BoxNoParams, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxProcessExt};
use serde_json::json;

#[rt::test]
async fn files_tars_and_requests() {
    let dir = rt::testing::temp_dir("local-box-");
    let root = dir.path();
    let connection = local_box_connection(LocalBoxConnectionOptions { watch: true, ..Default::default() });
    let mkdir = BoxFsMkdirParams { path: format!("{root}/watched"), ..Default::default() };
    connection.request(box_methods::FsMkdir, mkdir, BoxRequestOptions::default()).await.unwrap();
    let changed: Deferred<Value> = Deferred::new();
    let change = changed.clone();
    connection.on_event(
        "fs.change",
        Rc::new(move |data| {
            change.resolve(data.clone());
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

#[rt::test]
async fn processes_and_ports() {
    let connection = local_box_connection(LocalBoxConnectionOptions { drop_channels_on_disconnect: true, ..Default::default() });
    let env = IndexMap::from([("GREETING".to_owned(), "hi".to_owned())]);
    let options = BoxExecOptions { command: "cat; echo $GREETING; exit 4".into(), env: Some(env), shell: Some(true), ..Default::default() };
    let process = connection.exec(options).unwrap();
    let exited: Deferred<Option<i64>> = Deferred::new();
    let exit = exited.clone();
    process.once_exit(move |code, _| {
        exit.resolve(code);
    });
    process.stdin().end_with("in ");
    assert_eq!(process.stdout().collect_text().await.unwrap(), "in hi\n");
    assert_eq!(exited.promise().await, Some(4));

    let echo = create_server(ServerOptions::default(), |client| {
        client.pipe(client);
    });
    echo.listen((0, "127.0.0.1")).await.unwrap();
    let forward = connection.forward_to_host(echo.port(), BoxForwardToHostOptions::default()).await.unwrap();
    let client = connection.open_tcp(forward.host_port(), None).await.unwrap();
    // Not half-open, as in TS: the answer is read before the end.
    client.write("ping");
    assert_eq!(client.once_data().await.unwrap(), "ping");
    client.destroy();
    forward.close().await.unwrap();

    let channel = connection.open_channel(BoxChannelSpec::Tcp { host: None, port: echo.port() }).await.unwrap();
    connection.set_connected(false);
    assert!(channel.destroyed());
    connection.set_connected(true);
    assert_eq!(connection.open_channel(BoxChannelSpec::Ssh).await.unwrap_err().code(), Some("UNKNOWN_CHANNEL"));
}
