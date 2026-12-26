//! Port of apps/daemon/src/desktops/screenshots.ts
//!
//! Automation screenshots kept per desktop: the last `DESKTOP_SCREENSHOTS_KEPT` of each under `desktop_screenshots_dir` (0700) as
//! `<screenshotId>.<png|jpg>` with its facts in `<screenshotId>.json` (0600 both), so a chat row's thumbnail loads and an action
//! naming the screenshot maps its coordinates through the scale and origin it was taken with. A VM desktop's are kept here too. They
//! outlive a stop (the desktop's runtime dir does not) and go when the desktop closes. Ids are generated here and checked on every
//! read: a request can never name a path.
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DesktopPoint, DesktopScreenshotMimeType, DesktopSize};
use rt::Promise;
use rt::console::Logger;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;

/// What an action needs to know about a screenshot it names (the facts file).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopScreenshotMeta {
    pub mime_type: DesktopScreenshotMimeType,
    /// The image's size.
    #[serde(with = "rt::serde_ext::int")]
    pub width: i64,
    #[serde(with = "rt::serde_ext::int")]
    pub height: i64,
    /// Display pixels per image pixel.
    pub scale: f64,
    /// The image's top-left in display pixels.
    pub origin: DesktopPoint,
    /// The display size when it was taken.
    pub display: DesktopSize,
}

/// TS `Omit<DesktopScreenshotMeta, "mimeType">`: what [`DesktopScreenshotStore::save`] is told besides the image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopScreenshotFacts {
    pub width: i64,
    pub height: i64,
    pub scale: f64,
    pub origin: DesktopPoint,
    pub display: DesktopSize,
}

/// TS `{ mimeType, data }`: a screenshot's bytes and type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopScreenshotImage {
    pub mime_type: DesktopScreenshotMimeType,
    pub data: Bytes,
}

/// `EXTENSIONS[mimeType]`; reads try the types in `ALL`'s order.
fn extension(mime_type: DesktopScreenshotMimeType) -> &'static str {
    match mime_type {
        DesktopScreenshotMimeType::Png => "png",
        DesktopScreenshotMimeType::Jpeg => "jpg",
    }
}

/// The kept screenshots of every desktop.
pub struct DesktopScreenshotStore {
    base_dir: String,
    logger: Rc<dyn Logger>,
    /// Per desktop, the kept screenshots' facts, oldest first (this process's; a restart reads the directory). The inner map is
    /// shared with the write that may still drop from it.
    kept: RefCell<IndexMap<String, Rc<RefCell<IndexMap<String, DesktopScreenshotMeta>>>>>,
    /// Per desktop, the ids on disk once listed (oldest first), so the cap also covers an earlier run's.
    on_disk: RefCell<IndexMap<String, Vec<String>>>,
    /// The last write: the next one runs after it.
    writes: RefCell<Promise<()>>,
}
impl DesktopScreenshotStore {
    /// `logger` (its `warn`) defaults to the console.
    pub fn new(base_dir: &str, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self {
            base_dir: base_dir.into(),
            logger: logger.unwrap_or_else(rt::console::console),
            kept: RefCell::default(),
            on_disk: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
        })
    }

    /// Keep one screenshot; resolves its id once written. Its facts are kept in memory at once, so an action can name it even when
    /// the disk write failed (the thumbnail then does not load). A write once queued runs even when this future is dropped.
    pub async fn save(self: &Rc<Self>, desktop_id: &str, image: DesktopScreenshotImage, meta: DesktopScreenshotFacts) -> rt::Result<String> {
        todo!()
    }

    /// A kept screenshot's facts, or `None`.
    pub async fn meta(&self, desktop_id: &str, screenshot_id: &str) -> Option<DesktopScreenshotMeta> {
        todo!()
    }

    /// A kept screenshot's bytes and type, or `None`.
    pub async fn read(&self, desktop_id: &str, screenshot_id: &str) -> Option<DesktopScreenshotImage> {
        todo!()
    }

    /// The desktop closed: its screenshots go (after any write still running). Runs to its end even when this future is dropped.
    pub async fn remove(self: &Rc<Self>, desktop_id: &str) {
        todo!()
    }
}
