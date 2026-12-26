//! Pure, cross-platform wire codecs and parsers for Linux host-desktop support:
//! - X11 `RANDR` 1.5 (`RRQueryVersion`, `RRGetMonitors`) monitor geometry
//! - X11 `XInput2` (`XIQueryVersion`, `XIQueryDevice`, `XISelectEvents`,
//!   `xXIRawEvent`) passive physical-input and `Ctrl+Period` kill-switch decoding
//! - Local `DISPLAY` / `WAYLAND_DISPLAY` socket resolution (zero remote TCP)
//! - `xdg-desktop-portal` D-Bus introspection & `org.a11y.Bus.GetAddress` parsing
//! - Sway/i3 IPC (`GET_TREE`, `GET_OUTPUTS`) active-window focus and output parsing

use crate::backend::WindowInfo;
use crate::coords::LogicalPoint;
use crate::host::contention::HidEvent;
use crate::host::coords::{HostDisplayInfo, QuartzRect, X11MonitorSpec};
use crate::host::scope::FocusInfo;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

// RandR minor opcodes (randr.h / randrproto.h).
pub const RR_QUERY_VERSION: u8 = 0;
pub const RR_GET_MONITORS: u8 = 42;
const RR_MONITOR_INFO_LEN: usize = 24;
const MAX_RANDR_MONITORS: usize = 32;

// XInput2 constants (XI2.h / XI2proto.h).
pub const XI_SELECT_EVENTS: u8 = 46;
pub const XI_QUERY_VERSION: u8 = 47;
pub const XI_QUERY_DEVICE: u8 = 48;
pub const XI_ALL_DEVICES: u16 = 0;
pub const XI_ALL_MASTER_DEVICES: u16 = 1;
pub const XI_MASTER_POINTER: u16 = 1;
pub const XI_MASTER_KEYBOARD: u16 = 2;
pub const XI_VALUATOR_CLASS: u16 = 2;
pub const XI_MODE_ABSOLUTE: u8 = 1;
pub const XI_RAW_KEY_PRESS: u16 = 13;
pub const XI_RAW_KEY_RELEASE: u16 = 14;
pub const XI_RAW_BUTTON_PRESS: u16 = 15;
pub const XI_RAW_BUTTON_RELEASE: u16 = 16;
pub const XI_RAW_MOTION: u16 = 17;
pub const X11_GENERIC_EVENT: u8 = 35;
const MAX_XI_DEVICES: usize = 256;

// Sway / i3 IPC framing constants.
pub const SWAY_IPC_MAGIC: &[u8; 6] = b"i3-ipc";
pub const SWAY_IPC_RUN_COMMAND: u32 = 0;
pub const SWAY_IPC_GET_OUTPUTS: u32 = 3;
pub const SWAY_IPC_GET_TREE: u32 = 4;

/// Decoded `xRRMonitorInfo` entry from `RRGetMonitors`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RandrMonitor {
    pub name_atom: u32,
    pub primary: bool,
    pub automatic: bool,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

/// Encodes `RRQueryVersion(major, minor)` (12 bytes).
pub fn encode_rr_query_version(rr_opcode: u8, major: u32, minor: u32) -> [u8; 12] {
    let mut req = [0u8; 12];
    req[0] = rr_opcode;
    req[1] = RR_QUERY_VERSION;
    req[2..4].copy_from_slice(&3u16.to_le_bytes());
    req[4..8].copy_from_slice(&major.to_le_bytes());
    req[8..12].copy_from_slice(&minor.to_le_bytes());
    req
}

/// Parses `(major, minor)` from an `RRQueryVersion` 32-byte reply header.
pub fn parse_rr_query_version_reply(hdr: &[u8; 32]) -> (u32, u32) {
    (
        u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]),
        u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]),
    )
}

/// Encodes `RRGetMonitors(window, get_active)` (12 bytes).
pub fn encode_rr_get_monitors(rr_opcode: u8, window: u32, get_active: bool) -> [u8; 12] {
    let mut req = [0u8; 12];
    req[0] = rr_opcode;
    req[1] = RR_GET_MONITORS;
    req[2..4].copy_from_slice(&3u16.to_le_bytes());
    req[4..8].copy_from_slice(&window.to_le_bytes());
    req[8] = u8::from(get_active);
    req
}

/// Parses `RRGetMonitors` reply payload into bounded [`RandrMonitor`] records.
pub fn parse_rr_get_monitors_reply(
    hdr: &[u8; 32],
    extra: &[u8],
) -> Result<Vec<RandrMonitor>, String> {
    let count = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    if count > MAX_RANDR_MONITORS {
        return Err(format!(
            "RRGetMonitors reported {count} monitors (max {MAX_RANDR_MONITORS})"
        ));
    }
    let mut pos = 0usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + RR_MONITOR_INFO_LEN > extra.len() {
            return Err("truncated RRGetMonitors monitor entry".into());
        }
        let s = &extra[pos..pos + RR_MONITOR_INFO_LEN];
        let name_atom = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        let primary = s[4] != 0;
        let automatic = s[5] != 0;
        let noutput = usize::from(u16::from_le_bytes([s[6], s[7]]));
        let x = i16::from_le_bytes([s[8], s[9]]);
        let y = i16::from_le_bytes([s[10], s[11]]);
        let width = u16::from_le_bytes([s[12], s[13]]);
        let height = u16::from_le_bytes([s[14], s[15]]);
        pos += RR_MONITOR_INFO_LEN;
        let outputs_bytes = noutput
            .checked_mul(4)
            .ok_or_else(|| "RRGetMonitors output count overflow".to_string())?;
        if pos + outputs_bytes > extra.len() {
            return Err("truncated RRGetMonitors output list".into());
        }
        pos += outputs_bytes;
        if width > 0 && height > 0 {
            out.push(RandrMonitor {
                name_atom,
                primary,
                automatic,
                x,
                y,
                width,
                height,
            });
        }
    }
    Ok(out)
}

fn sanitize_monitor_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        .take(64)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Converts parsed RandR monitors into [`HostDisplayInfo`] entries keyed by
/// stable `GetAtomName` (or `name_atom`) so unplugging monitor 0 cannot re-bind
/// its `display_id` onto monitor 1.
pub fn randr_monitors_to_displays(
    monitors: &[RandrMonitor],
    atom_names: &BTreeMap<u32, String>,
    scale_factor: f64,
) -> Result<Vec<HostDisplayInfo>, String> {
    let mut out = Vec::with_capacity(monitors.len());
    let mut seen = BTreeSet::new();
    for (idx, m) in monitors.iter().enumerate() {
        let resolved_name = (m.name_atom != 0)
            .then(|| atom_names.get(&m.name_atom))
            .flatten()
            .and_then(|s| sanitize_monitor_name(s));
        let mut display_id = if let Some(ref name) = resolved_name {
            format!("x11-{name}")
        } else if m.name_atom != 0 {
            format!("x11-atom-{}", m.name_atom)
        } else {
            format!("x11-{idx}")
        };
        if !seen.insert(display_id.clone()) {
            display_id = if m.name_atom != 0 {
                format!("{display_id}-{}", m.name_atom)
            } else {
                format!("{display_id}-{idx}")
            };
            if !seen.insert(display_id.clone()) {
                display_id = format!("{display_id}-{idx}");
                seen.insert(display_id.clone());
            }
        }
        out.push(HostDisplayInfo::from_x11_monitor(X11MonitorSpec {
            display_id,
            name: resolved_name.or_else(|| (m.name_atom != 0).then(|| format!("atom-{}", m.name_atom))),
            primary: m.primary,
            root_x: i32::from(m.x),
            root_y: i32::from(m.y),
            physical_width: u32::from(m.width),
            physical_height: u32::from(m.height),
            scale_factor,
        })?);
    }
    Ok(out)
}

/// Decoded `xXIDeviceInfo` entry from `XIQueryDevice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XiDeviceInfo {
    pub device_id: u16,
    pub use_kind: u16,
    pub name: String,
    pub enabled: bool,
    pub is_xtest: bool,
    pub absolute_axes: BTreeSet<u16>,
}

/// Encodes `XIQueryVersion(major, minor)` (8 bytes).
pub fn encode_xi_query_version(xi_opcode: u8, major: u16, minor: u16) -> [u8; 8] {
    let mut req = [0u8; 8];
    req[0] = xi_opcode;
    req[1] = XI_QUERY_VERSION;
    req[2..4].copy_from_slice(&2u16.to_le_bytes());
    req[4..6].copy_from_slice(&major.to_le_bytes());
    req[6..8].copy_from_slice(&minor.to_le_bytes());
    req
}

/// Parses `(major, minor)` from an `XIQueryVersion` 32-byte reply header.
pub fn parse_xi_query_version_reply(hdr: &[u8; 32]) -> (u16, u16) {
    (
        u16::from_le_bytes([hdr[8], hdr[9]]),
        u16::from_le_bytes([hdr[10], hdr[11]]),
    )
}

/// Encodes `XIQueryDevice(device_id)` (8 bytes).
pub fn encode_xi_query_device(xi_opcode: u8, device_id: u16) -> [u8; 8] {
    let mut req = [0u8; 8];
    req[0] = xi_opcode;
    req[1] = XI_QUERY_DEVICE;
    req[2..4].copy_from_slice(&2u16.to_le_bytes());
    req[4..6].copy_from_slice(&device_id.to_le_bytes());
    req
}

/// Parses `XIQueryDevice` reply payload, tagging `XTEST` virtual devices and
/// recording absolute valuator axes.
pub fn parse_xi_query_device_reply(
    hdr: &[u8; 32],
    extra: &[u8],
) -> Result<Vec<XiDeviceInfo>, String> {
    let num_devices = usize::from(u16::from_le_bytes([hdr[8], hdr[9]]));
    if num_devices > MAX_XI_DEVICES {
        return Err(format!(
            "XIQueryDevice reported {num_devices} devices (max {MAX_XI_DEVICES})"
        ));
    }
    let mut pos = 0usize;
    let mut out = Vec::with_capacity(num_devices);
    for _ in 0..num_devices {
        if pos + 12 > extra.len() {
            return Err("truncated XIQueryDevice header".into());
        }
        let h = &extra[pos..pos + 12];
        let device_id = u16::from_le_bytes([h[0], h[1]]);
        let use_kind = u16::from_le_bytes([h[2], h[3]]);
        let num_classes = usize::from(u16::from_le_bytes([h[6], h[7]]));
        let name_len = usize::from(u16::from_le_bytes([h[8], h[9]]));
        let enabled = h[10] != 0;
        pos += 12;
        let padded_name = (name_len + 3) & !3;
        if pos + padded_name > extra.len() {
            return Err("truncated XIQueryDevice name".into());
        }
        let name = String::from_utf8_lossy(&extra[pos..pos + name_len]).into_owned();
        pos += padded_name;

        let mut absolute_axes = BTreeSet::new();
        for _ in 0..num_classes {
            if pos + 8 > extra.len() {
                return Err("truncated XIQueryDevice class header".into());
            }
            let cls_type = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
            let cls_words = usize::from(u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]));
            let cls_bytes = cls_words
                .checked_mul(4)
                .ok_or_else(|| "XIQueryDevice class length overflow".to_string())?;
            if cls_bytes < 8 || pos + cls_bytes > extra.len() {
                return Err("invalid XIQueryDevice class length".into());
            }
            if cls_type == XI_VALUATOR_CLASS && cls_bytes >= 44 {
                let axis_num = u16::from_le_bytes([extra[pos + 6], extra[pos + 7]]);
                let mode = extra[pos + 40];
                if mode == XI_MODE_ABSOLUTE {
                    absolute_axes.insert(axis_num);
                }
            }
            pos += cls_bytes;
        }
        let is_xtest = name.to_ascii_lowercase().contains("xtest");
        out.push(XiDeviceInfo {
            device_id,
            use_kind,
            name,
            enabled,
            is_xtest,
            absolute_axes,
        });
    }
    Ok(out)
}

/// Encodes `XISelectEvents` on `root` for raw key, button, and motion events
/// (`device_id` = `XI_ALL_MASTER_DEVICES` or `XI_ALL_DEVICES`, 20 bytes).
pub fn encode_xi_select_raw_events(xi_opcode: u8, root: u32, device_id: u16) -> [u8; 20] {
    let mask: u32 = (1u32 << XI_RAW_KEY_PRESS)
        | (1u32 << XI_RAW_KEY_RELEASE)
        | (1u32 << XI_RAW_BUTTON_PRESS)
        | (1u32 << XI_RAW_BUTTON_RELEASE)
        | (1u32 << XI_RAW_MOTION);
    let mut req = [0u8; 20];
    req[0] = xi_opcode;
    req[1] = XI_SELECT_EVENTS;
    req[2..4].copy_from_slice(&5u16.to_le_bytes());
    req[4..8].copy_from_slice(&root.to_le_bytes());
    req[8..10].copy_from_slice(&1u16.to_le_bytes()); // num_masks = 1
    req[12..14].copy_from_slice(&device_id.to_le_bytes());
    req[14..16].copy_from_slice(&1u16.to_le_bytes()); // mask_len = 1 (4 bytes)
    req[16..20].copy_from_slice(&mask.to_le_bytes());
    req
}

/// Decoded `xXIRawEvent` generic event packet.
#[derive(Debug, Clone, PartialEq)]
pub struct XiRawEvent {
    pub evtype: u16,
    pub device_id: u16,
    pub source_id: u16,
    pub detail: u32,
    pub axis_x: Option<f64>,
    pub axis_y: Option<f64>,
}

/// Parses an XInput2 `xXIRawEvent` from a 32-byte header and trailing payload.
/// Returns `Ok(None)` for unrelated X11 or non-raw XI2 events.
pub fn parse_xi_raw_event(
    xi_opcode: u8,
    hdr: &[u8; 32],
    extra: &[u8],
) -> Result<Option<XiRawEvent>, String> {
    if (hdr[0] & 0x7f) != X11_GENERIC_EVENT || hdr[1] != xi_opcode {
        return Ok(None);
    }
    let evtype = u16::from_le_bytes([hdr[8], hdr[9]]);
    if !matches!(
        evtype,
        XI_RAW_KEY_PRESS
            | XI_RAW_KEY_RELEASE
            | XI_RAW_BUTTON_PRESS
            | XI_RAW_BUTTON_RELEASE
            | XI_RAW_MOTION
    ) {
        return Ok(None);
    }
    let device_id = u16::from_le_bytes([hdr[10], hdr[11]]);
    let detail = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let source_id = u16::from_le_bytes([hdr[20], hdr[21]]);
    let valuators_words = usize::from(u16::from_le_bytes([hdr[22], hdr[23]]));
    let mask_bytes = valuators_words
        .checked_mul(4)
        .ok_or_else(|| "XI2 raw event valuator mask overflow".to_string())?;
    if mask_bytes > extra.len() {
        return Err("truncated XI2 raw event valuator mask".into());
    }
    let mask = &extra[..mask_bytes];
    let mut val_pos = mask_bytes;
    let mut axis_x = None;
    let mut axis_y = None;
    if evtype == XI_RAW_MOTION && !mask.is_empty() {
        if (mask[0] & 0x01) != 0 {
            if val_pos + 8 > extra.len() {
                return Err("truncated XI2 raw event axis 0 FP3232".into());
            }
            axis_x = Some(decode_fp3232(&extra[val_pos..val_pos + 8]));
            val_pos += 8;
        }
        if (mask[0] & 0x02) != 0 {
            if val_pos + 8 > extra.len() {
                return Err("truncated XI2 raw event axis 1 FP3232".into());
            }
            axis_y = Some(decode_fp3232(&extra[val_pos..val_pos + 8]));
        }
    }
    Ok(Some(XiRawEvent {
        evtype,
        device_id,
        source_id,
        detail,
        axis_x,
        axis_y,
    }))
}

fn decode_fp3232(bytes: &[u8]) -> f64 {
    let integral = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let frac = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    f64::from(integral) + f64::from(frac) / 4_294_967_296.0
}

/// Stateful translator converting [`XiRawEvent`]s into secret-free [`HidEvent`]s
/// while distinguishing `XTEST` virtual devices and tracking `Ctrl+Period`.
///
/// Note: X11 `XTEST` carries no per-event user-data tag, so remote-desktop
/// servers (e.g. VNC) that inject human input through `XTEST` share the virtual
/// `XTEST` device. Pointer drift between agent actions still yields via
/// `QueryPointer`, while remote-desktop human keypresses/`Ctrl+Period` should
/// use Workbench `Mod+Period` or `computer/host_stop`.
#[derive(Debug, Clone)]
pub struct XiRawTranslator {
    xtest_devices: BTreeSet<u16>,
    master_devices: BTreeSet<u16>,
    absolute_devices: BTreeMap<u16, BTreeSet<u16>>,
    last_abs: BTreeMap<u16, (Option<f64>, Option<f64>)>,
    ctrl_keycodes: BTreeSet<u32>,
    other_mod_keycodes: BTreeSet<u32>,
    period_keycodes: BTreeSet<u32>,
    held_ctrl: BTreeSet<u32>,
    held_other_mods: BTreeSet<u32>,
    ignore_masters: bool,
}

impl XiRawTranslator {
    pub fn new(
        devices: &[XiDeviceInfo],
        ctrl_keycodes: BTreeSet<u32>,
        other_mod_keycodes: BTreeSet<u32>,
        period_keycodes: BTreeSet<u32>,
        ignore_masters: bool,
    ) -> Self {
        let mut xtest_devices = BTreeSet::new();
        let mut master_devices = BTreeSet::new();
        let mut absolute_devices = BTreeMap::new();
        for d in devices {
            if d.is_xtest {
                xtest_devices.insert(d.device_id);
            }
            if matches!(d.use_kind, XI_MASTER_POINTER | XI_MASTER_KEYBOARD) {
                master_devices.insert(d.device_id);
            }
            if !d.absolute_axes.is_empty() {
                absolute_devices.insert(d.device_id, d.absolute_axes.clone());
            }
        }
        Self {
            xtest_devices,
            master_devices,
            absolute_devices,
            last_abs: BTreeMap::new(),
            ctrl_keycodes,
            other_mod_keycodes,
            period_keycodes,
            held_ctrl: BTreeSet::new(),
            held_other_mods: BTreeSet::new(),
            ignore_masters,
        }
    }

    /// Translates one raw XI2 event, returning `None` for ignored master
    /// duplicates, key releases, or zero-delta motion.
    pub fn translate(&mut self, ev: &XiRawEvent) -> Option<HidEvent> {
        if self.ignore_masters && self.master_devices.contains(&ev.device_id) {
            return None;
        }
        let is_syn = self.xtest_devices.contains(&ev.device_id)
            || (ev.source_id != 0 && self.xtest_devices.contains(&ev.source_id));
        match ev.evtype {
            XI_RAW_KEY_PRESS => {
                if !is_syn {
                    if self.ctrl_keycodes.contains(&ev.detail) {
                        self.held_ctrl.insert(ev.detail);
                    }
                    if self.other_mod_keycodes.contains(&ev.detail) {
                        self.held_other_mods.insert(ev.detail);
                    }
                }
                let is_kill_switch = !is_syn
                    && !self.held_ctrl.is_empty()
                    && self.held_other_mods.is_empty()
                    && self.period_keycodes.contains(&ev.detail);
                Some(HidEvent::KeyPress {
                    is_kill_switch,
                    user_data: None,
                    is_synthetic_device: is_syn,
                })
            }
            XI_RAW_KEY_RELEASE => {
                if !is_syn {
                    self.held_ctrl.remove(&ev.detail);
                    self.held_other_mods.remove(&ev.detail);
                }
                None
            }
            XI_RAW_BUTTON_PRESS | XI_RAW_BUTTON_RELEASE => Some(HidEvent::PointerButton {
                user_data: None,
                is_synthetic_device: is_syn,
            }),
            XI_RAW_MOTION => {
                let dev_key = if ev.source_id != 0 {
                    ev.source_id
                } else {
                    ev.device_id
                };
                let abs_axes = self.absolute_devices.get(&dev_key);
                let is_abs_x = abs_axes.is_some_and(|s| s.contains(&0));
                let is_abs_y = abs_axes.is_some_and(|s| s.contains(&1));
                let entry = self.last_abs.entry(dev_key).or_insert((None, None));
                let dx = match (ev.axis_x, is_abs_x) {
                    (Some(v), true) => {
                        let prev = entry.0.replace(v);
                        prev.map_or(0.0, |p| v - p)
                    }
                    (Some(v), false) => v,
                    (None, _) => 0.0,
                };
                let dy = match (ev.axis_y, is_abs_y) {
                    (Some(v), true) => {
                        let prev = entry.1.replace(v);
                        prev.map_or(0.0, |p| v - p)
                    }
                    (Some(v), false) => v,
                    (None, _) => 0.0,
                };
                if dx == 0.0 && dy == 0.0 {
                    return None;
                }
                Some(HidEvent::PointerDelta {
                    dx,
                    dy,
                    user_data: None,
                    is_synthetic_device: is_syn,
                })
            }
            _ => None,
        }
    }
}

/// Resolved local X11 Unix socket target (never connects to remote TCP hosts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalX11Target {
    pub display_label: String,
    pub display_num: Option<u32>,
    pub socket_path: PathBuf,
}

/// Parses a local X11 `DISPLAY` string (`:0`, `:1.0`, `unix:0`, `unix/:0`, or
/// an explicit absolute Unix socket path) into a [`LocalX11Target`].
pub fn parse_local_x11_display(raw: &str) -> Result<LocalX11Target, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("X11 display must be non-empty without control chars".into());
    }
    if trimmed.starts_with('/') {
        if crate::config::has_dot_segment(trimmed) {
            return Err("X11 socket path must not contain '.' or '..' segments".into());
        }
        let path = PathBuf::from(trimmed);
        let display_num = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.strip_prefix('X'))
            .and_then(|s| s.parse::<u32>().ok());
        return Ok(LocalX11Target {
            display_label: display_num.map_or_else(|| "x11:local".into(), |n| format!(":{n}")),
            display_num,
            socket_path: path,
        });
    }
    let rest = trimmed
        .strip_prefix("unix/:")
        .or_else(|| trimmed.strip_prefix("unix:"))
        .or_else(|| trimmed.strip_prefix(':'))
        .ok_or_else(|| {
            format!(
                "computer_host only accepts local Unix X11 displays (e.g. ':0' or '/tmp/.X11-unix/X0'), got '{trimmed}'"
            )
        })?;
    let (num_str, screen_str) = match rest.split_once('.') {
        Some((n, s)) => (n, Some(s)),
        None => (rest, None),
    };
    let num: u32 = num_str
        .parse()
        .map_err(|_| format!("invalid local X11 display number in '{trimmed}'"))?;
    if num > 65_535 {
        return Err(format!("X11 display number {num} exceeds 65535"));
    }
    if let Some(scr) = screen_str {
        let screen: u32 = scr
            .parse()
            .map_err(|_| format!("invalid local X11 screen suffix in '{trimmed}'"))?;
        if screen != 0 {
            return Err(format!(
                "computer_host only supports X11 screen 0 (got screen {screen} in '{trimmed}')"
            ));
        }
    }
    Ok(LocalX11Target {
        display_label: format!(":{num}"),
        display_num: Some(num),
        socket_path: PathBuf::from(format!("/tmp/.X11-unix/X{num}")),
    })
}

/// Resolves a local `WAYLAND_DISPLAY` socket path (absolute or relative to
/// `XDG_RUNTIME_DIR`), rejecting traversal and control characters.
pub fn resolve_local_wayland_socket(
    wayland_display: &str,
    xdg_runtime_dir: Option<&Path>,
) -> Result<(PathBuf, PathBuf, String), String> {
    let trimmed = wayland_display.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("WAYLAND_DISPLAY must be non-empty without control chars".into());
    }
    if crate::config::has_dot_segment(trimmed) {
        return Err("WAYLAND_DISPLAY must not contain '.' or '..' segments".into());
    }
    let path = if trimmed.starts_with('/') {
        PathBuf::from(trimmed)
    } else {
        if trimmed.contains(['/', '\\']) {
            return Err("relative WAYLAND_DISPLAY must be a bare socket name".into());
        }
        let dir = xdg_runtime_dir
            .ok_or_else(|| "XDG_RUNTIME_DIR is required for relative WAYLAND_DISPLAY".to_string())?;
        dir.join(trimmed)
    };
    let parent = path
        .parent()
        .ok_or_else(|| "Wayland socket path has no parent directory".to_string())?
        .to_path_buf();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Wayland socket path has invalid filename".to_string())?
        .to_string();
    Ok((path, parent, name))
}

/// Portal interfaces detected via non-interactive D-Bus introspection of
/// `org.freedesktop.portal.Desktop` at `/org/freedesktop/portal/desktop`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PortalInterfaces {
    pub screencast: bool,
    pub remote_desktop: bool,
    pub global_shortcuts: bool,
}

/// Parses `org.freedesktop.DBus.Introspectable.Introspect` XML (or
/// `busctl --json=short call` JSON wrapping it) for portal interfaces.
pub fn parse_portal_introspect(raw: &str) -> PortalInterfaces {
    let xml = parse_busctl_call_string(raw).unwrap_or_else(|_| raw.to_string());
    PortalInterfaces {
        screencast: xml.contains("org.freedesktop.portal.ScreenCast"),
        remote_desktop: xml.contains("org.freedesktop.portal.RemoteDesktop"),
        global_shortcuts: xml.contains("org.freedesktop.portal.GlobalShortcuts"),
    }
}

/// Parses `busctl --json=short call` output returning a single string (`data[0]`).
pub fn parse_busctl_call_string(raw: &str) -> Result<String, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse busctl call JSON: {e}"))?;
    val.get("data")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "busctl call JSON missing string data[0]".to_string())
}

/// Parses Sway `GET_OUTPUTS` JSON into active [`HostDisplayInfo`] entries.
pub fn parse_sway_outputs(raw: &str) -> Result<Vec<HostDisplayInfo>, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse sway GET_OUTPUTS JSON: {e}"))?;
    let arr = val
        .as_array()
        .ok_or_else(|| "sway GET_OUTPUTS must be a JSON array".to_string())?;
    let mut out = Vec::new();
    for item in arr {
        if item.get("active").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(rect) = parse_sway_rect(item.get("rect")) else {
            continue;
        };
        let scale = item.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
        let rotated = item
            .get("transform")
            .and_then(Value::as_str)
            .is_some_and(|t| matches!(t, "90" | "270" | "flipped-90" | "flipped-270"));
        let (pw, ph) = match item.get("current_mode") {
            Some(mode) => match (
                mode.get("width").and_then(Value::as_u64),
                mode.get("height").and_then(Value::as_u64),
            ) {
                (Some(w), Some(h)) if w > 0 && h > 0 => {
                    let (rw, rh) = if rotated { (h, w) } else { (w, h) };
                    (
                        u32::try_from(rw).map_err(|_| "sway output width overflow".to_string())?,
                        u32::try_from(rh).map_err(|_| "sway output height overflow".to_string())?,
                    )
                }
                _ => (
                    (rect.width * scale).round().max(1.0) as u32,
                    (rect.height * scale).round().max(1.0) as u32,
                ),
            },
            None => (
                (rect.width * scale).round().max(1.0) as u32,
                (rect.height * scale).round().max(1.0) as u32,
            ),
        };
        let primary = item.get("primary").and_then(Value::as_bool) == Some(true)
            || (out.is_empty() && item.get("focused").and_then(Value::as_bool) == Some(true));
        out.push(HostDisplayInfo::from_quartz_bounds(
            name,
            Some(name.to_string()),
            primary,
            rect,
            pw,
            ph,
        )?);
    }
    Ok(out)
}

/// Validates a Sway `RUN_COMMAND` JSON reply (`[{"success": true}, ...]`).
pub fn parse_sway_command_reply(raw: &str) -> Result<(), String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse sway RUN_COMMAND JSON: {e}"))?;
    let arr = val
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "sway RUN_COMMAND reply must be a non-empty JSON array".to_string())?;
    for item in arr {
        if item.get("success").and_then(Value::as_bool) != Some(true) {
            let msg = item
                .get("error")
                .and_then(Value::as_str)
                .map(|s| crate::framing::truncate_utf8(crate::framing::sanitize_untrusted_text(s).trim(), 160))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "command returned success=false".to_string());
            return Err(format!("sway command failed: {msg}"));
        }
    }
    Ok(())
}

struct SwayWindowNode {
    info: FocusInfo,
    focused: bool,
    visible: bool,
    layer: u8,
    order: usize,
}

fn collect_sway_windows(raw: &str) -> Result<(Vec<SwayWindowNode>, bool), String> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse sway GET_TREE JSON: {e}"))?;
    let mut out = Vec::new();
    let mut stack: Vec<(&Value, Option<String>, bool)> = vec![(&root, None, false)];
    let mut visited = 0usize;
    let mut truncated = false;
    while let Some((node, cur_output, in_floating)) = stack.pop() {
        visited += 1;
        if visited > 4_096 {
            truncated = true;
            break;
        }
        let node_type = node.get("type").and_then(Value::as_str).unwrap_or("");
        let output = if node_type == "output" {
            node.get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(cur_output)
        } else {
            cur_output
        };
        let is_floating = in_floating || node_type == "floating_con";
        let app_id = node
            .get("app_id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                node.get("window_properties")
                    .and_then(|wp| wp.get("class"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            })
            .map(str::to_string);
        let app_name = node
            .get("window_properties")
            .and_then(|wp| wp.get("instance"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let has_pid = node.get("pid").and_then(Value::as_u64);
        if matches!(node_type, "con" | "floating_con") && (app_id.is_some() || has_pid.is_some()) {
            let wid = node.get("id").and_then(Value::as_u64).map(|id| id.to_string());
            let title = node
                .get("name")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let rect = parse_sway_rect(node.get("rect"));
            let focused = node.get("focused").and_then(Value::as_bool) == Some(true);
            let visible = output.as_deref() != Some("__i3")
                && node.get("visible").and_then(Value::as_bool) != Some(false);
            let fs_mode = node.get("fullscreen_mode").and_then(Value::as_u64).unwrap_or(0);
            let layer = if fs_mode >= 2 {
                3
            } else if fs_mode == 1 {
                2
            } else {
                u8::from(is_floating)
            };
            let order = out.len();
            out.push(SwayWindowNode {
                info: FocusInfo {
                    app_id,
                    app_name,
                    window_id: wid,
                    window_title: title,
                    window_bounds: rect,
                    display_id: output.clone(),
                    pid: has_pid.and_then(|p| u32::try_from(p).ok()),
                    secure_input: false,
                    is_security_dialog: false,
                },
                focused,
                visible,
                layer,
                order,
            });
        }
        // Push `floating_nodes` before `nodes` so DFS visits tiled `nodes`
        // first and `floating_nodes` second, each in bottom-to-top array order.
        for (key, child_float) in [("floating_nodes", true), ("nodes", is_floating)] {
            if let Some(children) = node.get(key).and_then(Value::as_array) {
                for ch in children.iter().rev() {
                    stack.push((ch, output.clone(), child_float));
                }
            }
        }
    }
    Ok((out, truncated))
}

/// Parses Sway `GET_TREE` JSON into `(focused, windows)`.
pub fn parse_sway_tree(raw: &str) -> Result<(Option<FocusInfo>, Vec<WindowInfo>), String> {
    let (nodes, _) = collect_sway_windows(raw)?;
    let mut focused = None;
    let mut windows = Vec::with_capacity(nodes.len());
    for n in nodes {
        if let (Some(ref id), Some(r)) = (&n.info.window_id, n.info.window_bounds) {
            windows.push(WindowInfo {
                window_id: id.clone(),
                title: n.info.window_title.clone().unwrap_or_default(),
                app_id: n.info.app_id.clone(),
                x: r.x.round() as i32,
                y: r.y.round() as i32,
                width: r.width.round().max(0.0) as u32,
                height: r.height.round().max(0.0) as u32,
                focused: n.focused,
            });
        }
        if n.focused && focused.is_none() {
            focused = Some(n.info);
        }
    }
    Ok((focused, windows))
}

/// Returns the topmost visible Sway window containing `point` (ordering
/// global fullscreen > output fullscreen > `floating_nodes` > tiled `nodes`,
/// breaking ties by bottom-to-top array order). Fails closed on truncated trees.
pub fn sway_window_at_point(raw: &str, point: LogicalPoint) -> Result<Option<FocusInfo>, String> {
    let (nodes, truncated) = collect_sway_windows(raw)?;
    if truncated {
        return Err("sway GET_TREE exceeded 4096 nodes during pointer hit-test".into());
    }
    Ok(nodes
        .into_iter()
        .filter(|n| n.visible && n.info.window_bounds.is_some_and(|r| r.contains(point)))
        .max_by_key(|n| (n.layer, n.order))
        .map(|n| n.info))
}

fn parse_sway_rect(val: Option<&Value>) -> Option<QuartzRect> {
    let r = val?;
    let rect = QuartzRect {
        x: r.get("x")?.as_f64()?,
        y: r.get("y")?.as_f64()?,
        width: r.get("width")?.as_f64()?,
        height: r.get("height")?.as_f64()?,
    };
    rect.validate().ok()?;
    Some(rect)
}
