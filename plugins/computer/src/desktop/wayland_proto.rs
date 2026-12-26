//! Minimal, bounded, 100%-safe headless Wayland driver combining:
//! - a persistent `zwlr_virtual_pointer_manager_v1` + `wl_output` client over
//!   the Wayland wire protocol (zero `unsafe`, zero `/dev/uinput`, keeps pointer
//!   buttons held across multi-step drags),
//! - bounded `grim -t png -` frame capture decoded through `decode_png_bytes`,
//! - `wtype` keyboard injection (with `insert_text` piped strictly via `stdin`,
//!   never placed in subprocess `argv`).

use crate::backend::{KeyModifier, MouseButton, TargetInfo};
use crate::contract::ERR_BACKEND_UNAVAILABLE;
use crate::coords::{DisplayGeometry, LogicalPoint};
use crate::desktop::isolation::{
    apply_isolated_env, run_bounded_command, NamespaceMode, SessionEnvSpec,
};
use crate::desktop::keys::{
    char_to_keysym, key_to_xkb_name, modifier_to_wtype, mouse_button_to_evdev,
    scroll_delta_to_steps,
};
use crate::desktop::x11_proto::{geometry_for_physical, AsyncByteStream, X11Connector};
use crate::framing::truncate_utf8;
use crate::imaging::{decode_png_bytes, MAX_RAW_CAPTURE_BYTES};
use image::RgbaImage;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

pub const WL_DISPLAY_ID: u32 = 1;
pub const WL_IFACE_OUTPUT: &str = "wl_output";
pub const WL_IFACE_VIRTUAL_POINTER_MGR: &str = "zwlr_virtual_pointer_manager_v1";

// wl_display opcodes.
const WL_DISPLAY_SYNC: u16 = 0;
const WL_DISPLAY_GET_REGISTRY: u16 = 1;
const WL_DISPLAY_EV_ERROR: u16 = 0;
const WL_DISPLAY_EV_DELETE_ID: u16 = 1;

const WL_MAP_MAX_OBJECTS: u32 = 0x00f0_0000;

// wl_registry opcodes.
const WL_REGISTRY_BIND: u16 = 0;
const WL_REGISTRY_EV_GLOBAL: u16 = 0;

// wl_callback opcodes.
const WL_CALLBACK_EV_DONE: u16 = 0;

// wl_output opcodes.
const WL_OUTPUT_EV_MODE: u16 = 1;
const WL_OUTPUT_EV_SCALE: u16 = 3;
const WL_OUTPUT_MODE_CURRENT: u32 = 0x1;

// zwlr_virtual_pointer_manager_v1 / zwlr_virtual_pointer_v1 opcodes.
const VPM_CREATE_VIRTUAL_POINTER: u16 = 0;
const VPM_DESTROY: u16 = 1;
const VP_MOTION_ABSOLUTE: u16 = 1;
const VP_BUTTON: u16 = 2;
const VP_FRAME: u16 = 4;
const VP_AXIS_SOURCE: u16 = 5;
const VP_AXIS_DISCRETE: u16 = 7;
const VP_DESTROY: u16 = 8;

const WL_POINTER_AXIS_VERTICAL: u32 = 0;
const WL_POINTER_AXIS_HORIZONTAL: u32 = 1;
const WL_POINTER_AXIS_SOURCE_WHEEL: u32 = 0;
const WL_BUTTON_RELEASED: u32 = 0;
const WL_BUTTON_PRESSED: u32 = 1;

const MAX_WL_MSG_BYTES: usize = 16 * 1024;
const MAX_WL_EVENTS_PER_SYNC: usize = 2_048;
const MAX_TOOL_STDERR: usize = 8 * 1024;
const CLEANUP_TIMEOUT: Duration = Duration::from_millis(300);

/// Output mode metadata observed from `wl_output`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaylandOutputInfo {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub scale: Option<u32>,
}

/// Encodes one native-endian Wayland wire message.
pub fn encode_wl_message(object_id: u32, opcode: u16, payload: &[u8]) -> Result<Vec<u8>, String> {
    if !payload.len().is_multiple_of(4) {
        return Err("Wayland message payload must be 4-byte aligned".into());
    }
    let total = payload.len() + 8;
    let size = u16::try_from(total)
        .map_err(|_| format!("Wayland message size {total} exceeds u16"))?;
    let word1 = (u32::from(size) << 16) | u32::from(opcode);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&object_id.to_ne_bytes());
    out.extend_from_slice(&word1.to_ne_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Appends a NUL-terminated, 4-byte-padded Wayland string argument.
pub fn push_wl_string(buf: &mut Vec<u8>, s: &str) {
    let len = (s.len() + 1) as u32;
    buf.extend_from_slice(&len.to_ne_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
    let pad = (4 - ((s.len() + 1) % 4)) % 4;
    for _ in 0..pad {
        buf.push(0);
    }
}

/// Reads a NUL-terminated, 4-byte-padded Wayland string from `buf` at `*pos`.
pub fn read_wl_string(buf: &[u8], pos: &mut usize) -> Result<String, String> {
    let len = read_ne_u32(buf, pos)? as usize;
    if len == 0 {
        return Ok(String::new());
    }
    let padded = len.div_ceil(4).saturating_mul(4);
    let end = pos
        .checked_add(padded)
        .filter(|&e| e <= buf.len())
        .ok_or_else(|| "truncated Wayland string".to_string())?;
    let raw = &buf[*pos..*pos + len - 1];
    *pos = end;
    String::from_utf8(raw.to_vec()).map_err(|e| format!("invalid UTF-8 in Wayland string: {e}"))
}

fn read_ne_u32(buf: &[u8], pos: &mut usize) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .filter(|&e| e <= buf.len())
        .ok_or_else(|| "truncated Wayland u32".to_string())?;
    let v = u32::from_ne_bytes([buf[*pos], buf[*pos + 1], buf[*pos + 2], buf[*pos + 3]]);
    *pos = end;
    Ok(v)
}

/// Converts a finite `f64` to Wayland 24.8 signed fixed-point (`wl_fixed_t`).
pub fn to_wl_fixed(val: f64) -> i32 {
    (val * 256.0)
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Persistent `zwlr_virtual_pointer_v1` client bound to one Wayland socket.
pub struct WaylandPointerClient {
    stream: Box<dyn AsyncByteStream>,
    next_id: u32,
    free_ids: Vec<u32>,
    registry_id: u32,
    output_id: Option<u32>,
    manager_id: u32,
    pointer_id: u32,
    output: WaylandOutputInfo,
    started: Instant,
    poisoned: bool,
}

impl WaylandPointerClient {
    /// Connects to a Wayland compositor, inspects globals, binds `wl_output`
    /// (when present) and `zwlr_virtual_pointer_manager_v1` (failing closed
    /// with `E_BACKEND_UNAVAILABLE` if absent), and creates a virtual pointer.
    pub async fn connect(
        stream: Box<dyn AsyncByteStream>,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let mut client = Self {
            stream,
            next_id: 2,
            free_ids: Vec::new(),
            registry_id: 0,
            output_id: None,
            manager_id: 0,
            pointer_id: 0,
            output: WaylandOutputInfo::default(),
            started: Instant::now(),
            poisoned: false,
        };
        let reg_id = client.alloc_id()?;
        client.registry_id = reg_id;
        let msg = encode_wl_message(WL_DISPLAY_ID, WL_DISPLAY_GET_REGISTRY, &reg_id.to_ne_bytes())?;
        client.write_bytes(&msg, timeout, cancel).await?;

        let mut globals = Vec::new();
        client.roundtrip(&mut globals, timeout, cancel).await?;

        let (vpm_name, vpm_ver) = globals
            .iter()
            .find(|(_, iface, _)| iface == WL_IFACE_VIRTUAL_POINTER_MGR)
            .map(|&(n, _, v)| (n, v))
            .ok_or_else(|| {
                format!(
                    "{ERR_BACKEND_UNAVAILABLE}: Wayland compositor does not advertise \
                     {WL_IFACE_VIRTUAL_POINTER_MGR} (use a wlroots compositor such as sway or cage)"
                )
            })?;
        if vpm_ver == 0 {
            return Err("Wayland compositor advertised virtual pointer version 0".into());
        }

        let mut batch = Vec::new();
        if let Some(&(out_name, _, out_ver)) =
            globals.iter().find(|(_, iface, _)| iface == WL_IFACE_OUTPUT)
        {
            if out_ver >= 1 {
                let oid = client.alloc_id()?;
                client.output_id = Some(oid);
                batch.extend(encode_registry_bind(
                    reg_id,
                    out_name,
                    WL_IFACE_OUTPUT,
                    out_ver.min(2),
                    oid,
                )?);
            }
        }

        let mgr_id = client.alloc_id()?;
        let ptr_id = client.alloc_id()?;
        client.manager_id = mgr_id;
        client.pointer_id = ptr_id;
        batch.extend(encode_registry_bind(
            reg_id,
            vpm_name,
            WL_IFACE_VIRTUAL_POINTER_MGR,
            1,
            mgr_id,
        )?);
        let mut create_payload = Vec::with_capacity(8);
        create_payload.extend_from_slice(&0u32.to_ne_bytes()); // seat = null (default)
        create_payload.extend_from_slice(&ptr_id.to_ne_bytes());
        batch.extend(encode_wl_message(
            mgr_id,
            VPM_CREATE_VIRTUAL_POINTER,
            &create_payload,
        )?);

        client.write_bytes(&batch, timeout, cancel).await?;
        let mut ignored = Vec::new();
        client.roundtrip(&mut ignored, timeout, cancel).await?;
        Ok(client)
    }

    pub fn output(&self) -> WaylandOutputInfo {
        self.output
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    fn alloc_id(&mut self) -> Result<u32, String> {
        if let Some(reused) = self.free_ids.pop() {
            return Ok(reused);
        }
        if self.next_id >= WL_MAP_MAX_OBJECTS {
            self.poisoned = true;
            return Err("Wayland client object ID space exhausted".into());
        }
        let id = self.next_id;
        self.next_id += 1;
        Ok(id)
    }

    fn timestamp_ms(&self) -> u32 {
        (self.started.elapsed().as_millis() & 0xffff_ffff) as u32
    }

    pub async fn motion_absolute(
        &mut self,
        x: u32,
        y: u32,
        x_extent: u32,
        y_extent: u32,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut p = Vec::with_capacity(20);
        for v in [self.timestamp_ms(), x, y, x_extent.max(1), y_extent.max(1)] {
            p.extend_from_slice(&v.to_ne_bytes());
        }
        let mut batch = encode_wl_message(self.pointer_id, VP_MOTION_ABSOLUTE, &p)?;
        batch.extend(encode_wl_message(self.pointer_id, VP_FRAME, &[])?);
        self.write_bytes(&batch, timeout, cancel).await?;
        self.sync(timeout, cancel).await
    }

    pub async fn button(
        &mut self,
        button: MouseButton,
        pressed: bool,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut p = Vec::with_capacity(12);
        p.extend_from_slice(&self.timestamp_ms().to_ne_bytes());
        p.extend_from_slice(&mouse_button_to_evdev(button).to_ne_bytes());
        let state = if pressed {
            WL_BUTTON_PRESSED
        } else {
            WL_BUTTON_RELEASED
        };
        p.extend_from_slice(&state.to_ne_bytes());
        let mut batch = encode_wl_message(self.pointer_id, VP_BUTTON, &p)?;
        batch.extend(encode_wl_message(self.pointer_id, VP_FRAME, &[])?);
        self.write_bytes(&batch, timeout, cancel).await?;
        self.sync(timeout, cancel).await
    }

    pub async fn scroll(
        &mut self,
        delta_x: f64,
        delta_y: f64,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let steps_x = scroll_delta_to_steps(delta_x)?;
        let steps_y = scroll_delta_to_steps(delta_y)?;
        let now = self.timestamp_ms();
        let mut batch = encode_wl_message(
            self.pointer_id,
            VP_AXIS_SOURCE,
            &WL_POINTER_AXIS_SOURCE_WHEEL.to_ne_bytes(),
        )?;
        for (axis, delta, steps) in [
            (WL_POINTER_AXIS_VERTICAL, delta_y, steps_y),
            (WL_POINTER_AXIS_HORIZONTAL, delta_x, steps_x),
        ] {
            if steps == 0 {
                continue;
            }
            let mut p = Vec::with_capacity(16);
            p.extend_from_slice(&now.to_ne_bytes());
            p.extend_from_slice(&axis.to_ne_bytes());
            p.extend_from_slice(&to_wl_fixed(delta).to_ne_bytes());
            p.extend_from_slice(&steps.to_ne_bytes());
            batch.extend(encode_wl_message(self.pointer_id, VP_AXIS_DISCRETE, &p)?);
        }
        batch.extend(encode_wl_message(self.pointer_id, VP_FRAME, &[])?);
        self.write_bytes(&batch, timeout, cancel).await?;
        self.sync(timeout, cancel).await
    }

    pub async fn sync(
        &mut self,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut ignored = Vec::new();
        self.roundtrip(&mut ignored, timeout, cancel).await
    }

    pub async fn destroy(&mut self) {
        if self.poisoned {
            return;
        }
        let mut batch = Vec::new();
        if let Ok(m) = encode_wl_message(self.pointer_id, VP_DESTROY, &[]) {
            batch.extend(m);
        }
        if let Ok(m) = encode_wl_message(self.manager_id, VPM_DESTROY, &[]) {
            batch.extend(m);
        }
        let cancel = CancellationToken::new();
        let _ = self.write_bytes(&batch, CLEANUP_TIMEOUT, &cancel).await;
    }

    async fn write_bytes(
        &mut self,
        bytes: &[u8],
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        if self.poisoned {
            return Err("Wayland connection is poisoned".into());
        }
        self.poisoned = true;
        let res = run_wl_io(timeout, cancel, async {
            self.stream
                .write_all(bytes)
                .await
                .map_err(|e| format!("write Wayland socket: {e}"))?;
            self.stream
                .flush()
                .await
                .map_err(|e| format!("flush Wayland socket: {e}"))
        })
        .await;
        if res.is_ok() {
            self.poisoned = false;
        }
        res
    }

    async fn roundtrip(
        &mut self,
        globals: &mut Vec<(u32, String, u32)>,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let cb_id = self.alloc_id()?;
        let sync_msg = encode_wl_message(WL_DISPLAY_ID, WL_DISPLAY_SYNC, &cb_id.to_ne_bytes())?;
        self.write_bytes(&sync_msg, timeout, cancel).await?;
        let reg_id = self.registry_id;
        let out_id = self.output_id;
        self.poisoned = true;
        let res = run_wl_io(timeout, cancel, async {
            for _ in 0..MAX_WL_EVENTS_PER_SYNC {
                let mut hdr = [0u8; 8];
                self.stream
                    .read_exact(&mut hdr)
                    .await
                    .map_err(|e| format!("read Wayland header: {e}"))?;
                let obj = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
                let word1 = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
                let size = (word1 >> 16) as usize;
                let opcode = (word1 & 0xffff) as u16;
                if !(8..=MAX_WL_MSG_BYTES).contains(&size) || !size.is_multiple_of(4) {
                    return Err(format!("invalid Wayland message size {size}"));
                }
                let mut body = vec![0u8; size - 8];
                if !body.is_empty() {
                    self.stream
                        .read_exact(&mut body)
                        .await
                        .map_err(|e| format!("read Wayland payload: {e}"))?;
                }
                if obj == WL_DISPLAY_ID && opcode == WL_DISPLAY_EV_ERROR {
                    let mut pos = 0;
                    let err_obj = read_ne_u32(&body, &mut pos)?;
                    let code = read_ne_u32(&body, &mut pos)?;
                    let msg = crate::framing::sanitize_untrusted_text(&read_wl_string(&body, &mut pos)?);
                    return Err(format!(
                        "Wayland protocol error obj={err_obj} code={code}: {}",
                        truncate_utf8(msg.trim(), 200)
                    ));
                }
                if obj == WL_DISPLAY_ID && opcode == WL_DISPLAY_EV_DELETE_ID && body.len() >= 4 {
                    let mut pos = 0;
                    let deleted = read_ne_u32(&body, &mut pos)?;
                    let is_live = deleted == self.registry_id
                        || Some(deleted) == self.output_id
                        || deleted == self.manager_id
                        || deleted == self.pointer_id;
                    if (2..self.next_id.min(WL_MAP_MAX_OBJECTS)).contains(&deleted)
                        && !is_live
                        && self.free_ids.len() < 1024
                        && !self.free_ids.contains(&deleted)
                    {
                        self.free_ids.push(deleted);
                    }
                    continue;
                }
                if obj == reg_id && opcode == WL_REGISTRY_EV_GLOBAL {
                    let mut pos = 0;
                    let name = read_ne_u32(&body, &mut pos)?;
                    let iface = read_wl_string(&body, &mut pos)?;
                    let ver = read_ne_u32(&body, &mut pos)?;
                    globals.push((name, iface, ver));
                } else if Some(obj) == out_id && opcode == WL_OUTPUT_EV_MODE && body.len() >= 16 {
                    let mut pos = 0;
                    let flags = read_ne_u32(&body, &mut pos)?;
                    let w = read_ne_u32(&body, &mut pos)? as i32;
                    let h = read_ne_u32(&body, &mut pos)? as i32;
                    if (flags & WL_OUTPUT_MODE_CURRENT) != 0 && w > 0 && h > 0 {
                        self.output.width = Some(w as u32);
                        self.output.height = Some(h as u32);
                    }
                } else if Some(obj) == out_id && opcode == WL_OUTPUT_EV_SCALE && body.len() >= 4 {
                    let mut pos = 0;
                    let s = read_ne_u32(&body, &mut pos)? as i32;
                    if s > 0 {
                        self.output.scale = Some(s as u32);
                    }
                } else if obj == cb_id && opcode == WL_CALLBACK_EV_DONE {
                    return Ok(());
                }
            }
            Err("too many Wayland events while awaiting wl_callback.done".into())
        })
        .await;
        if res.is_ok() {
            self.poisoned = false;
        }
        res
    }
}

fn encode_registry_bind(
    registry_id: u32,
    name: u32,
    iface: &str,
    version: u32,
    new_id: u32,
) -> Result<Vec<u8>, String> {
    let mut p = Vec::with_capacity(16 + iface.len() + 4);
    p.extend_from_slice(&name.to_ne_bytes());
    push_wl_string(&mut p, iface);
    p.extend_from_slice(&version.to_ne_bytes());
    p.extend_from_slice(&new_id.to_ne_bytes());
    encode_wl_message(registry_id, WL_REGISTRY_BIND, &p)
}

async fn run_wl_io<T, F>(
    timeout: Duration,
    cancel: &CancellationToken,
    fut: F,
) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    if cancel.is_cancelled() {
        return Err("Wayland operation cancelled".into());
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("Wayland operation cancelled".into()),
        res = tokio::time::timeout(timeout, fut) => {
            res.map_err(|_| format!("Wayland operation timed out after {} ms", timeout.as_millis()))?
        }
    }
}

/// Options for constructing a [`WaylandDriver`].
pub struct WaylandDriverOptions {
    pub connector: Arc<dyn X11Connector>,
    pub display_label: String,
    pub grim_bin: PathBuf,
    pub wtype_bin: PathBuf,
    pub env_spec: SessionEnvSpec,
    pub namespace: NamespaceMode,
    pub private_x11_dir: PathBuf,
    pub initial_geometry: DisplayGeometry,
    pub explicit_logical: Option<(u32, u32)>,
    pub timeout: Duration,
}

struct WaylandState {
    pointer: Option<WaylandPointerClient>,
    geometry: DisplayGeometry,
}

/// Headless Wayland driver combining `WaylandPointerClient`, `grim`, and `wtype`.
pub struct WaylandDriver {
    connector: Arc<dyn X11Connector>,
    display_label: String,
    grim_bin: PathBuf,
    wtype_bin: PathBuf,
    env_spec: SessionEnvSpec,
    namespace: NamespaceMode,
    private_x11_dir: PathBuf,
    scale_factor: f64,
    explicit_logical: Option<(u32, u32)>,
    timeout: Duration,
    state: AsyncMutex<WaylandState>,
}

impl WaylandDriver {
    pub async fn connect(
        opts: WaylandDriverOptions,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let stream = opts.connector.connect(cancel).await?;
        let pointer = WaylandPointerClient::connect(stream, opts.timeout, cancel).await?;
        let out = pointer.output();
        let scale_factor = if opts.explicit_logical.is_none()
            && (opts.initial_geometry.scale_factor - 1.0).abs() < f64::EPSILON
        {
            out.scale
                .filter(|&s| s >= 1)
                .map_or(opts.initial_geometry.scale_factor, f64::from)
        } else {
            opts.initial_geometry.scale_factor
        };
        let geometry = match (out.width, out.height) {
            (Some(w), Some(h)) => {
                geometry_for_physical(w, h, scale_factor, opts.explicit_logical)?
            }
            _ => opts.initial_geometry,
        };
        Ok(Self {
            connector: opts.connector,
            display_label: opts.display_label,
            grim_bin: opts.grim_bin,
            wtype_bin: opts.wtype_bin,
            env_spec: opts.env_spec,
            namespace: opts.namespace,
            private_x11_dir: opts.private_x11_dir,
            scale_factor,
            explicit_logical: opts.explicit_logical,
            timeout: opts.timeout,
            state: AsyncMutex::new(WaylandState {
                pointer: Some(pointer),
                geometry,
            }),
        })
    }

    async fn ensure_pointer<'a>(
        &self,
        st: &'a mut WaylandState,
        cancel: &CancellationToken,
    ) -> Result<&'a mut WaylandPointerClient, String> {
        if st
            .pointer
            .as_ref()
            .is_some_and(WaylandPointerClient::is_poisoned)
        {
            st.pointer = None;
        }
        if st.pointer.is_none() {
            let stream = self.connector.connect(cancel).await?;
            st.pointer = Some(WaylandPointerClient::connect(stream, self.timeout, cancel).await?);
        }
        st.pointer
            .as_mut()
            .ok_or_else(|| "Wayland pointer client unavailable".to_string())
    }

    async fn run_wtype(
        &self,
        args: &[String],
        stdin: Option<&[u8]>,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut cmd = self
            .namespace
            .wrap_command(&self.private_x11_dir, &self.wtype_bin, args);
        apply_isolated_env(&mut cmd, &self.env_spec);
        let out =
            run_bounded_command(cmd, stdin, 4096, MAX_TOOL_STDERR, self.timeout, cancel).await?;
        if out.code != 0 {
            return Err(format!(
                "wtype exited {}: {}",
                out.code,
                truncate_utf8(out.stderr.trim(), 200)
            ));
        }
        Ok(())
    }

    pub async fn geometry(&self) -> Result<DisplayGeometry, String> {
        Ok(self.state.lock().await.geometry)
    }

    pub fn target_info(&self) -> TargetInfo {
        TargetInfo {
            url: Some(self.display_label.clone()),
            title: None,
            target_id: None,
            app_id: None,
            untrusted: true,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn set_layout_geometry(&self, geom: DisplayGeometry) -> Result<(), String> {
        geom.validate()?;
        self.state.lock().await.geometry = geom;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn capture_output(
        &self,
        output_name: &str,
        cancel: &CancellationToken,
    ) -> Result<RgbaImage, String> {
        let name = output_name.trim();
        if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
            return Err("invalid Wayland output name for grim capture".into());
        }
        let args = vec![
            "-o".to_string(),
            name.to_string(),
            "-t".to_string(),
            "png".to_string(),
            "-".to_string(),
        ];
        self.run_grim(&args, cancel).await
    }

    async fn run_grim(
        &self,
        args: &[String],
        cancel: &CancellationToken,
    ) -> Result<RgbaImage, String> {
        let mut cmd = self
            .namespace
            .wrap_command(&self.private_x11_dir, &self.grim_bin, args);
        apply_isolated_env(&mut cmd, &self.env_spec);
        let out = run_bounded_command(
            cmd,
            None,
            MAX_RAW_CAPTURE_BYTES,
            MAX_TOOL_STDERR,
            self.timeout,
            cancel,
        )
        .await?;
        if out.code != 0 {
            return Err(format!(
                "grim exited {}: {}",
                out.code,
                truncate_utf8(out.stderr.trim(), 200)
            ));
        }
        decode_png_bytes(&out.stdout)
    }

    pub async fn capture(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(RgbaImage, DisplayGeometry, TargetInfo), String> {
        let args = vec!["-t".to_string(), "png".to_string(), "-".to_string()];
        let img = self.run_grim(&args, cancel).await?;
        let geom = geometry_for_physical(
            img.width(),
            img.height(),
            self.scale_factor,
            self.explicit_logical,
        )?;
        self.state.lock().await.geometry = geom;
        Ok((img, geom, self.target_info()))
    }

    async fn move_locked(
        &self,
        st: &mut WaylandState,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let geom = st.geometry;
        let px = geom.logical_to_physical(point)?;
        let ptr = self.ensure_pointer(st, cancel).await?;
        ptr.motion_absolute(
            px.x,
            px.y,
            geom.physical_width,
            geom.physical_height,
            self.timeout,
            cancel,
        )
        .await
    }

    pub async fn pointer_move(
        &self,
        point: LogicalPoint,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().await;
        self.move_locked(&mut st, point, cancel).await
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
            self.move_locked(&mut st, point, cancel).await?;
        }
        let ptr = self.ensure_pointer(&mut st, cancel).await?;
        ptr.button(button, pressed, self.timeout, cancel).await
    }

    pub async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let mut st = self.state.lock().await;
        self.move_locked(&mut st, point, cancel).await?;
        let ptr = self.ensure_pointer(&mut st, cancel).await?;
        ptr.scroll(delta_x, delta_y, self.timeout, cancel).await
    }

    pub async fn key_down(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let args = if let Some(m) = KeyModifier::parse(key) {
            // Each `wtype` invocation sends an absolute `zwp_virtual_keyboard_v1`
            // modifier mask, so pass every active modifier plus `m`.
            let mut active = Vec::with_capacity(modifiers.len() + 1);
            for &held in modifiers {
                if !active.contains(&held) {
                    active.push(held);
                }
            }
            if !active.contains(&m) {
                active.push(m);
            }
            let mut v = Vec::with_capacity(active.len() * 2);
            for held in active {
                v.push("-M".to_string());
                v.push(modifier_to_wtype(held).to_string());
            }
            v
        } else {
            let xkb = key_to_xkb_name(key)?;
            let mut v = Vec::with_capacity(modifiers.len() * 2 + 2);
            for &m in modifiers {
                v.push("-M".to_string());
                v.push(modifier_to_wtype(m).to_string());
            }
            v.push("-P".to_string());
            v.push(xkb);
            v
        };
        self.run_wtype(&args, None, cancel).await
    }

    pub async fn key_up(
        &self,
        key: &str,
        modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let args = if let Some(m) = KeyModifier::parse(key) {
            let mut remaining = Vec::with_capacity(modifiers.len());
            for &rem in modifiers {
                if rem != m && !remaining.contains(&rem) {
                    remaining.push(rem);
                }
            }
            if remaining.is_empty() {
                vec!["-m".to_string(), modifier_to_wtype(m).to_string()]
            } else {
                let mut v = Vec::with_capacity(remaining.len() * 2);
                for rem in remaining {
                    v.push("-M".to_string());
                    v.push(modifier_to_wtype(rem).to_string());
                }
                v
            }
        } else {
            let xkb = key_to_xkb_name(key)?;
            vec!["-p".to_string(), xkb]
        };
        self.run_wtype(&args, None, cancel).await
    }

    pub async fn insert_text(&self, text: &str, cancel: &CancellationToken) -> Result<(), String> {
        for ch in text.chars() {
            char_to_keysym(ch)?;
        }
        // Pass literal text exclusively over stdin so typed text never appears
        // in subprocess argv or `/proc/<pid>/cmdline`.
        let args = vec!["-".to_string()];
        self.run_wtype(&args, Some(text.as_bytes()), cancel).await
    }

    pub async fn wait_settle(
        &self,
        budget: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        if budget.is_zero() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("settle cancelled".into()),
            _ = tokio::time::sleep(budget.min(Duration::from_millis(120))) => {}
        }
        let mut st = self.state.lock().await;
        if let Some(ptr) = st.pointer.as_mut().filter(|p| !p.is_poisoned()) {
            let _ = ptr.sync(CLEANUP_TIMEOUT, cancel).await;
        }
        Ok(())
    }

    pub async fn close(&self) {
        let mut st = self.state.lock().await;
        if let Some(mut ptr) = st.pointer.take() {
            ptr.destroy().await;
        }
    }
}
