//! Port of apps/daemon/src/desktops/action-log.ts
//!
//! Each desktop's action log: the last `DESKTOP_ACTION_LOG_LIMIT` automation actions, reads included, in memory only (a restart
//! starts it empty; it goes when the desktop closes), oldest first. The automation service appends a row for every action and sends
//! it out as `desktop.action`. Typed text is kept cut to 60 characters; clipboard contents never are.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    DesktopActionEntry, DesktopActionKind, DesktopActor, DesktopModifier, DesktopMouseButton, DesktopPoint, DesktopScrollDirection, DesktopWaitFor,
};
use rt::date::Date;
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
        todo!()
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
    todo!()
}

/// The first [`DESKTOP_LOGGED_TEXT_MAX_CHARS`] characters of typed text (code points: never split inside one).
pub fn logged_text(text: &str) -> String {
    todo!()
}

/// The log line of a successful action.
pub fn action_summary(facts: &DesktopActionFacts) -> String {
    todo!()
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
    todo!()
}
