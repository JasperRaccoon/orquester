//! Port of apps/daemon/src/html-preview/index.ts
//!
//! Previewing and measuring agent pages (design 2026-10-14 §2.1, §2.2): what `html_preview` answers and what `html_render` publishes its heights with.
//!
//! Ported from T3 Code (MIT): `apps/server/src/htmlRender/HtmlRender.ts` (`preview`, `measure`). Both load the page as it is published: the theme +
//! bridge bootstrap injected, local images from inside the thread's project inlined (`agent_chat/html_render_publish.rs`), the stock theme for the
//! requested appearance in the URL fragment, Arial-metric fonts so text wraps close to how readers see it.
pub mod browser;
pub mod public_proxy;

use orq_agent_chat_1::agent_chat::html_render_publish::{HtmlRenderHeights, LocalImageReader};
use orq_api_agent_chat_13::api_pkg::agent_chat::HtmlRenderAppearance;
use rt::abort::AbortSignal;
use rt::{Promise, Result};
use std::rc::Rc;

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
    todo!()
}

/// The heights a published page carries: the PREPARED page measured at every client width, or `None` when no browser could measure it in time. Starts at
/// once, as [`HtmlPageRenderer::measure`].
pub fn measure_html_page(browser: &dyn HtmlPageRenderer, prepared_html: &str, signal: Option<AbortSignal>) -> Promise<Result<Option<HtmlRenderHeights>>> {
    todo!()
}
