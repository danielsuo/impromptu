//! Physical human-input contention detection, `Mod+Period` kill-switch handling,
//! emergency stop/revoke signaling, and `actually_sent` synthetic input tracking.
//!
//! Never records or echoes human keystroke characters or keycodes in
//! [`YieldEvent`] messages so physical user typing (including passwords) stays
//! strictly out of logs, traces, and model context.

use crate::backend::{KeyModifier, MouseButton};
use crate::coords::LogicalPoint;
use impromptu_core::lock_or_recover;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// Default physical pointer displacement (logical px) that yields immediately.
pub const DEFAULT_YIELD_POINTER_DELTA_PX: f64 = 12.0;
/// Minimum configurable physical pointer yield threshold (logical px).
pub const MIN_YIELD_POINTER_DELTA_PX: f64 = 1.0;
/// Maximum configurable physical pointer yield threshold (logical px).
pub const MAX_YIELD_POINTER_DELTA_PX: f64 = 256.0;

/// Structured reason why a `host` session yielded or stopped driving:
/// `pointer_motion`, `pointer_button`, `key_press`, `kill_switch`,
/// `emergency_stop`, `portal_closed`, `input_tap_lost`, `idle_timeout`,
/// or `revoked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum YieldReason {
    PointerMotion,
    PointerButton,
    KeyPress,
    KillSwitch,
    EmergencyStop,
    PortalClosed,
    InputTapLost,
    IdleTimeout,
    Revoked,
}

impl YieldReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PointerMotion => "pointer_motion",
            Self::PointerButton => "pointer_button",
            Self::KeyPress => "key_press",
            Self::KillSwitch => "kill_switch",
            Self::EmergencyStop => "emergency_stop",
            Self::PortalClosed => "portal_closed",
            Self::InputTapLost => "input_tap_lost",
            Self::IdleTimeout => "idle_timeout",
            Self::Revoked => "revoked",
        }
    }

    /// Returns `true` when the session cannot be resumed after this yield.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::PortalClosed | Self::Revoked)
    }
}

/// Sanitized, secret-free record of a host yield or revocation event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct YieldEvent {
    pub reason: YieldReason,
    pub detail: String,
}

/// Passive HID observation forwarded from a native OS listener (`CGEventTap`,
/// `XInput2` raw events, portal lifecycle, or a hermetic fake host driver).
#[derive(Debug, Clone, PartialEq)]
pub enum HidEvent {
    /// Absolute pointer position in global logical points.
    PointerMotion {
        x: f64,
        y: f64,
        user_data: Option<i64>,
        is_synthetic_device: bool,
    },
    /// Relative pointer delta in logical points (e.g. `XI_RawMotion`).
    PointerDelta {
        dx: f64,
        dy: f64,
        user_data: Option<i64>,
        is_synthetic_device: bool,
    },
    /// Pointer button press or release (never records button payload other than source).
    PointerButton {
        user_data: Option<i64>,
        is_synthetic_device: bool,
    },
    /// Keyboard press (never carries the pressed key/character, only whether it
    /// matched the `Mod+Period` kill switch).
    KeyPress {
        is_kill_switch: bool,
        user_data: Option<i64>,
        is_synthetic_device: bool,
    },
    /// Explicit global `Mod+Period` or portal `GlobalShortcuts` kill switch.
    KillSwitch,
    /// RemoteDesktop / ScreenCast portal session closed by the compositor/user.
    PortalClosed,
    /// Passive global input tap disconnected or was disabled while active.
    InputTapLost { detail: String },
}

/// Returns `true` when `(modifiers, key)` matches the OS `Mod+Period` kill
/// switch (`Cmd+.` on macOS, `Ctrl+.` on Linux).
pub fn is_kill_switch_chord(modifiers: &[KeyModifier], key: &str, is_macos: bool) -> bool {
    let k = key.trim();
    if !(k == "." || k.eq_ignore_ascii_case("period")) {
        return false;
    }
    let primary = if is_macos {
        KeyModifier::Meta
    } else {
        KeyModifier::Control
    };
    modifiers.contains(&primary)
        && !modifiers.contains(&KeyModifier::Alt)
        && !modifiers.contains(&KeyModifier::Shift)
}

/// Generates a non-zero 64-bit per-session synthetic-event tag from the
/// existing CSPRNG nonce generator (for `kCGEventSourceUserData`).
pub fn generate_synthetic_tag() -> Result<i64, String> {
    for _ in 0..8 {
        let nonce = crate::framing::generate_nonce();
        let bytes = hex::decode(&nonce)
            .map_err(|e| format!("decode CSPRNG synthetic-event tag: {e}"))?;
        if bytes.len() >= 8 {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(&bytes[..8]);
            let val = i64::from_le_bytes(raw);
            if val != 0 {
                return Ok(val);
            }
        }
    }
    Err("failed to generate non-zero synthetic-event tag".into())
}

struct ContentionState {
    synthetic_tag: i64,
    pointer_threshold_px: f64,
    anchor: Option<LogicalPoint>,
    accum_dx: f64,
    accum_dy: f64,
    yielded: Option<YieldEvent>,
    revoked: bool,
    active_cancel: CancellationToken,
}

/// Thread-safe physical-input contention detector and emergency-stop signal.
#[derive(Clone)]
pub struct ContentionMonitor {
    inner: Arc<Mutex<ContentionState>>,
}

impl std::fmt::Debug for ContentionMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = lock_or_recover(&self.inner);
        f.debug_struct("ContentionMonitor")
            .field("pointer_threshold_px", &st.pointer_threshold_px)
            .field("yielded", &st.yielded)
            .field("revoked", &st.revoked)
            .finish()
    }
}

impl ContentionMonitor {
    /// Creates a new monitor with a non-zero `synthetic_tag` and validated
    /// pointer displacement threshold in logical pixels.
    pub fn new(synthetic_tag: i64, pointer_threshold_px: f64) -> Result<Self, String> {
        if synthetic_tag == 0 {
            return Err("synthetic_tag must be non-zero".into());
        }
        if !pointer_threshold_px.is_finite()
            || !(MIN_YIELD_POINTER_DELTA_PX..=MAX_YIELD_POINTER_DELTA_PX)
                .contains(&pointer_threshold_px)
        {
            return Err(format!(
                "yield_pointer_delta_px ({pointer_threshold_px}) must be finite in \
                 {MIN_YIELD_POINTER_DELTA_PX}..={MAX_YIELD_POINTER_DELTA_PX}"
            ));
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(ContentionState {
                synthetic_tag,
                pointer_threshold_px,
                anchor: None,
                accum_dx: 0.0,
                accum_dy: 0.0,
                yielded: None,
                revoked: false,
                active_cancel: CancellationToken::new(),
            })),
        })
    }

    /// Creates a new monitor with a fresh CSPRNG synthetic tag.
    pub fn with_random_tag(pointer_threshold_px: f64) -> Result<Self, String> {
        Self::new(generate_synthetic_tag()?, pointer_threshold_px)
    }

    /// Returns the unique non-zero per-session `kCGEventSourceUserData` cookie.
    pub fn synthetic_tag(&self) -> i64 {
        lock_or_recover(&self.inner).synthetic_tag
    }

    /// Returns the configured pointer yield threshold in logical pixels.
    pub fn pointer_threshold_px(&self) -> f64 {
        lock_or_recover(&self.inner).pointer_threshold_px
    }

    /// Updates the pointer yield threshold after a hot `config/reload`.
    pub fn set_pointer_threshold_px(&self, threshold: f64) -> Result<(), String> {
        if !threshold.is_finite()
            || !(MIN_YIELD_POINTER_DELTA_PX..=MAX_YIELD_POINTER_DELTA_PX).contains(&threshold)
        {
            return Err(format!(
                "yield_pointer_delta_px ({threshold}) must be finite in \
                 {MIN_YIELD_POINTER_DELTA_PX}..={MAX_YIELD_POINTER_DELTA_PX}"
            ));
        }
        lock_or_recover(&self.inner).pointer_threshold_px = threshold;
        Ok(())
    }

    /// Returns a token cancelled immediately when contention, kill switch,
    /// emergency stop, or revocation occurs.
    pub fn active_token(&self) -> CancellationToken {
        lock_or_recover(&self.inner).active_cancel.clone()
    }

    /// Returns the currently latched yield event, if any.
    pub fn yielded(&self) -> Option<YieldEvent> {
        lock_or_recover(&self.inner).yielded.clone()
    }

    /// Returns `true` when the session has been permanently revoked.
    pub fn is_revoked(&self) -> bool {
        lock_or_recover(&self.inner).revoked
    }

    /// Seeds the initial physical pointer anchor without altering yield state.
    pub fn seed_pointer_anchor(&self, pt: LogicalPoint) {
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return;
        }
        let mut st = lock_or_recover(&self.inner);
        st.anchor = Some(pt);
        st.accum_dx = 0.0;
        st.accum_dy = 0.0;
    }

    /// Records an agent-injected synthetic pointer target so expected cursor
    /// placement does not trigger a false-positive yield.
    pub fn record_synthetic_pointer(&self, pt: LogicalPoint) {
        self.seed_pointer_anchor(pt);
    }

    /// Processes a passive HID event and returns `Some(YieldEvent)` when the
    /// session is yielded (cancelling `active_token()` immediately).
    pub fn observe(&self, event: HidEvent) -> Option<YieldEvent> {
        let mut st = lock_or_recover(&self.inner);
        if let Some(existing) = &st.yielded {
            if matches!(event, HidEvent::PortalClosed) && !st.revoked {
                let ev = YieldEvent {
                    reason: YieldReason::PortalClosed,
                    detail: "host desktop portal session was closed".into(),
                };
                return Some(latch_yield(&mut st, ev, true));
            }
            let is_kill = matches!(event, HidEvent::KillSwitch)
                || matches!(
                    event,
                    HidEvent::KeyPress {
                        is_kill_switch: true,
                        user_data,
                        is_synthetic_device: false,
                    } if user_data != Some(st.synthetic_tag)
                );
            if is_kill && !st.revoked && existing.reason == YieldReason::KeyPress {
                let ev = YieldEvent {
                    reason: YieldReason::KillSwitch,
                    detail: "global Mod+Period kill switch triggered".into(),
                };
                return Some(latch_yield(&mut st, ev, false));
            }
            return Some(existing.clone());
        }
        let tag = st.synthetic_tag;
        let is_syn = |ud: Option<i64>, dev: bool| dev || ud == Some(tag);
        match event {
            HidEvent::PointerMotion {
                x,
                y,
                user_data,
                is_synthetic_device,
            } => {
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                if is_syn(user_data, is_synthetic_device) {
                    st.anchor = Some(LogicalPoint { x, y });
                    st.accum_dx = 0.0;
                    st.accum_dy = 0.0;
                    return None;
                }
                let Some(anchor) = st.anchor else {
                    st.anchor = Some(LogicalPoint { x, y });
                    return None;
                };
                let dist = (x - anchor.x).hypot(y - anchor.y);
                if dist >= st.pointer_threshold_px {
                    let ev = YieldEvent {
                        reason: YieldReason::PointerMotion,
                        detail: format!(
                            "physical pointer moved {dist:.1} px (threshold {:.1} px)",
                            st.pointer_threshold_px
                        ),
                    };
                    Some(latch_yield(&mut st, ev, false))
                } else {
                    None
                }
            }
            HidEvent::PointerDelta {
                dx,
                dy,
                user_data,
                is_synthetic_device,
            } => {
                if !dx.is_finite() || !dy.is_finite() || is_syn(user_data, is_synthetic_device) {
                    return None;
                }
                st.accum_dx += dx;
                st.accum_dy += dy;
                let dist = st.accum_dx.hypot(st.accum_dy);
                if dist >= st.pointer_threshold_px {
                    let ev = YieldEvent {
                        reason: YieldReason::PointerMotion,
                        detail: format!(
                            "physical pointer delta {dist:.1} px (threshold {:.1} px)",
                            st.pointer_threshold_px
                        ),
                    };
                    Some(latch_yield(&mut st, ev, false))
                } else {
                    None
                }
            }
            HidEvent::PointerButton {
                user_data,
                is_synthetic_device,
            } => {
                if is_syn(user_data, is_synthetic_device) {
                    return None;
                }
                let ev = YieldEvent {
                    reason: YieldReason::PointerButton,
                    detail: "physical pointer button activity detected".into(),
                };
                Some(latch_yield(&mut st, ev, false))
            }
            HidEvent::KeyPress {
                is_kill_switch,
                user_data,
                is_synthetic_device,
            } => {
                if is_syn(user_data, is_synthetic_device) {
                    return None;
                }
                let ev = if is_kill_switch {
                    YieldEvent {
                        reason: YieldReason::KillSwitch,
                        detail: "global Mod+Period kill switch triggered".into(),
                    }
                } else {
                    YieldEvent {
                        reason: YieldReason::KeyPress,
                        detail: "physical key press detected".into(),
                    }
                };
                Some(latch_yield(&mut st, ev, false))
            }
            HidEvent::KillSwitch => {
                let ev = YieldEvent {
                    reason: YieldReason::KillSwitch,
                    detail: "global Mod+Period kill switch triggered".into(),
                };
                Some(latch_yield(&mut st, ev, false))
            }
            HidEvent::PortalClosed => {
                let ev = YieldEvent {
                    reason: YieldReason::PortalClosed,
                    detail: "host desktop portal session was closed".into(),
                };
                Some(latch_yield(&mut st, ev, true))
            }
            HidEvent::InputTapLost { detail } => {
                let ev = YieldEvent {
                    reason: YieldReason::InputTapLost,
                    detail: sanitize_reason(&detail, "global input monitor disconnected"),
                };
                Some(latch_yield(&mut st, ev, false))
            }
        }
    }

    /// Triggers an immediate resumable emergency stop (e.g. `computer/host_stop`
    /// or `Mod+Period` relayed from Workbench).
    pub fn trigger_emergency_stop(&self, reason: &str) -> YieldEvent {
        let mut st = lock_or_recover(&self.inner);
        if st.revoked {
            if let Some(existing) = &st.yielded {
                return existing.clone();
            }
        }
        let ev = YieldEvent {
            reason: YieldReason::EmergencyStop,
            detail: sanitize_reason(reason, "emergency stop requested"),
        };
        latch_yield(&mut st, ev, false)
    }

    /// Permanently revokes the host session (cannot be rearmed by `Resume`).
    pub fn revoke(&self, reason: &str) -> YieldEvent {
        let mut st = lock_or_recover(&self.inner);
        let ev = YieldEvent {
            reason: YieldReason::Revoked,
            detail: sanitize_reason(reason, "host session revoked"),
        };
        latch_yield(&mut st, ev, true)
    }

    /// Clears a non-terminal yield after an explicit human `Resume` and installs
    /// a fresh cancellation token.
    pub fn rearm(&self) -> Result<(), String> {
        let mut st = lock_or_recover(&self.inner);
        if st.revoked {
            return Err("host session is permanently revoked and cannot be resumed".into());
        }
        st.yielded = None;
        st.anchor = None;
        st.accum_dx = 0.0;
        st.accum_dy = 0.0;
        st.active_cancel = CancellationToken::new();
        Ok(())
    }
}

fn latch_yield(st: &mut ContentionState, ev: YieldEvent, terminal: bool) -> YieldEvent {
    st.yielded = Some(ev.clone());
    if terminal {
        st.revoked = true;
    }
    st.active_cancel.cancel();
    ev
}

fn sanitize_reason(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Ordered release operation drained from [`SyntheticInputLedger`].
#[derive(Debug, Clone, PartialEq)]
pub enum PendingRelease {
    Key {
        key: String,
        modifiers: Vec<KeyModifier>,
    },
    Button {
        point: LogicalPoint,
        button: MouseButton,
        modifiers: Vec<KeyModifier>,
    },
    Modifier {
        modifier: KeyModifier,
        remaining: Vec<KeyModifier>,
    },
}

/// Tracks strictly the synthetic inputs that were actually dispatched to the OS
/// host driver (after focus/scope and contention guards passed).
///
/// This prevents two opposite hazards:
/// - **Zero stuck inputs:** if focus shifts or a human moves the mouse after a
///   synthetic `down`, `has_button`/`has_key`/`pending_lifo` authorize
///   releasing that exact held input without re-blocking on focus or yield, and
///   `take_button_up`/`take_key_up` remove it only after release succeeds.
/// - **Zero spurious releases on denied apps:** if a focus-steal rejects a
///   `down` before dispatch, the caller's cleanup `up` is a safe no-op instead
///   of injecting an event into the disallowed app.
#[derive(Debug, Default, Clone)]
pub struct SyntheticInputLedger {
    buttons: Vec<MouseButton>,
    modifiers: Vec<KeyModifier>,
    keys: Vec<String>,
    last_point: Option<LogicalPoint>,
}

impl SyntheticInputLedger {
    pub fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.modifiers.is_empty() && self.keys.is_empty()
    }

    pub fn set_point(&mut self, pt: LogicalPoint) {
        self.last_point = Some(pt);
    }

    pub fn last_point(&self) -> LogicalPoint {
        self.last_point.unwrap_or(LogicalPoint { x: 0.0, y: 0.0 })
    }

    pub fn record_button_down(&mut self, button: MouseButton, pt: LogicalPoint) {
        self.last_point = Some(pt);
        if !self.buttons.contains(&button) {
            self.buttons.push(button);
        }
    }

    pub fn modifiers(&self) -> &[KeyModifier] {
        &self.modifiers
    }

    pub fn has_button(&self, button: MouseButton) -> bool {
        self.buttons.contains(&button)
    }

    /// Returns `true` (and removes `button`) iff a synthetic `down` was recorded.
    pub fn take_button_up(&mut self, button: MouseButton) -> bool {
        let before = self.buttons.len();
        self.buttons.retain(|b| *b != button);
        self.buttons.len() != before
    }

    pub fn record_key_down(&mut self, key: &str) {
        if let Some(m) = KeyModifier::parse(key) {
            if !self.modifiers.contains(&m) {
                self.modifiers.push(m);
            }
        } else if !self.keys.iter().any(|k| k == key) {
            self.keys.push(key.to_string());
        }
    }

    pub fn has_key(&self, key: &str) -> bool {
        if let Some(m) = KeyModifier::parse(key) {
            self.modifiers.contains(&m)
        } else {
            self.keys.iter().any(|k| k == key)
        }
    }

    /// Returns `true` (and removes `key`) iff a synthetic `down` was recorded.
    pub fn take_key_up(&mut self, key: &str) -> bool {
        if let Some(m) = KeyModifier::parse(key) {
            let before = self.modifiers.len();
            self.modifiers.retain(|x| *x != m);
            self.modifiers.len() != before
        } else {
            let before = self.keys.len();
            self.keys.retain(|k| k != key);
            self.keys.len() != before
        }
    }

    /// Snapshots all held synthetic inputs in LIFO order without clearing them:
    /// keys, then buttons, then modifiers (matching
    /// [`crate::backend::HeldInputTracker::release_all`]). Callers remove each
    /// entry only after the OS release succeeds so cancelled, timed-out, or
    /// failed releases remain retryable.
    pub fn pending_lifo(&self) -> Vec<PendingRelease> {
        let mut ops =
            Vec::with_capacity(self.keys.len() + self.buttons.len() + self.modifiers.len());
        let pt = self.last_point();
        for key in self.keys.iter().rev() {
            ops.push(PendingRelease::Key {
                key: key.clone(),
                modifiers: self.modifiers.clone(),
            });
        }
        for &button in self.buttons.iter().rev() {
            ops.push(PendingRelease::Button {
                point: pt,
                button,
                modifiers: self.modifiers.clone(),
            });
        }
        for (idx, &modifier) in self.modifiers.iter().enumerate().rev() {
            ops.push(PendingRelease::Modifier {
                modifier,
                remaining: self.modifiers[..idx].to_vec(),
            });
        }
        ops
    }
}
