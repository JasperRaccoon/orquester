//! Port of apps/daemon/src/desktops/screenshots.ts
//!
//! Automation screenshots kept per desktop: the last `DESKTOP_SCREENSHOTS_KEPT` of each under `desktop_screenshots_dir` (0700) as
//! `<screenshotId>.<png|jpg>` with its facts in `<screenshotId>.json` (0600 both), so a chat row's thumbnail loads and an action
//! naming the screenshot maps its coordinates through the scale and origin it was taken with. A VM desktop's are kept here too. They
//! outlive a stop (the desktop's runtime dir does not) and go when the desktop closes. Ids are generated here and checked on every
//! read: a request can never name a path.
use bytes::Bytes;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DESKTOP_SCREENSHOTS_KEPT, DesktopPoint, DesktopScreenshotMimeType, DesktopSize};
use orq_config_3::config_pkg::desktop_screenshots_dir;
use rt::console::Logger;
use rt::fs::{self, MkdirOptions, RmOptions, WriteFileOptions};
use rt::path::join;
use rt::{Promise, re};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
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

/// A desktop or screenshot id: safe as one path segment.
fn is_id(id: &str) -> bool {
    re!(r"^[A-Za-z0-9_-]{1,64}$").test(id)
}

/// A new screenshot id that sorts in creation order: a millisecond stamp, then this process's counter, then random. File mtimes come
/// from the kernel's coarse clock, so screenshots taken a few milliseconds apart share one, and a restart must still find which is
/// oldest ([`list_ids`]).
fn new_screenshot_id() -> String {
    thread_local!(static ID_SEQUENCE: Cell<i64> = const { Cell::new(0) });
    let sequence = (ID_SEQUENCE.get() + 1) % 36_i64.pow(4);
    ID_SEQUENCE.set(sequence);
    let base36 = |n: i64, width| rt::str16::pad_start(&rt::num::to_string_radix(n as f64, 36), width, "0");
    let random = rt::crypto::random_uuid().replace('-', "");
    format!("{}{}{}", base36(rt::time::now_ms(), 10), base36(sequence, 4), rt::str16::slice(&random, 0, 6))
}

/// One desktop's kept facts, by screenshot id.
type KeptScreenshots = Rc<RefCell<IndexMap<String, DesktopScreenshotMeta>>>;

/// The kept screenshots of every desktop.
pub struct DesktopScreenshotStore {
    base_dir: String,
    logger: Rc<dyn Logger>,
    /// Per desktop, the kept screenshots' facts, oldest first (this process's; a restart reads the directory). The inner map is
    /// shared with the write that may still drop from it.
    kept: RefCell<IndexMap<String, KeptScreenshots>>,
    /// Per desktop, the ids on disk once listed (oldest first), so the cap also covers an earlier run's.
    on_disk: RefCell<IndexMap<String, Rc<RefCell<Vec<String>>>>>,
    /// The last write: the next one runs after it, however it ended.
    writes: RefCell<Promise<rt::Result<()>>>,
}
impl DesktopScreenshotStore {
    /// `logger` (its `warn`) defaults to the console.
    pub fn new(base_dir: &str, logger: Option<Rc<dyn Logger>>) -> Rc<Self> {
        Rc::new(Self {
            base_dir: base_dir.into(),
            logger: logger.unwrap_or_else(rt::console::console),
            kept: RefCell::default(),
            on_disk: RefCell::default(),
            writes: RefCell::new(Promise::resolved(Ok(()))),
        })
    }

    /// Keep one screenshot; resolves its id once written. Its facts are kept in memory at once, so an action can name it even when
    /// the disk write failed (the thumbnail then does not load). A write once queued runs even when this future is dropped.
    pub async fn save(self: &Rc<Self>, desktop_id: &str, image: DesktopScreenshotImage, meta: DesktopScreenshotFacts) -> rt::Result<String> {
        if !is_id(desktop_id) {
            return Err(rt::Error::new("Not a desktop id."));
        }
        let id = new_screenshot_id();
        let DesktopScreenshotFacts { width, height, scale, origin, display } = meta;
        let facts = DesktopScreenshotMeta { mime_type: image.mime_type, width, height, scale, origin, display };
        let kept = self.kept.borrow_mut().entry(desktop_id.into()).or_default().clone();
        {
            let mut kept = kept.borrow_mut();
            kept.insert(id.clone(), facts.clone());
            while kept.len() > DESKTOP_SCREENSHOTS_KEPT {
                kept.shift_remove_index(0);
            }
        }
        let (this, desktop, shot) = (self.clone(), desktop_id.to_owned(), id.clone());
        self.queue(async move { this.write(&desktop, &shot, image, &facts, &kept).await }).await?;
        Ok(id)
    }

    /// Run a write after the ones before it.
    fn queue(&self, run: impl Future<Output = rt::Result<()>> + 'static) -> Promise<rt::Result<()>> {
        let before = self.writes.borrow().clone();
        let result = rt::spawn(async move {
            let _ = before.await;
            run.await
        });
        *self.writes.borrow_mut() = result.clone();
        result
    }

    async fn write(&self, desktop_id: &str, id: &str, image: DesktopScreenshotImage, facts: &DesktopScreenshotMeta, kept: &KeptScreenshots) -> rt::Result<()> {
        let dir = desktop_screenshots_dir(&self.base_dir, desktop_id);
        let written = async {
            fs::mkdir(&dir, MkdirOptions { recursive: true, mode: 0o700 }).await?;
            let private = || WriteFileOptions { mode: 0o600, ..Default::default() };
            fs::write_file_with(&join(&[&dir, &format!("{id}.{}", extension(image.mime_type))]), &image.data, private()).await?;
            fs::write_file_with(&join(&[&dir, &format!("{id}.json")]), rt::json::stringify(facts), private()).await
        };
        if let Err(error) = written.await {
            self.logger.warn(&format!("[desktops] could not keep a screenshot {}", error.message()));
            return Ok(());
        }
        let listed = self.on_disk.borrow().get(desktop_id).cloned();
        let ids = match listed {
            Some(ids) => ids,
            None => Rc::new(RefCell::new(list_ids(&dir).await)),
        };
        if !ids.borrow().iter().any(|known| known == id) {
            ids.borrow_mut().push(id.into());
        }
        while ids.borrow().len() > DESKTOP_SCREENSHOTS_KEPT {
            let old = ids.borrow_mut().remove(0);
            kept.borrow_mut().shift_remove(&old);
            let files = ["png", "jpg", "json"].map(|ext| join(&[&dir, &format!("{old}.{ext}")]));
            rt::promise::all(files.map(|file| async move { fs::rm(&file, RmOptions::FORCE).await })).await?;
        }
        self.on_disk.borrow_mut().insert(desktop_id.into(), ids);
        Ok(())
    }

    /// A kept screenshot's facts, or `None`.
    pub async fn meta(&self, desktop_id: &str, screenshot_id: &str) -> Option<DesktopScreenshotMeta> {
        if !is_id(desktop_id) || !is_id(screenshot_id) {
            return None;
        }
        let known = self.kept.borrow().get(desktop_id).and_then(|kept| kept.borrow().get(screenshot_id).cloned());
        if known.is_some() {
            return known;
        }
        let file = join(&[&desktop_screenshots_dir(&self.base_dir, desktop_id), &format!("{screenshot_id}.json")]);
        parse_meta(&fs::read_file_to_string(&file).await.ok()?)
    }

    /// A kept screenshot's bytes and type, or `None`.
    pub async fn read(&self, desktop_id: &str, screenshot_id: &str) -> Option<DesktopScreenshotImage> {
        if !is_id(desktop_id) || !is_id(screenshot_id) {
            return None;
        }
        let dir = desktop_screenshots_dir(&self.base_dir, desktop_id);
        for mime_type in DesktopScreenshotMimeType::ALL.iter().copied() {
            if let Ok(data) = fs::read_file(&join(&[&dir, &format!("{screenshot_id}.{}", extension(mime_type))])).await {
                return Some(DesktopScreenshotImage { mime_type, data: data.into() });
            }
        }
        None
    }

    /// The desktop closed: its screenshots go (after any write still running). Runs to its end even when this future is dropped.
    pub async fn remove(self: &Rc<Self>, desktop_id: &str) {
        self.kept.borrow_mut().shift_remove(desktop_id);
        self.on_disk.borrow_mut().shift_remove(desktop_id);
        if !is_id(desktop_id) {
            return;
        }
        let dir = desktop_screenshots_dir(&self.base_dir, desktop_id);
        let removed = self.queue(async move {
            let _ = fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await;
            Ok(())
        });
        let _ = removed.await;
    }
}

/// The ids on disk, oldest first: by mtime, and by id among equal mtimes ([`new_screenshot_id`]).
pub async fn list_ids(dir: &str) -> Vec<String> {
    let names = fs::readdir(dir).await.unwrap_or_default();
    let shots = names.into_iter().filter(|name| re!(r"^[A-Za-z0-9_-]{1,64}\.(png|jpg)$").test(name)).map(|name| {
        let file = join(&[dir, &name]);
        async move {
            let at = fs::stat(&file).await.map_or(0.0, |stat| stat.mtime_ms());
            (at, re!(r"\.(png|jpg)$").replace(&name, ""))
        }
    });
    let mut shots: Vec<(f64, String)> = rt::promise::all_settled(shots.collect::<Vec<_>>()).await;
    shots.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal).then_with(|| rt::str16::compare(&a.1, &b.1)));
    shots.into_iter().map(|(_, id)| id).collect()
}

/// A facts file as written by [`DesktopScreenshotStore::save`], or `None` (another version's, or damaged).
fn parse_meta(text: &str) -> Option<DesktopScreenshotMeta> {
    let value = rt::json::parse(text).ok()?;
    let number = |of: &Value, key: &str| of.get(key)?.as_f64().filter(|n| n.is_finite());
    let whole = |of: &Value, key: &str| number(of, key).map(rt::num::round_i64);
    let (origin, display) = (value.get("origin")?, value.get("display")?);
    Some(DesktopScreenshotMeta {
        mime_type: DesktopScreenshotMimeType::from_name(value.get("mimeType")?.as_str()?)?,
        width: whole(&value, "width")?,
        height: whole(&value, "height")?,
        scale: number(&value, "scale").filter(|scale| *scale > 0.0)?,
        origin: DesktopPoint { x: whole(origin, "x")?, y: whole(origin, "y")? },
        display: DesktopSize { width: whole(display, "width")?, height: whole(display, "height")? },
    })
}

#[cfg(test)]
#[path = "screenshots_test.rs"]
mod screenshots_test;
