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

async fn read_text(connection: &LocalBoxConnection, file: &str, options: ReadBoxFileOptions) -> String {
    let bytes = read_box_file(connection, file, options).await.unwrap().unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// readBoxFile always names a length: the stat's size, or what is left past the offset
#[rt::test]
async fn read_box_file_always_names_a_length() {
    let dir = scratch();
    let file = dir.write("f.txt", "0123456789");
    let (connection, reads) = spy_box(false);
    let last = || reads.borrow().last().cloned().unwrap();

    assert_eq!(read_text(&connection, &file, ReadBoxFileOptions::default()).await, "0123456789");
    assert_eq!(last().length, Some(10));
    assert_eq!(read_text(&connection, &file, ReadBoxFileOptions { offset: Some(4), ..Default::default() }).await, "456789");
    assert_eq!(last().length, Some(6));
    assert_eq!(last().offset, Some(4));
    assert_eq!(read_text(&connection, &file, ReadBoxFileOptions { offset: Some(2), length: Some(3), ..Default::default() }).await, "234");
    assert_eq!(last().length, Some(3));
    // An explicit length past the file asks for at most one byte over the limit.
    let options = ReadBoxFileOptions { length: Some(1_000), max_bytes: Some(100.0), ..Default::default() };
    assert_eq!(read_text(&connection, &file, options).await, "0123456789");
    assert_eq!(last().length, Some(101));

    let reading = reads.borrow().len();
    dir.write("f.txt", "");
    assert_eq!(read_text(&connection, &file, ReadBoxFileOptions::default()).await, "", "an empty file needs no read");
    assert_eq!(read_box_file(&*connection, &dir.join("missing"), ReadBoxFileOptions::default()).await.unwrap(), None);
    assert_eq!(reads.borrow().len(), reading);
}

/// readBoxFile refuses a file the stat shows past maxBytes before reading a byte
#[rt::test]
async fn read_box_file_refuses_a_file_past_max_bytes() {
    let dir = scratch();
    let file = dir.write("big.bin", [1; 64]);
    let (connection, reads) = spy_box(false);
    let read = async |options| read_box_file(&*connection, &file, options).await;

    for length in [None, Some(64)] {
        let error = read(ReadBoxFileOptions { length, max_bytes: Some(63.0), ..Default::default() }).await.unwrap_err();
        assert!(error.message().contains("larger than 63 bytes"), "{error}");
    }
    assert!(reads.borrow().is_empty());
    let whole = read(ReadBoxFileOptions { max_bytes: Some(64.0), ..Default::default() }).await.unwrap().unwrap();
    assert_eq!(whole.len(), 64, "a file at the limit is read");
    let rest = read(ReadBoxFileOptions { offset: Some(1), max_bytes: Some(63.0), ..Default::default() }).await.unwrap().unwrap();
    assert_eq!(rest.len(), 63, "the limit counts the bytes read");
    for max_bytes in [f64::INFINITY, f64::NAN, -1.0, 1.5] {
        let error = read(ReadBoxFileOptions { max_bytes: Some(max_bytes), ..Default::default() }).await.unwrap_err();
        assert_eq!(error.name(), "RangeError", "{max_bytes}");
    }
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
