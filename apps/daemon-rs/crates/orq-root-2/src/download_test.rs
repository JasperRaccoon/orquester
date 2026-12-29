//! Port of apps/daemon/src/download.test.ts.
use super::send_folder_zip;
use fastify::{Fastify, Payload};
use rt::testing::temp_dir;
use std::cell::Cell;
use std::rc::Rc;

/// a folder is not zipped for a client that left before its download started
#[rt::test]
async fn a_folder_is_not_zipped_for_a_client_that_left_before_its_download_started() {
    let dir = temp_dir("orq-download-");
    let (app, seen) = (Fastify::default(), Rc::new(Cell::new(None)));
    let (path, answer) = (dir.path().to_owned(), seen.clone());
    app.get("/", move |request, reply| {
        request.raw().destroy();
        let taken = send_folder_zip(&request, &reply, &path, "folder").unwrap();
        answer.set(Some((taken, reply.sent(), reply.raw().headers_sent())));
        async { Ok(Payload::Undefined) }
    });
    app.ready().await.unwrap();
    app.inject("/").detach();
    while seen.get().is_none() {
        rt::promise::after_microtasks(1).await;
    }
    assert_eq!(seen.get(), Some((true, true, false)));
}
