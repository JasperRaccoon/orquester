//! Port of apps/daemon/src/boxes/sync/box-fs.test.ts
use super::*;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use rt::testing::{TempDir, temp_dir};

type Reads = Rc<RefCell<Vec<BoxReadFileOptions>>>;

/// A local box whose `read_file` calls are recorded (and whose `exec` can be made to fail).
fn spy_box(fail_exec: bool) -> (Rc<LocalBoxConnection>, Reads) {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let reads: Reads = Rc::default();
    let (read_file, recorded) = (connection.read_file.borrow().clone(), reads.clone());
    connection.read_file.replace(Rc::new(move |path, options| {
        recorded.borrow_mut().push(options.clone());
        read_file(path, options)
    }));
    if fail_exec {
        connection.exec.replace(Rc::new(|_| Err(Error::new("no exec in this box"))));
    }
    (connection, reads)
}

fn scratch() -> TempDir {
    temp_dir("orq-box-fs-")
}

async fn read_text(connection: &LocalBoxConnection, file: &str) -> String {
    let bytes = read_box_file(connection, file, ReadBoxFileOptions::default()).await.unwrap().unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// readBoxFile always names the stat's size as its length
#[rt::test]
async fn read_box_file_always_names_a_length() {
    let dir = scratch();
    let file = dir.write("f.txt", "0123456789");
    let (connection, reads) = spy_box(false);

    assert_eq!(read_text(&connection, &file).await, "0123456789");
    assert_eq!(reads.borrow().last().unwrap().length, Some(10));

    let reading = reads.borrow().len();
    dir.write("f.txt", "");
    assert_eq!(read_text(&connection, &file).await, "", "an empty file needs no read");
    assert_eq!(read_box_file(&*connection, &dir.join("missing"), ReadBoxFileOptions::default()).await.unwrap(), None);
    assert_eq!(reads.borrow().len(), reading);
}

/// readBoxFile refuses a file the stat shows past maxBytes before reading a byte
#[rt::test]
async fn read_box_file_refuses_a_file_past_max_bytes() {
    let dir = scratch();
    let file = dir.write("big.bin", [1; 64]);
    let (connection, reads) = spy_box(false);
    let read = async |max_bytes| read_box_file(&*connection, &file, ReadBoxFileOptions { max_bytes: Some(max_bytes), ..Default::default() }).await;

    let error = read(63).await.unwrap_err();
    assert!(error.message().contains("larger than 63 bytes"), "{error}");
    assert!(reads.borrow().is_empty());
    assert_eq!(read(64).await.unwrap().unwrap().len(), 64, "a file at the limit is read");
}

/// the read-back hasher (no hash tool in the box) hashes whole files and requested prefixes
#[rt::test]
async fn the_read_back_hasher_hashes_whole_files_and_prefixes() {
    let dir = scratch();
    let a = dir.write("a", "hello");
    let b = dir.write("b", "hello world");
    let (connection, _) = spy_box(true);

    let items = vec![
        BoxHashItem { path: a, length: None },
        BoxHashItem { path: b, length: Some(5) },
        BoxHashItem { path: dir.join("c"), length: None },
    ];
    let hello_sha256 = Some("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_owned());
    assert_eq!(exec_box_hasher(connection, items, None).await.unwrap(), [hello_sha256.clone(), hello_sha256, None]);
}

/// a box dir that is gone lists nothing and a closed one is reported; a listing the link lost fails the walk
#[rt::test]
async fn a_listing_the_link_lost_fails_the_walk() {
    let dir = scratch();
    let file = dir.write("f.txt", "x");
    let (connection, _) = spy_box(false);
    let code = Rc::new(RefCell::new(""));
    let (request, answered) = (connection.request.borrow().clone(), code.clone());
    connection.request.replace(Rc::new(move |method, params, options| {
        if method != "fs.readdir" {
            return request(method, params, options);
        }
        let error = Error::new("no listing").with_code(*answered.borrow());
        Box::pin(async move { Err(error) })
    }));
    let starts = [dir.path().to_owned()];

    for (answer, closed) in [("ENOENT", IndexSet::new()), ("EACCES", starts.iter().cloned().collect())] {
        code.replace(answer);
        let tree = walk_box(&*connection, &starts, &|_, _| true, None).await.unwrap();
        assert_eq!((tree.dirs, tree.files.len(), tree.closed), (starts.iter().cloned().collect(), 0, closed), "{answer}");
    }
    code.replace("BOX_DISCONNECTED");
    let error = walk_box(&*connection, &starts, &|_, _| true, None).await.unwrap_err();
    assert_eq!(error.code(), Some("BOX_DISCONNECTED"));
    let error = stat_box_files(&*connection, &[file], None).await.unwrap_err();
    assert_eq!(error.code(), Some("BOX_DISCONNECTED"));
}

/// runBoxProcess reports its timeout and starts nothing for an aborted signal
#[rt::test]
async fn run_box_process_reports_its_timeout_and_heeds_an_aborted_signal() {
    let (connection, _) = spy_box(false);
    let sleep = |timeout_ms| RunBoxProcessOptions { command: "sleep".to_owned(), args: vec!["60".to_owned()], timeout_ms, ..Default::default() };
    let error = run_box_process(&*connection, sleep(20), None).await.unwrap_err();
    assert_eq!(error.message(), "box process timed out after 20 ms");

    let started = Rc::new(std::cell::Cell::new(0));
    let starts = started.clone();
    connection.exec.replace(Rc::new(move |_| {
        starts.set(starts.get() + 1);
        Err(Error::new("started"))
    }));
    let caller = AbortController::new();
    caller.abort_with(Error::new("the caller went away"));
    let error = run_box_process(&*connection, sleep(60_000), Some(&caller.signal())).await.unwrap_err();
    assert_eq!(error.message(), "the caller went away");
    assert_eq!(started.get(), 0);
}
