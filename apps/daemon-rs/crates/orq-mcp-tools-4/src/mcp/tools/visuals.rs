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
use super::{chat_caller, object, object_of, own_chat_claim, set, unwrap};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ChatImageReference, HTML_PREVIEW_MAX_WIDTH, HTML_PREVIEW_MIN_WIDTH, HTML_RENDER_COLUMN_WIDTH, HTML_RENDER_MAX_HEIGHT, HTML_RENDER_MAX_HTML_CHARS,
    HTML_RENDER_MAX_TITLE_LENGTH, HTML_RENDER_MIN_HEIGHT, HTML_RENDER_THEME_TOKENS, HTML_RENDER_TOOL_NAME, HtmlRenderAppearance,
    IMAGE_CAPTION_MAX_LENGTH, IMAGE_TITLE_MAX_LENGTH, IMAGE_TOOL_MAX_IMAGES, MAX_TURN_IMAGE_BYTES, SHOW_IMAGE_TOOL_NAME, bound_image_tool_reference,
    chat_image_markdown, read_image_tool_reference,
};
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreviewRequest, HtmlRenderPublishRequest};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_5::mcp::chat_images::{ChatImageInput, resolve_chat_images, store_chat_image};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, ScopeContext, ScopeReads, Tier, ToolAnnotations, ToolResultKind,
    ToolRunResult, ToolSpec, ToolsetId, define_tool,
};
use orq_session_tools_1::session_tools::results::{SessionToolImage, image_result};
use rt::Result;
use rt::json::{self, Map, Value};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use std::sync::LazyLock;
use zod::{Schema, z};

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

fn html() -> Schema {
    z::string().min(1).max(HTML_RENDER_MAX_HTML_CHARS).describe("A complete, self-contained HTML document.")
}

/// These tools' hints: none is destructive.
const fn hints(read_only: bool, idempotent: bool, open_world: bool) -> ToolAnnotations {
    ToolAnnotations {
        read_only_hint: Some(read_only),
        destructive_hint: Some(false),
        idempotent_hint: Some(idempotent),
        open_world_hint: Some(open_world),
    }
}

#[derive(Deserialize)]
struct PreviewArgs {
    html: String,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    width: Option<i64>,
    appearance: Option<HtmlRenderAppearance>,
}

async fn run_preview(args: PreviewArgs, ctx: CallContext) -> Result<ToolRunResult> {
    let caller = chat_caller(&ctx.caller, HTML_PREVIEW_TOOL_NAME)?;
    let request = HtmlPreviewRequest {
        thread_id: caller.thread_id.clone(),
        html: args.html,
        width: args.width,
        appearance: args.appearance,
        signal: Some(ctx.signal.clone()),
    };
    let preview = unwrap(ctx.api.preview_html_render(request).await?)?;
    let mut value = object_of(&preview);
    json::delete(&mut value, "screenshot");
    let mut shot = object_of(&preview.screenshot);
    json::delete(&mut shot, "data");
    set(&mut value, "screenshot", shot);
    // The image content's type is the screenshot's own: PNG, or JPEG when a PNG would be too large.
    let mime_type = json::from_value(json::to_value(&preview.screenshot.mime_type))?;
    Ok(image_result(SessionToolImage { data: preview.screenshot.data, mime_type }, Some(value)).into())
}

fn html_preview() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: HTML_PREVIEW_TOOL_NAME.into(),
        title: "Preview HTML".into(),
        description: format!("Render an HTML page in a headless browser: a screenshot of its top (≤ 4000px; PNG, or scaled-down JPEG past 3 MiB), contentHeight (the height it needs at this width) and console output (logs, errors, uncaught exceptions; stack traces point into page.html; console.log can report your own checks). Iterate with it before {HTML_RENDER_TOOL_NAME}. It reaches only public addresses, not this machine or its network. Without a browser on the machine it says so; {HTML_RENDER_TOOL_NAME} still works. Page rules, layout and theme: {HTML_RENDER_TOOL_NAME}'s."),
        input: z::shape([
            ("html", html()),
            (
                "width",
                z::number()
                    .int()
                    .min(HTML_PREVIEW_MIN_WIDTH)
                    .max(HTML_PREVIEW_MAX_WIDTH)
                    .optional()
                    .describe(format!("CSS px. Default {HTML_RENDER_COLUMN_WIDTH}, the reply column; ~390 checks phones.")),
            ),
            ("appearance", z::enum_(["dark", "light"]).optional().describe("Default dark.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        // Read-only: it touches no workspace and shows nothing to the reader. Open-world: the page may load remote resources.
        annotations: hints(true, true, true),
        result_kind: ToolResultKind::Image,
    };
    let scope = async |_args: PreviewArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::None, false));
    define_tool(OrquesterTool::new(spec, scope, run_preview).with_plan_safe())
}

#[derive(Deserialize)]
struct RenderArgs {
    html: String,
    title: String,
    #[serde(with = "rt::serde_ext::int")]
    height: i64,
}

async fn run_render(args: RenderArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let caller = chat_caller(&ctx.caller, HTML_RENDER_TOOL_NAME)?;
    let request = HtmlRenderPublishRequest {
        thread_id: caller.thread_id.clone(),
        html: args.html,
        title: args.title,
        height: args.height,
        signal: Some(ctx.signal.clone()),
    };
    let reference = unwrap(ctx.api.publish_html_render(request).await?)?;
    Ok(object(json!({ "htmlRender": reference, "message": HTML_RENDER_SHOWN_MESSAGE })))
}

fn html_render() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: HTML_RENDER_TOOL_NAME.into(),
        title: "Render HTML".into(),
        description: format!("Show a finished HTML page (chart, table, diagram, mockup), checked first with html_preview, inline in this chat above your final text reply; call it before writing that reply, which should not announce or restate the page. The frame fits the page's height at each reader's width; a height below contentHeight caps it and the rest scrolls inside. {PAGE_RULES} {} {}", *LAYOUT, *THEME),
        input: z::shape([
            ("html", html()),
            ("title", z::string().min(1).max(HTML_RENDER_MAX_TITLE_LENGTH).describe("Short name for the page.")),
            (
                "height",
                z::number()
                    .int()
                    .min(HTML_RENDER_MIN_HEIGHT)
                    .max(HTML_RENDER_MAX_HEIGHT)
                    .describe(format!("CSS px: {HTML_PREVIEW_TOOL_NAME}'s contentHeight, or less to scroll inside.")),
            ),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        // Read-only in the MCP sense: it shows a page in the caller's own chat and touches no workspace. Open-world: the page may load
        // remote resources.
        annotations: hints(true, false, true),
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: RenderArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::None, true));
    // Showing a visual is how a plan is explained, too (§4 row 43).
    define_tool(OrquesterTool::new(spec, scope, run_render).with_plan_safe())
}

#[derive(Deserialize)]
struct ImageArg {
    #[serde(flatten)]
    input: ChatImageInput,
    caption: Option<String>,
}

#[derive(Deserialize)]
struct ShowArgs {
    images: Vec<ImageArg>,
    title: Option<String>,
}

async fn run_show(args: ShowArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    chat_caller(&ctx.caller, SHOW_IMAGE_TOOL_NAME)?;
    let api = &*ctx.api;
    let (inputs, captions): (Vec<_>, Vec<_>) = args.images.into_iter().map(|image| (image.input, image.caption)).unzip();
    // Every image is read and checked before any is stored: a refusal stores nothing.
    let resolved = resolve_chat_images(api, &ctx.caller, &inputs, "images").await?;
    let mut images = Vec::new();
    let mut shown = Vec::new();
    for (index, (image, caption)) in resolved.into_iter().zip(captions).enumerate() {
        let attachment_id = match image.attachment_id {
            Some(id) => id,
            None => match store_chat_image(api, &ctx.caller, image.bytes, image.mime_type, &image.name).await {
                Ok(id) => id,
                Err(error) => {
                    let Some(refusal) = error.downcast_ref::<ToolError>() else { return Err(error) };
                    return Err(ToolError { message: format!("images[{index}]: {}", refusal.message), ..refusal.clone() }.into());
                }
            },
        };
        let name = || rt::re!(r"\.[^.]*$").replace(&image.name, "");
        let markdown = chat_image_markdown(&attachment_id, &caption.clone().unwrap_or_else(name));
        shown.push(json!({ "attachmentId": attachment_id, "markdown": markdown }));
        let size = image.width.zip(image.height);
        images.push(ChatImageReference {
            attachment_id,
            mime_type: Some(image.mime_type),
            width: size.map(|(width, _)| width),
            height: size.map(|(_, height)| height),
            caption,
            path: image.path,
        });
    }
    // Through the one reader the timeline uses, so what is stored is what renders, and within the size a row keeps.
    let mut reference = object(json!({ "images": images }));
    if let Some(title) = args.title {
        set(&mut reference, "title", title);
    }
    let image_ref = read_image_tool_reference(&reference.into()).map(bound_image_tool_reference);
    Ok(object(json!({ "imageRef": image_ref, "images": shown, "shown": shown.len(), "message": IMAGE_SHOWN_MESSAGE })))
}

fn show_image() -> AnyOrquesterTool {
    let image = z::object([
        ("path", z::string().min(1).max(4096).optional()),
        ("ref", z::string().min(1).max(300).optional()),
        ("caption", z::string().min(1).max(IMAGE_CAPTION_MAX_LENGTH).optional()),
    ])
    .strict();
    let max_mib = MAX_TURN_IMAGE_BYTES / (1024 * 1024);
    let spec = ToolSpec {
        name: SHOW_IMAGE_TOOL_NAME.into(),
        title: "Show image".into(),
        description: format!("Show images to the user inline in this chat, large and always visible: a screenshot you took, a project image, an image the user pasted or one generated here. PNG, JPEG, WebP or GIF (by content), ≤ {max_mib} MiB each. Each entry is {{path}} or {{ref}}. path: a file in the workspaces (relative: from this chat's directory), in this chat's attachments or in a temp folder (browser or simulator screenshots land there); in a box chat, a path in the box. ref: \"recent:1\" is the latest image pasted, shown or generated in this chat (\"recent:2\" the one before), \"attachment:<id>\" one stored here. Returns each image's attachmentId and markdown: write ![alt](attachment:<id>) in a reply to show it again (![](path) shows a project file). The images are not sent back to you. {IMAGE_SHOWN_MESSAGE}"),
        input: z::shape([
            ("images", z::array(image).min(1).max(IMAGE_TOOL_MAX_IMAGES).describe("Each: path or ref, and an optional one-line caption.")),
            ("title", z::string().min(1).max(IMAGE_TITLE_MAX_LENGTH).optional().describe("One line above the images.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        // Read-only in the MCP sense: it copies images into the caller's own chat and touches no workspace.
        annotations: hints(true, false, false),
        result_kind: ToolResultKind::Json,
    };
    // The caller's own chat only: the images it reads are not claimed as paths, so an image anywhere the chat-images module allows is
    // shown without an approval card (owner's call, 2026-11-10).
    let scope = async |_args: ShowArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::None, true));
    // Showing a picture explains a plan as well as a page does.
    define_tool(OrquesterTool::new(spec, scope, run_show).with_plan_safe())
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([html_preview(), html_render(), show_image()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn visuals_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
