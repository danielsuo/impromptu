//! Minimal, bounded, 100%-safe async X11 core + `XTEST` protocol client.
//!
//! Speaks only the small subset of X11 required by `DisplayBackend` and
//! `WindowBackend` (connection setup with `MIT-MAGIC-COOKIE-1`,
//! `QueryExtension`, `XTestGetVersion`, `XTestFakeInput`, `GetGeometry`,
//! `GetImage` `ZPixmap`, `GetKeyboardMapping`, `ChangeKeyboardMapping`,
//! `QueryPointer`, `QueryKeymap`, `GetInputFocus`, `SetInputFocus`,
//! `ConfigureWindow`, `SendEvent`, `QueryTree`, `GetWindowAttributes`,
//! `InternAtom`, and `GetProperty`) over any `AsyncRead + AsyncWrite` stream.
//! Zero `unsafe`, zero `xdotool` shell-outs, and strict reply-size ceilings.

use crate::backend::{KeyModifier, MouseButton, TargetInfo, WindowInfo};
use crate::coords::{DisplayGeometry, LogicalPoint, MAX_DISPLAY_DIM};
use crate::desktop::isolation::XauthCookie;
use crate::desktop::keys::{
    char_to_keysym, key_to_keysym, mouse_button_to_x11, scroll_delta_to_steps, ResolvedKeycode,
    X11Keymap, X11_BUTTON_SCROLL_DOWN, X11_BUTTON_SCROLL_LEFT, X11_BUTTON_SCROLL_RIGHT,
    X11_BUTTON_SCROLL_UP,
};
use crate::framing::{sanitize_untrusted_text, truncate_utf8};
use crate::imaging::{MAX_CAPTURE_PIXELS, MAX_DECODE_ALLOC_BYTES};
use async_trait::async_trait;
use image::RgbaImage;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

// X11 core request opcodes (Xproto.h).
const OP_GET_WINDOW_ATTRIBUTES: u8 = 3;
const OP_CONFIGURE_WINDOW: u8 = 12;
const OP_GET_GEOMETRY: u8 = 14;
const OP_QUERY_TREE: u8 = 15;
const OP_INTERN_ATOM: u8 = 16;
#[cfg(target_os = "linux")]
const OP_GET_ATOM_NAME: u8 = 17;
const OP_GET_PROPERTY: u8 = 20;
const OP_SEND_EVENT: u8 = 25;
const OP_QUERY_POINTER: u8 = 38;
const OP_TRANSLATE_COORDS: u8 = 40;
const OP_SET_INPUT_FOCUS: u8 = 42;
const OP_GET_INPUT_FOCUS: u8 = 43;
const OP_QUERY_KEYMAP: u8 = 44;
const OP_GET_IMAGE: u8 = 73;
const OP_QUERY_EXTENSION: u8 = 98;
const OP_CHANGE_KEYBOARD_MAPPING: u8 = 100;
const OP_GET_KEYBOARD_MAPPING: u8 = 101;

// XTEST minor opcodes (xtestproto.h).
const XTEST_GET_VERSION: u8 = 0;
const XTEST_FAKE_INPUT: u8 = 2;

// X11 event & protocol constants (X.h / Xatom.h).
pub const X11_EV_KEY_PRESS: u8 = 2;
pub const X11_EV_KEY_RELEASE: u8 = 3;
pub const X11_EV_BUTTON_PRESS: u8 = 4;
pub const X11_EV_BUTTON_RELEASE: u8 = 5;
pub const X11_EV_MOTION_NOTIFY: u8 = 6;
const X11_EV_CLIENT_MESSAGE: u8 = 33;
const X11_EV_GENERIC: u8 = 35;

const Z_PIXMAP: u8 = 2;
const IS_VIEWABLE: u8 = 2;
const REVERT_TO_POINTER_ROOT: u8 = 1;
const CW_STACK_MODE: u16 = 1 << 6;
const STACK_ABOVE: u32 = 0;
const SUBSTRUCTURE_NOTIFY_MASK: u32 = 1 << 19;
const SUBSTRUCTURE_REDIRECT_MASK: u32 = 1 << 20;
const VISUAL_TRUE_COLOR: u8 = 4;
const VISUAL_DIRECT_COLOR: u8 = 5;

const XA_WM_NAME: u32 = 39;
const XA_WM_CLASS: u32 = 67;

const MAX_SMALL_REPLY_BYTES: usize = 256 * 1024;
const MAX_EVENT_EXTRA_BYTES: usize = 64 * 1024;
const MAX_SKIPPED_EVENTS: usize = 4_096;
const MAX_WINDOWS: usize = 128;
const MAX_PROP_LONGS: u32 = 256;
const MAX_TITLE_BYTES: usize = 200;
const MAX_SETTLE_HASH_PIXELS: u64 = 4 * 1024 * 1024;
const SETTLE_POLL_INTERVAL: Duration = Duration::from_millis(40);
const CLEANUP_IO_TIMEOUT: Duration = Duration::from_millis(500);

/// Async byte stream used by [`X11Connection`].
pub trait AsyncByteStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncByteStream for T {}

/// Reconnectable stream factory so [`X11Driver`] can recover a fresh connection
/// (e.g. to release held inputs) after a cancelled or timed-out read poisons
/// the previous stream.
#[async_trait]
pub trait X11Connector: Send + Sync {
    async fn connect(&self, cancel: &CancellationToken) -> Result<Box<dyn AsyncByteStream>, String>;
}

/// Pixel format and screen-0 metadata parsed from the X11 connection setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X11ScreenInfo {
    pub root: u32,
    pub width: u16,
    pub height: u16,
    pub root_depth: u8,
    pub bits_per_pixel: u8,
    pub scanline_pad: u8,
    pub msb_first: bool,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    pub min_keycode: u8,
    pub max_keycode: u8,
}

/// Pointer position and modifier/button mask returned by `QueryPointer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X11PointerState {
    pub root_x: i16,
    pub root_y: i16,
    pub mask: u16,
}

/// Geometry returned by `GetGeometry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X11Geometry {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub depth: u8,
}

/// Window attributes subset returned by `GetWindowAttributes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X11WindowAttrs {
    pub map_state: u8,
    pub override_redirect: bool,
}

/// Error message returned by [`X11Connection::handshake`] when the server
/// authenticates cleanly but omits the `XTEST` extension.
pub(crate) const ERR_X11_NO_XTEST: &str = "X11 server does not expose required XTEST extension";

/// Active X11 window identity and root-relative geometry inspected by the Linux
/// `computer_host` driver.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct X11FocusSnapshot {
    pub window_id: Option<String>,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    pub title: Option<String>,
    pub bounds: Option<(i32, i32, u32, u32)>,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
struct X11Atoms {
    net_wm_name: u32,
    net_client_list: u32,
    net_active_window: u32,
}

/// Single authenticated X11 + `XTEST` connection.
pub struct X11Connection {
    stream: Box<dyn AsyncByteStream>,
    seq: u16,
    screen: X11ScreenInfo,
    xtest_opcode: u8,
    keymap: X11Keymap,
    atoms: X11Atoms,
    poisoned: bool,
}

impl X11Connection {
    /// Performs the X11 `11.0` handshake, verifies `XTEST`, loads the keyboard
    /// mapping, and interns EWMH atoms (with `only_if_exists = true`).
    pub async fn handshake(
        mut stream: Box<dyn AsyncByteStream>,
        auth: Option<&XauthCookie>,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let screen = run_io(timeout, cancel, async {
            let (name, data): (&[u8], &[u8]) = match auth {
                Some(c) => (c.name().as_bytes(), c.data()),
                None => (&[], &[]),
            };
            let mut req = Zeroizing::new(Vec::with_capacity(
                12 + pad4_len(name.len()) + pad4_len(data.len()),
            ));
            req.push(b'l');
            req.push(0);
            req.extend_from_slice(&11u16.to_le_bytes());
            req.extend_from_slice(&0u16.to_le_bytes());
            req.extend_from_slice(&(name.len() as u16).to_le_bytes());
            req.extend_from_slice(&(data.len() as u16).to_le_bytes());
            req.extend_from_slice(&0u16.to_le_bytes());
            push_padded(&mut req, name);
            push_padded(&mut req, data);
            stream
                .write_all(&req)
                .await
                .map_err(|e| format!("write X11 setup request: {e}"))?;
            stream
                .flush()
                .await
                .map_err(|e| format!("flush X11 setup request: {e}"))?;

            let mut prefix = [0u8; 8];
            stream
                .read_exact(&mut prefix)
                .await
                .map_err(|e| format!("read X11 setup prefix: {e}"))?;
            let extra_bytes = usize::from(u16::from_le_bytes([prefix[6], prefix[7]])) * 4;
            let mut body = vec![0u8; extra_bytes];
            if extra_bytes > 0 {
                stream
                    .read_exact(&mut body)
                    .await
                    .map_err(|e| format!("read X11 setup body: {e}"))?;
            }
            match prefix[0] {
                1 => parse_conn_setup(&body),
                0 => {
                    let rlen = usize::from(prefix[1]).min(body.len());
                    let reason = sanitize_untrusted_text(&String::from_utf8_lossy(&body[..rlen]));
                    Err(format!(
                        "X11 server rejected connection: {}",
                        truncate_utf8(reason.trim(), 200)
                    ))
                }
                2 => Err("X11 server requested unsupported additional authentication".into()),
                other => Err(format!("unexpected X11 setup status byte {other}")),
            }
        })
        .await?;

        let empty_keymap = X11Keymap::new(
            screen.min_keycode,
            screen.max_keycode,
            1,
            vec![0; usize::from(screen.max_keycode - screen.min_keycode) + 1],
        )?;
        let mut conn = Self {
            stream,
            seq: 0,
            screen,
            xtest_opcode: 0,
            keymap: empty_keymap,
            atoms: X11Atoms::default(),
            poisoned: false,
        };

        let xtest_op = conn
            .query_extension("XTEST", timeout, cancel)
            .await?
            .ok_or_else(|| ERR_X11_NO_XTEST.to_string())?;
        conn.xtest_opcode = xtest_op;
        conn.xtest_get_version(timeout, cancel).await?;
        conn.keymap = conn.get_keyboard_mapping(timeout, cancel).await?;
        conn.atoms = X11Atoms {
            net_wm_name: conn
                .intern_atom("_NET_WM_NAME", true, timeout, cancel)
                .await?,
            net_client_list: conn
                .intern_atom("_NET_CLIENT_LIST", true, timeout, cancel)
                .await?,
            net_active_window: conn
                .intern_atom("_NET_ACTIVE_WINDOW", true, timeout, cancel)
                .await?,
        };
        Ok(conn)
    }

    pub fn screen(&self) -> X11ScreenInfo {
        self.screen
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn keymap(&self) -> &X11Keymap {
        &self.keymap
    }

    pub(crate) async fn send_raw(
        &mut self,
        req: &[u8],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<u16, String> {
        if self.poisoned {
            return Err("X11 connection is poisoned".into());
        }
        debug_assert!(req.len() >= 4 && req.len().is_multiple_of(4));
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        // Mark poisoned across the await so dropping this future mid-write
        // (e.g. from an outer timeout) forces a clean reconnect.
        self.poisoned = true;
        let res = run_io(timeout, cancel, async {
            self.stream
                .write_all(req)
                .await
                .map_err(|e| format!("write X11 request: {e}"))?;
            self.stream
                .flush()
                .await
                .map_err(|e| format!("flush X11 request: {e}"))
        })
        .await;
        if res.is_ok() {
            self.poisoned = false;
        }
        res.map(|()| seq)
    }

    async fn read_reply(
        &mut self,
        expected_seq: u16,
        max_extra_bytes: usize,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<([u8; 32], Vec<u8>), String> {
        if self.poisoned {
            return Err("X11 connection is poisoned".into());
        }
        // Mark poisoned across the await so dropping this future mid-read
        // never leaves a half-consumed X11 frame on the stream.
        self.poisoned = true;
        let mut prior_x_err: Option<String> = None;
        type X11Reply = Result<([u8; 32], Vec<u8>), String>;
        let res: Result<X11Reply, String> =
            run_io(timeout, cancel, async {
                let mut skipped = 0usize;
                loop {
                    let mut hdr = [0u8; 32];
                    self.stream
                        .read_exact(&mut hdr)
                        .await
                        .map_err(|e| format!("read X11 packet header: {e}"))?;
                    match hdr[0] {
                        0 => {
                            let code = hdr[1];
                            let seq = u16::from_le_bytes([hdr[2], hdr[3]]);
                            let minor = u16::from_le_bytes([hdr[8], hdr[9]]);
                            let major = hdr[10];
                            let msg = format!(
                                "X11 protocol error code={code} major={major} minor={minor} seq={seq}"
                            );
                            if seq == expected_seq {
                                return Ok(Err(msg));
                            }
                            if prior_x_err.is_none() {
                                prior_x_err = Some(msg);
                            }
                            skipped += 1;
                            if skipped > MAX_SKIPPED_EVENTS {
                                return Err("too many X11 errors while awaiting reply".into());
                            }
                        }
                        1 => {
                            let seq = u16::from_le_bytes([hdr[2], hdr[3]]);
                            let words = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                            let extra_len = (words as usize)
                                .checked_mul(4)
                                .ok_or_else(|| "X11 reply length overflow".to_string())?;
                            if extra_len > max_extra_bytes {
                                return Err(format!(
                                    "X11 reply size {extra_len} exceeds max {max_extra_bytes} bytes"
                                ));
                            }
                            let mut extra = vec![0u8; extra_len];
                            if extra_len > 0 {
                                self.stream
                                    .read_exact(&mut extra)
                                    .await
                                    .map_err(|e| format!("read X11 reply payload: {e}"))?;
                            }
                            if seq == expected_seq {
                                if let Some(err) = prior_x_err.take() {
                                    return Ok(Err(err));
                                }
                                return Ok(Ok((hdr, extra)));
                            }
                            return Err(format!(
                                "unexpected X11 reply sequence {seq} (expected {expected_seq})"
                            ));
                        }
                        ev => {
                            if (ev & 0x7f) == X11_EV_GENERIC {
                                let words = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                                let extra_len = (words as usize).saturating_mul(4);
                                if extra_len > MAX_EVENT_EXTRA_BYTES {
                                    return Err(format!(
                                        "X11 generic event size {extra_len} exceeds max {MAX_EVENT_EXTRA_BYTES}"
                                    ));
                                }
                                if extra_len > 0 {
                                    let mut discard = vec![0u8; extra_len];
                                    self.stream
                                        .read_exact(&mut discard)
                                        .await
                                        .map_err(|e| format!("drain X11 generic event: {e}"))?;
                                }
                            }
                            skipped += 1;
                            if skipped > MAX_SKIPPED_EVENTS {
                                return Err("too many X11 events while awaiting reply".into());
                            }
                        }
                    }
                }
            })
            .await;

        match res {
            Ok(inner) => {
                self.poisoned = false;
                inner
            }
            Err(io_err) => Err(io_err),
        }
    }

    pub(crate) async fn roundtrip(
        &mut self,
        req: &[u8],
        max_extra_bytes: usize,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<([u8; 32], Vec<u8>), String> {
        let seq = self.send_raw(req, timeout, cancel).await?;
        self.read_reply(seq, max_extra_bytes, timeout, cancel).await
    }

    /// Reads the next X11 event/packet (including bounded `GenericEvent`
    /// trailing payload) on a dedicated passive listener connection.
    #[cfg(target_os = "linux")]
    pub(crate) async fn read_event(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<([u8; 32], Vec<u8>), String> {
        if self.poisoned {
            return Err("X11 connection is poisoned".into());
        }
        self.poisoned = true;
        let res: Result<([u8; 32], Vec<u8>), String> = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("X11 event read cancelled".into()),
            r = async {
                let mut hdr = [0u8; 32];
                self.stream
                    .read_exact(&mut hdr)
                    .await
                    .map_err(|e| format!("read X11 event header: {e}"))?;
                let has_extra = hdr[0] == 1 || (hdr[0] & 0x7f) == X11_EV_GENERIC;
                let mut extra = Vec::new();
                if has_extra {
                    let words = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                    let extra_len = (words as usize)
                        .checked_mul(4)
                        .ok_or_else(|| "X11 event length overflow".to_string())?;
                    if extra_len > MAX_EVENT_EXTRA_BYTES {
                        return Err(format!(
                            "X11 event size {extra_len} exceeds max {MAX_EVENT_EXTRA_BYTES}"
                        ));
                    }
                    if extra_len > 0 {
                        extra.resize(extra_len, 0);
                        self.stream
                            .read_exact(&mut extra)
                            .await
                            .map_err(|e| format!("read X11 event payload: {e}"))?;
                    }
                }
                Ok((hdr, extra))
            } => r,
        };
        if res.is_ok() {
            self.poisoned = false;
        }
        res
    }

    pub(crate) async fn query_extension(
        &mut self,
        name: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<u8>, String> {
        let bytes = name.as_bytes();
        let total = 8 + pad4_len(bytes.len());
        let mut req = Vec::with_capacity(total);
        req.push(OP_QUERY_EXTENSION);
        req.push(0);
        req.extend_from_slice(&((total / 4) as u16).to_le_bytes());
        req.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes());
        push_padded(&mut req, bytes);
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        Ok((hdr[8] != 0).then_some(hdr[9]))
    }

    async fn xtest_get_version(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut req = [0u8; 8];
        req[0] = self.xtest_opcode;
        req[1] = XTEST_GET_VERSION;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4] = 2;
        req[6..8].copy_from_slice(&1u16.to_le_bytes());
        let _ = self.roundtrip(&req, 0, timeout, cancel).await?;
        Ok(())
    }

    /// Flushes and waits for all preceding void requests (surfacing any X11
    /// error packets) via `GetInputFocus`.
    pub async fn sync(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<u32, String> {
        self.get_input_focus(timeout, cancel).await
    }

    pub async fn get_input_focus(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<u32, String> {
        let req = [OP_GET_INPUT_FOCUS, 0, 1, 0];
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        Ok(u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]))
    }

    pub async fn query_pointer(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<X11PointerState, String> {
        let req = resource_req(OP_QUERY_POINTER, self.screen.root);
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        Ok(X11PointerState {
            root_x: i16::from_le_bytes([hdr[16], hdr[17]]),
            root_y: i16::from_le_bytes([hdr[18], hdr[19]]),
            mask: u16::from_le_bytes([hdr[24], hdr[25]]),
        })
    }

    pub async fn query_keymap(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<[u8; 32], String> {
        let req = [OP_QUERY_KEYMAP, 0, 1, 0];
        let (hdr, extra) = self.roundtrip(&req, 8, timeout, cancel).await?;
        if extra.len() < 8 {
            return Err("truncated X11 QueryKeymap reply".into());
        }
        let mut map = [0u8; 32];
        map[..24].copy_from_slice(&hdr[8..32]);
        map[24..32].copy_from_slice(&extra[..8]);
        Ok(map)
    }

    pub async fn get_geometry(
        &mut self,
        drawable: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<X11Geometry, String> {
        let req = resource_req(OP_GET_GEOMETRY, drawable);
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        Ok(X11Geometry {
            depth: hdr[1],
            x: i16::from_le_bytes([hdr[12], hdr[13]]),
            y: i16::from_le_bytes([hdr[14], hdr[15]]),
            width: u16::from_le_bytes([hdr[16], hdr[17]]),
            height: u16::from_le_bytes([hdr[18], hdr[19]]),
        })
    }

    async fn translate_coords_to_root(
        &mut self,
        src_window: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(i16, i16), String> {
        let mut req = [0u8; 16];
        req[0] = OP_TRANSLATE_COORDS;
        req[2..4].copy_from_slice(&4u16.to_le_bytes());
        req[4..8].copy_from_slice(&src_window.to_le_bytes());
        req[8..12].copy_from_slice(&self.screen.root.to_le_bytes());
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        if hdr[1] == 0 {
            return Err("X11 TranslateCoordinates returned sameScreen=0".into());
        }
        Ok((
            i16::from_le_bytes([hdr[12], hdr[13]]),
            i16::from_le_bytes([hdr[14], hdr[15]]),
        ))
    }

    async fn get_window_attributes(
        &mut self,
        window: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<X11WindowAttrs, String> {
        let req = resource_req(OP_GET_WINDOW_ATTRIBUTES, window);
        let (hdr, _) = self.roundtrip(&req, 64, timeout, cancel).await?;
        Ok(X11WindowAttrs {
            map_state: hdr[26],
            override_redirect: hdr[27] != 0,
        })
    }

    async fn query_tree(
        &mut self,
        window: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Vec<u32>, String> {
        let req = resource_req(OP_QUERY_TREE, window);
        let (hdr, extra) = self
            .roundtrip(&req, MAX_SMALL_REPLY_BYTES, timeout, cancel)
            .await?;
        let count = usize::from(u16::from_le_bytes([hdr[16], hdr[17]]));
        if extra.len() < count.saturating_mul(4) {
            return Err("truncated X11 QueryTree reply".into());
        }
        Ok((0..count.min(MAX_WINDOWS))
            .map(|i| {
                let o = i * 4;
                u32::from_le_bytes([extra[o], extra[o + 1], extra[o + 2], extra[o + 3]])
            })
            .collect())
    }

    async fn intern_atom(
        &mut self,
        name: &str,
        only_if_exists: bool,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<u32, String> {
        let bytes = name.as_bytes();
        let total = 8 + pad4_len(bytes.len());
        let mut req = Vec::with_capacity(total);
        req.push(OP_INTERN_ATOM);
        req.push(u8::from(only_if_exists));
        req.extend_from_slice(&((total / 4) as u16).to_le_bytes());
        req.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        req.extend_from_slice(&0u16.to_le_bytes());
        push_padded(&mut req, bytes);
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        Ok(u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]))
    }

    #[cfg(target_os = "linux")]
    async fn get_atom_name(
        &mut self,
        atom: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, String> {
        let req = resource_req(OP_GET_ATOM_NAME, atom);
        let (hdr, extra) = self.roundtrip(&req, MAX_SMALL_REPLY_BYTES, timeout, cancel).await?;
        let len = usize::from(u16::from_le_bytes([hdr[8], hdr[9]]));
        if extra.len() < len {
            return Err("truncated X11 GetAtomName reply".into());
        }
        Ok(Some(String::from_utf8_lossy(&extra[..len]).into_owned()))
    }

    #[cfg(target_os = "linux")]
    async fn translate_child(
        &mut self,
        dst_window: u32,
        root_x: i16,
        root_y: i16,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<u32, String> {
        let mut req = [0u8; 16];
        req[0] = OP_TRANSLATE_COORDS;
        req[2..4].copy_from_slice(&4u16.to_le_bytes());
        req[4..8].copy_from_slice(&self.screen.root.to_le_bytes());
        req[8..12].copy_from_slice(&dst_window.to_le_bytes());
        req[12..14].copy_from_slice(&root_x.to_le_bytes());
        req[14..16].copy_from_slice(&root_y.to_le_bytes());
        let (hdr, _) = self.roundtrip(&req, 0, timeout, cancel).await?;
        if hdr[1] == 0 {
            return Err("X11 TranslateCoordinates returned sameScreen=0".into());
        }
        Ok(u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]))
    }

    async fn get_property(
        &mut self,
        window: u32,
        property: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<(u8, Vec<u8>)>, String> {
        if property == 0 {
            return Ok(None);
        }
        let mut req = [0u8; 24];
        req[0] = OP_GET_PROPERTY;
        req[1] = 0;
        req[2..4].copy_from_slice(&6u16.to_le_bytes());
        req[4..8].copy_from_slice(&window.to_le_bytes());
        req[8..12].copy_from_slice(&property.to_le_bytes());
        req[12..16].copy_from_slice(&0u32.to_le_bytes()); // AnyPropertyType
        req[16..20].copy_from_slice(&0u32.to_le_bytes());
        req[20..24].copy_from_slice(&MAX_PROP_LONGS.to_le_bytes());
        let (hdr, extra) = self
            .roundtrip(&req, MAX_SMALL_REPLY_BYTES, timeout, cancel)
            .await?;
        let format = hdr[1];
        let prop_type = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        if prop_type == 0 || format == 0 {
            return Ok(None);
        }
        let unit = match format {
            8 => 1usize,
            16 => 2usize,
            32 => 4usize,
            _ => return Err(format!("invalid X11 property format {format}")),
        };
        let n_items = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]) as usize;
        let byte_len = n_items
            .checked_mul(unit)
            .filter(|&n| n <= extra.len())
            .ok_or_else(|| "truncated X11 GetProperty reply".to_string())?;
        Ok(Some((format, extra[..byte_len].to_vec())))
    }

    async fn get_keyboard_mapping(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<X11Keymap, String> {
        let count = self.screen.max_keycode - self.screen.min_keycode + 1;
        let mut req = [0u8; 8];
        req[0] = OP_GET_KEYBOARD_MAPPING;
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4] = self.screen.min_keycode;
        req[5] = count;
        let (hdr, extra) = self
            .roundtrip(&req, MAX_SMALL_REPLY_BYTES, timeout, cancel)
            .await?;
        let syms_per_kc = hdr[1];
        let syms = extra
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        X11Keymap::new(
            self.screen.min_keycode,
            self.screen.max_keycode,
            syms_per_kc,
            syms,
        )
    }

    async fn change_keyboard_mapping(
        &mut self,
        keycode: u8,
        keysym: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut req = [0u8; 16];
        req[0] = OP_CHANGE_KEYBOARD_MAPPING;
        req[1] = 1;
        req[2..4].copy_from_slice(&4u16.to_le_bytes());
        req[4] = keycode;
        req[5] = 2;
        req[8..12].copy_from_slice(&keysym.to_le_bytes());
        req[12..16].copy_from_slice(&keysym.to_le_bytes());
        self.send_raw(&req, timeout, cancel).await?;
        self.sync(timeout, cancel).await?;
        Ok(())
    }

    async fn resolve_or_map_keysym(
        &mut self,
        keysym: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(ResolvedKeycode, Option<u8>), String> {
        if let Some(hit) = self.keymap.lookup(keysym) {
            return Ok((hit, None));
        }
        let (kc, remap) = self.keymap.peek_scratch(keysym).ok_or_else(|| {
            format!("no X11 keycode or free scratch slot available for keysym 0x{keysym:x}")
        })?;
        let mut mapped_scratch = None;
        if remap {
            self.change_keyboard_mapping(kc, keysym, timeout, cancel)
                .await?;
            self.keymap.commit_scratch(kc, keysym);
            mapped_scratch = Some(kc);
        }
        Ok((
            ResolvedKeycode {
                keycode: kc,
                needs_shift: false,
            },
            mapped_scratch,
        ))
    }

    async fn restore_scratch_keycodes(&mut self, extra_dirty: &[u8]) {
        let cancel = CancellationToken::new();
        let mut all: std::collections::BTreeSet<u8> =
            self.keymap.dirty_scratch_keycodes().into_iter().collect();
        all.extend(extra_dirty.iter().copied());
        for kc in all {
            if self
                .change_keyboard_mapping(kc, 0, CLEANUP_IO_TIMEOUT, &cancel)
                .await
                .is_err()
            {
                break;
            }
        }
    }

    /// Sends one `XTestFakeInput` request and synchronizes with the server.
    pub async fn fake_input(
        &mut self,
        event: FakeInputEvent,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let req = encode_xtest_fake_input(self.xtest_opcode, event);
        self.send_raw(&req, timeout, cancel).await?;
        self.sync(timeout, cancel).await?;
        Ok(())
    }

    /// Captures the full root window as a decoded [`RgbaImage`] with strict
    /// dimension and allocation bounds.
    pub async fn capture_root(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RgbaImage, String> {
        let (w, h, raw) = self.capture_root_raw(timeout, cancel).await?;
        decode_zpixmap(&raw, w, h, &self.screen)
    }

    /// Captures a sub-rectangle of the root window clamped to live root bounds,
    /// returning `(image, clipped_x, clipped_y, clipped_w, clipped_h)`.
    #[cfg(target_os = "linux")]
    pub(crate) async fn capture_root_rect(
        &mut self,
        rect: (i32, i32, u32, u32),
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(RgbaImage, (i32, i32, u32, u32)), String> {
        let geom = self.get_geometry(self.screen.root, timeout, cancel).await?;
        let rw = i64::from(geom.width);
        let rh = i64::from(geom.height);
        self.screen.width = geom.width;
        self.screen.height = geom.height;
        let x1 = i64::from(rect.0).clamp(0, rw);
        let y1 = i64::from(rect.1).clamp(0, rh);
        let x2 = (i64::from(rect.0) + i64::from(rect.2)).clamp(0, rw);
        let y2 = (i64::from(rect.1) + i64::from(rect.3)).clamp(0, rh);
        if x2 <= x1 || y2 <= y1 {
            return Err("requested X11 capture rectangle is outside root window bounds".into());
        }
        let cx = i16::try_from(x1).map_err(|_| "X11 capture X exceeds i16".to_string())?;
        let cy = i16::try_from(y1).map_err(|_| "X11 capture Y exceeds i16".to_string())?;
        let cw = u16::try_from(x2 - x1).map_err(|_| "X11 capture width exceeds u16".to_string())?;
        let ch = u16::try_from(y2 - y1).map_err(|_| "X11 capture height exceeds u16".to_string())?;
        let raw = self
            .get_root_image_raw(cx, cy, cw, ch, timeout, cancel)
            .await?;
        let img = decode_zpixmap(&raw, u32::from(cw), u32::from(ch), &self.screen)?;
        Ok((img, (i32::from(cx), i32::from(cy), u32::from(cw), u32::from(ch))))
    }

    async fn capture_root_raw(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        let geom = self.get_geometry(self.screen.root, timeout, cancel).await?;
        self.screen.width = geom.width;
        self.screen.height = geom.height;
        let extra = self
            .get_root_image_raw(0, 0, geom.width, geom.height, timeout, cancel)
            .await?;
        Ok((u32::from(geom.width), u32::from(geom.height), extra))
    }

    async fn get_root_image_raw(
        &mut self,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, String> {
        let w = u32::from(width);
        let h = u32::from(height);
        validate_x11_dims(w, h)?;
        let stride = zpixmap_stride(w, self.screen.bits_per_pixel, self.screen.scanline_pad)?;
        let expected = stride
            .checked_mul(h as usize)
            .ok_or_else(|| "X11 GetImage byte size overflow".to_string())?;
        let max_reply = pad4_len(expected);
        if max_reply as u64 > MAX_DECODE_ALLOC_BYTES {
            return Err(format!(
                "X11 GetImage size {max_reply} exceeds max {MAX_DECODE_ALLOC_BYTES} bytes"
            ));
        }

        let mut req = [0u8; 20];
        req[0] = OP_GET_IMAGE;
        req[1] = Z_PIXMAP;
        req[2..4].copy_from_slice(&5u16.to_le_bytes());
        req[4..8].copy_from_slice(&self.screen.root.to_le_bytes());
        req[8..10].copy_from_slice(&x.to_le_bytes());
        req[10..12].copy_from_slice(&y.to_le_bytes());
        req[12..14].copy_from_slice(&width.to_le_bytes());
        req[14..16].copy_from_slice(&height.to_le_bytes());
        req[16..20].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
        let (hdr, extra) = self.roundtrip(&req, max_reply, timeout, cancel).await?;
        if hdr[1] != self.screen.root_depth {
            return Err(format!(
                "X11 GetImage depth {} does not match root depth {}",
                hdr[1], self.screen.root_depth
            ));
        }
        Ok(extra)
    }

    async fn read_window_title(
        &mut self,
        win: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> String {
        for atom in [self.atoms.net_wm_name, XA_WM_NAME] {
            if let Ok(Some((8, bytes))) = self.get_property(win, atom, timeout, cancel).await {
                let first = bytes.split(|&b| b == 0).next().unwrap_or(&bytes);
                let clean = sanitize_untrusted_text(&String::from_utf8_lossy(first));
                let trimmed = truncate_utf8(clean.trim(), MAX_TITLE_BYTES);
                if !trimmed.is_empty() {
                    return trimmed;
                }
            }
        }
        String::new()
    }

    async fn read_window_class_pair(
        &mut self,
        win: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> (Option<String>, Option<String>) {
        let Ok(Some((8, bytes))) = self.get_property(win, XA_WM_CLASS, timeout, cancel).await else {
            return (None, None);
        };
        let clean_part = |raw: &[u8]| {
            let clean = sanitize_untrusted_text(&String::from_utf8_lossy(raw));
            let trimmed = truncate_utf8(clean.trim(), MAX_TITLE_BYTES);
            (!trimmed.is_empty()).then_some(trimmed)
        };
        let parts: Vec<&[u8]> = bytes.split(|&b| b == 0).filter(|p| !p.is_empty()).collect();
        let instance = parts.first().copied().and_then(clean_part);
        let class = parts.get(1).copied().and_then(clean_part);
        (class.or_else(|| instance.clone()), instance)
    }

    async fn read_window_class(
        &mut self,
        win: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Option<String> {
        self.read_window_class_pair(win, timeout, cancel).await.0
    }

    /// Inspects the truly focused X11 window, reconciling `GetInputFocus` with
    /// `_NET_ACTIVE_WINDOW` so override-redirect dialogs or screen lockers that
    /// take keyboard focus cannot be masked by a stale `_NET_ACTIVE_WINDOW`.
    #[cfg(target_os = "linux")]
    pub(crate) async fn focused_window(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<X11FocusSnapshot, String> {
        self.refresh_ewmh_atoms(timeout, cancel).await;
        let net_active = if self.atoms.net_active_window != 0 {
            self.get_property(self.screen.root, self.atoms.net_active_window, timeout, cancel)
                .await
                .ok()
                .flatten()
                .and_then(|(fmt, b)| {
                    (fmt == 32 && b.len() >= 4)
                        .then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                })
                .filter(|&w| w > 1 && w != self.screen.root)
        } else {
            None
        };
        let raw_focus = self.get_input_focus(timeout, cancel).await?;
        let chosen = if raw_focus > 1 && raw_focus != self.screen.root {
            let mut cur = raw_focus;
            let mut first_classed = None;
            let mut matched_net = false;
            for _ in 0..16 {
                if net_active == Some(cur) {
                    matched_net = true;
                    break;
                }
                if first_classed.is_none()
                    && self.read_window_class(cur, timeout, cancel).await.is_some()
                {
                    first_classed = Some(cur);
                }
                let req = resource_req(OP_QUERY_TREE, cur);
                let Ok((hdr, _)) = self
                    .roundtrip(&req, MAX_SMALL_REPLY_BYTES, timeout, cancel)
                    .await
                else {
                    break;
                };
                let parent = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
                if parent <= 1 || parent == self.screen.root || parent == cur {
                    break;
                }
                cur = parent;
            }
            if matched_net {
                net_active
            } else {
                Some(first_classed.unwrap_or(cur))
            }
        } else {
            // Fail closed on None (0), PointerRoot (1), or root focus instead
            // of trusting a stale _NET_ACTIVE_WINDOW.
            None
        };
        let Some(wid) = chosen else {
            return Ok(X11FocusSnapshot::default());
        };
        Ok(self.snapshot_window(wid, timeout, cancel).await)
    }

    #[cfg(target_os = "linux")]
    async fn snapshot_window(
        &mut self,
        wid: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> X11FocusSnapshot {
        let (app_id, app_name) = self.read_window_class_pair(wid, timeout, cancel).await;
        let title_raw = self.read_window_title(wid, timeout, cancel).await;
        let bounds = match (
            self.get_geometry(wid, timeout, cancel).await,
            self.translate_coords_to_root(wid, timeout, cancel).await,
        ) {
            (Ok(g), Ok((rx, ry))) if g.width > 0 && g.height > 0 => {
                Some((i32::from(rx), i32::from(ry), u32::from(g.width), u32::from(g.height)))
            }
            _ => None,
        };
        let pid = match self.intern_atom("_NET_WM_PID", true, timeout, cancel).await {
            Ok(atom) if atom != 0 => self
                .get_property(wid, atom, timeout, cancel)
                .await
                .ok()
                .flatten()
                .and_then(|(fmt, b)| {
                    (fmt == 32 && b.len() >= 4)
                        .then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                }),
            _ => None,
        };
        X11FocusSnapshot {
            window_id: Some(format_window_id(wid)),
            app_id,
            app_name,
            title: (!title_raw.is_empty()).then_some(title_raw),
            bounds,
            pid,
        }
    }

    /// Hit-tests the topmost mapped X11 window at `(root_x, root_y)` via
    /// `TranslateCoordinates` (honoring stacking order, borders, input/bounding
    /// shapes, and `override_redirect` windows).
    #[cfg(target_os = "linux")]
    pub(crate) async fn window_at_point(
        &mut self,
        root_x: i16,
        root_y: i16,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<X11FocusSnapshot>, String> {
        self.refresh_ewmh_atoms(timeout, cancel).await;
        let mut cur = self
            .translate_child(self.screen.root, root_x, root_y, timeout, cancel)
            .await?;
        if cur == 0 {
            return Ok(None);
        }
        let mut clients = std::collections::BTreeSet::new();
        if self.atoms.net_client_list != 0 {
            if let Ok(Some((32, bytes))) = self
                .get_property(self.screen.root, self.atoms.net_client_list, timeout, cancel)
                .await
            {
                for &chunk in bytes.as_chunks::<4>().0.iter().take(MAX_WINDOWS) {
                    clients.insert(u32::from_le_bytes(chunk));
                }
            }
        }
        let (mut chosen, mut first_classed, mut last) = (None, None, cur);
        for _ in 0..16 {
            if clients.contains(&cur) {
                chosen = Some(cur);
                break;
            }
            if first_classed.is_none()
                && self.read_window_class(cur, timeout, cancel).await.is_some()
            {
                first_classed = Some(cur);
            }
            if self.poisoned {
                return Err("X11 connection failed during window hit-test".into());
            }
            let next = self
                .translate_child(cur, root_x, root_y, timeout, cancel)
                .await?;
            if next == 0 || next == cur {
                break;
            }
            last = next;
            cur = next;
        }
        let snap = self
            .snapshot_window(chosen.or(first_classed).unwrap_or(last), timeout, cancel)
            .await;
        if self.poisoned {
            return Err("X11 connection failed during window hit-test".into());
        }
        Ok(Some(snap))
    }

    async fn refresh_ewmh_atoms(&mut self, timeout: Duration, cancel: &CancellationToken) {
        if self.atoms.net_wm_name == 0 {
            if let Ok(a) = self.intern_atom("_NET_WM_NAME", true, timeout, cancel).await {
                self.atoms.net_wm_name = a;
            }
        }
        if self.atoms.net_client_list == 0 {
            if let Ok(a) = self
                .intern_atom("_NET_CLIENT_LIST", true, timeout, cancel)
                .await
            {
                self.atoms.net_client_list = a;
            }
        }
        if self.atoms.net_active_window == 0 {
            if let Ok(a) = self
                .intern_atom("_NET_ACTIVE_WINDOW", true, timeout, cancel)
                .await
            {
                self.atoms.net_active_window = a;
            }
        }
    }

    async fn active_window_id(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Option<u32>, String> {
        if self.atoms.net_active_window != 0 {
            if let Ok(Some((32, bytes))) = self
                .get_property(
                    self.screen.root,
                    self.atoms.net_active_window,
                    timeout,
                    cancel,
                )
                .await
            {
                if bytes.len() >= 4 {
                    let wid = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                    if wid > 1 && wid != self.screen.root {
                        return Ok(Some(wid));
                    }
                }
            }
        }
        let focus = self.get_input_focus(timeout, cancel).await?;
        Ok((focus > 1 && focus != self.screen.root).then_some(focus))
    }

    pub async fn target_info(
        &mut self,
        display_label: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<TargetInfo, String> {
        let active = self.active_window_id(timeout, cancel).await?;
        let (title, app_id, target_id) = match active {
            Some(wid) => {
                let t = self.read_window_title(wid, timeout, cancel).await;
                let cls = self.read_window_class(wid, timeout, cancel).await;
                (
                    (!t.is_empty()).then_some(t),
                    cls,
                    Some(format_window_id(wid)),
                )
            }
            None => (None, None, None),
        };
        Ok(TargetInfo {
            url: Some(display_label.to_string()),
            title,
            target_id,
            app_id,
            untrusted: true,
        })
    }

    pub async fn list_windows(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Vec<WindowInfo>, String> {
        self.refresh_ewmh_atoms(timeout, cancel).await;
        let active = self.active_window_id(timeout, cancel).await?;
        let mut candidates = Vec::new();
        if self.atoms.net_client_list != 0 {
            if let Ok(Some((32, bytes))) = self
                .get_property(
                    self.screen.root,
                    self.atoms.net_client_list,
                    timeout,
                    cancel,
                )
                .await
            {
                for &chunk in bytes.as_chunks::<4>().0.iter().take(MAX_WINDOWS) {
                    candidates.push(u32::from_le_bytes(chunk));
                }
            }
        }
        if candidates.is_empty() {
            candidates = self.query_tree(self.screen.root, timeout, cancel).await?;
        }

        let mut out = Vec::new();
        for wid in candidates.into_iter().take(MAX_WINDOWS) {
            if wid <= 1 || wid == self.screen.root {
                continue;
            }
            let attrs = match self.get_window_attributes(wid, timeout, cancel).await {
                Ok(a) => a,
                Err(e) if self.poisoned => return Err(e),
                Err(_) => continue,
            };
            if attrs.map_state != IS_VIEWABLE || attrs.override_redirect {
                continue;
            }
            let geom = match self.get_geometry(wid, timeout, cancel).await {
                Ok(g) => g,
                Err(e) if self.poisoned => return Err(e),
                Err(_) => continue,
            };
            let (root_x, root_y) = match self.translate_coords_to_root(wid, timeout, cancel).await {
                Ok(pt) => pt,
                Err(e) if self.poisoned => return Err(e),
                Err(_) => (geom.x, geom.y),
            };
            let title = self.read_window_title(wid, timeout, cancel).await;
            if self.poisoned {
                return Err("X11 connection failed while reading window title".into());
            }
            let app_id = self.read_window_class(wid, timeout, cancel).await;
            if self.poisoned {
                return Err("X11 connection failed while reading window class".into());
            }
            out.push(WindowInfo {
                window_id: format_window_id(wid),
                title,
                app_id,
                x: i32::from(root_x),
                y: i32::from(root_y),
                width: u32::from(geom.width),
                height: u32::from(geom.height),
                focused: active == Some(wid),
            });
        }
        Ok(out)
    }

    pub async fn focus_window(
        &mut self,
        window_id: &str,
        display_label: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<TargetInfo, String> {
        let wid = parse_window_id(window_id)?;
        let attrs = self
            .get_window_attributes(wid, timeout, cancel)
            .await
            .map_err(|e| format!("window '{window_id}' not found: {e}"))?;
        if attrs.map_state != IS_VIEWABLE {
            return Err(format!("window '{window_id}' is not mapped/viewable"));
        }
        self.refresh_ewmh_atoms(timeout, cancel).await;

        // Raise window above siblings (works with or without a window manager).
        let mut cfg_req = [0u8; 16];
        cfg_req[0] = OP_CONFIGURE_WINDOW;
        cfg_req[2..4].copy_from_slice(&4u16.to_le_bytes());
        cfg_req[4..8].copy_from_slice(&wid.to_le_bytes());
        cfg_req[8..10].copy_from_slice(&CW_STACK_MODE.to_le_bytes());
        cfg_req[12..16].copy_from_slice(&STACK_ABOVE.to_le_bytes());
        self.send_raw(&cfg_req, timeout, cancel).await?;

        // Request EWMH activation when a WM advertises `_NET_ACTIVE_WINDOW`.
        if self.atoms.net_active_window != 0 {
            let mut ev_req = [0u8; 44];
            ev_req[0] = OP_SEND_EVENT;
            ev_req[1] = 0;
            ev_req[2..4].copy_from_slice(&11u16.to_le_bytes());
            ev_req[4..8].copy_from_slice(&self.screen.root.to_le_bytes());
            let mask = SUBSTRUCTURE_REDIRECT_MASK | SUBSTRUCTURE_NOTIFY_MASK;
            ev_req[8..12].copy_from_slice(&mask.to_le_bytes());
            ev_req[12] = X11_EV_CLIENT_MESSAGE;
            ev_req[13] = 32; // format
            ev_req[16..20].copy_from_slice(&wid.to_le_bytes());
            ev_req[20..24].copy_from_slice(&self.atoms.net_active_window.to_le_bytes());
            ev_req[24..28].copy_from_slice(&2u32.to_le_bytes()); // pager source
            self.send_raw(&ev_req, timeout, cancel).await?;
        }

        // Directly set input focus (essential on bare Xvfb without a WM).
        let mut focus_req = [0u8; 12];
        focus_req[0] = OP_SET_INPUT_FOCUS;
        focus_req[1] = REVERT_TO_POINTER_ROOT;
        focus_req[2..4].copy_from_slice(&3u16.to_le_bytes());
        focus_req[4..8].copy_from_slice(&wid.to_le_bytes());
        self.send_raw(&focus_req, timeout, cancel).await?;
        self.sync(timeout, cancel).await?;
        self.target_info(display_label, timeout, cancel).await
    }
}

/// Parameters for one `XTestFakeInput` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakeInputEvent {
    pub event_type: u8,
    pub detail: u8,
    pub root: u32,
    pub root_x: i16,
    pub root_y: i16,
}

/// Encodes a 36-byte `xXTestFakeInputReq` (little-endian).
pub fn encode_xtest_fake_input(xtest_opcode: u8, ev: FakeInputEvent) -> [u8; 36] {
    let mut req = [0u8; 36];
    req[0] = xtest_opcode;
    req[1] = XTEST_FAKE_INPUT;
    req[2..4].copy_from_slice(&9u16.to_le_bytes());
    req[4] = ev.event_type;
    req[5] = ev.detail;
    req[12..16].copy_from_slice(&ev.root.to_le_bytes());
    req[24..26].copy_from_slice(&ev.root_x.to_le_bytes());
    req[26..28].copy_from_slice(&ev.root_y.to_le_bytes());
    req
}

/// Formats an X11 window ID as canonical lowercase hex (`0x...`).
pub fn format_window_id(wid: u32) -> String {
    format!("0x{wid:x}")
}

/// Parses a hex (`0x...`) or decimal X11 window ID (rejecting `0` and `1`).
pub fn parse_window_id(raw: &str) -> Result<u32, String> {
    let t = raw.trim();
    let wid = if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16)
    } else {
        t.parse::<u32>()
    }
    .map_err(|_| format!("invalid X11 window_id '{t}' (expected 0x... or integer)"))?;
    if wid <= 1 {
        return Err(format!("invalid X11 window_id '{t}'"));
    }
    Ok(wid)
}

/// Parses the body of a successful X11 connection setup reply (screen 0).
pub fn parse_conn_setup(body: &[u8]) -> Result<X11ScreenInfo, String> {
    if body.len() < 32 {
        return Err("truncated X11 connection setup header".into());
    }
    let vendor_len = usize::from(u16::from_le_bytes([body[16], body[17]]));
    let num_roots = usize::from(body[20]);
    let num_formats = usize::from(body[21]);
    let msb_first = match body[22] {
        0 => false,
        1 => true,
        other => return Err(format!("invalid X11 image byte order {other}")),
    };
    let min_keycode = body[26];
    let max_keycode = body[27];
    if min_keycode < 8 || max_keycode < min_keycode {
        return Err(format!(
            "invalid X11 keycode bounds {min_keycode}..={max_keycode}"
        ));
    }
    if num_roots == 0 {
        return Err("X11 server reported 0 screens".into());
    }

    let mut pos = 32usize
        .checked_add(pad4_len(vendor_len))
        .filter(|&p| p <= body.len())
        .ok_or_else(|| "truncated X11 setup vendor string".to_string())?;

    let fmt_end = pos
        .checked_add(num_formats.saturating_mul(8))
        .filter(|&p| p <= body.len())
        .ok_or_else(|| "truncated X11 setup pixmap formats".to_string())?;
    let mut formats = Vec::with_capacity(num_formats);
    while pos < fmt_end {
        formats.push((body[pos], body[pos + 1], body[pos + 2]));
        pos += 8;
    }

    if pos + 40 > body.len() {
        return Err("truncated X11 setup screen 0".into());
    }
    let s = &body[pos..pos + 40];
    let root = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let width = u16::from_le_bytes([s[20], s[21]]);
    let height = u16::from_le_bytes([s[22], s[23]]);
    let root_visual = u32::from_le_bytes([s[32], s[33], s[34], s[35]]);
    let root_depth = s[38];
    let n_depths = usize::from(s[39]);
    validate_x11_dims(u32::from(width), u32::from(height))?;
    pos += 40;

    let mut masks: Option<(u32, u32, u32)> = None;
    for _ in 0..n_depths {
        if pos + 8 > body.len() {
            return Err("truncated X11 setup depth entry".into());
        }
        let n_visuals = usize::from(u16::from_le_bytes([body[pos + 2], body[pos + 3]]));
        pos += 8;
        for _ in 0..n_visuals {
            if pos + 24 > body.len() {
                return Err("truncated X11 setup visual entry".into());
            }
            let v = &body[pos..pos + 24];
            let vid = u32::from_le_bytes([v[0], v[1], v[2], v[3]]);
            let class = v[4];
            if vid == root_visual {
                if !matches!(class, VISUAL_TRUE_COLOR | VISUAL_DIRECT_COLOR) {
                    return Err(format!(
                        "unsupported X11 root visual class {class} (expected TrueColor/DirectColor)"
                    ));
                }
                let r = u32::from_le_bytes([v[8], v[9], v[10], v[11]]);
                let g = u32::from_le_bytes([v[12], v[13], v[14], v[15]]);
                let b = u32::from_le_bytes([v[16], v[17], v[18], v[19]]);
                if r == 0 || g == 0 || b == 0 {
                    return Err("X11 root visual has zero RGB channel mask".into());
                }
                masks = Some((r, g, b));
            }
            pos += 24;
        }
    }

    let (red_mask, green_mask, blue_mask) =
        masks.ok_or_else(|| format!("X11 root visual 0x{root_visual:x} missing from setup"))?;
    let (_, bits_per_pixel, scanline_pad) = formats
        .into_iter()
        .find(|&(d, _, _)| d == root_depth)
        .ok_or_else(|| format!("X11 pixmap format missing for root depth {root_depth}"))?;
    if !matches!(bits_per_pixel, 16 | 24 | 32) {
        return Err(format!(
            "unsupported X11 bits_per_pixel {bits_per_pixel} (expected 16, 24, or 32)"
        ));
    }
    if !matches!(scanline_pad, 8 | 16 | 32) {
        return Err(format!("unsupported X11 scanline_pad {scanline_pad}"));
    }

    Ok(X11ScreenInfo {
        root,
        width,
        height,
        root_depth,
        bits_per_pixel,
        scanline_pad,
        msb_first,
        red_mask,
        green_mask,
        blue_mask,
        min_keycode,
        max_keycode,
    })
}

/// Decodes a raw X11 `ZPixmap` buffer into an [`RgbaImage`] with strict bounds.
pub fn decode_zpixmap(
    raw: &[u8],
    width: u32,
    height: u32,
    screen: &X11ScreenInfo,
) -> Result<RgbaImage, String> {
    validate_x11_dims(width, height)?;
    let stride = zpixmap_stride(width, screen.bits_per_pixel, screen.scanline_pad)?;
    let needed = stride
        .checked_mul(height as usize)
        .ok_or_else(|| "X11 ZPixmap size overflow".to_string())?;
    if raw.len() < needed {
        return Err(format!(
            "truncated X11 ZPixmap: got {} bytes, expected at least {needed}",
            raw.len()
        ));
    }
    let out_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "RGBA output size overflow".to_string())?;
    if out_len as u64 > MAX_DECODE_ALLOC_BYTES {
        return Err(format!(
            "decoded RGBA size {out_len} exceeds max {MAX_DECODE_ALLOC_BYTES} bytes"
        ));
    }
    let mut rgba = vec![0u8; out_len];

    // Fast path for standard 32-bpp little-endian BGRX (Xvfb default).
    if screen.bits_per_pixel == 32
        && !screen.msb_first
        && screen.red_mask == 0x00ff_0000
        && screen.green_mask == 0x0000_ff00
        && screen.blue_mask == 0x0000_00ff
    {
        let row_bytes = width as usize * 4;
        for y in 0..height as usize {
            let src_row = &raw[y * stride..y * stride + row_bytes];
            let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
            for (s, d) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0)
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
        return RgbaImage::from_raw(width, height, rgba)
            .ok_or_else(|| "construct RgbaImage from ZPixmap failed".to_string());
    }

    let bpp_bytes = usize::from(screen.bits_per_pixel / 8);
    let r_ch = ChannelMask::new(screen.red_mask)?;
    let g_ch = ChannelMask::new(screen.green_mask)?;
    let b_ch = ChannelMask::new(screen.blue_mask)?;
    for y in 0..height as usize {
        let src_row = &raw[y * stride..];
        let dst_row = &mut rgba[y * (width as usize) * 4..];
        for x in 0..width as usize {
            let o = x * bpp_bytes;
            let px = read_pixel(&src_row[o..o + bpp_bytes], screen.msb_first);
            let d = x * 4;
            dst_row[d] = r_ch.extract(px);
            dst_row[d + 1] = g_ch.extract(px);
            dst_row[d + 2] = b_ch.extract(px);
            dst_row[d + 3] = 255;
        }
    }
    RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| "construct RgbaImage from ZPixmap failed".to_string())
}

#[derive(Clone, Copy)]
struct ChannelMask {
    mask: u32,
    shift: u32,
    max: u32,
}

impl ChannelMask {
    fn new(mask: u32) -> Result<Self, String> {
        if mask == 0 {
            return Err("zero X11 RGB channel mask".into());
        }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        Ok(Self { mask, shift, max })
    }

    fn extract(self, px: u32) -> u8 {
        let v = (px & self.mask) >> self.shift;
        if self.max == 255 {
            v as u8
        } else {
            ((u64::from(v) * 255 + u64::from(self.max) / 2) / u64::from(self.max)) as u8
        }
    }
}

fn read_pixel(bytes: &[u8], msb_first: bool) -> u32 {
    match (bytes.len(), msb_first) {
        (2, false) => u32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
        (2, true) => u32::from(u16::from_be_bytes([bytes[0], bytes[1]])),
        (3, false) => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]),
        (3, true) => u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]),
        (4, false) => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        (4, true) => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        _ => 0,
    }
}

fn zpixmap_stride(width: u32, bpp: u8, scanline_pad: u8) -> Result<usize, String> {
    if !matches!(bpp, 16 | 24 | 32) || !matches!(scanline_pad, 8 | 16 | 32) {
        return Err(format!("unsupported ZPixmap format bpp={bpp} pad={scanline_pad}"));
    }
    let bits = u64::from(width).saturating_mul(u64::from(bpp));
    let pad = u64::from(scanline_pad);
    let aligned_bits = bits.div_ceil(pad).saturating_mul(pad);
    usize::try_from(aligned_bits / 8).map_err(|_| "X11 ZPixmap stride overflow".to_string())
}

fn validate_x11_dims(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 || w > MAX_DISPLAY_DIM || h > MAX_DISPLAY_DIM {
        return Err(format!(
            "invalid X11 display dimensions {w}x{h} (expected 1..={MAX_DISPLAY_DIM})"
        ));
    }
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if pixels > MAX_CAPTURE_PIXELS {
        return Err(format!(
            "X11 display pixel count {pixels} exceeds max {MAX_CAPTURE_PIXELS}"
        ));
    }
    Ok(())
}

fn pad4_len(n: usize) -> usize {
    n.div_ceil(4) * 4
}

fn push_padded(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(bytes);
    let pad = (4 - (bytes.len() % 4)) % 4;
    for _ in 0..pad {
        buf.push(0);
    }
}

fn resource_req(opcode: u8, id: u32) -> [u8; 8] {
    let mut req = [0u8; 8];
    req[0] = opcode;
    req[2..4].copy_from_slice(&2u16.to_le_bytes());
    req[4..8].copy_from_slice(&id.to_le_bytes());
    req
}

async fn run_io<T, F>(
    timeout: Duration,
    cancel: &CancellationToken,
    fut: F,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    if cancel.is_cancelled() {
        return Err("X11 operation cancelled".into());
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("X11 operation cancelled".into()),
        res = tokio::time::timeout(timeout, fut) => {
            res.map_err(|_| format!("X11 operation timed out after {} ms", timeout.as_millis()))?
        }
    }
}

/// Computes a [`DisplayGeometry`] matching a screen's physical dimensions.
/// When `explicit_logical` is provided and agrees with `(phys_w, phys_h)` at
/// `scale_factor` within `±1` px, preserves the exact requested logical size
/// for fractional scaling; otherwise derives logical size from
/// `physical / scale_factor` so compositors that ignore the requested size
/// (e.g. `cage` defaulting to `1280x720`) never mis-report logical coordinates.
pub fn geometry_for_physical(
    phys_w: u32,
    phys_h: u32,
    scale_factor: f64,
    explicit_logical: Option<(u32, u32)>,
) -> Result<DisplayGeometry, String> {
    let matches_explicit = explicit_logical.filter(|&(w, h)| {
        let exp_w = (f64::from(w) * scale_factor).round().max(1.0) as i64;
        let exp_h = (f64::from(h) * scale_factor).round().max(1.0) as i64;
        (i64::from(phys_w) - exp_w).abs() <= 1 && (i64::from(phys_h) - exp_h).abs() <= 1
    });
    let (lw, lh) = match matches_explicit {
        Some((w, h)) => (w, h),
        None => {
            let w = (f64::from(phys_w) / scale_factor).round().max(1.0) as u32;
            let h = (f64::from(phys_h) / scale_factor).round().max(1.0) as u32;
            (w, h)
        }
    };
    DisplayGeometry::from_logical(0.0, 0.0, lw, lh, scale_factor)?.with_physical(phys_w, phys_h)
}

#[derive(Clone, Copy)]
struct PressedKey {
    keycode: u8,
    implicit_shift: Option<u8>,
}

struct X11DriverState {
    conn: Option<X11Connection>,
    geometry: DisplayGeometry,
    pressed_keys: BTreeMap<String, PressedKey>,
    transient_keys: Vec<u8>,
    transient_button: Option<u8>,
    dirty_scratch: std::collections::BTreeSet<u8>,
}

/// Reconnect-capable X11 + `XTEST` driver implementing `DesktopTransport`.
pub struct X11Driver {
    connector: ArcConnector,
    auth: Option<XauthCookie>,
    display_label: String,
    scale_factor: f64,
    explicit_logical: Option<(u32, u32)>,
    timeout: Duration,
    state: AsyncMutex<X11DriverState>,
}

type ArcConnector = std::sync::Arc<dyn X11Connector>;

/// Options for opening an [`X11Driver`].
pub struct X11DriverOptions {
    pub connector: ArcConnector,
    pub auth: Option<XauthCookie>,
    pub display_label: String,
    pub scale_factor: f64,
    pub explicit_logical: Option<(u32, u32)>,
    pub timeout: Duration,
}

impl X11Driver {
    pub async fn connect(
        opts: X11DriverOptions,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let stream = opts.connector.connect(cancel).await?;
        let conn =
            X11Connection::handshake(stream, opts.auth.as_ref(), opts.timeout, cancel).await?;
        let scr = conn.screen();
        let geometry = geometry_for_physical(
            u32::from(scr.width),
            u32::from(scr.height),
            opts.scale_factor,
            opts.explicit_logical,
        )?;
        Ok(Self {
            connector: opts.connector,
            auth: opts.auth,
            display_label: opts.display_label,
            scale_factor: opts.scale_factor,
            explicit_logical: opts.explicit_logical,
            timeout: opts.timeout,
            state: AsyncMutex::new(X11DriverState {
                conn: Some(conn),
                geometry,
                pressed_keys: BTreeMap::new(),
                transient_keys: Vec::new(),
                transient_button: None,
                dirty_scratch: std::collections::BTreeSet::new(),
            }),
        })
    }

    async fn ensure_conn<'a>(
        &self,
        st: &'a mut X11DriverState,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<&'a mut X11Connection, String> {
        if st.conn.as_ref().is_some_and(X11Connection::is_poisoned) {
            st.conn = None;
        }
        if st.conn.is_none() {
            let stream = run_io(timeout, cancel, self.connector.connect(cancel)).await?;
            let conn = X11Connection::handshake(stream, self.auth.as_ref(), timeout, cancel).await?;
            st.conn = Some(conn);
        }
        st.conn
            .as_mut()
            .ok_or_else(|| "X11 connection unavailable".to_string())
    }

    async fn move_to_pixel(
        &self,
        st: &mut X11DriverState,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let px = st.geometry.logical_to_physical(point)?;
        let root_x = i16::try_from(px.x).map_err(|_| "X11 pointer X exceeds i16".to_string())?;
        let root_y = i16::try_from(px.y).map_err(|_| "X11 pointer Y exceeds i16".to_string())?;
        let conn = self.ensure_conn(st, self.timeout, cancel).await?;
        let root = conn.screen.root;
        conn.fake_input(
            FakeInputEvent {
                event_type: X11_EV_MOTION_NOTIFY,
                detail: 0,
                root,
                root_x,
                root_y,
            },
            self.timeout,
            cancel,
        )
        .await
    }

    async fn release_keycodes_best_effort(&self, st: &mut X11DriverState, keycodes: &[u8]) {
        let cancel = CancellationToken::new();
        for &kc in keycodes {
            if let Ok(conn) = self.ensure_conn(st, CLEANUP_IO_TIMEOUT, &cancel).await {
                let _ = conn
                    .fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_KEY_RELEASE,
                            detail: kc,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        CLEANUP_IO_TIMEOUT,
                        &cancel,
                    )
                    .await;
            }
        }
    }

    pub async fn geometry(&self) -> Result<DisplayGeometry, String> {
        Ok(self.state.lock().await.geometry)
    }

    pub async fn target_info(&self, cancel: &CancellationToken) -> Result<TargetInfo, String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.target_info(&self.display_label, self.timeout, cancel)
            .await
    }

    pub async fn capture(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(RgbaImage, DisplayGeometry, TargetInfo), String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        let img = conn.capture_root(self.timeout, cancel).await?;
        let target = conn
            .target_info(&self.display_label, self.timeout, cancel)
            .await?;
        let geom = geometry_for_physical(
            img.width(),
            img.height(),
            self.scale_factor,
            self.explicit_logical,
        )?;
        st.geometry = geom;
        Ok((img, geom, target))
    }

    pub async fn pointer_move(
        &self,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().await;
        self.move_to_pixel(&mut st, point, cancel).await
    }

    pub async fn pointer_button(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        pressed: bool,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().await;
        if pressed {
            self.move_to_pixel(&mut st, point, cancel).await?;
        }
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.fake_input(
            FakeInputEvent {
                event_type: if pressed {
                    X11_EV_BUTTON_PRESS
                } else {
                    X11_EV_BUTTON_RELEASE
                },
                detail: mouse_button_to_x11(button),
                root: 0,
                root_x: 0,
                root_y: 0,
            },
            self.timeout,
            cancel,
        )
        .await
    }

    pub async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let steps_x = scroll_delta_to_steps(delta_x)?;
        let steps_y = scroll_delta_to_steps(delta_y)?;
        let mut st = self.state.lock().await;
        self.move_to_pixel(&mut st, point, cancel).await?;
        let axes = [
            (steps_y, X11_BUTTON_SCROLL_UP, X11_BUTTON_SCROLL_DOWN),
            (steps_x, X11_BUTTON_SCROLL_LEFT, X11_BUTTON_SCROLL_RIGHT),
        ];
        for (steps, neg_btn, pos_btn) in axes {
            if steps == 0 {
                continue;
            }
            let btn = if steps < 0 { neg_btn } else { pos_btn };
            for _ in 0..steps.unsigned_abs() {
                st.transient_button = Some(btn);
                let step_res: Result<(), String> = async {
                    {
                        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                        conn.fake_input(
                            FakeInputEvent {
                                event_type: X11_EV_BUTTON_PRESS,
                                detail: btn,
                                root: 0,
                                root_x: 0,
                                root_y: 0,
                            },
                            self.timeout,
                            cancel,
                        )
                        .await?;
                    }
                    let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                    conn.fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_BUTTON_RELEASE,
                            detail: btn,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        self.timeout,
                        cancel,
                    )
                    .await
                }
                .await;
                if let Err(err) = step_res {
                    self.release_transient_locked(&mut st).await;
                    return Err(err);
                }
                st.transient_button = None;
            }
        }
        Ok(())
    }

    pub async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let keysym = key_to_keysym(key)?;
        let mut st = self.state.lock().await;
        let (resolved, shift_kc, mapped_scratch) = {
            let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
            let (r, ms) = conn
                .resolve_or_map_keysym(keysym, self.timeout, cancel)
                .await?;
            let s = if r.needs_shift && !modifiers.contains(&KeyModifier::Shift) {
                conn.keymap.shift_keycode()
            } else {
                None
            };
            (r, s, ms)
        };
        if let Some(kc) = mapped_scratch {
            st.dirty_scratch.insert(kc);
        }
        if resolved.needs_shift && !modifiers.contains(&KeyModifier::Shift) && shift_kc.is_none() {
            return Err(format!("X11 keymap lacks a Shift keycode for key '{key}'"));
        }
        // Record before sending so `key_up` can unwind even if sending fails.
        st.pressed_keys.insert(
            key.to_string(),
            PressedKey {
                keycode: resolved.keycode,
                implicit_shift: shift_kc,
            },
        );
        if let Some(skc) = shift_kc {
            let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
            conn.fake_input(
                FakeInputEvent {
                    event_type: X11_EV_KEY_PRESS,
                    detail: skc,
                    root: 0,
                    root_x: 0,
                    root_y: 0,
                },
                self.timeout,
                cancel,
            )
            .await?;
        }
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.fake_input(
            FakeInputEvent {
                event_type: X11_EV_KEY_PRESS,
                detail: resolved.keycode,
                root: 0,
                root_x: 0,
                root_y: 0,
            },
            self.timeout,
            cancel,
        )
        .await
    }

    pub async fn key_up(&self, key: &str, cancel: &CancellationToken) -> Result<(), String> {
        let mut st = self.state.lock().await;
        let entry = match st.pressed_keys.get(key).copied() {
            Some(p) => p,
            None => {
                let keysym = key_to_keysym(key)?;
                let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                let Some(r) = conn.keymap.lookup(keysym) else {
                    return Ok(());
                };
                PressedKey {
                    keycode: r.keycode,
                    implicit_shift: None,
                }
            }
        };
        let first = {
            let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
            conn.fake_input(
                FakeInputEvent {
                    event_type: X11_EV_KEY_RELEASE,
                    detail: entry.keycode,
                    root: 0,
                    root_x: 0,
                    root_y: 0,
                },
                self.timeout,
                cancel,
            )
            .await
        };
        if let Some(skc) = entry.implicit_shift {
            let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
            let second = conn
                .fake_input(
                    FakeInputEvent {
                        event_type: X11_EV_KEY_RELEASE,
                        detail: skc,
                        root: 0,
                        root_x: 0,
                        root_y: 0,
                    },
                    self.timeout,
                    cancel,
                )
                .await;
            first?;
            second?;
            st.pressed_keys.remove(key);
            return Ok(());
        }
        if first.is_ok() {
            st.pressed_keys.remove(key);
        }
        first
    }

    pub async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        // Validate every character upfront before injecting partial text.
        let mut syms = Vec::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            syms.push(char_to_keysym(ch)?);
        }
        let mut st = self.state.lock().await;
        for sym in syms {
            if cancel.is_cancelled() {
                return Err("X11 text insertion cancelled".into());
            }
            let (resolved, shift_kc, mapped_scratch) = {
                let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                let (r, ms) = conn
                    .resolve_or_map_keysym(sym, self.timeout, cancel)
                    .await?;
                let s = if r.needs_shift {
                    conn.keymap.shift_keycode()
                } else {
                    None
                };
                (r, s, ms)
            };
            if let Some(kc) = mapped_scratch {
                st.dirty_scratch.insert(kc);
            }
            if resolved.needs_shift && shift_kc.is_none() {
                return Err("X11 keymap lacks a Shift keycode for shifted character".into());
            }
            let step_res: Result<(), String> = async {
                if let Some(skc) = shift_kc {
                    st.transient_keys.push(skc);
                    let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                    conn.fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_KEY_PRESS,
                            detail: skc,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        self.timeout,
                        cancel,
                    )
                    .await?;
                }
                st.transient_keys.push(resolved.keycode);
                {
                    let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                    conn.fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_KEY_PRESS,
                            detail: resolved.keycode,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        self.timeout,
                        cancel,
                    )
                    .await?;
                }
                {
                    let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                    conn.fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_KEY_RELEASE,
                            detail: resolved.keycode,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        self.timeout,
                        cancel,
                    )
                    .await?;
                }
                st.transient_keys.pop();
                if let Some(skc) = shift_kc {
                    let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
                    conn.fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_KEY_RELEASE,
                            detail: skc,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        self.timeout,
                        cancel,
                    )
                    .await?;
                    st.transient_keys.pop();
                }
                Ok(())
            }
            .await;
            if let Err(err) = step_res {
                self.release_transient_locked(&mut st).await;
                return Err(err);
            }
        }
        Ok(())
    }

    pub async fn wait_settle(
        &self,
        budget: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        if budget.is_zero() {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + budget;
        let pixels = {
            let st = self.state.lock().await;
            u64::from(st.geometry.physical_width) * u64::from(st.geometry.physical_height)
        };
        if budget < SETTLE_POLL_INTERVAL * 2 || pixels > MAX_SETTLE_HASH_PIXELS {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("settle cancelled".into()),
                _ = tokio::time::sleep_until(deadline) => {}
            }
            let mut st = self.state.lock().await;
            if let Some(conn) = st.conn.as_mut().filter(|c| !c.is_poisoned()) {
                let _ = conn.sync(CLEANUP_IO_TIMEOUT, cancel).await;
            }
            return Ok(());
        }

        let mut prev_hash: Option<[u8; 32]> = None;
        while tokio::time::Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem < Duration::from_millis(20) {
                break;
            }
            let sample = {
                let mut st = self.state.lock().await;
                match st.conn.as_mut().filter(|c| !c.is_poisoned()) {
                    Some(conn) => conn.capture_root_raw(rem, cancel).await.ok(),
                    None => None,
                }
            };
            if let Some((_, _, raw)) = sample {
                let digest: [u8; 32] = Sha256::digest(&raw).into();
                if prev_hash == Some(digest) {
                    return Ok(());
                }
                prev_hash = Some(digest);
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("settle cancelled".into()),
                _ = tokio::time::sleep(rem.min(SETTLE_POLL_INTERVAL)) => {}
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn capture_rect(
        &self,
        rect: (i32, i32, u32, u32),
        cancel: &CancellationToken,
    ) -> Result<(RgbaImage, (i32, i32, u32, u32)), String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        let out = conn.capture_root_rect(rect, self.timeout, cancel).await?;
        let scr = conn.screen();
        st.geometry = geometry_for_physical(
            u32::from(scr.width),
            u32::from(scr.height),
            self.scale_factor,
            self.explicit_logical,
        )?;
        Ok(out)
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn focused_window(
        &self,
        cancel: &CancellationToken,
    ) -> Result<X11FocusSnapshot, String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.focused_window(self.timeout, cancel).await
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn window_at_point(
        &self,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<Option<X11FocusSnapshot>, String> {
        let mut st = self.state.lock().await;
        let px = st.geometry.logical_to_physical(point)?;
        let root_x = i16::try_from(px.x).map_err(|_| "X11 pointer X exceeds i16".to_string())?;
        let root_y = i16::try_from(px.y).map_err(|_| "X11 pointer Y exceeds i16".to_string())?;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.window_at_point(root_x, root_y, self.timeout, cancel).await
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn query_pointer(
        &self,
        cancel: &CancellationToken,
    ) -> Result<X11PointerState, String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.query_pointer(self.timeout, cancel).await
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn query_randr_monitors(
        &self,
        cancel: &CancellationToken,
    ) -> Result<
        (
            X11ScreenInfo,
            Vec<crate::host::x11_ext::RandrMonitor>,
            BTreeMap<u32, String>,
        ),
        String,
    > {
        use crate::host::x11_ext::{
            encode_rr_get_monitors, encode_rr_query_version, parse_rr_get_monitors_reply,
            parse_rr_query_version_reply,
        };
        let mut st = self.state.lock().await;
        let (scr, monitors, names) = {
            let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
            let rg = conn.get_geometry(conn.screen.root, self.timeout, cancel).await?;
            conn.screen.width = rg.width;
            conn.screen.height = rg.height;
            let scr = conn.screen();
            let mut monitors = Vec::new();
            let mut names = BTreeMap::new();
            if let Some(rr_op) = conn.query_extension("RANDR", self.timeout, cancel).await? {
                let vreq = encode_rr_query_version(rr_op, 1, 5);
                let (vhdr, _) = conn.roundtrip(&vreq, 0, self.timeout, cancel).await?;
                if parse_rr_query_version_reply(&vhdr) >= (1, 5) {
                    let mreq = encode_rr_get_monitors(rr_op, scr.root, true);
                    let (mhdr, mextra) = conn
                        .roundtrip(&mreq, MAX_SMALL_REPLY_BYTES, self.timeout, cancel)
                        .await?;
                    monitors = parse_rr_get_monitors_reply(&mhdr, &mextra)?;
                    for m in &monitors {
                        if m.name_atom == 0 || names.contains_key(&m.name_atom) {
                            continue;
                        }
                        match conn.get_atom_name(m.name_atom, self.timeout, cancel).await {
                            Ok(Some(n)) => {
                                names.insert(m.name_atom, n);
                            }
                            Ok(None) => {}
                            Err(e) if conn.poisoned => return Err(e),
                            Err(_) => {}
                        }
                    }
                }
            }
            (scr, monitors, names)
        };
        st.geometry = geometry_for_physical(
            u32::from(scr.width),
            u32::from(scr.height),
            self.scale_factor,
            self.explicit_logical,
        )?;
        Ok((scr, monitors, names))
    }

    pub async fn list_windows(&self, cancel: &CancellationToken) -> Result<Vec<WindowInfo>, String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.list_windows(self.timeout, cancel).await
    }

    pub async fn focus_window(
        &self,
        window_id: &str,
        cancel: &CancellationToken,
    ) -> Result<TargetInfo, String> {
        let mut st = self.state.lock().await;
        let conn = self.ensure_conn(&mut st, self.timeout, cancel).await?;
        conn.focus_window(window_id, &self.display_label, self.timeout, cancel)
            .await
    }

    async fn release_transient_locked(&self, st: &mut X11DriverState) {
        let mut keys = std::mem::take(&mut st.transient_keys);
        keys.reverse();
        if !keys.is_empty() {
            self.release_keycodes_best_effort(st, &keys).await;
        }
        if let Some(btn) = st.transient_button.take() {
            let cancel = CancellationToken::new();
            if let Ok(conn) = self.ensure_conn(st, CLEANUP_IO_TIMEOUT, &cancel).await {
                let _ = conn
                    .fake_input(
                        FakeInputEvent {
                            event_type: X11_EV_BUTTON_RELEASE,
                            detail: btn,
                            root: 0,
                            root_x: 0,
                            root_y: 0,
                        },
                        CLEANUP_IO_TIMEOUT,
                        &cancel,
                    )
                    .await;
            }
        }
    }

    /// Releases any transient keycodes or scroll buttons left pressed if an
    /// `insert_text` or `scroll` future was dropped mid-flight.
    pub async fn release_transient_inputs(&self) {
        let mut st = self.state.lock().await;
        self.release_transient_locked(&mut st).await;
    }

    /// Releases any leftover internally tracked keys, restores temporary
    /// scratch keycodes, and drops the X11 stream without killing the server.
    pub async fn close(&self) {
        let mut st = self.state.lock().await;
        self.release_transient_locked(&mut st).await;
        let pending: Vec<PressedKey> = std::mem::take(&mut st.pressed_keys).into_values().collect();
        let mut kcs = Vec::new();
        for p in pending {
            kcs.push(p.keycode);
            if let Some(skc) = p.implicit_shift {
                kcs.push(skc);
            }
        }
        if !kcs.is_empty() {
            self.release_keycodes_best_effort(&mut st, &kcs).await;
        }
        let extra_dirty: Vec<u8> = std::mem::take(&mut st.dirty_scratch).into_iter().collect();
        if !extra_dirty.is_empty() && st.conn.as_ref().is_none_or(X11Connection::is_poisoned) {
            let cancel = CancellationToken::new();
            let _ = self.ensure_conn(&mut st, CLEANUP_IO_TIMEOUT, &cancel).await;
        }
        if let Some(mut conn) = st.conn.take() {
            if !conn.is_poisoned() {
                conn.restore_scratch_keycodes(&extra_dirty).await;
            }
        }
    }
}
