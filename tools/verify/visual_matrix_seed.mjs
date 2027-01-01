// Shared deterministic, OSS-pure seeded API & Store fixture for the full-view
// visual screenshot matrix. Consumed by both Node (surface_crawler_cdp.test.ts)
// and WKWebView (clients/mobile/ios/Tests/ImpromptuTests/VisualMatrixTests.swift)
// so Web and iOS render identical, populated views with zero external deps.

export const SEED_STORE_UID = 'uid-crawler-1';
export const SEED_SCHEMA_VERSION = 7;
export const SEED_SEQ = 18;
export const VISUAL_MATRIX_EPOCH_ISO = '2026-12-31T18:00:00.000Z';
export const VISUAL_MATRIX_EPOCH_MS = Date.parse(VISUAL_MATRIX_EPOCH_ISO);
export const VISUAL_MATRIX_TIMEZONE = 'UTC';
export const VISUAL_MATRIX_LOCALE = 'en-US';

// Self-contained document-start clock/TZ/locale shim shared byte-for-byte by
// Web CDP (Page.addScriptToEvaluateOnNewDocument) and iOS WKWebView
// (WKUserScript .atDocumentStart, extracted between the BEGIN/END markers).
// Leaves performance.now(), timers, rAF, and CSS animations untouched.
// BEGIN_VISUAL_MATRIX_CLOCK_SHIM
function installVisualMatrixClock(epochMs, timeZone, locale) {
  const guard = Symbol.for('imp.visualMatrixClock');
  if (globalThis[guard]) return;
  Object.defineProperty(globalThis, guard, { value: true });

  const RealDate = globalThis.Date;
  const dp = RealDate.prototype;
  const pinUtc = timeZone === 'UTC';

  const withLoc = (locs) => (
    locs === undefined || (Array.isArray(locs) && locs.length === 0) ? locale : locs
  );
  const withTz = (opts) => {
    if (!timeZone) return opts;
    if (opts == null) return { timeZone };
    return opts.timeZone === undefined ? { ...opts, timeZone } : opts;
  };

  if (pinUtc) {
    dp.getTimezoneOffset = function () {
      return Number.isNaN(this.getTime()) ? NaN : 0;
    };
    for (const part of ['FullYear', 'Month', 'Date', 'Day', 'Hours', 'Minutes', 'Seconds', 'Milliseconds']) {
      dp['get' + part] = dp['getUTC' + part];
    }
    for (const part of ['FullYear', 'Month', 'Date', 'Hours', 'Minutes', 'Seconds', 'Milliseconds']) {
      dp['set' + part] = dp['setUTC' + part];
    }
    const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
    const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
    const pad2 = (n) => String(n).padStart(2, '0');
    const fmtYear = (y) => (y < 0 ? '-' + String(-y).padStart(4, '0') : String(y).padStart(4, '0'));
    dp.toDateString = function () {
      if (Number.isNaN(this.getTime())) return 'Invalid Date';
      return `${DAYS[this.getUTCDay()]} ${MONTHS[this.getUTCMonth()]} ${pad2(this.getUTCDate())} ${fmtYear(this.getUTCFullYear())}`;
    };
    dp.toTimeString = function () {
      if (Number.isNaN(this.getTime())) return 'Invalid Date';
      return `${pad2(this.getUTCHours())}:${pad2(this.getUTCMinutes())}:${pad2(this.getUTCSeconds())} GMT+0000 (Coordinated Universal Time)`;
    };
    dp.toString = function () {
      if (Number.isNaN(this.getTime())) return 'Invalid Date';
      return `${this.toDateString()} ${this.toTimeString()}`;
    };
  }

  for (const method of ['toLocaleString', 'toLocaleDateString', 'toLocaleTimeString']) {
    const orig = dp[method];
    if (typeof orig === 'function') {
      dp[method] = function (locs, opts) {
        return orig.call(this, withLoc(locs), withTz(opts));
      };
    }
  }
  const origNumLocale = Number.prototype.toLocaleString;
  if (typeof origNumLocale === 'function') {
    Number.prototype.toLocaleString = function (locs, opts) {
      return origNumLocale.call(this, withLoc(locs), opts);
    };
  }

  const wrapIntl = (name, injectTz, allowCall) => {
    const Orig = globalThis.Intl && globalThis.Intl[name];
    if (typeof Orig !== 'function') return;
    function Wrapped(locs, opts) {
      const resolvedLocs = withLoc(locs);
      const resolvedOpts = injectTz ? withTz(opts) : opts;
      if (!new.target) {
        if (!allowCall) return Orig(resolvedLocs, resolvedOpts);
        return new Orig(resolvedLocs, resolvedOpts);
      }
      return Reflect.construct(
        Orig,
        [resolvedLocs, resolvedOpts],
        new.target === Wrapped ? Orig : new.target,
      );
    }
    Wrapped.prototype = Orig.prototype;
    Object.setPrototypeOf(Wrapped, Orig);
    Object.defineProperty(Wrapped, 'name', { value: name, configurable: true });
    globalThis.Intl[name] = Wrapped;
  };
  wrapIntl('DateTimeFormat', true, true);
  wrapIntl('NumberFormat', false, true);
  wrapIntl('RelativeTimeFormat', false, false);

  function FixedDate(...args) {
    if (!new.target) return new RealDate(epochMs).toString();
    const target = new.target === FixedDate ? RealDate : new.target;
    if (args.length === 0) return Reflect.construct(RealDate, [epochMs], target);
    if (args.length >= 2 && pinUtc) return Reflect.construct(RealDate, [RealDate.UTC(...args)], target);
    return Reflect.construct(RealDate, args, target);
  }
  FixedDate.prototype = dp;
  dp.constructor = FixedDate;
  Object.setPrototypeOf(FixedDate, RealDate);
  FixedDate.now = () => epochMs;
  FixedDate.parse = RealDate.parse;
  FixedDate.UTC = RealDate.UTC;
  Object.defineProperty(FixedDate, 'name', { value: 'Date', configurable: true });
  Object.defineProperty(FixedDate, 'length', { value: 7, configurable: true });
  globalThis.Date = FixedDate;
}
// END_VISUAL_MATRIX_CLOCK_SHIM

export function buildDeterministicClockScript(
  epochMs = VISUAL_MATRIX_EPOCH_MS,
  timeZone = VISUAL_MATRIX_TIMEZONE,
  locale = VISUAL_MATRIX_LOCALE,
) {
  return `(${installVisualMatrixClock.toString()})(${JSON.stringify(epochMs)}, ${JSON.stringify(timeZone)}, ${JSON.stringify(locale)});`;
}

// Self-contained bounded DOM/font/image/layout/animation settle helper shared
// by Web CDP (via .toString() injection) and iOS WKWebView (via ESM import).
export async function waitForVisualSettle(root, opts = {}) {
  const timeoutMs = typeof opts.timeoutMs === 'number' ? opts.timeoutMs : 1000;
  const fontsTimeoutMs = typeof opts.fontsTimeoutMs === 'number' ? opts.fontsTimeoutMs : 1000;
  const animTimeoutMs = typeof opts.animTimeoutMs === 'number' ? opts.animTimeoutMs : 500;
  const rafTimeoutMs = typeof opts.rafTimeoutMs === 'number' ? opts.rafTimeoutMs : 100;
  const observeTarget = opts.includeBody ? document.body : (root || document.body);
  const getInFlight = typeof opts.getInFlight === 'function'
    ? opts.getInFlight
    : () => (typeof globalThis.__impMatrixInFlight === 'number' ? globalThis.__impMatrixInFlight : 0);

  const delay = (ms) => new Promise((r) => setTimeout(r, ms));
  const raf = () => new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (!done) {
        done = true;
        clearTimeout(timer);
        resolve();
      }
    };
    const timer = setTimeout(finish, rafTimeoutMs);
    requestAnimationFrame(finish);
  });
  const raf2 = async () => { await raf(); await raf(); };

  const layoutSig = () => {
    const de = document.documentElement;
    if (!root) return `${de.scrollWidth}x${de.scrollHeight}`;
    const r = root.getBoundingClientRect();
    return [
      Math.round(r.width),
      Math.round(r.height),
      root.scrollWidth,
      root.scrollHeight,
      de.scrollWidth,
      de.scrollHeight,
      root.childElementCount,
      (root.textContent || '').length,
    ].join(':');
  };

  if (document.fonts && document.fonts.ready) {
    await Promise.race([
      Promise.resolve(document.fonts.ready).catch(() => {}),
      delay(fontsTimeoutMs),
    ]);
  }

  const deadline = performance.now() + timeoutMs;
  let mutated = false;
  const mo = observeTarget && typeof MutationObserver === 'function'
    ? new MutationObserver(() => { mutated = true; })
    : null;
  if (mo) {
    mo.observe(observeTarget, { childList: true, subtree: true, characterData: true, attributes: true });
  }
  try {
    let prevSig = layoutSig();
    let stableFrames = 0;
    while (performance.now() < deadline && stableFrames < 2) {
      mutated = false;
      await raf();
      const pendingImgs = observeTarget
        ? [...observeTarget.querySelectorAll('img')].some(
            (img) => img.getAttribute('src') && img.loading !== 'lazy' && !img.complete,
          )
        : false;
      const sig = layoutSig();
      if (!mutated && !pendingImgs && getInFlight() <= 0 && sig === prevSig) {
        stableFrames += 1;
      } else {
        stableFrames = 0;
        prevSig = sig;
      }
    }
  } finally {
    if (mo) mo.disconnect();
  }

  if (root && typeof root.getAnimations === 'function') {
    const anims = root.getAnimations({ subtree: true }).filter((a) => {
      const t = a.effect?.getComputedTiming?.();
      return t && Number.isFinite(t.endTime) && t.endTime < 2000;
    });
    if (anims.length > 0) {
      await Promise.race([
        Promise.allSettled(anims.map((a) => a.finished)),
        delay(animTimeoutMs),
      ]);
    }
  }

  await raf2();
}

// Self-contained extractor for visible rendered clock/relative/date strings so
// consecutive Web and iOS runs can assert zero timestamp drift directly.
export function extractRenderedTimestamps(root, opts = {}) {
  const scope = opts.includeBody ? document.body : root;
  const maxItems = typeof opts.maxItems === 'number' ? opts.maxItems : 64;
  if (!scope) return [];
  const isVis = (el) => {
    if (!el || el.hidden || el.closest('[hidden], [aria-hidden="true"]')) return false;
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden') return false;
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  };
  const out = [];
  const seenTimeEls = new Set();
  for (const el of scope.querySelectorAll('time')) {
    if (out.length >= maxItems) break;
    if (!isVis(el)) continue;
    const txt = (el.textContent || '').trim();
    if (txt) {
      seenTimeEls.add(el);
      out.push(txt);
    }
  }
  const unit = '(?:s|sec\\.?|seconds?|m|min\\.?|minutes?|h|hr\\.?|hours?|d|days?|mo\\.?|months?|y|yr\\.?|years?)';
  const tokenRe = new RegExp(
    [
      '\\b\\d{4}-\\d{2}-\\d{2}(?:T\\d{2}:\\d{2}:\\d{2}(?:\\.\\d+)?Z?)?\\b',
      '\\b\\d{1,2}:\\d{2}(?::\\d{2})?(?:[\\s\\u00a0\\u202f]*(?:AM|PM))?\\b',
      `\\b\\d+\\s*${unit}\\s+ago\\b`,
      `\\bin\\s+\\d+\\s*${unit}(?!\\w)`,
      '\\b(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\\s+\\d{1,2}(?:,\\s*\\d{4})?\\b',
      '\\b(?:just\\s+now|yesterday|today|tomorrow)\\b',
    ].join('|'),
    'gi',
  );
  const walker = document.createTreeWalker(scope, NodeFilter.SHOW_TEXT);
  let node;
  while (out.length < maxItems && (node = walker.nextNode())) {
    const p = node.parentElement;
    if (!p || /^(?:SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(p.tagName)) continue;
    const timeAncestor = p.closest('time');
    if (timeAncestor && seenTimeEls.has(timeAncestor)) continue;
    const txt = (node.nodeValue || '').trim();
    if (!txt) continue;
    const matches = txt.match(tokenRe);
    if (!matches || !isVis(p)) continue;
    for (const m of matches) {
      if (out.length >= maxItems) break;
      out.push(m);
    }
  }
  return out;
}

const HTML_MIME = 'text/html; charset=utf-8';
const SVG_MIME = 'image/svg+xml';
const SHA_A = 'a'.repeat(64);
const SHA_B = 'b'.repeat(64);

function hexToken(counter, salt) {
  return (salt + counter.toString(16).padStart(8, '0')).slice(-32).padStart(32, '0');
}

function mkMsgNode(id, channel, text, ts, author, seq) {
  return {
    id,
    tags: ['message', `channel:${channel}`],
    owner: author,
    version: 1,
    updated_at: ts,
    body: { text, author, channel, created_at: ts, seq },
  };
}

function mkAgentNode(id, role, status, model, now, idx, activeForm) {
  const tags = ['actor', 'agent', `role:${role}`, `status:${status}`];
  return {
    id: `agent:${id}`,
    tags,
    owner: 'human:tester',
    version: 1,
    updated_at: now - idx * 2000,
    body: {
      id,
      name: id,
      role,
      status,
      model,
      heartbeat_ms: now - idx * 1500,
      ...(activeForm ? { active_form: activeForm, current_task: `task-${idx}` } : {}),
      meta: {
        model,
        status,
        ...(status === 'working'
          ? { last_turn_start_ms: now - 15000, active_form: activeForm }
          : { last_turn_done_ms: now - (idx + 1) * 45000 }),
      },
    },
  };
}

function mkAutomationRule(id, title, enabled, source, when, action, now, idx) {
  return {
    id: `automation:default:${id}`,
    tags: [
      'automation',
      'tenant:default',
      `source:${source.kind}`,
      enabled ? 'status:enabled' : 'status:paused',
    ],
    owner: 'human:tester',
    version: idx + 1,
    updated_at: now - idx * 60000,
    body: {
      id,
      title,
      enabled,
      source,
      when,
      do: action,
      guardrails: {
        ignore_self_runs: true,
        one_shot: false,
        cooldown_s: 30,
        max_fires_per_hour: 12,
        max_depth: 2,
        max_consecutive_failures: 3,
      },
      allowed_tools: [],
      timeout_s: 60,
      next_check_at_ms: enabled ? now + (idx + 1) * 300000 : undefined,
      consecutive_failures: 0,
      created_at_ms: now - 86400000,
      updated_at_ms: now - idx * 60000,
    },
  };
}

function mkAutomationRun(runId, automationId, sourceKind, status, reason, now, ageMs) {
  return {
    id: `automation_run:${automationId}:${runId}`,
    tags: ['automation_run', `automation:${automationId}`, 'when:fired', `status:${status}`],
    owner: 'agent:cron',
    version: 1,
    updated_at: now - ageMs,
    body: {
      run_id: runId,
      automation_id: automationId,
      trace_id: `tr-${runId}`,
      source_kind: sourceKind,
      started_at_ms: now - ageMs - 1400,
      finished_at_ms: now - ageMs,
      duration_ms: 1400,
      when_decision: 'fired',
      when_verdict: { fire: true, reason },
      do_status: status,
      do_output: { ok: status === 'succeeded' },
      evidence_blobs: [],
      usage: { tokens: 180, cost_micros: 0, steps: 2, agents: 1, repairs: 0 },
      children: [],
      disabled_after_run: false,
    },
  };
}

function mkViewClass(slug, title, description, icon, origin, paradigm, now, idx) {
  return {
    node_version: idx + 1,
    owner: origin === 'agent' ? 'agent:lead' : 'human:tester',
    updated_at: now - idx * 180000,
    updated_at_ms: now - idx * 180000,
    class: {
      id: `vc_${slug}`,
      slug,
      title,
      description,
      icon,
      origin,
      paradigm,
      class_version: idx + 1,
      lkg_version: idx + 1,
      spec: {
        schema: paradigm,
        id: slug,
        title,
        blocks: [],
      },
      spec_sha256: idx % 2 === 0 ? SHA_A : SHA_B,
      params_schema: {},
      capabilities: { capabilities: ['ui.read', 'state.read'] },
      granted_manifest: { capabilities: ['ui.read', 'state.read'] },
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }] },
      supported_surfaces: ['grid', 'pane', 'split', 'inline', 'page', 'glance'],
      default_size_slot: 'md',
      ring: 'ring3a',
      trust: 'sandboxed',
      tainted: false,
      lifecycle: 'active',
    },
  };
}

const PREVIEW_SVG = `<svg xmlns="http://www.w3.org/2000/svg" width="960" height="540" viewBox="0 0 960 540">
  <rect width="960" height="540" fill="#181b20"/>
  <rect x="0" y="0" width="960" height="44" fill="#22262e"/>
  <circle cx="22" cy="22" r="6" fill="#e06c75"/>
  <circle cx="42" cy="22" r="6" fill="#e5c07b"/>
  <circle cx="62" cy="22" r="6" fill="#98c379"/>
  <rect x="92" y="10" width="520" height="24" rx="6" fill="#14171c"/>
  <text x="108" y="26" fill="#abb2bf" font-family="system-ui,sans-serif" font-size="12">https://example.test/releases/v1.2.0</text>
  <rect x="64" y="88" width="832" height="392" rx="10" fill="#1f232b" stroke="#303642"/>
  <text x="96" y="138" fill="#e6eaf0" font-family="system-ui,sans-serif" font-size="22" font-weight="600">Release v1.2.0 Verification</text>
  <text x="96" y="168" fill="#9aa2b1" font-family="system-ui,sans-serif" font-size="14">Isolated browser session waiting for manual sign-in confirmation.</text>
  <rect x="96" y="204" width="360" height="44" rx="6" fill="#161920" stroke="#3a4150"/>
  <text x="114" y="231" fill="#c8d0dc" font-family="system-ui,sans-serif" font-size="13">tester@example.test</text>
  <rect x="96" y="268" width="168" height="40" rx="6" fill="#7aa2f7"/>
  <text x="132" y="293" fill="#111318" font-family="system-ui,sans-serif" font-size="13" font-weight="600">Continue</text>
  <rect x="520" y="204" width="340" height="220" rx="8" fill="#161920" stroke="#2c323d"/>
  <text x="544" y="238" fill="#98c379" font-family="monospace" font-size="12">PASS  web-pwa (14/14 views)</text>
  <text x="544" y="264" fill="#98c379" font-family="monospace" font-size="12">PASS  ios-sim (14/14 views)</text>
  <text x="544" y="290" fill="#e5c07b" font-family="monospace" font-size="12">WAIT  release sign-off</text>
</svg>`;

function buildComputerFrameHtml({ nonce, scheme, assetBase, computerUiBase, frameImageUrl, importMap }) {
  const safeScheme = scheme === 'light' ? 'light' : 'dark';
  const snapshot = {
    sessions: [
      {
        session_id: 'cs-0123456789ab',
        backend: 'browser',
        mode: 'isolated',
        state: 'takeover',
        tainted: false,
        cursor_norm: { x: 185, y: 530 },
        target: { url: 'https://example.test/releases/v1.2.0', title: 'Release v1.2.0 Verification' },
        host_scope: 'isolated',
        frame_url: frameImageUrl,
        action_log: [
          { seq: 1, kind: 'navigate', summary: 'Open https://example.test/releases/v1.2.0' },
          { seq: 2, kind: 'type', summary: 'Fill account field' },
          { seq: 3, kind: 'click', summary: 'Focus Continue button', cursor_norm: { x: 185, y: 530 } },
        ],
      },
      {
        session_id: 'cs-abcdef012345',
        backend: 'desktop',
        mode: 'isolated',
        state: 'paused_by_user',
        tainted: false,
        target: { title: 'Docs preview' },
        host_scope: 'window',
        frame_url: frameImageUrl,
        action_log: [{ seq: 1, kind: 'snapshot', summary: 'Captured initial viewport' }],
      },
    ],
    approvals: [],
  };
  const cssLinks = assetBase
    ? [
        `<link rel="stylesheet" href="${assetBase}/theme.css">`,
        `<link rel="stylesheet" href="${assetBase}/boot.css">`,
        ...['badge', 'button', 'drawer', 'icon', 'kbd', 'select', 'state_card', 'toast', 'toolbar'].map(
          (c) => `<link rel="stylesheet" href="${assetBase}/components/${c}.css">`,
        ),
        `<link rel="stylesheet" href="${computerUiBase}/watch.css">`,
      ].join('\n  ')
    : '';
  const watchEntry = computerUiBase ? `${computerUiBase}/dist/watch.js` : '';
  const imJson = JSON.stringify(importMap || { imports: {} }).replace(/</g, '\\u003c');
  const snapJson = JSON.stringify(snapshot).replace(/</g, '\\u003c');
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="${safeScheme}" style="color-scheme: ${safeScheme};">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  ${cssLinks}
  <style>
    html, body { margin: 0; padding: 0; min-height: 100%; background: var(--imp-bg, #14161a); color: var(--imp-fg, #e6eaf0); font: 13px system-ui, sans-serif; }
    #imp-frame-root { min-height: 100vh; }
  </style>
  <script type="importmap">${imJson}</script>
  <script>
    (function () {
      const nonce = ${JSON.stringify(nonce)};
      const snap = ${snapJson};
      let port = null;
      let isReady = false;
      let settling = false;
      let readySent = false;
      const sendReady = () => {
        if (!port || readySent) return;
        readySent = true;
        port.postMessage({ v: 1, type: 'frame.resize', height: Math.max(480, document.documentElement.scrollHeight || 480) });
        port.postMessage({ v: 1, type: 'frame.ready' });
      };
      const settleAndReady = () => {
        if (isReady || settling) { if (isReady) sendReady(); return; }
        settling = true;
        const delay = (ms) => new Promise((r) => setTimeout(r, ms));
        const raf = () => new Promise((r) => {
          const t = setTimeout(r, 100);
          requestAnimationFrame(() => { clearTimeout(t); r(); });
        });
        (async () => {
          const end = performance.now() + 1000;
          while (performance.now() < end) {
            const txt = (document.body && document.body.textContent) || '';
            const imgs = [...document.querySelectorAll('img')].filter((img) => img.getAttribute('src'));
            const imgsReady = imgs.length > 0 && imgs.every((img) => img.complete);
            if ((txt.includes('https://example.test/releases/v1.2.0') || txt.includes('012345')) && imgsReady) break;
            await raf();
          }
          if (document.fonts && document.fonts.ready) {
            await Promise.race([Promise.resolve(document.fonts.ready).catch(() => {}), delay(500)]);
          }
          await raf();
          await raf();
          isReady = true;
          sendReady();
        })();
      };
      const applyScheme = (s) => {
        if (s === 'light' || s === 'dark') {
          document.documentElement.dataset.scheme = s;
          document.documentElement.style.colorScheme = s;
        }
      };
      window.addEventListener('message', (ev) => {
        const d = ev.data;
        if (d && d.initNonce === nonce && ev.ports && ev.ports[0]) {
          port = ev.ports[0];
          port.addEventListener('message', (me) => {
            const md = me.data;
            if (md && md.theme && md.theme.scheme) applyScheme(md.theme.scheme);
            if (md && md.scheme) applyScheme(md.scheme);
          });
          port.start();
          if (d.theme && d.theme.scheme) applyScheme(d.theme.scheme);
          if (isReady) sendReady();
        }
      });
      if (window.parent && window.parent !== window) {
        window.parent.postMessage({ v: 1, type: 'frame.hello', initNonce: nonce }, '*');
      }
      window.impFrame = {
        ready: Promise.resolve(true),
        params: { session: 'cs-0123456789ab' },
        availability: { status: 'ready' },
        notifyReady() { settleAndReady(); return true; },
        reportError(detail) {
          const el = document.getElementById('imp-frame-root') || document.body;
          el.textContent = 'Computer watch (cs-0123456789ab): ' + String(detail);
          isReady = true;
          sendReady();
          return true;
        },
        async dispatch(cmd) {
          if (cmd === 'computer.refresh_frame') return snap;
          if (cmd === 'computer.toggle_a11y_inspector') {
            return { available: true, tree_text: 'main > heading "Release v1.2.0 Verification"\\n  button "Continue"', action_log: snap.sessions[0].action_log };
          }
          return { ok: true, ...snap };
        },
        onParams() { return () => {}; },
        onAvailability() { return () => {}; },
      };
      setTimeout(() => { if (!isReady) { isReady = true; sendReady(); } }, 1500);
    })();
  </script>
</head>
<body>
  <div id="imp-frame-root"></div>
  ${watchEntry ? `<script type="module" src="${watchEntry}"></script>` : '<main>cs-0123456789ab</main>'}
</body>
</html>`;
}

export function buildSeedDrafts(now = VISUAL_MATRIX_EPOCH_MS) {
  return [
    {
      key: 'omni:draft-1',
      text: 'Unsent release checklist draft: verify tag v1.2.0, changelog, and mobile bundle hash.',
      updatedMs: now - 180000,
      origin: { view: 'chat', params: { channel: 'main' } },
    },
    {
      key: 'omni:draft-2',
      text: 'Follow up on SSE reconnect backoff jitter after overnight soak finishes.',
      updatedMs: now - 1200000,
      origin: { view: 'chat', params: { channel: 'main', thread: 'msg-1' } },
    },
    {
      key: 'omni:draft-3',
      text: 'Confirm whether >ch stays the default channel prefix in the next minor release.',
      updatedMs: now - 3600000,
      origin: { view: 'brief', params: {} },
    },
  ];
}

export function createSeededApi(options) {
  const sha = options.sha;
  const mvpManifest = options.mvpManifest;
  const now = typeof options.now === 'number' ? options.now : VISUAL_MATRIX_EPOCH_MS;
  const uiVersion = options.uiVersion || 'crawler-v1';
  const instanceId = options.instanceId || 'crawler-inst';
  const frameUrlPrefix = options.frameUrlPrefix || '';
  const frameAssetBase = options.frameAssetBase || `/assets/${sha}/ui`;
  const frameComputerUiBase = options.frameComputerUiBase || `/plugin-assets/computer/${sha}/ui`;
  const frameImportMap = options.frameImportMap || {
    imports: {
      '@imp/theme': `${frameAssetBase}/theme/index.js`,
      '@imp/theme/': `${frameAssetBase}/theme/`,
      '@imp/core/': `${frameAssetBase}/core/`,
      '@imp/components/': `${frameAssetBase}/components/`,
    },
  };
  const getScheme = typeof options.getScheme === 'function' ? options.getScheme : () => 'dark';
  const frames = new Map();
  let frameSeq = 0;

  const storeHeaders = {
    'x-imp-store-uid': SEED_STORE_UID,
    'x-imp-store-schema-version': String(SEED_SCHEMA_VERSION),
    'x-imp-store-seq': String(SEED_SEQ),
    'x-imp-store-floor-seq': '0',
  };

  const channels = [
    { id: 'main', name: 'main', label: 'main', kind: 'main', description: 'Primary channel', unread: 0 },
    { id: 'eng', name: 'eng', label: 'eng', kind: 'user', description: 'Engineering', unread: 1 },
    { id: 'ops', name: 'ops', label: 'ops', kind: 'user', description: 'Operations', unread: 0 },
  ];

  const messageTexts = [
    'Release candidate v1.2.0 is staged. Please check the visual matrix and confirm rollout readiness.',
    'Started the full Web and iOS Simulator verification sweep across all 14 registered views.',
    'Nav rail layout switches cleanly in landscape at 874x402 with the omnibox clear of the topbar.',
    'Checked the Automations drawer with cron and store-event triggers; both save and pause cleanly.',
    'Quota alert: Primary Claude Pool is at 68% remaining, while Fast Codex Slot dipped to 18%.',
    'Uploaded pr/104 to tighten SSE reconnect backoff on mobile resume after background sleep.',
    'Reviewed pr/104 — clean diff, zero extra bundle bytes, approved for the next merge batch.',
    'Brief summary updated with 3 pending decisions and 2 shipped navigation improvements.',
    'Chief of Staff staged a reply draft for issue 412 and flagged one overdue design comment.',
    'Flywheel health check completed: Fast Verifier passing, OSS Architecture has 1 item to triage.',
  ];

  const mainPosts = messageTexts.map((text, i) =>
    mkMsgNode(
      `msg-${i + 1}`,
      'main',
      text,
      now - (messageTexts.length - i) * 180000,
      i % 3 === 0 ? 'human:tester' : i % 3 === 1 ? 'agent:lead' : 'agent:worker-1',
      i + 1,
    ),
  );

  const threadReplies = [
    mkMsgNode('msg-rep-1', 'main', 'Smoke suite passed on arm64 simulator and headless Chrome.', now - 900000, 'agent:lead', 11),
    mkMsgNode('msg-rep-2', 'main', 'Verified light and dark contrast on Chat, Brief, Tasks, and Automations.', now - 600000, 'agent:worker-1', 12),
    mkMsgNode('msg-rep-3', 'main', 'Looks solid — proceed once the pending git push approval is cleared.', now - 300000, 'human:tester', 13),
  ];

  const replySummaries = {
    'msg-1': { count: 3, last_reply_at: now - 300000, last_reply_id: 'msg-rep-3', authors: ['agent:lead', 'agent:worker-1', 'human:tester'] },
    'msg-6': { count: 1, last_reply_at: now - 420000, last_reply_id: 'msg-rep-1', authors: ['agent:lead'] },
  };

  const agentSpecs = [
    ['lead', 'lead', 'working', 'claude-sonnet-4-6', 'Coordinating v1.2.0 release checks'],
    ['worker-1', 'worker', 'working', 'gpt-5-codex', 'Running visual matrix across 14 views'],
    ['worker-2', 'worker', 'working', 'claude-sonnet-4-6', 'Hardening SSE reconnect backoff'],
    ['reviewer-1', 'reviewer', 'idle', 'claude-opus-4-7', ''],
    ['worker-3', 'worker', 'idle', 'gpt-5-codex', ''],
    ['cos', 'assistant', 'idle', 'claude-sonnet-4-6', ''],
  ];

  const agentNodes = agentSpecs.map(([id, role, status, model, activeForm], i) =>
    mkAgentNode(id, role, status, model, now, i + 1, activeForm),
  );

  const automationNodes = [
    mkAutomationRule(
      'watch-build',
      'Watch release build',
      true,
      { kind: 'cron', expr: '*/15 * * * *', tz: 'UTC' },
      { kind: 'program', code: 'return { fire: true, reason: "tag updated" };', allowed_tools: [] },
      { kind: 'program', code: 'return { done: true };', allowed_tools: [] },
      now,
      1,
    ),
    mkAutomationRule(
      'triage-issues',
      'Triage stale GitHub issues',
      true,
      { kind: 'cron', expr: '0 */2 * * *', tz: 'UTC' },
      { kind: 'agent', prompt: 'Fire when an open issue has waited over 24h without a reply.', allowed_tools: [] },
      { kind: 'agent', prompt: 'Stage a concise draft reply for review.', allowed_tools: [] },
      now,
      2,
    ),
    mkAutomationRule(
      'digest-brief',
      'Morning brief digest',
      true,
      { kind: 'cron', expr: '0 15 * * 1-5', tz: 'UTC' },
      { kind: 'program', code: 'return { fire: true, reason: "scheduled" };', allowed_tools: [] },
      { kind: 'agent', prompt: 'Summarize pending decisions and shipped changes.', allowed_tools: [] },
      now,
      3,
    ),
    mkAutomationRule(
      'nightly-compact',
      'Nightly archive sweep',
      false,
      { kind: 'cron', expr: '0 4 * * *', tz: 'UTC' },
      { kind: 'program', code: 'return { fire: false, reason: "paused" };', allowed_tools: [] },
      { kind: 'program', code: 'return { done: true };', allowed_tools: [] },
      now,
      4,
    ),
    mkAutomationRun('run-101', 'watch-build', 'cron', 'succeeded', 'v1.2.0 tag verified', now, 240000),
    mkAutomationRun('run-102', 'triage-issues', 'cron', 'succeeded', '1 issue queued', now, 1800000),
    mkAutomationRun('run-103', 'digest-brief', 'cron', 'succeeded', 'Digest posted', now, 7200000),
  ];

  const cosNodes = [
    {
      id: 'inbox:1',
      tags: ['inbox', 'status:pending', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: now - 120000,
      body: {
        scope_id: 'proj-alpha',
        attention_reason: 'approval',
        title: 'Approve staged reply on issue 412',
        draft_id: 'cos:draft:proj-alpha:d-1',
        approver_principal: 'human:tester',
        target_tool: 'github_issue_comment',
        on_edit: 'draft_reply',
      },
    },
    {
      id: 'inbox:2',
      tags: ['inbox', 'status:pending', 'scope_id:team-core'],
      owner: 'agent:cos',
      version: 1,
      updated_at: now - 300000,
      body: {
        scope_id: 'team-core',
        attention_reason: 'triage',
        title: 'Cycle-time p90 up 2x (2 consecutive runs)',
        target_tool: 'flywheel.friction_and_stall_watch',
      },
    },
    {
      id: 'cos:draft:proj-alpha:d-1',
      tags: ['cos.draft', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 2,
      updated_at: now - 90000,
      body: {
        scope_id: 'proj-alpha',
        loop_run_id: 'cos:run:proj-alpha:1',
        target_tool: 'github_issue_comment',
        stage_policy: 'always_review',
        approver_principal: 'human:tester',
        payload_sha256: SHA_A,
        preview_summary: 'Reply to issue 412 (unanswered 25h)',
        payload: { repo: 'acme/impromptu', issue_number: 412, body: 'Thanks! Fix is queued in v1.2.0.' },
        hwm_trust_class: 'untrusted_external',
        created_at_ms: now - 180000,
      },
    },
    {
      id: 'cos:draft:proj-alpha:d-2',
      tags: ['cos.draft', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: now - 600000,
      body: {
        scope_id: 'proj-alpha',
        loop_run_id: 'cos:run:proj-alpha:2',
        target_tool: 'github_issue_comment',
        stage_policy: 'always_review',
        approver_principal: 'human:tester',
        payload_sha256: SHA_B,
        preview_summary: 'Nudge stale PR 88 for review',
        payload: { pr: 88, body: 'Friendly ping on review.' },
        hwm_trust_class: 'internal_tool',
        created_at_ms: now - 600000,
      },
    },
    {
      id: 'cos:commit:proj-alpha:c-1',
      tags: ['cos.commitment', 'scope_id:proj-alpha'],
      owner: 'human:tester',
      version: 1,
      updated_at: now - 60000,
      body: {
        scope_id: 'proj-alpha',
        title: 'Reply to scoped-state design comment',
        owner_principal: 'human:tester',
        counterparty: 'human:alice',
        due_at_ms: now - 7200000,
        hwm_trust_class: 'verified_human',
      },
    },
    {
      id: 'cos:commit:personal:c-2',
      tags: ['cos.commitment', 'scope_id:personal'],
      owner: 'human:tester',
      version: 1,
      updated_at: now - 120000,
      body: {
        scope_id: 'personal',
        title: 'Renew domain registration',
        owner_principal: 'human:tester',
        counterparty: 'human:alice',
        due_at_ms: now + 14 * 86400000,
        hwm_trust_class: 'verified_human',
      },
    },
    {
      id: 'cos:run:proj-alpha:1',
      tags: ['cos.loop_run', 'status:paused_human', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 4,
      updated_at: now - 60000,
      body: {
        scope_id: 'proj-alpha',
        loop_def_id: 'cos:loop_def:github:issue_followup',
        current_step: 'draft_reply',
        iteration: 2,
        budget: { tokens: 36400, steps: 45 },
        subject_key: 'acme/impromptu#412',
        hwm_trust_class: 'untrusted_external',
        updated_at_ms: now - 60000,
      },
    },
    {
      id: 'cos:trigger_def:github:issue_activity',
      tags: ['cos.trigger_def', 'status:available', 'scope_id:proj-alpha'],
      owner: 'agent:cos',
      version: 1,
      updated_at: now - 60000,
      body: {
        id: 'issue_activity',
        title: 'GitHub issue or comment synced',
        provider_pkg: 'github',
        provider_ring: 'ring1a',
      },
    },
  ];

  const channelNodes = channels.map((c) => ({
    id: `channel:${c.id}`,
    tags: ['channel', `channel:${c.id}`, ...(c.kind === 'user' ? ['user_channel'] : [])],
    owner: 'human:tester',
    version: 1,
    updated_at: now - 86400000,
    body: { name: c.name, label: c.label, source: c.kind === 'main' ? 'system' : 'user', description: c.description, created_by: 'human:tester', created_at: now - 86400000 },
  }));

  const storeNodes = [...channelNodes, ...agentNodes, ...automationNodes, ...cosNodes];
  const storeEdges = [
    { src: 'automation:default:watch-build', dst: 'automation_run:watch-build:run-101', kind: 'automation.run', created_at: now - 240000 },
    { src: 'automation:default:triage-issues', dst: 'automation_run:triage-issues:run-102', kind: 'automation.run', created_at: now - 1800000 },
    { src: 'automation:default:digest-brief', dst: 'automation_run:digest-brief:run-103', kind: 'automation.run', created_at: now - 7200000 },
  ];

  const evalStoreRead = (reqObj) => {
    if (reqObj === 'SyncMeta') {
      return { SyncMeta: { store_uid: SEED_STORE_UID, schema_version: SEED_SCHEMA_VERSION, head_seq: SEED_SEQ, events_floor_seq: 0 } };
    }
    const o = reqObj && typeof reqObj === 'object' ? reqObj : {};
    if ('Snapshot' in o) {
      const reads = Array.isArray(o.Snapshot?.reads) ? o.Snapshot.reads : [];
      return {
        Snapshot: {
          store_uid: SEED_STORE_UID,
          schema_version: SEED_SCHEMA_VERSION,
          seq: SEED_SEQ,
          events_floor_seq: 0,
          results: reads.map((r) => evalStoreRead(r)),
        },
      };
    }
    if ('Node' in o) {
      const id = o.Node?.id ?? '';
      return { Node: storeNodes.find((n) => n.id === id) ?? null };
    }
    if ('Nodes' in o) {
      const q = o.Nodes ?? {};
      const xs = storeNodes.filter(
        (n) =>
          (!q.tags?.length || q.tags.every((t) => n.tags.includes(t))) &&
          (!q.any_tags?.length || q.any_tags.some((t) => n.tags.includes(t))) &&
          (!q.exclude_tags?.length || q.exclude_tags.every((t) => !n.tags.includes(t))),
      );
      return { Nodes: xs.slice(0, typeof q.limit === 'number' ? q.limit : 100) };
    }
    if ('Edges' in o) {
      const q = o.Edges ?? {};
      return {
        Edges: storeEdges.filter(
          (e) => (!q.src || e.src === q.src) && (!q.dst || e.dst === q.dst) && (!q.kind || e.kind === q.kind),
        ),
      };
    }
    if ('TableGet' in o) return { TableRow: null };
    if ('TableQuery' in o) return { TableRows: [] };
    if ('TagCounts' in o) return { TagCounts: [] };
    return {};
  };

  const mkFeed = (channel) => ({
    ok: true,
    seq: SEED_SEQ,
    head_seq: SEED_SEQ,
    channel: channel || 'main',
    posts: mainPosts,
    edges: [],
    reply_summaries: replySummaries,
    has_more: false,
    next_cursor: null,
  });

  const mkThread = (rid) => {
    const root = mainPosts.find((m) => m.id === rid) ?? mainPosts[0];
    return {
      ok: true,
      seq: SEED_SEQ,
      thread_root_id: root.id,
      channel: 'main',
      root,
      replies: threadReplies,
      edges: threadReplies.map((r) => ({ src: r.id, dst: `node:${root.id}`, kind: 'replies_to', created_at: r.updated_at })),
      has_more: false,
      next_cursor: null,
    };
  };

  const claudeSetup = {
    id: 'claude',
    name: 'claude',
    plugin: 'claude',
    display_name: 'Claude',
    enabled: true,
    installed: true,
    ready: true,
    status: 'ready',
    state: 'ready',
    badge: 'Ready',
    has_setup: true,
    summary: 'Claude Code CLI v2.1.14 signed in and ready.',
    binaries: [{ name: 'Claude Code CLI', binary: 'claude', optional: false, state: 'ready', detected_version: '2.1.14' }],
    auth: { label: 'Claude subscription', authenticated: true, satisfied_by_secret: false },
    secrets: [],
    models: [
      { id: 'claude-sonnet-4-6', label: 'Claude Sonnet 4.6', enabled: true, is_default: true },
      { id: 'claude-opus-4-7', label: 'Claude Opus 4.7', enabled: true, is_default: false },
    ],
  };

  const codexSetup = {
    id: 'codex',
    name: 'codex',
    plugin: 'codex',
    display_name: 'OpenAI Codex',
    enabled: true,
    installed: true,
    ready: true,
    status: 'ready',
    state: 'ready',
    badge: 'Ready',
    has_setup: true,
    summary: 'Codex CLI v0.42.0 authenticated and ready.',
    binaries: [{ name: 'Codex CLI', binary: 'codex', optional: false, state: 'ready', detected_version: '0.42.0' }],
    auth: { label: 'API key', authenticated: true, satisfied_by_secret: true },
    secrets: [],
    models: [{ id: 'gpt-5-codex', label: 'GPT-5 Codex', enabled: true, is_default: false }],
  };

  const runtimeSessions = [
    {
      session_id: 'sess-01',
      agent_id: 'claude',
      runtime_id: 'claude',
      title: 'Refactor checkpoint revert flow',
      model: 'claude-sonnet-4-6',
      cwd: '/repo/impromptu',
      status: 'ready',
      turn_count: 3,
      checkpoints: [
        { checkpoint_id: 'cp-001', label: 'Before coordinator refactor', created_at_ms: now - 180000 },
        { checkpoint_id: 'cp-002', label: 'Added quota wake dedupe', created_at_ms: now - 60000 },
      ],
    },
    {
      session_id: 'sess-02',
      agent_id: 'codex',
      runtime_id: 'codex',
      title: 'Audit MCP capability scopes',
      model: 'gpt-5-codex',
      cwd: '/repo/impromptu',
      status: 'interrupted',
      turn_count: 4,
      checkpoints: [],
    },
  ];

  const pipelineItems = [
    { id: 'task-1', title: 'Harden SSE reconnect backoff', stage: 'working', stage_label: 'Working', status: 'in_progress', raw_status: 'in_progress', priority: 1, owner: 'worker-2', age_ms: 420000, change_ref: 'pr/104' },
    { id: 'task-2', title: 'Add visual matrix coverage gate', stage: 'working', stage_label: 'Working', status: 'in_progress', raw_status: 'in_progress', priority: 1, owner: 'worker-1', age_ms: 600000, change_ref: 'pr/105' },
    { id: 'task-3', title: 'Trim landscape bottombar padding', stage: 'in_review', stage_label: 'In Review', status: 'in_review', raw_status: 'in_review', priority: 2, owner: 'worker-1', age_ms: 900000, change_ref: 'pr/103' },
    { id: 'task-4', title: 'Normalize plugin config defaults', stage: 'approved', stage_label: 'Approved', status: 'approved', raw_status: 'approved', priority: 1, owner: 'worker-3', age_ms: 180000, change_ref: 'pr/101' },
    { id: 'task-5', title: 'Index automation run history', stage: 'queued', stage_label: 'Queued', status: 'todo', raw_status: 'todo', priority: 2, age_ms: 300000, queued_bucket: 'ready' },
    { id: 'task-6', title: 'Document offline bundle signing', stage: 'queued', stage_label: 'Queued', status: 'todo', raw_status: 'todo', priority: 3, age_ms: 1200000, queued_bucket: 'ready' },
    { id: 'task-7', title: 'Emit shell build-id response header', stage: 'submitted', stage_label: 'Promoting', status: 'approved', raw_status: 'approved', priority: 1, owner: 'worker-2', age_ms: 240000, change_ref: 'pr/100' },
    { id: 'task-8', title: 'Escape clears active view filters', stage: 'landed', stage_label: 'Landed', status: 'done', raw_status: 'done', priority: 2, owner: 'worker-1', age_ms: 3600000, change_ref: 'pr/99' },
  ];

  const quotaProfiles = [
    {
      bucket_key: 'slot:claude-primary',
      provider: 'anthropic',
      surface: 'slot',
      bucket_id: 'claude-primary',
      display_name: 'Primary Claude Pool',
      sharing_scope: 'slot',
      remaining_fraction: 0.68,
      reset_at_ms: now + 3 * 3600000,
      updated_ms: now - 15000,
      assigned_agents: 4,
      active_agents: 2,
      working_agents: 2,
      meta: { poolKind: 'slot', regime: 'shared_guardrail' },
    },
    {
      bucket_key: 'slot:codex-fast',
      provider: 'openai',
      surface: 'slot',
      bucket_id: 'codex-fast',
      display_name: 'Fast Codex Slot',
      sharing_scope: 'slot',
      remaining_fraction: 0.18,
      reset_at_ms: now + 45 * 60000,
      updated_ms: now - 10000,
      assigned_agents: 2,
      active_agents: 1,
      working_agents: 1,
      meta: { poolKind: 'slot', regime: 'shared_guardrail' },
    },
    {
      bucket_key: 'slot:review-reserve',
      provider: 'anthropic',
      surface: 'slot',
      bucket_id: 'review-reserve',
      display_name: 'Review Reserve Pool',
      sharing_scope: 'slot',
      remaining_fraction: 0.91,
      reset_at_ms: now + 5 * 3600000,
      updated_ms: now - 20000,
      assigned_agents: 1,
      active_agents: 0,
      working_agents: 0,
      meta: { poolKind: 'slot', regime: 'shared_guardrail' },
    },
  ];

  const catalogModels = [
    { id: 'claude-sonnet-4-6', provider: 'anthropic', status: 'live', available: true, meta: { bucket_key: 'slot:claude-primary' } },
    { id: 'claude-opus-4-7', provider: 'anthropic', status: 'live', available: true, meta: { bucket_key: 'slot:review-reserve' } },
    { id: 'gpt-5-codex', provider: 'openai', status: 'live', available: true, meta: { bucket_key: 'slot:codex-fast' } },
  ];

  const viewClasses = [
    mkViewClass('task-pulse', 'Task Pulse', 'Live pipeline throughput, queue depth, and review cycle times.', 'check-square', 'user', 'imp.view@1', now, 1),
    mkViewClass('release-board', 'Release Readiness', 'Checklist of verification suites and rollout gates for v1.2.0.', 'eye', 'workspace_repo', 'imp.view@1', now, 2),
    mkViewClass('quota-watch', 'Quota Burn Watch', 'Shared-slot remaining headroom and reset countdowns.', 'gauge', 'user', 'imp.view@1', now, 3),
    mkViewClass('ops-runbook', 'Incident Runbook', 'On-call recovery steps and store compaction notes.', 'code', 'user', 'imp.markdown@1', now, 4),
  ];

  const briefOv = (id) => [
    { id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'snooze', item_id: id } },
    { id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions', body: { action: 'dismiss', item_id: id } },
  ];

  function handle(rawPathname, method, body, searchParams) {
    const pathname = rawPathname.replace(/^\/stores\/[a-z0-9][a-z0-9_-]{0,31}(?=\/api\/v1\/)/, '');
    const sp = searchParams || new URLSearchParams();
    const ok = (payload, extraHeaders) => ({
      status: 200,
      payload,
      headers: extraHeaders ? { ...storeHeaders, ...extraHeaders } : storeHeaders,
    });

    if (pathname === '/api/mvp/plugins') return ok(mvpManifest);
    if (pathname === '/api/version') {
      return ok({
        ui_version: uiVersion,
        ui_build_id: uiVersion,
        version: '0.1.0',
        asset_manifest_hash: sha,
        build_id: uiVersion,
        schema_version: SEED_SCHEMA_VERSION,
        min_client_schema: 1,
        min_client_schema_version: 1,
      });
    }
    if (pathname === '/api/hello' || pathname === '/api/auth/status') {
      return ok({
        ok: true,
        capabilities: [],
        auth_required: false,
        principal: 'human:tester',
        user_name: 'tester',
        instance_id: instanceId,
        store_id: 'default',
        store_uid: SEED_STORE_UID,
        schema_version: SEED_SCHEMA_VERSION,
        role: 'owner',
      });
    }
    if (pathname === '/api/settings') {
      return ok({
        file: { path: '/etc/impromptu/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: true,
        unmodeledSections: [],
        sections: [
          {
            id: 'ui',
            title: 'Appearance',
            description: 'Theme and density preferences.',
            fields: [
              {
                path: 'ui.theme',
                label: 'Theme',
                kind: 'enum',
                value: 'default',
                default: 'default',
                options: [
                  { value: 'default', label: 'Default' },
                  { value: 'warm-paper', label: 'Warm Paper' },
                  { value: 'terminal', label: 'Terminal' },
                ],
              },
              {
                path: 'ui.color_scheme',
                label: 'Color scheme',
                kind: 'enum',
                value: 'dark',
                default: 'dark',
                options: [
                  { value: 'dark', label: 'Dark' },
                  { value: 'light', label: 'Light' },
                ],
              },
            ],
          },
        ],
      });
    }
    if (
      pathname === '/api/frame-preview.svg' ||
      /^\/plugin-assets\/computer\/[0-9a-f]{16}\/live\/[A-Za-z0-9_-]+\/\d+\.(?:png|jpe?g|webp|svg)$/.test(pathname)
    ) {
      return { status: 200, contentType: SVG_MIME, payload: PREVIEW_SVG, headers: storeHeaders };
    }
    if (pathname === '/api/frame' && method === 'POST') {
      frameSeq += 1;
      const cap = hexToken(frameSeq, '102030405060708000000000');
      const initNonce = hexToken(frameSeq, 'a1b2c3d4e5f6070800000000');
      const scheme = (body && typeof body.scheme === 'string' && body.scheme) || getScheme();
      const html = buildComputerFrameHtml({
        nonce: initNonce,
        scheme,
        assetBase: frameAssetBase,
        computerUiBase: frameComputerUiBase,
        frameImageUrl: `${frameUrlPrefix}/api/frame-preview.svg`,
        importMap: frameImportMap,
      });
      frames.set(cap, { initNonce, html });
      return ok({ url: `${frameUrlPrefix}/api/frame/${cap}`, cap, initNonce, init_nonce: initNonce });
    }
    const frameM = /^\/api\/frame\/([0-9a-f]{32})$/.exec(pathname);
    if (frameM && frames.has(frameM[1])) {
      return { status: 200, contentType: HTML_MIME, payload: frames.get(frameM[1]).html, headers: storeHeaders };
    }
    if (pathname === '/api/channels') {
      return ok({ ok: true, seq: SEED_SEQ, channels });
    }
    if (pathname === '/api/feed' || pathname === '/api/messages' || pathname === '/api/bootstrap') {
      const tid = sp.get('thread_root_id');
      if (tid) return ok(mkThread(tid));
      return ok(mkFeed(sp.get('channel') || 'main'));
    }
    if (pathname === '/api/boot') {
      const view = sp.get('view') || 'chat';
      return ok({
        ok: true,
        as_of_seq: SEED_SEQ,
        seq: SEED_SEQ,
        head_seq: SEED_SEQ,
        store_uid: SEED_STORE_UID,
        schema_version: SEED_SCHEMA_VERSION,
        ui_version: uiVersion,
        domain_revs: { channels: 1, 'feed:main': 1, tasks: 1, views: 1, settings: 1 },
        viewer_revs: { channels: 0, 'feed:main': 0 },
        chrome_summary: {
          seq: SEED_SEQ,
          store_id: 'default',
          waiting_count: 3,
          waiting_for_me_count: 3,
          open_approvals: 1,
          active_tasks: 3,
          tasks: null,
        },
        active_seed: view === 'chat' ? { view: 'chat', channel: 'main', channels, feed: mkFeed('main') } : null,
      });
    }
    if (pathname === '/api/brief') {
      return ok({
        ok: true,
        schema_version: 1,
        store_id: 'default',
        viewer_principal: 'human:tester',
        now_ms: now,
        head_seq: SEED_SEQ,
        state_version: 1,
        watermark: { first_visit: false, caught_up_at_ms: now - 7200000, caught_up_seq: 10, since_ms: now - 7200000, since_seq: 10, can_undo: false },
        plugins: { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true },
        decide_count: 3,
        decide_truncated: false,
        snoozed_count: 0,
        dismissed_count: 0,
        next_expiry_ms: null,
        decide: [
          {
            id: 'approval:inbox:inb-1',
            revision: 'r1:1111000000000001',
            kind: 'approval',
            source: 'inbox',
            priority: 1,
            blocks_count: 2,
            since_ms: now - 900000,
            age_ms: 900000,
            title: 'Allow git push on repo-alpha',
            summary: 'Push release tag v1.2.0',
            route: '/?view=chat',
            links: { inbox_id: 'inb-1' },
            actions: [
              {
                id: 'allow_once',
                label: 'Allow',
                door: 'one_way',
                method: 'POST',
                path: '/api/inbox/inb-1/respond',
                body: { decision: 'allow_once' },
                primary: true,
                confirm: { title: 'Allow git push?', message: 'Grants one-time push access.', confirm_label: 'Allow once' },
              },
              ...briefOv('approval:inbox:inb-1'),
            ],
            detail: { tool: 'run_shell_command', command: 'git push origin v1.2.0', target: 'repo-alpha' },
          },
          {
            id: 'decision:task:t-10',
            revision: 'r1:2222000000000002',
            kind: 'decision',
            source: 'tasks',
            priority: 2,
            blocks_count: 0,
            since_ms: now - 600000,
            age_ms: 600000,
            title: 'Choose channel prefix syntax',
            summary: 'Pick default prefix for routing',
            options: ['>ch', '#ch'],
            default_option: '>ch',
            route: '/?view=tasks&task=task-1',
            links: { task_id: 'task-1', thread_id: 'msg-1', channel: 'main' },
            actions: [
              { id: 'opt_0', label: 'Yes', door: 'two_way', method: 'POST', path: '/api/tasks/task-1/decide', body: { choice: '>ch' }, primary: true },
              ...briefOv('decision:task:t-10'),
            ],
            detail: { decision: { question: 'Use >ch as default?', recommendation: '>ch' }, latest_message: 'Waiting on your prefix pick.' },
          },
          {
            id: 'triage:binding:b-9',
            revision: 'r1:3333000000000003',
            kind: 'triage',
            source: 'flywheel',
            priority: 1,
            blocks_count: 0,
            since_ms: now - 300000,
            age_ms: 300000,
            title: 'Issue 142 from manual intake',
            summary: 'Retry flaky upload fixture',
            route: '/?view=flywheel&focus=b-9',
            links: { binding_id: 'b-9' },
            actions: [
              { id: 'accept', label: 'Accept', door: 'two_way', method: 'POST', path: '/api/flywheel/triage/b-9/accept', body: { expected_revision: 'rev-1' }, primary: true },
              ...briefOv('triage:binding:b-9'),
            ],
            detail: { external_url: 'https://example.test/issues/142', source_kind: 'manual' },
          },
        ],
        know: {
          narrative: {
            id: 'bn-1',
            version: 1,
            summary: 'Two navigation slices shipped cleanly; one quota pool is tight.',
            highlights: ['Nav drag-and-drop verified', 'Fast Codex Slot dropped to 18% remaining'],
            author: 'agent:cos',
            as_of_ms: now - 120000,
          },
          shipped_count: 2,
          shipped: [
            {
              id: 'shipped:goal:g-1',
              kind: 'goal',
              title: 'Navigation polish',
              count: 2,
              latest_at_ms: now - 1800000,
              route: '/?view=tasks&task=task-8',
              items: [
                { id: 's-1', kind: 'task', title: 'Nav reorder', at_ms: now - 2000000, change_ref: 'pr/98', route: '/?view=tasks&task=task-8' },
                { id: 's-2', kind: 'task', title: 'Escape clears filters', at_ms: now - 1800000, change_ref: 'pr/99', route: '/?view=tasks&task=task-8' },
              ],
            },
          ],
          heads_up: [
            {
              id: 'heads_up:quota:codex-fast',
              revision: 'r1:4444000000000004',
              kind: 'quota',
              source: 'models',
              severity: 'warn',
              title: 'Quota tight on Fast Codex Slot',
              summary: '18% remaining in 5h window',
              at_ms: now - 400000,
              route: '/?view=quota&focus=slot:codex-fast',
              actions: [{ id: 'dismiss', label: 'Dismiss', door: 'two_way', method: 'POST', path: '/api/brief/actions' }],
              detail: { window: '5h', remaining_pct: 18 },
            },
          ],
          staged: [],
        },
        in_motion: {
          counts: { active: 5, running: 2, in_review: 1, queued: 2, approved: 1, blocked: 0, agents_working: 3, agents_online: 6 },
          goals: [{ id: 'g-2', title: 'Release hardening', status: 'in_progress', priority: 1, done: 3, active: 2, total: 5, route: '/?view=tasks' }],
          health: { status: 'healthy', total: 4, passing: 3, warning: 1, failing: 0, pending: 0 },
          quota: { bucket_key: 'slot:codex-fast', label: 'Fast Codex Slot', used_pct: 82, remaining_pct: 18, window: '5h', health: 'warn', tight_count: 1 },
          links: [
            { view: 'tasks', label: 'Tasks', href: '/?view=tasks' },
            { view: 'flywheel', label: 'Flywheel', href: '/?view=flywheel' },
            { view: 'diff', label: 'Diff', href: '/?view=diff' },
            { view: 'agents', label: 'Agents', href: '/?view=agents' },
            { view: 'quota', label: 'Quota', href: '/?view=quota' },
            { view: 'views', label: 'Views', href: '/?view=views' },
          ],
        },
      });
    }
    if (pathname === '/api/waiting' || pathname === '/api/inbox') {
      return ok({ ok: true, seq: SEED_SEQ, items: [], waiting: [] });
    }
    if (pathname === '/api/agents') {
      return ok({
        ok: true,
        seq: SEED_SEQ,
        agents: agentSpecs.map(([id, role, status, model, activeForm], i) => ({
          id,
          name: id,
          role,
          status,
          model,
          heartbeat_ms: now - (i + 1) * 1500,
          updated_at: now - (i + 1) * 2000,
          ...(activeForm ? { active_form: activeForm } : {}),
        })),
        humans: [{ id: 'tester', name: 'tester', role: 'owner' }],
        agent_types: [],
        items: [],
      });
    }
    if (pathname === '/api/agents/runtimes') {
      return ok({
        ok: true,
        agents_plugin_running: true,
        contract_group: 'agent_runtimes',
        contract_group_title: 'Agent Runtimes',
        runtimes: [
          {
            runtime_id: 'claude',
            plugin_id: 'claude',
            display_name: 'Claude Code',
            description: 'Native Claude Code peer agent runtime.',
            provider_family: 'anthropic',
            runtime_version: '2.1.14',
            contract_version: 1,
            contract_group: 'agent_runtimes',
            contract_group_title: 'Agent Runtimes',
            enabled: true,
            registered: true,
            running: true,
            models: ['claude-sonnet-4-6', 'claude-opus-4-7'],
            presets: [],
            capabilities: { resume: true, fork: true, revert: true, steer: true, cancel: true, live_usage: true, live_quota: true },
            setup: claudeSetup,
          },
          {
            runtime_id: 'codex',
            plugin_id: 'codex',
            display_name: 'OpenAI Codex',
            description: 'OpenAI Codex app-server runtime.',
            provider_family: 'openai',
            runtime_version: '0.42.0',
            contract_version: 1,
            contract_group: 'agent_runtimes',
            contract_group_title: 'Agent Runtimes',
            enabled: true,
            registered: true,
            running: true,
            models: ['gpt-5-codex', 'o3'],
            presets: [],
            capabilities: { resume: true, fork: true, revert: true, steer: true, cancel: true, live_usage: true },
            setup: codexSetup,
          },
        ],
        profiles: [],
        warnings: [],
      });
    }
    if (pathname === '/api/agents/sessions') {
      return ok({ ok: true, sessions: runtimeSessions, pending_interactions: [], quota_wakes: [] });
    }
    const sessTapeM = /^\/api\/agents\/sessions\/([^/]+)\/tape$/.exec(pathname);
    if (sessTapeM) {
      return ok({ ok: true, session_id: sessTapeM[1], events: [], last_seq: 0 });
    }
    const sessM = /^\/api\/agents\/sessions\/([^/]+)$/.exec(pathname);
    if (sessM) {
      const sess = runtimeSessions.find((s) => s.session_id === sessM[1]) ?? runtimeSessions[0];
      return ok({ ok: true, session: sess, file_checkpoints: [], pending_interactions: [], quota_wakes: [] });
    }
    if (pathname === '/api/agents/quota') {
      return ok({
        ok: true,
        now_ms: now,
        total_events: 9,
        billed_usd: 0.48,
        shadow_usd: 4.12,
        buckets: [
          {
            effective_bucket_key: 'anthropic:subscription:acct_9f21a0',
            is_subscription: true,
            event_count: 6,
            totals: { uncached_input_tokens: 34000, cache_read_tokens: 210000, output_tokens: 18000 },
            billed_usd: 0,
            shadow_usd: 4.12,
          },
          {
            effective_bucket_key: 'openai:api_key:fp8_9c4e21b8',
            is_subscription: false,
            event_count: 3,
            totals: { uncached_input_tokens: 12000, cache_read_tokens: 48000, output_tokens: 6400 },
            billed_usd: 0.48,
            shadow_usd: 0,
          },
        ],
      });
    }
    if (pathname === '/api/agents/interactions') {
      return ok({ ok: true, interactions: [], items: [], wakes: [] });
    }
    if (pathname === '/api/plugins/setup' || pathname === '/api/setup/providers' || pathname === '/api/plugins') {
      return ok({ ok: true, plugins: [claudeSetup, codexSetup], providers: [] });
    }
    if (pathname === '/api/models/catalog' || pathname === '/api/roles/pools') {
      return ok({
        ok: true,
        default_model: 'claude-sonnet-4-6',
        models: catalogModels,
        providers: [],
        roles: [],
        pools: [],
      });
    }
    if (pathname.startsWith('/api/quota/') || pathname.startsWith('/api/usage/')) {
      return ok({
        ok: true,
        schema_version: 1,
        generated_at_ms: now,
        as_of_seq: SEED_SEQ,
        window: sp.get('window') || '5m',
        default_model: 'claude-sonnet-4-6',
        models: catalogModels,
        endpoints: [],
        slots: [],
        pools: [],
        quota_profiles: quotaProfiles,
        quota_snapshots: [],
        switch_plan: [],
        series: [],
        snapshots: [],
      });
    }
    if (pathname === '/api/tasks/summary') {
      return ok({ ok: true, count: 1, hidden: false, preset: 'needs_decision', tone: 'warn', cap: 99, total: pipelineItems.length });
    }
    if (pathname === '/api/tasks/pipeline') {
      const win = sp.get('window') || '24h';
      return ok({
        ok: true,
        window: win,
        source: 'all',
        executor: 'all',
        store_id: 'default',
        now_ms: now,
        warming: false,
        truncated: false,
        control_endpoint: '/api/tasks/pipeline/control',
        capabilities: { dispatch_control: true, train_control: true, swarm_enabled: true, flywheel_enabled: true, flywheel_running: true },
        summary: {
          active_wip: 5,
          queued: 2,
          ready: 2,
          dag_waiting: 0,
          attention_blocked: 0,
          stopped: 0,
          oldest_ready_age_ms: 1200000,
          working: 2,
          in_review: 1,
          in_flight: 3,
          workers_active: 3,
          workers_max: 6,
          reviewers_active: 1,
          approved: 1,
          approved_in_batch: 1,
          approved_waiting_batch: 0,
          submitted: 1,
          promoting_target_tip: 513,
          live_promoted_rev: 512,
          landed_in_window: 8,
          landed_today: 8,
          landed_last_1h: 2,
          closed_no_change_in_window: 0,
          changes_per_hr: 0.8,
          rolling_changes_per_hr: 1.2,
          bottleneck_stage: 'none',
          bottleneck_reason: '',
          cycle_sample_count: 8,
          median_cycle_ms: 1080000,
          p90_cycle_ms: 2340000,
        },
        stages: [
          { id: 'queued', label: 'Queued', count: 2, sample_count: 8, median_dwell_ms: 180000, p90_dwell_ms: 420000 },
          { id: 'working', label: 'Working', count: 2, sample_count: 8, median_dwell_ms: 540000, p90_dwell_ms: 1200000 },
          { id: 'in_review', label: 'In Review', count: 1, sample_count: 8, median_dwell_ms: 180000, p90_dwell_ms: 360000 },
          { id: 'approved', label: 'Approved', count: 1, sample_count: 8, median_dwell_ms: 90000, p90_dwell_ms: 180000 },
          { id: 'submitted', label: 'Submitted', count: 1, sample_count: 8, median_dwell_ms: 120000, p90_dwell_ms: 240000 },
          { id: 'landed', label: 'Landed', count: 8, sample_count: 8, median_dwell_ms: null, p90_dwell_ms: null },
        ],
        lane_health: {
          circuit_breaker: { configured: true, state: 'closed', label: 'OK', parked_count: 0, parked_items: [], stopped_count: 0, stopped_items: [], circuit_open: false },
          dispatch: { enabled: true, paused: false, state: 'running', label: 'Running', active_workers: 3, max_workers: 6, active_reviewers: 1 },
          submit_lane: { configured: true, controls_enabled: true, state: 'verifying', paused: false, queued: 1, in_batch: 1, waiting_batch: 0, active: 1, active_prep: { batch_id: '42', phase: 'verifying' }, batches: [{ batch_id: '42', phase: 'verifying', tier: 'ui', task_ids: ['task-4'], count: 1 }] },
          promote_lane: { configured: true, controls_enabled: true, state: 'idle', paused: false, promoting: 1, target_tip: 513, live_promoted_rev: 512 },
        },
        items: pipelineItems,
        items_total: pipelineItems.length,
        pressure_series: { bucket_ms: 3600000, buckets: [] },
        throughput_series: { bucket_ms: 3600000, buckets: [] },
        trends: { window: win, buckets: [] },
      });
    }
    if (pathname === '/api/tasks' || pathname.startsWith('/api/tasks/')) {
      return ok({
        ok: true,
        seq: SEED_SEQ,
        tasks: pipelineItems.map((it, i) => ({
          id: it.id,
          title: it.title,
          status: it.status,
          priority: it.priority,
          owner: it.owner || 'worker-1',
          is_container: false,
          version: 1,
          updated_at: now - (i + 1) * 60000,
          tags: ['task'],
          children_ids: [],
          depends_on: [],
          derived_from: [],
          origins: [],
          prerequisites: [],
        })),
        items: pipelineItems,
        proposals: [],
        columns: ['todo', 'in_progress', 'in_review', 'approved', 'done'],
        has_more: false,
        next_cursor_ts: null,
        next_cursor_id: null,
      });
    }
    if (pathname === '/api/flywheel/dashboard') {
      return ok({
        ok: true,
        seq: SEED_SEQ,
        window: sp.get('window') || '24h',
        now_ms: now,
        generated_at_ms: now,
        summary: { pending_triage_count: 1, active_tasks: 3, landed_count: 8, paused: false },
        sources: [
          { id: 'store', label: 'Store', kind: 'store_channel', triage: 'auto', executor: 'impromptu', active: 5, active_count: 5, blocked: 0, landed_in_window: 6, landed_count: 6 },
          { id: 'health', label: 'Health', kind: 'self', triage: 'manual', executor: 'impromptu', active: 1, active_count: 1, blocked: 0, landed_in_window: 2, landed_count: 2 },
        ],
        executors: [
          { id: 'impromptu', label: 'Impromptu Swarm', active: 3, max: 6, landed_in_window: 8, status: 'running' },
        ],
        merge_train: { merges_in_window: 8, success_rate: 1, rollback_count: 0, conflict_count: 0, queue_depth: 1, pending_promotions: 1, promoted_rev: 512, submit_status: 'ok', promote_status: 'ok', canary_phase: 'soaking' },
        triage_counts: { pending: 1, fixing: 1, snoozed: 0, dismissed: 0 },
        lanes: [],
        attention: [],
        attention_items: [],
        attention_items_total: 0,
        auto_fixing: [],
        auto_fixing_total: 0,
        triage: [],
      });
    }
    if (pathname === '/api/flywheel/health') {
      return ok({
        ok: true,
        enabled: true,
        seq: SEED_SEQ,
        now_ms: now,
        suites: [
          {
            suite_id: 'arch-oss',
            label: 'OSS Architecture',
            kind: 'static',
            gate: 'triage',
            enabled: true,
            configured: true,
            snapshot_version: 19,
            last_run_at_ms: now - 300000,
            last_promoted_rev: 512,
            last_status: 'fail',
            ratchet_ok: false,
            display_status: 'needs_triage',
            freshness: { state: 'current', label: '@512 · 5m ago', detail: 'Current at @512', fix_promoted_since_run: false },
            counts: { unhandled_errors: 1, fixing: 1, snoozed: 0, dismissed: 0, over_limit: 1, within_limit: 2, at_goal: 6 },
            linked_tasks: ['task-2'],
            metrics: [
              { id: 'l2_sibling_dep_edges', label: 'L2 sibling edges (G1)', value: 0, unit: 'edges', direction: 'down', baseline: 0, target: 0 },
              { id: 'ui_domain_api_loc', label: 'UI domain API LOC (G10)', value: 24819, unit: 'loc', direction: 'down', baseline: 24777, target: 1500 },
            ],
            open_violations: [
              {
                fingerprint: 'fp-g10',
                gate_id: 'G10',
                severity: 'error',
                summary: 'Helper complexity above target in route adapter',
                binding_id: 'bind-g10',
                binding_revision: 'rev-1',
              },
            ],
            history: [],
          },
          {
            suite_id: 'verify-fast',
            label: 'Fast Verifier',
            kind: 'static',
            gate: 'blocking',
            enabled: true,
            configured: true,
            last_run_at_ms: now - 180000,
            last_promoted_rev: 512,
            last_status: 'pass',
            ratchet_ok: true,
            display_status: 'passing',
            freshness: { state: 'current', label: '@512 · 3m ago', detail: 'Current at @512', fix_promoted_since_run: false },
            counts: { at_goal: 4 },
            metrics: [{ id: 'core_deps', label: 'Core forbidden deps', value: 0, unit: 'edges', direction: 'down', baseline: 0, target: 0 }],
            open_violations: [],
            history: [],
          },
          {
            suite_id: 'visual-matrix',
            label: 'Visual Matrix',
            kind: 'ui',
            gate: 'blocking',
            enabled: true,
            configured: true,
            last_run_at_ms: now - 120000,
            last_promoted_rev: 512,
            last_status: 'pass',
            ratchet_ok: true,
            display_status: 'passing',
            freshness: { state: 'current', label: '@512 · 2m ago', detail: 'Current at @512', fix_promoted_since_run: false },
            counts: { at_goal: 14 },
            metrics: [{ id: 'covered_views', label: 'Covered views', value: 14, unit: 'views', direction: 'up', baseline: 14, target: 14 }],
            open_violations: [],
            history: [],
          },
        ],
        findings: [],
        bindings: [],
        triage_counts: { pending: 1, deferred: 0, accepted: 1, rejected: 0 },
      });
    }
    if (pathname === '/api/flywheel/triage') {
      return ok({ ok: true, seq: SEED_SEQ, items: [], bindings: [], counts: { pending: 1, resolved: 0 } });
    }
    if (pathname === '/api/diff/changes') {
      return ok({
        schema_version: 1,
        providers: [],
        review_providers: [],
        page: {
          items: Array.from({ length: 18 }, (_, i) => ({
            change_ref: `git:HEAD~${i}`,
            title: `Surface crawler change ${i + 1}`,
            state: 'open',
            author: 'tester',
            latest_rev: String(i + 1),
            updated_at_ms: now - (i + 1) * 60000,
            stats: { added: 42 + i, deleted: 3 },
          })),
        },
      });
    }
    if (pathname === '/api/views/classes') {
      return ok({ ok: true, seq: SEED_SEQ, classes: viewClasses, truncated: false });
    }
    if (pathname === '/api/views/instances') {
      return ok({ ok: true, seq: SEED_SEQ, instances: [], truncated: false });
    }
    if (pathname === '/api/views' || pathname.startsWith('/api/views/')) {
      return ok({ ok: true, seq: SEED_SEQ, views: [], classes: viewClasses, instances: [], items: [], truncated: false });
    }
    if (pathname === '/api/v1/query') {
      const q = body && typeof body === 'object' && body.query && typeof body.query === 'object' ? body.query : {};
      const tag = typeof q.tag === 'string' ? q.tag : '';
      const reqTags = Array.isArray(q.require_tags) ? q.require_tags : [];
      const matched = storeNodes.filter(
        (n) => (!tag || n.tags.includes(tag)) && reqTags.every((t) => n.tags.includes(t)),
      );
      return ok({
        ok: true,
        seq: SEED_SEQ,
        head_seq: SEED_SEQ,
        result: { items: matched.map((node) => ({ node })), exhausted: true },
      });
    }
    if (pathname === '/api/v1/read') {
      const rd = body && typeof body === 'object' ? body.read : body;
      return ok({ ok: true, seq: SEED_SEQ, head_seq: SEED_SEQ, result: evalStoreRead(rd) });
    }
    if (pathname === '/api/v1/table_revs') return ok({ revs: {} });
    if (pathname === '/api/read') return ok(evalStoreRead(body));
    if (pathname === '/api/commit' || pathname === '/api/v1/commit') {
      return ok({ ok: true, head_seq: SEED_SEQ, seq: SEED_SEQ, nodes: [], table_rows: [] });
    }
    if (pathname === '/api/state' || pathname === '/api/query') {
      return ok({ ok: true, seq: SEED_SEQ, head_seq: SEED_SEQ, results: [], nodes: storeNodes, edges: storeEdges, items: [], result: { Node: null, Nodes: [], items: [], exhausted: true } });
    }
    if (
      pathname === '/api/stores' ||
      pathname === '/api/spaces' ||
      pathname === '/api/devices' ||
      pathname === '/api/approvals' ||
      pathname === '/api/attachments/sources' ||
      pathname === '/api/attachments/recent' ||
      pathname === '/api/auth/devices' ||
      pathname === '/api/tailscale/status' ||
      pathname === '/api/update/status' ||
      pathname === '/api/upgrade/status' ||
      pathname === '/api/chrome/summary' ||
      pathname === '/api/notifications' ||
      pathname === '/api/secrets' ||
      pathname === '/api/plugins/secrets'
    ) {
      return ok({ ok: true, seq: SEED_SEQ, stores: [], spaces: [], devices: [], approvals: [], sources: [], items: [], secrets: [], enabled: false, up_to_date: true });
    }
    return null;
  }

  function isSsePath(rawPath) {
    const p = rawPath.replace(/^\/stores\/[a-z0-9][a-z0-9_-]{0,31}(?=\/api\/v1\/)/, '');
    return p === '/api/events' || p === '/api/v1/events' || /^\/api\/agents\/sessions\/[^/]+\/events$/.test(p);
  }

  return {
    now,
    frames,
    handle,
    isSsePath,
    buildComputerFrameHtml,
    previewSvg: PREVIEW_SVG,
    sseHello: {
      store_id: 'default',
      store_uid: SEED_STORE_UID,
      schema_version: SEED_SCHEMA_VERSION,
      seq: SEED_SEQ,
      head_seq: SEED_SEQ,
      events_floor_seq: 0,
      ui_version: uiVersion,
    },
  };
}
