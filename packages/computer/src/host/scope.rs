//! Fail-closed active-app, active-window, Secure Event Input, and display-scope
//! enforcement shared across macOS and Linux `computer_host` drivers.
//!
//! Built-in denylists for keychains, password managers, OS authentication/TCC
//! dialogs, portal consent prompts, screen lockers, security settings panes,
//! and Impromptu's own Workbench are non-overridable and always win over
//! `allow_apps`. Error messages never echo raw window titles so sensitive
//! document or vault titles cannot leak into logs or model context.

use crate::contract::{HostScope, ERR_SCOPE_MISMATCH, POLICY_BLOCKED_PREFIX};
use crate::coords::LogicalPoint;
use crate::desktop::atspi::AtspiFilter;
use crate::host::coords::QuartzRect;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Maximum trimmed UTF-8 byte length for a host `window_id` or `display_id`.
///
/// Oversized IDs are rejected rather than truncated so distinct targets never
/// collide and canonical `host_session_open` approval prompts keep trailing
/// verification fields inside the 8,192-char confirmation message budget.
pub const MAX_HOST_TARGET_ID_BYTES: usize = 256;

/// Maximum UTF-8 byte length for a single host application identifier.
pub const MAX_HOST_APP_ID_BYTES: usize = 256;

/// Maximum number of unique entries in an effective session `allowed_apps` list.
pub const MAX_HOST_ALLOWED_APPS: usize = 64;

/// Maximum combined UTF-8 byte length across unique entries in an effective
/// session `allowed_apps` list.
pub const MAX_HOST_ALLOWED_APPS_TOTAL_BYTES: usize = 2_048;

/// Snapshot of the currently focused OS application and window inspected
/// immediately before each host input event and around each capture.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FocusInfo {
    /// Authoritative application identifier (macOS bundle ID, Linux `WM_CLASS`
    /// or Wayland `app_id`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    /// Secondary application/process name (checked for denylist; used for
    /// allowlist matching only when `app_id` is absent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_bounds: Option<QuartzRect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// `true` when OS-level secure keyboard entry is active (e.g. macOS
    /// `IsSecureEventInputEnabled()`).
    #[serde(default)]
    pub secure_input: bool,
    /// `true` when the OS driver identifies the active surface as a security,
    /// authentication, or permission-consent dialog.
    #[serde(default)]
    pub is_security_dialog: bool,
}

/// Classification of a host scope refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeDenialKind {
    SecureInputActive,
    SecurityDialog,
    UnknownFocus,
    DeniedApp,
    DeniedWindow,
    AppNotAllowed,
    WindowNotAllowed,
    WindowMismatch,
    DisplayMismatch,
    PointOutOfBounds,
}

/// Structured, title-redacted scope violation returned by [`HostScopePolicy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeViolation {
    pub kind: ScopeDenialKind,
    pub message: String,
}

impl ScopeViolation {
    pub fn new(kind: ScopeDenialKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn to_error_string(&self) -> String {
        format!(
            "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: {}",
            self.message
        )
    }
}

impl std::fmt::Display for ScopeViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_error_string())
    }
}

/// Parameters constructing an effective per-session [`HostScopePolicy`].
#[derive(Debug, Clone, Default)]
pub struct HostScopeSpec {
    pub scope: HostScope,
    pub config_allow_apps: Vec<String>,
    pub config_deny_apps: Vec<String>,
    pub config_allow_window_titles: Vec<String>,
    pub config_deny_window_titles: Vec<String>,
    pub requested_allowed_apps: Vec<String>,
    pub pinned_window_id: Option<String>,
    pub pinned_display_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PinnedTargetId {
    Unpinned,
    Pinned(String),
    /// Invalid ID supplied via an infallible setter; retains only the bounded
    /// validation error so scope checks fail closed instead of unpinning.
    Rejected(String),
}

impl PinnedTargetId {
    fn from_validated(id: Option<String>) -> Self {
        match id {
            Some(id) => Self::Pinned(id),
            None => Self::Unpinned,
        }
    }

    fn from_raw(raw: Option<String>, field: &str) -> Self {
        match clean_opt_id(raw.as_deref(), field) {
            Ok(id) => Self::from_validated(id),
            Err(err) => Self::Rejected(err),
        }
    }

    fn as_deref(&self) -> Option<&str> {
        match self {
            Self::Pinned(id) => Some(id.as_str()),
            Self::Unpinned | Self::Rejected(_) => None,
        }
    }

    fn to_validated(&self) -> Result<Option<String>, String> {
        match self {
            Self::Unpinned => Ok(None),
            Self::Pinned(id) => Ok(Some(id.clone())),
            Self::Rejected(err) => Err(err.clone()),
        }
    }
}

/// Resolved, validated host app/window/display scoping rules for one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostScopePolicy {
    scope: HostScope,
    allowed_apps: Vec<String>,
    denied_apps: Vec<String>,
    allow_window_titles: Vec<String>,
    deny_window_titles: Vec<String>,
    pinned_window_id: PinnedTargetId,
    pinned_display_id: PinnedTargetId,
}

const BUILTIN_DENIED_APPS_EXACT: &[&str] = &[
    // macOS keychains, passwords, TCC, auth, and lock screen
    "com.apple.keychainaccess",
    "keychain access",
    "keychainaccess",
    "com.apple.passwords",
    "passwords",
    "com.apple.securityagent",
    "securityagent",
    "com.apple.coreservices.uiagent",
    "coreservicesuiagent",
    "com.apple.usernotificationcenter",
    "com.apple.user-notification-center",
    "usernotificationcenter",
    "com.apple.localauthentication.uia",
    "com.apple.localauthenticationui",
    "com.apple.coreautha",
    "coreautha",
    "com.apple.authorizationhost",
    "authorizationhost",
    "com.apple.loginwindow",
    "loginwindow",
    "com.apple.screensaver.engine",
    "screensaverengine",
    "com.apple.securityinterface",
    "com.apple.authenticationservicesui",
    "com.apple.certificateassistant",
    // Cross-platform password managers & 2FA authenticators
    "1password",
    "1password-gui",
    "1password-cli",
    "bitwarden",
    "keepass",
    "keepass2",
    "keepassx",
    "keepassxc",
    "org.keepassxc.keepassxc",
    "macpass",
    "com.hicknhacksoftware.macpass",
    "strongbox",
    "com.markmcguill.strongbox",
    "dashlane",
    "lastpass",
    "enpass",
    "nordpass",
    "protonpass",
    "proton pass",
    "keeper",
    "keeper password manager",
    "roboform",
    "secrets",
    "org.gnome.world.secrets",
    "com.outercorner.secrets",
    "authy",
    "authy desktop",
    "com.authy.authydesktop",
    "yubico authenticator",
    "yubioath-flutter",
    "yubioath-desktop",
    "raivo",
    "ente auth",
    "io.ente.auth",
    // Linux keyrings, polkit, pinentry, askpass, portal consent, screen lockers
    "seahorse",
    "org.gnome.seahorse",
    "org.gnome.seahorse.application",
    "gnome-keyring",
    "gnome-keyring-daemon",
    "gcr-prompter",
    "org.gnome.gcr.prompter",
    "gcr-viewer",
    "kwallet",
    "kwalletd",
    "kwalletd5",
    "kwalletd6",
    "kwalletmanager",
    "kwalletmanager5",
    "org.kde.kwalletmanager",
    "org.kde.kwalletmanager5",
    "polkit",
    "polkit-gnome-authentication-agent-1",
    "polkit-kde-authentication-agent-1",
    "polkit-mate-authentication-agent-1",
    "org.kde.polkit-kde-authentication-agent-1",
    "lxpolkit",
    "lxqt-policykit-agent",
    "xfce-polkit",
    "hyprpolkitagent",
    "pinentry",
    "org.gpgtools.pinentry-mac",
    "ssh-askpass",
    "x11-ssh-askpass",
    "ksshaskpass",
    "openssh-askpass",
    "gnome-ssh-askpass",
    "gksudo",
    "gksu",
    "kdesu",
    "kdesudo",
    "pkexec",
    "xdg-desktop-portal",
    "gnome-screensaver",
    "kscreenlocker",
    "kscreenlocker_greet",
    "i3lock",
    "swaylock",
    "hyprlock",
    "xsecurelock",
    "xscreensaver",
    "light-locker",
    // Impromptu's own Workbench (must stay on semantic WebMCP)
    "impromptu",
    "impromptu-workbench",
    "impromptu workbench",
    "dev.impromptu.workbench",
    "app.impromptu.workbench",
    "org.impromptu.workbench",
];

const BUILTIN_DENIED_APP_PREFIXES: &[&str] = &[
    "com.1password.",
    "com.agilebits.onepassword",
    "com.bitwarden.",
    "com.dashlane.",
    "com.lastpass.",
    "in.sinew.enpass",
    "com.nordsec.nordpass",
    "me.proton.pass",
    "com.callpod.keeper",
    "com.siber.roboform",
    "com.yubico.yubioath",
    "pinentry-",
    "polkit-",
    "xdg-desktop-portal-",
    "org.freedesktop.impl.portal.",
];

const SYSTEM_SETTINGS_APPS: &[&str] = &[
    "com.apple.systempreferences",
    "com.apple.systemsettings",
    "system settings",
    "system preferences",
    "gnome-control-center",
    "org.gnome.settings",
    "systemsettings",
    "systemsettings5",
    "systemsettings6",
];

const SETTINGS_SECURITY_PANE_TERMS: &[&str] = &[
    "privacy",
    "security",
    "password",
    "passkey",
    "touch id",
    "login",
    "lock screen",
    "screen lock",
    "filevault",
    "firewall",
    "accessibility",
    "screen recording",
    "screen & system audio",
    "full disk access",
    "input monitoring",
    "users & groups",
    "users",
    "profiles",
    "device management",
    "vpn",
    "certificate",
    "keychain",
    "wallet",
    "apple account",
    "apple id",
    "remote desktop",
    "screen sharing",
    "sharing",
    "extensions",
    "automation",
];

const BUILTIN_DENIED_TITLE_SUBSTRINGS: &[&str] = &[
    "authentication required",
    "authenticate to ",
    "unlock keyring",
    "unlock login keyring",
    "keychain access",
    "enter password to unlock",
    "enter your password to allow",
    "enter passphrase for key",
    "sudo password",
    "wants to make changes",
    "wants to use the \"",
    "would like to record this computer",
    "would like to control this computer",
    "would like to receive keystrokes",
    "would like to access data from",
    "pinentry",
    "1password",
    "bitwarden",
    "keepassxc",
    "impromptu workbench",
];

/// Normalizes an OS application identifier (trim, lowercase, strip trailing
/// `.desktop` suffix).
pub fn normalize_app_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    lower
        .strip_suffix(".desktop")
        .unwrap_or(&lower)
        .to_string()
}

/// Returns `true` if `raw` matches the non-overridable built-in denylist of
/// keychains, password managers, security/auth dialogs, portal prompts, screen
/// lockers, or Impromptu's own Workbench.
pub fn is_builtin_denied_app(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let norm = normalize_app_id(&lower);
    if norm.is_empty() {
        return false;
    }
    BUILTIN_DENIED_APPS_EXACT.contains(&norm.as_str())
        || BUILTIN_DENIED_APPS_EXACT.contains(&lower.as_str())
        || BUILTIN_DENIED_APP_PREFIXES.iter().any(|prefix| {
            norm.starts_with(prefix)
                || lower.starts_with(prefix)
                || prefix.strip_suffix('.') == Some(norm.as_str())
        })
}

/// Returns `true` if `raw` identifies an OS System Settings application whose
/// security/privacy panes (and untitled/unknown panes) are blocked fail-closed.
pub fn is_system_settings_app(raw: &str) -> bool {
    let norm = normalize_app_id(raw);
    SYSTEM_SETTINGS_APPS.contains(&norm.as_str())
}

/// Returns `true` if `title` matches a sensitive OS System Settings pane, is a
/// generic top-level settings title that does not identify the active pane, or
/// is absent/blank (failing closed because the active pane cannot be verified).
///
/// Note: pane-term matching currently covers English titles; on non-English
/// locales, omit System Settings from `allow_apps` or add localized terms to
/// `deny_window_titles`.
pub fn is_denied_settings_pane(title: Option<&str>) -> bool {
    let Some(raw) = title.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "settings"
            | "system settings"
            | "system preferences"
            | "preferences"
            | "control center"
            | "gnome control center"
    ) {
        return true;
    }
    SETTINGS_SECURITY_PANE_TERMS
        .iter()
        .any(|term| lower.contains(term))
}

fn is_workbench_browser_title(lower: &str) -> bool {
    // Workbench renders `<title>Impromptu</title>`; match exact title and
    // browser-tab suffixes without blocking editors viewing an `impromptu` repo.
    if lower == "impromptu" {
        return true;
    }
    let Some(rest) = ["impromptu - ", "impromptu — ", "impromptu – "]
        .iter()
        .find_map(|prefix| lower.strip_prefix(prefix))
    else {
        return false;
    };
    let cleaned: String = rest.chars().filter(|&c| c != '\u{200b}').collect();
    const BROWSER_SUBSTRINGS: &[&str] = &[
        "google chrome",
        "chromium",
        "firefox",
        "microsoft edge",
        "zen browser",
    ];
    const MULTIWORD_BROWSERS: &[&str] = &[
        "google chrome",
        "mozilla firefox",
        "microsoft edge",
        "brave browser",
        "zen browser",
    ];
    let tail = cleaned
        .rsplit(['-', '—', '–'])
        .next()
        .map(str::trim)
        .unwrap_or("");
    BROWSER_SUBSTRINGS.iter().any(|b| tail.contains(b))
        || matches!(
            tail,
            "arc"
                | "brave"
                | "brave browser"
                | "chrome"
                | "edge"
                | "epiphany"
                | "opera"
                | "opera gx"
                | "opera one"
                | "safari"
                | "vivaldi"
                | "web"
        )
        || cleaned
            .split(['-', '—', '–'])
            .map(str::trim)
            .any(|seg| MULTIWORD_BROWSERS.contains(&seg))
}

/// Metadata for one macOS `CGWindowListCopyWindowInfo` entry evaluated during
/// front-to-back pointer hit-testing.
#[derive(Debug, Clone, Copy)]
pub struct CgWindowHitCandidate<'a> {
    pub alpha: f64,
    pub layer: i64,
    pub bounds: QuartzRect,
    pub owner_name: Option<&'a str>,
    pub title: Option<&'a str>,
    pub bundle_id: Option<&'a str>,
    /// Symlink-resolved file path from `NSRunningApplication.executableURL`.
    pub executable_path: Option<&'a str>,
}

/// Pure hit-test classification for a macOS `CGWindowListCopyWindowInfo` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgWindowHitDisposition {
    /// Transparent, below-desktop, or non-menubar WindowServer compositor layer:
    /// skip without querying Accessibility.
    Skip,
    /// Persistent full-display SIP system-UI overlay canvas (macOS 15+
    /// Notification Center, macOS 26/27 Dock, WindowManager, or untitled
    /// Control Center): skip only after `AXUIElementCopyElementAtPosition`
    /// confirms no sub-display or frameless element is hit.
    VerifyPassiveOverlayWithAx,
    /// Concrete hittable window: stop scanning and enforce scope against it.
    Hit,
}

/// Result of the `AXUIElementCopyElementAtPosition` cross-check against a
/// [`CgWindowHitDisposition::VerifyPassiveOverlayWithAx`] candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PassiveOverlayAxProbe {
    NoValue,
    OtherPid,
    SamePid { element_bounds: Option<QuartzRect> },
    Error,
}

const PASSIVE_OVERLAY_MIN_DISPLAY_RATIO: f64 = 0.90;
const SIP_CORE_SERVICES_PREFIX: &str = "/System/Library/CoreServices/";

fn rect_covers_display_ratio(
    rect: QuartzRect,
    display_bounds: Option<QuartzRect>,
    min_ratio: f64,
) -> bool {
    let Some(disp) = display_bounds else {
        return false;
    };
    if rect.validate().is_err() || disp.validate().is_err() {
        return false;
    }
    let disp_area = disp.width * disp.height;
    if !disp_area.is_finite() || disp_area <= 0.0 {
        return false;
    }
    let ox = ((rect.x + rect.width).min(disp.x + disp.width) - rect.x.max(disp.x)).max(0.0);
    let oy = ((rect.y + rect.height).min(disp.y + disp.height) - rect.y.max(disp.y)).max(0.0);
    let overlap = ox * oy;
    overlap.is_finite() && overlap >= disp_area * min_ratio
}

fn is_exact_sip_core_services_exec(path: Option<&str>, suffix: &str) -> bool {
    let Some(p) = path else {
        return false;
    };
    if p.contains('\0') || p.split('/').any(|seg| seg == "..") {
        return false;
    }
    p.strip_prefix(SIP_CORE_SERVICES_PREFIX) == Some(suffix)
}

fn is_passive_system_ui_overlay_owner(cand: &CgWindowHitCandidate<'_>) -> bool {
    let Some(bid) = cand.bundle_id.map(str::trim) else {
        return false;
    };
    let title = cand.title.map(str::trim).filter(|s| !s.is_empty());
    if bid.eq_ignore_ascii_case("com.apple.notificationcenterui") {
        return is_exact_sip_core_services_exec(
            cand.executable_path,
            "NotificationCenter.app/Contents/MacOS/NotificationCenter",
        ) && (20..=26).contains(&cand.layer)
            && title.is_none_or(|t| {
                t.eq_ignore_ascii_case("notification center")
                    || t.eq_ignore_ascii_case("notificationcenter")
                    || t.eq_ignore_ascii_case("systemgesturemanager")
            });
    }
    if bid.eq_ignore_ascii_case("com.apple.dock") {
        return is_exact_sip_core_services_exec(
            cand.executable_path,
            "Dock.app/Contents/MacOS/Dock",
        ) && (cand.layer == 0 || cand.layer == 20)
            && title.is_none_or(|t| t.eq_ignore_ascii_case("dock"));
    }
    if bid.eq_ignore_ascii_case("com.apple.windowmanager") {
        return is_exact_sip_core_services_exec(
            cand.executable_path,
            "WindowManager.app/Contents/MacOS/WindowManager",
        ) && title.is_none_or(|t| {
            t.eq_ignore_ascii_case("windowmanager") || t.eq_ignore_ascii_case("window manager")
        });
    }
    if bid.eq_ignore_ascii_case("com.apple.controlcenter") {
        return is_exact_sip_core_services_exec(
            cand.executable_path,
            "ControlCenter.app/Contents/MacOS/ControlCenter",
        ) && cand.layer >= 20
            && title.is_none();
    }
    false
}

/// Classifies a macOS `CGWindowListCopyWindowInfo` entry during front-to-back
/// pointer hit-testing.
///
/// Skips transparent/below-desktop layers and non-menubar `Window Server`
/// compositor layers (only when `bundle_id` and `executable_path` are absent).
/// Flags full-display (`>= 90%` of `display_bounds`) SIP-verified system-UI
/// overlay canvases for an AX pass-through cross-check while keeping compact
/// banners, Dock bars, `UserNotificationCenter`, spoofed binaries, and
/// non-finite alpha entries fail-closed (`Hit`).
pub fn classify_cg_window_hit(
    cand: &CgWindowHitCandidate<'_>,
    display_bounds: Option<QuartzRect>,
) -> CgWindowHitDisposition {
    if (cand.alpha.is_finite() && cand.alpha <= 0.0) || cand.layer < 0 {
        return CgWindowHitDisposition::Skip;
    }
    if cand.bundle_id.is_none()
        && cand.executable_path.is_none()
        && cand.owner_name.is_some_and(|n| {
            let t = n.trim();
            t.eq_ignore_ascii_case("window server") || t.eq_ignore_ascii_case("windowserver")
        })
    {
        let is_menubar = cand.title.is_some_and(|t| {
            let s = t.trim();
            s.eq_ignore_ascii_case("menubar") || s.eq_ignore_ascii_case("menu bar")
        });
        return if is_menubar {
            CgWindowHitDisposition::Hit
        } else {
            CgWindowHitDisposition::Skip
        };
    }
    if is_passive_system_ui_overlay_owner(cand)
        && rect_covers_display_ratio(
            cand.bounds,
            display_bounds,
            PASSIVE_OVERLAY_MIN_DISPLAY_RATIO,
        )
    {
        return CgWindowHitDisposition::VerifyPassiveOverlayWithAx;
    }
    CgWindowHitDisposition::Hit
}

/// Returns `true` iff an AX hit-test confirms a passive full-display system-UI
/// overlay canvas is pass-through at the target coordinate.
pub fn passive_overlay_ax_allows_passthrough(
    probe: PassiveOverlayAxProbe,
    display_bounds: Option<QuartzRect>,
) -> bool {
    match probe {
        PassiveOverlayAxProbe::NoValue | PassiveOverlayAxProbe::OtherPid => true,
        PassiveOverlayAxProbe::SamePid { element_bounds } => element_bounds.is_some_and(|b| {
            rect_covers_display_ratio(b, display_bounds, PASSIVE_OVERLAY_MIN_DISPLAY_RATIO)
        }),
        PassiveOverlayAxProbe::Error => false,
    }
}

/// Returns `true` if `title` matches a built-in security/auth/password-manager
/// or Impromptu Workbench window title pattern.
pub fn is_builtin_denied_window_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    is_workbench_browser_title(&lower)
        || BUILTIN_DENIED_TITLE_SUBSTRINGS
            .iter()
            .any(|pat| lower.contains(pat))
}

impl HostScopePolicy {
    /// Resolves and validates a session scope policy against operator config.
    ///
    /// Fails closed when `config_allow_apps` is empty, when any requested app is
    /// outside `config_allow_apps`, or when any effective allowed app is denied
    /// by the built-in or operator denylist.
    pub fn from_spec(spec: HostScopeSpec) -> Result<Self, String> {
        if spec.config_allow_apps.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: plugins.computer_host.allow_apps \
                 is empty; configure explicit allowed bundle IDs or desktop app classes before \
                 opening a host session"
            ));
        }
        let denied_apps = normalize_unique_apps(&spec.config_deny_apps, "deny_apps")?;
        let denied_set: BTreeSet<&str> = denied_apps.iter().map(String::as_str).collect();
        let cfg_allow = normalize_unique_apps(&spec.config_allow_apps, "allow_apps")?;
        let cfg_allow_set: BTreeSet<&str> = cfg_allow.iter().map(String::as_str).collect();

        let requested = if spec.requested_allowed_apps.is_empty() {
            cfg_allow.clone()
        } else {
            normalize_unique_apps(&spec.requested_allowed_apps, "allowed_apps")?
        };
        let requested_bytes = requested
            .iter()
            .fold(0usize, |acc, app| acc.saturating_add(app.len()));
        check_allowed_apps_totals(requested.len(), requested_bytes, "allowed_apps")?;

        let mut allowed_apps = Vec::with_capacity(requested.len());
        for app in requested {
            if is_builtin_denied_app(&app) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: app '{}' is blocked by the \
                     built-in host security denylist (keychains, password managers, security \
                     dialogs, and Impromptu Workbench cannot be allowlisted)",
                    sanitize_label(&app)
                ));
            }
            if denied_set.contains(app.as_str()) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: app '{}' is blocked by \
                     plugins.computer_host.deny_apps",
                    sanitize_label(&app)
                ));
            }
            if !cfg_allow_set.contains(app.as_str()) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: requested app '{}' is not in \
                     plugins.computer_host.allow_apps",
                    sanitize_label(&app)
                ));
            }
            allowed_apps.push(app);
        }
        if allowed_apps.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: effective allowed_apps is empty"
            ));
        }

        let allow_window_titles =
            normalize_title_patterns(&spec.config_allow_window_titles, "allow_window_titles")?;
        let deny_window_titles =
            normalize_title_patterns(&spec.config_deny_window_titles, "deny_window_titles")?;
        let pinned_window_id = PinnedTargetId::from_validated(clean_opt_id(
            spec.pinned_window_id.as_deref(),
            "window_id",
        )?);
        let pinned_display_id = PinnedTargetId::from_validated(clean_opt_id(
            spec.pinned_display_id.as_deref(),
            "display_id",
        )?);

        Ok(Self {
            scope: spec.scope,
            allowed_apps,
            denied_apps,
            allow_window_titles,
            deny_window_titles,
            pinned_window_id,
            pinned_display_id,
        })
    }

    pub fn scope(&self) -> HostScope {
        self.scope
    }

    pub fn allowed_apps(&self) -> &[String] {
        &self.allowed_apps
    }

    pub fn pinned_window_id(&self) -> Option<&str> {
        self.pinned_window_id.as_deref()
    }

    pub fn pinned_display_id(&self) -> Option<&str> {
        self.pinned_display_id.as_deref()
    }

    /// Sets or clears (`None`) the pinned `window_id`.
    ///
    /// Invalid `Some(...)` values (blank, control chars, or exceeding
    /// [`MAX_HOST_TARGET_ID_BYTES`]) leave the policy in a fail-closed rejected
    /// state refused by [`Self::check_focus`], [`Self::check_hit_window`], and
    /// [`Self::narrow_with_config`] instead of silently unpinning.
    pub fn set_pinned_window_id(&mut self, window_id: Option<String>) {
        self.pinned_window_id = PinnedTargetId::from_raw(window_id, "window_id");
    }

    /// Sets or clears (`None`) the pinned `display_id`.
    ///
    /// Invalid `Some(...)` values (blank, control chars, or exceeding
    /// [`MAX_HOST_TARGET_ID_BYTES`]) leave the policy in a fail-closed rejected
    /// state refused by [`Self::check_focus`] and [`Self::narrow_with_config`]
    /// instead of silently unpinning.
    pub fn set_pinned_display_id(&mut self, display_id: Option<String>) {
        self.pinned_display_id = PinnedTargetId::from_raw(display_id, "display_id");
    }

    /// Re-applies hot-reloaded operator config by intersecting (never widening)
    /// this session's approved `allowed_apps` and refreshing denylists/title
    /// filters. Returns `Err` when zero allowed apps remain.
    pub fn narrow_with_config(
        &self,
        cfg_allow_apps: &[String],
        cfg_deny_apps: &[String],
        cfg_allow_titles: &[String],
        cfg_deny_titles: &[String],
    ) -> Result<Self, String> {
        let cfg_allow: BTreeSet<String> = normalize_unique_apps(cfg_allow_apps, "allow_apps")?
            .into_iter()
            .collect();
        let cfg_deny: BTreeSet<String> = normalize_unique_apps(cfg_deny_apps, "deny_apps")?
            .into_iter()
            .collect();
        let kept: Vec<String> = self
            .allowed_apps
            .iter()
            .filter(|a| cfg_allow.contains(*a) && !cfg_deny.contains(*a) && !is_builtin_denied_app(a))
            .cloned()
            .collect();
        if kept.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SCOPE_MISMATCH}: hot-reloaded host config removed \
                 all allowed apps for this session"
            ));
        }
        Self::from_spec(HostScopeSpec {
            scope: self.scope,
            config_allow_apps: cfg_allow_apps.to_vec(),
            config_deny_apps: cfg_deny_apps.to_vec(),
            config_allow_window_titles: cfg_allow_titles.to_vec(),
            config_deny_window_titles: cfg_deny_titles.to_vec(),
            requested_allowed_apps: kept,
            pinned_window_id: self.pinned_window_id.to_validated()?,
            pinned_display_id: self.pinned_display_id.to_validated()?,
        })
    }

    /// Checks whether an `(app_id, app_name, window_title)` tuple is permitted
    /// by denylists and allowlists (ignoring pinned `window_id` so it can also
    /// gate `list_windows`, `focus_window`, and AT-SPI2 app filtering).
    pub fn check_app_and_window(
        &self,
        app_id: Option<&str>,
        app_name: Option<&str>,
        window_title: Option<&str>,
    ) -> Result<(), ScopeViolation> {
        let norm_id = app_id.map(normalize_app_id).filter(|s| !s.is_empty());
        let norm_name = app_name.map(normalize_app_id).filter(|s| !s.is_empty());
        if norm_id.is_none() && norm_name.is_none() {
            return Err(ScopeViolation::new(
                ScopeDenialKind::UnknownFocus,
                "cannot verify frontmost host application identity; refusing action fail-closed",
            ));
        }

        for candidate in [norm_id.as_deref(), norm_name.as_deref()]
            .into_iter()
            .flatten()
        {
            if is_builtin_denied_app(candidate) {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::DeniedApp,
                    format!(
                        "app '{}' is blocked by the built-in host security denylist",
                        sanitize_label(candidate)
                    ),
                ));
            }
            if self.denied_apps.iter().any(|d| d == candidate) {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::DeniedApp,
                    format!(
                        "app '{}' is blocked by plugins.computer_host.deny_apps",
                        sanitize_label(candidate)
                    ),
                ));
            }
        }

        let is_settings = norm_id.as_deref().is_some_and(is_system_settings_app)
            || norm_name.as_deref().is_some_and(is_system_settings_app);
        if is_settings && is_denied_settings_pane(window_title) {
            return Err(ScopeViolation::new(
                ScopeDenialKind::DeniedWindow,
                "OS System Settings security/privacy pane (or unverified pane) is blocked",
            ));
        }

        if let Some(title) = window_title.map(str::trim).filter(|s| !s.is_empty()) {
            if is_builtin_denied_window_title(title) {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::SecurityDialog,
                    "active window matches a protected security, credential, or Workbench dialog",
                ));
            }
            let lower = title.to_ascii_lowercase();
            if self.deny_window_titles.iter().any(|pat| lower.contains(pat)) {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::DeniedWindow,
                    "active window title matches plugins.computer_host.deny_window_titles",
                ));
            }
        }

        // Allowlist matches authoritative `app_id` when present so a spoofed
        // display name cannot bypass an unknown bundle ID / WM_CLASS.
        let primary = norm_id.as_deref().or(norm_name.as_deref()).unwrap_or("");
        if !self.allowed_apps.iter().any(|a| a == primary) {
            return Err(ScopeViolation::new(
                ScopeDenialKind::AppNotAllowed,
                format!(
                    "frontmost app '{}' is outside the session allowed_apps scope",
                    sanitize_label(primary)
                ),
            ));
        }

        if !self.allow_window_titles.is_empty() {
            let matched = window_title
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .is_some_and(|lower| {
                    self.allow_window_titles
                        .iter()
                        .any(|pat| lower.contains(pat))
                });
            if !matched {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::WindowNotAllowed,
                    "active window title does not match plugins.computer_host.allow_window_titles",
                ));
            }
        }

        Ok(())
    }

    /// Returns `true` if `raw` matches the built-in or operator app denylist.
    pub fn is_denied_app(&self, raw: &str) -> bool {
        let norm = normalize_app_id(raw);
        !norm.is_empty()
            && (is_builtin_denied_app(raw) || self.denied_apps.iter().any(|d| d == &norm))
    }

    /// Returns `true` if a window should be excluded from display captures due
    /// to built-in or operator `deny_apps`, `deny_window_titles`, or a
    /// sensitive/unverified OS System Settings pane.
    pub fn is_denied_window(
        &self,
        app_id: Option<&str>,
        app_name: Option<&str>,
        window_title: Option<&str>,
    ) -> bool {
        for id in [app_id, app_name].into_iter().flatten() {
            if self.is_denied_app(id)
                || (is_system_settings_app(id) && is_denied_settings_pane(window_title))
            {
                return true;
            }
        }
        if let Some(title) = window_title.map(str::trim).filter(|s| !s.is_empty()) {
            if is_builtin_denied_window_title(title) {
                return true;
            }
            let lower = title.to_ascii_lowercase();
            if self.deny_window_titles.iter().any(|pat| lower.contains(pat)) {
                return true;
            }
        }
        false
    }

    /// Fallback AT-SPI2 peer-name check used only when `focus.pid` is absent or
    /// matches no live D-Bus peer (e.g. PID-namespaced apps). Restricts strictly
    /// to the focused/target app identity and rejects denied names.
    pub fn matches_focused_atspi_name(&self, focus: &FocusInfo, name: &str) -> bool {
        if self.is_denied_app(name)
            || !self.allows_app_identity(focus.app_id.as_deref(), focus.app_name.as_deref())
        {
            return false;
        }
        let norm = normalize_app_id(name);
        if norm.is_empty() {
            return false;
        }
        [focus.app_id.as_deref(), focus.app_name.as_deref()]
            .into_iter()
            .flatten()
            .any(|id| normalize_app_id(id) == norm)
    }

    /// Checks whether an AT-SPI2 application name is permitted by the session
    /// allowlist/denylist (never exposing denied or out-of-scope background apps).
    pub fn allows_app_identity(&self, app_id: Option<&str>, app_name: Option<&str>) -> bool {
        let norm_id = app_id.map(normalize_app_id).filter(|s| !s.is_empty());
        let norm_name = app_name.map(normalize_app_id).filter(|s| !s.is_empty());
        let Some(primary) = norm_id.as_deref().or(norm_name.as_deref()) else {
            return false;
        };
        for c in [norm_id.as_deref(), norm_name.as_deref()]
            .into_iter()
            .flatten()
        {
            if is_builtin_denied_app(c) || self.denied_apps.iter().any(|d| d == c) {
                return false;
            }
        }
        self.allowed_apps.iter().any(|a| a == primary)
    }

    /// Verifies Secure Event Input, security-dialog flag, app/window allowlist
    /// and denylist, pinned `window_id` (under `scope = "window"`), and pinned
    /// `display_id` (under `scope = "display"`).
    pub fn check_focus(&self, focus: &FocusInfo) -> Result<(), ScopeViolation> {
        if focus.secure_input {
            return Err(ScopeViolation::new(
                ScopeDenialKind::SecureInputActive,
                "OS Secure Event Input is active; refusing host input and capture",
            ));
        }
        if focus.is_security_dialog {
            return Err(ScopeViolation::new(
                ScopeDenialKind::SecurityDialog,
                "OS security/authentication dialog is active; refusing host input and capture",
            ));
        }
        self.check_app_and_window(
            focus.app_id.as_deref(),
            focus.app_name.as_deref(),
            focus.window_title.as_deref(),
        )?;
        if self.scope == HostScope::Window {
            match &self.pinned_window_id {
                PinnedTargetId::Pinned(expected) => {
                    let actual = focus.window_id.as_deref().map(str::trim);
                    if actual != Some(expected.as_str()) {
                        return Err(ScopeViolation::new(
                            ScopeDenialKind::WindowMismatch,
                            format!(
                                "focused window shifted away from scoped window '{}'",
                                sanitize_label(expected)
                            ),
                        ));
                    }
                }
                PinnedTargetId::Rejected(err) => {
                    return Err(ScopeViolation::new(
                        ScopeDenialKind::WindowMismatch,
                        format!("scoped {err}"),
                    ));
                }
                PinnedTargetId::Unpinned => {
                    if let Some(raw) = focus.window_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        if let Err(err) = clean_opt_id(Some(raw), "window_id") {
                            return Err(ScopeViolation::new(
                                ScopeDenialKind::WindowMismatch,
                                format!("focused {err}"),
                            ));
                        }
                    }
                }
            }
        }
        if self.scope == HostScope::Display {
            match &self.pinned_display_id {
                PinnedTargetId::Pinned(expected) => match focus
                    .display_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(actual) if actual == expected.as_str() => {}
                    Some(actual) => {
                        return Err(ScopeViolation::new(
                            ScopeDenialKind::DisplayMismatch,
                            format!(
                                "focused window is on display '{}', outside scoped display '{}'",
                                sanitize_label(actual),
                                sanitize_label(expected)
                            ),
                        ));
                    }
                    None => {
                        return Err(ScopeViolation::new(
                            ScopeDenialKind::DisplayMismatch,
                            format!(
                                "cannot verify focused window display for scoped display '{}'",
                                sanitize_label(expected)
                            ),
                        ));
                    }
                },
                PinnedTargetId::Rejected(err) => {
                    return Err(ScopeViolation::new(
                        ScopeDenialKind::DisplayMismatch,
                        format!("scoped {err}"),
                    ));
                }
                PinnedTargetId::Unpinned => {
                    if let Some(raw) = focus.display_id.as_deref().filter(|s| !s.trim().is_empty())
                    {
                        if let Err(err) = clean_opt_id(Some(raw), "display_id") {
                            return Err(ScopeViolation::new(
                                ScopeDenialKind::DisplayMismatch,
                                format!("focused {err}"),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Verifies the topmost OS window hit-tested at a pointer target so
    /// click-to-focus, overlapping floating/`override_redirect` windows, or
    /// bare-desktop clicks cannot reach a denied, unlisted, or out-of-scope
    /// window while an allowed app holds keyboard focus.
    pub fn check_hit_window(&self, hit: Option<&FocusInfo>) -> Result<(), ScopeViolation> {
        let Some(hit) = hit else {
            return Err(ScopeViolation::new(
                ScopeDenialKind::UnknownFocus,
                "no host window found at pointer target; refusing pointer input fail-closed",
            ));
        };
        if hit.is_security_dialog {
            return Err(ScopeViolation::new(
                ScopeDenialKind::SecurityDialog,
                "pointer target hits an OS security/authentication dialog",
            ));
        }
        self.check_app_and_window(
            hit.app_id.as_deref(),
            hit.app_name.as_deref(),
            hit.window_title.as_deref(),
        )?;
        if self.scope == HostScope::Window {
            match &self.pinned_window_id {
                PinnedTargetId::Pinned(expected) => {
                    if hit.window_id.as_deref().map(str::trim) != Some(expected.as_str()) {
                        return Err(ScopeViolation::new(
                            ScopeDenialKind::WindowMismatch,
                            format!(
                                "topmost window at pointer target does not match scoped window '{}'",
                                sanitize_label(expected)
                            ),
                        ));
                    }
                }
                PinnedTargetId::Rejected(err) => {
                    return Err(ScopeViolation::new(
                        ScopeDenialKind::WindowMismatch,
                        format!("scoped {err}"),
                    ));
                }
                PinnedTargetId::Unpinned => {}
            }
        }
        Ok(())
    }

    /// Verifies [`Self::check_focus`] plus geometric containment of a pointer
    /// target inside `active_bounds` (and inside `focus.window_bounds` when
    /// `scope == HostScope::Window`).
    pub fn check_pointer_target(
        &self,
        focus: &FocusInfo,
        point: LogicalPoint,
        active_bounds: QuartzRect,
    ) -> Result<(), ScopeViolation> {
        self.check_focus(focus)?;
        if !active_bounds.contains(point) {
            return Err(ScopeViolation::new(
                ScopeDenialKind::PointOutOfBounds,
                "pointer target falls outside the active host display/capture bounds",
            ));
        }
        if self.scope == HostScope::Window {
            let Some(win_bounds) = focus.window_bounds else {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::PointOutOfBounds,
                    "cannot verify focused window bounds under scope=\"window\"",
                ));
            };
            if !win_bounds.contains(point) {
                return Err(ScopeViolation::new(
                    ScopeDenialKind::PointOutOfBounds,
                    "pointer target falls outside the scoped focused window bounds",
                ));
            }
        }
        Ok(())
    }
}

/// [`AtspiFilter`] adapter binding a [`HostScopePolicy`] and focused/target
/// [`FocusInfo`] for PID-first peer matching and top-level window filtering.
pub struct HostAtspiFilter<'a> {
    scope: &'a HostScopePolicy,
    focus: &'a FocusInfo,
}

impl<'a> HostAtspiFilter<'a> {
    pub fn new(scope: &'a HostScopePolicy, focus: &'a FocusInfo) -> Self {
        Self { scope, focus }
    }
}

impl AtspiFilter for HostAtspiFilter<'_> {
    fn target_pid(&self) -> Option<u32> {
        self.focus.pid
    }

    fn is_denied_app(&self, name: &str) -> bool {
        self.scope.is_denied_app(name)
    }

    fn allow_app_name(&self, name: &str) -> bool {
        self.scope.matches_focused_atspi_name(self.focus, name)
    }

    fn filter_windows(&self) -> bool {
        true
    }

    fn allow_window(&self, title: Option<&str>) -> bool {
        self.scope
            .check_app_and_window(
                self.focus.app_id.as_deref(),
                self.focus.app_name.as_deref(),
                title,
            )
            .is_ok()
    }

    fn is_denied_window(&self, title: Option<&str>) -> bool {
        self.scope.is_denied_window(
            self.focus.app_id.as_deref(),
            self.focus.app_name.as_deref(),
            title,
        )
    }

    fn focused_window_only(&self) -> bool {
        self.scope.scope() == HostScope::Window
    }

    fn focused_window_title(&self) -> Option<&str> {
        self.focus.window_title.as_deref()
    }
}

fn validate_app_entry(entry: &str, field: &str) -> Result<String, String> {
    if entry.trim().is_empty() || entry.chars().any(char::is_control) {
        return Err(format!(
            "{field} entries must be non-empty without control chars"
        ));
    }
    if entry.len() > MAX_HOST_APP_ID_BYTES {
        return Err(format!(
            "{field} entry length ({} bytes) exceeds max {MAX_HOST_APP_ID_BYTES} bytes",
            entry.len()
        ));
    }
    if entry.contains('*') {
        return Err(format!(
            "{field} entry '{}' must not contain wildcards",
            sanitize_label(entry)
        ));
    }
    let norm = normalize_app_id(entry);
    if norm.is_empty() {
        return Err(format!("{field} entry must not be bare '.desktop'"));
    }
    Ok(norm)
}

fn check_allowed_apps_totals(
    unique_count: usize,
    total_bytes: usize,
    field: &str,
) -> Result<(), String> {
    if unique_count > MAX_HOST_ALLOWED_APPS {
        return Err(format!(
            "{field} count ({unique_count} unique entries) exceeds max {MAX_HOST_ALLOWED_APPS}"
        ));
    }
    if total_bytes > MAX_HOST_ALLOWED_APPS_TOTAL_BYTES {
        return Err(format!(
            "{field} total length ({total_bytes} bytes) exceeds max \
             {MAX_HOST_ALLOWED_APPS_TOTAL_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Validates an effective `allowed_apps` slice verbatim (without trimming or
/// lowercasing) against per-entry, unique-count, and combined-byte caps so
/// serialized approval arguments stay bounded while preserving exact digests.
pub(super) fn validate_allowed_apps(entries: &[String], field: &str) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    let mut total_bytes = 0usize;
    for entry in entries {
        let _ = validate_app_entry(entry, field)?;
        if seen.insert(entry.as_str()) {
            total_bytes = total_bytes.saturating_add(entry.len());
        }
    }
    check_allowed_apps_totals(seen.len(), total_bytes, field)
}

fn normalize_unique_apps(entries: &[String], field: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in entries {
        let norm = validate_app_entry(raw.trim(), field)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(out)
}

fn normalize_title_patterns(entries: &[String], field: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in entries {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err(format!(
                "{field} entries must be non-empty without control chars"
            ));
        }
        let lower = trimmed.to_ascii_lowercase();
        if seen.insert(lower.clone()) {
            out.push(lower);
        }
    }
    Ok(out)
}

pub(super) fn clean_opt_id(raw: Option<&str>, field: &str) -> Result<Option<String>, String> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!("{field} must be non-empty without control chars"));
    }
    if trimmed.len() > MAX_HOST_TARGET_ID_BYTES {
        return Err(format!(
            "{field} length ({} bytes) exceeds max {MAX_HOST_TARGET_ID_BYTES} bytes",
            trimmed.len()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn sanitize_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect()
}
