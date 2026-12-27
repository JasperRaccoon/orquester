//! Port of apps/daemon/src/devices/mjpeg-still-frame.test.ts
use super::*;
use rt::stream::Event;
use rt::time::advance;

fn part(body: &str) -> Vec<u8> {
    format!("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n{body}\r\n", body.len()).into_bytes()
}

/// What the stream has given out so far.
fn collect(stream: &Transform) -> Rc<RefCell<Vec<u8>>> {
    let out: Rc<RefCell<Vec<u8>>> = Rc::default();
    let into = out.clone();
    stream.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
    out
}

/// `mock.timers.runAll()`: long past the quiet period.
async fn run_all() {
    advance(1_000).await;
}

/// "MJPEG repeats only complete parts across byte splits and leaves unknown framing untouched"
#[rt::test(paused)]
async fn mjpeg_repeats_only_complete_parts_across_byte_splits_and_leaves_unknown_framing_untouched() {
    let stream = repeat_still_frame();
    let out = collect(&stream);
    let whole = [part("one"), part("second")].concat();
    let last = whole.len() - 1;
    for i in 0..last {
        stream.write(whole[i..=i].to_vec());
    }
    run_all().await;
    assert_eq!(*out.borrow(), whole[..last], "an incomplete final part is never replayed");
    stream.write(whole[last..].to_vec());
    run_all().await;
    assert_eq!(*out.borrow(), [whole, part("second")].concat());
    let ended = stream.once(Event::End);
    stream.end();
    ended.await.unwrap();

    let unknown = repeat_still_frame();
    let untouched = collect(&unknown);
    let input = [b"HTTP garbage without a boundary\r\n\r\nxx".to_vec(), part("late")].concat();
    unknown.write(input.clone());
    run_all().await;
    let ended = unknown.once(Event::End);
    unknown.end();
    ended.await.unwrap();
    assert_eq!(*untouched.borrow(), input);
}

/// "a quiet stream re-sends its last part once; a new part cancels the repeat"
#[rt::test(paused)]
async fn a_quiet_stream_re_sends_its_last_part_once_a_new_part_cancels_the_repeat() {
    let stream = repeat_still_frame();
    let out = collect(&stream);
    stream.write(part("a"));
    stream.write(part("b"));
    run_all().await;
    let expected = [part("a"), part("b"), part("b")].concat();
    assert_eq!(*out.borrow(), expected);
    run_all().await;
    let ended = stream.once(Event::End);
    stream.end();
    ended.await.unwrap();
    assert_eq!(*out.borrow(), expected);
}
