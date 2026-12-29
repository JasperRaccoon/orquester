//! Port of apps/daemon/src/devices/thumbnails.test.ts.
use super::super::testing::solid_png;
use super::*;
use orq_devices_2::devices::screenshot_image::thumbnail_jpeg;
use rt::fetch::{BodyInit, ReadableStream, Response, UnderlyingSource};
use rt::http::HeadersInit;
use std::cell::Cell;

/// A JPEG's SOF0 `(width, height)`.
fn jpeg_size(jpeg: &[u8]) -> (u16, u16) {
    let at = jpeg.windows(2).position(|marker| marker == [0xff, 0xc0]).expect("no SOF0");
    let read = |at: usize| u16::from_be_bytes([jpeg[at], jpeg[at + 1]]);
    (read(at + 7), read(at + 5))
}

/// a hub PNG becomes a JPEG at most the asked width (never upscaled); a JPEG passes through
#[test]
fn a_png_becomes_a_jpeg_at_most_the_asked_width() {
    let big = thumbnail_jpeg(&solid_png(64, 96), 20).unwrap();
    assert!(big.starts_with(&[0xff, 0xd8]));
    let (width, height) = jpeg_size(&big);
    assert!(width > 0 && width <= 20, "width {width}");
    assert_eq!(height * 64, width * 96, "the aspect ratio is preserved");
    assert_eq!(jpeg_size(&thumbnail_jpeg(&solid_png(10, 5), 320).unwrap()), (10, 5));
    let jpeg = Bytes::from_static(&[0xff, 0xd8, 0xff, 0xd9]);
    assert_eq!(thumbnail_jpeg(&jpeg, 320).unwrap().as_ptr(), jpeg.as_ptr());
    assert!(thumbnail_jpeg(&Bytes::from_static(b"nope"), 320).is_err());
}

fn source(stream_kind: DeviceStreamKind) -> ThumbnailSource {
    ThumbnailSource { origin: "http://127.0.0.1:9/".into(), token: Some("hub-secret".into()), stream_kind, device_param: "emulator 5554".into() }
}

/// captures go to the stream's hub screenshot route with the hub token; one per lease per second
#[rt::test]
async fn captures_go_to_the_hub_once_per_lease_per_second() {
    let clock = Rc::new(Cell::new(1_000));
    let calls: Rc<RefCell<Vec<(String, RequestInit)>>> = Rc::default();
    let (now, seen) = (clock.clone(), calls.clone());
    let thumbnails = DeviceThumbnails::new(DeviceThumbnailsDeps {
        now: Rc::new(move || now.get()),
        fetch: Some(Rc::new(move |url, init| {
            seen.borrow_mut().push((url, init));
            Box::pin(async { Response::new(solid_png(64, 64), 200) })
        })),
    });
    let authorization = |at: usize| {
        let HeadersInit::Object(headers) = &calls.borrow()[at].1.headers else { panic!("headers as an object") };
        headers.get("authorization").map(str::to_owned)
    };
    let emu = source(DeviceStreamKind::ServeEmu);
    let (a, b) = (thumbnails.get("l1", emu.clone(), 320), thumbnails.get("l1", emu.clone(), 320));
    assert_eq!(a.await.unwrap().as_ptr(), b.await.unwrap().as_ptr());
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(calls.borrow()[0].0, "http://127.0.0.1:9/vendor/serve-emu/api/screenshot?device=emulator%205554");
    assert_eq!(calls.borrow()[0].1.method.as_deref(), Some("POST"));
    assert_eq!(authorization(0).as_deref(), Some("Bearer hub-secret"));
    clock.set(clock.get() + 999);
    thumbnails.get("l1", emu.clone(), 320).await.unwrap();
    assert_eq!(calls.borrow().len(), 1);
    // Another width, an older frame, or a forgotten lease: a new capture.
    thumbnails.get("l1", emu.clone(), 160).await.unwrap();
    assert_eq!(calls.borrow().len(), 2);
    clock.set(clock.get() + 1_000);
    thumbnails.get("l1", emu, 160).await.unwrap();
    assert_eq!(calls.borrow().len(), 3);
    thumbnails.forget("l1");
    thumbnails.get("l1", ThumbnailSource { token: None, ..source(DeviceStreamKind::ServeSim) }, 160).await.unwrap();
    assert_eq!(calls.borrow().len(), 4);
    assert!(calls.borrow()[3].0.contains("/vendor/serve-sim/api/screenshot?device="));
    assert_eq!(authorization(3), None);
}

/// a hub that fails or answers no image is a ThumbnailError, and is not cached
#[rt::test]
async fn a_failed_capture_is_an_error_and_not_cached() {
    let answer: Rc<RefCell<Rc<dyn Fn() -> (BodyInit, u16)>>> = Rc::new(RefCell::new(Rc::new(|| ("busy".into(), 503))));
    let count = Rc::new(Cell::new(0));
    let (answering, counting) = (answer.clone(), count.clone());
    let thumbnails = DeviceThumbnails::new(DeviceThumbnailsDeps {
        now: Rc::new(|| 0),
        fetch: Some(Rc::new(move |_, _| {
            counting.set(counting.get() + 1);
            let (body, status) = answering.borrow()();
            Box::pin(async move { Response::new(body, status) })
        })),
    });
    let get = || thumbnails.get("l1", source(DeviceStreamKind::ServeSim), 320);
    let error = get().await.unwrap_err();
    assert!(error.is::<ThumbnailError>() && error.message().contains("503"), "{error}");
    answer.replace(Rc::new(|| ("not an image".into(), 200)));
    assert!(get().await.unwrap_err().is::<ThumbnailError>());
    // The connection drops after the headers.
    answer.replace(Rc::new(|| {
        let source = UnderlyingSource::new().start(|controller| controller.error(rt::Error::new("socket hang up")));
        (ReadableStream::new(source).into(), 200)
    }));
    let error = get().await.unwrap_err();
    assert!(error.is::<ThumbnailError>() && error.message().contains("could not be reached (socket hang up)"), "{error}");
    answer.replace(Rc::new(|| (solid_png(8, 8).into(), 200)));
    get().await.unwrap();
    assert_eq!(count.get(), 4);
}
