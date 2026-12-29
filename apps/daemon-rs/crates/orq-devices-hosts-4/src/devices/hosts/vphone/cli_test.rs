//! Port of apps/daemon/src/devices/hosts/vphone/cli.test.ts
use super::super::testing::{FakeMacLink, FakeMacOptions};
use super::*;

/// "a character split over two chunks of one stream reaches onLine whole, whatever the other stream prints between"
#[rt::test]
async fn a_character_split_over_two_chunks_of_one_stream_reaches_on_line_whole_whatever_the_other_stream_prints_between() {
    let mac = FakeMacLink::new(FakeMacOptions::default());
    let (lines, started) = (Rc::new(RefCell::new(Vec::<String>::new())), Deferred::<()>::new());
    let (into, ready) = (lines.clone(), started.clone());
    let on_line: Rc<dyn Fn(&str)> = Rc::new(move |line| {
        into.borrow_mut().push(line.to_owned());
        if line.starts_with("[api] send it as") {
            ready.resolve(());
        }
    });
    let args = ["vm", "launch", "orq-a"].map(str::to_owned);
    let run = run_in_box(&*mac, "vphone-cli", &args, RunOptions { on_line: Some(on_line), ..Default::default() });
    started.promise().await;
    lines.borrow_mut().clear();

    let process = mac.launches.borrow()[0].clone();
    process.stdout.write(vec![0x61, 0xe2, 0x80]);
    process.stderr.write("warning\n");
    process.stdout.write(vec![0xa6, 0x0a, 0x62]);
    process.finish(Some(0), None);
    assert_eq!(run.await.unwrap().exit_code, 0);
    assert_eq!(*lines.borrow(), ["warning", "a\u{2026}", "b"]);
    mac.close().await;
}
