//! Cross-platform bounded `@eN` accessibility-tree projection and sensitivity
//! classifier for macOS `AXUIElement` trees (and hermetic tests on all OSes).
//!
//! Redacts `AXSecureTextField` and credential-labelled values unconditionally,
//! propagates `Credential` / `FileUpload` sensitivity from ancestor dialogs/sheets,
//! and maps Quartz logical bounds (including negative-origin secondary monitors)
//! onto `DisplayGeometry`.

use crate::backend::{ResolvedRef, SnapshotOptions, TargetSensitivity};
use crate::coords::{DisplayGeometry, LogicalPoint, NormRect};
use crate::framing::sanitize_untrusted_text;
use crate::host::coords::QuartzRect;
use std::collections::BTreeMap;

/// Maximum raw `AXUIElement` nodes traversed per snapshot.
pub const MAX_AX_RAW_NODES: usize = 2_000;
/// Maximum `AXUIElement` recursion depth.
pub const MAX_AX_DEPTH: usize = 24;
const MAX_LABEL_CHARS: usize = 160;
const MAX_VALUE_CHARS: usize = 120;

/// Raw accessibility node extracted from macOS `AXUIElement` (or a fake host).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawAxNode {
    pub role: String,
    pub subrole: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub value: Option<String>,
    pub identifier: Option<String>,
    pub bounds: Option<QuartzRect>,
    pub enabled: bool,
    pub focused: bool,
    pub selected: bool,
    pub checked: Option<bool>,
    pub depth: usize,
    /// Optional index into the same slice pointing to the parent node.
    pub parent: Option<usize>,
}

/// Built `@eN` snapshot and resolved reference table.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltAxSnapshot {
    pub tree_text: String,
    pub node_count: usize,
    pub refs: BTreeMap<String, ResolvedRef>,
    pub truncated: bool,
}

/// Returns `true` when an `AXUIElement` role/subrole is interactive.
pub fn is_ax_interactive(role: &str, subrole: Option<&str>) -> bool {
    if matches!(
        subrole,
        Some(
            "AXSecureTextField"
                | "AXSearchField"
                | "AXCloseButton"
                | "AXMinimizeButton"
                | "AXZoomButton"
                | "AXFullScreenButton"
                | "AXSwitch"
                | "AXToggle"
                | "AXTabButton"
                | "AXIncrementArrow"
                | "AXDecrementArrow"
        )
    ) {
        return true;
    }
    matches!(
        role,
        "AXButton"
            | "AXCheckBox"
            | "AXRadioButton"
            | "AXPopUpButton"
            | "AXMenuButton"
            | "AXMenuItem"
            | "AXMenuBarItem"
            | "AXComboBox"
            | "AXTextField"
            | "AXTextArea"
            | "AXSecureTextField"
            | "AXLink"
            | "AXSlider"
            | "AXIncrementor"
            | "AXColorWell"
            | "AXDisclosureTriangle"
            | "AXTab"
            | "AXCell"
            | "AXRow"
            | "AXDateField"
            | "AXTimeField"
            | "AXSegmentedControl"
            | "AXSwitch"
    )
}

/// Classifies a single `AXUIElement` node's intrinsic sensitivity.
pub fn classify_ax_node(node: &RawAxNode) -> TargetSensitivity {
    if node.role == "AXSecureTextField" || node.subrole.as_deref() == Some("AXSecureTextField") {
        return TargetSensitivity::Credential;
    }
    let id_lower = node
        .identifier
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if id_lower.contains("nsopenpanel")
        || id_lower.contains("nssavepanel")
        || id_lower.contains("open-panel")
        || id_lower.contains("save-panel")
    {
        return TargetSensitivity::FileUpload;
    }
    let is_text_input = matches!(
        node.role.as_str(),
        "AXTextField" | "AXTextArea" | "AXComboBox"
    );
    let raw_label = format!(
        "{} {} {}",
        node.title.as_deref().unwrap_or(""),
        node.description.as_deref().unwrap_or(""),
        node.identifier.as_deref().unwrap_or("")
    );
    let label = raw_label.to_ascii_lowercase();
    if is_text_input && has_credential_hint(&raw_label, &label) {
        return TargetSensitivity::Credential;
    }
    if matches!(node.role.as_str(), "AXSheet" | "AXDialog" | "AXWindow")
        && matches!(
            node.subrole.as_deref(),
            Some("AXDialog" | "AXSystemDialog" | "AXSheet")
        )
        && (label.contains("choose file")
            || label.contains("select file")
            || label.contains("upload file")
            || label.contains("open file"))
    {
        return TargetSensitivity::FileUpload;
    }
    TargetSensitivity::Normal
}

fn has_credential_hint(raw: &str, lower: &str) -> bool {
    const HINTS: &[&str] = &[
        "password",
        "passcode",
        "passphrase",
        "one-time code",
        "one time code",
        "verification code",
        "credit card",
        "card number",
        "security code",
        "secret key",
        "api key",
    ];
    const TOKEN_HINTS: &[&str] = &["2fa", "totp", "otp", "cvv", "cvc"];
    if HINTS.iter().any(|h| lower.contains(h)) {
        return true;
    }
    let mut tok = String::new();
    let chars: Vec<char> = raw.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !tok.is_empty() && TOKEN_HINTS.contains(&tok.as_str()) {
                return true;
            }
            tok.clear();
            continue;
        }
        let split_camel = !tok.is_empty()
            && ch.is_ascii_uppercase()
            && (chars[idx - 1].is_ascii_lowercase()
                || chars.get(idx + 1).is_some_and(char::is_ascii_lowercase));
        if split_camel {
            if TOKEN_HINTS.contains(&tok.as_str()) {
                return true;
            }
            tok.clear();
        }
        tok.push(ch.to_ascii_lowercase());
    }
    !tok.is_empty() && TOKEN_HINTS.contains(&tok.as_str())
}

pub(crate) fn merge_sensitivity(a: TargetSensitivity, b: TargetSensitivity) -> TargetSensitivity {
    match (a, b) {
        (TargetSensitivity::Credential, _) | (_, TargetSensitivity::Credential) => {
            TargetSensitivity::Credential
        }
        (TargetSensitivity::FileUpload, _) | (_, TargetSensitivity::FileUpload) => {
            TargetSensitivity::FileUpload
        }
        (TargetSensitivity::Download, _) | (_, TargetSensitivity::Download) => {
            TargetSensitivity::Download
        }
        _ => TargetSensitivity::Normal,
    }
}

/// Computes effective per-node sensitivity inheriting ancestor `Credential` /
/// `FileUpload` classifications with a bounded cycle-safe parent walk.
pub fn compute_ax_sensitivities(nodes: &[RawAxNode]) -> Vec<TargetSensitivity> {
    let intrinsic: Vec<TargetSensitivity> = nodes.iter().map(classify_ax_node).collect();
    let mut out = intrinsic.clone();
    for i in 0..nodes.len() {
        let mut sens = intrinsic[i];
        let mut cur = nodes[i].parent;
        let mut steps = 0usize;
        while let Some(p) = cur {
            if p >= nodes.len() || p == i || steps >= MAX_AX_DEPTH {
                break;
            }
            sens = merge_sensitivity(sens, intrinsic[p]);
            if sens == TargetSensitivity::Credential {
                break;
            }
            cur = nodes[p].parent;
            steps += 1;
        }
        out[i] = sens;
    }
    out
}

/// Projects raw `AXUIElement` nodes into a compact, bounded `@eN` tree and
/// resolved coordinate map on `geometry`.
pub fn build_ax_snapshot(
    nodes: &[RawAxNode],
    geometry: DisplayGeometry,
    opts: SnapshotOptions,
) -> BuiltAxSnapshot {
    let sensitivities = compute_ax_sensitivities(nodes);
    let max_nodes = opts.max_nodes.max(1);
    let max_bytes = opts.max_bytes.max(128);
    let mut lines = String::new();
    let mut refs = BTreeMap::new();
    let mut node_count = 0usize;
    let mut next_ref = 1usize;
    let mut truncated = false;

    for (idx, node) in nodes.iter().enumerate() {
        if node.role.trim().is_empty() {
            continue;
        }
        let sens = sensitivities[idx];
        let interactive = is_ax_interactive(&node.role, node.subrole.as_deref());
        let sensitive = sens != TargetSensitivity::Normal;
        if opts.interactive_only && !interactive && !sensitive {
            continue;
        }
        let name = clean_snippet(
            node.title
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(node.description.as_deref()),
            MAX_LABEL_CHARS,
        );
        let value = if sens == TargetSensitivity::Credential {
            node.value
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(|_| "[REDACTED]".to_string())
        } else {
            clean_snippet(node.value.as_deref(), MAX_VALUE_CHARS)
        };

        // Skip unnamed structural containers to keep snapshots compact.
        if !interactive
            && !sensitive
            && name.is_none()
            && value.is_none()
            && matches!(
                node.role.as_str(),
                "AXGroup" | "AXSplitGroup" | "AXScrollArea" | "AXUnknown" | "AXLayoutArea"
            )
        {
            continue;
        }

        if node_count >= max_nodes {
            truncated = true;
            break;
        }

        let resolved = if interactive || sensitive {
            node.bounds
                .and_then(|b| resolve_ax_bounds(b, geometry, &node.role, sens, next_ref))
        } else {
            None
        };

        let indent = "  ".repeat(node.depth.min(12));
        let role_label = short_ax_role(&node.role, node.subrole.as_deref());
        let mut line = String::new();
        line.push_str(&indent);
        if let Some(ref r) = resolved {
            line.push_str(&r.ref_id);
            line.push(' ');
        }
        line.push_str(&role_label);
        if let Some(ref n) = name {
            line.push_str(" \"");
            line.push_str(n);
            line.push('"');
        }
        if let Some(ref v) = value {
            if name.as_deref() != Some(v.as_str()) {
                line.push_str(" value=\"");
                line.push_str(v);
                line.push('"');
            }
        }
        let mut states = Vec::new();
        if node.focused {
            states.push("focused");
        }
        if !node.enabled && interactive {
            states.push("disabled");
        }
        if node.selected {
            states.push("selected");
        }
        if node.checked == Some(true) {
            states.push("checked");
        }
        match sens {
            TargetSensitivity::Credential => states.push("credential"),
            TargetSensitivity::FileUpload => states.push("file_upload"),
            TargetSensitivity::Download => states.push("download"),
            TargetSensitivity::Normal => {}
        }
        if !states.is_empty() {
            line.push_str(" [");
            line.push_str(&states.join(","));
            line.push(']');
        }

        let extra = line.len() + usize::from(!lines.is_empty());
        if lines.len() + extra > max_bytes {
            truncated = true;
            break;
        }
        if !lines.is_empty() {
            lines.push('\n');
        }
        lines.push_str(&line);
        if let Some(r) = resolved {
            refs.insert(r.ref_id.clone(), r);
            next_ref += 1;
        }
        node_count += 1;
    }

    BuiltAxSnapshot {
        tree_text: lines,
        node_count,
        refs,
        truncated,
    }
}

/// Inspects the highest sensitivity at `point` (or of the focused node when
/// `point` is `None`) across a raw `AXUIElement` node list.
pub fn inspect_ax_sensitivity(
    nodes: &[RawAxNode],
    point: Option<LogicalPoint>,
) -> TargetSensitivity {
    let sensitivities = compute_ax_sensitivities(nodes);
    let mut best = TargetSensitivity::Normal;
    for (idx, node) in nodes.iter().enumerate() {
        let sens = sensitivities[idx];
        if sens == TargetSensitivity::Normal {
            continue;
        }
        let hit = match point {
            Some(pt) => node
                .bounds
                .is_some_and(|b| b.validate().is_ok() && b.contains(pt)),
            None => node.focused,
        };
        if hit {
            best = merge_sensitivity(best, sens);
            if best == TargetSensitivity::Credential {
                return best;
            }
        }
    }
    best
}

fn resolve_ax_bounds(
    bounds: QuartzRect,
    geometry: DisplayGeometry,
    role: &str,
    sensitivity: TargetSensitivity,
    ref_num: usize,
) -> Option<ResolvedRef> {
    bounds.validate().ok()?;
    let disp = QuartzRect {
        x: geometry.origin_x,
        y: geometry.origin_y,
        width: f64::from(geometry.logical_width),
        height: f64::from(geometry.logical_height),
    };
    let x1 = bounds.x.max(disp.x);
    let y1 = bounds.y.max(disp.y);
    let x2 = (bounds.x + bounds.width).min(disp.x + disp.width);
    let y2 = (bounds.y + bounds.height).min(disp.y + disp.height);
    if x2 <= x1 || y2 <= y1 {
        return None;
    }
    let center = LogicalPoint {
        x: x1 + (x2 - x1) * 0.5,
        y: y1 + (y2 - y1) * 0.5,
    };
    let n1 = geometry.logical_to_norm(LogicalPoint { x: x1, y: y1 }).ok()?;
    let n2 = geometry.logical_to_norm(LogicalPoint { x: x2, y: y2 }).ok()?;
    let bounds_norm = NormRect::new(n1.x, n1.y, n2.x, n2.y).ok();
    Some(ResolvedRef {
        ref_id: format!("@e{ref_num}"),
        role: role.to_string(),
        center,
        bounds_norm,
        sensitivity,
    })
}

fn short_ax_role(role: &str, subrole: Option<&str>) -> String {
    if subrole == Some("AXSecureTextField") || role == "AXSecureTextField" {
        return "secure_text_field".to_string();
    }
    let stripped = role.strip_prefix("AX").unwrap_or(role);
    stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(40)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn clean_snippet(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let s = raw?;
    let sanitized = sanitize_untrusted_text(s);
    let collapsed: String = sanitized
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('"', "'")
        .chars()
        .take(max_chars)
        .collect();
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

/// macOS HIToolbox virtual keycode for `kVK_ANSI_Period` (`Cmd+.` kill switch).
pub const MACOS_KVK_PERIOD: u16 = 0x2F;

/// Resolved macOS `CGEvent` key representation (virtual keycode from
/// `HIToolbox/Events.h`, or a single printable Unicode scalar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosKeySpec {
    Virtual { keycode: u16, needs_shift: bool },
    Unicode(char),
}

/// Maps a canonical DOM/named key or single printable character to a macOS
/// [`MacosKeySpec`] (pure and testable on all OSes).
pub fn macos_key_to_spec(raw: &str) -> Result<MacosKeySpec, String> {
    if raw == " " {
        return Ok(MacosKeySpec::Virtual {
            keycode: 0x31,
            needs_shift: false,
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("invalid empty or control key".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some((keycode, needs_shift)) = match lower.as_str() {
        "enter" | "return" => Some((0x24, false)),
        "tab" => Some((0x30, false)),
        "space" | "spacebar" => Some((0x31, false)),
        "backspace" => Some((0x33, false)),
        "escape" | "esc" => Some((0x35, false)),
        "metaright" => Some((0x36, false)),
        "meta" | "cmd" | "command" | "super" | "win" | "metaleft" => Some((0x37, false)),
        "shift" | "shiftleft" => Some((0x38, false)),
        "capslock" => Some((0x39, false)),
        "alt" | "option" | "opt" | "altleft" => Some((0x3A, false)),
        "control" | "ctrl" | "controlleft" => Some((0x3B, false)),
        "shiftright" => Some((0x3C, false)),
        "altright" => Some((0x3D, false)),
        "controlright" => Some((0x3E, false)),
        "f1" => Some((0x7A, false)),
        "f2" => Some((0x78, false)),
        "f3" => Some((0x63, false)),
        "f4" => Some((0x76, false)),
        "f5" => Some((0x60, false)),
        "f6" => Some((0x61, false)),
        "f7" => Some((0x62, false)),
        "f8" => Some((0x64, false)),
        "f9" => Some((0x65, false)),
        "f10" => Some((0x6D, false)),
        "f11" => Some((0x67, false)),
        "f12" => Some((0x6F, false)),
        "f13" => Some((0x69, false)),
        "f14" => Some((0x6B, false)),
        "f15" => Some((0x71, false)),
        "f16" => Some((0x6A, false)),
        "f17" => Some((0x40, false)),
        "f18" => Some((0x4F, false)),
        "f19" => Some((0x50, false)),
        "f20" => Some((0x5A, false)),
        "insert" | "help" => Some((0x72, false)),
        "home" => Some((0x73, false)),
        "pageup" => Some((0x74, false)),
        "delete" | "del" => Some((0x75, false)),
        "end" => Some((0x77, false)),
        "pagedown" => Some((0x79, false)),
        "arrowleft" | "left" => Some((0x7B, false)),
        "arrowright" | "right" => Some((0x7C, false)),
        "arrowdown" | "down" => Some((0x7D, false)),
        "arrowup" | "up" => Some((0x7E, false)),
        "plus" => Some((0x18, true)),
        "minus" => Some((0x1B, false)),
        "comma" => Some((0x2B, false)),
        "period" => Some((MACOS_KVK_PERIOD, false)),
        "slash" => Some((0x2C, false)),
        _ => None,
    } {
        return Ok(MacosKeySpec::Virtual {
            keycode,
            needs_shift,
        });
    }
    let mut chars = trimmed.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return Err(format!("unsupported macOS host key '{trimmed}'"));
    };
    let needs_shift = ch.is_ascii_uppercase();
    if let Some(keycode) = match ch.to_ascii_lowercase() {
        'a' => Some(0x00),
        's' => Some(0x01),
        'd' => Some(0x02),
        'f' => Some(0x03),
        'h' => Some(0x04),
        'g' => Some(0x05),
        'z' => Some(0x06),
        'x' => Some(0x07),
        'c' => Some(0x08),
        'v' => Some(0x09),
        'b' => Some(0x0B),
        'q' => Some(0x0C),
        'w' => Some(0x0D),
        'e' => Some(0x0E),
        'r' => Some(0x0F),
        'y' => Some(0x10),
        't' => Some(0x11),
        '1' => Some(0x12),
        '2' => Some(0x13),
        '3' => Some(0x14),
        '4' => Some(0x15),
        '6' => Some(0x16),
        '5' => Some(0x17),
        '=' => Some(0x18),
        '9' => Some(0x19),
        '7' => Some(0x1A),
        '-' => Some(0x1B),
        '8' => Some(0x1C),
        '0' => Some(0x1D),
        ']' => Some(0x1E),
        'o' => Some(0x1F),
        'u' => Some(0x20),
        '[' => Some(0x21),
        'i' => Some(0x22),
        'p' => Some(0x23),
        'l' => Some(0x25),
        'j' => Some(0x26),
        '\'' => Some(0x27),
        'k' => Some(0x28),
        ';' => Some(0x29),
        '\\' => Some(0x2A),
        ',' => Some(0x2B),
        '/' => Some(0x2C),
        'n' => Some(0x2D),
        'm' => Some(0x2E),
        '.' => Some(MACOS_KVK_PERIOD),
        '`' => Some(0x32),
        _ => None,
    } {
        return Ok(MacosKeySpec::Virtual {
            keycode,
            needs_shift,
        });
    }
    Ok(MacosKeySpec::Unicode(ch))
}

/// Splits UTF-8 `text` into UTF-16 slices of at most `max_units` (clamped `>= 2`)
/// without ever splitting a surrogate pair (for `CGEventKeyboardSetUnicodeString`).
pub fn chunk_utf16_for_cgevent(text: &str, max_units: usize) -> Vec<Vec<u16>> {
    let cap = max_units.max(2);
    let mut chunks = Vec::new();
    let mut cur = Vec::with_capacity(cap);
    let mut buf = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if cur.len() + encoded.len() > cap && !cur.is_empty() {
            chunks.push(std::mem::replace(&mut cur, Vec::with_capacity(cap)));
        }
        cur.extend_from_slice(encoded);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}
