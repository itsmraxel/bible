//! Keyboard shortcuts and customizable chord bindings shared by GPUI Settings › Shortcuts
//! and the Keyboard Shortcuts overlay.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::actions::Action;

/// Pure-Rust key identifier for persisted shortcut chords.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    ArrowDown,
    Space,
    Comma,
    Period,
    Slash,
    Backslash,
    OpenBracket,
    CloseBracket,
    Plus,
    Minus,
}

impl Key {
    pub fn name(self) -> &'static str {
        match self {
            Key::A => "A",
            Key::B => "B",
            Key::C => "C",
            Key::D => "D",
            Key::E => "E",
            Key::F => "F",
            Key::G => "G",
            Key::H => "H",
            Key::I => "I",
            Key::J => "J",
            Key::K => "K",
            Key::L => "L",
            Key::M => "M",
            Key::N => "N",
            Key::O => "O",
            Key::P => "P",
            Key::Q => "Q",
            Key::R => "R",
            Key::S => "S",
            Key::T => "T",
            Key::U => "U",
            Key::V => "V",
            Key::W => "W",
            Key::X => "X",
            Key::Y => "Y",
            Key::Z => "Z",
            Key::Num0 => "0",
            Key::Num1 => "1",
            Key::Num2 => "2",
            Key::Num3 => "3",
            Key::Num4 => "4",
            Key::Num5 => "5",
            Key::Num6 => "6",
            Key::Num7 => "7",
            Key::Num8 => "8",
            Key::Num9 => "9",
            Key::F1 => "F1",
            Key::F2 => "F2",
            Key::F3 => "F3",
            Key::F4 => "F4",
            Key::F5 => "F5",
            Key::F6 => "F6",
            Key::F7 => "F7",
            Key::F8 => "F8",
            Key::F9 => "F9",
            Key::F10 => "F10",
            Key::F11 => "F11",
            Key::F12 => "F12",
            Key::ArrowLeft => "ArrowLeft",
            Key::ArrowRight => "ArrowRight",
            Key::ArrowUp => "ArrowUp",
            Key::ArrowDown => "ArrowDown",
            Key::Space => "Space",
            Key::Comma => "Comma",
            Key::Period => "Period",
            Key::Slash => "Slash",
            Key::Backslash => "Backslash",
            Key::OpenBracket => "OpenBracket",
            Key::CloseBracket => "CloseBracket",
            Key::Plus => "Plus",
            Key::Minus => "Minus",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "A" | "a" => Key::A,
            "B" | "b" => Key::B,
            "C" | "c" => Key::C,
            "D" | "d" => Key::D,
            "E" | "e" => Key::E,
            "F" | "f" => Key::F,
            "G" | "g" => Key::G,
            "H" | "h" => Key::H,
            "I" | "i" => Key::I,
            "J" | "j" => Key::J,
            "K" | "k" => Key::K,
            "L" | "l" => Key::L,
            "M" | "m" => Key::M,
            "N" | "n" => Key::N,
            "O" | "o" => Key::O,
            "P" | "p" => Key::P,
            "Q" | "q" => Key::Q,
            "R" | "r" => Key::R,
            "S" | "s" => Key::S,
            "T" | "t" => Key::T,
            "U" | "u" => Key::U,
            "V" | "v" => Key::V,
            "W" | "w" => Key::W,
            "X" | "x" => Key::X,
            "Y" | "y" => Key::Y,
            "Z" | "z" => Key::Z,
            "0" | "Num0" => Key::Num0,
            "1" | "Num1" => Key::Num1,
            "2" | "Num2" => Key::Num2,
            "3" | "Num3" => Key::Num3,
            "4" | "Num4" => Key::Num4,
            "5" | "Num5" => Key::Num5,
            "6" | "Num6" => Key::Num6,
            "7" | "Num7" => Key::Num7,
            "8" | "Num8" => Key::Num8,
            "9" | "Num9" => Key::Num9,
            "F1" => Key::F1,
            "F2" => Key::F2,
            "F3" => Key::F3,
            "F4" => Key::F4,
            "F5" => Key::F5,
            "F6" => Key::F6,
            "F7" => Key::F7,
            "F8" => Key::F8,
            "F9" => Key::F9,
            "F10" => Key::F10,
            "F11" => Key::F11,
            "F12" => Key::F12,
            "ArrowLeft" | "left" => Key::ArrowLeft,
            "ArrowRight" | "right" => Key::ArrowRight,
            "ArrowUp" | "up" => Key::ArrowUp,
            "ArrowDown" | "down" => Key::ArrowDown,
            "Space" | "space" | " " => Key::Space,
            "Comma" | "," => Key::Comma,
            "Period" | "." => Key::Period,
            "Slash" | "/" => Key::Slash,
            "Backslash" | "\\" => Key::Backslash,
            "OpenBracket" | "[" => Key::OpenBracket,
            "CloseBracket" | "]" => Key::CloseBracket,
            "Plus" | "+" | "=" => Key::Plus,
            "Minus" | "-" => Key::Minus,
            _ => return None,
        })
    }
}

impl Chord {
    /// Formats this chord into GPUI's `KeyBinding::new` syntax (e.g. `"cmd-shift-p"`, `"f5"`).
    pub fn to_gpui_keystroke(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.cmd {
            parts.push("cmd");
        }
        if self.ctrl {
            parts.push("ctrl");
        }
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        let key = match self.key {
            Key::A => "a",
            Key::B => "b",
            Key::C => "c",
            Key::D => "d",
            Key::E => "e",
            Key::F => "f",
            Key::G => "g",
            Key::H => "h",
            Key::I => "i",
            Key::J => "j",
            Key::K => "k",
            Key::L => "l",
            Key::M => "m",
            Key::N => "n",
            Key::O => "o",
            Key::P => "p",
            Key::Q => "q",
            Key::R => "r",
            Key::S => "s",
            Key::T => "t",
            Key::U => "u",
            Key::V => "v",
            Key::W => "w",
            Key::X => "x",
            Key::Y => "y",
            Key::Z => "z",
            Key::Num0 => "0",
            Key::Num1 => "1",
            Key::Num2 => "2",
            Key::Num3 => "3",
            Key::Num4 => "4",
            Key::Num5 => "5",
            Key::Num6 => "6",
            Key::Num7 => "7",
            Key::Num8 => "8",
            Key::Num9 => "9",
            Key::F1 => "f1",
            Key::F2 => "f2",
            Key::F3 => "f3",
            Key::F4 => "f4",
            Key::F5 => "f5",
            Key::F6 => "f6",
            Key::F7 => "f7",
            Key::F8 => "f8",
            Key::F9 => "f9",
            Key::F10 => "f10",
            Key::F11 => "f11",
            Key::F12 => "f12",
            Key::ArrowLeft => "left",
            Key::ArrowRight => "right",
            Key::ArrowUp => "up",
            Key::ArrowDown => "down",
            Key::Space => "space",
            Key::Comma => ",",
            Key::Period => ".",
            Key::Slash => "/",
            Key::Backslash => "\\",
            Key::OpenBracket => "[",
            Key::CloseBracket => "]",
            Key::Plus => "=",
            Key::Minus => "-",
        };
        parts.push(key);
        parts.join("-")
    }
}

fn key_glyph(k: Key) -> String {
    match k {
        Key::ArrowLeft => "←".into(),
        Key::ArrowRight => "→".into(),
        Key::ArrowUp => "↑".into(),
        Key::ArrowDown => "↓".into(),
        Key::Comma => ",".into(),
        Key::Period => ".".into(),
        Key::Slash => "/".into(),
        Key::Backslash => "\\".into(),
        Key::OpenBracket => "[".into(),
        Key::CloseBracket => "]".into(),
        Key::Plus => "+".into(),
        Key::Minus => "−".into(),
        other => other.name().into(),
    }
}

/// A key with modifiers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub cmd: bool,
    pub key: Key,
}

impl Chord {
    const fn new(key: Key) -> Self {
        Self { ctrl: false, alt: false, shift: false, cmd: false, key }
    }

    const fn cmd(key: Key) -> Self {
        Self { cmd: true, ..Self::new(key) }
    }

    const fn shift_cmd(key: Key) -> Self {
        Self { shift: true, cmd: true, ..Self::new(key) }
    }

    const fn ctrl_cmd(key: Key) -> Self {
        Self { ctrl: true, cmd: true, ..Self::new(key) }
    }

    /// With a command or control key it works while typing in a field.
    pub fn is_command(&self) -> bool {
        self.cmd || self.ctrl
    }

    fn modifier_count(&self) -> usize {
        [self.ctrl, self.alt, self.shift, self.cmd].iter().filter(|b| **b).count()
    }

    /// Keycaps in the macOS order: ⌃ ⌥ ⇧ ⌘, then the key. Elsewhere Ctrl, Alt, Shift, then the key.
    pub fn keycaps(&self) -> Vec<String> {
        let mut caps = Vec::new();
        let modifiers = if cfg!(target_os = "macos") {
            [(self.ctrl, "⌃"), (self.alt, "⌥"), (self.shift, "⇧"), (self.cmd, "⌘")]
        } else {
            [(self.ctrl || self.cmd, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift"), (false, "")]
        };
        for (on, glyph) in modifiers {
            if on {
                caps.push(glyph.to_string());
            }
        }
        caps.push(key_glyph(self.key));
        caps
    }

    /// "ctrl+cmd+F", as stored in the settings.
    pub fn spec(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for (on, name) in [(self.ctrl, "ctrl"), (self.alt, "alt"), (self.shift, "shift"), (self.cmd, "cmd")] {
            if on {
                parts.push(name);
            }
        }
        parts.push(self.key.name());
        parts.join("+")
    }

    pub fn parse(spec: &str) -> Option<Chord> {
        let mut c = Chord::new(Key::A);
        let mut key = None;
        for part in spec.split('+') {
            match part {
                "ctrl" => c.ctrl = true,
                "alt" => c.alt = true,
                "shift" => c.shift = true,
                "cmd" => c.cmd = true,
                k => key = Key::from_name(k),
            }
        }
        c.key = key?;
        Some(c)
    }
}

/// One row of the list.
pub struct Shortcut {
    pub id: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    /// The default chord of a row that can be changed; `None` for a fixed (paired) row.
    pub default: Option<Chord>,
    /// A fixed row's keycaps.
    pub fixed: &'static [&'static str],
}

const fn bindable(id: &'static str, group: &'static str, label: &'static str, chord: Chord) -> Shortcut {
    Shortcut { id, group, label, default: Some(chord), fixed: &[] }
}

const fn fixed(
    id: &'static str,
    group: &'static str,
    label: &'static str,
    caps: &'static [&'static str],
) -> Shortcut {
    Shortcut { id, group, label, default: None, fixed: caps }
}

pub const GROUPS: [&str; 3] = ["Navigate", "Verses", "View"];

const FOCUS: Chord = if cfg!(target_os = "macos") { Chord::ctrl_cmd(Key::F) } else { Chord::new(Key::F11) };

pub const ALL: [Shortcut; 23] = [
    bindable("jump", "Navigate", "Jump to a reference", Chord::cmd(Key::K)),
    fixed("chapter", "Navigate", "Previous / next chapter", &["←", "→"]),
    fixed("history", "Navigate", "Back / forward", &["⌘", "[", "⌘", "]"]),
    bindable("search", "Navigate", "Search", Chord::cmd(Key::F)),
    bindable("sidebar", "Navigate", "Books & study sidebar", Chord::cmd(Key::B)),
    fixed("stage_jump", "Navigate", "Stage: Jump · Back · Main", &["/", "Z", "M"]),
    fixed("verse", "Verses", "Next / previous verse", &["J", "K"]),
    fixed("highlight", "Verses", "Highlight colour · clear", &["1–6", "0"]),
    bindable("note", "Verses", "Note", Chord::new(Key::N)),
    bindable("bookmark", "Verses", "Bookmark", Chord::new(Key::B)),
    bindable("copy", "Verses", "Copy with reference", Chord::shift_cmd(Key::C)),
    bindable("compare", "Verses", "Compare translations", Chord::new(Key::C)),
    fixed("stage_picks", "Verses", "Stage: Paraphrase picks", &["1", "2", "3"]),
    fixed("translation", "View", "Switch translation", &["⌘", "1…9"]),
    bindable("parallel", "View", "Parallel translations", Chord::shift_cmd(Key::P)),
    fixed("size", "View", "Text size", &["⌘", "+", "⌘", "−"]),
    bindable("mode", "View", "Paragraphs / verse per line", Chord::cmd(Key::L)),
    bindable("red", "View", "Red letters", Chord::cmd(Key::R)),
    bindable("theme", "View", "Theme", Chord::shift_cmd(Key::L)),
    bindable("focus", "View", "Focus mode", FOCUS),
    bindable("present", "View", "Presentation mode", Chord::new(Key::F5)),
    fixed("stage_audio", "View", "Stage: Listen · Record", &["L", "R"]),
    fixed("stage_screen", "View", "Stage: Blank · Wheel", &["B", "P"]),
];

pub fn action(id: &str) -> Option<Action> {
    Some(match id {
        "jump" => Action::OpenPalette,
        "search" => Action::OpenSearch(None),
        "sidebar" => Action::ToggleSidebar,
        "note" => Action::EditSelectedNote,
        "bookmark" => Action::ToggleBookmark,
        "copy" => Action::Copy,
        "compare" => Action::Compare,
        "parallel" => Action::ToggleParallel,
        "mode" => Action::ToggleMode,
        "red" => Action::ToggleRedLetters,
        "theme" => Action::CycleTheme,
        "focus" => Action::ToggleFocus,
        "present" => Action::TogglePresenter,
        _ => return None,
    })
}

pub fn chord(s: &Shortcut, overrides: &BTreeMap<String, String>) -> Option<Chord> {
    match overrides.get(s.id) {
        Some(spec) => Chord::parse(spec),
        None => s.default,
    }
}

pub fn keycaps(s: &Shortcut, overrides: &BTreeMap<String, String>) -> Vec<String> {
    match s.default {
        Some(_) => chord(s, overrides).map(|c| c.keycaps()).unwrap_or_default(),
        None => shown_caps(s.fixed),
    }
}

pub fn caps_label(caps: &[String]) -> String {
    if cfg!(target_os = "macos") { caps.concat() } else { caps.join("+") }
}

fn modifier(c: char) -> Option<(usize, &'static str)> {
    match c {
        '⌃' | '⌘' => Some((0, "Ctrl")),
        '⌥' => Some((1, "Alt")),
        '⇧' => Some((2, "Shift")),
        _ => None,
    }
}

const MODIFIER_NAMES: [&str; 3] = ["Ctrl", "Alt", "Shift"];

pub fn shown(text: &str) -> Cow<'_, str> {
    if cfg!(target_os = "macos") || !text.chars().any(|c| modifier(c).is_some()) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut held = [false; 3];
    let names = |held: &[bool; 3]| {
        MODIFIER_NAMES.iter().zip(held).filter(|(_, h)| **h).map(|(n, _)| *n).collect::<Vec<_>>().join("+")
    };
    for c in text.chars() {
        if let Some((i, _)) = modifier(c) {
            held[i] = true;
            continue;
        }
        if held.contains(&true) {
            out.push_str(&names(&held));
            held = [false; 3];
            if !(c.is_whitespace() || c == ')') {
                out.push('+');
            }
        }
        match c {
            '↩' | '↵' if out.ends_with('+') => out.push_str("Enter"),
            c => out.push(c),
        }
    }
    if held.contains(&true) {
        out.push_str(&names(&held));
    }
    Cow::Owned(out)
}

pub fn shown_caps<S: AsRef<str>>(caps: &[S]) -> Vec<String> {
    if cfg!(target_os = "macos") {
        return caps.iter().map(|c| c.as_ref().to_string()).collect();
    }
    let mut out = Vec::with_capacity(caps.len());
    let mut held = [false; 3];
    let flush = |held: &mut [bool; 3], out: &mut Vec<String>| {
        for (name, h) in MODIFIER_NAMES.iter().zip(held.iter_mut()) {
            if std::mem::take(h) {
                out.push(name.to_string());
            }
        }
    };
    for cap in caps {
        let cap = cap.as_ref();
        let mut chars = cap.chars();
        match (chars.next().and_then(modifier), chars.next()) {
            (Some((i, _)), None) => held[i] = true,
            _ => {
                flush(&mut held, &mut out);
                out.push(shown(cap).into_owned());
            }
        }
    }
    flush(&mut held, &mut out);
    out
}

pub fn bindings(overrides: &BTreeMap<String, String>) -> Vec<(Chord, Action)> {
    let mut out: Vec<(Chord, Action)> =
        ALL.iter().filter_map(|s| Some((chord(s, overrides)?, action(s.id)?))).collect();
    out.sort_by_key(|(c, _)| std::cmp::Reverse(c.modifier_count()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_round_trip_and_read_as_keycaps() {
        let c = Chord::ctrl_cmd(Key::F);
        assert_eq!(c.spec(), "ctrl+cmd+F");
        assert_eq!(Chord::parse(&c.spec()), Some(c));
        let expected: Vec<String> = if cfg!(target_os = "macos") {
            vec!["⌃".into(), "⌘".into(), "F".into()]
        } else {
            vec!["Ctrl".into(), "F".into()]
        };
        assert_eq!(c.keycaps(), expected);
    }

    #[test]
    fn focus_mode_does_not_take_search() {
        let defaults = BTreeMap::new();
        let search = chord(ALL.iter().find(|s| s.id == "search").unwrap(), &defaults).unwrap();
        let focus = chord(ALL.iter().find(|s| s.id == "focus").unwrap(), &defaults).unwrap();
        assert_ne!(search, focus);
    }

    #[test]
    fn mac_shortcut_text_reads_as_this_platform_writes_it() {
        let s = shown("⇧⌘P");
        if cfg!(target_os = "macos") {
            assert_eq!(s, "⇧⌘P");
        } else {
            assert_eq!(s, "Ctrl+Shift+P");
        }
    }
}
