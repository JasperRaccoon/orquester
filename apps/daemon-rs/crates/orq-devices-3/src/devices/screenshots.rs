//! Port of apps/daemon/src/devices/screenshots.ts: screenshots kept for chat rows (devices spec §9): the last
//! [`SCREENSHOTS_PER_LEASE`] of each lease under `device_screenshots_dir` as `<leaseId>/<screenshotId>.<png|jpg>`, with a `thread` file
//! naming the chat, so a `deviceRef` thumbnail still loads after its lease ended and everything of a chat goes when the chat closes.
//! Ids are generated here and checked on every read: a request can never name a path.
use bytes::Bytes;
use indexmap::IndexMap;
use orq_devices_1::devices::host::DeviceImageMimeType;
use rt::Promise;
use rt::console::Logger;
use std::cell::RefCell;
use std::rc::Rc;

const SCREENSHOTS_PER_LEASE: usize = 20;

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
        todo!()
    }

    /// A kept screenshot's bytes and type, or `None`.
    pub async fn read(&self, lease_id: &str, screenshot_id: &str) -> Option<DeviceScreenshotImage> {
        todo!()
    }

    /// The chat closed: every screenshot of its leases goes. Never fails.
    pub async fn forget_thread(&self, thread_id: &str) {
        todo!()
    }
}
