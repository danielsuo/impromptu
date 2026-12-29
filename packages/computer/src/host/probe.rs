//! Structured, non-interactive OS permission and helper readiness evaluation
//! for `computer_host` (`computer/setup_probe` and `E_OS_PERMISSION_DENIED`
//! tool errors). Never opens system dialogs or captures screenshots.

use crate::contract::{
    HostDriver, HostProbeStatus, ERR_BACKEND_UNAVAILABLE, ERR_OS_PERMISSION_DENIED,
    POLICY_BLOCKED_PREFIX,
};
use serde_json::json;

/// `CGEventTapOptions` candidate for the non-modifying macOS session-level
/// (`kCGSessionEventTap`) physical-input and `Cmd+Period` yield tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosEventTapOption {
    /// `kCGEventTapOptionListenOnly` (`1`), gated on Input Monitoring
    /// (`CGPreflightListenEventAccess`).
    ListenOnly,
    /// `kCGEventTapOptionDefault` (`0`), gated on Accessibility
    /// (`AXIsProcessTrusted`); the callback returns every event unmodified.
    DefaultPassThrough,
}

impl MacosEventTapOption {
    /// Returns the CoreGraphics `CGEventTapOptions` integer constant.
    pub const fn cg_option(self) -> u32 {
        match self {
            Self::DefaultPassThrough => 0,
            Self::ListenOnly => 1,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ListenOnly => "listen-only",
            Self::DefaultPassThrough => "default-passthrough",
        }
    }
}

/// Returns ordered, TCC-permitted `CGEventTapOptions` candidates for macOS.
///
/// Prefers `ListenOnly` when Input Monitoring is granted (skipping it when
/// ungranted to avoid unsolicited TCC prompts), then falls back to
/// `DefaultPassThrough` when Accessibility is granted.
pub fn macos_event_tap_candidates(
    accessibility: bool,
    listen_access: bool,
) -> Vec<MacosEventTapOption> {
    let mut out = Vec::with_capacity(2);
    if listen_access {
        out.push(MacosEventTapOption::ListenOnly);
    }
    if accessibility {
        out.push(MacosEventTapOption::DefaultPassThrough);
    }
    out
}

/// Selects and creates a macOS event tap only after a key-only probe succeeds
/// for the same TCC-permitted option, preventing `CGEventTapCreate` from
/// silently stripping `kCGEventKeyDown` into a mouse-only tap.
pub fn select_macos_event_tap<T>(
    accessibility: bool,
    listen_access: bool,
    mut probe_key_only: impl FnMut(MacosEventTapOption) -> bool,
    mut create_full: impl FnMut(MacosEventTapOption) -> Option<T>,
) -> Result<(MacosEventTapOption, T), String> {
    let candidates = macos_event_tap_candidates(accessibility, listen_access);
    if candidates.is_empty() {
        return Err(
            "neither Input Monitoring nor Accessibility is granted for CGEventTap".into(),
        );
    }
    let mut reasons = Vec::with_capacity(candidates.len());
    for opt in candidates {
        if !probe_key_only(opt) {
            reasons.push(format!("{} key-only probe returned null", opt.label()));
            continue;
        }
        if let Some(tap) = create_full(opt) {
            return Ok((opt, tap));
        }
        reasons.push(format!("{} CGEventTapCreate returned null", opt.label()));
    }
    Err(reasons.join("; "))
}

/// Raw macOS TCC and runtime preflight facts gathered without triggering prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacosPreflightFacts {
    pub screen_recording: bool,
    pub accessibility: bool,
    pub screencapturekit_available: bool,
    pub global_input_tap: bool,
    pub require_global_input_tap: bool,
}

impl MacosPreflightFacts {
    /// Builds preflight facts from raw non-prompting TCC queries, deriving
    /// `global_input_tap` directly from [`macos_event_tap_candidates`].
    pub fn from_tcc(
        screen_recording: bool,
        accessibility: bool,
        listen_access: bool,
        screencapturekit_available: bool,
        require_global_input_tap: bool,
    ) -> Self {
        Self {
            screen_recording,
            accessibility,
            screencapturekit_available,
            global_input_tap: !macos_event_tap_candidates(accessibility, listen_access).is_empty(),
            require_global_input_tap,
        }
    }
}

/// Raw Linux host display, portal, and helper preflight facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxPreflightFacts {
    pub requested_driver: Option<HostDriver>,
    pub x11_display_present: bool,
    pub x11_reachable: bool,
    pub x11_xtest: bool,
    pub x11_xinput2: bool,
    pub x11_randr: bool,
    pub wayland_display_present: bool,
    pub wayland_socket_reachable: bool,
    pub wayland_grim: bool,
    pub wayland_wtype: bool,
    pub wayland_focus_ipc: bool,
    pub portal_screencast: bool,
    pub portal_remote_desktop: bool,
    pub portal_global_shortcuts: bool,
    pub atspi_available: bool,
    pub require_global_input_tap: bool,
}

/// Builds a structured [`HostProbeStatus`] for macOS TCC & ScreenCaptureKit.
pub fn evaluate_macos_preflight(enabled: bool, facts: MacosPreflightFacts) -> HostProbeStatus {
    let mut missing = Vec::new();
    let mut hints = Vec::new();
    if !facts.screencapturekit_available {
        missing.push("screencapturekit".to_string());
        hints.push(
            "macOS 14.0+ with ScreenCaptureKit (SCScreenshotManager) is required for native \
             host capture."
                .to_string(),
        );
    }
    if !facts.screen_recording {
        missing.push("screen_recording".to_string());
        hints.push(
            "Grant Screen Recording to the host terminal/impromptu-computer binary in \
             System Settings -> Privacy & Security -> Screen & System Audio Recording, then \
             restart the plugin."
                .to_string(),
        );
    }
    if !facts.accessibility {
        missing.push("accessibility".to_string());
        hints.push(
            "Grant Accessibility to the host terminal/impromptu-computer binary in \
             System Settings -> Privacy & Security -> Accessibility (required for CGEvent \
             input, AXUIElement, and the pass-through yield tap when Input Monitoring is \
             not granted)."
                .to_string(),
        );
    }
    if facts.require_global_input_tap && !facts.global_input_tap {
        missing.push("global_input_tap".to_string());
        hints.push(
            "Grant Input Monitoring (preferred listen-only tap) or Accessibility (non-modifying \
             pass-through tap) in System Settings -> Privacy & Security so the session \
             CGEventTap can detect physical human input and Cmd+Period."
                .to_string(),
        );
    }
    let available = missing.is_empty();
    HostProbeStatus {
        enabled,
        supported: true,
        available,
        driver: Some(HostDriver::Macos),
        screen_recording: Some(facts.screen_recording),
        accessibility: Some(facts.accessibility),
        global_input_tap: Some(facts.global_input_tap),
        atspi_available: None,
        portal_screencast: None,
        portal_remote_desktop: None,
        portal_global_shortcuts: None,
        missing_permissions: missing,
        remediation: (!hints.is_empty()).then(|| hints.join(" ")),
    }
}

/// Builds a structured [`HostProbeStatus`] for Linux X11/Wayland host sessions.
pub fn evaluate_linux_preflight(enabled: bool, facts: &LinuxPreflightFacts) -> HostProbeStatus {
    let chosen = match facts.requested_driver {
        Some(HostDriver::X11) => Some(HostDriver::X11),
        Some(HostDriver::Wayland) => Some(HostDriver::Wayland),
        Some(HostDriver::Macos) => {
            return HostProbeStatus {
                enabled,
                supported: false,
                available: false,
                driver: None,
                missing_permissions: vec!["unsupported_driver".into()],
                remediation: Some(
                    "Host driver 'macos' is unavailable on Linux; use 'x11' or 'wayland'.".into(),
                ),
                ..HostProbeStatus::default()
            };
        }
        None => {
            if facts.wayland_display_present {
                Some(HostDriver::Wayland)
            } else if facts.x11_display_present {
                Some(HostDriver::X11)
            } else {
                None
            }
        }
    };

    let mut missing = Vec::new();
    let mut hints = Vec::new();
    let (screen_rec, a11y, tap) = match chosen {
        None => {
            missing.push("host_display".to_string());
            hints.push(
                "No Linux host display detected. Set DISPLAY (X11) or WAYLAND_DISPLAY + \
                 XDG_RUNTIME_DIR (Wayland), or configure plugins.computer_host.x11_display / \
                 wayland_display."
                    .to_string(),
            );
            (Some(false), Some(facts.atspi_available), Some(false))
        }
        Some(HostDriver::X11) => {
            if !facts.x11_display_present {
                missing.push("x11_display".to_string());
                hints.push(
                    "Set DISPLAY (or plugins.computer_host.x11_display) to an active local X11 \
                     session."
                        .to_string(),
                );
            } else if !facts.x11_reachable {
                missing.push("x11_access".to_string());
                hints.push(
                    "Cannot connect/authenticate to the host X11 display; verify the X11 socket \
                     and XAUTHORITY (or plugins.computer_host.xauthority_path) permissions."
                        .to_string(),
                );
            } else if !facts.x11_xtest {
                missing.push("x11_xtest".to_string());
                hints.push(
                    "Host X11 server does not expose the XTEST extension required for synthetic \
                     pointer/keyboard input."
                        .to_string(),
                );
            }
            if facts.x11_reachable && facts.require_global_input_tap && !facts.x11_xinput2 {
                missing.push("global_input_tap".to_string());
                hints.push(
                    "Host X11 server lacks XInput2 (>= 2.0) for passive physical-input yield and \
                     Ctrl+Period; enable XInputExtension or explicitly set \
                     plugins.computer_host.require_global_input_tap = false."
                        .to_string(),
                );
            }
            (
                Some(facts.x11_reachable),
                Some(facts.atspi_available),
                Some(facts.x11_xinput2),
            )
        }
        Some(HostDriver::Wayland) => {
            if !facts.wayland_display_present || !facts.wayland_socket_reachable {
                missing.push("wayland_display".to_string());
                hints.push(
                    "Wayland host socket is missing or unreadable; verify WAYLAND_DISPLAY and \
                     XDG_RUNTIME_DIR (or plugins.computer_host.wayland_display)."
                        .to_string(),
                );
            }
            let has_wlroots_tools = facts.wayland_grim && facts.wayland_wtype;
            if !has_wlroots_tools {
                if !facts.wayland_grim {
                    missing.push("wayland_capture".to_string());
                }
                if !facts.wayland_wtype {
                    missing.push("wayland_input".to_string());
                }
                if facts.portal_screencast || facts.portal_remote_desktop {
                    hints.push(
                        "xdg-desktop-portal is present, but direct wlroots helpers (grim + wtype) \
                         are required until interactive PipeWire/RemoteDesktop portal capture is \
                         granted; install grim and wtype on a wlroots compositor (or use an X11 \
                         session)."
                            .to_string(),
                    );
                } else {
                    hints.push(
                        "Install grim and wtype (for wlroots Wayland) and ensure \
                         xdg-desktop-portal ScreenCast/RemoteDesktop is configured with user \
                         consent, or run under an X11 host session."
                            .to_string(),
                    );
                }
            }
            if !facts.wayland_focus_ipc {
                missing.push("wayland_focus_scope".to_string());
                hints.push(
                    "Active-window focus inspection is unavailable on this Wayland session \
                     (requires SWAYSOCK / swaymsg-compatible IPC) so fail-closed app scoping \
                     cannot be enforced."
                        .to_string(),
                );
            }
            if facts.require_global_input_tap {
                missing.push("global_input_tap".to_string());
                hints.push(
                    "Wayland compositors isolate global passive HID taps (cannot observe raw \
                     physical pointer/key contention). To proceed with Workbench Mod+Period / \
                     computer/host_stop only, explicitly set \
                     plugins.computer_host.require_global_input_tap = false."
                        .to_string(),
                );
            }
            (
                Some(facts.wayland_socket_reachable && (facts.wayland_grim || facts.portal_screencast)),
                Some(facts.atspi_available),
                Some(false),
            )
        }
        Some(HostDriver::Macos) => (None, None, None),
    };

    let available = missing.is_empty();
    HostProbeStatus {
        enabled,
        supported: true,
        available,
        driver: chosen,
        screen_recording: screen_rec,
        accessibility: a11y,
        global_input_tap: tap,
        atspi_available: Some(facts.atspi_available),
        portal_screencast: Some(facts.portal_screencast),
        portal_remote_desktop: Some(facts.portal_remote_desktop),
        portal_global_shortcuts: Some(facts.portal_global_shortcuts),
        missing_permissions: missing,
        remediation: (!hints.is_empty()).then(|| hints.join(" ")),
    }
}

/// Builds a [`HostProbeStatus`] for platforms without a native host driver.
pub fn unsupported_host_probe(enabled: bool) -> HostProbeStatus {
    HostProbeStatus {
        enabled,
        supported: false,
        available: false,
        driver: None,
        remediation: Some(
            "computer_host is supported only on macOS (14.0+) and Linux (X11/Wayland).".into(),
        ),
        ..HostProbeStatus::default()
    }
}

/// Formats a structured, actionable tool error when a host preflight probe is
/// not ready (`E_OS_PERMISSION_DENIED` for missing OS permissions/grants,
/// `E_BACKEND_UNAVAILABLE` for unsupported OS/runtime or missing Wayland tap).
pub fn format_preflight_error(status: &HostProbeStatus) -> String {
    let is_permission = status.supported
        && status.missing_permissions.iter().any(|m| {
            matches!(
                m.as_str(),
                "screen_recording" | "accessibility" | "x11_access"
            ) || (status.driver == Some(HostDriver::Macos) && m == "global_input_tap")
        });
    let code = if is_permission {
        ERR_OS_PERMISSION_DENIED
    } else {
        ERR_BACKEND_UNAVAILABLE
    };
    let remediation = status
        .remediation
        .as_deref()
        .unwrap_or("Run `imp plugin setup computer` to inspect host readiness.");
    let detail = json!({
        "ok": false,
        "code": code,
        "driver": status.driver.map(HostDriver::as_str),
        "screen_recording": status.screen_recording,
        "accessibility": status.accessibility,
        "global_input_tap": status.global_input_tap,
        "missing": status.missing_permissions,
        "remediation": remediation,
    });
    format!("{POLICY_BLOCKED_PREFIX} {code}: {remediation} {detail}")
}
