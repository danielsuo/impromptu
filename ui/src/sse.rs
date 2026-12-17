//! SSE event streaming (`/api/events`, `/api/agents/{id}/trajectory`), trace tailer, and sandboxed `/widget_frame`.

use crate::multistore::{
    mounted_stores_json, resolve_stores_filter, tag_value_store_id, MountedStore,
};
use crate::server::{blocking, hdr, parse_u64, req_str, ActiveStore, ApiErr, AppState};
use crate::compute_ui_version;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{self, HeaderName};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{sse::*, IntoResponse, Response};
use impromptu_store::{
    opt_trimmed, pubsub::event_matches_handles, validate_identifier, Handle, Store,
};
use crate::trace_rpc::TraceEntry;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch, Notify};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

use base64::Engine;
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::sync::atomic::{AtomicU64, Ordering};

static FRAME_NONCE_SEQ: AtomicU64 = AtomicU64::new(1);

fn generate_frame_nonce() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        let mut h = Sha256::new();
        h.update(FRAME_NONCE_SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.update(d.as_nanos().to_le_bytes());
        }
        let digest = h.finalize();
        bytes.copy_from_slice(&digest[..16]);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

const WIDGET_FRAME_CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-__NONCE__' blob:; style-src 'unsafe-inline'; img-src data: blob:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'";

fn build_widget_frame_csp(nonce: &str) -> String {
    WIDGET_FRAME_CSP_TEMPLATE.replace("__NONCE__", nonce)
}

const WIDGET_FRAME_HTML: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><style id="imp-tokens-css">/*__IMP_TOKENS_CSS__*/</style><style>
  @layer overrides {
    :root { color-scheme: light dark; }
    html, body { margin: 0; padding: 0; font: 400 var(--imp-fs-sm, 13px)/1.45 var(--imp-font-sans, ui-sans-serif, system-ui, sans-serif); color: var(--fg); background: transparent; }
    #root { width: 100%; box-sizing: border-box; padding: 6px; }
  }
</style></head>
<body><div id="root"></div><script id="imp-sdk-bundle" type="application/json">__IMP_SDK_BUNDLE__</script><script nonce="__IMP_NONCE__">
(() => {
  const clearNonce = (el) => {
    if (!el) return;
    try { el.nonce = ''; } catch {}
    try { el.removeAttribute('nonce'); } catch {}
  };
  const curScript = document.currentScript;
  const BOOT_NONCE = curScript ? (curScript.nonce || curScript.getAttribute('nonce') || '') : '';
  if (curScript) {
    clearNonce(curScript);
    curScript.remove();
  }
  let channelId = null;
  window.addEventListener('error', (ev) => {
    window.parent.postMessage({
      type: 'widget.error',
      id: channelId,
      error: (ev && ev.message) ? String(ev.message) : 'script error',
      filename: ev && ev.filename ? String(ev.filename) : '',
      lineno: ev && ev.lineno ? Number(ev.lineno) : 0,
    }, '*');
  });
  window.addEventListener('unhandledrejection', (ev) => {
    const r = ev && ev.reason;
    window.parent.postMessage({
      type: 'widget.error',
      id: channelId,
      error: r && r.message ? String(r.message) : String(r || 'unhandled rejection'),
    }, '*');
  });
  window.addEventListener('securitypolicyviolation', (ev) => {
    window.parent.postMessage({
      type: 'widget.csp_violation',
      id: channelId,
      directive: ev ? String(ev.violatedDirective || '') : '',
      blocked: ev ? String(ev.blockedURI || '') : '',
    }, '*');
  });

  let origCreateObjectURL = typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function'
    ? URL.createObjectURL.bind(URL)
    : null;
  let blobLocked = false;
  const lockBlobApi = () => {
    if (blobLocked) return;
    blobLocked = true;
    const lockedFn = function lockedBlobUrlApi() {
      throw new TypeError('URL.createObjectURL is locked in /widget_frame');
    };
    for (const ctor of [globalThis.URL, globalThis.webkitURL]) {
      if (!ctor) continue;
      for (const prop of ['createObjectURL', 'revokeObjectURL']) {
        try {
          Object.defineProperty(ctor, prop, {
            value: lockedFn,
            writable: false,
            configurable: false,
            enumerable: true,
          });
        } catch {}
      }
    }
  };

  // Strictly ordered: construct @imp/* blob: URLs and insert <script type="importmap">
  // BEFORE any <script type="module"> is created.
  const bundleEl = document.getElementById('imp-sdk-bundle');
  let sdkMap = null;
  if (bundleEl) {
    try {
      const parsed = JSON.parse(bundleEl.textContent || '{}');
      bundleEl.remove();
      if (parsed && typeof parsed === 'object' && origCreateObjectURL) {
        const imports = {};
        for (const [spec, code] of Object.entries(parsed)) {
          if (typeof code === 'string') {
            imports[spec] = origCreateObjectURL(new Blob([code], { type: 'text/javascript' }));
          }
        }
        const im = document.createElement('script');
        im.type = 'importmap';
        if (BOOT_NONCE) im.nonce = BOOT_NONCE;
        im.textContent = JSON.stringify({ imports });
        document.head.appendChild(im);
        clearNonce(im);
        sdkMap = imports;
      }
    } catch {
      try { bundleEl.remove(); } catch {}
    }
  }

  let currentTables = {};
  let currentState = {};
  let currentThemeMode = 'system';
  let currentTheme = 'light';
  let currentDensity = 'default';
  let currentTokens = {};
  let currentSurfaceId = '';
  let currentCapabilities = [];
  let currentSelections = {};
  let lastSelection = null;
  let activeDestroy = null;
  let activeUpdate = null;
  const listeners = new Set();
  const themeListeners = new Set();
  const selectionListeners = new Set();
  const pendingActions = new Map();
  let reqSeq = 0;
  let inited = false;
  const root = document.getElementById('root');
  const notify = (ev) => {
    for (const cb of listeners) {
      try { cb(ev); } catch {}
    }
  };
  const appliedTokenKeys = new Set();
  const applyTheme = (msg) => {
    if (!msg || typeof msg !== 'object') return;
    const dt = (msg.dataTheme === 'light' || msg.dataTheme === 'dark')
      ? msg.dataTheme
      : ((msg.theme === 'light' || msg.theme === 'dark') ? msg.theme : null);
    const hasThemeInfo =
      dt !== null ||
      msg.theme === 'system' ||
      msg.resolvedTheme === 'light' ||
      msg.resolvedTheme === 'dark' ||
      msg.dataTheme === null ||
      msg.dataTheme === '';
    if (hasThemeInfo) {
      if (dt) {
        document.documentElement.setAttribute('data-theme', dt);
      } else if (msg.theme === 'system' || msg.dataTheme === null || msg.dataTheme === '') {
        document.documentElement.removeAttribute('data-theme');
      }
      if (typeof msg.theme === 'string' && msg.theme.length > 0) {
        currentThemeMode = msg.theme;
      }
      if (msg.resolvedTheme === 'dark' || msg.resolvedTheme === 'light') {
        currentTheme = msg.resolvedTheme;
      } else if (dt === 'dark' || dt === 'light') {
        currentTheme = dt;
      }
    }
    if (msg.density === 'compact' || msg.density === 'comfortable') {
      currentDensity = msg.density;
      document.documentElement.setAttribute('data-density', msg.density);
    } else if (msg.density === 'default' || msg.density === null || msg.density === '') {
      currentDensity = 'default';
      document.documentElement.removeAttribute('data-density');
    }
    const hasTokens = Boolean(msg.tokens && typeof msg.tokens === 'object');
    if (hasTokens) {
      for (const oldKey of appliedTokenKeys) {
        document.documentElement.style.removeProperty(oldKey);
      }
      appliedTokenKeys.clear();
      const nextTokens = {};
      for (const [k, v] of Object.entries(msg.tokens)) {
        if (typeof k === 'string' && k.startsWith('--') && typeof v === 'string' && !/[;{}]/.test(v)) {
          document.documentElement.style.setProperty(k, v);
          appliedTokenKeys.add(k);
          nextTokens[k] = v;
        }
      }
      currentTokens = nextTokens;
    }
    if (!hasThemeInfo && !hasTokens) return;
    const detail = {
      theme: currentThemeMode,
      resolvedTheme: currentTheme,
      density: currentDensity,
      tokens: currentTokens
    };
    for (const cb of themeListeners) {
      try { cb(currentTheme); } catch {}
    }
    notify({ type: 'theme', ...detail });
    window.dispatchEvent(new CustomEvent('imp-widget-theme', { detail }));
  };
  const ACTION_TIMEOUT_MS = 15000;
  const startPending = (reqId, sendFn) => {
    if (!channelId) return Promise.resolve({ ok: false, error: 'widget not initialized' });
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        if (pendingActions.delete(reqId)) {
          resolve({ ok: false, error: 'widget bridge request timed out' });
        }
      }, ACTION_TIMEOUT_MS);
      pendingActions.set(reqId, (res) => {
        clearTimeout(timer);
        resolve(res);
      });
      sendFn();
    });
  };
  window.IMP_WIDGET = {
    action(cmd, payload) {
      const reqId = 'wa-' + (++reqSeq);
      return startPending(reqId, () => {
        window.parent.postMessage({ type: 'widget.action', id: channelId, reqId, cmd: String(cmd || ''), payload: payload || {} }, '*');
      });
    },
    callTool(tool, args, opts) {
      const reqId = 'wt-' + (++reqSeq);
      const o = (opts && typeof opts === 'object') ? opts : {};
      return startPending(reqId, () => {
        window.parent.postMessage({
          type: 'widget.call_tool',
          id: channelId,
          reqId,
          tool: String(tool || ''),
          args: args === undefined ? {} : args,
          door: o.door === 'two-way' ? 'two-way' : 'one-way',
          ...(o.confirm && typeof o.confirm === 'object' ? { confirm: o.confirm } : {}),
          ...(o.target && typeof o.target === 'object' ? { target: o.target } : {}),
        }, '*');
      });
    },
    confirmOneWay(req) {
      const reqId = 'wc-' + (++reqSeq);
      return startPending(reqId, () => {
        window.parent.postMessage({ type: 'widget.action', id: channelId, reqId, cmd: 'confirm_one_way', payload: req || {} }, '*');
      });
    },
    emit(kind, payload) {
      if (!channelId) return;
      window.parent.postMessage({ type: 'widget.emit', id: channelId, kind: String(kind || ''), payload: payload || {} }, '*');
    },
    store(action, params) {
      if (typeof action !== 'string' || !action) {
        return { ...currentTables };
      }
      const reqId = 'ws-' + (++reqSeq);
      return startPending(reqId, () => {
        window.parent.postMessage({ type: 'widget.store_rpc', id: channelId, reqId, action, params: params || {} }, '*');
      });
    },
    table(name) {
      const rows = currentTables[String(name || '')];
      return Array.isArray(rows) ? rows : [];
    },
    getState() {
      return { ...currentState };
    },
    setState(patch) {
      if (patch && typeof patch === 'object') {
        currentState = { ...currentState, ...patch };
      }
    },
    onTheme(cb) {
      if (typeof cb !== 'function') return () => {};
      themeListeners.add(cb);
      try { cb(currentTheme); } catch {}
      return () => themeListeners.delete(cb);
    },
    onUpdate(cb) {
      if (typeof cb !== 'function') return () => {};
      listeners.add(cb);
      if (inited) {
        try { cb({ type: 'init', tables: { ...currentTables } }); } catch {}
      }
      return () => listeners.delete(cb);
    },
    select(sel) {
      if (!sel || typeof sel !== 'object' || typeof sel.kind !== 'string' || !sel.kind.trim()) return;
      const canSel = currentCapabilities.includes('ui.select') || currentCapabilities.includes('ui.*');
      const norm = {
        kind: String(sel.kind).trim().slice(0, 64),
        id: typeof sel.id === 'string' ? sel.id.slice(0, 256) : String(sel.id ?? '').slice(0, 256),
        ...(typeof sel.label === 'string' && sel.label ? { label: sel.label.slice(0, 256) } : {}),
        ...(currentSurfaceId ? { surfaceId: currentSurfaceId.slice(0, 128) } : {}),
        ts: typeof sel.ts === 'number' ? sel.ts : Date.now(),
      };
      if (canSel) {
        if (norm.id) {
          currentSelections[norm.kind] = norm;
          lastSelection = norm;
        } else {
          delete currentSelections[norm.kind];
          if (lastSelection && lastSelection.kind === norm.kind) {
            const vals = Object.values(currentSelections);
            lastSelection = vals.length > 0 ? vals[vals.length - 1] : null;
          }
        }
        for (const cb of selectionListeners) {
          try { cb(norm); } catch {}
        }
      }
      if (channelId) {
        window.parent.postMessage({ type: 'widget.select', id: channelId, selection: norm }, '*');
      }
    },
    getSelection(kind) {
      const k = typeof kind === 'string' ? kind.trim() : '';
      return k ? (currentSelections[k] || null) : lastSelection;
    },
    onSelect(cb, filter) {
      if (typeof cb !== 'function') return () => {};
      const fKind = typeof filter === 'string' ? filter.trim() : (filter && typeof filter.kind === 'string' ? filter.kind.trim() : '');
      const replay = typeof filter === 'object' && filter !== null ? filter.replayLatest !== false : true;
      const wrapped = (sel) => {
        if (!fKind || (sel && sel.kind === fKind)) cb(sel);
      };
      selectionListeners.add(wrapped);
      if (replay) {
        const cur = fKind ? currentSelections[fKind] : lastSelection;
        if (cur) { try { cb(cur); } catch {} }
      }
      return () => selectionListeners.delete(wrapped);
    }
  };
  const ro = typeof ResizeObserver === 'function' ? new ResizeObserver(() => {
    if (!channelId) return;
    window.parent.postMessage({ type: 'widget.resize', id: channelId, height: Math.ceil(document.documentElement.scrollHeight) }, '*');
  }) : null;
  if (ro) ro.observe(root);

  const mountEsmGuest = (moduleJs, env) => {
    if (typeof activeDestroy === 'function') {
      try { activeDestroy(); } catch {}
      activeDestroy = null;
      activeUpdate = null;
    }
    if (!origCreateObjectURL) {
      lockBlobApi();
      return;
    }
    const guestUrl = origCreateObjectURL(new Blob([String(moduleJs)], { type: 'text/javascript' }));
    const runEvent = '__imp_esm_' + Math.random().toString(36).slice(2) + '_' + (++reqSeq);
    const runnerCode =
      'import * as m from ' + JSON.stringify(guestUrl) + ';\n' +
      'window.dispatchEvent(new CustomEvent(' + JSON.stringify(runEvent) + ', { detail: { ok: true, mod: m } }));\n';
    const runnerUrl = origCreateObjectURL(new Blob([runnerCode], { type: 'text/javascript' }));

    // Permanently seal URL.createObjectURL before executing any guest module code.
    origCreateObjectURL = null;
    lockBlobApi();

    window.addEventListener(runEvent, async (ev) => {
      const mod = ev && ev.detail ? ev.detail.mod : null;
      const mountFn = mod && (typeof mod.mount === 'function' ? mod.mount : (typeof mod.default === 'function' ? mod.default : null));
      if (!mountFn) {
        if (channelId) {
          window.parent.postMessage({ type: 'widget.error', id: channelId, error: 'ESM widget missing export mount(root, env)' }, '*');
        }
        return;
      }
      try {
        const handle = await mountFn(root, env);
        if (typeof handle === 'function') {
          activeDestroy = handle;
        } else if (handle && typeof handle === 'object') {
          if (typeof handle.destroy === 'function') activeDestroy = handle.destroy;
          if (typeof handle.update === 'function') activeUpdate = handle.update;
        }
        if (channelId) {
          window.parent.postMessage({ type: 'widget.esm_mounted', id: channelId }, '*');
          window.parent.postMessage({ type: 'widget.resize', id: channelId, height: Math.ceil(document.documentElement.scrollHeight) }, '*');
        }
      } catch (err) {
        if (channelId) {
          window.parent.postMessage({ type: 'widget.error', id: channelId, error: err && err.message ? String(err.message) : String(err) }, '*');
        }
      }
    }, { once: true });

    const modScript = document.createElement('script');
    modScript.type = 'module';
    if (BOOT_NONCE) modScript.nonce = BOOT_NONCE;
    modScript.src = runnerUrl;
    modScript.addEventListener('error', () => {
      if (channelId) {
        window.parent.postMessage({ type: 'widget.error', id: channelId, error: 'Failed to load ESM widget module' }, '*');
      }
    }, { once: true });
    document.body.appendChild(modScript);
    clearNonce(modScript);
  };

  const mountLegacyHtml = (htmlStr) => {
    origCreateObjectURL = null;
    lockBlobApi();
    const tpl = document.createElement('template');
    tpl.innerHTML = String(htmlStr);
    const scripts = Array.from(tpl.content.querySelectorAll('script'));
    for (const oldScript of scripts) oldScript.remove();
    root.appendChild(tpl.content);
    for (const oldScript of scripts) {
      const s = document.createElement('script');
      if (oldScript.type) s.type = oldScript.type;
      if (BOOT_NONCE) s.nonce = BOOT_NONCE;
      s.textContent = oldScript.textContent || '';
      root.appendChild(s);
      clearNonce(s);
    }
  };

  window.addEventListener('message', (ev) => {
    if (ev.source !== window.parent) return;
    const msg = ev.data;
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'widget.theme') {
      applyTheme(msg);
      return;
    }
    if (msg.type === 'widget.init') {
      channelId = msg.id || null;
      currentSurfaceId = typeof msg.surfaceId === 'string' ? msg.surfaceId : '';
      currentCapabilities = Array.isArray(msg.capabilities) ? msg.capabilities.map(String) : [];
      currentTables = (msg.tables && typeof msg.tables === 'object') ? msg.tables : {};
      currentSelections = (msg.selections && typeof msg.selections === 'object') ? { ...msg.selections } : {};
      const selVals = Object.values(currentSelections);
      lastSelection = selVals.length > 0 ? selVals[selVals.length - 1] : null;
      inited = true;
      if (msg.theme || msg.dataTheme !== undefined || msg.density !== undefined || msg.tokens) {
        applyTheme(msg);
      }
      root.textContent = '';
      if (msg.css) {
        const st = document.createElement('style');
        st.textContent = String(msg.css);
        root.appendChild(st);
      }
      if (typeof msg.moduleJs === 'string' && msg.moduleJs.length > 0) {
        const env = Object.freeze({
          surfaceId: String(msg.surfaceId || channelId || 'widget'),
          widgetId: msg.widgetId ? String(msg.widgetId) : undefined,
          storeId: msg.storeId ? String(msg.storeId) : undefined,
          theme: currentTheme,
          density: msg.density || currentDensity || 'default',
          capabilities: Object.freeze(Array.isArray(msg.capabilities) ? msg.capabilities.map(String) : []),
        });
        mountEsmGuest(msg.moduleJs, env);
      } else if (msg.html) {
        mountLegacyHtml(msg.html);
      } else {
        origCreateObjectURL = null;
        lockBlobApi();
      }
      notify({ type: 'init', tables: { ...currentTables } });
      if (channelId) {
        window.parent.postMessage({ type: 'widget.resize', id: channelId, height: Math.ceil(document.documentElement.scrollHeight) }, '*');
      }
      return;
    }
    if (msg.id && channelId && msg.id !== channelId) return;
    if (msg.type === 'widget.store') {
      currentTables = (msg.tables && typeof msg.tables === 'object') ? msg.tables : {};
      const detail = { type: 'store', tables: { ...currentTables }, event: msg.event || null };
      if (typeof activeUpdate === 'function') {
        try { activeUpdate(detail); } catch {}
      }
      notify(detail);
      window.dispatchEvent(new CustomEvent('imp-widget-store', { detail }));
    } else if (msg.type === 'widget.event') {
      const detail = { type: 'event', tables: { ...currentTables }, event: msg.event || null };
      if (typeof activeUpdate === 'function') {
        try { activeUpdate(detail); } catch {}
      }
      notify(detail);
      window.dispatchEvent(new CustomEvent('imp-widget-event', { detail: msg.event || null }));
    } else if (msg.type === 'widget.selection' && msg.selection && typeof msg.selection === 'object') {
      const sel = msg.selection;
      const kind = typeof sel.kind === 'string' ? sel.kind.trim() : '';
      if (kind) {
        if (sel.id) {
          currentSelections[kind] = sel;
          lastSelection = sel;
        } else {
          delete currentSelections[kind];
          if (lastSelection && lastSelection.kind === kind) {
            const vals = Object.values(currentSelections);
            lastSelection = vals.length > 0 ? vals[vals.length - 1] : null;
          }
        }
        for (const cb of selectionListeners) {
          try { cb(sel); } catch {}
        }
        if (typeof activeUpdate === 'function') {
          try { activeUpdate({ type: 'selection', selection: sel }); } catch {}
        }
        notify({ type: 'selection', selection: sel });
        window.dispatchEvent(new CustomEvent('imp-widget-selection', { detail: sel }));
      }
    } else if (msg.type === 'widget.error') {
      window.dispatchEvent(new CustomEvent('imp-widget-error', { detail: msg.error || 'Widget error' }));
    } else if (msg.type === 'widget.action_result' && msg.reqId) {
      const resolve = pendingActions.get(msg.reqId);
      if (resolve) {
        pendingActions.delete(msg.reqId);
        resolve({
          ok: !!msg.ok,
          data: msg.data,
          error: msg.error,
          ...(msg.cancelled ? { cancelled: true } : {}),
          ...(msg.door ? { door: msg.door } : {}),
        });
      }
    }
  });
  window.parent.postMessage({ type: 'widget.ready', importmap: Boolean(sdkMap) }, '*');
})();
</script></body></html>"#;

pub(crate) async fn handle_widget_frame(State(s): State<AppState>) -> Response {
    let tokens_css = crate::hot_reload::read_asset(
        s.cfg.frontend_dir.as_deref(),
        "/tokens.css",
        &s.cfg.extra_widgets,
    )
    .map(|(_, _, b)| String::from_utf8_lossy(&b).into_owned())
    .unwrap_or_else(|| include_str!("../assets/tokens.css").to_string());
    let safe_css = tokens_css.replace("</style>", "<\\/style>");
    let sdk_bundle = crate::tmux_ui::widget_frame_sdk_bundle(
        s.cfg.frontend_dir.as_deref(),
        &tokens_css,
    );
    let sdk_json = serde_json::to_string(&sdk_bundle)
        .unwrap_or_else(|_| "{}".to_string())
        .replace("</", "<\\/");
    let nonce = generate_frame_nonce();
    let csp = build_widget_frame_csp(&nonce);
    let html = WIDGET_FRAME_HTML
        .replacen("/*__IMP_TOKENS_CSS__*/", &safe_css, 1)
        .replacen("__IMP_SDK_BUNDLE__", &sdk_json, 1)
        .replacen("__IMP_NONCE__", &nonce, 1);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
            (header::CONTENT_SECURITY_POLICY, csp),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::REFERRER_POLICY, "no-referrer".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        html,
    )
        .into_response()
}

fn spawn_sse<Fut: Future<Output = Result<(), ()>> + Send + 'static>(
    f: impl FnOnce(mpsc::Sender<Result<Event, Infallible>>) -> Fut + Send + 'static,
) -> Response {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let _ = f(tx).await;
    });
    let ka = KeepAlive::new()
        .interval(Duration::from_secs(15))
        .text("keepalive");
    let sse = Sse::new(ReceiverStream::new(rx)).keep_alive(ka);
    ([(HeaderName::from_static("x-accel-buffering"), "no")], sse).into_response()
}

fn parse_sse_since(qs: Option<&str>, hdrs: &HeaderMap) -> Result<Option<u64>, ApiErr> {
    let pair = qs
        .map(|s| ("since query", s))
        .or_else(|| hdr(hdrs, "last-event-id").map(|s| ("Last-Event-ID", s.trim())));
    pair.map(|(l, s)| parse_u64(l, s)).transpose()
}

async fn sse_send(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    id: Option<i64>,
    name: &str,
    data: &impl serde::Serialize,
) -> Result<(), ()> {
    let mut ev = Event::default().event(name);
    if let Some(s) = id {
        ev = ev.id(s.to_string());
    }
    match ev.json_data(data) {
        Ok(f) => tx.send(Ok(f)).await.map_err(|_| ()),
        Err(_) => Ok(()),
    }
}

pub(crate) fn spawn_trace_tailer(
    mut active_rx: watch::Receiver<ActiveStore>,
    plugin_host: std::sync::Arc<impromptu_host::plugin::PluginHost>,
    trace_tx: broadcast::Sender<TraceEntry>,
    trace_wake: Arc<Notify>,
    trace_ready: watch::Sender<u64>,
    poll_iv: Duration,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        let mut active = active_rx.borrow_and_update().clone();
        let mut cursor: Option<crate::TraceCursor> = None;
        loop {
            if trace_tx.receiver_count() == 0 {
                cursor = None;
                let _ = trace_ready.send(0);
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = trace_wake.notified() => continue,
                    res = active_rx.changed() => {
                        if res.is_err() { break; }
                        active = active_rx.borrow_and_update().clone();
                        continue;
                    }
                }
            }
            if cursor.is_none() {
                cursor = Some(crate::init_trace_cursor(&plugin_host, &active.store_path).await);
                let _ = trace_ready.send(active.generation);
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                res = active_rx.changed() => {
                    if res.is_err() { break; }
                    let next = active_rx.borrow_and_update().clone();
                    if next.generation != active.generation {
                        active = next;
                        cursor = None;
                    }
                }
                _ = tokio::time::sleep(poll_iv) => {
                    if trace_tx.receiver_count() == 0 {
                        continue;
                    }
                    if let Some(mut cur) = cursor.take() {
                        let entries =
                            crate::poll_trace_cursor(&plugin_host, &active.store_path, &mut cur)
                                .await;
                        cursor = Some(cur);
                        for entry in entries {
                            let _ = trace_tx.send(entry);
                        }
                    }
                }
            }
        }
    });
}

fn parse_sse_handles(q: &HashMap<String, String>) -> Result<Option<Vec<Handle>>, ApiErr> {
    match q.get("handles").map(String::as_str) {
        Some(r) if !r.split(',').any(|p| p.trim() == "*") => Ok(Some(
            r.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| Handle::parse(p).map_err(ApiErr::bad))
                .collect::<Result<Vec<_>, _>>()?,
        )),
        _ => Ok(None),
    }
}

struct SseStoreCursor {
    store_id: String,
    store: Store,
    last_seq: u64,
    cancel: CancellationToken,
}

fn spawn_store_push_bridge(
    store_id: String,
    store: &Store,
    hf: Option<&[Handle]>,
    wake_tx: mpsc::Sender<String>,
    parent_stop: &CancellationToken,
) -> CancellationToken {
    let cancel = parent_stop.child_token();
    let sub = hf.map_or_else(|| store.subscribe_all().ok(), |hs| store.subscribe(hs).ok());
    if let Some(mut push_sub) = sub {
        let tok = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tok.cancelled() => break,
                    msg = push_sub.recv() => {
                        if msg.is_none() { break; }
                        let _ = wake_tx.try_send(store_id.clone());
                    }
                }
            }
        });
    }
    cancel
}

struct SseCursors {
    entries: Vec<SseStoreCursor>,
    wake_tx: mpsc::Sender<String>,
    stream_stop: CancellationToken,
}

impl SseCursors {
    fn new(wake_tx: mpsc::Sender<String>, stream_stop: CancellationToken) -> Self {
        Self {
            entries: Vec::new(),
            wake_tx,
            stream_stop,
        }
    }

    fn sync(&mut self, mounted: &[MountedStore], c: &SseLoopCtx, init_since: Option<u64>) {
        let allowed = |sid: &str| {
            c.stores_filter
                .as_deref()
                .is_none_or(|f| f.iter().any(|x| x == sid))
        };
        self.entries.retain(|cur| {
            let keep = allowed(&cur.store_id) && mounted.iter().any(|m| m.store_id == cur.store_id);
            if !keep {
                cur.cancel.cancel();
            }
            keep
        });
        for m in mounted {
            if !allowed(&m.store_id) || self.entries.iter().any(|cur| cur.store_id == m.store_id) {
                continue;
            }
            let last_seq = match init_since {
                Some(s) if c.stores_filter.is_some() || m.store_id == c.active_store_id => s,
                _ => m.store.head_seq().unwrap_or(0),
            };
            let cancel = spawn_store_push_bridge(
                m.store_id.clone(),
                &m.store,
                c.hf.as_deref(),
                self.wake_tx.clone(),
                &self.stream_stop,
            );
            self.entries.push(SseStoreCursor {
                store_id: m.store_id.clone(),
                store: m.store.clone(),
                last_seq,
                cancel,
            });
        }
    }
}

const DEFAULT_SSE_RESYNC_MAX_GAP: u64 = 200;

fn sse_resync_max_gap() -> u64 {
    std::env::var("IMP_SSE_RESYNC_MAX_GAP")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_SSE_RESYNC_MAX_GAP)
}

async fn emit_resync_if_needed(
    cursor: &mut SseStoreCursor,
    requested_since: u64,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    lagged_reason: Option<&str>,
) -> Result<bool, ()> {
    let s = cursor.store.clone();
    let Ok(head_seq) = blocking(move || Ok(s.head_seq()?)).await else {
        return Err(());
    };
    let max_gap = sse_resync_max_gap();
    let reason = if let Some(r) = lagged_reason {
        Some(r)
    } else if requested_since > head_seq {
        Some("cursor_ahead")
    } else if head_seq.saturating_sub(requested_since) > max_gap {
        Some("gap_exceeded")
    } else {
        None
    };
    let Some(reason) = reason else {
        return Ok(false);
    };
    cursor.last_seq = head_seq;
    let payload = json!({
        "store_id": cursor.store_id,
        "requested_since": requested_since,
        "head_seq": head_seq,
        "max_gap": max_gap,
        "reason": reason,
    });
    sse_send(tx, Some(head_seq as i64), "resync", &payload).await?;
    Ok(true)
}

async fn drain_store_cursor(
    cursor: &mut SseStoreCursor,
    hf: Option<&[Handle]>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let since = cursor.last_seq;
    if emit_resync_if_needed(cursor, since, tx, None).await? {
        return Ok(());
    }
    let cap = (sse_resync_max_gap() as usize).clamp(1, 2000);
    let s = cursor.store.clone();
    let Ok(events) = blocking(move || Ok(s.events_since(since, Some(cap))?)).await else {
        return Err(());
    };
    for ev in &events {
        cursor.last_seq = cursor.last_seq.max(ev.seq);
        if crate::tmux_ui::is_tmux_state_event(ev) {
            continue;
        }
        if hf.as_ref().is_none_or(|f| event_matches_handles(ev, f)) {
            if let Ok(val) = serde_json::to_value(ev) {
                let tagged = tag_value_store_id(val, &cursor.store_id);
                sse_send(tx, Some(ev.seq as i64), "store_event", &tagged).await?;
                if ev.kind == crate::ui_construct::UI_CONSTRUCT_EVENT_KIND && !ev.payload.is_null() {
                    let ctagged = tag_value_store_id(ev.payload.clone(), &cursor.store_id);
                    sse_send(tx, Some(ev.seq as i64), "ui_construct", &ctagged).await?;
                }
            }
        }
    }
    if events.len() >= cap {
        let s2 = cursor.store.clone();
        if let Ok(head_seq) = blocking(move || Ok(s2.head_seq()?)).await {
            if head_seq > cursor.last_seq {
                let _ = emit_resync_if_needed(cursor, since, tx, Some("lagged")).await?;
            }
        }
    }
    Ok(())
}

struct SseLoopCtx {
    _sse_guard: crate::api_presence::SseConnGuard,
    stop: CancellationToken,
    rx: watch::Receiver<ActiveStore>,
    mounted_rx: watch::Receiver<Vec<MountedStore>>,
    fe_rx: watch::Receiver<u64>,
    upd_rx: watch::Receiver<crate::upgrade::UpdateStatus>,
    upg_ev_rx: broadcast::Receiver<(String, serde_json::Value)>,
    trace_rx: broadcast::Receiver<TraceEntry>,
    plugin_host: std::sync::Arc<impromptu_host::plugin::PluginHost>,
    plugin_status_rx: watch::Receiver<u64>,
    stores_filter: Option<Vec<String>>,
    active_store_id: String,
    init_mounted: Vec<MountedStore>,
    init_since: Option<u64>,
    hf: Option<Vec<Handle>>,
    agent_filter: Option<String>,
    fe_dir: Option<std::path::PathBuf>,
    extra_widgets: Vec<&'static str>,
    hot_reload: bool,
    poll: Duration,
    ready: serde_json::Value,
    active_gen: u64,
}

async fn run_sse_loop(
    mut c: SseLoopCtx,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let stream_stop = c.stop.child_token();
    let (wake_tx, mut wake_rx) = mpsc::channel::<String>(128);
    let mut cursors = SseCursors::new(wake_tx, stream_stop.clone());
    cursors.sync(&c.init_mounted, &c, c.init_since);
    sse_send(&tx, None, "ready", &c.ready).await?;
    if c.init_since.is_some() {
        for cur in &mut cursors.entries {
            drain_store_cursor(cur, c.hf.as_deref(), &tx).await?;
        }
    }
    loop {
        tokio::select! {
            _ = c.stop.cancelled() => break,
            _ = tx.closed() => break,
            res = c.rx.changed() => {
                if res.is_err() { break; }
                let next = c.rx.borrow_and_update().clone();
                if next.generation != c.active_gen {
                    c.active_gen = next.generation;
                    c.active_store_id = next.store_id.clone();
                    let Ok(seq) = next.store.head_seq() else { break };
                    let cur_mounted = c.mounted_rx.borrow_and_update().clone();
                    cursors.sync(&cur_mounted, &c, None);
                    if let Some(cur) = cursors.entries.iter_mut().find(|x| x.store_id == c.active_store_id) { cur.last_seq = seq; }
                    let chg = json!({ "store_id": c.active_store_id, "store_path": next.store_path.display().to_string(), "seq": seq });
                    sse_send(&tx, None, "store_changed", &chg).await?;
                }
            }
            res = c.mounted_rx.changed() => {
                if res.is_err() { break; }
                let cur_mounted = c.mounted_rx.borrow_and_update().clone();
                cursors.sync(&cur_mounted, &c, None);
            }
            res = c.fe_rx.changed() => {
                if res.is_err() { break; }
                let ev = json!({
                    "generation": *c.fe_rx.borrow_and_update(),
                    "ui_version": compute_ui_version(c.fe_dir.as_deref(), None, &c.extra_widgets),
                    "hot_reload": c.hot_reload,
                });
                sse_send(&tx, None, "frontend_reload", &ev).await?;
            }
            res = c.upd_rx.changed() => {
                if res.is_err() { break; }
                let next = c.upd_rx.borrow_and_update().clone();
                sse_send(&tx, None, "update_available", &next).await?;
            }
            res = c.plugin_status_rx.changed() => {
                if res.is_err() { break; }
                let _ = *c.plugin_status_rx.borrow_and_update();
                let payload = json!({
                    "statuses": c.plugin_host.statuses(),
                    "lock_held": c.plugin_host.lock_held(),
                });
                sse_send(&tx, None, "plugin_status", &payload).await?;
            }
            res = c.upg_ev_rx.recv() => {
                match res {
                    Ok((kind, payload)) => sse_send(&tx, None, &kind, &payload).await?,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            res = c.trace_rx.recv() => {
                match res {
                    Ok(entry) => {
                        if c.agent_filter.as_deref().is_none_or(|a| a == entry.agent_id) {
                            sse_send(&tx, None, "trace_delta", &entry).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => sse_send(&tx, None, "trace_reset", &json!({})).await?,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            Some(first_sid) = wake_rx.recv() => {
                let mut dirty = HashSet::from([first_sid]);
                while let Ok(sid) = wake_rx.try_recv() { dirty.insert(sid); }
                for cur in &mut cursors.entries {
                    if dirty.contains(&cur.store_id) { drain_store_cursor(cur, c.hf.as_deref(), &tx).await?; }
                }
            }
            _ = tokio::time::sleep(c.poll) => {
                for cur in &mut cursors.entries { drain_store_cursor(cur, c.hf.as_deref(), &tx).await?; }
            }
        }
    }
    stream_stop.cancel();
    Ok(())
}

pub(crate) async fn handle_get_events(
    State(state): State<AppState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let hf = parse_sse_handles(&q)?;
    let stores_filter = match opt_trimmed(q.get("stores").map(String::as_str)) {
        Some(raw) => Some(
            resolve_stores_filter(&state, Some(&raw))?
                .into_iter()
                .map(|m| m.store_id)
                .collect(),
        ),
        None => None,
    };
    let agent_filter = q
        .get("agent")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .map(|v| validate_identifier("principal", v))
        .transpose()?;
    let (rx, mut mounted_rx, mut fe_rx) = (
        state.active.subscribe(),
        state.mounted.subscribe(),
        state.frontend_gen.subscribe(),
    );
    let active = rx.borrow().clone();
    let init_mounted = mounted_rx.borrow_and_update().clone();
    let _ = *fe_rx.borrow_and_update();
    let init_since = parse_sse_since(q.get("since").map(String::as_str), &headers)?;
    let active_last_seq = match init_since {
        Some(s) => s,
        None => active.store.head_seq().map_err(ApiErr::bad)?,
    };
    let trace_rx = state.trace_events.subscribe();
    let mut trace_ready_rx = state.trace_ready.subscribe();
    state.trace_wake.notify_one();
    if *trace_ready_rx.borrow_and_update() < active.generation {
        let wait_ready = async {
            while *trace_ready_rx.borrow() < active.generation {
                if trace_ready_rx.changed().await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            _ = state.stop.cancelled() => return Err(ApiErr::from("server shutting down".to_string())),
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            _ = wait_ready => {}
        }
    }
    let mut upd_rx = state.update_status.subscribe();
    let _ = *upd_rx.borrow_and_update();
    let init_upd = crate::api_ops::snapshot_update_status(&state);
    let mut plugin_status_rx = state.plugin_host.subscribe_status();
    let _ = *plugin_status_rx.borrow_and_update();
    let ready = json!({
        "seq": active_last_seq,
        "active_store_id": active.store_id,
        "mounted_stores": mounted_stores_json(&init_mounted, &active.store_id),
        "boot_id": state.boot_id,
        "ui_version": compute_ui_version(state.cfg.frontend_dir.as_deref(), None, &state.cfg.extra_widgets),
        "hot_reload": state.cfg.hot_reload,
        "allow_restart": state.cfg.allow_restart,
        "construction_mode": crate::effective_construction_mode(&state.cfg),
        "upgrade_enabled": state.cfg.upgrade.enabled,
        "update_status": init_upd,
        "plugin_statuses": state.plugin_host.statuses(),
        "plugin_host_lock_held": state.plugin_host.lock_held(),
    });
    let ctx = SseLoopCtx {
        _sse_guard: state.presence.track_sse(),
        stop: state.stop.clone(),
        rx,
        mounted_rx,
        fe_rx,
        upd_rx,
        upg_ev_rx: state.upgrade_events.subscribe(),
        trace_rx,
        plugin_host: std::sync::Arc::clone(&state.plugin_host),
        plugin_status_rx,
        stores_filter,
        active_store_id: active.store_id,
        init_mounted,
        init_since,
        hf,
        agent_filter,
        fe_dir: state.cfg.frontend_dir.clone(),
        extra_widgets: state.cfg.extra_widgets.clone(),
        hot_reload: state.cfg.hot_reload,
        poll: Duration::from_millis(state.cfg.poll_ms),
        ready,
        active_gen: active.generation,
    };
    Ok(spawn_sse(move |tx| run_sse_loop(ctx, tx)))
}

pub(crate) async fn handle_get_agent_trajectory(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let agent_id = req_str("agent id", &raw_id)?;
    let su = parse_sse_since(q.get("since").map(String::as_str), &headers)?.unwrap_or(0);
    let since = i64::try_from(su).map_err(|_| ApiErr::bad("since exceeds i64"))?;
    let limit = q
        .get("limit")
        .map(|r| parse_u64("limit", r))
        .transpose()?
        .unwrap_or(200)
        .clamp(1, 500) as usize;
    let mut rx = state.active.subscribe();
    let active = rx.borrow_and_update().clone();
    let (gen0, stop, poll, store_path, plugin_host) = (
        active.generation,
        state.stop.clone(),
        Duration::from_millis(state.cfg.poll_ms),
        active.store_path,
        state.plugin_host.clone(),
    );
    Ok(spawn_sse(move |tx| async move {
        let (mut last_seq, mut init) = (since, true);
        loop {
            let tail = init && last_seq == 0;
            let rows = crate::trace_rpc::rpc_since_seq(
                &plugin_host,
                &store_path,
                last_seq,
                Some(&agent_id),
                limit,
                tail,
            )
            .await
            .unwrap_or_default();
            for r in &rows {
                last_seq = last_seq.max(r.seq);
                sse_send(&tx, Some(r.seq), "trace", r).await?;
            }
            if init {
                sse_send(
                    &tx,
                    None,
                    "ready",
                    &json!({"agent_id": agent_id, "since": last_seq}),
                )
                .await?;
                init = false;
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tx.closed() => break,
                res = rx.changed() => if res.is_err() || rx.borrow_and_update().generation != gen0 { break; },
                _ = tokio::time::sleep(poll) => {}
            }
        }
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use impromptu_store::{open_store_path, CommitOp};

    #[tokio::test]
    async fn drain_store_cursor_emits_store_event_without_duplicate_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sse_dedup.db");
        let store = open_store_path(&db).unwrap();
        store
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("n1".into()),
                        tags: vec!["note".into()],
                        owner: "tester".into(),
                        body: json!({ "title": "First" }),
                    },
                    CommitOp::PutNode {
                        id: Some("n2".into()),
                        tags: vec!["note".into()],
                        owner: "tester".into(),
                        body: json!({ "title": "Second" }),
                    },
                ],
            )
            .unwrap();

        let (tx, rx) = mpsc::channel(32);
        let mut cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            last_seq: 0,
            cancel: CancellationToken::new(),
        };
        drain_store_cursor(&mut cursor, None, &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(wire.matches("event: store_event").count(), 2, "wire={wire}");
        assert!(!wire.contains("event: refresh"), "unexpected duplicate refresh: {wire}");
        assert!(cursor.last_seq >= 2);
    }

    #[tokio::test]
    async fn drain_store_cursor_respects_handle_filter() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sse_filter.db");
        let store = open_store_path(&db).unwrap();
        store
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("n1".into()),
                    tags: vec!["note".into()],
                    owner: "tester".into(),
                    body: json!({ "title": "Unmatched" }),
                }],
            )
            .unwrap();

        let (tx, rx) = mpsc::channel(16);
        let mut cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            last_seq: 0,
            cancel: CancellationToken::new(),
        };
        let filter = vec![Handle::parse("agent:someone-else").unwrap()];
        drain_store_cursor(&mut cursor, Some(&filter), &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(wire.is_empty(), "expected no SSE events for unmatched filter, got: {wire}");
        assert!(cursor.last_seq >= 1);
    }

    #[tokio::test]
    async fn drain_store_cursor_filters_internal_tmux_state_events_and_advances_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sse_tmux_filter.db");
        let store = open_store_path(&db).unwrap();
        let eng = impromptu_tmux::TmuxEngine::from_script(crate::tmux_ui::DEFAULT_LAYOUT_TMUX)
            .unwrap();
        crate::tmux_ui::save_tmux_state_to_store(&store, eng.state()).unwrap();
        store
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("task-visible".into()),
                    tags: vec!["task".into()],
                    owner: "tester".into(),
                    body: json!({ "title": "Visible Task" }),
                }],
            )
            .unwrap();
        let expected_seq = store.head_seq().unwrap();

        let (tx, rx) = mpsc::channel(32);
        let mut cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            last_seq: 0,
            cancel: CancellationToken::new(),
        };
        drain_store_cursor(&mut cursor, None, &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(wire.matches("event: store_event").count(), 1, "wire={wire}");
        assert!(wire.contains("task-visible"), "wire={wire}");
        assert!(!wire.contains("ui_tmux_state"), "wire={wire}");
        assert_eq!(cursor.last_seq, expected_seq);
    }
}
