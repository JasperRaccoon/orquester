//! `page.screenshot`, from `api/Page.ts` and `cdp/Page.ts`.
use crate::errors::ensure;
use crate::page::{CdpPage, Page};
use crate::value::{defined, text_or_empty};
use rt::json::number;
use rt::num::{max, min, round};
use rt::Result;
use serde_json::{Value, json};
use std::rc::Rc;

/// `ScreenshotOptions.type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
}
impl ImageFormat {
    fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
        }
    }
}
/// `ScreenshotClip`: the part of the page to take, in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScreenshotClip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// 1 by default.
    pub scale: Option<f64>,
}
/// `ScreenshotOptions`; how it is encoded is the method's name.
#[derive(Clone, Debug, Default)]
pub struct ScreenshotOptions {
    /// By default what `path` ends in, or PNG.
    pub image_type: Option<ImageFormat>,
    /// 0 to 100; not for PNG.
    pub quality: Option<f64>,
    pub clip: Option<ScreenshotClip>,
    /// True by default with a `clip`, false without one.
    pub capture_beyond_viewport: Option<bool>,
    /// Where `screenshot` writes the image too.
    pub path: Option<String>,
}

pub(crate) async fn take(page: Rc<CdpPage>, options: ScreenshotOptions) -> Result<String> {
    // One at a time in the browser, and no page of the same context opens or closes meanwhile.
    let _turn = page.cdp_browser().screenshots.acquire(None).await;
    let _guard = page.browser_context().start_screenshot().await;
    let by_name = || match options.path.as_ref()?.rsplit('.').next()?.to_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpeg" | "jpg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::Webp),
        _ => None,
    };
    let given = options.image_type.or_else(by_name);
    if let Some(q) = options.quality {
        ensure((0.0..=100.0).contains(&q) || q.is_nan(), || format!("Expected 'quality' ({}) to be between 0 and 100, inclusive.", rt::num::to_string(q)))?;
        ensure(given.is_some_and(|t| t != ImageFormat::Png), || format!("{} screenshots do not support 'quality'.", given.unwrap_or(ImageFormat::Png).name()))?;
    }
    if let Some(c) = &options.clip {
        ensure(!(c.width <= 0.0), || "'width' in 'clip' must be positive.".into())?;
        ensure(!(c.height <= 0.0), || "'height' in 'clip' must be positive.".into())?;
    }
    let capture_beyond_viewport = options.clip.is_some() && options.capture_beyond_viewport.unwrap_or(true);
    let kind = given.unwrap_or(ImageFormat::Png);
    capture(&page, &options, kind, capture_beyond_viewport).await
}
async fn capture(page: &Rc<CdpPage>, options: &ScreenshotOptions, kind: ImageFormat, capture_beyond_viewport: bool) -> Result<String> {
    let mut clip = options.clip.map(|c| {
        let (x, y) = (round(c.x), round(c.y));
        ScreenshotClip { x, y, width: round(c.width + c.x - x), height: round(c.height + c.y - y), scale: c.scale }
    });
    if let Some(c) = clip.as_mut().filter(|_| !capture_beyond_viewport) {
        let viewport = utility(page, VISUAL_VIEWPORT)?.await?.to_json();
        *c = intersection(c, |key| viewport.get(key).and_then(Value::as_f64).unwrap_or_default());
    }
    let clip = clip.map(|c| {
        json!({ "x": number(c.x), "y": number(c.y), "width": number(c.width), "height": number(c.height), "scale": number(c.scale.unwrap_or(1.0)) })
    });
    let params = defined(json!({
        "format": kind.name(), "optimizeForSpeed": false, "fromSurface": true,
        "quality": options.quality.map(|q| number(round(q))), "clip": clip, "captureBeyondViewport": capture_beyond_viewport,
    }));
    let answer = page.primary_client().call("Page.captureScreenshot", params).await?;
    Ok(text_or_empty(&answer, "data").to_owned())
}
fn utility(page: &Rc<CdpPage>, function: &str) -> Result<crate::Async<crate::JsValue>> {
    Ok(page.frame_manager().main_frame()?.utility_world.call(function))
}
fn intersection(clip: &ScreenshotClip, viewport: impl Fn(&str) -> f64) -> ScreenshotClip {
    let (x, y) = (max(clip.x, viewport("x")), max(clip.y, viewport("y")));
    ScreenshotClip {
        x,
        y,
        width: max(min(clip.x + clip.width, viewport("x") + viewport("width")) - x, 0.0),
        height: max(min(clip.y + clip.height, viewport("y") + viewport("height")) - y, 0.0),
        // `getIntersectionRect` loses it.
        scale: None,
    }
}
const VISUAL_VIEWPORT: &str = r#"() => {
                    const { height, pageLeft: x, pageTop: y, width, } = window.visualViewport;
                    return { x, y, height, width };
                }"#;
