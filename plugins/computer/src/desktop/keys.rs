//! Keysym, XKB name, pointer button, scroll-step, and X11 keymap translation
//! shared by the isolated Linux `desktop` X11 and Wayland drivers.

use crate::backend::{KeyModifier, MouseButton};

pub const XK_BACKSPACE: u32 = 0xff08;
pub const XK_TAB: u32 = 0xff09;
pub const XK_RETURN: u32 = 0xff0d;
pub const XK_ESCAPE: u32 = 0xff1b;
pub const XK_DELETE: u32 = 0xffff;
pub const XK_HOME: u32 = 0xff50;
pub const XK_LEFT: u32 = 0xff51;
pub const XK_UP: u32 = 0xff52;
pub const XK_RIGHT: u32 = 0xff53;
pub const XK_DOWN: u32 = 0xff54;
pub const XK_PAGE_UP: u32 = 0xff55;
pub const XK_PAGE_DOWN: u32 = 0xff56;
pub const XK_END: u32 = 0xff57;
pub const XK_INSERT: u32 = 0xff63;
pub const XK_F1: u32 = 0xffbe;
pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_SHIFT_R: u32 = 0xffe2;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_CONTROL_R: u32 = 0xffe4;
pub const XK_CAPS_LOCK: u32 = 0xffe5;
pub const XK_META_L: u32 = 0xffe7;
pub const XK_ALT_L: u32 = 0xffe9;
pub const XK_ALT_R: u32 = 0xffea;
pub const XK_SUPER_L: u32 = 0xffeb;
pub const XK_SUPER_R: u32 = 0xffec;
pub const XK_SPACE: u32 = 0x0020;

/// X11 pointer button numbers for wheel scrolling.
pub const X11_BUTTON_SCROLL_UP: u8 = 4;
pub const X11_BUTTON_SCROLL_DOWN: u8 = 5;
pub const X11_BUTTON_SCROLL_LEFT: u8 = 6;
pub const X11_BUTTON_SCROLL_RIGHT: u8 = 7;

/// Linux `input-event-codes.h` button codes used by `zwlr_virtual_pointer_v1`.
pub const EVDEV_BTN_LEFT: u32 = 0x110;
pub const EVDEV_BTN_RIGHT: u32 = 0x111;
pub const EVDEV_BTN_MIDDLE: u32 = 0x112;

/// Logical pixels corresponding to one discrete mouse-wheel notch.
pub const SCROLL_PIXELS_PER_STEP: f64 = 120.0;
/// Maximum discrete wheel steps emitted per axis in a single `scroll` call.
pub const MAX_SCROLL_STEPS: i32 = 50;

/// Maps a [`MouseButton`] to its X11 core/XTEST button number (`1..=3`).
pub const fn mouse_button_to_x11(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    }
}

/// Maps a [`MouseButton`] to its Linux evdev code for Wayland virtual pointers.
pub const fn mouse_button_to_evdev(button: MouseButton) -> u32 {
    match button {
        MouseButton::Left => EVDEV_BTN_LEFT,
        MouseButton::Right => EVDEV_BTN_RIGHT,
        MouseButton::Middle => EVDEV_BTN_MIDDLE,
    }
}

/// Converts a logical-pixel scroll delta into bounded discrete wheel notches.
///
/// Non-zero finite deltas always produce at least `±1` step so small scrolls
/// are never dropped, and clamp to `±MAX_SCROLL_STEPS`.
pub fn scroll_delta_to_steps(delta: f64) -> Result<i32, String> {
    if !delta.is_finite() {
        return Err("scroll delta must be finite".into());
    }
    if delta == 0.0 {
        return Ok(0);
    }
    let mag = (delta.abs() / SCROLL_PIXELS_PER_STEP)
        .round()
        .clamp(1.0, f64::from(MAX_SCROLL_STEPS)) as i32;
    Ok(if delta < 0.0 { -mag } else { mag })
}

/// Maps a [`KeyModifier`] to the `wtype -M/-m` modifier token.
pub const fn modifier_to_wtype(modifier: KeyModifier) -> &'static str {
    match modifier {
        KeyModifier::Shift => "shift",
        KeyModifier::Control => "ctrl",
        KeyModifier::Alt => "alt",
        KeyModifier::Meta => "logo",
    }
}

/// Maps a single character (for `insert_text`) to its X11 keysym.
///
/// Permits `\n`, `\r`, `\t`, printable ASCII, Latin-1 (`0x00a0..=0x00ff`), and
/// arbitrary Unicode scalar values via the X11 `0x0100_0000 | cp` convention;
/// rejects NUL and other control characters fail-closed.
pub fn char_to_keysym(ch: char) -> Result<u32, String> {
    match ch {
        '\n' | '\r' => Ok(XK_RETURN),
        '\t' => Ok(XK_TAB),
        c if c.is_control() => Err(format!(
            "unsupported control character U+{:04X} in typed text",
            c as u32
        )),
        c => {
            let cp = c as u32;
            if (0x0020..=0x007e).contains(&cp) || (0x00a0..=0x00ff).contains(&cp) {
                Ok(cp)
            } else {
                Ok(0x0100_0000 | cp)
            }
        }
    }
}

/// Maps a canonical DOM/named key (as returned by `parse_key_chord`) or single
/// printable character to its X11 keysym.
pub fn key_to_keysym(raw: &str) -> Result<u32, String> {
    if raw == " " {
        return Ok(XK_SPACE);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("invalid empty or control key".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(sym) = match lower.as_str() {
        "enter" | "return" => Some(XK_RETURN),
        "tab" => Some(XK_TAB),
        "escape" | "esc" => Some(XK_ESCAPE),
        "backspace" => Some(XK_BACKSPACE),
        "delete" | "del" => Some(XK_DELETE),
        "insert" => Some(XK_INSERT),
        "space" | "spacebar" => Some(XK_SPACE),
        "arrowup" | "up" => Some(XK_UP),
        "arrowdown" | "down" => Some(XK_DOWN),
        "arrowleft" | "left" => Some(XK_LEFT),
        "arrowright" | "right" => Some(XK_RIGHT),
        "home" => Some(XK_HOME),
        "end" => Some(XK_END),
        "pageup" => Some(XK_PAGE_UP),
        "pagedown" => Some(XK_PAGE_DOWN),
        "shift" | "shiftleft" => Some(XK_SHIFT_L),
        "shiftright" => Some(XK_SHIFT_R),
        "control" | "ctrl" | "controlleft" => Some(XK_CONTROL_L),
        "controlright" => Some(XK_CONTROL_R),
        "alt" | "option" | "altleft" => Some(XK_ALT_L),
        "altright" => Some(XK_ALT_R),
        "meta" | "cmd" | "command" | "super" | "metaleft" => Some(XK_SUPER_L),
        "metaright" => Some(XK_SUPER_R),
        "capslock" => Some(XK_CAPS_LOCK),
        "plus" => Some(u32::from(b'+')),
        "minus" => Some(u32::from(b'-')),
        "comma" => Some(u32::from(b',')),
        "period" => Some(u32::from(b'.')),
        "slash" => Some(u32::from(b'/')),
        _ => None,
    } {
        return Ok(sym);
    }
    if let Some(num) = lower.strip_prefix('f').and_then(|s| s.parse::<u32>().ok()) {
        if (1..=24).contains(&num) {
            return Ok(XK_F1 + (num - 1));
        }
    }
    let mut chars = trimmed.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return char_to_keysym(ch);
    }
    Err(format!("unsupported desktop key '{trimmed}'"))
}

/// Maps a canonical DOM/named key or single printable character to an XKB
/// keysym name accepted by `wtype -P/-p` (never starting with `-`).
pub fn key_to_xkb_name(raw: &str) -> Result<String, String> {
    let sym = key_to_keysym(raw)?;
    let named = match sym {
        XK_RETURN => "Return",
        XK_TAB => "Tab",
        XK_ESCAPE => "Escape",
        XK_BACKSPACE => "BackSpace",
        XK_DELETE => "Delete",
        XK_INSERT => "Insert",
        XK_SPACE => "space",
        XK_UP => "Up",
        XK_DOWN => "Down",
        XK_LEFT => "Left",
        XK_RIGHT => "Right",
        XK_HOME => "Home",
        XK_END => "End",
        XK_PAGE_UP => "Page_Up",
        XK_PAGE_DOWN => "Page_Down",
        XK_SHIFT_L => "Shift_L",
        XK_SHIFT_R => "Shift_R",
        XK_CONTROL_L => "Control_L",
        XK_CONTROL_R => "Control_R",
        XK_ALT_L => "Alt_L",
        XK_ALT_R => "Alt_R",
        XK_SUPER_L => "Super_L",
        XK_SUPER_R => "Super_R",
        XK_META_L => "Meta_L",
        XK_CAPS_LOCK => "Caps_Lock",
        s if (XK_F1..=XK_F1 + 23).contains(&s) => return Ok(format!("F{}", s - XK_F1 + 1)),
        s if (0x30..=0x39).contains(&s)
            || (0x41..=0x5a).contains(&s)
            || (0x61..=0x7a).contains(&s) =>
        {
            return Ok(char::from(s as u8).to_string());
        }
        0x21 => "exclam",
        0x22 => "quotedbl",
        0x23 => "numbersign",
        0x24 => "dollar",
        0x25 => "percent",
        0x26 => "ampersand",
        0x27 => "apostrophe",
        0x28 => "parenleft",
        0x29 => "parenright",
        0x2a => "asterisk",
        0x2b => "plus",
        0x2c => "comma",
        0x2d => "minus",
        0x2e => "period",
        0x2f => "slash",
        0x3a => "colon",
        0x3b => "semicolon",
        0x3c => "less",
        0x3d => "equal",
        0x3e => "greater",
        0x3f => "question",
        0x40 => "at",
        0x5b => "bracketleft",
        0x5c => "backslash",
        0x5d => "bracketright",
        0x5e => "asciicircum",
        0x5f => "underscore",
        0x60 => "grave",
        0x7b => "braceleft",
        0x7c => "bar",
        0x7d => "braceright",
        0x7e => "asciitilde",
        s if (0x00a0..=0x00ff).contains(&s) => return Ok(format!("U{s:04X}")),
        s if s >= 0x0100_0000 => return Ok(format!("U{:04X}", s & 0x00ff_ffff)),
        _ => return Err(format!("unsupported XKB keysym 0x{sym:x}")),
    };
    Ok(named.to_string())
}

/// Resolved X11 keycode plus whether `Shift` must be held to produce the keysym.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedKeycode {
    pub keycode: u8,
    pub needs_shift: bool,
}

/// Parsed X11 `GetKeyboardMapping` table with a ring of unused scratch keycodes
/// for injecting unmapped Unicode keysyms without clobbering active bindings.
#[derive(Debug, Clone)]
pub struct X11Keymap {
    min_keycode: u8,
    syms_per_keycode: usize,
    keysyms: Vec<u32>,
    scratch_pool: Vec<u8>,
    scratch_cursor: usize,
    scratch_assigned: Vec<(u8, u32)>,
}

impl X11Keymap {
    /// Builds a keymap from a `GetKeyboardMapping` reply.
    pub fn new(
        min_keycode: u8,
        max_keycode: u8,
        syms_per_keycode: u8,
        keysyms: Vec<u32>,
    ) -> Result<Self, String> {
        if min_keycode < 8 || max_keycode < min_keycode {
            return Err(format!(
                "invalid X11 keycode range {min_keycode}..={max_keycode}"
            ));
        }
        let count = usize::from(max_keycode - min_keycode) + 1;
        let stride = usize::from(syms_per_keycode);
        if stride == 0 {
            return Err("X11 keyboard mapping has 0 keysyms per keycode".into());
        }
        let expected = count.saturating_mul(stride);
        if keysyms.len() < expected {
            return Err(format!(
                "truncated X11 keyboard mapping: got {} keysyms, expected {expected}",
                keysyms.len()
            ));
        }
        let mut scratch_pool = Vec::new();
        for idx in (0..count).rev() {
            let row = &keysyms[idx * stride..(idx + 1) * stride];
            if row.iter().all(|&s| s == 0) {
                scratch_pool.push(min_keycode + idx as u8);
            }
        }
        Ok(Self {
            min_keycode,
            syms_per_keycode: stride,
            keysyms: keysyms[..expected].to_vec(),
            scratch_pool,
            scratch_cursor: 0,
            scratch_assigned: Vec::new(),
        })
    }

    fn keycode_count(&self) -> usize {
        self.keysyms.len() / self.syms_per_keycode
    }

    /// Returns the first keycode producing `Shift_L` or `Shift_R`.
    pub fn shift_keycode(&self) -> Option<u8> {
        self.lookup_exact(XK_SHIFT_L)
            .or_else(|| self.lookup_exact(XK_SHIFT_R))
            .map(|r| r.keycode)
    }

    /// Looks up `keysym` in the base keymap (with standard modifier fallbacks
    /// such as `Super_L` -> `Meta_L` and `Shift_L` -> `Shift_R`) and previously
    /// assigned scratch slots.
    pub fn lookup(&self, keysym: u32) -> Option<ResolvedKeycode> {
        if let Some(hit) = self.lookup_exact(keysym) {
            return Some(hit);
        }
        let fallback = match keysym {
            XK_SHIFT_L => Some(XK_SHIFT_R),
            XK_SHIFT_R => Some(XK_SHIFT_L),
            XK_CONTROL_L => Some(XK_CONTROL_R),
            XK_CONTROL_R => Some(XK_CONTROL_L),
            XK_ALT_L => Some(XK_ALT_R),
            XK_ALT_R => Some(XK_ALT_L),
            XK_SUPER_L => Some(XK_META_L),
            XK_SUPER_R => Some(XK_SUPER_L),
            _ => None,
        };
        if let Some(fb) = fallback {
            if let Some(hit) = self.lookup_exact(fb) {
                return Some(hit);
            }
        }
        self.scratch_assigned
            .iter()
            .find(|&&(_, sym)| sym == keysym)
            .map(|&(keycode, _)| ResolvedKeycode {
                keycode,
                needs_shift: false,
            })
    }

    fn lookup_exact(&self, keysym: u32) -> Option<ResolvedKeycode> {
        if keysym == 0 {
            return None;
        }
        let count = self.keycode_count();
        let stride = self.syms_per_keycode;
        // Prefer unshifted column 0 before shifted column 1.
        for idx in 0..count {
            let row = &self.keysyms[idx * stride..(idx + 1) * stride];
            let (col0, _) = effective_pair(row);
            if col0 == keysym {
                return Some(ResolvedKeycode {
                    keycode: self.min_keycode + idx as u8,
                    needs_shift: false,
                });
            }
        }
        for idx in 0..count {
            let row = &self.keysyms[idx * stride..(idx + 1) * stride];
            let (_, col1) = effective_pair(row);
            if col1 == keysym {
                return Some(ResolvedKeycode {
                    keycode: self.min_keycode + idx as u8,
                    needs_shift: true,
                });
            }
        }
        None
    }

    /// Inspects the next scratch keycode that would be used for `keysym`
    /// without mutating keymap state. Returns `(keycode, needs_server_remap)`.
    pub fn peek_scratch(&self, keysym: u32) -> Option<(u8, bool)> {
        if let Some(&(kc, _)) = self.scratch_assigned.iter().find(|&&(_, s)| s == keysym) {
            return Some((kc, false));
        }
        if self.scratch_pool.is_empty() {
            return None;
        }
        let kc = self.scratch_pool[self.scratch_cursor % self.scratch_pool.len()];
        Some((kc, true))
    }

    /// Commits a server-remapped scratch keycode returned by [`Self::peek_scratch`].
    pub fn commit_scratch(&mut self, keycode: u8, keysym: u32) {
        if !self.scratch_pool.is_empty() {
            self.scratch_cursor = (self.scratch_cursor + 1) % self.scratch_pool.len();
        }
        self.scratch_assigned.retain(|&(existing, _)| existing != keycode);
        self.scratch_assigned.push((keycode, keysym));
    }

    /// Allocates (or reuses) an unused scratch keycode for `keysym`.
    ///
    /// Returns `(keycode, needs_server_remap)`.
    pub fn allocate_scratch(&mut self, keysym: u32) -> Option<(u8, bool)> {
        let (kc, remap) = self.peek_scratch(keysym)?;
        if remap {
            self.commit_scratch(kc, keysym);
        }
        Some((kc, remap))
    }

    /// Returns all scratch keycodes modified during this connection so they can
    /// be restored to `NoSymbol` on close.
    pub fn dirty_scratch_keycodes(&self) -> Vec<u8> {
        self.scratch_assigned.iter().map(|&(kc, _)| kc).collect()
    }
}

/// Applies the X11 core protocol rule for single-keysym alphabetic groups.
fn effective_pair(row: &[u32]) -> (u32, u32) {
    let k0 = row.first().copied().unwrap_or(0);
    let k1 = row.get(1).copied().unwrap_or(0);
    if k1 == 0 {
        if (0x61..=0x7a).contains(&k0) {
            return (k0, k0 - 0x20);
        }
        if (0x41..=0x5a).contains(&k0) {
            return (k0 + 0x20, k0);
        }
    }
    (k0, k1)
}
