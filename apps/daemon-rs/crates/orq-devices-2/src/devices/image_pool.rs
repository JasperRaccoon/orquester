//! Port of apps/daemon/src/devices/image-pool.ts: images off the event loop. The device fleet view's thumbnails and the agents'
//! device and desktop screenshots are decoded, scaled and (re-)encoded (`screenshot_image.rs`, ~300 ms for a 720×1280 frame) in a
//! small pool of worker threads (`image_worker.rs`).
//!
//! - **Bounded.** At most 2 workers, started on demand and stopped after 60 s idle; at most 32 jobs wait, beyond that a job is
//!   refused ([`ImagePoolBusyError`]).
//! - **Coalescing.** A keyed job (a thumbnail: the lease id) replaces a queued job of the same key that has not started: the stale
//!   frame is never encoded, and its callers get the newer result.
//! - **Agent first.** Screenshots (unkeyed: each one is an agent's answer) queue ahead of thumbnails.
//! - **Deadline.** A job running longer than 30 s ends its worker (the next job starts a fresh one) and fails; so does a worker
//!   that crashes.
//!
//! A job is queued when its future is first polled: a caller that does not await it at once wraps it in `rt::spawn`.
use super::image_worker::image_worker;
use super::screenshot_image::FittedScreenshot;
use bytes::Bytes;
use orq_desktops_x11_1::desktops::automation::pixels::DesktopPixelFormat;
use orq_root_5::ts_worker::{Worker, start_ts_worker};
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, ErrorClass};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

const IMAGE_WORKERS: usize = 2;
const IMAGE_QUEUE_CAP: usize = 32;
const IMAGE_JOB_TIMEOUT_MS: i64 = 30_000;
const IMAGE_WORKER_IDLE_MS: i64 = 60_000;

/// A desktop capture's raw 32-bit pixels, as [`ImageWorkerPool::fit_pixels`] takes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelImage {
    pub width: i64,
    pub height: i64,
    pub pixels: Bytes,
    pub format: DesktopPixelFormat,
}

/// What a worker is asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageJob {
    Thumbnail { image: Bytes, width: i64 },
    Fit { png: Bytes, max_base64_chars: i64 },
    FitPixels { image: PixelImage, max_long_edge: i64, max_base64_chars: i64 },
}

/// What it answers: `Fit` for both `Fit` and `FitPixels` jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageResult {
    Thumbnail { data: Bytes },
    Fit(FittedScreenshot),
}

/// Main thread → worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageWorkerRequest {
    pub id: i64,
    pub job: ImageJob,
}

/// Worker → main thread: the result, or the error's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageWorkerReply {
    pub id: i64,
    pub result: Result<ImageResult, String>,
}

/// The queue is full: try again shortly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImagePoolBusyError;
impl ErrorClass for ImagePoolBusyError {
    fn name(&self) -> Cow<'static, str> {
        "ImagePoolBusyError".into()
    }
    fn message(&self) -> String {
        "The device image workers are busy.".into()
    }
}

/// One of the pool's threads.
pub type ImageWorker = Worker<ImageWorkerRequest, ImageWorkerReply>;

/// A replacement of the workers' `postMessage`: gets the worker and the request, and sends it with `worker.post_message` when (and
/// if) it wants.
pub type PostMessageFn = Rc<dyn Fn(ImageWorker, ImageWorkerRequest)>;

type Waiter = Deferred<rt::Result<ImageResult>>;

struct Job {
    job: ImageJob,
    key: Option<String>,
    waiters: Vec<Waiter>,
}

/// The job a worker is on: its id and who waits for it.
struct RunningJob {
    id: i64,
    waiters: Vec<Waiter>,
}

struct Slot {
    worker: ImageWorker,
    job: RefCell<Option<RunningJob>>,
    timer: RefCell<Option<Timer>>,
    idle_timer: RefCell<Option<Timer>>,
}
impl Slot {
    fn clear(timer: &RefCell<Option<Timer>>) {
        if let Some(timer) = timer.take() {
            timer.clear();
        }
    }
}

/// The pool. [`device_images`] is the daemon's one.
pub struct ImageWorkerPool {
    slots: RefCell<Vec<Rc<Slot>>>,
    queue: RefCell<VecDeque<Job>>,
    next_id: Cell<i64>,
    closed: Cell<bool>,
    /// Every request goes out through it when set ([`Self::mock_post_message`]).
    post_message: RefCell<Option<PostMessageFn>>,
}
impl ImageWorkerPool {
    /// A pool without workers yet: they start on demand.
    pub fn new() -> Rc<Self> {
        Rc::new(Self { slots: RefCell::default(), queue: RefCell::default(), next_id: Cell::new(1), closed: Cell::new(false), post_message: RefCell::default() })
    }

    /// `t.mock.method(Worker.prototype, "postMessage", f)`, for tests: this pool's requests go to `f` instead of their worker.
    /// `None` restores the real one.
    pub fn mock_post_message(&self, f: Option<PostMessageFn>) {
        *self.post_message.borrow_mut() = f;
    }

    /// A PNG (a JPEG passes through) as a JPEG at most `width` px wide; `key` (the lease) coalesces queued frames.
    pub async fn thumbnail(self: &Rc<Self>, key: &str, image: Bytes, width: i64) -> rt::Result<Bytes> {
        if image.starts_with(&[0xff, 0xd8]) {
            return Ok(image);
        }
        match self.run(ImageJob::Thumbnail { image, width }, Some(key)).await? {
            ImageResult::Thumbnail { data } => Ok(data),
            ImageResult::Fit(_) => Err(another_job()),
        }
    }

    /// `fit_screenshot` in a worker: the PNG when it fits, else a JPEG scaled until it does.
    pub async fn fit(self: &Rc<Self>, png: Bytes, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
        self.fitted(ImageJob::Fit { png, max_base64_chars }).await
    }

    /// A desktop capture's raw 32-bit pixels converted to RGB (`pixels_to_rgb`) and `fit_rgb_screenshot` in a worker: scaled to
    /// `max_long_edge`, as PNG when it fits, else a JPEG scaled until it does. The pixels are handed over, not copied.
    pub async fn fit_pixels(self: &Rc<Self>, image: PixelImage, max_long_edge: i64, max_base64_chars: i64) -> rt::Result<FittedScreenshot> {
        self.fitted(ImageJob::FitPixels { image, max_long_edge, max_base64_chars }).await
    }

    async fn fitted(self: &Rc<Self>, job: ImageJob) -> rt::Result<FittedScreenshot> {
        match self.run(job, None).await? {
            ImageResult::Fit(fitted) => Ok(fitted),
            ImageResult::Thumbnail { .. } => Err(another_job()),
        }
    }

    /// End every worker; queued and running jobs fail. A later job starts the pool again.
    pub async fn close(self: &Rc<Self>) {
        self.closed.set(true);
        for job in self.queue.take() {
            for waiter in job.waiters {
                waiter.reject(stopped());
            }
        }
        let slots = self.slots.borrow().clone();
        rt::promise::all_settled(slots.into_iter().map(|slot| self.clone().retire(slot, Some(stopped())))).await;
        self.closed.set(false);
    }

    async fn run(self: &Rc<Self>, job: ImageJob, key: Option<&str>) -> rt::Result<ImageResult> {
        let waiter = Waiter::new();
        let result = waiter.promise();
        self.enqueue(job, key, waiter);
        result.await
    }

    fn enqueue(self: &Rc<Self>, job: ImageJob, key: Option<&str>, waiter: Waiter) {
        {
            let mut queue = self.queue.borrow_mut();
            if let Some(stale) = queue.iter_mut().find(|entry| key.is_some() && entry.key.as_deref() == key) {
                // The queued frame is stale: the newer one is encoded instead, for both callers.
                stale.job = job;
                stale.waiters.push(waiter);
                return;
            }
            if queue.len() >= IMAGE_QUEUE_CAP {
                waiter.reject(ImagePoolBusyError.into());
                return;
            }
            // Agent screenshots go ahead of thumbnails (after earlier screenshots).
            let at = if key.is_none() { queue.iter().position(|queued| queued.key.is_some()) } else { None };
            let at = at.unwrap_or(queue.len());
            queue.insert(at, Job { job, key: key.map(str::to_owned), waiters: vec![waiter] });
        }
        self.pump();
    }

    fn pump(self: &Rc<Self>) {
        while !self.queue.borrow().is_empty() {
            let free = self.slots.borrow().iter().find(|slot| slot.job.borrow().is_none()).cloned();
            let slot = match free {
                Some(slot) => slot,
                None if self.slots.borrow().len() < IMAGE_WORKERS => self.spawn(),
                None => return,
            };
            let Some(job) = self.queue.borrow_mut().pop_front() else { return };
            self.dispatch(&slot, job);
        }
    }

    fn spawn(self: &Rc<Self>) -> Rc<Slot> {
        let slot = Rc::new(Slot { worker: start_ts_worker(image_worker), job: RefCell::default(), timer: RefCell::default(), idle_timer: RefCell::default() });
        let worker = &slot.worker;
        worker.unref();
        let owner = (Rc::downgrade(self), Rc::downgrade(&slot));
        let owner = move || Some((owner.0.upgrade()?, owner.1.upgrade()?));
        worker.message().on({
            let owner = owner.clone();
            move |reply| {
                if let Some((pool, slot)) = owner() {
                    pool.answered(&slot, reply);
                }
            }
        });
        worker.error().on({
            let owner = owner.clone();
            move |error| {
                if let Some((pool, slot)) = owner() {
                    rt::spawn(pool.retire(slot, Some(Error::new(format!("The device image worker failed: {}", error.message()))))).detach();
                }
            }
        });
        worker.exit().on(move |code| {
            if let Some((pool, slot)) = owner() {
                rt::spawn(pool.retire(slot, Some(Error::new(format!("The device image worker stopped (exit {code})."))))).detach();
            }
        });
        self.slots.borrow_mut().push(slot.clone());
        slot
    }

    fn dispatch(self: &Rc<Self>, slot: &Rc<Slot>, job: Job) {
        Slot::clear(&slot.idle_timer);
        let id = self.next_id.replace(self.next_id.get() + 1);
        slot.job.replace(Some(RunningJob { id, waiters: job.waiters }));
        // A job in flight keeps the process alive until it answers (an idle worker never does).
        slot.worker.ref_();
        let error = Error::new(format!("The device image took longer than {} s to encode.", IMAGE_JOB_TIMEOUT_MS / 1000));
        slot.timer.replace(Some(self.retire_after(IMAGE_JOB_TIMEOUT_MS, slot, Some(error))));
        let request = ImageWorkerRequest { id, job: job.job };
        let mock = self.post_message.borrow().clone();
        match mock {
            Some(post) => post(slot.worker.clone(), request),
            None => slot.worker.post_message(request),
        }
    }

    fn retire_after(self: &Rc<Self>, ms: i64, slot: &Rc<Slot>, error: Option<Error>) -> Timer {
        let owner = (Rc::downgrade(self), Rc::downgrade(slot));
        let timer = set_timeout(ms, move || {
            if let (Some(pool), Some(slot)) = (owner.0.upgrade(), owner.1.upgrade()) {
                rt::spawn(pool.retire(slot, error)).detach();
            }
        });
        timer.unref()
    }

    fn answered(self: &Rc<Self>, slot: &Rc<Slot>, reply: &ImageWorkerReply) {
        let Some(job) = slot.job.borrow_mut().take_if(|job| job.id == reply.id) else { return };
        Slot::clear(&slot.timer);
        slot.worker.unref();
        for waiter in job.waiters {
            waiter.resolve(reply.result.clone().map_err(Error::new));
        }
        if !self.queue.borrow().is_empty() {
            self.pump();
            return;
        }
        slot.idle_timer.replace(Some(self.retire_after(IMAGE_WORKER_IDLE_MS, slot, None)));
    }

    /// Take a worker out (crashed, timed out, idle or closing): its job fails with `error`; queued jobs move on.
    async fn retire(self: Rc<Self>, slot: Rc<Slot>, error: Option<Error>) {
        let at = self.slots.borrow().iter().position(|entry| Rc::ptr_eq(entry, &slot));
        let Some(at) = at else { return };
        self.slots.borrow_mut().remove(at);
        Slot::clear(&slot.timer);
        Slot::clear(&slot.idle_timer);
        if let Some(job) = slot.job.take() {
            let error = error.unwrap_or_else(|| Error::new("The device image worker stopped."));
            for waiter in job.waiters {
                waiter.reject(error.clone());
            }
        }
        slot.worker.terminate().await;
        if !self.closed.get() {
            self.pump();
        }
    }
}

fn another_job() -> Error {
    Error::new("The image worker answered another job.")
}
fn stopped() -> Error {
    Error::new("The device image workers stopped.")
}

thread_local!(static DEVICE_IMAGES: Rc<ImageWorkerPool> = ImageWorkerPool::new());

/// `deviceImages`: the daemon's one image pool (thumbnails and agent screenshots share its workers). The same object for the whole
/// thread.
pub fn device_images() -> Rc<ImageWorkerPool> {
    DEVICE_IMAGES.with(Rc::clone)
}
