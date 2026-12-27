//! Port of apps/daemon/src/html-preview/index.ts
//!
//! Previewing and measuring agent pages (design 2026-10-14 §2.1, §2.2): what `html_preview` answers and what `html_render` publishes its heights with.
//!
//! Ported from T3 Code (MIT): `apps/server/src/htmlRender/HtmlRender.ts` (`preview`, `measure`). Both load the page as it is published: the theme +
//! bridge bootstrap injected, local images from inside the thread's project inlined (`agent_chat/html_render_publish.rs`), the stock theme for the
//! requested appearance in the URL fragment, Arial-metric fonts so text wraps close to how readers see it.
pub mod browser;
pub mod public_proxy;

use orq_agent_chat_1::agent_chat::html_render_publish::{HtmlRenderHeights, LocalImageReader, inline_local_images};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    HTML_PREVIEW_MAX_WIDTH, HTML_PREVIEW_MIN_WIDTH, HTML_RENDER_COLUMN_WIDTH, HTML_RENDER_MEASURE_FONTS, HTML_RENDER_MEASURE_WIDTHS, HtmlRenderAppearance,
    html_render_stock_theme, html_render_theme_fragment, inject_html_render_bootstrap,
};
use rt::abort::AbortSignal;
use rt::{Promise, Result};
use std::cell::RefCell;
use std::rc::Rc;

use browser::{HtmlCaptureInput, HtmlMeasureInput, HtmlSource};
pub use browser::{HtmlConsoleMessage, HtmlPageRenderer, HtmlPreviewBrowser, HtmlPreviewError, HtmlScreenshot};
pub use orq_contracts_1::mcp::daemon_api_contract::HtmlPreview;

/// [`preview_html_page`]'s input.
#[derive(Clone, Default)]
pub struct HtmlPreviewInput {
    pub html: String,
    /// CSS pixels, clamped to 240..1600; the reply column's width by default.
    pub width: Option<i64>,
    /// Dark by default.
    pub appearance: Option<HtmlRenderAppearance>,
    /// The realpath local images must sit inside (the thread's project), or `None` for none.
    pub sandbox_root: Option<String>,
    /// boxes: where the images are read when the project lives in a box (absent: this host).
    pub images: Option<Rc<dyn LocalImageReader>>,
    pub signal: Option<AbortSignal>,
}

/// Screenshots a page as a reader would see it at `width`. Unlike publishing, an unreadable local image is reported, not refused, so the agent can see the
/// rest of the page; a too-large image or page still fails with `HtmlRenderPublishError`.
pub async fn preview_html_page(browser: &dyn HtmlPageRenderer, input: HtmlPreviewInput) -> Result<HtmlPreview> {
    let HtmlPreviewInput { html, width, appearance, sandbox_root, images, signal } = input;
    let width = width.unwrap_or(HTML_RENDER_COLUMN_WIDTH).clamp(HTML_PREVIEW_MIN_WIDTH, HTML_PREVIEW_MAX_WIDTH);
    let theme = html_render_stock_theme(appearance.unwrap_or(HtmlRenderAppearance::Dark), Some(&HTML_RENDER_MEASURE_FONTS));
    let unseen = Rc::<RefCell<(Vec<String>, Vec<String>)>>::default();
    // Inlined only once the call has its browser slot, so waiting calls hold no inlined pages. The bootstrap goes in first, so its head scan never runs over
    // inlined image data.
    let u = unseen.clone();
    let html = HtmlSource::Make(Box::new(move || {
        Box::pin(async move {
            let inlined = inline_local_images(&inject_html_render_bootstrap(&html), sandbox_root.as_deref(), images.as_deref()).await?;
            *u.borrow_mut() = (inlined.missing, inlined.outside);
            Ok(inlined.html)
        })
    }));
    let capture = browser.capture(HtmlCaptureInput { html, width, url_fragment: html_render_theme_fragment(&theme), signal }).await?;
    let (missing, outside) = unseen.take();
    Ok(HtmlPreview {
        screenshot: capture.screenshot,
        width,
        content_height: capture.content_height,
        captured_height: capture.captured_height,
        console_messages: capture.console_messages,
        missing_images: Some(missing).filter(|paths| !paths.is_empty()),
        images_outside_project: Some(outside).filter(|paths| !paths.is_empty()),
    })
}

thread_local! {
    /// Measured in the dark theme with Arial-metric fonts, so text wraps close to how clients show it.
    static MEASURE_FRAGMENT: String = html_render_theme_fragment(&html_render_stock_theme(HtmlRenderAppearance::Dark, Some(&HTML_RENDER_MEASURE_FONTS)));
}

/// The heights a published page carries: the PREPARED page measured at every client width, or `None` when no browser could measure it in time. Starts at
/// once, as [`HtmlPageRenderer::measure`].
pub fn measure_html_page(browser: &dyn HtmlPageRenderer, prepared_html: &str, signal: Option<AbortSignal>) -> Promise<Result<Option<HtmlRenderHeights>>> {
    browser.measure(HtmlMeasureInput {
        html: prepared_html.to_owned(),
        widths: HTML_RENDER_MEASURE_WIDTHS.into(),
        url_fragment: MEASURE_FRAGMENT.with(String::clone),
        signal,
    })
}
