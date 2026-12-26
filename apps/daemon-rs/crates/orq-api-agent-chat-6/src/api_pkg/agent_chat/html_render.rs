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
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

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

/// The height rounded as `Math.round` does, then held to [`HTML_RENDER_MIN_HEIGHT`]..=[`HTML_RENDER_MAX_HEIGHT`].
pub fn clamp_html_render_height(height: f64) -> i64 {
    todo!()
}

/// Whether an attachment id is a published page's (`…-html`). TS takes `unknown`: for a loosely read value,
/// `value.as_str().is_some_and(is_html_render_attachment_id)`.
pub fn is_html_render_attachment_id(value: &str) -> bool {
    todo!()
}

/// A validated, clamped reference, or `None` when `value` is not one.
pub fn read_html_render_reference(value: &Value) -> Option<HtmlRenderReference> {
    todo!()
}

/// Whether two references show the same page at the same sizes (no heights equals an empty list of them).
pub fn html_render_references_equal(left: &HtmlRenderReference, right: &HtmlRenderReference) -> bool {
    todo!()
}

/// The frame height for a page at a frame width: the page's own reported `content_height` when the client has one, else
/// the publish-time measurement for that width. The agent's `height` caps it only when it is below the page's height at
/// the column width (the agent asked for a scrolling frame), or when the page was never measured.
pub fn html_render_frame_height(reference: &HtmlRenderReference, width: f64, content_height: Option<f64>) -> i64 {
    todo!()
}

/// A readable download name: the title without characters file systems reject.
pub fn html_render_file_name(title: &str) -> String {
    todo!()
}

// --- Finding the reference in a tool row, whatever the provider ---

/// The page reference on a tool row of the session tools' `html_render` call, or `None`. The row must carry the host
/// ingestion's provenance marker (`data.sessionTool`), so a user's own server that shares the `orquester` name (or has an
/// `html_render`) never renders a page. The status is the caller's to judge: a failed call carries no reference.
pub fn html_render_reference_of_activity_payload(payload: &Value) -> Option<HtmlRenderReference> {
    todo!()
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

/// Maps a palette to the variables a page styles against (spec §2.3), as hex. `--background` is the thread surface behind
/// the frame; `--accent` is the first lane hue, since every scheme's neutrals are greys. A palette variable that does not
/// read as a triple falls back to the stock palette's for the same mode, so a page always gets every token. `fonts`
/// defaults to [`HTML_RENDER_DEFAULT_FONTS`].
pub fn html_render_theme_from_palette<S: AsRef<str>>(
    read: impl Fn(HtmlRenderPaletteVariable) -> Option<S>,
    appearance: HtmlRenderAppearance,
    fonts: Option<&HtmlRenderFonts>,
) -> HtmlRenderTheme {
    todo!()
}

/// The stock theme for a mode. `fonts` defaults to [`HTML_RENDER_DEFAULT_FONTS`].
pub fn html_render_stock_theme(appearance: HtmlRenderAppearance, fonts: Option<&HtmlRenderFonts>) -> HtmlRenderTheme {
    todo!()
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

/// The content height in a page's `ui/notifications/size-changed` notification.
pub fn read_html_render_content_height(data: &Value) -> Option<f64> {
    todo!()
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
    todo!()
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
    todo!()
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
    todo!()
}

/// The `orq/notifications/shortcuts` notification a client posts into a page: `{jsonrpc, method, params: {shortcuts}}`.
pub fn html_render_shortcuts_message(shortcuts: &[HtmlRenderShortcut]) -> Value {
    todo!()
}

/// The empty result a client sends back for a page's request: `{jsonrpc, id, result: {}}`. `id` is a string or a number.
pub fn html_render_result(id: &Value) -> Value {
    todo!()
}

/// URL fragment that hands a page its theme before first paint: `#orq-theme=<encoded JSON>`.
pub fn html_render_theme_fragment(theme: &HtmlRenderTheme) -> String {
    todo!()
}

/// The `host-context-changed` notification a client posts into a mounted page when the theme changes:
/// `{jsonrpc, method, params: {theme, styles: {variables}}}`.
pub fn html_render_theme_message(theme: &HtmlRenderTheme) -> Value {
    todo!()
}

/// The theme a page's bootstrap would apply from a `host-context-changed` payload: keys must match `^--[a-z0-9-]+$` and
/// values lose `;{}<>`. The bootstrap script inlines the same rule; this is its testable twin.
pub fn sanitize_html_render_theme_variables(variables: &Value) -> IndexMap<String, String> {
    todo!()
}

// --- The bootstrap injected into a published page ---

/// Inserts the theme bootstrap at the start of the document head, so a page's own styles and scripts come after it.
pub fn inject_html_render_bootstrap(html: &str) -> String {
    todo!()
}

// --- Serving ---

/// The CSP every served page carries (spec §2.2): an opaque origin, scripts and forms, popups and downloads; no modals, no
/// same-origin, no top navigation. The web's Caddy adds `frame-ancestors 'self'` on its own.
pub const HTML_RENDER_CONTENT_SECURITY_POLICY: &str = "sandbox allow-scripts allow-forms allow-popups allow-downloads";

/// A signed page URL lives at most this long (spec §2.2).
pub const HTML_RENDER_URL_MAX_LIFETIME_MS: i64 = 15 * 60_000;
/// A frame mounting with less life than this left on a cached URL mints a new one.
pub const HTML_RENDER_URL_MIN_REMAINING_MS: i64 = 5 * 60_000;
