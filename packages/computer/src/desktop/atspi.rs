//! Optional AT-SPI2 [`AccessibilityBackend`] for isolated Linux `desktop`
//! sessions.
//!
//! Queries a private per-session accessibility D-Bus (never the operator's host
//! session bus) via bounded `busctl --json=short` calls (or an injected
//! [`AtspiTransport`] for hermetic tests). Supports both modern
//! `((so)(so)(so)iiassusau)` and legacy `((so)(so)(so)a(so)assusau)` (plus Qt
//! `((so)(so)a(so)assusau)`) `org.a11y.atspi.Cache.GetItems` tuples, detects
//! `ROLE_PASSWORD_TEXT` (`40`) and `ROLE_FILE_CHOOSER` (`19`), and never reads,
//! echoes, or descends into credential field contents.

use crate::backend::{
    A11ySnapshot, ResolvedRef, SnapshotOptions, TargetInfo, TargetSensitivity, WindowInfo,
};
use crate::coords::{DisplayGeometry, LogicalPoint, NormRect, PixelPoint};
use super::atspi_filter::filter_snapshot_windows;
pub use super::atspi_filter::AtspiFilter;
use crate::desktop::isolation::{apply_isolated_env, run_bounded_command, SessionEnvSpec};
use crate::framing::truncate_utf8;
use async_trait::async_trait;
use impromptu_core::lock_or_recover;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const ATSPI_REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
pub const ATSPI_REGISTRY_PATH: &str = "/org/a11y/atspi/registry";
pub const ATSPI_ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
pub const ATSPI_CACHE_PATH: &str = "/org/a11y/atspi/cache";
pub const ATSPI_IFACE_ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub const ATSPI_IFACE_APPLICATION: &str = "org.a11y.atspi.Application";
pub const ATSPI_IFACE_CACHE: &str = "org.a11y.atspi.Cache";
pub const ATSPI_IFACE_COMPONENT: &str = "org.a11y.atspi.Component";
pub const ATSPI_IFACE_REGISTRY: &str = "org.a11y.atspi.Registry";

pub const ATSPI_COORD_TYPE_SCREEN: u32 = 0;
pub const ATSPI_COORD_TYPE_WINDOW: u32 = 1;

/// AT-SPI2 `AtspiRole` constants (verified against `Atspi-2.0`).
pub const ROLE_ALERT: u32 = 2;
pub const ROLE_CHECK_BOX: u32 = 7;
pub const ROLE_CHECK_MENU_ITEM: u32 = 8;
pub const ROLE_COMBO_BOX: u32 = 11;
pub const ROLE_DIALOG: u32 = 16;
pub const ROLE_FILE_CHOOSER: u32 = 19;
pub const ROLE_FILLER: u32 = 20;
pub const ROLE_FRAME: u32 = 23;
pub const ROLE_ICON: u32 = 26;
pub const ROLE_IMAGE: u32 = 27;
pub const ROLE_LABEL: u32 = 29;
pub const ROLE_LIST: u32 = 31;
pub const ROLE_LIST_ITEM: u32 = 32;
pub const ROLE_MENU: u32 = 33;
pub const ROLE_MENU_BAR: u32 = 34;
pub const ROLE_MENU_ITEM: u32 = 35;
pub const ROLE_PAGE_TAB: u32 = 37;
pub const ROLE_PAGE_TAB_LIST: u32 = 38;
pub const ROLE_PANEL: u32 = 39;
pub const ROLE_PASSWORD_TEXT: u32 = 40;
pub const ROLE_POPUP_MENU: u32 = 41;
pub const ROLE_PROGRESS_BAR: u32 = 42;
pub const ROLE_BUTTON: u32 = 43;
pub const ROLE_RADIO_BUTTON: u32 = 44;
pub const ROLE_RADIO_MENU_ITEM: u32 = 45;
pub const ROLE_SCROLL_BAR: u32 = 48;
pub const ROLE_SCROLL_PANE: u32 = 49;
pub const ROLE_SEPARATOR: u32 = 50;
pub const ROLE_SLIDER: u32 = 51;
pub const ROLE_SPIN_BUTTON: u32 = 52;
pub const ROLE_STATUS_BAR: u32 = 54;
pub const ROLE_TABLE: u32 = 55;
pub const ROLE_TABLE_CELL: u32 = 56;
pub const ROLE_TERMINAL: u32 = 60;
pub const ROLE_TEXT: u32 = 61;
pub const ROLE_TOGGLE_BUTTON: u32 = 62;
pub const ROLE_TOOL_BAR: u32 = 63;
pub const ROLE_TOOL_TIP: u32 = 64;
pub const ROLE_TREE: u32 = 65;
pub const ROLE_WINDOW: u32 = 69;
pub const ROLE_PARAGRAPH: u32 = 73;
pub const ROLE_APPLICATION: u32 = 75;
pub const ROLE_ENTRY: u32 = 79;
pub const ROLE_DOCUMENT_FRAME: u32 = 82;
pub const ROLE_HEADING: u32 = 83;
pub const ROLE_SECTION: u32 = 85;
pub const ROLE_FORM: u32 = 87;
pub const ROLE_LINK: u32 = 88;
pub const ROLE_TREE_ITEM: u32 = 91;
pub const ROLE_DOCUMENT_WEB: u32 = 95;
pub const ROLE_GROUPING: u32 = 99;
pub const ROLE_NOTIFICATION: u32 = 101;
pub const ROLE_ARTICLE: u32 = 109;
pub const ROLE_LANDMARK: u32 = 110;
pub const ROLE_STATIC: u32 = 116;

/// AT-SPI2 `AtspiStateType` bit indices (verified against `Atspi-2.0`).
pub const STATE_ACTIVE: u32 = 1;
pub const STATE_CHECKED: u32 = 4;
pub const STATE_DEFUNCT: u32 = 6;
pub const STATE_EDITABLE: u32 = 7;
pub const STATE_ENABLED: u32 = 8;
pub const STATE_EXPANDED: u32 = 10;
pub const STATE_FOCUSABLE: u32 = 11;
pub const STATE_FOCUSED: u32 = 12;
pub const STATE_PRESSED: u32 = 20;
pub const STATE_SELECTED: u32 = 23;
pub const STATE_SENSITIVE: u32 = 24;
pub const STATE_SHOWING: u32 = 25;
pub const STATE_VISIBLE: u32 = 30;
pub const STATE_READ_ONLY: u32 = 43;

const MAX_ATSPI_APPS: usize = 16;
const MAX_ATSPI_LIST_APPS: usize = 64;
const MAX_ATSPI_NODE_CHILDREN: usize = 256;
const MAX_ATSPI_EXPANSION_CALLS: usize = 32;
const MAX_ATSPI_RAW_ITEMS: usize = 8_192;
const MAX_SENSITIVE_HIT_CHECKS: usize = 32;
const MAX_TREE_DEPTH: usize = 24;
const MAX_LABEL_BYTES: usize = 160;
const MAX_BUSCTL_STDOUT: usize = 2 * 1024 * 1024;
const MAX_BUSCTL_STDERR: usize = 8 * 1024;
const BUSCTL_TIMEOUT: Duration = Duration::from_secs(3);
const ATSPI_WAKEUP_DELAYS_MS: &[u64] = &[25, 50, 100, 150];

/// D-Bus `(sender, object_path)` reference identifying one AT-SPI2 object.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AtspiObjectRef {
    pub bus_name: String,
    pub path: String,
}

/// Screen-space bounding rectangle returned by `Component.GetExtents(0)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtspiExtents {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl AtspiExtents {
    pub fn contains_pixel(self, px: PixelPoint) -> bool {
        if self.width <= 0 || self.height <= 0 {
            return false;
        }
        let x = i64::from(px.x);
        let y = i64::from(px.y);
        let x0 = i64::from(self.x);
        let y0 = i64::from(self.y);
        x >= x0 && x < x0 + i64::from(self.width) && y >= y0 && y < y0 + i64::from(self.height)
    }
}

/// One parsed `org.a11y.atspi.Cache.GetItems` accessible entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtspiCacheItem {
    pub obj: AtspiObjectRef,
    pub parent: Option<AtspiObjectRef>,
    pub children: Vec<AtspiObjectRef>,
    pub child_count: Option<usize>,
    pub index_in_parent: i32,
    pub interfaces: Vec<String>,
    pub name: String,
    pub role: u32,
    pub states: Vec<u32>,
}

impl AtspiCacheItem {
    pub fn has_state(&self, bit: u32) -> bool {
        let word = (bit / 32) as usize;
        let shift = bit % 32;
        self.states
            .get(word)
            .is_some_and(|&w| (w & (1u32 << shift)) != 0)
    }

    pub fn has_component(&self) -> bool {
        self.interfaces.iter().any(|i| i == ATSPI_IFACE_COMPONENT)
    }

    pub fn sensitivity(&self) -> TargetSensitivity {
        classify_atspi_role(self.role)
    }
}

/// Toolkit identity read from `org.a11y.atspi.Application` (`ToolkitName` /
/// `Version`) so toolkits that omit screen coordinates in
/// `Component.GetExtents(0)` (e.g. GTK 4.x) can be resolved from window-local
/// `Component.GetExtents(1)` plus the enclosing top-level window origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtspiToolkitInfo {
    pub name: String,
    pub version: String,
}

impl AtspiToolkitInfo {
    /// Returns `true` for GTK 4+ toolkits whose `Component.GetExtents(0)`
    /// always reports `(0, 0, w, h)` and whose `Component.GetExtents(1)`
    /// reports window-local coordinates shifted by `-surface_transform`.
    pub fn is_gtk4_or_newer(&self) -> bool {
        self.name.eq_ignore_ascii_case("gtk")
            && self
                .version
                .split('.')
                .next()
                .and_then(|m| m.parse::<u32>().ok())
                .is_some_and(|major| major >= 4)
    }
}

/// Enclosing top-level window metadata captured alongside an [`AtspiRefEntry`]
/// so `resolve_ref` can map window-relative `GetExtents(1)` coordinates back to
/// live screen-space pixels (even if the window moved after `snapshot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtspiFrameRef {
    pub obj: AtspiObjectRef,
    pub title: String,
    pub active: bool,
}

/// Stored `@eN` reference resolved against `Component.GetExtents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtspiRefEntry {
    pub ref_id: String,
    pub obj: AtspiObjectRef,
    pub role: String,
    pub sensitivity: TargetSensitivity,
    pub has_component: bool,
    pub frame: Option<AtspiFrameRef>,
}

/// Output of [`build_atspi_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAtspiTree {
    pub tree_text: String,
    pub refs: BTreeMap<String, AtspiRefEntry>,
    pub node_count: usize,
    pub truncated: bool,
}

/// Classifies an AT-SPI2 role into [`TargetSensitivity`].
pub const fn classify_atspi_role(role: u32) -> TargetSensitivity {
    match role {
        ROLE_PASSWORD_TEXT => TargetSensitivity::Credential,
        ROLE_FILE_CHOOSER => TargetSensitivity::FileUpload,
        _ => TargetSensitivity::Normal,
    }
}

/// Returns a compact lowercase label for an AT-SPI2 role ID.
pub fn atspi_role_name(role: u32) -> String {
    let s = match role {
        ROLE_ALERT => "alert",
        ROLE_CHECK_BOX => "checkbox",
        ROLE_CHECK_MENU_ITEM => "check_menu_item",
        ROLE_COMBO_BOX => "combobox",
        ROLE_DIALOG => "dialog",
        ROLE_FILE_CHOOSER => "file_chooser",
        ROLE_FILLER => "filler",
        ROLE_FRAME => "frame",
        ROLE_ICON => "icon",
        ROLE_IMAGE => "image",
        ROLE_LABEL => "label",
        ROLE_LIST => "list",
        ROLE_LIST_ITEM => "list_item",
        ROLE_MENU => "menu",
        ROLE_MENU_BAR => "menu_bar",
        ROLE_MENU_ITEM => "menu_item",
        ROLE_PAGE_TAB => "tab",
        ROLE_PAGE_TAB_LIST => "tab_list",
        ROLE_PANEL => "panel",
        ROLE_PASSWORD_TEXT => "password_text",
        ROLE_POPUP_MENU => "popup_menu",
        ROLE_PROGRESS_BAR => "progress_bar",
        ROLE_BUTTON => "button",
        ROLE_RADIO_BUTTON => "radio",
        ROLE_RADIO_MENU_ITEM => "radio_menu_item",
        ROLE_SCROLL_BAR => "scroll_bar",
        ROLE_SCROLL_PANE => "scroll_pane",
        ROLE_SEPARATOR => "separator",
        ROLE_SLIDER => "slider",
        ROLE_SPIN_BUTTON => "spinbutton",
        ROLE_STATUS_BAR => "status_bar",
        ROLE_TABLE => "table",
        ROLE_TABLE_CELL => "table_cell",
        ROLE_TERMINAL => "terminal",
        ROLE_TEXT => "text",
        ROLE_TOGGLE_BUTTON => "toggle_button",
        ROLE_TOOL_BAR => "toolbar",
        ROLE_TOOL_TIP => "tooltip",
        ROLE_TREE => "tree",
        ROLE_WINDOW => "window",
        ROLE_PARAGRAPH => "paragraph",
        ROLE_APPLICATION => "application",
        ROLE_ENTRY => "entry",
        ROLE_DOCUMENT_FRAME => "document",
        ROLE_HEADING => "heading",
        ROLE_SECTION => "section",
        ROLE_FORM => "form",
        ROLE_LINK => "link",
        ROLE_TREE_ITEM => "tree_item",
        ROLE_DOCUMENT_WEB => "document_web",
        ROLE_GROUPING => "group",
        ROLE_NOTIFICATION => "notification",
        ROLE_ARTICLE => "article",
        ROLE_LANDMARK => "landmark",
        ROLE_STATIC => "static",
        other => return format!("role_{other}"),
    };
    s.to_string()
}

const fn is_interactive_role(role: u32) -> bool {
    matches!(
        role,
        ROLE_BUTTON
            | ROLE_CHECK_BOX
            | ROLE_CHECK_MENU_ITEM
            | ROLE_COMBO_BOX
            | ROLE_ENTRY
            | ROLE_FILE_CHOOSER
            | ROLE_LINK
            | ROLE_LIST_ITEM
            | ROLE_MENU
            | ROLE_MENU_ITEM
            | ROLE_PAGE_TAB
            | ROLE_PASSWORD_TEXT
            | ROLE_RADIO_BUTTON
            | ROLE_RADIO_MENU_ITEM
            | ROLE_SLIDER
            | ROLE_SPIN_BUTTON
            | ROLE_TERMINAL
            | ROLE_TEXT
            | ROLE_TOGGLE_BUTTON
            | ROLE_TREE_ITEM
    )
}

const fn is_landmark_role(role: u32) -> bool {
    matches!(
        role,
        ROLE_APPLICATION
            | ROLE_FRAME
            | ROLE_WINDOW
            | ROLE_DIALOG
            | ROLE_ALERT
            | ROLE_DOCUMENT_FRAME
            | ROLE_DOCUMENT_WEB
            | ROLE_FORM
            | ROLE_HEADING
            | ROLE_LANDMARK
            | ROLE_MENU_BAR
            | ROLE_TOOL_BAR
            | ROLE_STATUS_BAR
            | ROLE_TABLE
            | ROLE_TREE
            | ROLE_LIST
            | ROLE_ARTICLE
            | ROLE_NOTIFICATION
    )
}

/// Validates a D-Bus bus name before passing it to `busctl` argv.
pub fn validate_dbus_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 255 || name.starts_with('-') {
        return Err("invalid D-Bus destination name".into());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
    {
        return Err("invalid character in D-Bus destination name".into());
    }
    Ok(())
}

/// Validates a D-Bus object path before passing it to `busctl` argv.
pub fn validate_dbus_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.len() > 512 {
        return Err("invalid D-Bus object path".into());
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'/'))
    {
        return Err("invalid character in D-Bus object path".into());
    }
    Ok(())
}

/// Parses `busctl --json=short` output of `Accessible.GetChildren` (`a(so)`).
pub fn parse_children_json(raw: &str) -> Result<Vec<AtspiObjectRef>, String> {
    parse_children_json_bounded(raw, MAX_ATSPI_NODE_CHILDREN)
}

fn parse_children_json_bounded(raw: &str, max_items: usize) -> Result<Vec<AtspiObjectRef>, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse AT-SPI GetChildren JSON: {e}"))?;
    let list = val
        .get("data")
        .and_then(Value::as_array)
        .and_then(|d| d.first())
        .and_then(Value::as_array)
        .ok_or_else(|| "AT-SPI GetChildren response missing data[0] array".to_string())?;
    let mut out = Vec::new();
    for entry in list.iter().take(max_items) {
        if let Some(obj) = parse_obj_ref(entry) {
            if validate_dbus_name(&obj.bus_name).is_ok() && validate_dbus_path(&obj.path).is_ok() {
                out.push(obj);
            }
        }
    }
    Ok(out)
}

/// Parses `busctl --json=short` output of `Cache.GetItems`.
pub fn parse_cache_items_json(raw: &str) -> Result<Vec<AtspiCacheItem>, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse AT-SPI GetItems JSON: {e}"))?;
    let list = val
        .get("data")
        .and_then(Value::as_array)
        .and_then(|d| d.first())
        .and_then(Value::as_array)
        .ok_or_else(|| "AT-SPI GetItems response missing data[0] array".to_string())?;
    let mut out = Vec::new();
    for entry in list.iter().take(MAX_ATSPI_RAW_ITEMS) {
        let Some(arr) = entry.as_array() else {
            continue;
        };
        let (obj_v, parent_v, idx_in_parent, raw_child_count, children_v, tail_start) =
            match arr.len() {
                // Modern `((so)(so)(so)iiassusau)`
                10 => (
                    &arr[0],
                    &arr[2],
                    arr[3].as_i64().unwrap_or(0) as i32,
                    arr[4].as_i64().and_then(|n| usize::try_from(n).ok()),
                    None,
                    5usize,
                ),
                // Legacy `((so)(so)(so)a(so)assusau)`
                9 => (&arr[0], &arr[2], 0, None, arr[3].as_array(), 4usize),
                // Qt `((so)(so)a(so)assusau)`
                8 => (&arr[0], &arr[1], 0, None, arr[2].as_array(), 3usize),
                _ => continue,
            };
        let Some(obj) = parse_obj_ref(obj_v) else {
            continue;
        };
        if validate_dbus_name(&obj.bus_name).is_err() || validate_dbus_path(&obj.path).is_err() {
            continue;
        }
        let parent = parse_obj_ref(parent_v).filter(|p| !p.bus_name.is_empty());
        let children: Vec<AtspiObjectRef> = children_v
            .map(|cs| cs.iter().filter_map(parse_obj_ref).collect())
            .unwrap_or_default();
        let child_count = raw_child_count.or_else(|| children_v.map(|_| children.len()));
        let interfaces = arr[tail_start]
            .as_array()
            .map(|is| {
                is.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let name = arr[tail_start + 1]
            .as_str()
            .map(str::to_string)
            .unwrap_or_default();
        let Some(role) = arr[tail_start + 2]
            .as_u64()
            .and_then(|r| u32::try_from(r).ok())
        else {
            continue;
        };
        // `arr[tail_start + 3]` is `description` (intentionally omitted to keep
        // snapshots compact and avoid leaking credential hints).
        let states = arr[tail_start + 4]
            .as_array()
            .map(|ss| {
                ss.iter()
                    .take(4)
                    .filter_map(|v| v.as_u64().and_then(|w| u32::try_from(w).ok()))
                    .collect()
            })
            .unwrap_or_default();
        out.push(AtspiCacheItem {
            obj,
            parent,
            children,
            child_count,
            index_in_parent: idx_in_parent,
            interfaces,
            name,
            role,
            states,
        });
    }
    Ok(out)
}

/// Parses `busctl --json=short` output of `Component.GetExtents` (`(iiii)`).
pub fn parse_extents_json(raw: &str) -> Result<AtspiExtents, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse AT-SPI GetExtents JSON: {e}"))?;
    let data = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "AT-SPI GetExtents response missing data array".to_string())?;
    let tuple = if data.len() == 4 && data[0].is_number() {
        data
    } else {
        data.first()
            .and_then(Value::as_array)
            .ok_or_else(|| "AT-SPI GetExtents response missing (iiii) tuple".to_string())?
    };
    if tuple.len() != 4 {
        return Err("AT-SPI GetExtents tuple must have 4 integers".into());
    }
    let to_i32 = |v: &Value| {
        v.as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| "AT-SPI GetExtents coordinate out of i32 range".to_string())
    };
    Ok(AtspiExtents {
        x: to_i32(&tuple[0])?,
        y: to_i32(&tuple[1])?,
        width: to_i32(&tuple[2])?,
        height: to_i32(&tuple[3])?,
    })
}

/// Parses `busctl --json=short get-property` output for a string (`"s"`) value.
pub fn parse_string_property_json(raw: &str) -> Result<String, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse AT-SPI property JSON: {e}"))?;
    val.get("data")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "AT-SPI property response missing string data".to_string())
}

/// Parses `busctl --json=short call` output for a single `u32` (`"u"`) value
/// (e.g. `org.freedesktop.DBus.GetConnectionUnixProcessID`).
pub fn parse_u32_call_json(raw: &str) -> Result<u32, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("parse D-Bus u32 call JSON: {e}"))?;
    val.get("data")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| "D-Bus u32 call response missing u32 data[0]".to_string())
}

pub(super) const fn is_toplevel_window_role(role: u32) -> bool {
    matches!(role, ROLE_FRAME | ROLE_DIALOG | ROLE_WINDOW)
}

pub(super) const fn is_secondary_toplevel_role(role: u32) -> bool {
    matches!(role, ROLE_FILE_CHOOSER | ROLE_ALERT)
}

pub(super) fn find_enclosing_frame_item<'a>(
    obj: &'a AtspiObjectRef,
    by_ref: &BTreeMap<&'a AtspiObjectRef, &'a AtspiCacheItem>,
    parent_map: &BTreeMap<&'a AtspiObjectRef, &'a AtspiObjectRef>,
) -> Option<&'a AtspiCacheItem> {
    let mut cur = obj;
    let mut visited: BTreeSet<&AtspiObjectRef> = BTreeSet::new();
    let mut primary: Option<&AtspiCacheItem> = None;
    let mut secondary: Option<&AtspiCacheItem> = None;
    for _ in 0..64 {
        if !visited.insert(cur) {
            break;
        }
        let Some(&item) = by_ref.get(cur) else {
            break;
        };
        if item.role == ROLE_APPLICATION {
            break;
        }
        if is_toplevel_window_role(item.role) {
            primary = Some(item);
        } else if is_secondary_toplevel_role(item.role) {
            secondary = Some(item);
        }
        let Some(&next) = parent_map.get(cur) else {
            break;
        };
        cur = next;
    }
    primary.or(secondary)
}

fn find_enclosing_frame(
    obj: &AtspiObjectRef,
    by_ref: &BTreeMap<&AtspiObjectRef, &AtspiCacheItem>,
    parent_map: &BTreeMap<&AtspiObjectRef, &AtspiObjectRef>,
) -> Option<AtspiFrameRef> {
    find_enclosing_frame_item(obj, by_ref, parent_map).map(|item| AtspiFrameRef {
        obj: item.obj.clone(),
        title: collapse_inline(&item.name, MAX_LABEL_BYTES),
        active: item.has_state(STATE_ACTIVE),
    })
}

pub(super) fn build_parent_map<'a>(
    items: &'a [AtspiCacheItem],
    by_ref: &BTreeMap<&'a AtspiObjectRef, &'a AtspiCacheItem>,
) -> BTreeMap<&'a AtspiObjectRef, &'a AtspiObjectRef> {
    let mut parent_map: BTreeMap<&AtspiObjectRef, &AtspiObjectRef> = BTreeMap::new();
    for item in items {
        for ch in &item.children {
            if let Some((&k, _)) = by_ref.get_key_value(ch) {
                parent_map.entry(k).or_insert(&item.obj);
            }
        }
    }
    for item in items {
        if let Some(ref p) = item.parent {
            if let Some((&pk, _)) = by_ref.get_key_value(p) {
                if pk != &item.obj {
                    parent_map.insert(&item.obj, pk);
                }
            }
        }
    }
    parent_map
}

fn parse_obj_ref(val: &Value) -> Option<AtspiObjectRef> {
    let arr = val.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let bus_name = arr[0].as_str()?.to_string();
    let path = arr[1].as_str()?.to_string();
    if path.is_empty() || path.ends_with("/null") {
        return None;
    }
    Some(AtspiObjectRef { bus_name, path })
}

/// Formats parsed AT-SPI2 cache items into a bounded `@eN` accessibility tree.
/// Never echoes values of or descends into `ROLE_PASSWORD_TEXT` nodes.
pub fn build_atspi_snapshot(items: &[AtspiCacheItem], opts: SnapshotOptions) -> ParsedAtspiTree {
    let max_nodes = opts.max_nodes.max(1);
    let max_bytes = opts.max_bytes.max(128);
    const TRUNC_SUFFIX: &str = "\n[... snapshot truncated]";
    let content_budget = max_bytes.saturating_sub(TRUNC_SUFFIX.len());

    let mut by_ref: BTreeMap<&AtspiObjectRef, &AtspiCacheItem> = BTreeMap::new();
    let mut order: Vec<&AtspiObjectRef> = Vec::with_capacity(items.len());
    for item in items {
        if by_ref.insert(&item.obj, item).is_none() {
            order.push(&item.obj);
        }
    }

    let mut child_map: BTreeMap<&AtspiObjectRef, Vec<&AtspiObjectRef>> = BTreeMap::new();
    let mut has_parent: BTreeSet<&AtspiObjectRef> = BTreeSet::new();
    for item in items {
        if !item.children.is_empty() {
            let entry = child_map.entry(&item.obj).or_default();
            for ch in &item.children {
                if let Some((&k, _)) = by_ref.get_key_value(ch) {
                    if !entry.contains(&k) {
                        entry.push(k);
                        has_parent.insert(k);
                    }
                }
            }
        }
    }
    for item in items {
        if let Some(ref p) = item.parent {
            if let Some((&pk, _)) = by_ref.get_key_value(p) {
                let entry = child_map.entry(pk).or_default();
                if !entry.contains(&&item.obj) {
                    entry.push(&item.obj);
                    has_parent.insert(&item.obj);
                }
            }
        }
    }
    for (pk, kids) in &mut child_map {
        if by_ref.get(pk).is_some_and(|p| p.children.is_empty()) {
            kids.sort_by_key(|k| by_ref.get(k).map_or(0, |n| n.index_in_parent));
        }
    }

    let parent_map = build_parent_map(items, &by_ref);

    let mut roots: Vec<&AtspiObjectRef> = order
        .iter()
        .copied()
        .filter(|r| !has_parent.contains(r))
        .collect();
    if roots.is_empty() {
        if let Some(&first) = order.first() {
            roots.push(first);
        }
    }

    let mut visited: BTreeSet<&AtspiObjectRef> = BTreeSet::new();
    let mut stack: Vec<(&AtspiObjectRef, usize, TargetSensitivity)> = roots
        .into_iter()
        .rev()
        .map(|r| (r, 0, TargetSensitivity::Normal))
        .collect();
    let mut out = String::new();
    let mut refs = BTreeMap::new();
    let mut next_ref = 1usize;
    let mut node_count = 0usize;
    let mut truncated = false;

    while let Some((obj, depth, inherited_sens)) = stack.pop() {
        if !visited.insert(obj) {
            continue;
        }
        let Some(&item) = by_ref.get(obj) else {
            continue;
        };
        if item.has_state(STATE_DEFUNCT) {
            continue;
        }
        let own_sens = item.sensitivity();
        let sensitivity = higher_sensitivity(inherited_sens, own_sens);
        let interactive = is_interactive_role(item.role)
            || item.has_state(STATE_FOCUSABLE)
            || item.has_state(STATE_EDITABLE);
        let name = collapse_inline(&item.name, MAX_LABEL_BYTES);
        let is_filler = matches!(item.role, 0 | ROLE_FILLER | ROLE_PANEL | ROLE_SEPARATOR);
        let skip = is_filler && !interactive && name.is_empty() && own_sens == TargetSensitivity::Normal;

        let mut next_depth = depth;
        if !skip {
            let show = if opts.interactive_only {
                interactive || own_sens != TargetSensitivity::Normal
            } else {
                interactive
                    || own_sens != TargetSensitivity::Normal
                    || !name.is_empty()
                    || is_landmark_role(item.role)
            };
            if show {
                if node_count >= max_nodes {
                    truncated = true;
                    break;
                }
                let role_name = atspi_role_name(item.role);
                let assign_ref = item.has_component()
                    && (interactive || own_sens != TargetSensitivity::Normal);
                let ref_id = assign_ref.then(|| format!("@e{next_ref}"));
                let line = format_atspi_line(
                    depth.min(MAX_TREE_DEPTH),
                    ref_id.as_deref(),
                    &role_name,
                    &name,
                    item,
                    sensitivity,
                );
                let added = line.len() + usize::from(!out.is_empty());
                if out.len() + added > content_budget {
                    truncated = true;
                    break;
                }
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&line);
                node_count += 1;
                if let Some(rid) = ref_id {
                    let frame = find_enclosing_frame(&item.obj, &by_ref, &parent_map);
                    refs.insert(
                        rid.clone(),
                        AtspiRefEntry {
                            ref_id: rid,
                            obj: item.obj.clone(),
                            role: role_name,
                            sensitivity,
                            has_component: item.has_component(),
                            frame,
                        },
                    );
                    next_ref += 1;
                }
                next_depth = (depth + 1).min(MAX_TREE_DEPTH);
            }
        }

        // Never descend into credential controls so child text nodes cannot leak.
        if sensitivity == TargetSensitivity::Credential {
            continue;
        }
        if let Some(kids) = child_map.get(obj) {
            for &kid in kids.iter().rev() {
                stack.push((kid, next_depth, sensitivity));
            }
        }
    }

    if truncated {
        let suffix = if out.is_empty() {
            TRUNC_SUFFIX.trim_start_matches('\n')
        } else {
            TRUNC_SUFFIX
        };
        if out.len() + suffix.len() <= max_bytes {
            out.push_str(suffix);
        }
    }

    ParsedAtspiTree {
        tree_text: out,
        refs,
        node_count,
        truncated,
    }
}

fn format_atspi_line(
    depth: usize,
    ref_id: Option<&str>,
    role: &str,
    name: &str,
    item: &AtspiCacheItem,
    sensitivity: TargetSensitivity,
) -> String {
    let mut line = String::with_capacity(64);
    for _ in 0..depth {
        line.push_str("  ");
    }
    if let Some(r) = ref_id {
        line.push_str(r);
        line.push(' ');
    }
    line.push_str(role);
    if !name.is_empty() {
        line.push_str(" \"");
        line.push_str(&name.replace('"', "\\\""));
        line.push('"');
    }
    if sensitivity == TargetSensitivity::Credential {
        line.push_str(" value=[redacted]");
    }
    let mut flags = Vec::new();
    if item.has_state(STATE_FOCUSED) {
        flags.push("focused");
    }
    if item.has_state(STATE_CHECKED) {
        flags.push("checked");
    }
    if item.has_state(STATE_PRESSED) {
        flags.push("pressed");
    }
    if item.has_state(STATE_SELECTED) {
        flags.push("selected");
    }
    if item.has_state(STATE_EXPANDED) {
        flags.push("expanded");
    }
    if item.has_state(STATE_READ_ONLY) {
        flags.push("readonly");
    }
    if !item.states.is_empty()
        && !item.has_state(STATE_ENABLED)
        && !item.has_state(STATE_SENSITIVE)
        && is_interactive_role(item.role)
    {
        flags.push("disabled");
    }
    if !flags.is_empty() {
        line.push_str(" [");
        line.push_str(&flags.join(","));
        line.push(']');
    }
    if sensitivity != TargetSensitivity::Normal {
        line.push_str(&format!(" [sensitive:{}]", sensitivity.as_str()));
    }
    line
}

fn collapse_inline(raw: &str, max_bytes: usize) -> String {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_utf8(&joined, max_bytes)
}

/// Returns `true` strictly for D-Bus errors indicating the target app vanished
/// from the bus between `GetChildren` and a subsequent method call. Never
/// matches `UnknownMethod`, cancellation, timeouts, or parse failures.
pub fn is_dbus_peer_gone_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("was not provided by any .service files")
        || lower.contains("serviceunknown")
        || lower.contains("namehasnoowner")
        || lower.contains("could not get owner of name")
        || lower.contains("message recipient disconnected")
        || lower.contains("remote peer disconnected")
        || lower.contains("peer disconnected")
        || lower.contains("disconnected before the reply")
}

/// Returns `true` when `Cache.GetItems` failed because the toolkit (e.g.
/// GTK3/`libatk-bridge`) has not yet exported `/org/a11y/atspi/cache` until it
/// receives `Registry.RegisterEvent("object:")`.
pub fn is_cache_unactivated_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    if lower.contains("unknownmethod")
        || lower.contains("unknownobject")
        || lower.contains("unknowninterface")
        || lower.contains("does not understand message")
    {
        return true;
    }
    let missing = lower.contains("doesn't exist")
        || lower.contains("does not exist")
        || lower.contains("no such method")
        || lower.contains("no such interface")
        || lower.contains("no such object");
    missing && (lower.contains("getitems") || lower.contains("org.a11y.atspi.cache"))
}

/// Returns `true` when a `Component.GetExtents` call failed because the object
/// disappeared or ceased exporting `Component` between `GetItems` and
/// `GetExtents` (never matches timeouts, cancellation, or parse errors).
pub fn is_dbus_unknown_object_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("unknownobject")
        || lower.contains("unknowninterface")
        || lower.contains("unknownmethod")
        || lower.contains("no such object")
        || lower.contains("no such interface")
        || lower.contains("no such method")
        || lower.contains("doesn't exist")
        || lower.contains("does not exist")
}

/// Returns `true` when a D-Bus `get-property` call failed because the target
/// object, interface, or property does not exist (never matches timeouts,
/// cancellation, or malformed JSON).
pub fn is_dbus_unknown_property_error(err: &str) -> bool {
    if is_dbus_unknown_object_error(err) {
        return true;
    }
    let lower = err.to_ascii_lowercase();
    lower.contains("unknownproperty")
        || lower.contains("unknown property")
        || lower.contains("no such property")
        || lower.contains("does not understand message")
}

fn validate_event_name(event: &str) -> Result<(), String> {
    if event.is_empty() || event.len() > 128 || event.starts_with('-') {
        return Err("invalid AT-SPI event name".into());
    }
    if !event
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
    {
        return Err("invalid character in AT-SPI event name".into());
    }
    Ok(())
}

/// Pluggable D-Bus transport for AT-SPI2 queries (production uses
/// [`BusctlTransport`]; hermetic tests inject a deterministic fake).
#[async_trait]
pub trait AtspiTransport: Send + Sync {
    async fn list_apps(&self, cancel: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String>;
    async fn get_children(
        &self,
        obj: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<Vec<AtspiObjectRef>, String>;
    async fn get_cache_items(
        &self,
        bus_name: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<AtspiCacheItem>, String>;
    async fn register_event(&self, event: &str, cancel: &CancellationToken) -> Result<(), String>;
    async fn get_extents(
        &self,
        obj: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String>;

    /// Queries `Component.GetExtents(1)` (`ATSPI_COORD_TYPE_WINDOW`) for
    /// toolkits whose `GetExtents(0)` omits screen coordinates (e.g. GTK 4.x).
    async fn get_window_extents(
        &self,
        obj: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        let _ = (obj, cancel);
        Err("window-relative AT-SPI2 extents unavailable".into())
    }

    /// Reads `org.a11y.atspi.Application` `ToolkitName` and `Version` for `app`.
    async fn get_toolkit_info(
        &self,
        app: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<Option<AtspiToolkitInfo>, String> {
        let _ = (app, cancel);
        Ok(None)
    }

    /// Reads `org.a11y.atspi.Accessible.Name` for `app` so host-scoped callers
    /// can skip out-of-scope or denied apps before calling `Cache.GetItems`.
    async fn get_accessible_name(
        &self,
        app: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        let _ = (app, cancel);
        Ok(None)
    }

    /// Queries `org.freedesktop.DBus.GetConnectionUnixProcessID` for `bus_name`
    /// (answered directly by the bus daemon without blocking on peer apps).
    async fn get_connection_pid(
        &self,
        bus_name: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<u32>, String> {
        let _ = (bus_name, cancel);
        Ok(None)
    }
}

/// Bounded `busctl --json=short` transport pinned to one private AT-SPI2 bus
/// address (never touching ambient `DBUS_SESSION_BUS_ADDRESS`).
#[derive(Debug, Clone)]
pub struct BusctlTransport {
    busctl_bin: PathBuf,
    bus_address: String,
    env_spec: SessionEnvSpec,
}

impl BusctlTransport {
    pub fn new(busctl_bin: PathBuf, bus_address: String, env_spec: SessionEnvSpec) -> Self {
        Self {
            busctl_bin,
            bus_address,
            env_spec,
        }
    }

    async fn run_busctl_json(
        &self,
        verb: &str,
        args: &[&str],
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let mut cmd = Command::new(&self.busctl_bin);
        cmd.arg("--json=short");
        cmd.arg(format!("--address={}", self.bus_address));
        cmd.arg(verb);
        cmd.args(args);
        apply_isolated_env(&mut cmd, &self.env_spec);
        let out = run_bounded_command(
            cmd,
            None,
            MAX_BUSCTL_STDOUT,
            MAX_BUSCTL_STDERR,
            BUSCTL_TIMEOUT,
            cancel,
        )
        .await?;
        if out.code != 0 {
            return Err(format!(
                "busctl exited {}: {}",
                out.code,
                truncate_utf8(out.stderr.trim(), 200)
            ));
        }
        String::from_utf8(out.stdout).map_err(|e| format!("busctl output not UTF-8: {e}"))
    }

    async fn call_json(
        &self,
        args: &[&str],
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        self.run_busctl_json("call", args, cancel).await
    }

    async fn get_extents_with_coord_type(
        &self,
        obj: &AtspiObjectRef,
        coord_type: u32,
        cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        validate_dbus_name(&obj.bus_name)?;
        validate_dbus_path(&obj.path)?;
        let coord_str = coord_type.to_string();
        let raw = self
            .call_json(
                &[
                    &obj.bus_name,
                    &obj.path,
                    ATSPI_IFACE_COMPONENT,
                    "GetExtents",
                    "u",
                    &coord_str,
                ],
                cancel,
            )
            .await?;
        parse_extents_json(&raw)
    }
}

#[async_trait]
impl AtspiTransport for BusctlTransport {
    async fn list_apps(&self, cancel: &CancellationToken) -> Result<Vec<AtspiObjectRef>, String> {
        let raw = self
            .call_json(
                &[
                    ATSPI_REGISTRY_DEST,
                    ATSPI_ROOT_PATH,
                    ATSPI_IFACE_ACCESSIBLE,
                    "GetChildren",
                ],
                cancel,
            )
            .await?;
        parse_children_json_bounded(&raw, MAX_ATSPI_LIST_APPS)
    }

    async fn get_children(
        &self,
        obj: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<Vec<AtspiObjectRef>, String> {
        validate_dbus_name(&obj.bus_name)?;
        validate_dbus_path(&obj.path)?;
        let raw = self
            .call_json(
                &[&obj.bus_name, &obj.path, ATSPI_IFACE_ACCESSIBLE, "GetChildren"],
                cancel,
            )
            .await?;
        parse_children_json(&raw)
    }

    async fn get_cache_items(
        &self,
        bus_name: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<AtspiCacheItem>, String> {
        validate_dbus_name(bus_name)?;
        let raw = self
            .call_json(
                &[bus_name, ATSPI_CACHE_PATH, ATSPI_IFACE_CACHE, "GetItems"],
                cancel,
            )
            .await?;
        parse_cache_items_json(&raw)
    }

    async fn register_event(&self, event: &str, cancel: &CancellationToken) -> Result<(), String> {
        validate_event_name(event)?;
        let _ = self
            .call_json(
                &[
                    ATSPI_REGISTRY_DEST,
                    ATSPI_REGISTRY_PATH,
                    ATSPI_IFACE_REGISTRY,
                    "RegisterEvent",
                    "s",
                    event,
                ],
                cancel,
            )
            .await?;
        Ok(())
    }

    async fn get_extents(
        &self,
        obj: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        self.get_extents_with_coord_type(obj, ATSPI_COORD_TYPE_SCREEN, cancel)
            .await
    }

    async fn get_window_extents(
        &self,
        obj: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<AtspiExtents, String> {
        self.get_extents_with_coord_type(obj, ATSPI_COORD_TYPE_WINDOW, cancel)
            .await
    }

    async fn get_toolkit_info(
        &self,
        app: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<Option<AtspiToolkitInfo>, String> {
        validate_dbus_name(&app.bus_name)?;
        validate_dbus_path(&app.path)?;
        let name_raw = match self
            .run_busctl_json(
                "get-property",
                &[
                    &app.bus_name,
                    &app.path,
                    ATSPI_IFACE_APPLICATION,
                    "ToolkitName",
                ],
                cancel,
            )
            .await
        {
            Ok(raw) => raw,
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(e) if is_dbus_peer_gone_error(&e) || is_dbus_unknown_property_error(&e) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let name = parse_string_property_json(&name_raw)?;
        if name.is_empty() {
            return Ok(None);
        }
        let version = match self
            .run_busctl_json(
                "get-property",
                &[&app.bus_name, &app.path, ATSPI_IFACE_APPLICATION, "Version"],
                cancel,
            )
            .await
        {
            Ok(raw) => parse_string_property_json(&raw)?,
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(e) if is_dbus_peer_gone_error(&e) => return Ok(None),
            Err(e) if is_dbus_unknown_property_error(&e) => String::new(),
            Err(e) => return Err(e),
        };
        Ok(Some(AtspiToolkitInfo { name, version }))
    }

    async fn get_accessible_name(
        &self,
        app: &AtspiObjectRef,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        validate_dbus_name(&app.bus_name)?;
        validate_dbus_path(&app.path)?;
        let raw = match self
            .run_busctl_json(
                "get-property",
                &[&app.bus_name, &app.path, ATSPI_IFACE_ACCESSIBLE, "Name"],
                cancel,
            )
            .await
        {
            Ok(raw) => raw,
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(e) if is_dbus_peer_gone_error(&e) || is_dbus_unknown_property_error(&e) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let name = parse_string_property_json(&raw)?;
        Ok((!name.trim().is_empty()).then_some(name))
    }

    async fn get_connection_pid(
        &self,
        bus_name: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<u32>, String> {
        validate_dbus_name(bus_name)?;
        let raw = match self
            .call_json(
                &[
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "GetConnectionUnixProcessID",
                    "s",
                    bus_name,
                ],
                cancel,
            )
            .await
        {
            Ok(raw) => raw,
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(e) => {
                let lower = e.to_ascii_lowercase();
                if is_dbus_peer_gone_error(&e)
                    || is_dbus_unknown_object_error(&e)
                    || lower.contains("unixprocessidunknown")
                    || lower.contains("could not get pid of name")
                {
                    return Ok(None);
                }
                return Err(e);
            }
        };
        let pid = parse_u32_call_json(&raw)?;
        Ok((pid > 0).then_some(pid))
    }
}

/// Computes effective sensitivity per cached node, propagating ancestor
/// `ROLE_FILE_CHOOSER` (`FileUpload`) and `ROLE_PASSWORD_TEXT` (`Credential`)
/// sensitivities down to descendants across trees, DAGs, and disconnected
/// cycles so child controls inside a file chooser cannot bypass policy gates.
fn compute_effective_sensitivities(
    items: &[AtspiCacheItem],
) -> BTreeMap<&AtspiObjectRef, TargetSensitivity> {
    let mut by_ref: BTreeMap<&AtspiObjectRef, &AtspiCacheItem> = BTreeMap::new();
    let mut order: Vec<&AtspiObjectRef> = Vec::with_capacity(items.len());
    for item in items {
        if by_ref.insert(&item.obj, item).is_none() {
            order.push(&item.obj);
        }
    }
    let mut child_map: BTreeMap<&AtspiObjectRef, Vec<&AtspiObjectRef>> = BTreeMap::new();
    for item in items {
        for ch in &item.children {
            if let Some((&k, _)) = by_ref.get_key_value(ch) {
                let entry = child_map.entry(&item.obj).or_default();
                if !entry.contains(&k) {
                    entry.push(k);
                }
            }
        }
    }
    for item in items {
        if let Some(ref p) = item.parent {
            if let Some((&pk, _)) = by_ref.get_key_value(p) {
                let entry = child_map.entry(pk).or_default();
                if !entry.contains(&&item.obj) {
                    entry.push(&item.obj);
                }
            }
        }
    }

    let mut eff: BTreeMap<&AtspiObjectRef, TargetSensitivity> = BTreeMap::new();
    let mut stack: Vec<&AtspiObjectRef> = Vec::new();
    for &obj in &order {
        let sens = by_ref[obj].sensitivity();
        eff.insert(obj, sens);
        if sens != TargetSensitivity::Normal {
            stack.push(obj);
        }
    }
    while let Some(obj) = stack.pop() {
        let parent_sens = eff.get(obj).copied().unwrap_or(TargetSensitivity::Normal);
        if let Some(kids) = child_map.get(obj) {
            for &kid in kids {
                let cur = eff.get(kid).copied().unwrap_or(TargetSensitivity::Normal);
                let next = higher_sensitivity(cur, parent_sens);
                if sensitivity_rank(next) > sensitivity_rank(cur) {
                    eff.insert(kid, next);
                    stack.push(kid);
                }
            }
        }
    }
    eff
}

const fn sensitivity_rank(s: TargetSensitivity) -> u8 {
    match s {
        TargetSensitivity::Normal => 0,
        TargetSensitivity::Download => 1,
        TargetSensitivity::FileUpload => 2,
        TargetSensitivity::Credential => 3,
    }
}

#[derive(Debug, Clone, Copy)]
struct MatchedWindowOrigin {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

fn match_window_scale(
    win_w: u32,
    win_h: u32,
    frame_e1: AtspiExtents,
    geom: DisplayGeometry,
    allow_arbitrary_integer_scale: bool,
) -> Option<f64> {
    if frame_e1.width <= 0 || frame_e1.height <= 0 || win_w == 0 || win_h == 0 {
        return None;
    }
    let fw = f64::from(frame_e1.width);
    let fh = f64::from(frame_e1.height);
    let ww = f64::from(win_w);
    let wh = f64::from(win_h);
    let close = |s: f64| (ww - fw * s).abs() <= 2.0 && (wh - fh * s).abs() <= 2.0;
    if close(1.0) {
        return Some(1.0);
    }
    if geom.scale_factor > 1.01 && close(geom.scale_factor) {
        return Some(geom.scale_factor);
    }
    if allow_arbitrary_integer_scale {
        for s in [2.0, 3.0, 4.0] {
            if close(s) {
                return Some(s);
            }
        }
    }
    None
}

/// Matches an AT-SPI2 top-level frame against live X11 [`WindowInfo`] entries
/// by title, physical size (allowing HiDPI integer/display scaling), and active
/// focus state. Returns `None` when no window matches or multiple windows tie
/// ambiguously so callers fail closed rather than clicking the wrong window.
fn match_frame_to_window(
    frame: &AtspiFrameRef,
    frame_e1: AtspiExtents,
    windows: Option<&[WindowInfo]>,
    geom: DisplayGeometry,
) -> Option<MatchedWindowOrigin> {
    let Some(wins) = windows else {
        // Without a window list (e.g. Wayland single-window fullscreen
        // compositors such as `cage`), origin `(0, 0)` is provable only when
        // the frame fills the entire display at `1.0` or the display's own
        // `scale_factor` (never guessing arbitrary integer scales that could
        // mistake a half-size window for fullscreen).
        if let Some(scale) =
            match_window_scale(geom.physical_width, geom.physical_height, frame_e1, geom, false)
        {
            return Some(MatchedWindowOrigin {
                x: 0,
                y: 0,
                width: geom.physical_width,
                height: geom.physical_height,
                scale,
            });
        }
        return None;
    };

    let viewable: Vec<&WindowInfo> = wins
        .iter()
        .filter(|w| w.width > 0 && w.height > 0)
        .collect();
    if viewable.is_empty() {
        return None;
    }

    let frame_title = frame.title.trim();
    // Score tiers (lower is stronger); require a unique winner in the strongest
    // matching tier.
    let mut best_tier: Option<u8> = None;
    let mut best_matches: Vec<MatchedWindowOrigin> = Vec::new();
    for win in &viewable {
        let title_match = !frame_title.is_empty()
            && !win.title.trim().is_empty()
            && win.title.trim() == frame_title;
        let size_scale = match_window_scale(win.width, win.height, frame_e1, geom, true);
        let active_match = frame.active && win.focused;
        let (tier, scale) = match (title_match, size_scale, active_match) {
            (true, Some(s), true) => (0u8, s),
            (true, Some(s), false) => (1u8, s),
            (true, None, true) => (2u8, 1.0),
            (true, None, false) => (3u8, 1.0),
            (false, Some(s), true) => (4u8, s),
            (false, Some(s), false) => (5u8, s),
            (false, None, _)
                if viewable.len() == 1
                    && frame_e1.width > 0
                    && frame_e1.height > 0
                    && !is_offscreen_sentinel(frame_e1) =>
            {
                (6u8, 1.0)
            }
            _ => continue,
        };
        let origin = MatchedWindowOrigin {
            x: win.x,
            y: win.y,
            width: win.width,
            height: win.height,
            scale,
        };
        match best_tier {
            None => {
                best_tier = Some(tier);
                best_matches.push(origin);
            }
            Some(bt) if tier < bt => {
                best_tier = Some(tier);
                best_matches.clear();
                best_matches.push(origin);
            }
            Some(bt) if tier == bt => best_matches.push(origin),
            _ => {}
        }
    }
    if best_matches.len() == 1 {
        best_matches.into_iter().next()
    } else {
        None
    }
}

const fn is_offscreen_sentinel(ext: AtspiExtents) -> bool {
    ext.x == i32::MIN || ext.y == i32::MIN
}

/// Converts window-relative `Component.GetExtents(1)` bounds to physical
/// screen-space pixels using the matched top-level window origin and frame
/// `GetExtents(1)` offset.
///
/// On GTK 4.x with client-side decorations (e.g. `HeaderBar`), GTK subtracts
/// `surface_transform` `(tx, ty)` from window coordinates inside
/// `gtk_at_context_get_bounds`, yielding `frame_e1 = (-tx, -ty, surf_w, surf_h)`
/// and descendant `e1 = (win_x - tx, win_y - ty, w, h)` while actual surface
/// coordinates are `(win_x + tx, win_y + ty) = (e1.x + 2*tx, e1.y + 2*ty)`.
fn reconstruct_screen_extents(
    obj: &AtspiObjectRef,
    e1: AtspiExtents,
    frame: &AtspiFrameRef,
    frame_e1: AtspiExtents,
    origin: MatchedWindowOrigin,
    is_gtk4: bool,
) -> AtspiExtents {
    if is_offscreen_sentinel(frame_e1) {
        return frame_e1;
    }
    if *obj == frame.obj {
        return AtspiExtents {
            x: origin.x,
            y: origin.y,
            width: i32::try_from(origin.width).unwrap_or(i32::MAX),
            height: i32::try_from(origin.height).unwrap_or(i32::MAX),
        };
    }
    let tx = (-i64::from(frame_e1.x)).max(0);
    let ty = (-i64::from(frame_e1.y)).max(0);
    let factor: i64 = if is_gtk4 { 2 } else { 1 };
    let surf_x = i64::from(e1.x).saturating_add(factor.saturating_mul(tx));
    let surf_y = i64::from(e1.y).saturating_add(factor.saturating_mul(ty));
    let px_x = i64::from(origin.x).saturating_add((surf_x as f64 * origin.scale).round() as i64);
    let px_y = i64::from(origin.y).saturating_add((surf_y as f64 * origin.scale).round() as i64);
    let px_w = (f64::from(e1.width) * origin.scale).round() as i64;
    let px_h = (f64::from(e1.height) * origin.scale).round() as i64;
    AtspiExtents {
        x: px_x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y: px_y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        width: px_w.clamp(0, i64::from(i32::MAX)) as i32,
        height: px_h.clamp(0, i64::from(i32::MAX)) as i32,
    }
}

/// Stateful AT-SPI2 client backing `DesktopBackend`'s optional
/// `AccessibilityBackend` implementation.
pub struct AtspiClient {
    transport: Arc<dyn AtspiTransport>,
    refs: Mutex<BTreeMap<String, AtspiRefEntry>>,
    toolkits: Mutex<BTreeMap<String, Option<AtspiToolkitInfo>>>,
    app_paths: Mutex<BTreeMap<String, String>>,
}

impl AtspiClient {
    pub fn new(transport: Arc<dyn AtspiTransport>) -> Self {
        Self {
            transport,
            refs: Mutex::new(BTreeMap::new()),
            toolkits: Mutex::new(BTreeMap::new()),
            app_paths: Mutex::new(BTreeMap::new()),
        }
    }

    async fn toolkit_info_for_bus(
        &self,
        bus_name: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<AtspiToolkitInfo>, String> {
        if let Some(cached) = lock_or_recover(&self.toolkits).get(bus_name).cloned() {
            return Ok(cached);
        }
        let app_path = lock_or_recover(&self.app_paths)
            .get(bus_name)
            .cloned()
            .unwrap_or_else(|| ATSPI_ROOT_PATH.to_string());
        let app = AtspiObjectRef {
            bus_name: bus_name.to_string(),
            path: app_path,
        };
        let info = match self.transport.get_toolkit_info(&app, cancel).await {
            Ok(info) => info,
            Err(e) if cancel.is_cancelled() => return Err(e),
            Err(e) if is_dbus_peer_gone_error(&e) || is_dbus_unknown_property_error(&e) => None,
            Err(e) => return Err(e),
        };
        let mut cache = lock_or_recover(&self.toolkits);
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(bus_name.to_string(), info.clone());
        Ok(info)
    }

    async fn resolve_screen_extents(
        &self,
        obj: &AtspiObjectRef,
        frame: Option<&AtspiFrameRef>,
        windows: Option<&[WindowInfo]>,
        geometry: DisplayGeometry,
        cancel: &CancellationToken,
    ) -> Result<Option<AtspiExtents>, String> {
        let e0 = self.transport.get_extents(obj, cancel).await?;
        if e0.width <= 0 || e0.height <= 0 {
            return Ok(Some(e0));
        }
        let toolkit = self.toolkit_info_for_bus(&obj.bus_name, cancel).await?;
        let is_gtk4 = toolkit
            .as_ref()
            .is_some_and(AtspiToolkitInfo::is_gtk4_or_newer);

        let cached_e1 = if is_gtk4 && e0.x == 0 && e0.y == 0 {
            None
        } else if e0.x == 0 && e0.y == 0 {
            // Generic fallback for non-GTK4 toolkits that omit screen origins.
            if let Some(fr) = frame {
                match self.transport.get_window_extents(obj, cancel).await {
                    Ok(e1) if e1.x != 0 || e1.y != 0 => {
                        let frame_e0_zero = match self
                            .transport
                            .get_extents(&fr.obj, cancel)
                            .await
                        {
                            Ok(fe0) => fe0.x == 0 && fe0.y == 0,
                            Err(e) if cancel.is_cancelled() => return Err(e),
                            Err(_) => false,
                        };
                        if frame_e0_zero {
                            Some(e1)
                        } else {
                            return Ok(Some(e0));
                        }
                    }
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    _ => return Ok(Some(e0)),
                }
            } else {
                return Ok(Some(e0));
            }
        } else {
            return Ok(Some(e0));
        };

        let Some(fr) = frame else {
            return Ok(None);
        };
        let e1 = match cached_e1 {
            Some(v) => v,
            None => self.transport.get_window_extents(obj, cancel).await?,
        };
        let frame_e1 = if *obj == fr.obj {
            e1
        } else {
            self.transport.get_window_extents(&fr.obj, cancel).await?
        };
        if frame_e1.width <= 0 || frame_e1.height <= 0 || is_offscreen_sentinel(frame_e1) {
            return Ok(Some(frame_e1));
        }
        let Some(origin) = match_frame_to_window(fr, frame_e1, windows, geometry) else {
            return Ok(None);
        };
        Ok(Some(reconstruct_screen_extents(
            obj, e1, fr, frame_e1, origin, is_gtk4,
        )))
    }

    async fn fetch_app_cache_with_wakeup(
        &self,
        bus_name: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<Vec<AtspiCacheItem>>, String> {
        match self.transport.get_cache_items(bus_name, cancel).await {
            Ok(items) => Ok(Some(items)),
            Err(err) if cancel.is_cancelled() => Err(err),
            Err(err) if is_dbus_peer_gone_error(&err) => Ok(None),
            Err(err) if is_cache_unactivated_error(&err) => {
                // GTK3/libatk-bridge only exports `/org/a11y/atspi/cache` after
                // receiving `EventListenerRegistered` on the registry bus.
                self.transport.register_event("object:", cancel).await?;
                let mut last_err = err;
                for &delay_ms in ATSPI_WAKEUP_DELAYS_MS {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err("AT-SPI2 cache wake-up cancelled".into());
                        }
                        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                    }
                    match self.transport.get_cache_items(bus_name, cancel).await {
                        Ok(items) => return Ok(Some(items)),
                        Err(e) if cancel.is_cancelled() => return Err(e),
                        Err(e) if is_dbus_peer_gone_error(&e) => return Ok(None),
                        Err(e) if is_cache_unactivated_error(&e) => last_err = e,
                        Err(e) => return Err(e),
                    }
                }
                Err(last_err)
            }
            Err(err) => Err(err),
        }
    }

    async fn expand_lazy_app_cache(
        &self,
        app: &AtspiObjectRef,
        mut items: Vec<AtspiCacheItem>,
        cancel: &CancellationToken,
    ) -> Result<Option<(Vec<AtspiCacheItem>, bool)>, String> {
        let mut expanded: BTreeSet<AtspiObjectRef> = BTreeSet::new();
        let mut calls = 0usize;
        let mut truncated = false;

        loop {
            let by_ref: BTreeMap<&AtspiObjectRef, &AtspiCacheItem> =
                items.iter().map(|i| (&i.obj, i)).collect();
            // For modern 10-tuple parents (`children.is_empty()`), count only
            // distinct valid `index_in_parent` values in `0..exp` among
            // non-defunct children. GTK4 routinely caches an extra phantom
            // `role=39` panel at `index_in_parent == child_count` (and GTK3
            // dialogs include `index_in_parent == -1` items) that would
            // otherwise mask unexpanded subtrees.
            let mut observed_indices: BTreeMap<&AtspiObjectRef, BTreeSet<usize>> = BTreeMap::new();
            let mut observed_legacy: BTreeMap<&AtspiObjectRef, BTreeSet<&AtspiObjectRef>> =
                BTreeMap::new();
            for item in &items {
                if !item.has_state(STATE_DEFUNCT) {
                    if let Some(p) = item.parent.as_ref().filter(|p| **p != item.obj) {
                        if let Some(parent_item) = by_ref.get(p) {
                            if parent_item.children.is_empty() {
                                if let (Some(exp), Ok(idx)) =
                                    (parent_item.child_count, usize::try_from(item.index_in_parent))
                                {
                                    if idx < exp {
                                        observed_indices.entry(p).or_default().insert(idx);
                                    }
                                }
                            }
                        }
                    }
                }
                if !item.children.is_empty() {
                    for ch in &item.children {
                        if by_ref.get(ch).is_some_and(|c| !c.has_state(STATE_DEFUNCT)) {
                            observed_legacy.entry(&item.obj).or_default().insert(ch);
                        }
                    }
                }
            }

            let mut to_expand = Vec::new();
            for item in &items {
                if expanded.contains(&item.obj)
                    || item.has_state(STATE_DEFUNCT)
                    || item.sensitivity() == TargetSensitivity::Credential
                {
                    continue;
                }
                let missing_children = if !item.children.is_empty() {
                    let obs = observed_legacy.get(&item.obj).map_or(0, BTreeSet::len);
                    let exp = item.child_count.unwrap_or(item.children.len());
                    exp > obs
                } else {
                    let obs = observed_indices.get(&item.obj).map_or(0, BTreeSet::len);
                    item.child_count.is_some_and(|exp| exp > obs)
                };
                // GTK4's `ROLE_APPLICATION` root always reports `child_count == 0`
                // in `Cache.GetItems` even when one or more windows exist; probe
                // the app root once via `GetChildren` when it has no legacy list.
                let root_probe = item.children.is_empty()
                    && (item.obj == *app || item.role == ROLE_APPLICATION)
                    && (items.len() == 1 || item.child_count == Some(0));
                if missing_children || root_probe {
                    to_expand.push(item.obj.clone());
                }
            }
            if to_expand.is_empty() {
                break;
            }

            let mut called_any = false;
            for target in to_expand {
                if cancel.is_cancelled() {
                    return Err("AT-SPI2 lazy cache expansion cancelled".into());
                }
                if calls >= MAX_ATSPI_EXPANSION_CALLS {
                    truncated = true;
                    break;
                }
                expanded.insert(target.clone());
                calls += 1;
                called_any = true;
                match self.transport.get_children(&target, cancel).await {
                    Ok(kids) => {
                        if kids.len() >= MAX_ATSPI_NODE_CHILDREN {
                            truncated = true;
                        }
                    }
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    Err(e) if is_dbus_peer_gone_error(&e) => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            if !called_any {
                break;
            }
            match self.transport.get_cache_items(&app.bus_name, cancel).await {
                Ok(refreshed) => items = refreshed,
                Err(e) if cancel.is_cancelled() => return Err(e),
                Err(e) if is_dbus_peer_gone_error(&e) => return Ok(None),
                Err(e) => return Err(e),
            }
            if truncated {
                break;
            }
        }

        Ok(Some((items, truncated)))
    }

    async fn collect_items(
        &self,
        filter: Option<&dyn AtspiFilter>,
        fail_on_denied_pid_peer: bool,
        cancel: &CancellationToken,
    ) -> Result<(Vec<AtspiCacheItem>, bool), String> {
        let apps: Vec<AtspiObjectRef> = self
            .transport
            .list_apps(cancel)
            .await?
            .into_iter()
            .take(MAX_ATSPI_LIST_APPS)
            .collect();
        let (candidates, matched_by_pid) = match filter.and_then(AtspiFilter::target_pid) {
            Some(want_pid) => {
                let (mut hits, mut rest) = (Vec::new(), Vec::new());
                for app in apps {
                    if cancel.is_cancelled() {
                        return Err("AT-SPI2 collection cancelled".into());
                    }
                    match self.transport.get_connection_pid(&app.bus_name, cancel).await {
                        Ok(Some(pid)) if pid == want_pid => hits.push(app),
                        Ok(_) => rest.push(app),
                        Err(e) if cancel.is_cancelled() => return Err(e),
                        Err(e) if is_dbus_peer_gone_error(&e) => continue,
                        Err(e) => return Err(e),
                    }
                }
                if !hits.is_empty() {
                    (hits, true)
                } else {
                    (rest, false)
                }
            }
            None => (apps, false),
        };
        let mut all = Vec::new();
        let mut cache_truncated = false;
        let mut matched_any = false;
        let mut fetched_apps = 0usize;
        let mut first_name_err: Option<String> = None;
        for app in candidates {
            if cancel.is_cancelled() {
                return Err("AT-SPI2 collection cancelled".into());
            }
            if fetched_apps >= MAX_ATSPI_APPS {
                cache_truncated = true;
                break;
            }
            if let Some(f) = filter {
                let app_name = match self.transport.get_accessible_name(&app, cancel).await {
                    Ok(n) => n,
                    Err(e) if cancel.is_cancelled() || matched_by_pid => return Err(e),
                    Err(e) if is_dbus_peer_gone_error(&e) => continue,
                    Err(e) => {
                        first_name_err.get_or_insert(e);
                        continue;
                    }
                };
                if matched_by_pid {
                    if app_name.as_deref().is_some_and(|n| f.is_denied_app(n)) {
                        if fail_on_denied_pid_peer {
                            return Err(
                                "focused PID matches a denied AT-SPI2 application name".into(),
                            );
                        }
                        continue;
                    }
                } else {
                    let Some(ref name) = app_name else { continue };
                    if f.is_denied_app(name) || !f.allow_app_name(name) {
                        continue;
                    }
                }
            }
            {
                let mut paths = lock_or_recover(&self.app_paths);
                if paths.len() >= 64 {
                    paths.clear();
                }
                paths.insert(app.bus_name.clone(), app.path.clone());
            }
            if all.len() >= MAX_ATSPI_RAW_ITEMS {
                cache_truncated = true;
                break;
            }
            fetched_apps += 1;
            let Some(initial) = self
                .fetch_app_cache_with_wakeup(&app.bus_name, cancel)
                .await?
            else {
                continue;
            };
            if let Some(f) = filter {
                if let Some(root_item) = initial.iter().find(|i| i.role == ROLE_APPLICATION) {
                    let rn = root_item.name.trim();
                    let ok = if matched_by_pid {
                        rn.is_empty() || !f.is_denied_app(rn)
                    } else {
                        !rn.is_empty() && !f.is_denied_app(rn) && f.allow_app_name(rn)
                    };
                    if !ok {
                        if matched_by_pid && fail_on_denied_pid_peer {
                            return Err(
                                "focused PID root AT-SPI2 application name is denied".into(),
                            );
                        }
                        continue;
                    }
                }
            }
            matched_any = true;
            let Some((items, app_trunc)) = self
                .expand_lazy_app_cache(&app, initial, cancel)
                .await?
            else {
                continue;
            };
            cache_truncated |= app_trunc;
            let rem = MAX_ATSPI_RAW_ITEMS - all.len();
            if items.len() > rem {
                cache_truncated = true;
            }
            all.extend(items.into_iter().take(rem));
        }
        if !matched_any {
            if let Some(err) = first_name_err {
                return Err(err);
            }
        }
        Ok((all, cache_truncated))
    }

    pub async fn snapshot(
        &self,
        geometry: DisplayGeometry,
        target: TargetInfo,
        opts: SnapshotOptions,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        self.snapshot_filtered(geometry, target, opts, None, cancel)
            .await
    }

    /// Captures a bounded AT-SPI2 snapshot, optionally scoping peer selection
    /// (PID-first via `GetConnectionUnixProcessID`, skipping `Cache.GetItems`
    /// on rejected peers) and top-level window subtrees through `filter`.
    pub async fn snapshot_filtered(
        &self,
        geometry: DisplayGeometry,
        target: TargetInfo,
        opts: SnapshotOptions,
        filter: Option<&dyn AtspiFilter>,
        cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let (mut items, cache_truncated) = self.collect_items(filter, false, cancel).await?;
        if let Some(f) = filter.filter(|f| f.filter_windows()) {
            items = filter_snapshot_windows(&items, f);
        }
        let parsed = build_atspi_snapshot(&items, opts);
        let ref_count = parsed.refs.len();
        *lock_or_recover(&self.refs) = parsed.refs;
        Ok(A11ySnapshot {
            target,
            geometry,
            tree_text: parsed.tree_text,
            node_count: parsed.node_count,
            ref_count,
            truncated: parsed.truncated || cache_truncated,
        })
    }

    pub async fn resolve_ref(
        &self,
        ref_id: &str,
        geometry: DisplayGeometry,
        windows: Option<&[WindowInfo]>,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        self.resolve_ref_filtered(ref_id, geometry, windows, None, cancel)
            .await
    }

    /// Resolves an `@eN` reference with an optional [`AtspiFilter`] for window
    /// scope validation and the point-sensitivity cross-check.
    pub async fn resolve_ref_filtered(
        &self,
        ref_id: &str,
        geometry: DisplayGeometry,
        windows: Option<&[WindowInfo]>,
        filter: Option<&dyn AtspiFilter>,
        cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        let key = ref_id.trim();
        let entry = lock_or_recover(&self.refs)
            .get(key)
            .cloned()
            .ok_or_else(|| {
                format!("E_STALE_REF: unknown accessibility ref '{key}'; call computer_snapshot")
            })?;
        if let (Some(f), Some(ref frame)) = (filter.filter(|f| f.filter_windows()), &entry.frame) {
            let t = (!frame.title.trim().is_empty()).then_some(frame.title.as_str());
            if !f.allow_window(t) {
                return Err(format!(
                    "E_STALE_REF: accessibility ref '{key}' window is out of scope; call computer_snapshot"
                ));
            }
        }
        if !entry.has_component {
            return Err(format!(
                "accessibility ref '{key}' does not expose screen coordinates"
            ));
        }
        let Some(ext) = self
            .resolve_screen_extents(&entry.obj, entry.frame.as_ref(), windows, geometry, cancel)
            .await?
        else {
            return Err(format!(
                "accessibility ref '{key}' reports window-relative coordinates without a unique \
                 top-level window origin; pass (x, y) coordinates instead"
            ));
        };
        if ext.width <= 0 || ext.height <= 0 {
            return Err(format!(
                "accessibility ref '{key}' has empty bounds ({}x{})",
                ext.width, ext.height
            ));
        }
        let disp_w = i64::from(geometry.physical_width);
        let disp_h = i64::from(geometry.physical_height);
        let x_start = i64::from(ext.x);
        let y_start = i64::from(ext.y);
        let x_end = x_start.saturating_add(i64::from(ext.width));
        let y_end = y_start.saturating_add(i64::from(ext.height));
        if x_end <= 0 || y_end <= 0 || x_start >= disp_w || y_start >= disp_h {
            return Err(format!(
                "accessibility ref '{key}' is offscreen ({},{} {}x{})",
                ext.x, ext.y, ext.width, ext.height
            ));
        }
        let max_x = disp_w.saturating_sub(1);
        let max_y = disp_h.saturating_sub(1);
        let vis_x1 = x_start.clamp(0, disp_w);
        let vis_y1 = y_start.clamp(0, disp_h);
        let vis_x2 = x_end.clamp(0, disp_w);
        let vis_y2 = y_end.clamp(0, disp_h);
        let cx = ((vis_x1 + vis_x2) / 2).clamp(0, max_x) as u32;
        let cy = ((vis_y1 + vis_y2) / 2).clamp(0, max_y) as u32;
        let x1 = vis_x1.clamp(0, max_x) as u32;
        let y1 = vis_y1.clamp(0, max_y) as u32;
        let x2 = (vis_x2 - 1).clamp(0, max_x) as u32;
        let y2 = (vis_y2 - 1).clamp(0, max_y) as u32;
        let center = geometry.physical_to_logical(PixelPoint { x: cx, y: cy })?;
        let bounds_norm = match (
            geometry.physical_to_norm(PixelPoint { x: x1, y: y1 }),
            geometry.physical_to_norm(PixelPoint { x: x2, y: y2 }),
        ) {
            (Ok(p1), Ok(p2)) => NormRect::new(p1.x, p1.y, p2.x, p2.y).ok(),
            _ => None,
        };
        let mut sensitivity = entry.sensitivity;
        if sensitivity != TargetSensitivity::Credential {
            let pt_sens = self
                .inspect_sensitivity_filtered(Some(center), geometry, windows, filter, cancel)
                .await?;
            sensitivity = higher_sensitivity(sensitivity, pt_sens);
        }
        Ok(ResolvedRef {
            ref_id: entry.ref_id,
            role: entry.role,
            center,
            bounds_norm,
            sensitivity,
        })
    }

    pub async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        geometry: DisplayGeometry,
        windows: Option<&[WindowInfo]>,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        self.inspect_sensitivity_filtered(point, geometry, windows, None, cancel)
            .await
    }

    /// Inspects target sensitivity, optionally scoping peer collection via
    /// `filter` (window-title pruning is intentionally skipped so sensitive
    /// controls inside popups or dialogs are never masked).
    pub async fn inspect_sensitivity_filtered(
        &self,
        point: Option<LogicalPoint>,
        geometry: DisplayGeometry,
        windows: Option<&[WindowInfo]>,
        filter: Option<&dyn AtspiFilter>,
        cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let (items, _) = self.collect_items(filter, true, cancel).await?;
        let eff_sens = compute_effective_sensitivities(&items);
        let Some(pt) = point else {
            let mut best = TargetSensitivity::Normal;
            for item in &items {
                if item.has_state(STATE_DEFUNCT) {
                    continue;
                }
                let sens = eff_sens
                    .get(&item.obj)
                    .copied()
                    .unwrap_or_else(|| item.sensitivity());
                if sens == TargetSensitivity::Normal {
                    continue;
                }
                let active_chooser =
                    item.role == ROLE_FILE_CHOOSER && item.has_state(STATE_ACTIVE);
                if item.has_state(STATE_FOCUSED) || active_chooser {
                    best = higher_sensitivity(best, sens);
                }
            }
            return Ok(best);
        };

        let px = geometry.logical_to_physical(pt)?;
        let by_ref: BTreeMap<&AtspiObjectRef, &AtspiCacheItem> =
            items.iter().map(|i| (&i.obj, i)).collect();
        let parent_map = build_parent_map(&items, &by_ref);
        let mut best = TargetSensitivity::Normal;
        // Prioritize credential fields ahead of file-chooser descendants so a
        // large file-chooser subtree cannot exhaust the hit-check cap first.
        let mut candidates: Vec<(&AtspiCacheItem, TargetSensitivity)> = items
            .iter()
            .filter_map(|item| {
                if item.has_state(STATE_DEFUNCT) || !item.has_component() {
                    return None;
                }
                let sens = eff_sens
                    .get(&item.obj)
                    .copied()
                    .unwrap_or_else(|| item.sensitivity());
                if sens == TargetSensitivity::Normal {
                    return None;
                }
                if !item.states.is_empty()
                    && !item.has_state(STATE_SHOWING)
                    && !item.has_state(STATE_VISIBLE)
                {
                    return None;
                }
                Some((item, sens))
            })
            .collect();
        candidates.sort_by_key(|(item, sens)| match sens {
            TargetSensitivity::Credential => 0u8,
            TargetSensitivity::FileUpload => {
                if item.role == ROLE_FILE_CHOOSER {
                    1
                } else {
                    2
                }
            }
            _ => 3,
        });

        for (item, sens) in candidates.into_iter().take(MAX_SENSITIVE_HIT_CHECKS) {
            if cancel.is_cancelled() {
                return Err("AT-SPI2 sensitivity check cancelled".into());
            }
            let frame = find_enclosing_frame(&item.obj, &by_ref, &parent_map);
            match self
                .resolve_screen_extents(&item.obj, frame.as_ref(), windows, geometry, cancel)
                .await
            {
                Ok(Some(ext)) => {
                    if ext.contains_pixel(px) {
                        best = higher_sensitivity(best, sens);
                        if best == TargetSensitivity::Credential {
                            break;
                        }
                    }
                }
                Ok(None) => {
                    // Fail closed when a visible sensitive control reports only
                    // window-relative bounds and its window origin is unknown.
                    best = higher_sensitivity(best, sens);
                    if best == TargetSensitivity::Credential {
                        break;
                    }
                }
                Err(e) if cancel.is_cancelled() => return Err(e),
                Err(e) if is_dbus_peer_gone_error(&e) || is_dbus_unknown_object_error(&e) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(best)
    }
}

const fn higher_sensitivity(a: TargetSensitivity, b: TargetSensitivity) -> TargetSensitivity {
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

/// Discovers the three binaries required for a private managed AT-SPI2 bus
/// (`dbus-daemon`, `at-spi2-registryd`, `busctl`).
pub fn find_atspi_bins(busctl_override: Option<&str>) -> Option<(PathBuf, PathBuf, PathBuf)> {
    use crate::desktop::isolation::find_executable;
    let dbus = find_executable(None, &["dbus-daemon"], &["/usr/bin/dbus-daemon"])?;
    let registryd = find_executable(
        None,
        &["at-spi2-registryd"],
        &[
            "/usr/libexec/at-spi2-registryd",
            "/usr/lib/at-spi2-core/at-spi2-registryd",
            "/usr/lib/at-spi2-registryd",
        ],
    )?;
    let busctl = find_executable(busctl_override, &["busctl"], &["/usr/bin/busctl"])?;
    Some((dbus, registryd, busctl))
}

/// Starts a private, service-activation-free `dbus-daemon` + `at-spi2-registryd`
/// pair inside `runtime` and appends both PGIDs to `children`. Returns `None`
/// (cleaning up any partially spawned child) when AT-SPI2 is unavailable or
/// fails readiness so `desktop` degrades cleanly to pixel + zoom mode.
#[cfg(target_os = "linux")]
pub(super) async fn try_start_private_atspi(
    runtime: &crate::desktop::isolation::RuntimeDir,
    ns: &crate::desktop::isolation::NamespaceMode,
    busctl_override: Option<&str>,
    children: &mut crate::desktop::isolation::SessionChildren,
    cancel: &CancellationToken,
) -> Option<(String, AtspiClient)> {
    use crate::desktop::isolation::{
        shutdown_child_group, write_file_0600_new, SessionDisplayEnv,
    };
    use crate::local_io::ChildProcessGroup;
    use impromptu_core::tool::ChildStdio;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let (dbus_bin, registryd_bin, busctl_bin) = find_atspi_bins(busctl_override)?;
    let sock_path = runtime.root().join("atspi.sock");
    let sock_str = sock_path.to_str()?;
    if sock_str
        .chars()
        .any(|c| c.is_control() || matches!(c, ',' | ';' | '<' | '>' | '&' | '"' | '\''))
    {
        return None;
    }
    let conf_path = runtime.root().join("atspi-bus.conf");
    let conf = format!(
        "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n \
         \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
         <busconfig>\n  \
           <type>accessibility</type>\n  \
           <listen>unix:path={sock_str}</listen>\n  \
           <auth>EXTERNAL</auth>\n  \
           <policy context=\"default\">\n    \
             <allow send_destination=\"*\"/>\n    \
             <allow receive_type=\"method_call\"/>\n    \
             <allow receive_type=\"method_return\"/>\n    \
             <allow receive_type=\"error\"/>\n    \
             <allow receive_type=\"signal\"/>\n    \
             <allow own=\"*\"/>\n  \
           </policy>\n\
         </busconfig>\n"
    );
    write_file_0600_new(&conf_path, conf.as_bytes()).ok()?;

    let base_env = SessionEnvSpec::from_runtime(runtime, SessionDisplayEnv::None, None);
    let dbus_args = vec![
        format!("--config-file={}", conf_path.display()),
        "--nofork".to_string(),
        "--print-address=1".to_string(),
    ];
    let mut dbus_cmd = ns.wrap_command(runtime.x11_dir(), &dbus_bin, &dbus_args);
    apply_isolated_env(&mut dbus_cmd, &base_env);
    let mut dbus_group = ChildProcessGroup::spawn_with_stdio(
        dbus_cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Piped),
        Some(ChildStdio::Null),
    )
    .ok()?;
    let (_, stdout_opt, _) = match dbus_group.take_tokio_pipes() {
        Ok(p) => p,
        Err(_) => {
            shutdown_child_group(dbus_group).await;
            return None;
        }
    };
    let addr = match stdout_opt {
        Some(out) => {
            use tokio::io::AsyncReadExt;
            let mut line = String::new();
            let mut reader = BufReader::new(out.take(1024));
            match tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line)).await {
                Ok(Ok(n)) if n > 0 && line.trim().starts_with("unix:path=") => {
                    line.trim().to_string()
                }
                _ => {
                    shutdown_child_group(dbus_group).await;
                    return None;
                }
            }
        }
        None => {
            shutdown_child_group(dbus_group).await;
            return None;
        }
    };

    let bus_env = SessionEnvSpec::from_runtime(runtime, SessionDisplayEnv::None, Some(addr.clone()));
    let mut reg_cmd = ns.wrap_command(runtime.x11_dir(), &registryd_bin, &[]);
    apply_isolated_env(&mut reg_cmd, &bus_env);
    let reg_group = match ChildProcessGroup::spawn_with_stdio(
        reg_cmd,
        true,
        Some(ChildStdio::Null),
        Some(ChildStdio::Null),
        Some(ChildStdio::Null),
    ) {
        Ok(g) => g,
        Err(_) => {
            shutdown_child_group(dbus_group).await;
            return None;
        }
    };

    let transport = Arc::new(BusctlTransport::new(busctl_bin, addr.clone(), bus_env));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut ready = false;
    while tokio::time::Instant::now() < deadline && !cancel.is_cancelled() {
        if transport.list_apps(cancel).await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    if !ready {
        shutdown_child_group(reg_group).await;
        shutdown_child_group(dbus_group).await;
        return None;
    }

    children.push(dbus_group);
    children.push(reg_group);
    Some((addr, AtspiClient::new(transport)))
}
