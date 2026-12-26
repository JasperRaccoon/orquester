//! Port of apps/daemon/src/mcp/tools/visuals.ts
//!
//! Catalog family `visuals` (unified MCP design 2026-10-15 §4 rows 42–43): `html_preview` and `html_render`, chat-only, in the
//! `core` group. Ported from the session toolkit `session-tools/html/` (design 2026-10-14 §2.1; itself ported from T3 Code, MIT)
//! with behaviour unchanged and the descriptions trimmed to the §9.5 targets: the page rules are stated once (in `html_render`) and
//! the theme tokens compacted to one line of names. And `show_image` (images in chats, design 2026-11-10 §9.3): image files the
//! agent points at, copied into the chat and shown as an inline image row (`imageRef`), resolved by `../chat_images.rs`.
//!
//! The agent host loads this module statically (the catalog), so it reaches the daemon only through `ctx.api`: the preview browser,
//! the page store and the image inlining all run in the daemon (`../../html-preview/`, `../../agent_chat/html_render_publish.rs`).
use orq_api_agent_chat_13::api_pkg::agent_chat::{HTML_RENDER_COLUMN_WIDTH, HTML_RENDER_THEME_TOKENS};
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;
use std::sync::LazyLock;

/// `html_preview`'s name.
pub const HTML_PREVIEW_TOOL_NAME: &str = "html_preview";

/// What `show_image` tells the agent once the images are shown (design 2026-11-10 §9.3).
const IMAGE_SHOWN_MESSAGE: &str = "Shown to the user above your reply: don't describe what they can now see.";

/// What `html_render` tells the agent once the page is shown (design 2026-10-14 §2.1).
const HTML_RENDER_SHOWN_MESSAGE: &str = "Shown to the reader above your reply. Don't mention or describe the page; reply with only what it doesn't already say.";

/// The theme tokens as one line of names, the six chart hues as a range.
static HTML_RENDER_TOKEN_LINE: LazyLock<String> = LazyLock::new(|| {
    let mut names: Vec<&str> = Vec::new();
    for token in HTML_RENDER_THEME_TOKENS {
        if !token.starts_with("--chart-") {
            names.push(token);
        } else if token == "--chart-1" {
            names.push("--chart-1 … --chart-6 (chart series)");
        }
    }
    names.join(" ")
});

const PAGE_RULES: &str = r#"One self-contained document, inline <style> and <script>. Local images by absolute path (src="/abs/a.png", CSS url() or a JS string) inside this chat's project are inlined (≤ 10 MiB each, 25 MiB a page); remote http(s) URLs (e.g. a CDN chart library) load as-is."#;

static LAYOUT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Layout: a borderless frame on the thread's background, as wide as the reply column ({HTML_RENDER_COLUMN_WIDTH}px desktop, wider if widened, ~360px phones). Keep html, body and the outermost element transparent (even over style preferences like a black page), fluid-width, no horizontal padding, outer card, border or banner title. A box with its own background: ≥ 16px padding, var(--radius) corners. Charts: fixed px heights. Content sets the height: no 100vh or height:100% on html/body."
    )
});

static THEME: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Theme: :root CSS variables (hex), following the user's theme and light/dark live: {}. The base stylesheet sets html background, color and font from them, body margin 0, no scrollbar; your CSS wins.",
        *HTML_RENDER_TOKEN_LINE
    )
});

fn html_preview() -> AnyOrquesterTool {
    todo!()
}

fn html_render() -> AnyOrquesterTool {
    todo!()
}

fn show_image() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([html_preview(), html_render(), show_image()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn visuals_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
