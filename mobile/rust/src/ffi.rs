//! Minimal C-FFI boundary (`include/impromptu_mobile.h`) exposing the
//! Tier-1 `imp.view@1` / generic `ac.move` fallback resolver and (when built
//! with `--features demo`) the embedded offline `impromptu_store` + `impromptu_ui`
//! demo server to the native iOS shell.
//!
//! Every exported `extern "C"` entrypoint wraps its body in `catch_unwind` so
//! Rust panics never unwind across FFI, and returns a heap-allocated UTF-8 JSON
//! string freed by [`imp_mobile_string_free`].

use crate::fallback::{resolve_mobile_block_render, MobileRenderRequest};
#[cfg(feature = "demo")]
use crate::runtime::{DemoSessionInfo, EmbeddedDemoConfig, EmbeddedDemoServer};
use impromptu_core::pkg::has_proto_key;
use serde_json::{json, Value};
#[cfg(feature = "demo")]
use std::collections::BTreeMap;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
#[cfg(feature = "demo")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "demo")]
use std::sync::{Mutex, OnceLock};
#[cfg(feature = "demo")]
use tokio::runtime::{Builder, Runtime};

#[cfg(feature = "demo")]
struct FfiHost {
    rt: Runtime,
    next_id: AtomicU64,
    sessions: Mutex<BTreeMap<u64, EmbeddedDemoServer>>,
}

#[cfg(feature = "demo")]
fn host() -> Result<&'static FfiHost, String> {
    static HOST: OnceLock<Result<FfiHost, String>> = OnceLock::new();
    let res = HOST.get_or_init(|| {
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("imp-mobile-demo")
            .enable_all()
            .build()
            .map_err(|e| format!("init embedded tokio runtime: {e}"))?;
        Ok(FfiHost {
            rt,
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(BTreeMap::new()),
        })
    });
    res.as_ref().map_err(Clone::clone)
}

fn into_c_json(value: Value) -> *mut c_char {
    let text = value.to_string().replace('\0', "");
    match CString::new(text) {
        Ok(cs) => cs.into_raw(),
        Err(_) => CString::new("{\"ok\":false,\"error\":\"ffi encoding error\"}")
            .map_or(std::ptr::null_mut(), CString::into_raw),
    }
}

#[cfg(feature = "demo")]
fn session_json(handle_id: u64, info: &DemoSessionInfo) -> Value {
    json!({
        "ok": true,
        "handle_id": handle_id,
        "base_url": info.base_url,
        "port": info.port,
        "auth_token": info.auth_token,
        "cookie_name": info.cookie_name,
        "ui_version": info.ui_version,
        "store_path": info.store_path,
        "store_action": info.store_action,
    })
}

fn run_ffi<F>(f: F) -> *mut c_char
where
    F: FnOnce() -> Result<Value, String>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => into_c_json(v),
        Ok(Err(err)) => into_c_json(json!({ "ok": false, "error": err })),
        Err(_) => {
            into_c_json(json!({ "ok": false, "error": "internal panic in impromptu_mobile" }))
        }
    }
}

/// Resolves the deterministic mobile UI rendering tier (`Tier3Module`, `Tier2Frame`,
/// `Tier1Declarative`, `AcMoveTimelineInspector`, or `WebHostRequiredCard`) for a
/// `MobileRenderRequest` JSON object.
///
/// # Safety
/// `request_json` must be either null or a valid pointer to a NUL-terminated
/// UTF-8 byte string for the duration of this call. Free the returned pointer
/// with [`imp_mobile_string_free`].
#[no_mangle]
pub unsafe extern "C" fn imp_mobile_resolve_ui_fallback(
    request_json: *const c_char,
) -> *mut c_char {
    run_ffi(|| {
        if request_json.is_null() {
            return Err("request_json is null".into());
        }
        // SAFETY: Caller guarantees `request_json` points to a valid NUL-terminated C string.
        let raw = unsafe { CStr::from_ptr(request_json) }
            .to_str()
            .map_err(|e| format!("request_json is not valid UTF-8: {e}"))?;
        let val: Value =
            serde_json::from_str(raw).map_err(|e| format!("parse request_json: {e}"))?;
        if has_proto_key(&val, 0) {
            return Err("request_json contains forbidden prototype key".into());
        }
        let req: MobileRenderRequest =
            serde_json::from_value(val).map_err(|e| format!("decode MobileRenderRequest: {e}"))?;
        let plan = resolve_mobile_block_render(&req);
        Ok(json!({
            "ok": true,
            "plan": plan,
        }))
    })
}

/// Starts an embedded loopback Impromptu demo server from a NUL-terminated JSON
/// configuration object (requires the `demo` Cargo feature).
///
/// # Safety
/// `config_json` must be either null or a valid pointer to a NUL-terminated
/// UTF-8 byte string for the duration of this call. Free the returned pointer
/// with [`imp_mobile_string_free`].
#[no_mangle]
pub unsafe extern "C" fn imp_mobile_demo_start(config_json: *const c_char) -> *mut c_char {
    #[cfg(feature = "demo")]
    {
        run_ffi(|| {
            if config_json.is_null() {
                return Err("config_json is null".into());
            }
            // SAFETY: Caller guarantees `config_json` points to a valid NUL-terminated C string.
            let raw = unsafe { CStr::from_ptr(config_json) }
                .to_str()
                .map_err(|e| format!("config_json is not valid UTF-8: {e}"))?;
            let cfg: EmbeddedDemoConfig =
                serde_json::from_str(raw).map_err(|e| format!("parse config_json: {e}"))?;
            let h = host()?;
            let srv = h.rt.block_on(EmbeddedDemoServer::start(cfg))?;
            let info = srv.session();
            let id = h.next_id.fetch_add(1, Ordering::SeqCst);
            let mut guard = h.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(id, srv);
            Ok(session_json(id, &info))
        })
    }
    #[cfg(not(feature = "demo"))]
    {
        let _ = config_json;
        run_ffi(|| Err("embedded demo server is disabled in production build (enable 'demo' feature)".into()))
    }
}

/// Resets the writable Demo Store for `handle_id` back to the immutable bundled
/// `demo.sqlite` and restarts the embedded loopback server.
#[no_mangle]
pub extern "C" fn imp_mobile_demo_reset(handle_id: u64) -> *mut c_char {
    #[cfg(feature = "demo")]
    {
        run_ffi(|| {
            let h = host()?;
            let mut srv = {
                let mut guard = h.sessions.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .remove(&handle_id)
                    .ok_or_else(|| format!("unknown demo handle_id {handle_id}"))?
            };
            let info = h.rt.block_on(srv.reset())?;
            let mut guard = h.sessions.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(handle_id, srv);
            Ok(session_json(handle_id, &info))
        })
    }
    #[cfg(not(feature = "demo"))]
    {
        let _ = handle_id;
        run_ffi(|| Err("embedded demo server is disabled in production build (enable 'demo' feature)".into()))
    }
}

/// Returns the live status JSON for `handle_id`.
#[no_mangle]
pub extern "C" fn imp_mobile_demo_status(handle_id: u64) -> *mut c_char {
    #[cfg(feature = "demo")]
    {
        run_ffi(|| {
            let h = host()?;
            let guard = h.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let srv = guard
                .get(&handle_id)
                .ok_or_else(|| format!("unknown demo handle_id {handle_id}"))?;
            Ok(session_json(handle_id, &srv.session()))
        })
    }
    #[cfg(not(feature = "demo"))]
    {
        let _ = handle_id;
        run_ffi(|| Err("embedded demo server is disabled in production build (enable 'demo' feature)".into()))
    }
}

/// Stops and drops the embedded demo server for `handle_id`.
#[no_mangle]
pub extern "C" fn imp_mobile_demo_stop(handle_id: u64) -> *mut c_char {
    #[cfg(feature = "demo")]
    {
        run_ffi(|| {
            let h = host()?;
            let removed = {
                let mut guard = h.sessions.lock().unwrap_or_else(|e| e.into_inner());
                guard.remove(&handle_id)
            };
            let stopped = if let Some(srv) = removed {
                h.rt.block_on(srv.shutdown());
                true
            } else {
                false
            };
            Ok(json!({ "ok": true, "stopped": stopped }))
        })
    }
    #[cfg(not(feature = "demo"))]
    {
        let _ = handle_id;
        run_ffi(|| Err("embedded demo server is disabled in production build (enable 'demo' feature)".into()))
    }
}

/// Frees a NUL-terminated string allocated by any `imp_mobile_*` entrypoint.
///
/// # Safety
/// `ptr` must be either null or a pointer returned once by an `imp_mobile_*`
/// function in this library and not previously freed.
#[no_mangle]
pub unsafe extern "C" fn imp_mobile_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was produced by `CString::into_raw` in `into_c_json` and is non-null.
        let _ = unsafe { CString::from_raw(ptr) };
    }
}
