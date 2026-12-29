//! Port of apps/daemon/src/browser-pick.ts: the in-page element picker and focus watcher, and the daemon-side clamp of what
//! the picker reports.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    BrowserPickPage, BrowserPickPayload, BrowserPickRect, BrowserPickTarget, BrowserPickTargetAccessibility, BrowserPickViewport, BrowserViewportMode,
};
use rt::json::{self, Value};
use rt::url::Url;
use rt::{num, str16};

// Hard budgets: the page is hostile, so everything it reports is clamped again here whatever the in-page script promised.
const HTML_SNIPPET_MAX: usize = 4096;
const TEXT_SNIPPET_MAX: usize = 400;
const SELECTOR_MAX: usize = 512;
const ELEMENT_PATH_MAX: usize = 512;
const ATTR_VALUE_MAX: usize = 256;
const MAX_CLASSES: usize = 24;
const MAX_REACT_COMPONENTS: usize = 8;
/// Bytes of the PNG a pick may carry.
pub const SCREENSHOT_MAX_BYTES: usize = 2 * 1024 * 1024;

const ATTR_ALLOW: &[&str] =
    &["id", "class", "name", "type", "role", "href", "src", "alt", "title", "placeholder", "for", "action", "method"];

const STYLE_PROPS: &[&str] = &[
    "display",
    "position",
    "width",
    "height",
    "margin",
    "padding",
    "color",
    "background-color",
    "border",
    "border-radius",
    "font-family",
    "font-size",
    "font-weight",
    "line-height",
    "text-align",
    "z-index",
];

/// The two spellings of a double quote: raw, or as outerHTML writes it inside an attribute.
const QUOTE: &str = r##"(?:"|&(?:quot|#34);)"##;
/// A key's or value's quote, escaped any number of times.
const QUOTE_MARK: &str = r##"\\*(?:["']|&(?:quot|#3[49]);)"##;
/// What a cookie's value may hold besides plain characters: an escape; a string that opens after a separator (JSON, "x y"); a quote
/// inside a word. Any other quote encloses the header and ends it.
const COOKIE_UNIT: &str = r##"\\[^\n<]|(?<=[={\[,:(\s])(?:"[^"\n<]*(?:"|(?=[\n<]|$))|'[^'\n<]*(?:'|(?=[\n<]|$)))|(?<![={\[,:(\s])["'](?=[^\s>,)\]}])"##;
/// After the key, which may be quoted: an Authorization's scheme word and value (`k=v` parameters included), a Cookie header's every
/// pair (up to the last `; name=` of its line, spaces or not), or one value, quoted or a run. A run may follow a space, an auth scheme
/// word or a quote; a space before a tag ("Password: <input") has none. A quoted value may be cut off by the text's end.
fn secret_pattern() -> String {
    // An Authorization parameter's quoted value, its closing quote included unless the text was cut off before it.
    let auth_quoted = format!(r##"\\*(?:"[^"<]*(?:"|$)|&(?:quot|#34);(?:(?!{QUOTE})[^<])*(?:&(?:quot|#34);)?)"##);
    let pair = format!(r##"(?=[^\s"'<])(?:{COOKIE_UNIT}|(?<=[{{\[,:])[^\S\n]+(?=[^\s<])|[^\s;\\"'<])+"##);
    // A value whose quote is escaped (group 4 its backslashes, group 5 the quote): up to that quote behind no more backslashes. Behind
    // more, a quote belongs to the value. A plain double quote behind no more encloses the value and ends it too.
    let end = format!(r##"(?:\5|{QUOTE})"##);
    let escaped_value =
        format!(r##"(\\+)(["']|&(?:quot|#3[49]);)(?=[^\s>"'<])(?:\4\\+{end}|\\+(?!\\|{end})|(?!{end})[^\\<])*(?=\\*{end}|$)"##);
    [
        format!(r##"(authorization)["']?\s*[=:]\s*[^\s&"'<]+[^\S\n]+(?:(?:[^\s,"'<=]*=)?{auth_quoted}|[^\s,"'<]+)(?:\s*,\s*[^\s,"'<=]+=(?:{auth_quoted}|[^\s,"'<]*))*|"##),
        format!(r##"(cookie)["']?\s*:\s*(?=[^\s;"'<])(?:(?:{COOKIE_UNIT}|[^\n\\"'<])*;[^\S\n]*(?=[^\s;"'<=]*=))?{pair}(?:(?:;[^\S\n]*)+{pair})*|"##),
        format!(r##"(access_token|api[_-]?key|authorization|cookie|csrf|password|secret|bearer|session[_-]?id)(?:{QUOTE_MARK})?\s*[=:](?:\s*(?:"##),
        r##""(?=[^\s>"'<])(?:\\.|[^"\\<])*(?="|$)|"##.to_owned(),
        r##"'(?=[^\s>"'<])(?:\\.|[^'\\<])*(?='|$)|"##.to_owned(),
        format!(r##"&(?:quot|#34);(?=[^\s>"'<])(?:\\.|(?!{QUOTE})[^\\<])*(?={QUOTE}|$)|"##),
        format!(r##"&#39;(?=[^\s>"'<])(?:\\.|(?!&#39;|{QUOTE})[^\\<])*(?=&#39;|{QUOTE}|$)|{escaped_value})"##),
        format!(r##"|(?:\s*(?:bearer|basic|token)\s+|\s+(?=[^<]))?(?:{QUOTE_MARK}(?=[^\s>"'<]))?[^&\s"']*)"##),
    ]
    .concat()
}
/// More than any field keeps, so that a hostile page's text cannot keep the pattern busy.
const REDACT_MAX: usize = 4 * HTML_SNIPPET_MAX;

/// Without C0 and C1 control characters, `\t` and `\n` excepted: the picked payload is delivered into a PTY as a bracketed paste,
/// and a raw ESC in page text (`\x1b[201~`) would end the paste and let the bytes after it run as typed keystrokes.
fn strip_control(value: &str) -> String {
    rt::re!(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]", "g").replace(value, "")
}
/// A string of at most `max` characters; "" for anything else. Redacted BEFORE the cut: the replacement can't push it over `max`,
/// and a secret across the cut is still caught whole.
fn text(value: Option<&Value>, max: usize) -> String {
    let Some(value) = value.and_then(Value::as_str) else { return String::new() };
    let secret = rt::re!(&secret_pattern(), "gi");
    let read = strip_control(value);
    str16::head(&secret.replace(str16::head(&read, REDACT_MAX), "$1$2$3=<redacted>"), max).to_owned()
}
fn round(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).filter(|n| n.is_finite()).map_or(0.0, num::round)
}
fn strip_url(value: Option<&Value>) -> String {
    let url = value.and_then(Value::as_str).and_then(|value| Url::parse(value).ok());
    url.map_or_else(String::new, |url| format!("{}{}", url.origin(), url.pathname()))
}
/// `typeof value === "object" && value !== null`.
fn is_object(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

/// Re-validate a raw payload reported by the in-page picker script. A fresh object built field by field, or `None` when the
/// shape is not salvageable. The screenshot is attached later by the manager (it comes from CDP, not from the page).
pub fn clamp_browser_pick_payload(raw: &Value) -> Option<BrowserPickPayload> {
    let (page, target) = (raw.get("page")?, raw.get("target")?);
    if !is_object(page) || !is_object(target) {
        return None;
    }
    // Checked before anything is built.
    let selector = target.get("selector").filter(|v| v.is_string())?;
    let tag_name = target.get("tagName").filter(|v| v.is_string())?;

    let mut attributes = IndexMap::new();
    if let Some(own) = json::get_object(target, &["attributes"]) {
        for (name, value) in own {
            let key = name.to_lowercase();
            if ATTR_ALLOW.contains(&key.as_str()) || key.starts_with("aria-") {
                attributes.insert(key, text(Some(value), ATTR_VALUE_MAX));
            }
        }
    }
    let mut computed_styles = IndexMap::new();
    for prop in STYLE_PROPS {
        if let Some(value) = json::get_str(target, &["computedStyles", prop]) {
            computed_styles.insert((*prop).to_owned(), str16::head(&strip_control(value), 128).to_owned());
        }
    }
    let rect = |side: &str| round(json::get(target, &["rectViewport", side]));
    let list = |key: &str, max: usize| {
        json::get_array(target, &[key]).map(|list| list.iter().take(max).map(|item| text(Some(item), 96)).collect::<Vec<_>>())
    };
    let clamped = BrowserPickTarget {
        tag_name: text(Some(tag_name), 64).to_lowercase(),
        selector: text(Some(selector), SELECTOR_MAX),
        element_path: text(target.get("elementPath"), ELEMENT_PATH_MAX),
        css_classes: list("cssClasses", MAX_CLASSES).unwrap_or_default(),
        attributes,
        computed_styles,
        rect_viewport: BrowserPickRect { x: rect("x"), y: rect("y"), width: rect("width"), height: rect("height") },
        accessibility: BrowserPickTargetAccessibility {
            role: text(json::get(target, &["accessibility", "role"]), 64),
            name: text(json::get(target, &["accessibility", "name"]), 200),
        },
        react_source: target.get("reactSource").filter(|v| v.as_str().is_some_and(|s| !s.is_empty())).map(|v| text(Some(v), 300)),
        react_components: list("reactComponents", MAX_REACT_COMPONENTS).filter(|list| !list.is_empty()),
        text_snippet: text(target.get("textSnippet"), TEXT_SNIPPET_MAX),
        html_snippet: text(target.get("htmlSnippet"), HTML_SNIPPET_MAX),
    };
    let mobile = page.get("viewportMode").and_then(Value::as_str) == Some("mobile");
    Some(BrowserPickPayload {
        page: BrowserPickPage {
            url: strip_url(page.get("url")),
            title: text(page.get("title"), 200),
            viewport: BrowserPickViewport {
                width: round(json::get(page, &["viewport", "width"])),
                height: round(json::get(page, &["viewport", "height"])),
            },
            viewport_mode: if mobile { BrowserViewportMode::Mobile } else { BrowserViewportMode::Desktop },
        },
        target: clamped,
        screenshot_base64: None,
    })
}

/// In-page focus watcher: reports whether the active element is text-editable through the CDP binding
/// `window.__orquesterFocus` ("1"/"0"). Installed for the page's whole life (new-document and current document); it drives the
/// mobile client's automatic soft keyboard. The payload is page-controlled, but only ever compared to the literal "1".
pub const FOCUS_WATCH_SCRIPT: &str = r###"
(() => {
  if (window.__orqFocusWatch) return;
  window.__orqFocusWatch = 1;
  const NON_TEXT = /^(button|checkbox|radio|submit|reset|file|image|range|color|hidden)$/i;
  function editable(el) {
    if (!el) return false;
    if (el.isContentEditable) return true;
    const tag = el.tagName;
    if (tag === "TEXTAREA") return !el.disabled && !el.readOnly;
    if (tag === "INPUT") return !el.disabled && !el.readOnly && !NON_TEXT.test(el.type || "text");
    return false;
  }
  let last = null, timer = null;
  function check() {
    const v = editable(document.activeElement) ? "1" : "0";
    if (v === last) return;
    last = v;
    try { window.__orquesterFocus(v); } catch (e) {}
  }
  function queue() {
    clearTimeout(timer);
    timer = setTimeout(check, 50);
  }
  document.addEventListener("focusin", queue, true);
  document.addEventListener("focusout", queue, true);
})();
"###;

/// Expression evaluated to arm or disarm the picker after [`PICKER_SCRIPT`] is installed.
pub fn arm_picker_expression(on: bool) -> String {
    format!("window.__orqPicker && window.__orqPicker.{}()", if on { "arm" } else { "disarm" })
}

/// In-page picker: a shadow-DOM overlay that catches clicks; on a click it extracts a budgeted payload and reports it through
/// the CDP binding `window.__orquesterPick`. Installing twice is a no-op. Runs in the page's main world. The two numbers are
/// `HTML_SNIPPET_MAX` and `TEXT_SNIPPET_MAX`.
pub const PICKER_SCRIPT: &str = concat!(
    r###"
(() => {
  if (window.__orqPicker) return;
  const MAXH = "###,
    4096,
    r###", MAXT = "###,
    400,
    r###";
  let host = null, box = null, label = null, current = null, armed = false;

  function ensureOverlay() {
    if (host) return;
    host = document.createElement("div");
    host.style.cssText = "position:fixed;inset:0;z-index:2147483647;cursor:crosshair;";
    const root = host.attachShadow({ mode: "open" });
    box = document.createElement("div");
    box.style.cssText = "position:fixed;pointer-events:none;border:2px solid #38bdf8;background:rgba(56,189,248,.15);";
    label = document.createElement("div");
    label.style.cssText = "position:fixed;pointer-events:none;background:#0c4a6e;color:#e0f2fe;font:11px monospace;padding:2px 6px;border-radius:3px;max-width:60vw;overflow:hidden;white-space:nowrap;";
    root.append(box, label);
    host.addEventListener("mousemove", onMove, true);
    host.addEventListener("click", onClick, true);
    host.addEventListener("contextmenu", (e) => { e.preventDefault(); disarm(); }, true);
  }

  function under(x, y) {
    host.style.pointerEvents = "none";
    const el = document.elementFromPoint(x, y);
    host.style.pointerEvents = "all";
    return el && el !== document.documentElement && el !== document.body ? el : null;
  }

  function onMove(e) {
    current = under(e.clientX, e.clientY);
    if (!current) { box.style.display = label.style.display = "none"; return; }
    const r = current.getBoundingClientRect();
    box.style.display = "block";
    box.style.left = r.left + "px"; box.style.top = r.top + "px";
    box.style.width = r.width + "px"; box.style.height = r.height + "px";
    // Self-calibrate against page zoom / root scale. Apps that set a global
    // "zoom:" (or transform scale) on html/body/#root put the overlay's
    // styling space and getBoundingClientRect space out of sync, so the
    // highlight lands offset and mis-sized. Both the target rect r and the
    // just-placed box are measured with the SAME API in the SAME space, so
    // the discrepancy is a linear map: fix scale first, then any residual
    // translation. No-ops (0 extra style writes) on unzoomed pages.
    let f = 1;
    const b1 = box.getBoundingClientRect();
    if (r.width > 0 && b1.width > 0 && Math.abs(b1.width - r.width) > 0.5) {
      f = b1.width / r.width;
      box.style.left = r.left / f + "px"; box.style.top = r.top / f + "px";
      box.style.width = r.width / f + "px"; box.style.height = r.height / f + "px";
    }
    const b2 = box.getBoundingClientRect();
    if (Math.abs(b2.left - r.left) > 0.5 || Math.abs(b2.top - r.top) > 0.5) {
      box.style.left = (parseFloat(box.style.left) + (r.left - b2.left) / f) + "px";
      box.style.top = (parseFloat(box.style.top) + (r.top - b2.top) / f) + "px";
    }
    const boxLeft = parseFloat(box.style.left);
    const boxTop = parseFloat(box.style.top);
    label.style.display = "block";
    label.style.left = boxLeft + "px";
    label.style.top = (boxTop > 24 ? boxTop - 22 : boxTop + r.height / f + 4) + "px";
    label.textContent = current.tagName.toLowerCase()
      + (current.id ? "#" + current.id : "")
      + " " + Math.round(r.width) + "×" + Math.round(r.height);
  }

  function cssPath(el) {
    // Bottom-up unique selector: prefer #id; else tag:nth-of-type, verified unique.
    if (el.id) return "#" + CSS.escape(el.id);
    const parts = [];
    let node = el;
    while (node && node.nodeType === 1 && node !== document.body) {
      let part = node.tagName.toLowerCase();
      const parent = node.parentElement;
      if (parent) {
        const same = Array.from(parent.children).filter((c) => c.tagName === node.tagName);
        if (same.length > 1) part += ":nth-of-type(" + (same.indexOf(node) + 1) + ")";
      }
      parts.unshift(part);
      const sel = parts.join(" > ");
      try { if (document.querySelectorAll(sel).length === 1) return sel; } catch {}
      node = parent;
    }
    return parts.join(" > ");
  }

  function readable(el) {
    const parts = [];
    let node = el;
    for (let i = 0; node && node.nodeType === 1 && i < 8; i++, node = node.parentElement) {
      parts.unshift(node.tagName.toLowerCase()
        + (node.id ? "#" + node.id : "")
        + (node.classList.length ? "." + node.classList[0] : ""));
    }
    return parts.join(" > ");
  }

  function react(el) {
    // Walk React fiber for component names + _debugSource (dev builds only).
    const key = Object.keys(el).find((k) => k.startsWith("__reactFiber$"));
    if (!key) return {};
    const names = []; let source;
    let fiber = el[key];
    for (let i = 0; fiber && i < 30; i++, fiber = fiber.return) {
      const t = fiber.type;
      const name = typeof t === "function" ? (t.displayName || t.name) : null;
      if (name && names.length < 8 && names[names.length - 1] !== name) names.push(name);
      const d = fiber._debugSource;
      if (!source && d && d.fileName) source = d.fileName + ":" + d.lineNumber + ":" + (d.columnNumber ?? 0);
    }
    return { reactSource: source, reactComponents: names.length ? names : undefined };
  }

  // Never ends in half a surrogate pair.
  function head(text, max) { return text.slice(0, max).replace(/[\uD800-\uDBFF]$/, ""); }

  function extract(el) {
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    const styles = {};
    for (const p of ["display","position","width","height","margin","padding","color",
                     "background-color","border","border-radius","font-family","font-size",
                     "font-weight","line-height","text-align","z-index"]) {
      styles[p] = cs.getPropertyValue(p);
    }
    const attrs = {};
    for (const a of el.attributes) attrs[a.name] = a.value;
    const clone = el.cloneNode(true);
    clone.querySelectorAll && clone.querySelectorAll("script,style").forEach((n) => n.remove());
    const rx = react(el);
    return {
      page: {
        url: location.href, title: document.title,
        viewport: { width: innerWidth, height: innerHeight }
      },
      target: {
        tagName: el.tagName, selector: cssPath(el), elementPath: readable(el),
        cssClasses: Array.from(el.classList).slice(0, 24),
        attributes: attrs, computedStyles: styles,
        rectViewport: { x: r.left, y: r.top, width: r.width, height: r.height },
        accessibility: {
          role: el.getAttribute("role") || "",
          name: el.getAttribute("aria-label") || el.getAttribute("alt") || el.getAttribute("title") || ""
        },
        textSnippet: head(el.innerText || "", MAXT),
        htmlSnippet: head(clone.outerHTML || "", MAXH),
        ...rx
      }
    };
  }

  function onClick(e) {
    e.preventDefault(); e.stopPropagation(); e.stopImmediatePropagation();
    if (!current) return;
    let payload;
    try { payload = extract(current); } catch (err) { payload = { error: String(err) }; }
    disarm();
    try { window.__orquesterPick(JSON.stringify(payload)); } catch {}
  }

  function arm() {
    if (armed) return; armed = true;
    ensureOverlay();
    document.documentElement.appendChild(host);
  }
  function disarm() {
    armed = false; current = null;
    if (host && host.parentNode) host.parentNode.removeChild(host);
    if (box) box.style.display = "none";
    if (label) label.style.display = "none";
  }
  window.__orqPicker = { arm, disarm };
})();
"###
);

#[cfg(test)]
#[path = "browser_pick_test.rs"]
mod browser_pick_test;
