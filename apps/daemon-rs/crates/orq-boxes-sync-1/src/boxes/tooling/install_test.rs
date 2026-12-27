//! Port of apps/daemon/src/boxes/tooling/install.test.ts
//!
//! Box tooling installs, `read_box_text`: a small box file is read with a length (the stat's size), a file past the cap is not read, and a
//! box that sends more than the cap is cut off.
use super::*;
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, LocalBoxConnectionOptions, local_box_connection};

/// readBoxText reads with the stat's size as its length
#[rt::test]
async fn read_box_text_reads_with_the_stats_size_as_its_length() {
    let root = rt::testing::temp_dir("orq-tooling-install-");
    let sys = BoxSysInfoOverrides { home: Some(root.path().to_owned()), ..Default::default() };
    let connection = local_box_connection(LocalBoxConnectionOptions { sys, ..Default::default() });
    let reads: Rc<RefCell<Vec<Option<i64>>>> = Rc::default();
    let (read_file, recorded) = (connection.read_file.borrow().clone(), reads.clone());
    connection.read_file.replace(Rc::new(move |path, options| {
        recorded.borrow_mut().push(options.length);
        read_file(path, options)
    }));
    let version = root.write("version", "1.2.3\n");
    assert_eq!(read_box_text(&*connection, &version, None).await.unwrap().as_deref(), Some("1.2.3\n"));
    assert_eq!(*reads.borrow(), [Some(6)]);
    assert_eq!(read_box_text(&*connection, &root.join("missing"), None).await.unwrap(), None);
    let big = root.write("big", "x".repeat(100));
    assert_eq!(read_box_text(&*connection, &big, Some(10)).await.unwrap(), None);
    assert_eq!(*reads.borrow(), [Some(6)], "a file past the cap is not read");
}

/// readBoxText refuses a box that sends more than the cap
#[rt::test]
async fn read_box_text_refuses_a_box_that_sends_more_than_the_cap() {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let stat = serde_json::json!({ "path": "/v", "kind": "file", "size": 4, "mode": 0o644, "mtimeMs": 0, "identity": null });
    connection.request.replace(Rc::new(move |_, _, _| {
        let stat = stat.clone();
        Box::pin(async move { Ok(stat) })
    }));
    connection.read_file.replace(Rc::new(|_, _| Box::pin(async { Ok(Readable::from_chunks(["x".repeat(64)])) })));
    assert_eq!(read_box_text(&*connection, "/v", Some(16)).await.unwrap(), None);
}
