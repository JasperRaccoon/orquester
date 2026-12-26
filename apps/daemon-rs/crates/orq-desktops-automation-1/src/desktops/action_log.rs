//! Port of apps/daemon/src/desktops/action-log.ts
//!
//! Each desktop's action log: the last `DESKTOP_ACTION_LOG_LIMIT` automation actions, reads included, in memory only (a restart
//! starts it empty; it goes when the desktop closes), oldest first. The automation service appends a row for every action and sends
//! it out as `desktop.action`. Typed text is kept cut to 60 characters; clipboard contents never are.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DESKTOP_ACTION_LOG_LIMIT, DesktopActionEntry, DesktopActionKind, DesktopActor, DesktopModifier, DesktopMouseButton, DesktopPoint, DesktopScrollDirection, DesktopWaitFor,
};
use rt::{date::Date, re, str16};
use std::cell::RefCell;
use std::rc::Rc;

/// A row before the log stamps it: a [`DesktopActionEntry`] without `id` and `at`.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopActionDraft {
    pub actor: DesktopActor,
    pub kind: DesktopActionKind,
    pub summary: String,
    pub point: Option<DesktopPoint>,
    pub to: Option<DesktopPoint>,
    pub button: Option<DesktopMouseButton>,
    pub count: Option<i64>,
    pub direction: Option<DesktopScrollDirection>,
    pub text: Option<String>,
    pub keys: Option<String>,
    pub screenshot_id: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
}
impl DesktopActionDraft {
    /// The required fields; the rest absent.
    pub fn new(actor: DesktopActor, kind: DesktopActionKind, summary: impl Into<String>, ok: bool) -> Self {
        Self {
            actor,
            kind,
            summary: summary.into(),
            point: None,
            to: None,
            button: None,
            count: None,
            direction: None,
            text: None,
            keys: None,
            screenshot_id: None,
            ok,
            error: None,
        }
    }
}

const SUMMARY_MAX_CHARS: usize = 200;
/// What a `type` row keeps of the text (in its summary too).
pub const DESKTOP_LOGGED_TEXT_MAX_CHARS: usize = 60;

/// [`DesktopActionLog::new`]'s options.
#[derive(Clone, Default)]
pub struct DesktopActionLogOptions {
    /// Default: the current time.
    pub now: Option<Rc<dyn Fn() -> Date>>,
}

/// The logs of every desktop, by desktop id.
pub struct DesktopActionLog {
    options: DesktopActionLogOptions,
    logs: RefCell<IndexMap<String, Vec<DesktopActionEntry>>>,
}
impl DesktopActionLog {
    /// An empty log.
    pub fn new(options: DesktopActionLogOptions) -> Self {
        Self { options, logs: RefCell::default() }
    }

    /// Append a row (stamped with an id and time; the summary one short line); returns it.
    pub fn append(&self, desktop_id: &str, draft: DesktopActionDraft) -> DesktopActionEntry {
        let summary = re!(r"\s+", "g").replace(&draft.summary, " ");
        let summary = str16::trim(&summary);
        let now = self.options.now.as_ref().map_or_else(Date::now, |now| now());
        let entry = DesktopActionEntry {
            id: rt::crypto::random_uuid(),
            at: now.to_iso_string().unwrap_or_default(),
            actor: draft.actor,
            kind: draft.kind,
            summary: if str16::len(summary) > SUMMARY_MAX_CHARS { format!("{}…", str16::slice(summary, 0, SUMMARY_MAX_CHARS as i64 - 1)) } else { summary.into() },
            point: draft.point,
            to: draft.to,
            button: draft.button,
            count: draft.count,
            direction: draft.direction,
            text: draft.text,
            keys: draft.keys,
            screenshot_id: draft.screenshot_id,
            ok: draft.ok,
            error: draft.error,
        };
        let mut logs = self.logs.borrow_mut();
        let log = logs.entry(desktop_id.into()).or_default();
        log.push(entry.clone());
        if log.len() > DESKTOP_ACTION_LOG_LIMIT {
            log.drain(..log.len() - DESKTOP_ACTION_LOG_LIMIT);
        }
        entry
    }

    /// The desktop's rows, oldest first (a copy).
    pub fn list(&self, desktop_id: &str) -> Vec<DesktopActionEntry> {
        self.logs.borrow().get(desktop_id).cloned().unwrap_or_default()
    }

    /// The desktop closed: its log goes.
    pub fn forget(&self, desktop_id: &str) {
        self.logs.borrow_mut().shift_remove(desktop_id);
    }
}

// Summaries ("Clicked at 412, 300", "Typed “hello”", "Pressed Ctrl+Shift+T").

/// [`DesktopActionFacts::wait`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopActionWaitFacts {
    pub r#for: DesktopWaitFor,
    pub waited_ms: i64,
    pub timed_out: bool,
}

/// What a summary is made of: the action as run, coordinates in display pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopActionFacts {
    pub kind: DesktopActionKind,
    pub point: Option<DesktopPoint>,
    pub to: Option<DesktopPoint>,
    pub button: Option<DesktopMouseButton>,
    pub count: Option<i64>,
    pub modifiers: Option<Vec<DesktopModifier>>,
    pub direction: Option<DesktopScrollDirection>,
    pub amount: Option<i64>,
    pub keys: Option<String>,
    pub repeat: Option<i64>,
    /// type: the text (cut here); clipboard_set: only its length is told.
    pub text: Option<String>,
    pub wait: Option<DesktopActionWaitFacts>,
}
impl DesktopActionFacts {
    /// `{ kind }`: the base for `DesktopActionFacts { point: …, ..DesktopActionFacts::new(…) }`.
    pub fn new(kind: DesktopActionKind) -> Self {
        Self {
            kind,
            point: None,
            to: None,
            button: None,
            count: None,
            modifiers: None,
            direction: None,
            amount: None,
            keys: None,
            repeat: None,
            text: None,
            wait: None,
        }
    }
}

fn modifier_label(modifier: DesktopModifier) -> &'static str {
    match modifier {
        DesktopModifier::Ctrl => "Ctrl",
        DesktopModifier::Shift => "Shift",
        DesktopModifier::Alt => "Alt",
        DesktopModifier::Super => "Super",
    }
}

/// Key names (lower case) as a person reads them; anything else is kept as given (X keysym names are case-sensitive).
fn key_label(lower: &str) -> Option<&'static str> {
    Some(match lower {
        "ctrl" | "control" => "Ctrl",
        "shift" => "Shift",
        "alt" | "option" => "Alt",
        "super" | "cmd" | "meta" | "win" => "Super",
        "enter" => "Enter",
        "return" => "Return",
        "esc" | "escape" => "Esc",
        "tab" => "Tab",
        "space" => "Space",
        "backspace" => "Backspace",
        "delete" | "del" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" | "page_up" => "PageUp",
        "pagedown" | "page_down" => "PageDown",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "menu" => "Menu",
        "print" => "Print",
        "capslock" => "CapsLock",
        _ => return None,
    })
}

/// "ctrl+shift+t" → "Ctrl+Shift+T", "alt+f4" → "Alt+F4".
pub fn key_combo_label(keys: &str) -> String {
    let mut parts: Vec<&str> = keys.split('+').filter(|part| !part.is_empty()).collect();
    // A trailing "+" names the plus key itself ("ctrl++").
    if keys.ends_with('+') {
        parts.push("+");
    }
    let labels: Vec<String> = parts
        .into_iter()
        .map(|part| {
            let lower = part.to_lowercase();
            match key_label(&lower) {
                Some(label) => label.into(),
                None if re!(r"^f\d{1,2}$").test(&lower) || part.chars().count() == 1 => part.to_uppercase(),
                None => part.into(),
            }
        })
        .collect();
    labels.join("+")
}

/// The first [`DESKTOP_LOGGED_TEXT_MAX_CHARS`] characters of typed text (code points: never split inside one).
pub fn logged_text(text: &str) -> String {
    if text.chars().count() <= DESKTOP_LOGGED_TEXT_MAX_CHARS {
        return text.into();
    }
    text.chars().take(DESKTOP_LOGGED_TEXT_MAX_CHARS - 1).chain(['…']).collect()
}

fn at(point: Option<DesktopPoint>) -> String {
    let DesktopPoint { x, y } = point.unwrap_or_default();
    format!("{x}, {y}")
}

fn seconds(ms: i64) -> String {
    let value = rt::num::to_fixed(ms as f64 / 1000.0, 1);
    format!("{} s", value.strip_suffix(".0").unwrap_or(&value))
}

fn with_modifiers(text: String, modifiers: Option<&[DesktopModifier]>) -> String {
    match modifiers {
        Some(held) if !held.is_empty() => format!("{text} with {}", held.iter().map(|modifier| modifier_label(*modifier)).collect::<Vec<_>>().join("+")),
        _ => text,
    }
}

fn click_word(button: DesktopMouseButton, count: i64) -> &'static str {
    match (count, button) {
        (3, DesktopMouseButton::Left) => "Triple-clicked",
        (3, DesktopMouseButton::Right) => "Triple-right-clicked",
        (3, DesktopMouseButton::Middle) => "Triple-middle-clicked",
        (2, DesktopMouseButton::Left) => "Double-clicked",
        (2, DesktopMouseButton::Right) => "Double-right-clicked",
        (2, DesktopMouseButton::Middle) => "Double-middle-clicked",
        (_, DesktopMouseButton::Left) => "Clicked",
        (_, DesktopMouseButton::Right) => "Right-clicked",
        (_, DesktopMouseButton::Middle) => "Middle-clicked",
    }
}

/// The log line of a successful action.
pub fn action_summary(facts: &DesktopActionFacts) -> String {
    let button = facts.button.unwrap_or(DesktopMouseButton::Left);
    let point = || at(facts.point);
    let modifiers = facts.modifiers.as_deref();
    match facts.kind {
        DesktopActionKind::Screenshot => "Took a screenshot".into(),
        DesktopActionKind::Wait => {
            let wait = facts.wait.unwrap_or(DesktopActionWaitFacts { r#for: DesktopWaitFor::Idle, waited_ms: 0, timed_out: false });
            let what = if wait.r#for == DesktopWaitFor::Idle { "settle" } else { "change" };
            format!("Waited {} for the screen to {what}{}", seconds(wait.waited_ms), if wait.timed_out { " (timed out)" } else { "" })
        }
        DesktopActionKind::Move => format!("Moved the pointer to {}", point()),
        DesktopActionKind::Click => with_modifiers(format!("{} at {}", click_word(button, facts.count.unwrap_or(1)), point()), modifiers),
        DesktopActionKind::MouseDown => format!("Pressed the {button} button at {}", point()),
        DesktopActionKind::MouseUp => format!("Released the {button} button at {}", point()),
        DesktopActionKind::Drag => with_modifiers(format!("Dragged from {} to {}", point(), at(facts.to)), modifiers),
        DesktopActionKind::Scroll => {
            let direction = facts.direction.map_or("", |direction| direction.as_str());
            with_modifiers(format!("Scrolled {direction} {} at {}", facts.amount.unwrap_or(3), point()), modifiers)
        }
        DesktopActionKind::Key => {
            let repeat = facts.repeat.unwrap_or(1);
            let times = if repeat > 1 { format!(" ×{repeat}") } else { String::new() };
            format!("Pressed {}{times}", key_combo_label(facts.keys.as_deref().unwrap_or("")))
        }
        DesktopActionKind::Type => format!("Typed “{}”", logged_text(facts.text.as_deref().unwrap_or(""))),
        DesktopActionKind::ClipboardGet => "Read the clipboard".into(),
        DesktopActionKind::ClipboardSet => {
            let length = facts.text.as_deref().unwrap_or("").chars().count();
            format!("Set the clipboard ({length} character{})", if length == 1 { "" } else { "s" })
        }
    }
}

/// `FAILED[kind]`.
fn failed_words(kind: DesktopActionKind) -> &'static str {
    match kind {
        DesktopActionKind::Screenshot => "take a screenshot",
        DesktopActionKind::Wait => "wait for the screen",
        DesktopActionKind::Move => "move the pointer",
        DesktopActionKind::Click => "click",
        DesktopActionKind::MouseDown => "press a mouse button",
        DesktopActionKind::MouseUp => "release a mouse button",
        DesktopActionKind::Drag => "drag",
        DesktopActionKind::Scroll => "scroll",
        DesktopActionKind::Key => "press keys",
        DesktopActionKind::Type => "type",
        DesktopActionKind::ClipboardGet => "read the clipboard",
        DesktopActionKind::ClipboardSet => "set the clipboard",
    }
}

/// The log line of an action that failed or was refused (its error goes in the row's `error`).
pub fn failed_action_summary(kind: DesktopActionKind, keys: Option<&str>) -> String {
    match keys {
        Some(keys) if kind == DesktopActionKind::Key && !keys.is_empty() => format!("Could not press {}", key_combo_label(keys)),
        _ => format!("Could not {}", failed_words(kind)),
    }
}
