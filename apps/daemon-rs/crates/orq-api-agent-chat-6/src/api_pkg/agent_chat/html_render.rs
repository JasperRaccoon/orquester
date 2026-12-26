//! Port of packages/api/src/agent-chat/html-render.ts
//!
//! Agent visuals: the page an agent publishes with the `orquester` MCP server's `html_render` tool (spec 2026-10-14 §2),
//! and the bridge between that page and the client that frames it. From T3 Code (MIT) `packages/shared/src/htmlRender.ts`
//! (reference, sizing, theme tokens, bootstrap, JSON-RPC bridge), with Orquester's names.
//!
//! Pure, so the daemon (publish) and the host (sweep, slim) read one copy:
//! - the published page is a thread attachment (id suffix `-html`); the [`HtmlRenderReference`] to it lives only in the
//!   tool's result;
//! - [`html_render_reference_of_activity_payload`] finds that reference in a tool row of ANY provider's ingested shape,
//!   slimmed or not, through the session tools' provenance marker and reference reader (`session_tools`);
//! - [`inject_html_render_bootstrap`] puts the theme and bridge script at the head of the page at publish time;
//! - the client hands the page its theme in the URL fragment before first paint ([`html_render_theme_fragment`]) and live
//!   over postMessage, and reads the page's notifications with the `read_*` parsers. The method names are MCP Apps'
//!   (`ui/…`) where one exists.
//!
//! Where TS takes an `unknown`, `undefined` is `Value::Null` here: the same answer.

use indexmap::IndexMap;
use orq_api_1::api_pkg::agent_chat::session_tools::{session_tool_name_of_data, session_tool_references};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::sync::LazyLock;

// --- The reference ---

/// The visual-replies toolkit's publishing tool, on the session tools' server (`session_tools`).
pub const HTML_RENDER_TOOL_NAME: &str = "html_render";
pub const HTML_RENDER_MIN_HEIGHT: i64 = 80;
pub const HTML_RENDER_MAX_HEIGHT: i64 = 2000;
/// In UTF-16 units.
pub const HTML_RENDER_MAX_TITLE_LENGTH: usize = 200;
/// A page's `html` bound, in UTF-16 units (both tools' argument, and the publisher's own refusal).
pub const HTML_RENDER_MAX_HTML_CHARS: usize = 512_000;

/// What the `html_render` tool result carries so a client can show the page.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlRenderReference {
    /// A thread attachment id ending in `-html`; it names its own thread.
    pub attachment_id: String,
    pub title: String,
    /// The agent's frame height in CSS pixels, and the cap on any measured height.
    #[serde(with = "rt::serde_ext::int")]
    pub height: i64,
    /// `(width, content height)` pairs measured at publish, ascending by width. Absent when no headless browser was
    /// available to measure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heights: Option<Vec<(i64, i64)>>,
}

/// Frame widths a page is measured at, from phones to a widened chat column.
pub const HTML_RENDER_MEASURE_WIDTHS: [i64; 9] = [320, 375, 430, 520, 640, 728, 860, 1000, 1144];

/// The reply column's width at the default chat width. Agents preview at it, and it picks the measured height when a
/// client cannot know its width.
pub const HTML_RENDER_COLUMN_WIDTH: i64 = 728;

/// `html_preview`'s viewport width bounds, in CSS pixels.
pub const HTML_PREVIEW_MIN_WIDTH: i64 = 240;
pub const HTML_PREVIEW_MAX_WIDTH: i64 = 1600;

const MAX_MEASURED_HEIGHTS: usize = 24;

/// The height rounded as `Math.round` does, then held to [`HTML_RENDER_MIN_HEIGHT`]..=[`HTML_RENDER_MAX_HEIGHT`].
pub fn clamp_html_render_height(height: f64) -> i64 {
    let (min, max) = (HTML_RENDER_MIN_HEIGHT as f64, HTML_RENDER_MAX_HEIGHT as f64);
    rt::num::min(max, rt::num::max(min, rt::num::round(height))) as i64
}

/// Whether an attachment id is a published page's (`…-html`). TS takes `unknown`: for a loosely read value,
/// `value.as_str().is_some_and(is_html_render_attachment_id)`.
pub fn is_html_render_attachment_id(value: &str) -> bool {
    // `<thread segment>-<uuid>-html`: the attachment store's id shape, html only.
    rt::str16::len(value) <= 256
        && rt::re!(r"^[a-z0-9_]+(?:-[a-z0-9_]+)*-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}-html$", "i").test(value)
}

fn read_measured_heights(value: Option<&Value>) -> Option<Vec<(i64, i64)>> {
    let entries = value?.as_array().filter(|entries| !entries.is_empty() && entries.len() <= MAX_MEASURED_HEIGHTS)?;
    // All or nothing: one bad pair drops the list.
    let mut heights = entries
        .iter()
        .map(|entry| {
            let [width, height] = entry.as_array()?.as_slice() else { return None };
            let width = rt::json::int(width).filter(|width| (1..=10_000).contains(width))?;
            let height = rt::json::num(height).filter(|height| height.is_finite())?;
            Some((width, clamp_html_render_height(height)))
        })
        .collect::<Option<Vec<_>>>()?;
    heights.sort_by_key(|(width, _)| *width);
    Some(heights)
}

/// A validated, clamped reference, or `None` when `value` is not one.
pub fn read_html_render_reference(value: &Value) -> Option<HtmlRenderReference> {
    let record = value.as_object()?;
    let attachment_id = record.get("attachmentId")?.as_str().filter(|id| is_html_render_attachment_id(id))?;
    let title = record.get("title")?.as_str()?;
    let height = rt::json::num(record.get("height")?).filter(|height| height.is_finite())?;
    let title = rt::str16::slice(rt::str16::trim(title), 0, HTML_RENDER_MAX_TITLE_LENGTH as i64);
    Some(HtmlRenderReference {
        attachment_id: attachment_id.to_owned(),
        title: if title.is_empty() { "HTML".to_owned() } else { title.into_owned() },
        height: clamp_html_render_height(height),
        heights: read_measured_heights(record.get("heights")),
    })
}

/// Whether two references show the same page at the same sizes (no heights equals an empty list of them).
pub fn html_render_references_equal(left: &HtmlRenderReference, right: &HtmlRenderReference) -> bool {
    left.attachment_id == right.attachment_id
        && left.title == right.title
        && left.height == right.height
        && left.heights.as_deref().unwrap_or_default() == right.heights.as_deref().unwrap_or_default()
}

/// The taller of the heights measured at the nearest widths on each side: a breakpoint between two measured widths can make
/// the page as tall as either. `heights` is not empty.
fn measured_height(heights: &[(i64, i64)], width: f64) -> i64 {
    let above = heights.iter().position(|(measured_width, _)| *measured_width as f64 >= width);
    let high = above.unwrap_or(heights.len().saturating_sub(1));
    let height_at = |index: usize| heights.get(index).map_or(0, |(_, height)| *height);
    let exact = heights.get(high).is_some_and(|(measured_width, _)| *measured_width as f64 == width);
    let low = if exact { high } else { high.saturating_sub(1) };
    height_at(low).max(height_at(high))
}

/// The frame height for a page at a frame width: the page's own reported `content_height` when the client has one, else
/// the publish-time measurement for that width. A page even a few pixels taller than its frame scrolls inside it and takes
/// the reader's scroll, so the frame fits the page. The agent's `height` caps it only when it is below the page's height at
/// the column width (the agent asked for a scrolling frame), or when the page was never measured.
pub fn html_render_frame_height(reference: &HtmlRenderReference, width: f64, content_height: Option<f64>) -> i64 {
    let height = reference.height as f64;
    let Some(heights) = reference.heights.as_deref().filter(|heights| !heights.is_empty()) else {
        return clamp_html_render_height(rt::num::min(height, content_height.unwrap_or(height)));
    };
    let cap = if measured_height(heights, HTML_RENDER_COLUMN_WIDTH as f64) > reference.height { reference.height } else { HTML_RENDER_MAX_HEIGHT };
    clamp_html_render_height(rt::num::min(cap as f64, content_height.unwrap_or_else(|| measured_height(heights, width) as f64)))
}

/// A readable download name: the title without characters file systems reject.
pub fn html_render_file_name(title: &str) -> String {
    let name = rt::re!(r#"[\\/:*?"<>|\p{Cc}]+"#, "gu").replace(title, " ");
    let name = rt::re!(r"\s+", "g").replace(&name, " ");
    let name = rt::str16::slice(rt::str16::trim(&name), 0, 120);
    let name = rt::str16::trim(&name);
    format!("{}.html", if name.is_empty() { "Page" } else { name })
}

// --- Finding the reference in a tool row, whatever the provider ---

/// The result field the reference travels in, and its slim-kept session-tool reference key (§1.5).
const HTML_RENDER_REFERENCE_KEY: &str = "htmlRender";

/// The page reference on a tool row of the session tools' `html_render` call, or `None`. The row must carry the host
/// ingestion's provenance marker (`data.sessionTool`), so a user's own server that shares the `orquester` name (or has an
/// `html_render`) never renders a page. The status is the caller's to judge: a failed call carries no reference.
pub fn html_render_reference_of_activity_payload(payload: &Value) -> Option<HtmlRenderReference> {
    let data = payload.as_object()?.get("data")?;
    if session_tool_name_of_data(data) != Some(HTML_RENDER_TOOL_NAME) {
        return None;
    }
    read_html_render_reference(session_tool_references(data.as_object()?, &[HTML_RENDER_REFERENCE_KEY])?.get(HTML_RENDER_REFERENCE_KEY)?)
}

// --- Theme tokens ---

rt::string_enum! {
    /// Light or dark.
    pub enum HtmlRenderAppearance {
        Light = "light",
        Dark = "dark",
    }
}

/// The font stacks a page is given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlRenderFonts {
    pub sans: Cow<'static, str>,
    pub mono: Cow<'static, str>,
}

/// The app's own sans stack (globals.css `body`) and concrete monospace names.
pub const HTML_RENDER_DEFAULT_FONTS: HtmlRenderFonts = HtmlRenderFonts {
    sans: Cow::Borrowed(r#"Inter, ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif"#),
    // Concrete names only: some engines alias `ui-monospace` to the proportional UI font.
    mono: Cow::Borrowed(r#""SF Mono", "SFMono-Regular", Menlo, Consolas, "Liberation Mono", monospace"#),
};

/// Fonts a headless browser lays pages out with when measuring: Arial-metric faces stand in for the system UI fonts
/// readers see, so measured heights wrap text close to how a client will.
pub const HTML_RENDER_MEASURE_FONTS: HtmlRenderFonts = HtmlRenderFonts {
    sans: Cow::Borrowed(r#""Liberation Sans", Arimo, Arial, Helvetica, sans-serif"#),
    mono: Cow::Borrowed(r#""Liberation Mono", Cousine, Menlo, Consolas, monospace"#),
};

/// The resolved theme a client hands a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlRenderTheme {
    pub appearance: HtmlRenderAppearance,
    /// Token name (`--background`) → value, in the order of [`HTML_RENDER_THEME_TOKENS`].
    pub variables: IndexMap<String, String>,
}

/// Every token a page receives, in the order the theme guide lists them.
pub const HTML_RENDER_THEME_TOKENS: [&str; 40] = [
    "--background",
    "--foreground",
    "--muted",
    "--muted-foreground",
    "--card",
    "--card-foreground",
    "--popover",
    "--popover-foreground",
    "--secondary",
    "--secondary-foreground",
    "--border",
    "--input",
    "--ring",
    "--primary",
    "--primary-foreground",
    "--accent",
    "--accent-foreground",
    "--accent-surface",
    "--accent-surface-foreground",
    "--destructive",
    "--destructive-foreground",
    "--destructive-surface",
    "--warning",
    "--warning-foreground",
    "--warning-surface",
    "--success",
    "--success-foreground",
    "--info",
    "--info-foreground",
    "--code-background",
    "--code-foreground",
    "--chart-1",
    "--chart-2",
    "--chart-3",
    "--chart-4",
    "--chart-5",
    "--chart-6",
    "--radius",
    "--font-sans",
    "--font-mono",
];

rt::string_enum! {
    /// The palette variables the tokens are mapped from: Orquester's own `--n-*` neutral scale (scheme × mode), `--sem-*`
    /// status colours and `--lane-*` categorical hues (mode only), each an `"r g b"` triple.
    pub enum HtmlRenderPaletteVariable {
        N100 = "--n-100",
        N200 = "--n-200",
        N400 = "--n-400",
        N500 = "--n-500",
        N700 = "--n-700",
        N800 = "--n-800",
        N900 = "--n-900",
        N950 = "--n-950",
        SemDanger400 = "--sem-danger-400",
        SemDanger500 = "--sem-danger-500",
        SemDanger950 = "--sem-danger-950",
        SemWarn400 = "--sem-warn-400",
        SemWarn500 = "--sem-warn-500",
        SemWarn950 = "--sem-warn-950",
        SemOk400 = "--sem-ok-400",
        SemOk500 = "--sem-ok-500",
        SemInfo400 = "--sem-info-400",
        SemInfo500 = "--sem-info-500",
        Lane1 = "--lane-1",
        Lane2 = "--lane-2",
        Lane3 = "--lane-3",
        Lane4 = "--lane-4",
        Lane5 = "--lane-5",
        Lane6 = "--lane-6",
    }
}

/// One palette: every [`HtmlRenderPaletteVariable`] as an `"r g b"` triple.
pub type HtmlRenderPalette = IndexMap<HtmlRenderPaletteVariable, String>;

/// The stock ("mono") palette per mode, as `styles/globals.css` defines it (TS: `HTML_RENDER_STOCK_PALETTES`). A published
/// page falls back to it when no client theme reaches it (a direct download, a headless preview).
const fn stock_triple(appearance: HtmlRenderAppearance, variable: HtmlRenderPaletteVariable) -> &'static str {
    use HtmlRenderPaletteVariable::*;
    match appearance {
        HtmlRenderAppearance::Dark => match variable {
            N100 => "245 245 245",
            N200 => "229 229 229",
            N400 => "183 183 183",
            N500 => "132 132 132",
            N700 => "64 64 64",
            N800 => "35 35 35",
            N900 => "18 18 18",
            N950 => "3 3 3",
            SemDanger400 => "248 113 113",
            SemDanger500 => "239 68 68",
            SemDanger950 => "69 10 10",
            SemWarn400 => "251 191 36",
            SemWarn500 => "245 158 11",
            SemWarn950 => "69 26 3",
            SemOk400 => "52 211 153",
            SemOk500 => "34 197 94",
            SemInfo400 => "56 189 248",
            SemInfo500 => "14 165 233",
            Lane1 => "96 165 250",
            Lane2 => "52 211 153",
            Lane3 => "251 191 36",
            Lane4 => "244 114 182",
            Lane5 => "167 139 250",
            Lane6 => "34 211 238",
        },
        HtmlRenderAppearance::Light => match variable {
            N100 => "24 24 27",
            N200 => "39 39 42",
            N400 => "100 100 106",
            N500 => "124 124 132",
            N700 => "208 208 212",
            N800 => "226 226 230",
            N900 => "240 240 243",
            N950 => "252 252 253",
            SemDanger400 => "185 28 28",
            SemDanger500 => "220 38 38",
            SemDanger950 => "254 202 202",
            SemWarn400 => "146 64 14",
            SemWarn500 => "180 83 9",
            SemWarn950 => "252 211 77",
            SemOk400 => "6 95 70",
            SemOk500 => "21 128 61",
            SemInfo400 => "3 105 161",
            SemInfo500 => "2 132 199",
            Lane1 => "37 99 235",
            Lane2 => "4 120 87",
            Lane3 => "133 77 14",
            Lane4 => "219 39 119",
            Lane5 => "124 58 237",
            Lane6 => "14 116 144",
        },
    }
}

type Rgb = [f64; 3];

/// An `"r g b"` triple, or `None` when the text is not one.
fn parse_triple(value: &str) -> Option<Rgb> {
    let found = rt::re!(r"^\s*(\d{1,3})\s+(\d{1,3})\s+(\d{1,3})\s*$").exec(value)?;
    let channels = [1, 2, 3].map(|group| rt::num::number(found.str(group)));
    channels.iter().all(|channel| *channel <= 255.0).then_some(channels)
}

fn rgb_to_hex(rgb: Rgb) -> String {
    let [red, green, blue] = rgb.map(rt::num::round_i64);
    format!("#{red:02x}{green:02x}{blue:02x}")
}

/// `amount` of `top` over `base`, per channel.
fn mix(top: Rgb, base: Rgb, amount: f64) -> Rgb {
    let ([r, g, b], [base_r, base_g, base_b]) = (top, base);
    [(r, base_r), (g, base_g), (b, base_b)].map(|(top, base)| top * amount + base * (1.0 - amount))
}

/// Maps a palette to the variables a page styles against (spec §2.3), as hex. `--background` is the thread surface behind
/// the frame; `--accent` is the first lane hue, since every scheme's neutrals are greys. A palette variable that does not
/// read as a triple falls back to the stock palette's for the same mode, so a page always gets every token. `fonts`
/// defaults to [`HTML_RENDER_DEFAULT_FONTS`].
pub fn html_render_theme_from_palette<S: AsRef<str>>(
    read: impl Fn(HtmlRenderPaletteVariable) -> Option<S>,
    appearance: HtmlRenderAppearance,
    fonts: Option<&HtmlRenderFonts>,
) -> HtmlRenderTheme {
    use HtmlRenderPaletteVariable::*;
    let fonts = fonts.unwrap_or(&HTML_RENDER_DEFAULT_FONTS);
    let rgb = |variable: HtmlRenderPaletteVariable| -> Rgb {
        read(variable)
            .and_then(|value| parse_triple(value.as_ref()))
            .or_else(|| parse_triple(stock_triple(appearance, variable)))
            .unwrap_or_default()
    };
    let hex = |variable: HtmlRenderPaletteVariable| rgb_to_hex(rgb(variable));
    let variables = [
        ("--background", hex(N950)),
        ("--foreground", hex(N100)),
        ("--muted", hex(N900)),
        ("--muted-foreground", hex(N400)),
        ("--card", hex(N900)),
        ("--card-foreground", hex(N100)),
        ("--popover", hex(N900)),
        ("--popover-foreground", hex(N100)),
        ("--secondary", hex(N800)),
        ("--secondary-foreground", hex(N100)),
        ("--border", hex(N800)),
        ("--input", hex(N700)),
        ("--ring", hex(N500)),
        ("--primary", hex(N100)),
        ("--primary-foreground", hex(N950)),
        ("--accent", hex(Lane1)),
        ("--accent-foreground", hex(N950)),
        ("--accent-surface", rgb_to_hex(mix(rgb(Lane1), rgb(N950), 0.16))),
        ("--accent-surface-foreground", hex(Lane1)),
        ("--destructive", hex(SemDanger500)),
        ("--destructive-foreground", hex(SemDanger400)),
        ("--destructive-surface", hex(SemDanger950)),
        ("--warning", hex(SemWarn500)),
        ("--warning-foreground", hex(SemWarn400)),
        ("--warning-surface", hex(SemWarn950)),
        ("--success", hex(SemOk500)),
        ("--success-foreground", hex(SemOk400)),
        ("--info", hex(SemInfo500)),
        ("--info-foreground", hex(SemInfo400)),
        ("--code-background", hex(N900)),
        ("--code-foreground", hex(N200)),
        ("--chart-1", hex(Lane1)),
        ("--chart-2", hex(Lane2)),
        ("--chart-3", hex(Lane3)),
        ("--chart-4", hex(Lane4)),
        ("--chart-5", hex(Lane5)),
        ("--chart-6", hex(Lane6)),
        ("--radius", "0.5rem".to_owned()),
        ("--font-sans", fonts.sans.to_string()),
        ("--font-mono", fonts.mono.to_string()),
    ];
    HtmlRenderTheme { appearance, variables: variables.into_iter().map(|(name, value)| (name.to_owned(), value)).collect() }
}

/// The stock theme for a mode. `fonts` defaults to [`HTML_RENDER_DEFAULT_FONTS`].
pub fn html_render_stock_theme(appearance: HtmlRenderAppearance, fonts: Option<&HtmlRenderFonts>) -> HtmlRenderTheme {
    html_render_theme_from_palette(|variable| Some(stock_triple(appearance, variable)), appearance, fonts)
}

// --- The bridge (JSON-RPC over postMessage) ---

// MCP Apps method names (https://github.com/modelcontextprotocol/ext-apps), so the same host code can later drive
// upstream MCP apps.
pub const HTML_RENDER_HOST_CONTEXT_CHANGED_METHOD: &str = "ui/notifications/host-context-changed";
pub const HTML_RENDER_OPEN_LINK_METHOD: &str = "ui/open-link";
pub const HTML_RENDER_SIZE_CHANGED_METHOD: &str = "ui/notifications/size-changed";
// Not MCP Apps: a focused frame keeps its keys from the app, so the client tells the page which chords are app shortcuts
// and the page passes those on.
pub const HTML_RENDER_SHORTCUTS_METHOD: &str = "orq/notifications/shortcuts";
pub const HTML_RENDER_KEY_DOWN_METHOD: &str = "orq/notifications/keydown";

/// The record of a JSON-RPC 2.0 message of `method`, or `None`.
fn message_of<'a>(data: &'a Value, method: &str) -> Option<&'a Map<String, Value>> {
    let record = data.as_object()?;
    let is = |key: &str, text: &str| record.get(key).and_then(Value::as_str) == Some(text);
    (is("jsonrpc", "2.0") && is("method", method)).then_some(record)
}

/// `params?.[key] === true`.
fn is_true(params: &Map<String, Value>, key: &str) -> bool {
    params.get(key) == Some(&Value::Bool(true))
}

/// The content height in a page's `ui/notifications/size-changed` notification.
pub fn read_html_render_content_height(data: &Value) -> Option<f64> {
    let params = message_of(data, HTML_RENDER_SIZE_CHANGED_METHOD)?.get("params")?.as_object()?;
    rt::json::num(params.get("height")?).filter(|height| height.is_finite() && *height > 0.0)
}

/// A page's request that its client open a link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlRenderLinkRequest {
    /// The JSON-RPC id: a string or a number.
    pub id: Value,
    pub url: String,
    pub meta_key: bool,
    pub ctrl_key: bool,
}

/// A page's `ui/open-link` request, if `data` is one with an http(s) URL.
pub fn read_html_render_link_request(data: &Value) -> Option<HtmlRenderLinkRequest> {
    let record = message_of(data, HTML_RENDER_OPEN_LINK_METHOD)?;
    let id = record.get("id").filter(|id| id.is_string() || id.is_number())?;
    let params = record.get("params")?.as_object()?;
    let url = params.get("url")?.as_str()?;
    if rt::str16::len(url) > 8192 || !rt::re!(r"^https?:\/\/", "i").test(url) {
        return None;
    }
    let parsed = rt::url::Url::parse(url).ok()?;
    if parsed.protocol() != "http:" && parsed.protocol() != "https:" {
        return None;
    }
    Some(HtmlRenderLinkRequest {
        id: id.clone(),
        url: url.to_owned(),
        meta_key: is_true(params, "metaKey"),
        ctrl_key: is_true(params, "ctrlKey"),
    })
}

/// A key a page passed on.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlRenderKeyDown {
    pub key: String,
    pub code: String,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub repeat: bool,
}

/// The key a page passed on in an `orq/notifications/keydown` notification.
pub fn read_html_render_key_down(data: &Value) -> Option<HtmlRenderKeyDown> {
    let params = message_of(data, HTML_RENDER_KEY_DOWN_METHOD)?.get("params")?.as_object()?;
    let key = params.get("key")?.as_str()?;
    let code = params.get("code")?.as_str()?;
    if rt::str16::len(key) > 32 || rt::str16::len(code) > 32 {
        return None;
    }
    Some(HtmlRenderKeyDown {
        key: key.to_owned(),
        code: code.to_owned(),
        meta_key: is_true(params, "metaKey"),
        ctrl_key: is_true(params, "ctrlKey"),
        shift_key: is_true(params, "shiftKey"),
        alt_key: is_true(params, "altKey"),
        repeat: is_true(params, "repeat"),
    })
}

/// A chord a page may pass on: `key` lowercase as `KeyboardEvent.key` reads it.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HtmlRenderShortcut {
    pub key: String,
    /// The physical key (`KeyK`), which survives a layout that rewrites `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
}

/// Whether a reported key is exactly one of the chords a client allowed (`repeat` is not read).
pub fn matches_html_render_shortcut(key: &HtmlRenderKeyDown, shortcut: &HtmlRenderShortcut) -> bool {
    key.meta_key == shortcut.meta_key
        && key.ctrl_key == shortcut.ctrl_key
        && key.shift_key == shortcut.shift_key
        && key.alt_key == shortcut.alt_key
        && (key.key.to_lowercase() == shortcut.key || shortcut.code.as_ref().is_some_and(|code| key.code == *code))
}

/// The `orq/notifications/shortcuts` notification a client posts into a page: `{jsonrpc, method, params: {shortcuts}}`.
pub fn html_render_shortcuts_message(shortcuts: &[HtmlRenderShortcut]) -> Value {
    json!({ "jsonrpc": "2.0", "method": HTML_RENDER_SHORTCUTS_METHOD, "params": { "shortcuts": shortcuts } })
}

/// The empty result a client sends back for a page's request: `{jsonrpc, id, result: {}}`. `id` is a string or a number.
pub fn html_render_result(id: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": {} })
}

const THEME_FRAGMENT_KEY: &str = "orq-theme";

/// URL fragment that hands a page its theme before first paint: `#orq-theme=<encoded JSON>`.
pub fn html_render_theme_fragment(theme: &HtmlRenderTheme) -> String {
    format!("#{THEME_FRAGMENT_KEY}={}", rt::uri::encode_uri_component(&rt::json::stringify(theme)))
}

/// The `host-context-changed` notification a client posts into a mounted page when the theme changes:
/// `{jsonrpc, method, params: {theme, styles: {variables}}}`.
pub fn html_render_theme_message(theme: &HtmlRenderTheme) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": HTML_RENDER_HOST_CONTEXT_CHANGED_METHOD,
        "params": { "theme": theme.appearance, "styles": { "variables": theme.variables } },
    })
}

/// The theme a page's bootstrap would apply from a `host-context-changed` payload: keys must match `^--[a-z0-9-]+$` and
/// values lose `;{}<>`. The bootstrap script inlines the same rule; this is its testable twin.
pub fn sanitize_html_render_theme_variables(variables: &Value) -> IndexMap<String, String> {
    let mut clean = IndexMap::new();
    let Some(record) = variables.as_object() else { return clean };
    for (key, value) in record {
        if rt::re!(r"^--[a-z0-9-]+$").test(key) {
            clean.insert(key.clone(), rt::re!(r"[;{}<>]", "g").replace(&rt::json::string(value), ""));
        }
    }
    clean
}

// --- The bootstrap injected into a published page ---

// The frame scrolls a page taller than itself, but a scrollbar inside the reply reads as a box within the thread, so it stays
// hidden. Focus outlines paint inside the element, so the frame edge never clips them.
const BASE_CSS: &str = concat!(
    "html{background:var(--background);color:var(--foreground);font-family:var(--font-sans);font-size:14px;line-height:1.5;-webkit-font-smoothing:antialiased;-webkit-text-size-adjust:100%;scrollbar-width:none}",
    "html::-webkit-scrollbar{display:none}body{margin:0}code,kbd,pre,samp{font-family:var(--font-mono)}",
    ":where(:focus-visible){outline:2px solid var(--ring)}:focus-visible{outline-width:2px!important;outline-offset:-2px!important}",
);

fn root_rule(theme: &HtmlRenderTheme) -> String {
    let declarations: String = theme.variables.iter().map(|(name, value)| format!("{name}:{value};")).collect();
    format!(":root{{color-scheme:{};{declarations}}}", theme.appearance)
}

// Runs synchronously in <head>, before the page's own styles and body, so the first paint is already themed. It rewrites its
// own <style> element rather than setting inline properties, so a page's later `:root` rules still win, then drops the
// fragment so a page's own hash routing never sees it. A link the reader clicks never replaces the page inside the thread: a
// framed page asks its client to open it, and a top-level page opens it as a new window. A framed page reports its content
// height, so its client can fit the frame to it. A chord the client named as an app shortcut is passed on rather than left to
// the browser, unless a text field has focus or the page handled it: the deciding listener is added while the key dispatches,
// so it runs after every listener the page has.
static BOOTSTRAP_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    [
        r##"(function(){var s=document.getElementById("orq-theme"),n=0;if(!s)return;var b="##,
        &rt::json::quote(BASE_CSS),
        r##";function a(t){if(!t||typeof t!=="object"||!t.variables||typeof t.variables!=="object")return;var c=":root{color-scheme:"+(t.appearance==="light"?"light":"dark")+";";for(var k in t.variables){if(/^--[a-z0-9-]+$/.test(k))c+=k+":"+String(t.variables[k]).replace(/[;{}<>]/g,"")+";";}s.textContent=c+"}"+b;}try{var m=/[#&]"##,
        THEME_FRAGMENT_KEY,
        r##"=([^&]*)/.exec(location.hash);if(m){a(JSON.parse(decodeURIComponent(m[1])));history.replaceState(history.state,"",location.pathname+location.search);}}catch(e){}window.addEventListener("message",function(e){var d=e.data,p=d&&d.params;if(e.source===window.parent&&d&&d.jsonrpc==="2.0"&&d.method==="##,
        &rt::json::quote(HTML_RENDER_HOST_CONTEXT_CHANGED_METHOD),
        r##"&&p&&p.styles)a({appearance:p.theme,variables:p.styles.variables});});document.addEventListener("click",function(e){var l=e.isTrusted?e.composedPath().find(function(t){return t&&t.matches&&t.matches("a[href]");}):null,u;if(!l)return;try{u=new URL(l.getAttribute("href"),document.baseURI);}catch(x){return;}if(!/^https?:$/.test(u.protocol)||u.href.split("#")[0]===location.href.split("#")[0])return;if(window.parent!==window){e.preventDefault();window.parent.postMessage({jsonrpc:"2.0",id:"orq-link-"+(++n),method:"##,
        &rt::json::quote(HTML_RENDER_OPEN_LINK_METHOD),
        r##",params:{url:u.href,metaKey:e.metaKey,ctrlKey:e.ctrlKey}},"*");}else{l.setAttribute("target","_blank");l.setAttribute("rel","noopener");}},true);if(window.parent!==window){var h,o,z=function(){var r=document.documentElement,v=Math.ceil(r.scrollHeight>r.clientHeight?r.scrollHeight:r.getBoundingClientRect().height);if(v===h)return;h=v;window.parent.postMessage({jsonrpc:"2.0",method:"##,
        &rt::json::quote(HTML_RENDER_SIZE_CHANGED_METHOD),
        r##",params:{height:v}},"*");};if(window.ResizeObserver){o=new ResizeObserver(z);o.observe(document.documentElement);}document.addEventListener("DOMContentLoaded",function(){if(o&&document.body)o.observe(document.body);z();});window.addEventListener("load",z);var K=[];window.addEventListener("message",function(e){var d=e.data,p=d&&d.params;if(e.source===window.parent&&d&&d.jsonrpc==="2.0"&&d.method==="##,
        &rt::json::quote(HTML_RENDER_SHORTCUTS_METHOD),
        r##"&&p&&Array.isArray(p.shortcuts))K=p.shortcuts;});window.addEventListener("keydown",function(e){var t=e.composedPath()[0],l=(e.key||"").toLowerCase(),f,m=function(s){return s&&s.metaKey===e.metaKey&&s.ctrlKey===e.ctrlKey&&s.shiftKey===e.shiftKey&&s.altKey===e.altKey&&(s.key===l||(!!s.code&&s.code===e.code));};if(!e.isTrusted||e.isComposing||t&&(t.isContentEditable||/^(?:INPUT|TEXTAREA|SELECT)$/.test(t.tagName))||!K.some(m))return;f=function(v){window.removeEventListener("keydown",f);if(v!==e||e.defaultPrevented)return;e.preventDefault();window.parent.postMessage({jsonrpc:"2.0",method:"##,
        &rt::json::quote(HTML_RENDER_KEY_DOWN_METHOD),
        r##",params:{key:e.key,code:e.code,metaKey:e.metaKey,ctrlKey:e.ctrlKey,shiftKey:e.shiftKey,altKey:e.altKey,repeat:e.repeat}},"*");};window.addEventListener("keydown",f);setTimeout(function(){window.removeEventListener("keydown",f);});},true);}})();"##,
    ]
    .concat()
});

/// `markup` is the page with its inert parts blanked ([`blank_non_markup`]).
fn bootstrap_markup(markup: &str) -> String {
    let dark = html_render_stock_theme(HtmlRenderAppearance::Dark, None);
    let light = html_render_stock_theme(HtmlRenderAppearance::Light, None);
    // Without a client-provided theme (a direct download, a headless preview with no fragment) the page follows the OS
    // appearance.
    let default_css = format!("{}@media (prefers-color-scheme: light){{{}}}{BASE_CSS}", root_rule(&dark), root_rule(&light));
    let has_charset = rt::re!(r"<meta\s[^>]*charset", "i").test(&rt::str16::slice(markup, 0, 4096));
    let has_viewport = rt::re!(r#"<meta\s[^>]*name\s*=\s*["']?viewport"#, "i").test(markup);
    [
        if has_charset { "" } else { r#"<meta charset="utf-8">"# },
        if has_viewport { "" } else { r#"<meta name="viewport" content="width=device-width, initial-scale=1">"# },
        &format!(r#"<style id="orq-theme">{default_css}</style>"#),
        &format!("<script>{}</script>", *BOOTSTRAP_SCRIPT),
    ]
    .concat()
}

/// The end tag of a raw-text element, by its lower-case name.
fn raw_text_end(name: &str) -> Option<&'static rt::Regex> {
    Some(match name {
        "script" => rt::re!(r"<\/script\s*>", "i"),
        "style" => rt::re!(r"<\/style\s*>", "i"),
        "textarea" => rt::re!(r"<\/textarea\s*>", "i"),
        "title" => rt::re!(r"<\/title\s*>", "i"),
        "xmp" => rt::re!(r"<\/xmp\s*>", "i"),
        "iframe" => rt::re!(r"<\/iframe\s*>", "i"),
        "noembed" => rt::re!(r"<\/noembed\s*>", "i"),
        "noframes" => rt::re!(r"<\/noframes\s*>", "i"),
        "noscript" => rt::re!(r"<\/noscript\s*>", "i"),
        _ => return None,
    })
}

/// `html` with comments and raw-text elements blanked. TS does it with one regex,
/// `<!--[\s\S]*?(?:-->|$)|<(script|…)\b[\s\S]*?(?:<\/\1\s*>|$)|<plaintext\b[\s\S]*$`; here each opening is found, then its
/// end, because the regex engine compares `\1` with case even under `i`, and scans to the end of the text for every lazy
/// `[\s\S]*?` (quadratic on a page of many scripts).
fn blank_raw_text(html: &str) -> String {
    let mut scan = String::with_capacity(html.len());
    let mut at = 0;
    let openings = rt::re!(r"<!--|<(?:(script|style|textarea|title|xmp|iframe|noembed|noframes|noscript)|plaintext)\b", "gi");
    for opening in openings.match_all(html) {
        let (start, content) = (opening.start(), opening.end());
        // Inside what the last opening blanked.
        if start < at {
            continue;
        }
        let end = if opening.text() == "<!--" {
            html.get(content..).and_then(|rest| rest.find("-->")).map(|found| content + found + "-->".len())
        } else {
            raw_text_end(&opening.str(1).to_ascii_lowercase()).and_then(|end| end.exec_from(html, content)).map(|found| found.end())
        }
        .unwrap_or(html.len());
        scan.push_str(html.get(at..start).unwrap_or(""));
        scan.push_str(&" ".repeat(rt::str16::len(html.get(start..end).unwrap_or(""))));
        at = end;
    }
    scan.push_str(html.get(at..).unwrap_or(""));
    scan
}

/// Comments, raw text, and template contents are blanked to the same length in UTF-16 units, so offsets still line up (in
/// units, not bytes) and inert tags cannot receive the bootstrap.
fn blank_non_markup(html: &str) -> String {
    let scan = blank_raw_text(html);
    let blank = |from: usize, to: usize| " ".repeat(rt::str16::len(scan.get(from..to).unwrap_or("")));
    // Byte offsets into `scan`; every one is next to a `<` or a `>`.
    let mut out = String::with_capacity(scan.len());
    let (mut depth, mut start, mut at) = (0usize, 0usize, 0usize);
    for found in rt::re!(r"<(\/?)template(?:\s[^>]*)?\/?>", "gi").match_all(&scan) {
        if found.str(1).is_empty() {
            if depth == 0 {
                start = found.start();
            }
            depth += 1;
        } else if depth > 0 {
            depth -= 1;
            if depth == 0 {
                let end = found.end();
                out.push_str(scan.get(at..start).unwrap_or(""));
                out.push_str(&blank(start, end));
                at = end;
            }
        }
    }
    if depth > 0 {
        out.push_str(scan.get(at..start).unwrap_or(""));
        out.push_str(&blank(start, scan.len()));
        at = scan.len();
    }
    out.push_str(scan.get(at..).unwrap_or(""));
    out
}

/// Inserts the theme bootstrap at the start of the document head, so a page's own styles and scripts come after it.
pub fn inject_html_render_bootstrap(html: &str) -> String {
    let scan = blank_non_markup(html);
    let markup = bootstrap_markup(&scan);
    // `scan` lines up with `html` in UTF-16 units.
    let split = |units: usize| html.split_at_checked(rt::str16::byte_index(html, units)).unwrap_or((html, ""));
    if let Some(head_open) = rt::re!(r"<head(?:\s[^>]*)?>", "i").exec(&scan) {
        let (before, after) = split(head_open.last_index());
        return format!("{before}{markup}{after}");
    }
    if let Some(html_open) = rt::re!(r"<html(?:\s[^>]*)?>", "i").exec(&scan) {
        let (before, after) = split(html_open.last_index());
        return format!("{before}<head>{markup}</head>{after}");
    }
    if let Some(doctype) = rt::re!(r"^\s*<!doctype[^>]*>", "i").exec(html) {
        let (before, after) = split(doctype.last_index());
        return format!("{before}<head>{markup}</head>{after}");
    }
    format!("<!doctype html><head>{markup}</head>{html}")
}

// --- Serving ---

/// The CSP every served page carries (spec §2.2): an opaque origin, scripts and forms, popups and downloads; no modals, no
/// same-origin, no top navigation. The web's Caddy adds `frame-ancestors 'self'` on its own.
pub const HTML_RENDER_CONTENT_SECURITY_POLICY: &str = "sandbox allow-scripts allow-forms allow-popups allow-downloads";

/// A signed page URL lives at most this long (spec §2.2).
pub const HTML_RENDER_URL_MAX_LIFETIME_MS: i64 = 15 * 60_000;
/// A frame mounting with less life than this left on a cached URL mints a new one.
pub const HTML_RENDER_URL_MIN_REMAINING_MS: i64 = 5 * 60_000;

#[cfg(test)]
#[path = "html_render_test.rs"]
mod html_render_test;
