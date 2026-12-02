use iced::keyboard;
use std::collections::HashMap;
#[cfg(test)]
use std::sync::OnceLock;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Chord {
    SplitHorizontal,
    SplitVertical,
    CloseFocused,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ToggleSidePanel,
    FontIncrease,
    FontDecrease,
    FontReset,
    NewTab,
    CommandPalette,
    OpenSettings,
}

impl Chord {
    pub const ALL: [Self; 14] = [
        Self::OpenSettings,
        Self::CommandPalette,
        Self::NewTab,
        Self::CloseFocused,
        Self::ToggleSidePanel,
        Self::SplitHorizontal,
        Self::SplitVertical,
        Self::FontIncrease,
        Self::FontDecrease,
        Self::FontReset,
        Self::FocusLeft,
        Self::FocusRight,
        Self::FocusUp,
        Self::FocusDown,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::OpenSettings => "open_settings",
            Self::CommandPalette => "command_palette",
            Self::NewTab => "new_tab",
            Self::CloseFocused => "close_focused",
            Self::ToggleSidePanel => "toggle_side_panel",
            Self::SplitHorizontal => "split_horizontal",
            Self::SplitVertical => "split_vertical",
            Self::FontIncrease => "font_increase",
            Self::FontDecrease => "font_decrease",
            Self::FontReset => "font_reset",
            Self::FocusLeft => "focus_left",
            Self::FocusRight => "focus_right",
            Self::FocusUp => "focus_up",
            Self::FocusDown => "focus_down",
        }
    }

    pub const fn default_keys(self) -> &'static str {
        match self {
            Self::OpenSettings => "Ctrl+,",
            Self::CommandPalette => "Ctrl+Shift+P",
            Self::NewTab => "Ctrl+Shift+T",
            Self::CloseFocused => "Ctrl+Shift+W",
            Self::ToggleSidePanel => "Ctrl+Shift+B",
            Self::SplitHorizontal => "Ctrl+\\",
            Self::SplitVertical => "Ctrl+Shift+\\",
            Self::FontIncrease => "Ctrl+=",
            Self::FontDecrease => "Ctrl+-",
            Self::FontReset => "Ctrl+0",
            Self::FocusLeft => "Alt+Left",
            Self::FocusRight => "Alt+Right",
            Self::FocusUp => "Alt+Up",
            Self::FocusDown => "Alt+Down",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|chord| chord.id() == id)
    }
}

/// A normalized, serializable keyboard accelerator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortcutBinding {
    ctrl: bool,
    shift: bool,
    alt: bool,
    logo: bool,
    key: String,
}

impl ShortcutBinding {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut logo = false;
        let mut key = None;
        for part in text
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => ctrl = true,
                "shift" => shift = true,
                "alt" => alt = true,
                "cmd" | "command" | "super" | "win" | "logo" => logo = true,
                _ if key.is_none() => key = normalize_config_key(part),
                _ => return Err("shortcut must contain exactly one non-modifier key".into()),
            }
        }
        let Some(key) = key else {
            return Err("shortcut is missing a key".into());
        };
        if key.chars().count() == 1 && !ctrl && !alt && !logo {
            return Err("character shortcuts require Ctrl, Alt, or Command".into());
        }
        Ok(Self {
            ctrl,
            shift,
            alt,
            logo,
            key,
        })
    }

    pub fn from_event(
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
        location: keyboard::Location,
    ) -> Result<Self, String> {
        if location == keyboard::Location::Numpad && !numpad_operator(key) {
            return Err("numpad keys cannot be used as application shortcuts".into());
        }
        let Some(key) = event_key_name(key) else {
            return Err("that key cannot be used as an application shortcut".into());
        };
        let shift = mods.shift() && !matches!(key.as_str(), "=" | "-");
        let binding = Self {
            ctrl: mods.control(),
            shift,
            alt: mods.alt(),
            logo: mods.logo(),
            key,
        };
        if binding.key.chars().count() == 1 && !binding.ctrl && !binding.alt && !binding.logo {
            return Err("character shortcuts require Ctrl, Alt, or Command".into());
        }
        Ok(binding)
    }

    fn matches(
        &self,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
        location: keyboard::Location,
    ) -> bool {
        if location == keyboard::Location::Numpad && !numpad_operator(key) {
            return false;
        }
        let event_key = event_key_name(key);
        // Preserve the established zoom aliases: Ctrl+= also accepts the
        // shifted `+` physical gesture, and Ctrl+- accepts `_`.
        let shifted_punctuation_alias = !self.shift
            && mods.shift()
            && matches!(self.key.as_str(), "=" | "-")
            && event_key.as_deref() == Some(self.key.as_str());
        self.ctrl == mods.control()
            && (self.shift == mods.shift() || shifted_punctuation_alias)
            && self.alt == mods.alt()
            && self.logo == mods.logo()
            && event_key.is_some_and(|key| key.eq_ignore_ascii_case(&self.key))
    }

    #[must_use]
    pub fn display(&self) -> String {
        let mut parts = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        if self.logo {
            parts.push("Cmd".to_string());
        }
        parts.push(self.key.clone());
        parts.join("+")
    }
}

fn numpad_operator(key: &keyboard::Key) -> bool {
    matches!(
        key,
        keyboard::Key::Character(value)
            if matches!(value.as_str(), "+" | "-" | "*" | "/" | ".")
    )
}

fn normalize_config_key(key: &str) -> Option<String> {
    let key = match key.to_ascii_lowercase().as_str() {
        "left" | "arrowleft" => "Left".to_string(),
        "right" | "arrowright" => "Right".to_string(),
        "up" | "arrowup" => "Up".to_string(),
        "down" | "arrowdown" => "Down".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Delete".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "insert" => "Insert".to_string(),
        "tab" => "Tab".to_string(),
        value if value.len() == 1 => normalize_character(value),
        value
            if matches!(
                value.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()),
                Some(1..=12)
            ) =>
        {
            value.to_ascii_uppercase()
        }
        _ => return None,
    };
    Some(key)
}

fn normalize_character(value: &str) -> String {
    match value {
        "+" => "=".into(),
        "_" => "-".into(),
        "|" => "\\".into(),
        _ => value.to_ascii_uppercase(),
    }
}

fn event_key_name(key: &keyboard::Key) -> Option<String> {
    use keyboard::key::{Key, Named};
    match key {
        Key::Character(value) if value.chars().count() == 1 => Some(normalize_character(value)),
        Key::Named(named) => Some(
            match named {
                Named::ArrowLeft => "Left",
                Named::ArrowRight => "Right",
                Named::ArrowUp => "Up",
                Named::ArrowDown => "Down",
                Named::PageUp => "PageUp",
                Named::PageDown => "PageDown",
                Named::Backspace => "Backspace",
                Named::Delete => "Delete",
                Named::Home => "Home",
                Named::End => "End",
                Named::Insert => "Insert",
                Named::Tab => "Tab",
                Named::F1 => "F1",
                Named::F2 => "F2",
                Named::F3 => "F3",
                Named::F4 => "F4",
                Named::F5 => "F5",
                Named::F6 => "F6",
                Named::F7 => "F7",
                Named::F8 => "F8",
                Named::F9 => "F9",
                Named::F10 => "F10",
                Named::F11 => "F11",
                Named::F12 => "F12",
                _ => return None,
            }
            .to_string(),
        ),
        _ => None,
    }
}

/// Process-lifetime shortcut map. `None` means the action is disabled.
#[derive(Clone, Debug)]
pub struct ShortcutBindings {
    bindings: HashMap<Chord, Option<ShortcutBinding>>,
}

impl ShortcutBindings {
    #[must_use]
    pub fn from_overrides(overrides: &HashMap<String, String>) -> Self {
        let mut result = Self::default();
        for (id, value) in overrides {
            let Some(chord) = Chord::from_id(id) else {
                continue;
            };
            if value.trim().is_empty() {
                result.bindings.insert(chord, None);
            } else if let Ok(binding) = ShortcutBinding::parse(value) {
                result.bindings.insert(chord, Some(binding));
            }
        }
        result
    }

    #[must_use]
    pub fn chord(
        &self,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
        location: keyboard::Location,
    ) -> Option<Chord> {
        Chord::ALL.into_iter().find(|chord| {
            self.bindings
                .get(chord)
                .and_then(Option::as_ref)
                .is_some_and(|binding| binding.matches(key, mods, location))
        })
    }

    pub fn set(&mut self, chord: Chord, binding: Option<ShortcutBinding>) -> Result<(), Chord> {
        if let Some(binding) = binding.as_ref()
            && let Some(conflict) = Chord::ALL.into_iter().find(|candidate| {
                *candidate != chord
                    && self
                        .bindings
                        .get(candidate)
                        .and_then(Option::as_ref)
                        .is_some_and(|existing| existing == binding)
            })
        {
            return Err(conflict);
        }
        self.bindings.insert(chord, binding);
        Ok(())
    }

    pub fn reset(&mut self, chord: Chord) -> Result<(), Chord> {
        let binding = ShortcutBinding::parse(chord.default_keys()).ok();
        self.set(chord, binding)
    }

    #[must_use]
    pub fn display_values(&self) -> HashMap<&'static str, String> {
        Chord::ALL
            .into_iter()
            .map(|chord| {
                let value = self
                    .bindings
                    .get(&chord)
                    .and_then(Option::as_ref)
                    .map_or_else(String::new, ShortcutBinding::display);
                (chord.id(), value)
            })
            .collect()
    }
}

impl Default for ShortcutBindings {
    fn default() -> Self {
        let bindings = Chord::ALL
            .into_iter()
            .map(|chord| (chord, ShortcutBinding::parse(chord.default_keys()).ok()))
            .collect();
        Self { bindings }
    }
}

/// Recover the physical Escape key when an IME replaces its logical key.
///
/// Microsoft Pinyin reports a real Escape press as `Named::Process` while it
/// tears down TSF preedit. The physical code remains `Code::Escape`; routing
/// that code as logical Escape preserves terminal cancellation semantics.
pub fn normalize_physical_escape(
    key: keyboard::Key,
    physical_key: keyboard::key::Physical,
) -> keyboard::Key {
    if physical_key == keyboard::key::Code::Escape {
        keyboard::Key::Named(keyboard::key::Named::Escape)
    } else {
        key
    }
}

#[cfg(test)]
pub fn chord(
    key: &keyboard::Key,
    mods: keyboard::Modifiers,
    location: keyboard::Location,
) -> Option<Chord> {
    static DEFAULTS: OnceLock<ShortcutBindings> = OnceLock::new();
    DEFAULTS
        .get_or_init(ShortcutBindings::default)
        .chord(key, mods, location)
}

/// xterm modifier parameter: `1 + bitmask` where shift=1, alt=2, ctrl=4,
/// meta(logo)=8. A return of `1` means no modifiers (the base, unmodified
/// sequence should be used).
fn modifier_code(m: keyboard::Modifiers) -> u8 {
    1 + u8::from(m.shift())
        + (u8::from(m.alt()) << 1)
        + (u8::from(m.control()) << 2)
        + (u8::from(m.logo()) << 3)
}

/// Cursor keys plus Home/End (final byte one of A/B/C/D/H/F).
/// Unmodified: SS3 form under DECCKM (`ESC O <b>`), CSI form otherwise
/// (`ESC [ <b>`). With any modifier, xterm switches to the CSI form with a
/// `1;<mod>` parameter regardless of DECCKM.
fn cursor_seq(final_byte: u8, m: u8, decckm: bool) -> Vec<u8> {
    if m == 1 {
        let intro = if decckm { b'O' } else { b'[' };
        return vec![0x1b, intro, final_byte];
    }
    let mut v = format!("\x1b[1;{m}").into_bytes();
    v.push(final_byte);
    v
}

/// `CSI <num> ~` keys (Insert/Delete/Page/F5+). A modifier inserts `;<mod>`
/// before the trailing `~`.
fn tilde_seq(num: u16, m: u8) -> Vec<u8> {
    if m == 1 {
        return format!("\x1b[{num}~").into_bytes();
    }
    format!("\x1b[{num};{m}~").into_bytes()
}

/// F1–F4: SS3 form unmodified (`ESC O P..S`), CSI `1;<mod>` form when modified.
fn pf_seq(final_byte: u8, m: u8) -> Vec<u8> {
    if m == 1 {
        return vec![0x1b, b'O', final_byte];
    }
    let mut v = format!("\x1b[1;{m}").into_bytes();
    v.push(final_byte);
    v
}

pub fn key_to_bytes(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    text: Option<&str>,
    decckm: bool,
    location: keyboard::Location,
) -> Option<Vec<u8>> {
    use keyboard::key::Named;

    let m = modifier_code(modifiers);

    // Numpad keys with NumLock on: winit's `key_without_modifiers()` (the
    // iced `key` field) reports the NumLock-*off* navigation key — Numpad7 →
    // Home, Numpad8 → ArrowUp, NumpadDecimal → Delete, … — even though the
    // user typed a digit. The typed character survives only in `text`
    // (`Some("7")`). Because the `Named` match below runs before the `text`
    // fallback, an unguarded numpad digit would be emitted as a cursor-move
    // escape and the digit dropped (the "小键盘没反应" bug). Prefer the literal
    // text for any numpad key that carries it. With NumLock *off* the same
    // keys arrive with `text == None`, so this is skipped and they fall
    // through to the navigation handling below (correct). See winit
    // `keyboard.rs` `key_without_modifiers` / `numlock_off_keys`.
    if location == keyboard::Location::Numpad
        && let Some(t) = text
        && !t.is_empty()
    {
        return Some(t.as_bytes().to_vec());
    }

    if let keyboard::Key::Named(named) = key {
        match named {
            Named::Enter => return Some(b"\r".to_vec()),
            Named::Tab => {
                // Shift+Tab → backtab (CSI Z). Claude Code (and most TUIs)
                // cycle backwards / switch modes on this; other modifier
                // combos have no legacy form, so fall back to a plain tab.
                if modifiers.shift() {
                    return Some(b"\x1b[Z".to_vec());
                }
                return Some(b"\t".to_vec());
            }
            Named::Backspace => {
                // Alt+Backspace → ESC DEL (delete previous word in readline).
                if modifiers.alt() {
                    return Some(vec![0x1b, 0x7f]);
                }
                return Some(vec![0x7f]);
            }
            Named::Escape => return Some(vec![0x1B]),
            Named::ArrowUp => return Some(cursor_seq(b'A', m, decckm)),
            Named::ArrowDown => return Some(cursor_seq(b'B', m, decckm)),
            Named::ArrowRight => return Some(cursor_seq(b'C', m, decckm)),
            Named::ArrowLeft => return Some(cursor_seq(b'D', m, decckm)),
            Named::Home => return Some(cursor_seq(b'H', m, decckm)),
            Named::End => return Some(cursor_seq(b'F', m, decckm)),
            Named::Insert => return Some(tilde_seq(2, m)),
            Named::Delete => return Some(tilde_seq(3, m)),
            Named::PageUp => return Some(tilde_seq(5, m)),
            Named::PageDown => return Some(tilde_seq(6, m)),
            Named::F1 => return Some(pf_seq(b'P', m)),
            Named::F2 => return Some(pf_seq(b'Q', m)),
            Named::F3 => return Some(pf_seq(b'R', m)),
            Named::F4 => return Some(pf_seq(b'S', m)),
            Named::F5 => return Some(tilde_seq(15, m)),
            Named::F6 => return Some(tilde_seq(17, m)),
            Named::F7 => return Some(tilde_seq(18, m)),
            Named::F8 => return Some(tilde_seq(19, m)),
            Named::F9 => return Some(tilde_seq(20, m)),
            Named::F10 => return Some(tilde_seq(21, m)),
            Named::F11 => return Some(tilde_seq(23, m)),
            Named::F12 => return Some(tilde_seq(24, m)),
            _ => {}
        }
    }

    // Alt acts as Meta on a character key: ESC-prefix the *unmodified*
    // character so readline/Emacs word commands (Alt+b, Alt+f, Alt+.) work.
    // `key` is winit's key_without_modifiers, so it carries the base char
    // even when `text` is absent for the combo (common on Windows). Skip
    // when Ctrl is also held — that path produces a control char via `text`.
    if let keyboard::Key::Character(s) = key
        && modifiers.alt()
        && !modifiers.control()
    {
        let mut out = Vec::with_capacity(s.len() + 1);
        out.push(0x1b);
        out.extend_from_slice(s.as_bytes());
        return Some(out);
    }

    text.map(|t| t.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::{
        Chord, ShortcutBinding, ShortcutBindings, chord, key_to_bytes, normalize_physical_escape,
    };
    use iced::keyboard::Modifiers;
    use iced::keyboard::key::{Code, Key, Named, Physical};
    use iced::keyboard::{Location, Modifiers as Mods};
    use std::collections::HashMap;

    fn named(n: Named) -> Key {
        Key::Named(n)
    }

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    /// `key_to_bytes` with a Standard (non-numpad) key location — the common
    /// case for every key on the main keyboard block.
    fn std_bytes(key: &Key, mods: Mods, text: Option<&str>, decckm: bool) -> Option<Vec<u8>> {
        key_to_bytes(key, mods, text, decckm, Location::Standard)
    }

    /// `chord` for a key on the main keyboard block (the dedicated keys).
    fn std_chord(key: &Key, mods: Mods) -> Option<Chord> {
        chord(key, mods, Location::Standard)
    }

    #[test]
    fn physical_escape_recovers_microsoft_pinyin_process_key() {
        assert_eq!(
            normalize_physical_escape(named(Named::Process), Physical::Code(Code::Escape)),
            named(Named::Escape)
        );
    }

    #[test]
    fn non_escape_physical_key_keeps_its_logical_key() {
        assert_eq!(
            normalize_physical_escape(ch("a"), Physical::Code(Code::KeyA)),
            ch("a")
        );
    }

    #[test]
    fn shift_tab_sends_backtab() {
        let b = std_bytes(&named(Named::Tab), Modifiers::SHIFT, None, false).unwrap();
        assert_eq!(b, b"\x1b[Z");
    }

    #[test]
    fn plain_tab_sends_horizontal_tab() {
        let b = std_bytes(&named(Named::Tab), Modifiers::empty(), Some("\t"), false).unwrap();
        assert_eq!(b, b"\t");
    }

    #[test]
    fn plain_arrow_up_respects_decckm() {
        let normal = std_bytes(&named(Named::ArrowUp), Modifiers::empty(), None, false).unwrap();
        assert_eq!(normal, b"\x1b[A");
        let app = std_bytes(&named(Named::ArrowUp), Modifiers::empty(), None, true).unwrap();
        assert_eq!(app, b"\x1bOA");
    }

    #[test]
    fn ctrl_arrow_right_encodes_modifier() {
        let b = std_bytes(&named(Named::ArrowRight), Modifiers::CTRL, None, false).unwrap();
        assert_eq!(b, b"\x1b[1;5C");
    }

    #[test]
    fn modified_arrow_uses_csi_form_even_in_app_mode() {
        // Shift modifier (code 2) must force the CSI form regardless of DECCKM.
        let b = std_bytes(&named(Named::ArrowLeft), Modifiers::SHIFT, None, true).unwrap();
        assert_eq!(b, b"\x1b[1;2D");
    }

    #[test]
    fn home_end_respect_decckm_and_modifiers() {
        assert_eq!(
            std_bytes(&named(Named::Home), Modifiers::empty(), None, false).unwrap(),
            b"\x1b[H"
        );
        assert_eq!(
            std_bytes(&named(Named::End), Modifiers::empty(), None, true).unwrap(),
            b"\x1bOF"
        );
        assert_eq!(
            std_bytes(&named(Named::Home), Modifiers::CTRL, None, false).unwrap(),
            b"\x1b[1;5H"
        );
    }

    #[test]
    fn delete_and_page_keys_encode_modifiers() {
        assert_eq!(
            std_bytes(&named(Named::Delete), Modifiers::empty(), None, false).unwrap(),
            b"\x1b[3~"
        );
        assert_eq!(
            std_bytes(&named(Named::Delete), Modifiers::CTRL, None, false).unwrap(),
            b"\x1b[3;5~"
        );
        assert_eq!(
            std_bytes(&named(Named::PageUp), Modifiers::empty(), None, false).unwrap(),
            b"\x1b[5~"
        );
        assert_eq!(
            std_bytes(&named(Named::PageDown), Modifiers::empty(), None, false).unwrap(),
            b"\x1b[6~"
        );
    }

    #[test]
    fn function_keys_are_encoded() {
        assert_eq!(
            std_bytes(&named(Named::F1), Modifiers::empty(), None, false).unwrap(),
            b"\x1bOP"
        );
        assert_eq!(
            std_bytes(&named(Named::F5), Modifiers::empty(), None, false).unwrap(),
            b"\x1b[15~"
        );
        assert_eq!(
            std_bytes(&named(Named::F12), Modifiers::empty(), None, false).unwrap(),
            b"\x1b[24~"
        );
        // Modified F1 switches to the CSI form.
        assert_eq!(
            std_bytes(&named(Named::F1), Modifiers::SHIFT, None, false).unwrap(),
            b"\x1b[1;2P"
        );
    }

    #[test]
    fn alt_char_is_meta_prefixed() {
        let b = std_bytes(&Key::Character("b".into()), Modifiers::ALT, None, false).unwrap();
        assert_eq!(b, b"\x1bb");
    }

    #[test]
    fn plain_char_passes_through_text() {
        let b = std_bytes(
            &Key::Character("x".into()),
            Modifiers::empty(),
            Some("x"),
            false,
        )
        .unwrap();
        assert_eq!(b, b"x");
    }

    #[test]
    fn alt_backspace_deletes_word() {
        assert_eq!(
            std_bytes(&named(Named::Backspace), Modifiers::empty(), None, false).unwrap(),
            vec![0x7f]
        );
        assert_eq!(
            std_bytes(&named(Named::Backspace), Modifiers::ALT, None, false).unwrap(),
            vec![0x1b, 0x7f]
        );
    }

    // --- Numpad with NumLock on (Windows) ---
    //
    // winit's `key_without_modifiers()` (the iced `key` field) reports the
    // NumLock-*off* navigation key for numpad presses, with the typed digit
    // only in `text`. These pin the fix: a numpad key carrying text sends the
    // text; a numpad navigation key without text still navigates.

    #[test]
    fn numpad_digit_with_numlock_sends_the_digit_not_navigation() {
        // Numpad7 (NumLock on): key=Home, text="7" → must send "7".
        let b = key_to_bytes(
            &named(Named::Home),
            Modifiers::empty(),
            Some("7"),
            false,
            Location::Numpad,
        )
        .unwrap();
        assert_eq!(b, b"7");
        // Numpad2 → ArrowDown, text="2".
        let b = key_to_bytes(
            &named(Named::ArrowDown),
            Modifiers::empty(),
            Some("2"),
            false,
            Location::Numpad,
        )
        .unwrap();
        assert_eq!(b, b"2");
        // NumpadDecimal → Delete, text=".".
        let b = key_to_bytes(
            &named(Named::Delete),
            Modifiers::empty(),
            Some("."),
            false,
            Location::Numpad,
        )
        .unwrap();
        assert_eq!(b, b".");
    }

    #[test]
    fn numpad_operator_sends_the_operator() {
        let b = key_to_bytes(
            &ch("+"),
            Modifiers::empty(),
            Some("+"),
            false,
            Location::Numpad,
        )
        .unwrap();
        assert_eq!(b, b"+");
    }

    #[test]
    fn numpad_navigation_without_numlock_still_navigates() {
        // NumLock off: same physical key, but no text → behaves as Home.
        let b = key_to_bytes(
            &named(Named::Home),
            Modifiers::empty(),
            None,
            false,
            Location::Numpad,
        )
        .unwrap();
        assert_eq!(b, b"\x1b[H");
        // Numpad Enter still sends CR even though it is on the numpad.
        let b = key_to_bytes(
            &named(Named::Enter),
            Modifiers::empty(),
            Some("\r"),
            false,
            Location::Numpad,
        )
        .unwrap();
        assert_eq!(b, b"\r");
    }

    // --- chord() conflict-avoidance with terminal control bytes ---

    const CTRL_SHIFT: Modifiers = Modifiers::CTRL.union(Modifiers::SHIFT);

    #[test]
    fn window_chords_require_ctrl_shift() {
        assert!(matches!(
            std_chord(&ch("t"), CTRL_SHIFT),
            Some(Chord::NewTab)
        ));
        assert!(matches!(
            std_chord(&ch("w"), CTRL_SHIFT),
            Some(Chord::CloseFocused)
        ));
        assert!(matches!(
            std_chord(&ch("b"), CTRL_SHIFT),
            Some(Chord::ToggleSidePanel)
        ));
    }

    #[test]
    fn bare_ctrl_letter_falls_through_to_pty() {
        // No chord claims these, so they reach the PTY as control bytes
        // (Ctrl+T task list, Ctrl+W delete-word, Ctrl+B background).
        assert!(std_chord(&ch("t"), Modifiers::CTRL).is_none());
        assert!(std_chord(&ch("w"), Modifiers::CTRL).is_none());
        assert!(std_chord(&ch("b"), Modifiers::CTRL).is_none());
    }

    #[test]
    fn split_and_zoom_chords_unaffected() {
        assert!(matches!(
            std_chord(&ch("\\"), Modifiers::CTRL),
            Some(Chord::SplitHorizontal)
        ));
        assert!(matches!(
            std_chord(&ch("\\"), CTRL_SHIFT),
            Some(Chord::SplitVertical)
        ));
        assert!(matches!(
            std_chord(&ch("0"), Modifiers::CTRL),
            Some(Chord::FontReset)
        ));
    }

    // --- Alt + numpad arrows must not hijack the focus chords ---
    //
    // With NumLock on, winit reports a numpad key's NumLock-*off* navigation
    // key (Numpad8 → ArrowUp) with `location == Numpad`. The Alt+Arrow focus
    // chords are for the dedicated arrow keys only, so a numpad arrow must
    // fall through (to the PTY / numpad-text path) instead of switching panes.

    #[test]
    fn alt_numpad_arrow_is_not_a_focus_chord() {
        assert!(chord(&named(Named::ArrowUp), Modifiers::ALT, Location::Numpad).is_none());
        assert!(chord(&named(Named::ArrowDown), Modifiers::ALT, Location::Numpad).is_none());
        assert!(chord(&named(Named::ArrowLeft), Modifiers::ALT, Location::Numpad).is_none());
        assert!(chord(&named(Named::ArrowRight), Modifiers::ALT, Location::Numpad).is_none());
    }

    #[test]
    fn ctrl_shift_p_is_command_palette() {
        assert!(matches!(
            std_chord(&ch("p"), CTRL_SHIFT),
            Some(Chord::CommandPalette)
        ));
        // Bare Ctrl+P stays a PTY control byte (shell/agent history).
        assert!(std_chord(&ch("p"), Modifiers::CTRL).is_none());
    }

    #[test]
    fn ctrl_comma_opens_settings() {
        let key = ch(",");
        let mods = Modifiers::CTRL;
        assert!(matches!(
            chord(&key, mods, Location::Standard),
            Some(Chord::OpenSettings)
        ));
    }

    #[test]
    fn alt_dedicated_arrow_still_focuses() {
        assert!(matches!(
            chord(&named(Named::ArrowUp), Modifiers::ALT, Location::Standard),
            Some(Chord::FocusUp)
        ));
        assert!(matches!(
            chord(
                &named(Named::ArrowRight),
                Modifiers::ALT,
                Location::Standard
            ),
            Some(Chord::FocusRight)
        ));
    }

    #[test]
    fn shortcut_binding_parse_is_canonical_and_capture_safe() {
        let binding = ShortcutBinding::parse("control+shift+p").unwrap();
        assert_eq!(binding.display(), "Ctrl+Shift+P");
        assert!(ShortcutBinding::parse("P").is_err());
        assert!(ShortcutBinding::parse("Ctrl").is_err());
    }

    #[test]
    fn shortcut_overrides_can_rebind_and_disable_actions() {
        let overrides = HashMap::from([
            ("open_settings".to_string(), "Alt+F12".to_string()),
            ("focus_left".to_string(), String::new()),
        ]);
        let bindings = ShortcutBindings::from_overrides(&overrides);
        assert!(matches!(
            bindings.chord(&named(Named::F12), Modifiers::ALT, Location::Standard),
            Some(Chord::OpenSettings)
        ));
        assert!(
            bindings
                .chord(&named(Named::ArrowLeft), Modifiers::ALT, Location::Standard)
                .is_none()
        );
        assert!(
            bindings
                .chord(&ch(","), Modifiers::CTRL, Location::Standard)
                .is_none()
        );
    }

    #[test]
    fn duplicate_shortcut_is_rejected() {
        let mut bindings = ShortcutBindings::default();
        let duplicate = ShortcutBinding::parse("Ctrl+Shift+P").unwrap();
        assert_eq!(
            bindings.set(Chord::NewTab, Some(duplicate)),
            Err(Chord::CommandPalette)
        );
    }

    #[test]
    fn default_zoom_binding_keeps_shifted_plus_alias() {
        let bindings = ShortcutBindings::default();
        assert!(matches!(
            bindings.chord(&ch("+"), CTRL_SHIFT, Location::Standard),
            Some(Chord::FontIncrease)
        ));
        assert!(matches!(
            bindings.chord(&ch("+"), Modifiers::CTRL, Location::Numpad),
            Some(Chord::FontIncrease)
        ));
    }
}
