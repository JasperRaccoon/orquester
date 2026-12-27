//! Port of apps/daemon/src/desktops/automation/keys.ts
//!
//! Key names and keysyms for the automation engine's `key` and `type`: combo parsing ("ctrl+shift+t"), the named keys, a table of X
//! keysym names, and the Unicode → keysym rule. Keysym values are from X11's keysymdef.h.
use super::types::{DesktopAutomationError, DesktopAutomationErrorCode};
use orq_api_5::api_pkg::DesktopModifier;
use rt::str16;

/// One key of a combo: a modifier (pressed through the modifier map) or a keysym.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComboKey {
    Modifier { modifier: DesktopModifier },
    Keysym { keysym: u32 },
}

/// X keysym values (TS `Keysym`).
pub mod keysym {
    pub const BACK_SPACE: u32 = 0xff08;
    pub const TAB: u32 = 0xff09;
    pub const RETURN: u32 = 0xff0d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const DELETE: u32 = 0xffff;
    pub const SHIFT_L: u32 = 0xffe1;
    pub const SHIFT_R: u32 = 0xffe2;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const CONTROL_R: u32 = 0xffe4;
    pub const META_L: u32 = 0xffe7;
    pub const META_R: u32 = 0xffe8;
    pub const ALT_L: u32 = 0xffe9;
    pub const ALT_R: u32 = 0xffea;
    pub const SUPER_L: u32 = 0xffeb;
    pub const SUPER_R: u32 = 0xffec;
}

/// The spec's friendly names (matched case-insensitively).
const NAMED_KEYS: &[(&str, u32)] = &[
    ("enter", 0xff0d), ("return", 0xff0d), ("esc", 0xff1b), ("escape", 0xff1b), ("tab", 0xff09), ("space", 0x20), ("backspace", 0xff08),
    ("delete", 0xffff), ("del", 0xffff), ("insert", 0xff63), ("home", 0xff50), ("end", 0xff57), ("pageup", 0xff55), ("page_up", 0xff55),
    ("pagedown", 0xff56), ("page_down", 0xff56), ("up", 0xff52), ("down", 0xff54), ("left", 0xff51), ("right", 0xff53), ("menu", 0xff67),
    ("print", 0xff61), ("capslock", 0xffe5), ("f1", 0xffbe), ("f2", 0xffbf), ("f3", 0xffc0), ("f4", 0xffc1), ("f5", 0xffc2), ("f6", 0xffc3),
    ("f7", 0xffc4), ("f8", 0xffc5), ("f9", 0xffc6), ("f10", 0xffc7), ("f11", 0xffc8), ("f12", 0xffc9), ("f13", 0xffca), ("f14", 0xffcb),
    ("f15", 0xffcc), ("f16", 0xffcd), ("f17", 0xffce), ("f18", 0xffcf), ("f19", 0xffd0), ("f20", 0xffd1), ("f21", 0xffd2), ("f22", 0xffd3),
    ("f23", 0xffd4), ("f24", 0xffd5),
];

/// X keysym names (exact first, then case-insensitive; no two differ only by case): function, keypad, modifier, media and ASCII
/// punctuation keys.
const KEYSYM_NAMES: &[(&str, u32)] = &[
    ("BackSpace", 0xff08), ("Tab", 0xff09), ("Linefeed", 0xff0a), ("Clear", 0xff0b), ("Return", 0xff0d), ("Pause", 0xff13), ("Scroll_Lock", 0xff14),
    ("Sys_Req", 0xff15), ("Escape", 0xff1b), ("Delete", 0xffff), ("Home", 0xff50), ("Left", 0xff51), ("Up", 0xff52), ("Right", 0xff53),
    ("Down", 0xff54), ("Prior", 0xff55), ("Page_Up", 0xff55), ("Next", 0xff56), ("Page_Down", 0xff56), ("End", 0xff57), ("Begin", 0xff58),
    ("Select", 0xff60), ("Print", 0xff61), ("Execute", 0xff62), ("Insert", 0xff63), ("Undo", 0xff65), ("Redo", 0xff66), ("Menu", 0xff67),
    ("Find", 0xff68), ("Cancel", 0xff69), ("Help", 0xff6a), ("Break", 0xff6b), ("Mode_switch", 0xff7e), ("Num_Lock", 0xff7f), ("KP_Space", 0xff80),
    ("KP_Tab", 0xff89), ("KP_Enter", 0xff8d), ("KP_Home", 0xff95), ("KP_Left", 0xff96), ("KP_Up", 0xff97), ("KP_Right", 0xff98), ("KP_Down", 0xff99),
    ("KP_Prior", 0xff9a), ("KP_Page_Up", 0xff9a), ("KP_Next", 0xff9b), ("KP_Page_Down", 0xff9b), ("KP_End", 0xff9c), ("KP_Begin", 0xff9d),
    ("KP_Insert", 0xff9e), ("KP_Delete", 0xff9f), ("KP_Equal", 0xffbd), ("KP_Multiply", 0xffaa), ("KP_Add", 0xffab), ("KP_Separator", 0xffac),
    ("KP_Subtract", 0xffad), ("KP_Decimal", 0xffae), ("KP_Divide", 0xffaf), ("KP_0", 0xffb0), ("KP_1", 0xffb1), ("KP_2", 0xffb2), ("KP_3", 0xffb3),
    ("KP_4", 0xffb4), ("KP_5", 0xffb5), ("KP_6", 0xffb6), ("KP_7", 0xffb7), ("KP_8", 0xffb8), ("KP_9", 0xffb9), ("F1", 0xffbe), ("F2", 0xffbf),
    ("F3", 0xffc0), ("F4", 0xffc1), ("F5", 0xffc2), ("F6", 0xffc3), ("F7", 0xffc4), ("F8", 0xffc5), ("F9", 0xffc6), ("F10", 0xffc7), ("F11", 0xffc8),
    ("F12", 0xffc9), ("F13", 0xffca), ("F14", 0xffcb), ("F15", 0xffcc), ("F16", 0xffcd), ("F17", 0xffce), ("F18", 0xffcf), ("F19", 0xffd0),
    ("F20", 0xffd1), ("F21", 0xffd2), ("F22", 0xffd3), ("F23", 0xffd4), ("F24", 0xffd5), ("F25", 0xffd6), ("F26", 0xffd7), ("F27", 0xffd8),
    ("F28", 0xffd9), ("F29", 0xffda), ("F30", 0xffdb), ("F31", 0xffdc), ("F32", 0xffdd), ("F33", 0xffde), ("F34", 0xffdf), ("F35", 0xffe0),
    ("Shift_L", 0xffe1), ("Shift_R", 0xffe2), ("Control_L", 0xffe3), ("Control_R", 0xffe4), ("Caps_Lock", 0xffe5), ("Shift_Lock", 0xffe6),
    ("Meta_L", 0xffe7), ("Meta_R", 0xffe8), ("Alt_L", 0xffe9), ("Alt_R", 0xffea), ("Super_L", 0xffeb), ("Super_R", 0xffec), ("Hyper_L", 0xffed),
    ("Hyper_R", 0xffee), ("ISO_Level3_Shift", 0xfe03), ("ISO_Left_Tab", 0xfe20), ("XF86MonBrightnessUp", 0x1008_ff02),
    ("XF86MonBrightnessDown", 0x1008_ff03), ("XF86AudioLowerVolume", 0x1008_ff11), ("XF86AudioMute", 0x1008_ff12),
    ("XF86AudioRaiseVolume", 0x1008_ff13), ("XF86AudioPlay", 0x1008_ff14), ("XF86AudioStop", 0x1008_ff15), ("XF86AudioPrev", 0x1008_ff16),
    ("XF86AudioNext", 0x1008_ff17), ("XF86HomePage", 0x1008_ff18), ("XF86Mail", 0x1008_ff19), ("XF86Search", 0x1008_ff1b),
    ("XF86Calculator", 0x1008_ff1d), ("XF86Back", 0x1008_ff26), ("XF86Forward", 0x1008_ff27), ("XF86Refresh", 0x1008_ff29),
    ("XF86PowerOff", 0x1008_ff2a), ("XF86Sleep", 0x1008_ff2f), ("XF86Copy", 0x1008_ff57), ("XF86Cut", 0x1008_ff58), ("XF86Paste", 0x1008_ff6d),
    ("space", 0x20), ("exclam", 0x21), ("quotedbl", 0x22), ("numbersign", 0x23), ("dollar", 0x24), ("percent", 0x25), ("ampersand", 0x26),
    ("apostrophe", 0x27), ("parenleft", 0x28), ("parenright", 0x29), ("asterisk", 0x2a), ("plus", 0x2b), ("comma", 0x2c), ("minus", 0x2d),
    ("period", 0x2e), ("slash", 0x2f), ("colon", 0x3a), ("semicolon", 0x3b), ("less", 0x3c), ("equal", 0x3d), ("greater", 0x3e), ("question", 0x3f),
    ("at", 0x40), ("bracketleft", 0x5b), ("backslash", 0x5c), ("bracketright", 0x5d), ("asciicircum", 0x5e), ("underscore", 0x5f), ("grave", 0x60),
    ("braceleft", 0x7b), ("bar", 0x7c), ("braceright", 0x7d), ("asciitilde", 0x7e),
];

/// `MODIFIER_NAMES[lower]`.
fn modifier_name(lower: &str) -> Option<DesktopModifier> {
    Some(match lower {
        "ctrl" | "control" => DesktopModifier::Ctrl,
        "shift" => DesktopModifier::Shift,
        "alt" | "option" => DesktopModifier::Alt,
        "super" | "cmd" | "meta" | "win" => DesktopModifier::Super,
        _ => return None,
    })
}

fn invalid(message: String) -> rt::Error {
    DesktopAutomationError::new(DesktopAutomationErrorCode::InvalidArgument, message).into()
}

/// The keysym for a Unicode code point: Latin-1 printable code points are their own keysym, others `0x01000000 + cp`.
fn keysym_for_code_point(code_point: u32) -> u32 {
    match code_point {
        0x20..=0x7e | 0xa0..=0xff => code_point,
        _ => 0x0100_0000 + code_point,
    }
}

/// C0, DEL and C1 controls.
fn is_control(code_point: u32) -> bool {
    code_point < 0x20 || (0x7f..=0x9f).contains(&code_point)
}

/// One key name of a combo (case-insensitive names; a single character as itself).
fn parse_key_name(name: &str) -> rt::Result<ComboKey> {
    let lower = name.to_lowercase();
    if let Some(modifier) = modifier_name(&lower) {
        return Ok(ComboKey::Modifier { modifier });
    }
    let named = |names: &[(&str, u32)], is: &dyn Fn(&str) -> bool| names.iter().find(|(known, _)| is(known)).map(|(_, keysym)| *keysym);
    if let Some(keysym) = named(NAMED_KEYS, &|known| known == lower) {
        return Ok(ComboKey::Keysym { keysym });
    }
    let mut chars = name.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        let code_point = u32::from(only);
        if is_control(code_point) {
            return Err(invalid(format!("\"{name}\" is a control character, not a key name")));
        }
        return Ok(ComboKey::Keysym { keysym: keysym_for_code_point(code_point) });
    }
    let keysym = named(KEYSYM_NAMES, &|known| known == name).or_else(|| named(KEYSYM_NAMES, &|known| known.to_ascii_lowercase() == lower));
    keysym.map(|keysym| ComboKey::Keysym { keysym }).ok_or_else(|| invalid(format!("Unknown key \"{name}\"")))
}

/// A `+`-separated combo ("ctrl+shift+t", "ctrl++"), its keys in press order; a `DesktopAutomationError` (`INVALID_ARGUMENT`) for an
/// empty or unknown key name.
pub fn parse_combo(combo: &str) -> rt::Result<Vec<ComboKey>> {
    let trimmed = str16::trim(combo);
    if trimmed.is_empty() {
        return Err(invalid("The key combo is empty".into()));
    }
    let names: Vec<&str> = if trimmed == "+" {
        vec!["+"]
    } else if let Some(before) = trimmed.strip_suffix("++") {
        before.split('+').chain(["+"]).collect()
    } else {
        trimmed.split('+').collect()
    };
    let last = names.len() - 1;
    let key = |(index, raw): (usize, &&str)| {
        // "+" itself is only the trailing key; any other empty part is a stray separator.
        let name = if *raw == "+" && index == last { raw } else { str16::trim(raw) };
        if name.is_empty() {
            return Err(invalid(format!("\"{combo}\" has an empty key name")));
        }
        parse_key_name(name)
    };
    names.iter().enumerate().map(key).collect()
}

/// `type`'s text as keysyms: `\n` → Return, `\t` → Tab; any other control character is refused (`INVALID_ARGUMENT`).
pub fn keysyms_for_text(text: &str) -> rt::Result<Vec<u32>> {
    let keysym = |char: char| match char {
        '\n' => Ok(keysym::RETURN),
        '\t' => Ok(keysym::TAB),
        _ if is_control(char.into()) => {
            Err(invalid(format!("The text has a control character (U+{:04X}); only \\n and \\t are typed", u32::from(char))))
        }
        _ => Ok(keysym_for_code_point(char.into())),
    };
    text.chars().map(keysym).collect()
}

/// [`letter_cases`]'s answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LetterCases {
    pub lower: u32,
    pub upper: u32,
}

/// The lower- and upper-case keysyms of a Latin-1 letter, or `None` for anything else. The core protocol reads a keycode listing one
/// letter (and NoSymbol) as lower case unshifted, upper case shifted.
pub fn letter_cases(keysym: u32) -> Option<LetterCases> {
    match keysym {
        0xd7 | 0xf7 => None,
        0x61..=0x7a | 0xe0..=0xfe => Some(LetterCases { lower: keysym, upper: keysym - 0x20 }),
        0x41..=0x5a | 0xc0..=0xde => Some(LetterCases { lower: keysym + 0x20, upper: keysym }),
        _ => None,
    }
}
