//! Shared hermetic fake `DisplayBackend` + `BackendFactory` for
//! `packages/computer` unit and RPC contract tests.

use async_trait::async_trait;
use image::{Rgba, RgbaImage};
use impromptu_computer::{
    A11ySnapshot, AccessibilityBackend, BackendCapabilities, BackendFactory, BackendKind,
    BackendOpenRequest, DisplayBackend, DisplayGeometry, KeyModifier, LogicalPoint, MouseButton,
    NavigationBackend, NavigationOutcome, RawCapture, ResolvedRef, SessionMode, SnapshotOptions,
    TabInfo, TargetInfo, TargetSensitivity,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Default)]
pub struct FakeState {
    pub events: Vec<String>,
    pub target: TargetInfo,
    pub tree_text: String,
    pub refs: BTreeMap<String, ResolvedRef>,
    pub point_sensitivity: TargetSensitivity,
    pub focused_sensitivity: TargetSensitivity,
    pub fail_move_on_call: Option<usize>,
    pub hang_move_on_call: Option<usize>,
    pub fail_key_down: Option<String>,
    pub hang_key_down: Option<String>,
    pub hang_key_down_ignore_cancel: bool,
    pub hang_key_down_duration: Option<Duration>,
    pub key_down_entered: Option<Arc<tokio::sync::Notify>>,
    pub last_key_down_cancel: Option<CancellationToken>,
    pub fail_key_up: Option<String>,
    pub hang_key_up: bool,
    pub move_calls: usize,
    pub downloads_allowed: Vec<bool>,
    pub capture_count: usize,
}

pub struct FakeDisplayBackend {
    pub geometry: DisplayGeometry,
    pub attached: bool,
    pub closed: AtomicBool,
    pub close_count: AtomicUsize,
    pub state: Mutex<FakeState>,
}

impl FakeDisplayBackend {
    pub fn new(geometry: DisplayGeometry, attached: bool) -> Self {
        let mut refs = BTreeMap::new();
        refs.insert(
            "@e1".into(),
            ResolvedRef {
                ref_id: "@e1".into(),
                role: "button".into(),
                center: LogicalPoint { x: 100.0, y: 120.0 },
                bounds_norm: None,
                sensitivity: TargetSensitivity::Normal,
            },
        );
        refs.insert(
            "@e2".into(),
            ResolvedRef {
                ref_id: "@e2".into(),
                role: "textbox".into(),
                center: LogicalPoint { x: 200.0, y: 220.0 },
                bounds_norm: None,
                sensitivity: TargetSensitivity::Credential,
            },
        );
        refs.insert(
            "@e3".into(),
            ResolvedRef {
                ref_id: "@e3".into(),
                role: "button".into(),
                center: LogicalPoint { x: 300.0, y: 320.0 },
                bounds_norm: None,
                sensitivity: TargetSensitivity::FileUpload,
            },
        );
        refs.insert(
            "@e4".into(),
            ResolvedRef {
                ref_id: "@e4".into(),
                role: "link".into(),
                center: LogicalPoint { x: 400.0, y: 420.0 },
                bounds_norm: None,
                sensitivity: TargetSensitivity::Download,
            },
        );
        Self {
            geometry,
            attached,
            closed: AtomicBool::new(false),
            close_count: AtomicUsize::new(0),
            state: Mutex::new(FakeState {
                target: TargetInfo {
                    url: Some("about:blank".into()),
                    title: Some("Blank".into()),
                    target_id: Some("tab-1".into()),
                    app_id: None,
                    untrusted: attached,
                },
                tree_text: "@e1 button \"Submit\"\n@e2 textbox \"Password\" value=[redacted] [sensitive:credential]".into(),
                refs,
                ..FakeState::default()
            }),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn make_pattern_image(&self, seq: usize) -> RgbaImage {
        let w = self.geometry.physical_width;
        let h = self.geometry.physical_height;
        let mut img = RgbaImage::from_pixel(w, h, Rgba([20, 40, 80, 255]));
        // Paint a crisp green patch in the normalized [250..500, 250..500] quadrant
        // and encode `seq` into pixel (0, 0) so each frame has a distinct digest.
        let x0 = w / 4;
        let x1 = w / 2;
        let y0 = h / 4;
        let y1 = h / 2;
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, Rgba([0, 220, 60, 255]));
            }
        }
        img.put_pixel(0, 0, Rgba([(seq % 251) as u8, 10, 200, 255]));
        img
    }
}

#[async_trait]
impl DisplayBackend for FakeDisplayBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Browser
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            accessibility: true,
            navigation: true,
            tabs: true,
            windows: false,
            attached: self.attached,
            managed_process: !self.attached,
        }
    }

    async fn geometry(&self) -> Result<DisplayGeometry, String> {
        Ok(self.geometry)
    }

    async fn target_info(&self) -> Result<TargetInfo, String> {
        Ok(self.state.lock().unwrap().target.clone())
    }

    async fn capture(&self, _cancel: &CancellationToken) -> Result<RawCapture, String> {
        let (seq, target) = {
            let mut st = self.state.lock().unwrap();
            st.capture_count += 1;
            let n = st.capture_count;
            st.events.push(format!("capture:{n}"));
            (n, st.target.clone())
        };
        Ok(RawCapture {
            image: self.make_pattern_image(seq),
            geometry: self.geometry,
            target,
        })
    }

    async fn pointer_move(
        &self,
        point: LogicalPoint,
        held_buttons: &[MouseButton],
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (fail, hang) = {
            let mut st = self.state.lock().unwrap();
            st.move_calls += 1;
            let n = st.move_calls;
            st.events.push(format!(
                "move:{:.1},{:.1}:held={}",
                point.x,
                point.y,
                held_buttons.len()
            ));
            (st.fail_move_on_call == Some(n), st.hang_move_on_call == Some(n))
        };
        if fail {
            return Err("injected pointer_move failure".into());
        }
        if hang {
            tokio::select! {
                _ = cancel.cancelled() => return Err("pointer_move cancelled".into()),
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
        }
        Ok(())
    }

    async fn pointer_down(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.state.lock().unwrap().events.push(format!(
            "down:{}:{click_count}:{:.1},{:.1}",
            button.as_str(),
            point.x,
            point.y
        ));
        Ok(())
    }

    async fn pointer_up(
        &self,
        point: LogicalPoint,
        button: MouseButton,
        click_count: u32,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.state.lock().unwrap().events.push(format!(
            "up:{}:{click_count}:{:.1},{:.1}",
            button.as_str(),
            point.x,
            point.y
        ));
        Ok(())
    }

    async fn scroll(
        &self,
        point: LogicalPoint,
        delta_x: f64,
        delta_y: f64,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        self.state.lock().unwrap().events.push(format!(
            "scroll:{:.1},{:.1}:{delta_x:.1},{delta_y:.1}",
            point.x, point.y
        ));
        Ok(())
    }

    async fn key_down(
        &self,
        key: &str,
        _modifiers: &[KeyModifier],
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (fail, hang, ignore_cancel, hang_dur, entered) = {
            let mut st = self.state.lock().unwrap();
            st.events.push(format!("key_down:{key}"));
            st.last_key_down_cancel = Some(cancel.clone());
            (
                st.fail_key_down.as_deref() == Some(key),
                st.hang_key_down.as_deref() == Some(key),
                st.hang_key_down_ignore_cancel,
                st.hang_key_down_duration.unwrap_or(Duration::from_secs(10)),
                st.key_down_entered.take(),
            )
        };
        if let Some(notify) = entered {
            notify.notify_waiters();
        }
        if fail {
            return Err(format!("injected key_down failure for {key}"));
        }
        if hang {
            if ignore_cancel {
                tokio::time::sleep(hang_dur).await;
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => return Err("key_down cancelled".into()),
                    _ = tokio::time::sleep(hang_dur) => {}
                }
            }
        }
        Ok(())
    }

    async fn key_up(
        &self,
        key: &str,
        _modifiers: &[KeyModifier],
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        let (fail, hang) = {
            let mut st = self.state.lock().unwrap();
            st.events.push(format!("key_up:{key}"));
            (st.fail_key_up.as_deref() == Some(key), st.hang_key_up)
        };
        if hang {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        if fail {
            return Err(format!("injected key_up failure for {key}"));
        }
        Ok(())
    }

    async fn insert_text(&self, text: &str, _cancel: &CancellationToken) -> Result<(), String> {
        self.state
            .lock()
            .unwrap()
            .events
            .push(format!("text:{text}"));
        Ok(())
    }

    async fn wait_settle(
        &self,
        _budget: Duration,
        _cancel: &CancellationToken,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn set_downloads_allowed(&self, allowed: bool) -> Result<(), String> {
        self.state.lock().unwrap().downloads_allowed.push(allowed);
        Ok(())
    }

    fn accessibility(&self) -> Option<&dyn AccessibilityBackend> {
        Some(self)
    }

    fn navigation(&self) -> Option<&dyn NavigationBackend> {
        Some(self)
    }

    async fn close(&self) -> Result<(), String> {
        self.closed.store(true, Ordering::Release);
        self.close_count.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

#[async_trait]
impl AccessibilityBackend for FakeDisplayBackend {
    async fn snapshot(
        &self,
        _opts: SnapshotOptions,
        _cancel: &CancellationToken,
    ) -> Result<A11ySnapshot, String> {
        let st = self.state.lock().unwrap();
        Ok(A11ySnapshot {
            target: st.target.clone(),
            geometry: self.geometry,
            tree_text: st.tree_text.clone(),
            node_count: st.tree_text.lines().count(),
            ref_count: st.refs.len(),
            truncated: false,
        })
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        _cancel: &CancellationToken,
    ) -> Result<ResolvedRef, String> {
        self.state
            .lock()
            .unwrap()
            .refs
            .get(ref_id)
            .cloned()
            .ok_or_else(|| format!("unknown ref '{ref_id}'"))
    }

    async fn inspect_sensitivity(
        &self,
        point: Option<LogicalPoint>,
        _cancel: &CancellationToken,
    ) -> Result<TargetSensitivity, String> {
        let st = self.state.lock().unwrap();
        Ok(if point.is_some() {
            st.point_sensitivity
        } else {
            st.focused_sensitivity
        })
    }
}

#[async_trait]
impl NavigationBackend for FakeDisplayBackend {
    async fn navigate_url(
        &self,
        url: &str,
        _cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        let mut st = self.state.lock().unwrap();
        st.target = TargetInfo {
            url: Some(url.to_string()),
            title: Some("Page".into()),
            target_id: Some("tab-1".into()),
            app_id: None,
            untrusted: true,
        };
        Ok(NavigationOutcome {
            target: st.target.clone(),
            tabs: vec![TabInfo {
                tab_id: "tab-1".into(),
                url: url.to_string(),
                title: "Page".into(),
                active: true,
            }],
        })
    }

    async fn go_back(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        self.list_tabs(cancel).await
    }

    async fn go_forward(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        self.list_tabs(cancel).await
    }

    async fn reload(&self, cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        self.list_tabs(cancel).await
    }

    async fn list_tabs(&self, _cancel: &CancellationToken) -> Result<NavigationOutcome, String> {
        let st = self.state.lock().unwrap();
        Ok(NavigationOutcome {
            target: st.target.clone(),
            tabs: vec![TabInfo {
                tab_id: "tab-1".into(),
                url: st.target.url.clone().unwrap_or_default(),
                title: st.target.title.clone().unwrap_or_default(),
                active: true,
            }],
        })
    }

    async fn new_tab(
        &self,
        url: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        match url {
            Some(u) => self.navigate_url(u, cancel).await,
            None => self.list_tabs(cancel).await,
        }
    }

    async fn switch_tab(
        &self,
        _tab_id: &str,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        self.list_tabs(cancel).await
    }

    async fn close_tab(
        &self,
        _tab_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<NavigationOutcome, String> {
        self.list_tabs(cancel).await
    }
}

#[derive(Default)]
pub struct FakeBackendFactory {
    pub created: Mutex<Vec<Arc<FakeDisplayBackend>>>,
}

impl FakeBackendFactory {
    pub fn all(&self) -> Vec<Arc<FakeDisplayBackend>> {
        self.created.lock().unwrap().clone()
    }
}

#[async_trait]
impl BackendFactory for FakeBackendFactory {
    async fn open(
        &self,
        req: BackendOpenRequest,
        _cancel: &CancellationToken,
    ) -> Result<Arc<dyn DisplayBackend>, String> {
        let geom = DisplayGeometry::from_logical(
            0.0,
            0.0,
            req.viewport_width,
            req.viewport_height,
            req.device_scale_factor,
        )?;
        let backend = Arc::new(FakeDisplayBackend::new(geom, req.mode == SessionMode::Attach));
        self.created.lock().unwrap().push(Arc::clone(&backend));
        Ok(backend)
    }
}
