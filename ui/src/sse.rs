//! SSE event streaming (`/api/events`, `/api/agents/{id}/trajectory`), trace tailer, and sandboxed `/widget_frame`.

use crate::multistore::{
    mounted_stores_json, resolve_stores_filter, tag_value_store_id, MountedStore,
};
use crate::server::{blocking, hdr, parse_u64, req_str, ActiveStore, ApiErr, AppState};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{self, HeaderName};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{sse::*, IntoResponse, Response};
use impromptu_store::{
    opt_trimmed, pubsub::event_matches_handles, validate_identifier, Handle, Store,
};
use crate::trace_rpc::TraceEntry;
use serde_json::{json, Value};
use std::collections::HashMap;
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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

const WIDGET_FRAME_CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-__NONCE__' __ORIGIN__/assets/__HASH__/ui/ blob:; style-src 'unsafe-inline' __ORIGIN__/assets/__HASH__/ui/; img-src data: blob: __ORIGIN__/assets/__HASH__/ui/; font-src data: __ORIGIN__/assets/__HASH__/ui/; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'";

fn build_widget_frame_csp(nonce: &str, origin: &str, asset_hash: &str) -> String {
    WIDGET_FRAME_CSP_TEMPLATE
        .replace("__NONCE__", nonce)
        .replace("__ORIGIN__", origin)
        .replace("__HASH__", asset_hash)
}

const WIDGET_FRAME_HTML: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><style id="imp-tokens-css">/*__IMP_TOKENS_CSS__*/</style><style>
  @layer overrides {
    :root { color-scheme: light dark; }
    html, body { margin: 0; padding: 0; font: 400 var(--imp-fs-sm, 13px)/1.45 var(--imp-font-sans, ui-sans-serif, system-ui, sans-serif); color: var(--imp-fg); background: transparent; }
    #root { width: 100%; box-sizing: border-box; padding: 6px; }
  }
</style><script type="importmap" nonce="__IMP_NONCE__">__IMP_IMPORTMAP__</script></head>
<body><div id="root"></div><script nonce="__IMP_NONCE__">
(() => {
  const clearNonce = (el) => {
    if (!el) return;
    try { el.nonce = ''; } catch {}
    try { el.removeAttribute('nonce'); } catch {}
  };
  const curScript = document.currentScript;
  const BOOT_NONCE = curScript ? (curScript.nonce || curScript.getAttribute('nonce') || '') : '';
  const hasImportmap = Boolean(document.querySelector('script[type="importmap"]'));
  for (const s of document.querySelectorAll('script')) clearNonce(s);
  if (curScript) curScript.remove();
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
      if (msg.resolvedTheme === 'dark' || msg.resolvedTheme === 'light' || msg.theme === 'dark' || msg.theme === 'light') {
        const scheme = (msg.resolvedTheme === 'dark' || msg.resolvedTheme === 'light') ? msg.resolvedTheme : msg.theme;
        document.documentElement.setAttribute('data-scheme', scheme);
        document.documentElement.style.colorScheme = scheme;
      } else if (msg.theme === 'system') {
        document.documentElement.removeAttribute('data-scheme');
        document.documentElement.style.colorScheme = '';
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
  window.parent.postMessage({ type: 'widget.ready', importmap: hasImportmap }, '*');
})();
</script></body></html>"#;

pub(crate) async fn handle_widget_frame(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let origin =
        crate::frame::resolve_request_origin_with(&headers, s.cfg.allow_remote).map_err(ApiErr::bad)?;
    let overlay = crate::asset_pack::UiAssetOverlay::from_config(&s.cfg);
    let (manifest, theme_css) = blocking(move || {
        let m = crate::asset_pack::load_asset_manifest_for_overlay(&overlay)
            .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let css = crate::asset_pack::read_theme_css(&overlay);
        Ok::<_, ApiErr>((m, css))
    })
    .await?;
    let safe_css = theme_css.replace("</", "<\\/");
    let importmap_json = crate::frame::build_frame_importmap_json(&origin, &manifest);
    let nonce = generate_frame_nonce();
    let csp = build_widget_frame_csp(&nonce, &origin, &manifest.asset_manifest_hash);
    let html = WIDGET_FRAME_HTML
        .replacen("/*__IMP_TOKENS_CSS__*/", &safe_css, 1)
        .replacen("__IMP_IMPORTMAP__", &importmap_json, 1)
        .replace("__IMP_NONCE__", &nonce);
    Ok((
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
        .into_response())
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
    let mut res = sse.into_response();
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache, no-transform"),
    );
    res.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    res
}

fn parse_sse_since(qs: Option<&str>, hdrs: &HeaderMap) -> Result<Option<u64>, ApiErr> {
    let pair = qs
        .map(|s| ("since query", s))
        .or_else(|| hdr(hdrs, "last-event-id").map(|s| ("Last-Event-ID", s.trim())));
    pair.map(|(l, s)| parse_u64(l, s)).transpose()
}

async fn sse_send(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    id: Option<&str>,
    name: &str,
    data: &impl serde::Serialize,
) -> Result<(), ()> {
    let mut ev = Event::default().event(name);
    if let Some(s) = id {
        ev = ev.id(s);
    }
    match ev.json_data(data) {
        Ok(f) => tx.send(Ok(f)).await.map_err(|_| ()),
        Err(_) => Ok(()),
    }
}

pub(crate) fn spawn_trace_tailer(
    mut active_rx: watch::Receiver<ActiveStore>,
    plugin_host: std::sync::Arc<impromptu_services::plugin_host::PluginHost>,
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

#[derive(Debug, Clone, Default)]
struct RequestedStoreCursor {
    since: Option<u64>,
    store_uid: Option<String>,
    schema_version: Option<u64>,
}

/// Parses a per-store cursor vector `<store_id>.<store_uid>.<seq>[@<schema_version>],...`.
fn parse_cursor_vector(raw: &str) -> Result<HashMap<String, RequestedStoreCursor>, ApiErr> {
    let mut out = HashMap::new();
    for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut parts = entry.rsplitn(3, '.');
        let Some(seq_part) = parts.next() else {
            return Err(ApiErr::bad(format!("invalid cursor '{entry}'")));
        };
        let Some(uid_part) = parts.next().filter(|s| !s.is_empty()) else {
            return Err(ApiErr::bad(format!("invalid cursor '{entry}'")));
        };
        let Some(sid_part) = parts.next().filter(|s| !s.is_empty()) else {
            return Err(ApiErr::bad(format!("invalid cursor '{entry}'")));
        };
        let (seq_raw, schema_version) = match seq_part.split_once('@') {
            Some((s, v)) => (s, Some(parse_u64("cursor schema_version", v)?)),
            None => (seq_part, None),
        };
        let since = parse_u64("cursor seq", seq_raw)?;
        out.insert(
            sid_part.to_string(),
            RequestedStoreCursor {
                since: Some(since),
                store_uid: Some(uid_part.to_string()),
                schema_version,
            },
        );
    }
    Ok(out)
}

fn parse_sse_cursors_and_since(
    q: &HashMap<String, String>,
    hdrs: &HeaderMap,
    single_store: bool,
) -> Result<(Option<u64>, HashMap<String, RequestedStoreCursor>), ApiErr> {
    let last_id = hdr(hdrs, "last-event-id").map(str::trim).filter(|s| !s.is_empty());
    let (last_since, last_vec) = match last_id {
        Some(raw) if raw.contains('.') => (None, Some(parse_cursor_vector(raw)?)),
        Some(raw) => (Some(parse_u64("Last-Event-ID", raw)?), None),
        None => (None, None),
    };
    if let Some(raw_vec) = opt_trimmed(q.get("cursors").map(String::as_str)) {
        let mut cursors = parse_cursor_vector(&raw_vec)?;
        if let Some(lv) = last_vec {
            for (sid, lc) in lv {
                match cursors.get_mut(&sid) {
                    Some(cur) if cur.store_uid == lc.store_uid || cur.store_uid.is_none() => {
                        cur.since = match (cur.since, lc.since) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                        if cur.store_uid.is_none() {
                            cur.store_uid = lc.store_uid;
                        }
                        if lc.schema_version.is_some() {
                            cur.schema_version = lc.schema_version;
                        }
                    }
                    _ => {
                        cursors.insert(sid, lc);
                    }
                }
            }
        } else if let Some(lid) = last_since {
            if cursors.len() == 1 && single_store {
                if let Some(cur) = cursors.values_mut().next() {
                    cur.since = Some(cur.since.map_or(lid, |s| s.max(lid)));
                }
            }
        }
        return Ok((None, cursors));
    }
    let since_param = match (
        q.get("since").map(String::as_str),
        q.get("since_seq").map(String::as_str),
    ) {
        (Some(a), Some(b)) => {
            let (sa, sb) = (parse_u64("since query", a)?, parse_u64("since_seq query", b)?);
            if sa != sb {
                return Err(ApiErr::bad("conflicting since and since_seq query parameters"));
            }
            Some(sa)
        }
        (Some(a), None) => Some(parse_u64("since query", a)?),
        (None, Some(b)) => Some(parse_u64("since_seq query", b)?),
        (None, None) => None,
    };
    if let Some(s) = since_param {
        if let Some(lv) = last_vec {
            return Ok((Some(s), lv));
        }
        return Ok((Some(last_since.map_or(s, |lid| s.max(lid))), HashMap::new()));
    }
    if let Some(lv) = last_vec {
        return Ok((None, lv));
    }
    Ok((last_since, HashMap::new()))
}

struct SseStoreCursor {
    store_id: String,
    store: Store,
    store_uid: String,
    schema_version: u64,
    last_seq: u64,
    pending_expected_uid: Option<String>,
    pending_expected_schema: Option<u64>,
    fence_schema: bool,
    dirty: Arc<AtomicBool>,
    cancel: CancellationToken,
}

fn spawn_store_push_bridge(
    store: &Store,
    hf: Option<&[Handle]>,
    dirty: Arc<AtomicBool>,
    wake: Arc<Notify>,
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
                        while push_sub.try_recv().is_some() {}
                        dirty.store(true, Ordering::Release);
                        wake.notify_one();
                    }
                }
            }
        });
    }
    cancel
}

struct SseCursors {
    entries: Vec<SseStoreCursor>,
    wake: Arc<Notify>,
    stream_stop: CancellationToken,
}

impl SseCursors {
    fn new(wake: Arc<Notify>, stream_stop: CancellationToken) -> Self {
        Self {
            entries: Vec::new(),
            wake,
            stream_stop,
        }
    }

    fn sync(&mut self, mounted: &[MountedStore], c: &SseLoopCtx, initial: bool) {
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
            let meta = c
                .init_meta
                .get(&m.store_id)
                .filter(|_| initial)
                .cloned()
                .or_else(|| m.store.sync_meta().ok())
                .unwrap_or_default();
            let applies_scalar = initial
                && (c.stores_filter.as_ref().is_some_and(|f| f.len() == 1)
                    || (c.stores_filter.is_some()
                        && c.init_store_uid.is_none()
                        && c.init_schema_version.is_none())
                    || m.store_id == c.primary_store_id);
            let req_cur = if initial {
                c.init_cursors.get(&m.store_id).cloned().or_else(|| {
                    applies_scalar.then(|| RequestedStoreCursor {
                        since: c.init_since,
                        store_uid: c.init_store_uid.clone(),
                        schema_version: c.init_schema_version,
                    })
                })
            } else {
                None
            };
            let (last_seq, pending_expected_uid, pending_expected_schema) = match req_cur {
                Some(rc) => (
                    rc.since.unwrap_or(meta.head_seq),
                    rc.store_uid,
                    rc.schema_version,
                ),
                None => (meta.head_seq, None, None),
            };
            let fence_schema = pending_expected_schema.is_some();
            // Always drain once after subscribing to close the `sync_meta` -> `subscribe` race.
            let dirty = Arc::new(AtomicBool::new(true));
            let cancel = spawn_store_push_bridge(
                &m.store,
                c.hf.as_deref(),
                Arc::clone(&dirty),
                Arc::clone(&self.wake),
                &self.stream_stop,
            );
            self.entries.push(SseStoreCursor {
                store_id: m.store_id.clone(),
                store: m.store.clone(),
                store_uid: meta.store_uid,
                schema_version: meta.schema_version,
                last_seq,
                pending_expected_uid,
                pending_expected_schema,
                fence_schema,
                dirty,
                cancel,
            });
            if !initial {
                self.wake.notify_one();
            }
        }
    }
}

pub const DEFAULT_SSE_RESYNC_MAX_GAP: u64 = 2_000;
const SSE_REPLAY_BATCH_CAP: usize = 256;

fn sse_resync_max_gap() -> u64 {
    std::env::var("IMP_SSE_RESYNC_MAX_GAP")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_SSE_RESYNC_MAX_GAP)
}

fn classify_resync_reason(
    meta: &impromptu_store::StoreSyncMeta,
    requested_since: u64,
    expected_uid: Option<&str>,
    expected_schema: Option<u64>,
    max_gap: u64,
) -> Option<&'static str> {
    if expected_uid.is_some_and(|u| u != meta.store_uid) {
        Some("store_changed")
    } else if expected_schema.is_some_and(|v| v != meta.schema_version) {
        Some("schema_changed")
    } else if requested_since > meta.head_seq {
        Some("cursor_ahead")
    } else if requested_since < meta.events_floor_seq
        || meta.head_seq.saturating_sub(requested_since) > max_gap
    {
        Some("gap_exceeded")
    } else {
        None
    }
}

fn is_valid_cursor_sid(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, ',' | '@') || c.is_whitespace())
}

fn is_valid_cursor_uid(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| matches!(c, '.' | ',' | '@') || c.is_whitespace())
}

/// Formats the SSE `id:` field for a frame emitted by `entries[active_idx]` at `active_seq`.
///
/// Single-store streams retain legacy scalar `<seq>` IDs; multi-store streams emit a sorted
/// `<store_id>.<store_uid>.<seq>@<schema_version>,...` cursor vector matching
/// [`parse_cursor_vector`]. Un-drained peer cursors preserve `pending_expected_{uid,schema}` so a
/// disconnect mid-initial-drain cannot suppress a pending `store_changed`/`schema_changed` resync.
fn format_sse_event_id(entries: &[SseStoreCursor], active_idx: usize, active_seq: u64) -> String {
    if entries.len() <= 1 {
        return active_seq.to_string();
    }
    let mut parts: Vec<(&str, String)> = Vec::with_capacity(entries.len());
    for (i, cur) in entries.iter().enumerate() {
        let (uid, seq, schema) = if i == active_idx {
            (cur.store_uid.as_str(), active_seq, cur.schema_version)
        } else {
            (
                cur.pending_expected_uid.as_deref().unwrap_or(&cur.store_uid),
                cur.last_seq,
                cur.pending_expected_schema.unwrap_or(cur.schema_version),
            )
        };
        if is_valid_cursor_sid(&cur.store_id) && is_valid_cursor_uid(uid) {
            parts.push((&cur.store_id, format!("{}.{uid}.{seq}@{schema}", cur.store_id)));
        }
    }
    if parts.is_empty() {
        return active_seq.to_string();
    }
    parts.sort_by(|a, b| a.0.cmp(b.0));
    parts.into_iter().map(|(_, s)| s).collect::<Vec<_>>().join(",")
}

struct ResyncFrame<'a> {
    meta: &'a impromptu_store::StoreSyncMeta,
    requested_since: u64,
    max_gap: u64,
    reason: &'a str,
}

async fn send_resync_frame(
    entries: &mut [SseStoreCursor],
    idx: usize,
    frame: ResyncFrame<'_>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let meta = frame.meta;
    let payload = {
        let cursor = &mut entries[idx];
        cursor.store_uid = meta.store_uid.clone();
        cursor.schema_version = meta.schema_version;
        cursor.last_seq = meta.head_seq;
        json!({
            "store_id": cursor.store_id,
            "store_uid": meta.store_uid,
            "schema_version": meta.schema_version,
            "requested_since": frame.requested_since,
            "head_seq": meta.head_seq,
            "events_floor_seq": meta.events_floor_seq,
            "max_gap": frame.max_gap,
            "reason": frame.reason,
        })
    };
    let ev_id = format_sse_event_id(entries, idx, meta.head_seq);
    sse_send(tx, Some(&ev_id), "resync", &payload).await
}

async fn emit_resync_if_needed(
    entries: &mut [SseStoreCursor],
    idx: usize,
    requested_since: u64,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    forced_reason: Option<&str>,
) -> Result<(bool, impromptu_store::StoreSyncMeta, u64), ()> {
    let s = entries[idx].store.clone();
    let Ok(meta) = blocking(move || Ok(s.sync_meta()?)).await else {
        return Err(());
    };
    let max_gap = sse_resync_max_gap();
    let reason = {
        let cursor = &mut entries[idx];
        let init_uid = cursor.pending_expected_uid.take();
        let init_schema = cursor.pending_expected_schema.take();
        let exp_uid = init_uid
            .as_deref()
            .or_else(|| (!cursor.store_uid.is_empty()).then_some(cursor.store_uid.as_str()));
        let exp_schema = init_schema.or_else(|| {
            (cursor.fence_schema && cursor.schema_version > 0).then_some(cursor.schema_version)
        });
        forced_reason.or_else(|| {
            classify_resync_reason(&meta, requested_since, exp_uid, exp_schema, max_gap)
        })
    };
    if let Some(reason) = reason {
        send_resync_frame(
            entries,
            idx,
            ResyncFrame { meta: &meta, requested_since, max_gap, reason },
            tx,
        )
        .await?;
        return Ok((true, meta, max_gap));
    }
    let cursor = &mut entries[idx];
    cursor.store_uid = meta.store_uid.clone();
    cursor.schema_version = meta.schema_version;
    Ok((false, meta, max_gap))
}

async fn drain_store_cursor(
    entries: &mut [SseStoreCursor],
    idx: usize,
    hf: Option<&[Handle]>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let initial_since = entries[idx].last_seq;
    let (resynced, meta, max_gap) =
        emit_resync_if_needed(entries, idx, initial_since, tx, None).await?;
    if resynced || entries[idx].last_seq >= meta.head_seq {
        return Ok(());
    }
    let mut remaining = max_gap.min(usize::MAX as u64) as usize;
    while remaining > 0 && entries[idx].last_seq < meta.head_seq {
        let batch = remaining.clamp(1, SSE_REPLAY_BATCH_CAP);
        let since = entries[idx].last_seq;
        let s = entries[idx].store.clone();
        // Fetch the event batch and `(store_uid, schema_version, head_seq, events_floor_seq)`
        // inside a single repeatable-read snapshot transaction (fail-closed on backend error) so
        // concurrent compaction — including selective mid-range pruning that preserves `since + 1`
        // while advancing `events_floor_seq` — always emits `resync` instead of skipping events.
        let Ok((snap_meta, events)) = blocking(move || {
            let mut snap = s.read_snapshot(vec![impromptu_store::StoreRead::EventsSince {
                since_seq: since,
                limit: Some(batch),
            }])?;
            let events = match snap.results.pop() {
                Some(impromptu_store::StoreReadResult::Events(evs)) => evs,
                _ => {
                    return Err(crate::server::ApiErr(
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        "unexpected EventsSince snapshot result".into(),
                    ));
                }
            };
            let sm = impromptu_store::StoreSyncMeta {
                store_uid: snap.store_uid,
                schema_version: snap.schema_version,
                head_seq: snap.seq,
                events_floor_seq: snap.events_floor_seq,
            };
            Ok((sm, events))
        })
        .await
        else {
            return Err(());
        };
        let snap_reason = {
            let cursor = &entries[idx];
            if !cursor.store_uid.is_empty() && snap_meta.store_uid != cursor.store_uid {
                Some("store_changed")
            } else if cursor.fence_schema
                && cursor.schema_version > 0
                && snap_meta.schema_version != cursor.schema_version
            {
                Some("schema_changed")
            } else if since < snap_meta.events_floor_seq {
                Some("gap_exceeded")
            } else if since > snap_meta.head_seq {
                Some("cursor_ahead")
            } else {
                None
            }
        };
        if let Some(reason) = snap_reason {
            send_resync_frame(
                entries,
                idx,
                ResyncFrame { meta: &snap_meta, requested_since: since, max_gap, reason },
                tx,
            )
            .await?;
            return Ok(());
        }
        if events.is_empty() {
            break;
        }
        for ev in &events {
            entries[idx].last_seq = entries[idx].last_seq.max(ev.seq);
            if hf.as_ref().is_none_or(|f| event_matches_handles(ev, f)) {
                if let Ok(val) = serde_json::to_value(ev) {
                    let ev_id = format_sse_event_id(entries, idx, ev.seq);
                    let tagged = tag_value_store_id(val, &entries[idx].store_id);
                    sse_send(tx, Some(&ev_id), "store_event", &tagged).await?;
                    if ev.kind == crate::ui_construct::UI_CONSTRUCT_EVENT_KIND
                        && !ev.payload.is_null()
                    {
                        let ctagged =
                            tag_value_store_id(ev.payload.clone(), &entries[idx].store_id);
                        sse_send(tx, Some(&ev_id), "ui_construct", &ctagged).await?;
                    }
                }
            }
        }
        remaining = remaining.saturating_sub(events.len());
        if events.len() < batch {
            break;
        }
    }
    if remaining == 0 {
        let s2 = entries[idx].store.clone();
        if let Ok(fresh) = blocking(move || Ok(s2.sync_meta()?)).await {
            let last_seq = entries[idx].last_seq;
            if fresh.head_seq.saturating_sub(last_seq) > max_gap
                || last_seq < fresh.events_floor_seq
            {
                send_resync_frame(
                    entries,
                    idx,
                    ResyncFrame {
                        meta: &fresh,
                        requested_since: initial_since,
                        max_gap,
                        reason: "gap_exceeded",
                    },
                    tx,
                )
                .await?;
            } else if fresh.head_seq > last_seq {
                entries[idx].dirty.store(true, Ordering::Release);
            }
        }
    }
    Ok(())
}

struct SseLoopCtx {
    _sse_guard: crate::api_presence::SseConnGuard,
    _drive_guard: crate::api_ui_drive::UiDriveConnGuard,
    drive_rx: mpsc::Receiver<serde_json::Value>,
    stop: CancellationToken,
    rx: watch::Receiver<ActiveStore>,
    mounted_rx: watch::Receiver<Vec<MountedStore>>,
    fe_rx: watch::Receiver<u64>,
    upd_rx: watch::Receiver<crate::upgrade::UpdateStatus>,
    upg_ev_rx: broadcast::Receiver<(String, serde_json::Value)>,
    trace_rx: broadcast::Receiver<TraceEntry>,
    plugin_host: std::sync::Arc<impromptu_services::plugin_host::PluginHost>,
    plugin_status_rx: watch::Receiver<u64>,
    stores_filter: Option<Vec<String>>,
    primary_store_id: String,
    active_store_id: String,
    init_mounted: Vec<MountedStore>,
    init_meta: HashMap<String, impromptu_store::StoreSyncMeta>,
    init_since: Option<u64>,
    init_store_uid: Option<String>,
    init_schema_version: Option<u64>,
    init_cursors: HashMap<String, RequestedStoreCursor>,
    hf: Option<Vec<Handle>>,
    agent_filter: Option<String>,
    watch_scope: crate::hot_reload::UiWatchScope,
    last_fp: crate::hot_reload::UiBuildFingerprint,
    hot_reload: bool,
    poll: Duration,
    hello: serde_json::Value,
    ready: serde_json::Value,
    active_gen: u64,
}

async fn run_sse_loop(
    mut c: SseLoopCtx,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) -> Result<(), ()> {
    let stream_stop = c.stop.child_token();
    let _stop_guard = stream_stop.clone().drop_guard();
    let wake = Arc::new(Notify::new());
    let mut cursors = SseCursors::new(Arc::clone(&wake), stream_stop.clone());
    cursors.sync(&c.init_mounted, &c, true);
    sse_send(&tx, None, "hello", &c.hello).await?;
    sse_send(&tx, None, "ready", &c.ready).await?;
    for idx in 0..cursors.entries.len() {
        if cursors.entries[idx].dirty.swap(false, Ordering::AcqRel) {
            drain_store_cursor(&mut cursors.entries, idx, c.hf.as_deref(), &tx).await?;
            if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                wake.notify_one();
            }
        }
    }
    loop {
        tokio::select! {
            _ = c.stop.cancelled() => break,
            _ = tx.closed() => break,
            Some(frame) = c.drive_rx.recv() => {
                sse_send(&tx, None, crate::api_ui_drive::UI_DRIVE_SSE_EVENT, &frame).await?;
            }
            res = c.rx.changed() => {
                if res.is_err() { break; }
                let next = c.rx.borrow_and_update().clone();
                if next.generation != c.active_gen {
                    c.active_gen = next.generation;
                    c.active_store_id = next.store_id.clone();
                    let next_store = next.store.clone();
                    let Ok(meta) = blocking(move || Ok(next_store.sync_meta()?)).await else { break };
                    let cur_mounted = c.mounted_rx.borrow_and_update().clone();
                    cursors.sync(&cur_mounted, &c, false);
                    let wake_cl = Arc::clone(&cursors.wake);
                    let stop_cl = cursors.stream_stop.clone();
                    if let Some(cur) = cursors.entries.iter_mut().find(|x| x.store_id == c.active_store_id) {
                        cur.cancel.cancel();
                        cur.store = next.store.clone();
                        cur.store_uid = meta.store_uid.clone();
                        cur.schema_version = meta.schema_version;
                        cur.last_seq = meta.head_seq;
                        cur.dirty.store(true, Ordering::Release);
                        cur.cancel = spawn_store_push_bridge(
                            &cur.store,
                            c.hf.as_deref(),
                            Arc::clone(&cur.dirty),
                            wake_cl,
                            &stop_cl,
                        );
                    }
                    let chg = json!({
                        "store_id": c.active_store_id,
                        "store_path": next.store_path.display().to_string(),
                        "store_uid": meta.store_uid,
                        "schema_version": meta.schema_version,
                        "seq": meta.head_seq,
                        "head_seq": meta.head_seq,
                        "events_floor_seq": meta.events_floor_seq,
                    });
                    sse_send(&tx, None, "store_changed", &chg).await?;
                    wake.notify_one();
                }
            }
            res = c.mounted_rx.changed() => {
                if res.is_err() { break; }
                let cur_mounted = c.mounted_rx.borrow_and_update().clone();
                cursors.sync(&cur_mounted, &c, false);
            }
            res = c.fe_rx.changed() => {
                if res.is_err() { break; }
                let generation = *c.fe_rx.borrow_and_update();
                let next_fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&c.watch_scope);
                let css_only = next_fp.css_build_id != c.last_fp.css_build_id
                    && next_fp.non_css_build_id == c.last_fp.non_css_build_id;
                c.last_fp = next_fp.clone();
                let ev = json!({
                    "generation": generation,
                    "ui_version": next_fp.ui_build_id,
                    "ui_build_id": next_fp.ui_build_id,
                    "css_build_id": next_fp.css_build_id,
                    "css_only": css_only,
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
                        let bare = entry.agent_id.strip_prefix("agent:").unwrap_or(&entry.agent_id);
                        if c.agent_filter.as_deref().is_none_or(|a| a == bare) {
                            sse_send(&tx, None, "trace_delta", &sanitize_trace_entry(&entry)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => sse_send(&tx, None, "trace_reset", &json!({})).await?,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = wake.notified() => {
                for idx in 0..cursors.entries.len() {
                    if cursors.entries[idx].dirty.swap(false, Ordering::AcqRel) {
                        drain_store_cursor(&mut cursors.entries, idx, c.hf.as_deref(), &tx).await?;
                        if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                            wake.notify_one();
                        }
                    }
                }
            }
            _ = tokio::time::sleep(c.poll) => {
                for idx in 0..cursors.entries.len() {
                    cursors.entries[idx].dirty.store(false, Ordering::Release);
                    drain_store_cursor(&mut cursors.entries, idx, c.hf.as_deref(), &tx).await?;
                    if cursors.entries[idx].dirty.load(Ordering::Acquire) {
                        wake.notify_one();
                    }
                }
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
    let explicit_store_id = opt_trimmed(q.get("store_id").map(String::as_str));
    let explicit_stores = opt_trimmed(q.get("stores").map(String::as_str));
    if let (Some(sid), Some(st)) = (&explicit_store_id, &explicit_stores) {
        if sid != st {
            return Err(ApiErr::bad("conflicting store_id and stores query parameters"));
        }
    }
    let stores_filter: Option<Vec<String>> = match explicit_stores.or(explicit_store_id) {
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
        .map(|v| {
            let t = v.trim();
            t.strip_prefix("agent:").unwrap_or(t).trim()
        })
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
    let single_store = stores_filter
        .as_ref()
        .map_or(init_mounted.len(), Vec::len)
        == 1;
    let (init_since, init_cursors) = parse_sse_cursors_and_since(&q, &headers, single_store)?;
    let init_store_uid = opt_trimmed(q.get("store_uid").map(String::as_str));
    let init_schema_version = opt_trimmed(q.get("schema_version").map(String::as_str))
        .as_deref()
        .map(|raw| parse_u64("schema_version query", raw))
        .transpose()?;
    let meta_targets: Vec<(String, Store)> = init_mounted
        .iter()
        .filter(|m| {
            stores_filter
                .as_deref()
                .is_none_or(|f| f.iter().any(|x| x == &m.store_id))
        })
        .map(|m| (m.store_id.clone(), m.store.clone()))
        .collect();
    let active_for_meta = (active.store_id.clone(), active.store.clone());
    let (init_meta, active_meta) = blocking(move || {
        let mut map = HashMap::with_capacity(meta_targets.len());
        for (sid, st) in meta_targets {
            let meta = st.sync_meta().map_err(ApiErr::bad)?;
            map.insert(sid, meta);
        }
        let am = match map.get(&active_for_meta.0) {
            Some(m) => m.clone(),
            None => active_for_meta.1.sync_meta().map_err(ApiErr::bad)?,
        };
        Ok((map, am))
    })
    .await?;
    let primary_store_id = match stores_filter.as_deref() {
        Some([only]) => only.clone(),
        Some(list) if !list.iter().any(|x| x == &active.store_id) => {
            list.first().cloned().unwrap_or_else(|| active.store_id.clone())
        }
        _ => active.store_id.clone(),
    };
    let primary_meta =
        init_meta.get(&primary_store_id).cloned().unwrap_or_else(|| active_meta.clone());
    let active_last_seq = init_cursors
        .get(&active.store_id)
        .and_then(|c| c.since)
        .or(init_since)
        .unwrap_or(active_meta.head_seq);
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
    let watch_scope = crate::hot_reload::UiWatchScope::from_server_config(&state.cfg);
    let init_fp = crate::hot_reload::compute_ui_build_fingerprint_scope(&watch_scope);
    let max_gap = sse_resync_max_gap();
    let stores_sync: Vec<serde_json::Value> = init_mounted
        .iter()
        .filter_map(|m| {
            let sm = init_meta.get(&m.store_id)?;
            Some(json!({
                "store_id": m.store_id,
                "store_uid": sm.store_uid,
                "schema_version": sm.schema_version,
                "head_seq": sm.head_seq,
                "events_floor_seq": sm.events_floor_seq,
            }))
        })
        .collect();
    let hello = json!({
        "store_id": primary_store_id,
        "store_uid": primary_meta.store_uid,
        "schema_version": primary_meta.schema_version,
        "head_seq": primary_meta.head_seq,
        "events_floor_seq": primary_meta.events_floor_seq,
        "max_gap": max_gap,
        "boot_id": state.boot_id,
        "ui_version": init_fp.ui_build_id,
        "ui_build_id": init_fp.ui_build_id,
        "css_build_id": init_fp.css_build_id,
        "stores": stores_sync,
    });
    let ready = json!({
        "seq": active_last_seq,
        "head_seq": active_meta.head_seq,
        "events_floor_seq": active_meta.events_floor_seq,
        "store_uid": active_meta.store_uid,
        "schema_version": active_meta.schema_version,
        "active_store_id": active.store_id,
        "mounted_stores": mounted_stores_json(&init_mounted, &active.store_id),
        "boot_id": state.boot_id,
        "ui_version": init_fp.ui_build_id,
        "ui_build_id": init_fp.ui_build_id,
        "css_build_id": init_fp.css_build_id,
        "hot_reload": state.cfg.hot_reload,
        "allow_restart": state.cfg.allow_restart,
        "construction_mode": crate::effective_construction_mode(&state.cfg),
        "upgrade_enabled": state.cfg.upgrade.enabled,
        "update_status": init_upd,
        "plugin_statuses": state.plugin_host.statuses(),
        "plugin_host_lock_held": state.plugin_host.lock_held(),
    });
    let sse_principal = crate::auth::resolve_http_caller(&headers)?.principal;
    let sse_tab_id = match q.get("tab_id").map(|s| s.trim()) {
        None => None,
        Some(tid) if crate::surface_verify::is_valid_drive_id(tid) => Some(tid.to_string()),
        Some(_) => return Err(ApiErr::bad("invalid tab_id query parameter")),
    };
    let sse_visible = !matches!(
        q.get("visible").map(|s| s.trim()),
        Some("0" | "false" | "FALSE")
    );
    let sse_tainted = matches!(
        q.get("surface_tainted").map(|s| s.trim()),
        Some("1" | "true" | "TRUE")
    );
    let sse_view = opt_trimmed(q.get("view").map(String::as_str));
    let (drive_rx, _drive_guard) = state
        .ui_drive
        .connect_sse(sse_principal, sse_tab_id, sse_visible, sse_view, sse_tainted)
        .map_err(|(st, msg)| ApiErr(st, msg.into()))?;
    let ctx = SseLoopCtx {
        _sse_guard: state.presence.track_sse(),
        _drive_guard,
        drive_rx,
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
        primary_store_id,
        active_store_id: active.store_id,
        init_mounted,
        init_meta,
        init_since,
        init_store_uid,
        init_schema_version,
        init_cursors,
        hf,
        agent_filter,
        watch_scope,
        last_fp: init_fp,
        hot_reload: state.cfg.hot_reload,
        poll: Duration::from_millis(state.cfg.poll_ms),
        hello,
        ready,
        active_gen: active.generation,
    };
    Ok(spawn_sse(move |tx| run_sse_loop(ctx, tx)))
}

/// Projects a `TraceEntry` through a strict, model-agnostic payload allowlist at the HTTP/SSE
/// boundary so opaque reasoning signatures, internal endpoints, catalog deltas, and raw prompt
/// inputs never leak to UI clients (while leaving `TraceDb` rows intact for telemetry rollups).
fn allowed_trace_keys(kind: &str) -> Option<&'static [&'static str]> {
    match kind {
        "model.thought" | "model.chunk" => Some(&["turn", "step", "text", "truncated"]),
        "step.start" => Some(&["turn", "step", "now"]),
        "tool.call" => Some(&["id", "name", "args", "ui_renderer", "truncated"]),
        "tool.done" => {
            Some(&["id", "name", "ok", "ms", "output", "error", "ui_renderer", "truncated"])
        }
        "step.done" => Some(&[
            "turn",
            "step",
            "steps",
            "status",
            "code",
            "now",
            "ms",
            "ttft_ms",
            "model",
            "provider",
            "text",
            "thought",
            "calls",
            "stop_reason",
            "finish_reason",
            "truncated",
            "usage",
            "tokens_in",
            "tokens_out",
            "tokens_cached",
            "tokens_thought",
            "cost_usd",
            "cost_source",
            "error",
        ]),
        "model.error" => {
            Some(&["turn", "step", "status", "code", "error", "message", "model", "provider", "ms"])
        }
        "turn.start" => Some(&["turn", "trigger_kind", "source", "truncated"]),
        "turn.done" | "turn.preempted" => {
            Some(&["turn", "step", "steps", "status", "final_text", "error", "truncated"])
        }
        _ => None,
    }
}

fn is_redacted_trace_key(key: &str) -> bool {
    let low = key.to_ascii_lowercase();
    low.ends_with("signature")
        || low.ends_with("_sig")
        || matches!(
            low.as_str(),
            "endpoint" | "catalog_delta" | "meta" | "cwd" | "user_input" | "reply"
        )
}

fn sanitize_trace_value(val: &Value, depth: usize) -> Value {
    if depth > 12 {
        return Value::Null;
    }
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if !is_redacted_trace_key(k) {
                    out.insert(k.clone(), sanitize_trace_value(v, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| sanitize_trace_value(v, depth + 1)).collect())
        }
        other => other.clone(),
    }
}

fn sanitize_trace_calls(val: &Value) -> Value {
    let Some(items) = val.as_array() else {
        return Value::Null;
    };
    Value::Array(
        items
            .iter()
            .filter_map(Value::as_object)
            .map(|call| {
                let mut out = serde_json::Map::new();
                for k in ["id", "name", "args"] {
                    if let Some(v) = call.get(k) {
                        out.insert(k.to_string(), sanitize_trace_value(v, 1));
                    }
                }
                Value::Object(out)
            })
            .collect(),
    )
}

fn sanitize_trace_entry(entry: &TraceEntry) -> TraceEntry {
    let payload = match (allowed_trace_keys(&entry.kind), entry.payload.as_object()) {
        (Some(keys), Some(map)) => {
            let mut out = serde_json::Map::new();
            for &k in keys {
                if let Some(v) = map.get(k) {
                    let clean = if entry.kind == "step.done" && k == "calls" {
                        sanitize_trace_calls(v)
                    } else {
                        sanitize_trace_value(v, 1)
                    };
                    out.insert(k.to_string(), clean);
                }
            }
            Value::Object(out)
        }
        _ => sanitize_trace_value(&entry.payload, 0),
    };
    TraceEntry {
        seq: entry.seq,
        agent_id: entry.agent_id.strip_prefix("agent:").unwrap_or(&entry.agent_id).to_string(),
        turn: entry.turn,
        step: entry.step,
        kind: entry.kind.clone(),
        payload,
        created_at: entry.created_at,
    }
}

pub(crate) async fn handle_get_agent_trajectory(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response, ApiErr> {
    let trimmed_id = raw_id.trim();
    let agent_id = req_str("agent id", trimmed_id.strip_prefix("agent:").unwrap_or(trimmed_id))?;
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
                let id = r.seq.to_string();
                sse_send(&tx, Some(&id), "trace", &sanitize_trace_entry(r)).await?;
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
        let cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            store_uid: String::new(),
            schema_version: 0,
            last_seq: 0,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            cancel: CancellationToken::new(),
        };
        let mut entries = vec![cursor];
        drain_store_cursor(&mut entries, 0, None, &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(wire.matches("event: store_event").count(), 2, "wire={wire}");
        assert!(!wire.contains("event: refresh"), "unexpected duplicate refresh: {wire}");
        assert!(wire.contains("id: 1\n") && wire.contains("id: 2\n"), "single-store keeps scalar id: {wire}");
        assert!(entries[0].last_seq >= 2);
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
        let cursor = SseStoreCursor {
            store_id: "default".into(),
            store: store.clone(),
            store_uid: String::new(),
            schema_version: 0,
            last_seq: 0,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            cancel: CancellationToken::new(),
        };
        let mut entries = vec![cursor];
        let filter = vec![Handle::parse("agent:someone-else").unwrap()];
        drain_store_cursor(&mut entries, 0, Some(&filter), &tx).await.unwrap();
        drop(tx);

        let resp = Sse::new(ReceiverStream::new(rx)).into_response();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let wire = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(wire.is_empty(), "expected no SSE events for unmatched filter, got: {wire}");
        assert!(entries[0].last_seq >= 1);
    }

    fn mk_test_cursor(store_id: &str, store: &Store, last_seq: u64) -> SseStoreCursor {
        let meta = store.sync_meta().unwrap();
        SseStoreCursor {
            store_id: store_id.into(),
            store: store.clone(),
            store_uid: meta.store_uid,
            schema_version: meta.schema_version,
            last_seq,
            pending_expected_uid: None,
            pending_expected_schema: None,
            fence_schema: false,
            dirty: Arc::new(AtomicBool::new(false)),
            cancel: CancellationToken::new(),
        }
    }

    fn sse_ids(wire: &str) -> Vec<String> {
        wire.lines()
            .filter_map(|l| l.strip_prefix("id: ").or_else(|| l.strip_prefix("id:")))
            .map(str::to_string)
            .collect()
    }

    #[tokio::test]
    async fn multi_store_drain_emits_sorted_cursor_vector_and_roundtrips_last_event_id() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = open_store_path(dir.path().join("a.db")).unwrap();
        let store_b = open_store_path(dir.path().join("b.db")).unwrap();
        for id in ["a1", "a2"] {
            store_a
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: vec!["note".into()],
                        owner: "tester".into(),
                        body: json!({ "id": id }),
                    }],
                )
                .unwrap();
        }
        store_b
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("b1".into()),
                    tags: vec!["note".into()],
                    owner: "tester".into(),
                    body: json!({ "id": "b1" }),
                }],
            )
            .unwrap();
        let meta_a = store_a.sync_meta().unwrap();
        let meta_b = store_b.sync_meta().unwrap();

        // Intentionally insert `zeta` before `alpha` to verify canonical sorted vector output.
        let mut entries = vec![
            mk_test_cursor("zeta", &store_b, 0),
            mk_test_cursor("alpha", &store_a, 0),
        ];
        let (tx, rx) = mpsc::channel(32);
        drain_store_cursor(&mut entries, 0, None, &tx).await.unwrap();
        drain_store_cursor(&mut entries, 1, None, &tx).await.unwrap();
        drop(tx);
        let wire = String::from_utf8(
            to_bytes(Sse::new(ReceiverStream::new(rx)).into_response().into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let ids = sse_ids(&wire);
        assert_eq!(
            ids,
            vec![
                format!("alpha.{}.0@{},zeta.{}.1@{}", meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version),
                format!("alpha.{}.1@{},zeta.{}.1@{}", meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version),
                format!("alpha.{}.2@{},zeta.{}.1@{}", meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version),
            ],
            "wire={wire}"
        );

        // Round-trip emitted vector through `Last-Event-ID` over a stale `cursors=` query.
        let mut q = HashMap::new();
        q.insert(
            "cursors".into(),
            format!(
                "alpha.{}.0@{},zeta.{}.0@{}",
                meta_a.store_uid, meta_a.schema_version, meta_b.store_uid, meta_b.schema_version
            ),
        );
        let mut hdrs = HeaderMap::new();
        hdrs.insert("last-event-id", ids.last().unwrap().parse().unwrap());
        let (since, parsed) = parse_sse_cursors_and_since(&q, &hdrs, false)
            .unwrap_or_else(|e| panic!("parse vector: {} {}", e.0, e.1));
        assert_eq!(since, None);
        assert_eq!(parsed["alpha"].since, Some(2));
        assert_eq!(parsed["alpha"].store_uid.as_deref(), Some(meta_a.store_uid.as_str()));
        assert_eq!(parsed["alpha"].schema_version, Some(meta_a.schema_version));
        assert_eq!(parsed["zeta"].since, Some(1));
        assert_eq!(parsed["zeta"].store_uid.as_deref(), Some(meta_b.store_uid.as_str()));

        // Legacy scalar `Last-Event-ID` remains supported for single-store and ignored on multi-store `cursors=`.
        let mut scalar_hdrs = HeaderMap::new();
        scalar_hdrs.insert("last-event-id", "9".parse().unwrap());
        let (s_single, c_single) = parse_sse_cursors_and_since(&HashMap::new(), &scalar_hdrs, true)
            .unwrap_or_else(|e| panic!("parse scalar: {} {}", e.0, e.1));
        assert_eq!(s_single, Some(9));
        assert!(c_single.is_empty());
        let (_, c_multi_scalar) = parse_sse_cursors_and_since(&q, &scalar_hdrs, false)
            .unwrap_or_else(|e| panic!("parse multi scalar: {} {}", e.0, e.1));
        assert_eq!(c_multi_scalar["alpha"].since, Some(0));
        assert_eq!(c_multi_scalar["zeta"].since, Some(0));
    }

    #[tokio::test]
    async fn multi_store_preserves_pending_peer_uid_and_emits_vector_on_resync() {
        let dir = tempfile::tempdir().unwrap();
        let store_a = open_store_path(dir.path().join("a.db")).unwrap();
        let store_b = open_store_path(dir.path().join("b.db")).unwrap();
        store_a
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("a1".into()),
                    tags: vec!["note".into()],
                    owner: "tester".into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        let meta_a = store_a.sync_meta().unwrap();
        let meta_b = store_b.sync_meta().unwrap();
        let mut cur_b = mk_test_cursor("beta", &store_b, 4);
        cur_b.pending_expected_uid = Some("stale-uid".into());
        cur_b.pending_expected_schema = Some(99);
        let mut entries = vec![mk_test_cursor("alpha", &store_a, 0), cur_b];

        let (tx, rx) = mpsc::channel(16);
        drain_store_cursor(&mut entries, 0, None, &tx).await.unwrap();
        drain_store_cursor(&mut entries, 1, None, &tx).await.unwrap();
        drop(tx);
        let wire = String::from_utf8(
            to_bytes(Sse::new(ReceiverStream::new(rx)).into_response().into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let ids = sse_ids(&wire);
        assert_eq!(
            ids,
            vec![
                format!("alpha.{}.1@{},beta.stale-uid.4@99", meta_a.store_uid, meta_a.schema_version),
                format!(
                    "alpha.{}.1@{},beta.{}.{}@{}",
                    meta_a.store_uid,
                    meta_a.schema_version,
                    meta_b.store_uid,
                    meta_b.head_seq,
                    meta_b.schema_version
                ),
            ],
            "wire={wire}"
        );
        assert!(wire.contains("event: resync"), "expected resync for beta: {wire}");
    }

    #[test]
    fn widget_frame_importmap_omits_imp_client() {
        let manifest = crate::asset_pack::embedded_asset_manifest();
        let imap = crate::frame::build_frame_importmap_json("http://127.0.0.1:7700", manifest);
        assert!(!imap.contains("core/client"), "client.js leaked into frame importmap: {imap}");
        assert!(!imap.contains("core/platform"), "platform.js leaked into frame importmap: {imap}");
        assert!(imap.contains("core/transports/frame.js"));
    }
}
