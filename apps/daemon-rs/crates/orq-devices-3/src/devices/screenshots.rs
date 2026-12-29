//! Port of apps/daemon/src/devices/screenshots.ts: screenshots kept for chat rows: the last
//! [`SCREENSHOTS_PER_LEASE`] of each lease under `device_screenshots_dir` as `<leaseId>/<screenshotId>.<png|jpg>`, with a `thread` file
//! naming the chat, so a `deviceRef` thumbnail still loads after its lease ended and everything of a chat goes when the chat closes.
//! Ids are generated here and checked on every read: a request can never name a path.
use bytes::Bytes;
use indexmap::IndexMap;
use orq_desktops_automation_1::desktops::screenshots::list_ids;
use orq_devices_1::devices::host::DeviceImageMimeType;
use rt::Promise;
use rt::console::Logger;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::path::join;
use rt::promise::enqueue_on;
use std::cell::RefCell;
use std::rc::Rc;

const SCREENSHOTS_PER_LEASE: usize = 20;

/// Each image type's file extension, in the order `read` tries them.
const EXTENSIONS: [(DeviceImageMimeType, &str); 2] = [(DeviceImageMimeType::Png, "png"), (DeviceImageMimeType::Jpeg, "jpg")];

const fn extension(mime_type: DeviceImageMimeType) -> &'static str {
    match mime_type {
        DeviceImageMimeType::Png => "png",
        DeviceImageMimeType::Jpeg => "jpg",
    }
}
fn is_lease_id(id: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9_-]{1,128}$").test(id)
}
fn is_shot_id(id: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9_-]{1,64}$").test(id)
}

/// A screenshot's type and bytes, as saved and as read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceScreenshotImage {
    pub mime_type: DeviceImageMimeType,
    pub data: Bytes,
}

/// The kept screenshots. Shared as `Rc<DeviceScreenshots>`.
pub struct DeviceScreenshots {
    dir: String,
    logger: Rc<dyn Logger>,
    /// Per lease, the kept ids, oldest first (this process's; a restart reads the directory).
    kept: RefCell<IndexMap<String, Vec<String>>>,
    /// The last queued write: they run one at a time.
    writes: RefCell<Promise<()>>,
}
impl DeviceScreenshots {
    /// `logger`: `console` when `None`; only `warn` is used.
    pub fn new(dir: impl Into<String>, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self { dir: dir.into(), logger: logger.unwrap_or_else(rt::console::console), kept: RefCell::default(), writes: RefCell::new(Promise::resolved(())) })
    }

    /// Keep one screenshot; resolves its id (`None` when it could not be written). A queued write runs even when the future is
    /// dropped.
    pub async fn save(self: &Rc<Self>, thread_id: &str, lease_id: &str, image: DeviceScreenshotImage) -> rt::Result<Option<String>> {
        if !is_lease_id(lease_id) {
            return Ok(None);
        }
        let id: String = rt::crypto::random_uuid().replace('-', "").chars().take(20).collect();
        let this = self.clone();
        let (thread_id, lease_id) = (thread_id.to_owned(), lease_id.to_owned());
        enqueue_on(&self.writes, async move { this.keep(thread_id, lease_id, id, image).await }).await
    }

    /// A kept screenshot's bytes and type, or `None`.
    pub async fn read(&self, lease_id: &str, screenshot_id: &str) -> Option<DeviceScreenshotImage> {
        if !is_lease_id(lease_id) || !is_shot_id(screenshot_id) {
            return None;
        }
        for (mime_type, ext) in EXTENSIONS {
            // Not there: try the other type.
            if let Ok(data) = fs::read_file(&join(&[&self.dir, lease_id, &format!("{screenshot_id}.{ext}")])).await {
                return Some(DeviceScreenshotImage { mime_type, data: data.into() });
            }
        }
        None
    }

    /// The chat closed: every screenshot of its leases goes (after any write still running). Never fails, and runs to its end even
    /// when this future is dropped.
    pub async fn forget_thread(self: &Rc<Self>, thread_id: &str) {
        let thread_id = thread_id.to_owned();
        self.forget(move |owner| owner == thread_id).await;
    }

    /// The screenshots of every chat `thread_exists` denies go: what an earlier daemon left of chats that closed.
    pub async fn forget_missing_threads(self: &Rc<Self>, thread_exists: Rc<dyn Fn(&str) -> bool>) {
        self.forget(move |owner| !thread_exists(owner)).await;
    }

    /// Queued: the directory of every lease whose chat is `gone` is removed.
    async fn forget(self: &Rc<Self>, gone: impl Fn(&str) -> bool + 'static) {
        let (this, before) = (self.clone(), self.writes.borrow().clone());
        let removed = rt::spawn(async move {
            before.await;
            this.remove_threads(gone).await;
        });
        self.writes.replace(removed.clone());
        removed.await;
    }

    async fn remove_threads(&self, gone: impl Fn(&str) -> bool) {
        let Ok(leases) = fs::readdir(&self.dir).await else { return };
        for lease_id in leases {
            if !is_lease_id(&lease_id) {
                continue;
            }
            let owner = fs::read_file_to_string(&join(&[&self.dir, &lease_id, "thread"])).await.ok();
            if !owner.is_some_and(|owner| gone(&owner)) {
                continue;
            }
            self.kept.borrow_mut().shift_remove(&lease_id);
            fs::rm(&join(&[&self.dir, &lease_id]), RmOptions::RECURSIVE_FORCE).await.ok();
        }
    }

    /// One queued write: the image and its lease's `thread` file, then the oldest images over the limit go.
    async fn keep(&self, thread_id: String, lease_id: String, id: String, image: DeviceScreenshotImage) -> rt::Result<Option<String>> {
        let lease_dir = join(&[&self.dir, &lease_id]);
        let written = async {
            fs::mkdir(&lease_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
            fs::write_file_with(&join(&[&lease_dir, "thread"]), &thread_id, WriteFileOptions::new().mode(0o600)).await?;
            let file = join(&[&lease_dir, &format!("{id}.{}", extension(image.mime_type))]);
            fs::write_file_with(&file, &image.data, WriteFileOptions::new().mode(0o600)).await
        };
        if let Err(error) = written.await {
            self.logger.warn(&format!("[devices] could not keep a screenshot {}", error.message()));
            return Ok(None);
        }
        let known = self.kept.borrow().get(&lease_id).cloned();
        let cached = known.is_some();
        let mut ids = match known {
            Some(ids) => ids,
            None => list_ids(&lease_dir).await,
        };
        if !ids.contains(&id) {
            ids.push(id.clone());
        }
        while ids.len() > SCREENSHOTS_PER_LEASE {
            let old = ids.remove(0);
            if cached {
                // Out of the list even when its removal fails: the next save does not trip over it again.
                self.kept.borrow_mut().insert(lease_id.clone(), ids.clone());
            }
            rt::promise::all(EXTENSIONS.map(|(_, ext)| {
                let file = join(&[&lease_dir, &format!("{old}.{ext}")]);
                async move { fs::rm(&file, RmOptions::FORCE).await }
            }))
            .await?;
        }
        self.kept.borrow_mut().insert(lease_id, ids);
        Ok(Some(id))
    }
}
