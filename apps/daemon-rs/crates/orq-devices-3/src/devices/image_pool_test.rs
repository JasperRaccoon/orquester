//! Port of apps/daemon/src/devices/image-pool.test.ts (`image_pool.rs` is in orq-devices-2; `solid_png` is here).
use super::test_support::immediate;
use super::testing::solid_png;
use bytes::Bytes;
use orq_devices_1::devices::host::DeviceImageMimeType;
use orq_devices_2::devices::image_pool::{ImagePoolBusyError, ImageWorker, ImageWorkerPool, ImageWorkerRequest, PostMessageFn};
use orq_devices_2::devices::screenshot_image::{DEVICE_SCREENSHOT_MAX_BASE64_CHARS, FittedScreenshot};
use rt::zlib::{ZlibOptions, crc32, deflate_sync};
use rt::{Deferred, Promise};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An RGB PNG whose noise forces the capped screenshot down the JPEG path.
fn screen_png(width: u32, height: u32) -> Bytes {
    let mut seed: u32 = 7;
    let mut raw = Vec::new();
    for _ in 0..height {
        raw.push(0);
        for _ in 0..width * 3 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fff_ffff;
            raw.push((seed >> 16) as u8);
        }
    }
    let mut ihdr = Vec::from(width.to_be_bytes());
    ihdr.extend(height.to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    let idat = deflate_sync(raw, ZlibOptions::default()).unwrap();
    let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    for (kind, body) in [(b"IHDR", &ihdr[..]), (b"IDAT", &idat[..]), (b"IEND", &[][..])] {
        png.extend((body.len() as u32).to_be_bytes());
        let checked = [&kind[..], body].concat();
        png.extend(&checked);
        png.extend(crc32(&checked).to_be_bytes());
    }
    png.into()
}

fn jpeg_width(jpeg: &[u8]) -> i64 {
    let at = jpeg.windows(2).position(|marker| marker == [0xff, 0xc0]).expect("no SOF0");
    i64::from(u16::from_be_bytes([jpeg[at + 7], jpeg[at + 8]]))
}

fn thumbnail(pool: &Rc<ImageWorkerPool>, key: &str, image: &Bytes, width: i64) -> Promise<rt::Result<Bytes>> {
    let (pool, key, image) = (pool.clone(), key.to_owned(), image.clone());
    rt::spawn(async move { pool.thumbnail(&key, image, width).await })
}
fn fit(pool: &Rc<ImageWorkerPool>, png: &Bytes, max_base64_chars: i64) -> Promise<rt::Result<FittedScreenshot>> {
    let (pool, png) = (pool.clone(), png.clone());
    rt::spawn(async move { pool.fit(png, max_base64_chars).await })
}

/// the real worker loads through tsx and returns usable thumbnail and capped screenshot bytes
#[rt::test]
async fn the_real_worker_returns_usable_images() {
    let pool = ImageWorkerPool::new();
    let png = screen_png(128, 96);
    assert_eq!(jpeg_width(&pool.thumbnail("l1", png.clone(), 32).await.unwrap()), 32);
    let fitted = pool.fit(png.clone(), 2_000).await.unwrap();
    assert_eq!(fitted.mime_type, DeviceImageMimeType::Jpeg);
    assert!(rt::base64::encode(&fitted.data).len() <= 2_000);
    assert_eq!(jpeg_width(&fitted.data), fitted.width);
    assert!(fitted.width < 128 && fitted.width * 96 == fitted.height * 128);
    let small = solid_png(10, 10);
    let kept = pool.fit(small.clone(), DEVICE_SCREENSHOT_MAX_BASE64_CHARS).await.unwrap();
    assert_eq!(kept, FittedScreenshot { mime_type: DeviceImageMimeType::Png, data: small, width: 10, height: 10 });
    let nope = pool.thumbnail("l1", Bytes::from_static(b"nope"), 32).await.unwrap_err();
    assert!(nope.message().contains("not a PNG"), "{nope}");
    assert_eq!(jpeg_width(&pool.thumbnail("l1", png, 32).await.unwrap()), 32, "a bad input does not poison the worker");
    pool.close().await;
}

/// a newer frame of the same lease replaces its queued one (both callers get it); screenshots go first; the queue is capped
#[rt::test]
async fn a_newer_frame_replaces_the_queued_one_and_the_queue_is_capped() {
    type Delivery = (ImageWorker, ImageWorkerRequest);
    let pool = ImageWorkerPool::new();
    let held: Rc<RefCell<Vec<Delivery>>> = Rc::default();
    let on_delivery: Rc<RefCell<Option<Deferred<()>>>> = Rc::default();
    let hold: PostMessageFn = {
        let (held, on_delivery) = (held.clone(), on_delivery.clone());
        Rc::new(move |worker, message| {
            held.borrow_mut().push((worker, message));
            if let Some(delivered) = on_delivery.take() {
                delivered.resolve(());
            }
        })
    };
    pool.mock_post_message(Some(hold));
    let png = solid_png(8, 8);
    let busy = [thumbnail(&pool, "busy-a", &png, 8), thumbnail(&pool, "busy-b", &png, 8)];
    let stale = thumbnail(&pool, "lease", &png, 8);
    let fresh = thumbnail(&pool, "lease", &png, 4);
    let shot = fit(&pool, &png, 4_096);
    let fillers: Vec<_> = (0..30).map(|_| fit(&pool, &png, 4_096)).collect();
    let refusal = thumbnail(&pool, "other", &png, 8);
    immediate().await;
    assert!(refusal.is_settled(), "the 33rd waiting job is refused");
    assert!(refusal.await.unwrap_err().is::<ImagePoolBusyError>());
    let next_ready = Deferred::new();
    let (worker, message) = held.borrow_mut().remove(0);
    on_delivery.replace(Some(next_ready.clone()));
    worker.post_message(message);
    busy[0].clone().await.unwrap();
    next_ready.promise().await;
    let (worker, message) = held.borrow_mut().pop().unwrap();
    let answered = Deferred::new();
    let done = answered.clone();
    worker.message().once(move |_| {
        done.resolve(());
    });
    worker.post_message(message);
    answered.promise().await;
    immediate().await;
    assert!(shot.is_settled(), "the screenshot is answered before the waiting thumbnail");
    assert!(!stale.is_settled());
    pool.mock_post_message(None);
    for (worker, message) in held.take() {
        worker.post_message(message);
    }
    for filler in fillers {
        filler.await.unwrap();
    }
    shot.await.unwrap();
    for job in busy {
        job.await.unwrap();
    }
    let (a, b) = (stale.await.unwrap(), fresh.await.unwrap());
    assert_eq!(jpeg_width(&a), 4, "the stale caller gets the newer frame");
    assert_eq!(a, b);
    pool.close().await;
}

/// a job past its 30 s deadline fails, retires its worker, and lets the next job recover
#[rt::test]
async fn a_job_past_its_deadline_retires_its_worker() {
    let pool = ImageWorkerPool::new();
    let exited: Deferred<()> = Deferred::new();
    let swallowed = Rc::new(Cell::new(0));
    let swallow: PostMessageFn = {
        let (exited, swallowed) = (exited.clone(), swallowed.clone());
        Rc::new(move |worker, _| {
            swallowed.set(swallowed.get() + 1);
            let exited = exited.clone();
            worker.exit().once(move |_| {
                exited.resolve(());
            });
        })
    };
    pool.mock_post_message(Some(swallow));
    tokio::time::pause();
    let job = thumbnail(&pool, "stalled", &solid_png(8, 8), 8);
    assert_eq!(swallowed.get(), 1);
    rt::time::advance(29_999).await;
    assert!(!job.is_settled(), "a job is allowed the documented deadline");
    rt::time::advance(1).await;
    let error = job.await.unwrap_err();
    assert!(error.message().contains("30 s"), "{error}");
    tokio::time::resume();
    exited.promise().await;
    pool.mock_post_message(None);
    assert_eq!(jpeg_width(&pool.thumbnail("next", solid_png(8, 8), 8).await.unwrap()), 8);
    pool.close().await;
}
