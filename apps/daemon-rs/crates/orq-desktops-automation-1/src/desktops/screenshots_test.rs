//! Port of apps/daemon/src/desktops/screenshots.test.ts
use super::*;
use rt::testing::temp_dir;

const META: DesktopScreenshotFacts = DesktopScreenshotFacts {
    width: 640,
    height: 400,
    scale: 2.0,
    origin: DesktopPoint { x: 0, y: 0 },
    display: DesktopSize { width: 1280, height: 800 },
};

fn image(mime_type: DesktopScreenshotMimeType, data: &str) -> DesktopScreenshotImage {
    DesktopScreenshotImage { mime_type, data: data.to_owned().into() }
}

/// the newest 50 screenshots of a desktop are kept (0700 dir, 0600 files), their facts outlive a restart, and all go with the desktop
#[rt::test]
async fn the_newest_50_screenshots_are_kept_and_go_with_the_desktop() {
    use DesktopScreenshotMimeType::{Jpeg, Png};
    let appdir = temp_dir("orq-desktop-shots-");
    let store = DesktopScreenshotStore::new(&appdir, Some(rt::console::silent()));
    let mut ids = Vec::new();
    for i in 0..=DESKTOP_SCREENSHOTS_KEPT {
        ids.push(store.save("d1", image(if i == 0 { Jpeg } else { Png }, &format!("shot {i}")), META).await.unwrap());
    }
    let last = ids.last().unwrap();
    let dir = desktop_screenshots_dir(&appdir, "d1");
    assert_eq!(fs::readdir(&dir).await.unwrap().len(), DESKTOP_SCREENSHOTS_KEPT * 2, "an image and its facts each");
    assert_eq!(fs::stat(&dir).await.unwrap().mode & 0o777, 0o700);
    assert_eq!(fs::stat(&join(&[&dir, &format!("{}.png", ids[1])])).await.unwrap().mode & 0o777, 0o600);
    assert_eq!(store.read("d1", &ids[0]).await, None, "the oldest went");
    assert_eq!(store.meta("d1", &ids[0]).await, None);
    assert_eq!(store.read("d1", last).await, Some(image(Png, &format!("shot {DESKTOP_SCREENSHOTS_KEPT}"))));
    assert_eq!(store.read("d1", "../d1").await, None, "ids are the store's own");

    let restarted = DesktopScreenshotStore::new(&appdir, Some(rt::console::silent()));
    let DesktopScreenshotFacts { width, height, scale, origin, display } = META;
    let facts = DesktopScreenshotMeta { mime_type: Png, width, height, scale, origin, display };
    assert_eq!(restarted.meta("d1", &ids[1]).await, Some(facts));
    // Its cap covers what an earlier run kept.
    restarted.save("d1", image(Png, "after"), META).await.unwrap();
    assert_eq!(restarted.read("d1", &ids[1]).await, None);

    restarted.remove("d1").await;
    assert!(fs::stat(&dir).await.is_err());
    assert_eq!(restarted.meta("d1", last).await, None);
}
