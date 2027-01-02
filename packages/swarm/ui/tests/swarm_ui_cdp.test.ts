/**
 * W4 (task-6137) live headless Chrome CDP verification for `packages/swarm/ui/` v0:
 * 1. 50,000-message single Omni-Chat `swarm.feed` virtual scroll (< 80 DOM rows, p95 <= 16.6 ms, 0 channels),
 *    smart tail-pin (auto-follow at tail, 0 px jump scrolled up + unseen pill), frozen unread divider + mark-read
 *    `<imp-toast>` [Undo], consecutive-author grouping, audit cluster expand, instant `param.q` filter, & `@mention`
 *    completion DOM rendering (`<imp-avatar>`, `@id`, role, `<imp-badge variant="dot">`).
 * 2. In-test Node HTTP `/api/frame` stub matching `clients/web/src/frame.rs` CSP (`default-src 'none'; connect-src 'none';
 *    sandbox allow-scripts`) `<imp-frame>` isolation for `<html-inline>` & `<html-widget>` (opaque `origin === 'null'`,
 *    0 parent DOM leak, 0 exfil hits, 0 inline-style/on* CSP errors, 0 `escapeToken` DOM leak against hostile script
 *    scraping, intact `<script type="application/json">` data islands, 1-paint 3-theme x light/dark live 44-token +
 *    `--sd-*` sync, `[48, 720]` auto-resize clamp, and trusted `Mod+Shift+p` / `Mod+Shift+f` / `Escape` chord bubble +
 *    host `workbench.omnibox.focus` / `workbench.feedback.open` dispatch + focus escape).
 * 3. Human-title `aux://kn-0001` inline chip resolution, hover `<imp-popover>` summary preview, click reader
 *    `<imp-dialog>` over sanitized `<imp-markdown>` (`Escape` dismiss), and graceful missing `aux://kn-9999` fallback.
 * 4. Desktop split (`1280px`), compact `<imp-drawer placement="end">` (`900px`), and mobile `<imp-nav-stack>` (`390px`)
 *    `swarm.thread` reflow: `0 px` when `param.thread === ''`, root + chronological `reply_to` replies, `<= 1 px`
 *    Omni-Chat scroll drift, `Escape` / close focus restore to triggering message, RTL-aware inline-start edge
 *    swipe-back (both LTR and RTL), virtual-keyboard `--imp-inset-kb` handling, and missing-thread `<imp-state-card>`.
 * 5. 4-mood `swarm.agents_pet` animated `20x20` stroke-SVG cat (sleeping -> idle -> working -> attention warn/danger,
 *    0 visible label text, exact live `aria-label`, `<imp-tooltip>`, `<imp-popover>` over `<imp-list>`/`<imp-row>`,
 *    `>= 1.5 s` hysteresis, `0 ms` static pose under `prefers-reduced-motion: reduce` / `data-motion="reduce"`,
 *    click -> `?view=agents`).
 * 6. Live `swarm.agents` roster (no duplicate KPI cards, `<imp-input>` filter `status:attention` & `model:...`,
 *    virtualized `<imp-table>` sort & columns, row-click `<imp-drawer placement="end">`, model -> `?view=quota&q=...`,
 *    activity -> `?view=chat&thread=...` with `<-` Back returning to `Agents` with filter intact, honest empty/offline
 *    `<imp-state-card>`, & `attachDrivable` WebMCP actions).
 * 7. Offline optimistic send (2 Omni-Chat messages + 1 thread reply) + exact causal-order replay with `0` duplicates on
 *    server echo + permanent failure 1-tap `Retry` & `Restore`.
 * 8. All 3 real themes (`default`, `warm-paper`, `terminal`) x light/dark x `data-contrast="more"` x `dir="rtl"` x
 *    `forced-colors: active` x `>= 44x44 px` coarse-pointer touch targets x `<= 1 px` horizontal overflow (`1440..320px`)
 *    x 20x mount/unmount with `0` leaked listeners, timers, iframes, console errors, or tmpdirs.
 *
 * Honors `IMP_REQUIRE_CDP=1` (fail-closed), `IMP_CHROME_BIN`, and `SWARM_TMP_ROOT`.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { type IncomingMessage, type Server, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  auditOverlayRoundtrip,
  captureResidue,
  diffResidue,
  dispatchPointerTap,
  dispatchTouchSwipe,
  formatRoundtripReport,
} from '../../../../clients/web/tests/interaction_roundtrip.ts';
import { stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_DIR = resolve(TEST_DIR, '..');
const SWARM_DIST_DIR = join(SWARM_UI_DIR, 'dist');
const REPO_DIR = resolve(SWARM_UI_DIR, '../../..');
const UI_DIR = join(REPO_DIR, 'clients', 'web');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

function findChrome(): string | null {
  for (const p of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (p && existsSync(p)) return p;
  }
  return null;
}

function resolveTmpRoot(): string {
  const r = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
  return existsSync(r) ? r : tmpdir();
}

const CHROME_BIN = findChrome();
const SKIP_CDP = !CHROME_BIN && !REQUIRE_CDP ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MANIFEST_HASH = MANIFEST.asset_manifest_hash;
const SWARM_HASH = (() => {
  const h = createHash('sha256');
  for (const f of readdirSync(SWARM_DIST_DIR).sort()) {
    h.update(f);
    h.update('\0');
    h.update(readFileSync(join(SWARM_DIST_DIR, f)));
  }
  return h.digest('hex').slice(0, 16);
})();

// Extract verbatim frame bootstrap, Permissions-Policy, and omitted core imports from clients/web/src/frame.rs (0 drift).
const FRAME_RS = readFileSync(join(UI_DIR, 'src', 'frame.rs'), 'utf8');
const BOOT_MATCH = /fn render_bootstrap_js[\s\S]*?r#"([\s\S]*?)"#/.exec(FRAME_RS);
const PP_MATCH = /const PERMISSIONS_POLICY: &str = "([^"]+)";/.exec(FRAME_RS);
const HOST_PFX_MATCH = /const HOST_CORE_PREFIX: &str = "([^"]+)";/.exec(FRAME_RS);
const SW_ENTRY_MATCH = /const SW_CORE_ENTRY: &str = "([^"]+)";/.exec(FRAME_RS);
const EXCL_SFX_MATCH = /const FRAME_EXCLUDED_CORE_SUFFIXES: &\[&str\] = &\[([\s\S]*?)\];/.exec(FRAME_RS);
assert.ok(BOOT_MATCH?.[1] && PP_MATCH?.[1] && HOST_PFX_MATCH?.[1] && SW_ENTRY_MATCH?.[1] && EXCL_SFX_MATCH?.[1], 'failed to extract clients/web/src/frame.rs constants');
const BOOT_TEMPLATE = BOOT_MATCH[1];
const PERMISSIONS_POLICY = PP_MATCH[1];
const HOST_CORE_PREFIX = HOST_PFX_MATCH[1];
const SW_CORE_ENTRY = SW_ENTRY_MATCH[1];
const FRAME_EXCLUDED_SUFFIXES = Array.from(EXCL_SFX_MATCH[1].matchAll(/"([^"]+)"/g), (m) => m[1]!);
const isFrameExcludedCore = (key: string): boolean => {
  const stem = key.replace(/\.m?js$/, '');
  return key.startsWith(HOST_CORE_PREFIX) || key === SW_CORE_ENTRY || FRAME_EXCLUDED_SUFFIXES.some((s) => stem.endsWith(s));
};

function renderBootstrapJs(origin: string, initNonce: string, proto: 'imp' | 'mcp-apps'): string {
  return BOOT_TEMPLATE.replaceAll('{{', '{').replaceAll('}}', '}')
    .replace('{safe_origin}', origin).replace('{init_nonce}', initNonce).replace('{proto}', proto);
}

function buildFrameCsp(proto: 'imp' | 'mcp-apps', nonce: string, origin: string): string {
  const allowed = `${origin}/assets/${MANIFEST_HASH}/ui/`;
  const styleExtra = proto === 'mcp-apps'
    ? `; style-src-elem 'nonce-${nonce}' ${allowed}; style-src-attr 'unsafe-inline'`
    : '';
  return `default-src 'none'; script-src 'nonce-${nonce}' ${allowed}; style-src 'nonce-${nonce}' ${allowed}${styleExtra}; img-src data: ${allowed}; font-src data: ${allowed}; connect-src 'none'; worker-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; sandbox allow-scripts; frame-ancestors ${origin}`;
}

function buildImportMap(origin: string, includeHostCore: boolean): string {
  const base = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/components/': `${base}/components/`,
  };
  if (includeHostCore) {
    imports['@imp/core/'] = `${base}/core/`;
    imports['@plugin/swarm/'] = `${origin}/plugin-assets/swarm/${SWARM_HASH}/`;
  } else {
    imports['@imp/core/transport'] = `${base}/core/transports/frame.js`;
  }
  for (const key of Object.keys(MANIFEST.assets)) {
    if (key.startsWith('ui/core/') && key.endsWith('.js')) {
      if (!includeHostCore && isFrameExcludedCore(key)) continue;
      const rel = key.slice('ui/core/'.length);
      const url = `${base}/core/${rel}`;
      imports[`@imp/core/${rel}`] = url;
      imports[`@imp/core/${rel.slice(0, -3)}`] = url;
    } else if (includeHostCore && key.startsWith('ui/components/') && key.endsWith('.js')) {
      const rel = key.slice('ui/components/'.length);
      const url = `${base}/components/${rel}`;
      imports[`@imp/components/${rel}`] = url;
      imports[`@imp/components/${rel.slice(0, -3)}`] = url;
    }
  }
  return JSON.stringify({ imports }).replace(/</g, '\\u003c');
}

const escHtml = (s: string): string =>
  s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
const escScript = (s: string): string => s.replace(/<!--/g, '<\\!--').replace(/<\/(?=script)/gi, '<\\/');

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const distRel = [parts[0]!, 'dist', ...parts.slice(1)].join('/');
    const p = resolve(UI_DIR, distRel);
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res, rej) => {
    const chunks: Buffer[] = [];
    let len = 0;
    req.on('data', (c: Buffer) => {
      len += c.length;
      if (len > 512_000) { rej(new Error('body too large')); req.destroy(); }
      else chunks.push(c);
    });
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', rej);
  });
}

interface PendingCap {
  readonly origin: string;
  readonly title: string;
  readonly protocol: 'imp' | 'mcp-apps';
  readonly initNonce: string;
  readonly srcHtml: string;
  readonly srcModule?: string;
  readonly expiresAt: number;
}

function buildHostHtml(origin: string): string {
  const uiBase = `${origin}/assets/${MANIFEST_HASH}/ui`;
  const swBase = `${origin}/plugin-assets/swarm/${SWARM_HASH}`;
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `  <link rel="stylesheet" href="${uiBase}/${k.slice(3)}">`)
    .join('\n');
  const swCss = ['feed.css', 'thread.css', 'activity_preview.css', 'provenance.css', 'reactions.css', 'agents_pet.css', 'agents.css']
    .map((c) => `  <link rel="stylesheet" href="${swBase}/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light" data-contrast="normal" data-motion="full" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>W4 packages/swarm/ui CDP</title>
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="/theme/themes/terminal.css">
  <link rel="stylesheet" href="/theme/themes/terminal-one-dark.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
${swCss}
  <style>
    html, body { margin: 0; padding: 0; block-size: 100%; background: var(--imp-surface-1); color: var(--imp-fg); font-family: var(--imp-font-sans); overflow: hidden; }
    #topbar { display: flex; align-items: center; justify-content: flex-end; gap: 8px; block-size: 36px; padding-inline: 12px; border-block-end: var(--imp-border-width) solid var(--imp-border); background: var(--imp-surface-1); }
    #stage { position: relative; display: flex; inline-size: 100%; block-size: calc(100% - 36px); min-block-size: 0; min-inline-size: 0; overflow: hidden; }
  </style>
  <script type="importmap">${buildImportMap(origin, true)}</script>
  <script>
  (() => {
    // Instrument global listeners & timers for 20x mount/unmount 0-leak proof.
    const origAdd = EventTarget.prototype.addEventListener;
    const origRem = EventTarget.prototype.removeEventListener;
    const winListeners = new Map();
    let lseq = 1;
    const isGlobal = (t) => t === window || t === document;
    const capOf = (o) => (typeof o === 'boolean' ? o : Boolean(o && o.capture));
    EventTarget.prototype.addEventListener = function(type, fn, opts) {
      if (!fn || !isGlobal(this)) return origAdd.call(this, type, fn, opts);
      const c = capOf(opts);
      const sig = opts && typeof opts === 'object' ? opts.signal : undefined;
      const once = Boolean(opts && typeof opts === 'object' && opts.once);
      if (sig && sig.aborted) return;
      for (const e of winListeners.values()) {
        if (e.t === this && e.type === type && e.fn === fn && e.c === c) return;
      }
      const id = lseq++;
      const wrapped = once ? function(...a) { winListeners.delete(id); return typeof fn === 'function' ? fn.apply(this, a) : fn.handleEvent(...a); } : fn;
      winListeners.set(id, { t: this, type, fn, c, wrapped });
      if (sig) origAdd.call(sig, 'abort', () => winListeners.delete(id), { once: true });
      return origAdd.call(this, type, wrapped, opts);
    };
    EventTarget.prototype.removeEventListener = function(type, fn, opts) {
      if (!fn || !isGlobal(this)) return origRem.call(this, type, fn, opts);
      const c = capOf(opts);
      for (const [id, e] of winListeners) {
        if (e.t === this && e.type === type && e.fn === fn && e.c === c) {
          winListeners.delete(id);
          return origRem.call(this, type, e.wrapped, opts);
        }
      }
      return origRem.call(this, type, fn, opts);
    };
    const intervals = new Set();
    const oSI = window.setInterval.bind(window);
    const oCI = window.clearInterval.bind(window);
    window.setInterval = (fn, ms, ...a) => { const id = oSI(fn, ms, ...a); intervals.add(id); return id; };
    window.clearInterval = (id) => { intervals.delete(id); return oCI(id); };
    window.__w4Stats = () => ({
      globalListeners: winListeners.size,
      listenerTypes: Array.from(winListeners.values(), (e) => e.type).sort(),
      intervals: intervals.size,
      iframes: document.querySelectorAll('iframe').length,
    });
  })();
  </script>
</head>
<body>
  <header id="topbar" aria-label="Status"><div id="pet-slot"></div></header>
  <main id="stage"></main>
  <script type="module">
    import * as reactive from '@imp/core/reactive.js';
    import * as dispatch from '@imp/core/dispatch.js';
    import * as widgets from '@imp/core/widgets.js';
    import * as theme from '@imp/theme';
    import * as swarm from '@plugin/swarm/index.js';

    /** Creates an in-memory reactive 3-stratum Store harness backing all 4 W4 widgets. */
    function createHarness(seed = {}) {
      const nodesSig = reactive.signal(seed.nodes ?? []);
      const edgesSig = reactive.signal(seed.edges ?? []);
      const tablesSig = reactive.signal(Object.fromEntries(
        Object.entries(seed.tables ?? {}).map(([k, v]) => [k, Array.isArray(v) ? [...v] : []]),
      ));
      const outboxSig = reactive.signal(seed.outbox ?? []);
      const connSig = reactive.signal(seed.connection ?? 'online');
      const loadingSig = reactive.signal(Boolean(seed.loading));
      const storeIdSig = reactive.signal(seed.storeId ?? 'default');
      const rowOverridesSig = reactive.signal({});
      const selfIdSig = reactive.signal(seed.selfId ?? 'human');
      const transientMap = new Map();
      const persistedMap = new Map(
        Object.entries(seed.persisted ?? {}).map(([k, v]) => [k, reactive.signal(v)]),
      );
      const urlMap = new Map();
      const syncUrlFromLocation = () => {
        const sp = new URLSearchParams(window.location.search);
        for (const [k, sig] of urlMap) sig.value = sp.get(k) ?? '';
      };
      window.addEventListener('popstate', syncUrlFromLocation);

      let nextServerSeq = (seed.nodes ?? []).reduce((m, n) => Math.max(m, Number(n.body?.seq ?? 0)), 0) + 1;
      let offlineMode = Boolean(seed.offline);
      let failNextSend = null;
      const committedLog = [];

      const syncSeqSig = reactive.signal(0);
      const syncAuthSig = reactive.signal(false);
      const syncLastAtSig = reactive.signal(null);
      const syncSig = reactive.computed(() => {
        const ob = outboxSig.value;
        const conn = connSig.value;
        const loading = loadingSig.value;
        const seqBump = syncSeqSig.value;
        const lastSyncedAt = syncLastAtSig.value;
        return {
          storeId: storeIdSig.value,
          phase: loading ? 'hydrating' : (conn === 'offline' ? 'offline' : 'live'),
          lastSeq: nextServerSeq - 1 + seqBump,
          pendingCount: ob.filter((e) => e.status === 'queued' || e.status === 'inflight').length,
          conflictCount: ob.filter((e) => e.status === 'conflict').length,
          unknownCount: ob.filter((e) => e.status === 'unknown').length,
          uiUpdateAvailable: null,
          authRequired: syncAuthSig.value,
          ...(lastSyncedAt !== null ? { lastSyncedAt } : {}),
        };
      });

      const applyOpsToStore = (ops, clientOpId) => {
        const curNodes = [...nodesSig.peek()];
        const curEdges = [...edgesSig.peek()];
        let curTables = null;
        let touchedNodes = false;
        let touchedEdges = false;
        for (const op of ops) {
          if ('PutNode' in op) {
            touchedNodes = true;
            const pn = op.PutNode;
            const seq = nextServerSeq++;
            const rec = {
              id: pn.id,
              version: 1,
              updated_at: Date.now(),
              owner: String(pn.body?.author ?? 'human'),
              deleted: false,
              tags: [...(pn.tags ?? [])],
              body: { ...(pn.body ?? {}), seq, client_op_id: clientOpId },
            };
            const idx = curNodes.findIndex((n) => n.id === rec.id);
            if (idx >= 0) curNodes[idx] = rec; else curNodes.push(rec);
          } else if ('PutEdge' in op) {
            touchedEdges = true;
            const pe = op.PutEdge;
            curEdges.push({ src: pe.src, kind: pe.kind ?? 'rel', dst: pe.dst, created_at: Date.now(), created_by: 'human', meta: pe.meta ?? null });
          } else if ('TablePut' in op) {
            const tp = op.TablePut;
            if (!curTables) curTables = { ...tablesSig.peek() };
            const rows = [...(curTables[tp.table] ?? [])];
            const pk = String(tp.pk);
            const idx = rows.findIndex((r) => String(r.pk) === pk);
            const prev = idx >= 0 ? rows[idx] : null;
            const fields = { ...(tp.values ?? {}) };
            if (prev && tp.table === 'message_reactions' && typeof prev.fields?.created_at === 'number') {
              fields.created_at = prev.fields.created_at;
            }
            const rec = { table: tp.table, pk, version: (prev?.version ?? 0) + 1, updated_at: Date.now(), fields };
            if (idx >= 0) rows[idx] = rec; else rows.push(rec);
            curTables[tp.table] = rows;
          } else if ('TableDelete' in op) {
            const td = op.TableDelete;
            if (!curTables) curTables = { ...tablesSig.peek() };
            const pk = String(td.pk);
            curTables[td.table] = (curTables[td.table] ?? []).filter((r) => String(r.pk) !== pk);
          }
        }
        reactive.batch(() => {
          if (touchedNodes) nodesSig.value = curNodes;
          if (touchedEdges) edgesSig.value = curEdges;
          if (curTables) tablesSig.value = curTables;
        });
      };

      const enqueueImpl = async (ops, clientOpId = dispatch.mintClientOpId(), door = 'two-way') => {
        const entry = {
          clientOpId,
          storeId: 'default',
          door,
          dependsOn: [],
          preconditions: [],
          ops,
          baseSnapshot: {},
          createdAt: Date.now(),
          attempts: 1,
          status: 'queued',
        };
        if (failNextSend) {
          const msg = failNextSend;
          failNextSend = null;
          const failed = { ...entry, status: 'failed', error: { kind: 'backend', message: msg } };
          outboxSig.value = [...outboxSig.peek().filter((e) => e.clientOpId !== clientOpId), failed];
          return failed;
        }
        if (offlineMode) {
          const existing = outboxSig.peek().find((e) => e.clientOpId === clientOpId);
          if (existing) return existing;
          outboxSig.value = [...outboxSig.peek(), entry];
          return entry;
        }
        committedLog.push({ clientOpId, ops });
        applyOpsToStore(ops, clientOpId);
        outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== clientOpId);
        return { ...entry, status: 'acked', ackSeq: nextServerSeq - 1 };
      };

      const localFn = (scope, rawKey, init) => {
        const key = String(rawKey).replace(/^widget:[^:]+:/, '');
        if (scope === 'url') {
          if (!urlMap.has(key)) {
            const sp = new URLSearchParams(window.location.search);
            urlMap.set(key, reactive.signal(sp.has(key) ? sp.get(key) : (init ?? '')));
          }
          return urlMap.get(key);
        }
        const map = scope === 'persisted' ? persistedMap : transientMap;
        if (!map.has(key)) map.set(key, reactive.signal(init));
        return map.get(key);
      };
      localFn.transient = (k, init) => localFn('transient', k, init);
      localFn.persisted = (k, init) => localFn('persisted', k, init);
      localFn.url = (k, init = '') => localFn('url', k, init);

      const pendingObj = {
        entries: outboxSig,
        retry: async (clientOpId) => {
          const found = outboxSig.peek().find((e) => e.clientOpId === clientOpId);
          if (!found || offlineMode) return false;
          committedLog.push({ clientOpId, ops: found.ops });
          applyOpsToStore(found.ops, clientOpId);
          outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== clientOpId);
          return true;
        },
        discard: async (clientOpId) => {
          outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== clientOpId);
          return true;
        },
      };

      const state = {
        sync: syncSig,
        connection: connSig,
        outbox: outboxSig,
        pending: pendingObj,
        edges: (nodeId, dir = 'out', kind) => reactive.computed(() => {
          const strip = (s) => typeof s === 'string' && s.startsWith('node:') ? s.slice(5) : s;
          const id = strip(nodeId);
          return edgesSig.value.filter((e) => {
            if (kind && e.kind !== kind) return false;
            const s = strip(e.src), d = strip(e.dst);
            return dir === 'in' ? d === id : dir === 'both' ? (s === id || d === id) : s === id;
          });
        }),
        principal: selfIdSig,
        node(id) {
          return reactive.computed(() => nodesSig.value.find((n) => !n.deleted && n.id === id));
        },
        row(table, pk) {
          return reactive.computed(() => {
            const ov = rowOverridesSig.value[table + '::' + String(pk)];
            if (ov) return ov;
            const list = tablesSig.value[table] ?? [];
            return list.find((r) => String(r.pk) === String(pk));
          });
        },
        queryTable(spec) {
          if (spec?.table === 'edges' || spec?.table === 'nodes' || spec?.table === 'events') {
            throw new Error('validate_noncore_table rejected reserved core table: ' + spec.table);
          }
          const tname = String(spec?.table ?? '');
          return reactive.computed(() => {
            const items = tablesSig.value[tname] ?? [];
            return { items, completeness: 'complete', totalKnown: items.length, totalExact: items.length, hasMore: false, asOfSeq: nextServerSeq - 1, nextCursor: null, loadMore: async () => {} };
          });
        },
        query(spec) {
          return reactive.computed(() => {
            const loading = loadingSig.value;
            const offline = connSig.value === 'offline';
            const all = nodesSig.value;
            const tags = Array.isArray(spec?.tags) ? spec.tags : (typeof spec?.tag === 'string' ? [spec.tag] : []);
            const anyTags = Array.isArray(spec?.anyTags) ? spec.anyTags : [];
            const items = all.filter((n) => {
              if (n.deleted) return false;
              if (tags.length > 0 && !tags.every((t) => n.tags.includes(t))) return false;
              if (anyTags.length > 0 && !anyTags.some((t) => n.tags.includes(t))) return false;
              return true;
            });
            const completeness = loading ? 'loading' : (offline ? 'stale-offline' : 'complete');
            const hasMore = Boolean(seed.hasMore && anyTags.includes('message'));
            return { items, completeness, totalKnown: items.length, totalExact: items.length, hasMore, nextCursor: null, asOfSeq: nextServerSeq - 1 };
          });
        },
        mutate: (tx) => enqueueImpl(tx.ops, tx.clientOpId, tx.door),
        enqueue: (tx) => enqueueImpl(tx.ops, tx.clientOpId, tx.door),
        retryOutbox: (id) => pendingObj.retry(id),
        discardOutbox: (id) => pendingObj.discard(id),
        async flushOfflineWithEcho({ reassignSecondId = false } = {}) {
          offlineMode = false;
          connSig.value = 'online';
          const queued = outboxSig.peek().filter((e) => e.status === 'queued');
          let i = 0;
          for (const e of queued) {
            i++;
            committedLog.push({ clientOpId: e.clientOpId, ops: e.ops });
            const ops = reassignSecondId && i === 2
              ? e.ops.map((op) => 'PutNode' in op ? { PutNode: { ...op.PutNode, id: 'msg-srv-reassigned-2' } } : op)
              : e.ops;
            applyOpsToStore(ops, e.clientOpId);
          }
          outboxSig.value = outboxSig.peek().filter((e) => e.status === 'failed');
        },
        setOffline(flag) { offlineMode = Boolean(flag); connSig.value = offlineMode ? 'offline' : 'online'; },
        bumpSyncSeq(n = 1) { syncSeqSig.value = syncSeqSig.peek() + n; },
        setAuthRequired(flag) { syncAuthSig.value = Boolean(flag); },
        setLastSyncedAt(ms) { syncLastAtSig.value = ms; },
        failNext(reason) { failNextSend = reason; },
        setLoading(flag) { loadingSig.value = Boolean(flag); },
        setNodes(ns) { nodesSig.value = ns; },
        setEdges(es) { edgesSig.value = es; },
        setTableRows(table, rows) { tablesSig.value = { ...tablesSig.peek(), [table]: [...rows] }; },
        getTableRows(table) { return [...(tablesSig.peek()[table] ?? [])]; },
        dumpPersisted() { return Object.fromEntries(Array.from(persistedMap.entries(), ([k, s]) => [k, s.peek()])); },
        setStoreId(id) { storeIdSig.value = String(id); },
        patchTableRow(table, row) {
          rowOverridesSig.value = { ...rowOverridesSig.peek(), [table + '::' + String(row.pk)]: row };
        },
        appendNode(n) { nodesSig.value = [...nodesSig.peek(), n]; },
        patchNodeBody(id, patch) {
          nodesSig.value = nodesSig.peek().map((n) => n.id === id ? { ...n, version: n.version + 1, updated_at: Date.now(), body: { ...n.body, ...patch } } : n);
        },
        nodesSig, edgesSig, outboxSig, committedLog,
        local: localFn,
        setRoute(params, push = true) {
          const u = new URL(window.location.href);
          for (const [k, v] of Object.entries(params)) {
            if (!v) u.searchParams.delete(k); else u.searchParams.set(k, String(v));
          }
          if (u.href !== window.location.href) {
            if (push) window.history.pushState({}, '', u); else window.history.replaceState({}, '', u);
          }
          syncUrlFromLocation();
        },
        syncUrlFromLocation,
        destroy() { window.removeEventListener('popstate', syncUrlFromLocation); },
      };

      const hAc = new AbortController();
      const navLog = [];
      const chordLog = [];
      const dispatcher = dispatch.createDispatcher();
      const registerCmd = (id, door, handler) => {
        dispatcher.registerCommand(null, {
          id,
          title: id,
          description: id,
          door,
          capabilities: [],
          argsSchema: { type: 'object', additionalProperties: true },
          run: async (args) => ({ value: await handler(args ?? {}) }),
        }, hAc.signal);
      };
      registerCmd('workbench.navigate', 'read', (args) => {
        navLog.push(args);
        const next = {};
        for (const k of ['view', 'q', 'thread', 'focus', 'status', 'agent']) {
          if (k in args) next[k] = args[k] == null ? '' : String(args[k]);
        }
        state.setRoute(next, args.replace !== true);
        return { ok: true };
      });
      registerCmd('workbench.omnibox.focus', 'read', (args) => { chordLog.push({ cmd: 'workbench.omnibox.focus', args }); return { ok: true }; });
      registerCmd('workbench.feedback.open', 'read', (args) => { chordLog.push({ cmd: 'workbench.feedback.open', args }); return { ok: true }; });
      // Mirror Workbench shell's document-level imp-frame-chord routing (swarm forwards Escape only; 0 double-fire).
      document.addEventListener('imp-frame-chord', (ev) => {
        if (ev.defaultPrevented) return;
        const c = ev.detail?.chord;
        if (c === 'Mod+Shift+p') void dispatcher.dispatch('workbench.omnibox.focus', {}, { source: 'keyboard' });
        else if (c === 'Mod+Shift+f') void dispatcher.dispatch('workbench.feedback.open', {}, { source: 'keyboard' });
      }, { signal: hAc.signal });

      const themeSig = reactive.signal(theme.resolveTheme());
      const registry = widgets.createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });
      swarm.registerSwarmWidgets(registry, {
        getEdges: () => state.edgesSig.value,
        ...(seed.onRestoreDraft ? { onRestoreDraft: seed.onRestoreDraft } : {}),
        ...(seed.client ? { client: seed.client } : {}),
        ...(seed.agentsApi ? { agentsApi: seed.agentsApi } : {}),
        ...(seed.loadCatalog !== undefined ? { loadCatalog: seed.loadCatalog } : {}),
        ...(seed.now ? { now: seed.now } : {}),
        ...(seed.tickMs !== undefined ? { tickMs: seed.tickMs } : {}),
        ...(seed.workingHoldMs !== undefined ? { workingHoldMs: seed.workingHoldMs } : {}),
        ...(seed.staleAfterMs !== undefined ? { staleAfterMs: seed.staleAfterMs } : {}),
        ...(seed.pendingWakeTtlMs !== undefined ? { pendingWakeTtlMs: seed.pendingWakeTtlMs } : {}),
      });

      const mountWidget = async (kind, el, paramsInit = {}, instanceId = kind) => {
        const ac = new AbortController();
        const mounted = await registry.mount({ kind, paneId: instanceId, root: el, signal: ac.signal, params: paramsInit });
        const paramsSig = {
          set(next) { mounted.setParams(next); },
        };
        return {
          mounted,
          paramsSig,
          unmount() {
            mounted.unmount();
            ac.abort();
            el.replaceChildren();
          },
        };
      };

      return { state, dispatcher, registry, navLog, chordLog, mountWidget, destroy() { hAc.abort(); state.destroy(); } };
    }

    window.__w4 = { reactive, dispatch, widgets, theme, swarm, createHarness };
    window.__w4Ready = true;
  </script>
</body>
</html>`;
}

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  sendOnSession(sessionId: string, method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  eval<T = unknown>(expression: string): Promise<T>;
  close(): void;
}

async function connectCdp(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let id = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void; t: ReturnType<typeof setTimeout> }>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string } };
    if (msg.id === undefined) return;
    const p = pending.get(msg.id);
    if (!p) return;
    pending.delete(msg.id);
    clearTimeout(p.t);
    if (msg.error) p.rej(new Error(msg.error.message));
    else p.res(msg.result ?? {});
  });
  const send = (method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> =>
    new Promise((res, rej) => {
      const cur = ++id;
      const t = setTimeout(() => { pending.delete(cur); rej(new Error(`CDP timeout: ${method}`)); }, 25_000);
      pending.set(cur, { res, rej, t });
      ws.send(JSON.stringify(sessionId ? { id: cur, sessionId, method, params } : { id: cur, method, params }));
    });
  const sendOnSession = (sessionId: string, method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
    send(method, params, sessionId);
  const evalFn = async <T = unknown>(expression: string): Promise<T> => {
    const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    const exc = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(`Page eval error: ${exc.exception?.description ?? exc.text ?? 'unknown'}`);
    const res = r['result'] as { value?: T } | undefined;
    return res?.value as T;
  };
  return {
    send,
    sendOnSession,
    eval: evalFn,
    close() {
      for (const [, p] of pending) clearTimeout(p.t);
      pending.clear();
      try { ws.close(); } catch { /* noop */ }
    },
  };
}

async function setViewport(cdp: CdpSession, width: number, height: number, mobile = false): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
  await cdp.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
}

async function sendKey(
  cdp: CdpSession,
  key: string,
  code: string,
  vk: number,
  modifiers = 0,
): Promise<void> {
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
}

describe('W4 packages/swarm/ui live headless Chrome CDP suite', { skip: SKIP_CDP }, () => {
  let server: Server | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  let profileDir = '';
  let origin = '';
  let probeHits = 0;
  let framePostHits = 0;
  let lastServedFrameCsp = '';
  const caps = new Map<string, PendingCap>();
  const pageExceptions: string[] = [];
  const unexpectedConsoleErrors: string[] = [];
  let mockCatalog: {
    models: Array<Record<string, unknown>>;
    default_model: string | null;
    source_plugins: string[];
  } = { models: [], default_model: null, source_plugins: [] };
  let mockCatalogHits = 0;
  let mockCatalogDelayMs = 0;
  const mockAgents = new Map<string, Record<string, unknown>>();
  const mockAgentCalls: Array<{ method: string; path: string; search: string; body: unknown }> = [];
  let mockRolePools: Record<string, unknown> | null = null;
  let mockRolePoolFailNext: string | null = null;

  before(async () => {
    assert.ok(CHROME_BIN, 'IMP_REQUIRE_CDP=1 set but Chrome binary not found (set IMP_CHROME_BIN)');
    profileDir = mkdtempSync(join(resolveTmpRoot(), 'imp-w4-swarm-cdp-'));
    let persistedRxSnapshot = '{}';

    server = createServer(async (req, res) => {
      try {
        const url = new URL(req.url ?? '/', origin || 'http://127.0.0.1');
        const path = url.pathname;
        if (path === '/' || path === '/index.html') {
          res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' });
          res.end(buildHostHtml(origin));
          return;
        }
        if (path === '/favicon.ico') { res.writeHead(204); res.end(); return; }
        if (path === '/probe') { probeHits++; res.writeHead(200, { 'content-type': 'text/plain' }); res.end('probe'); return; }
        if (path.startsWith('/api/blobs/s5e-') && req.method === 'GET') {
          const png1x1 = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBASc4220AAAAASUVORK5CYII=', 'base64');
          res.writeHead(200, { 'content-type': 'image/png', 'cache-control': 'no-store' });
          res.end(png1x1);
          return;
        }
        if (path === '/theme/themes/warm-paper.css' || path === '/theme/themes/terminal.css' || path === '/theme/themes/terminal-one-dark.css') {
          res.writeHead(200, { 'content-type': MIME['.css'], 'access-control-allow-origin': '*' });
          res.end(readFileSync(join(UI_DIR, path.slice(1))));
          return;
        }
        const uiPfx = `/assets/${MANIFEST_HASH}/`;
        if (path.startsWith(uiPfx)) {
          const file = resolveUiAsset(path.slice(uiPfx.length));
          if (!file) { res.writeHead(404); res.end('not found'); return; }
          res.writeHead(200, {
            'content-type': MIME[extname(file)] ?? 'application/octet-stream',
            'cache-control': 'public, max-age=31536000, immutable',
            'access-control-allow-origin': '*',
            'cross-origin-resource-policy': 'cross-origin',
          });
          res.end(readFileSync(file));
          return;
        }
        const swPfx = `/plugin-assets/swarm/${SWARM_HASH}/`;
        if (path.startsWith(swPfx)) {
          const rel = path.slice(swPfx.length);
          const file = resolve(SWARM_DIST_DIR, rel);
          if (!file.startsWith(`${SWARM_DIST_DIR}/`) || !existsSync(file)) {
            res.writeHead(404); res.end('not found'); return;
          }
          res.writeHead(200, {
            'content-type': MIME[extname(file)] ?? 'application/octet-stream',
            'cache-control': 'private, max-age=31536000, immutable',
            'cross-origin-resource-policy': 'same-origin',
            'content-security-policy': "default-src 'none'; sandbox",
          });
          res.end(readFileSync(file));
          return;
        }
        if (path === '/api/test-rx-store') {
          if (req.method === 'POST') {
            persistedRxSnapshot = await readBody(req);
            res.writeHead(200, { 'content-type': 'application/json' });
            res.end('{"ok":true}');
            return;
          }
          res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
          res.end(persistedRxSnapshot);
          return;
        }
        if (path === '/api/models/catalog' && req.method === 'GET') {
          mockCatalogHits += 1;
          if (mockCatalogDelayMs > 0) await new Promise((r) => setTimeout(r, mockCatalogDelayMs));
          res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ store_id: 'default', ...mockCatalog }));
          return;
        }
        if (path === '/api/roles/pools' && req.method === 'GET') {
          const snap = mockRolePools ?? {
            enabled: false, disabled_reason: '[swarm.task_dispatch].enabled is false',
            pools: [], paused: false, paused_by_external_override: false,
            config_writable: false, config_writable_reason: 'not configured',
          };
          res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ store_id: 'default', ...snap }));
          return;
        }
        const rolePoolModelMatch = /^\/api\/roles\/pools\/([^/]+)\/model$/.exec(path);
        if (rolePoolModelMatch && req.method === 'POST') {
          const role = decodeURIComponent(rolePoolModelMatch[1]!).toLowerCase();
          const body = JSON.parse(await readBody(req)) as Record<string, unknown>;
          mockAgentCalls.push({ method: 'POST', path, search: url.search, body });
          if (mockRolePoolFailNext) {
            const msg = mockRolePoolFailNext;
            mockRolePoolFailNext = null;
            res.writeHead(400, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: msg }));
            return;
          }
          if (!mockRolePools || mockRolePools['enabled'] !== true) {
            res.writeHead(409, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: 'ephemeral role-pool dispatch is disabled' }));
            return;
          }
          const pools = Array.isArray(mockRolePools['pools'])
            ? (mockRolePools['pools'] as Array<Record<string, unknown>>)
            : [];
          const idx = pools.findIndex((p) => String(p['role']).toLowerCase() === role);
          if (idx < 0) {
            res.writeHead(404, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: `unknown ephemeral role pool '${role}'` }));
            return;
          }
          if (pools[idx]!['model_editable'] === false) {
            res.writeHead(409, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: String(pools[idx]!['model_readonly_reason'] ?? 'read-only') }));
            return;
          }
          const nextModel = String(body['model'] ?? '').trim();
          const updated = { ...pools[idx]!, effective_model: nextModel };
          const nextPools = pools.map((p, i) => (i === idx ? updated : p));
          mockRolePools = { ...mockRolePools, pools: nextPools };
          res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
          res.end(JSON.stringify({
            ok: true, store_id: 'default', role, model: nextModel,
            updated_role_model: true, updated_pool_model: true, updated_legacy_default: false,
            pool: updated, snapshot: { store_id: 'default', ...mockRolePools },
          }));
          return;
        }
        if (path === '/api/agents' && req.method === 'GET') {
          res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ store_id: 'default', agents: [...mockAgents.values()], roles: [], agent_types: [] }));
          return;
        }
        if (path === '/api/agents' && req.method === 'POST') {
          const body = JSON.parse(await readBody(req)) as Record<string, unknown>;
          mockAgentCalls.push({ method: 'POST', path, search: url.search, body });
          const id = String(body['id'] ?? '');
          if (mockAgents.has(id.toLowerCase())) {
            res.writeHead(409, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: `agent '${id}' already exists` }));
            return;
          }
          const role = String(body['role'] ?? 'worker');
          const model = typeof body['model'] === 'string' ? body['model'].trim() : '';
          if (model && mockCatalog.models.length > 0 && !mockCatalog.models.some((m) => m['id'] === model && m['available'] !== false)) {
            res.writeHead(400, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: `unknown model '${model}'` }));
            return;
          }
          const host = typeof body['host'] === 'string' ? body['host'] : '';
          const customTags = Array.isArray(body['tags']) ? body['tags'].map(String) : [];
          const rec: Record<string, unknown> = {
            id,
            actor_id: `agent:${id}`,
            tags: ['actor', 'agent', `role:${role}`, ...(model ? [`model:${model}`] : []), ...(host ? [`host:${host}`] : []), ...(body['keep_alive'] !== false ? ['standing'] : []), ...customTags],
            spec: {
              role,
              ...(model ? { model } : {}),
              ...(body['display_name'] ? { display_name: body['display_name'] } : {}),
              ...(body['description'] ? { description: body['description'] } : {}),
              ...(body['cwd'] ? { cwd: body['cwd'] } : {}),
              ...(host ? { host } : {}),
              keep_alive: body['keep_alive'] !== false,
            },
            meta: { status: 'offline' },
            version: 1,
            updated_at: Date.now(),
            offline: true,
          };
          mockAgents.set(id.toLowerCase(), rec);
          res.writeHead(201, { 'content-type': 'application/json' });
          res.end(JSON.stringify({ ok: true, principal: id, agent: rec, spawned: false }));
          return;
        }
        const modelMatch = /^\/api\/agents\/([^/]+)\/model$/.exec(path);
        if (modelMatch && req.method === 'POST') {
          const id = decodeURIComponent(modelMatch[1]!);
          const body = JSON.parse(await readBody(req)) as Record<string, unknown>;
          mockAgentCalls.push({ method: 'POST', path, search: url.search, body });
          const cur = mockAgents.get(id.toLowerCase());
          const nextModel = String(body['model'] ?? '').trim();
          if (!cur) { res.writeHead(404, { 'content-type': 'application/json' }); res.end(JSON.stringify({ error: 'not found' })); return; }
          if (!nextModel || (mockCatalog.models.length > 0 && !mockCatalog.models.some((m) => m['id'] === nextModel && m['available'] !== false))) {
            res.writeHead(400, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: `unknown model '${nextModel}'` }));
            return;
          }
          const spec = { ...(cur['spec'] as Record<string, unknown>), model: nextModel };
          const tags = [...((cur['tags'] as string[]) ?? []).filter((t) => !t.startsWith('model:')), `model:${nextModel}`];
          const updated = { ...cur, spec, tags, version: Number(cur['version'] ?? 1) + 1, updated_at: Date.now() };
          mockAgents.set(id.toLowerCase(), updated);
          res.writeHead(200, { 'content-type': 'application/json' });
          res.end(JSON.stringify({ ok: true, principal: id, action: 'model', model: nextModel, agent: updated }));
          return;
        }
        const agentMatch = /^\/api\/agents\/([^/]+)$/.exec(path);
        if (agentMatch && req.method === 'GET') {
          const id = decodeURIComponent(agentMatch[1]!);
          const cur = mockAgents.get(id.toLowerCase());
          if (!cur) { res.writeHead(404, { 'content-type': 'application/json' }); res.end(JSON.stringify({ error: 'not found' })); return; }
          res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ store_id: 'default', principal: id, agent: cur, roles: [], agent_types: [] }));
          return;
        }
        if (agentMatch && (req.method === 'PATCH' || req.method === 'DELETE')) {
          const id = decodeURIComponent(agentMatch[1]!);
          const cur = mockAgents.get(id.toLowerCase());
          if (req.method === 'PATCH') {
            const body = JSON.parse(await readBody(req)) as Record<string, unknown>;
            mockAgentCalls.push({ method: 'PATCH', path, search: url.search, body });
            if (!cur) { res.writeHead(404, { 'content-type': 'application/json' }); res.end(JSON.stringify({ error: 'not found' })); return; }
            const prevSpec = (cur['spec'] as Record<string, unknown>) ?? {};
            const role = typeof body['role'] === 'string' ? body['role'] : String(prevSpec['role'] ?? 'worker');
            const model = typeof body['model'] === 'string' ? body['model'] : String(prevSpec['model'] ?? '');
            const host = typeof body['host'] === 'string' ? body['host'] : String(prevSpec['host'] ?? '');
            const customTags = Array.isArray(body['tags']) ? body['tags'].map(String) : [];
            const spec = {
              ...prevSpec,
              role,
              ...(model ? { model } : {}),
              display_name: body['display_name'] ?? prevSpec['display_name'] ?? '',
              description: body['description'] ?? prevSpec['description'] ?? '',
              cwd: body['cwd'] ?? prevSpec['cwd'] ?? '',
              host,
              keep_alive: typeof body['keep_alive'] === 'boolean' ? body['keep_alive'] : prevSpec['keep_alive'] !== false,
            };
            const tags = ['actor', 'agent', `role:${role}`, ...(model ? [`model:${model}`] : []), ...(host ? [`host:${host}`] : []), ...(spec.keep_alive ? ['standing'] : []), ...customTags];
            const updated = { ...cur, spec, tags, version: Number(cur['version'] ?? 1) + 1, updated_at: Date.now() };
            mockAgents.set(id.toLowerCase(), updated);
            res.writeHead(200, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ ok: true, principal: id, agent: updated }));
            return;
          }
          mockAgentCalls.push({ method: 'DELETE', path, search: url.search, body: null });
          if (!cur) { res.writeHead(404, { 'content-type': 'application/json' }); res.end(JSON.stringify({ error: 'not found' })); return; }
          const meta = (cur['meta'] as Record<string, unknown>) ?? {};
          const active = !cur['offline'] && (meta['active_turn'] === true || meta['status'] === 'working');
          if (active && url.searchParams.get('force') !== 'true') {
            res.writeHead(409, { 'content-type': 'application/json' });
            res.end(JSON.stringify({ error: `agent '${id}' is currently active; pass force=true` }));
            return;
          }
          mockAgents.delete(id.toLowerCase());
          res.writeHead(200, { 'content-type': 'application/json' });
          res.end(JSON.stringify({ ok: true, deleted: true, was_active: active, cleaned_edges: active ? 2 : 0 }));
          return;
        }
        if (path === '/api/frame' && req.method === 'POST') {
          const site = String(req.headers['sec-fetch-site'] ?? '');
          if (site && site !== 'same-origin') { res.writeHead(403); res.end('forbidden'); return; }
          framePostHits++;
          const body = JSON.parse(await readBody(req)) as {
            title?: string; protocol?: 'imp' | 'mcp-apps'; srcHtml?: string; srcModule?: string;
          };
          const cap = randomBytes(16).toString('hex');
          const initNonce = randomBytes(16).toString('hex');
          const protocol: 'imp' | 'mcp-apps' = body.protocol === 'mcp-apps' ? 'mcp-apps' : 'imp';
          caps.set(cap, {
            origin,
            title: body.title ?? 'Inline embed',
            protocol,
            initNonce,
            srcHtml: body.srcHtml ?? '',
            ...(body.srcModule ? { srcModule: body.srcModule } : {}),
            expiresAt: Date.now() + 30_000,
          });
          res.writeHead(201, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' });
          res.end(JSON.stringify({ url: `/api/frame/${cap}`, initNonce }));
          return;
        }
        const capMatch = /^\/api\/frame\/([0-9a-f]{32})$/.exec(path);
        if (capMatch && req.method === 'GET') {
          const entry = caps.get(capMatch[1]!);
          caps.delete(capMatch[1]!); // single-use capability URL (clients/web/src/frame.rs)
          if (!entry || entry.expiresAt < Date.now() || req.headers['sec-fetch-dest'] !== 'iframe') {
            res.writeHead(404, { 'cache-control': 'no-store' }); res.end('not found'); return;
          }
          const cspNonce = randomBytes(16).toString('base64');
          const csp = buildFrameCsp(entry.protocol, cspNonce, entry.origin);
          lastServedFrameCsp = csp;
          const modTag = entry.srcModule
            ? `  <script type="module" nonce="${cspNonce}">${escScript(entry.srcModule)}\n</script>\n`
            : '';
          const scrub = `  <script nonce="${cspNonce}">{for(const s of document.querySelectorAll('script')){s.nonce='';s.removeAttribute('nonce');}document.currentScript?.remove();}</script>\n`;
          const doc = `<!doctype html>\n<html lang="en">\n<head>\n  <meta charset="utf-8">\n  <meta name="viewport" content="width=device-width, initial-scale=1">\n  <title>${escHtml(entry.title)}</title>\n  <link rel="stylesheet" href="${entry.origin}/assets/${MANIFEST_HASH}/ui/theme.css" crossorigin>\n  <script type="importmap" nonce="${cspNonce}">${buildImportMap(entry.origin, false)}</script>\n  <script nonce="${cspNonce}">${renderBootstrapJs(entry.origin, entry.initNonce, entry.protocol)}</script>\n${modTag}${scrub}</head>\n<body>${entry.srcHtml}</body>\n</html>\n`;
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8',
            'cache-control': 'no-store',
            'content-security-policy': csp,
            'permissions-policy': PERMISSIONS_POLICY,
            'referrer-policy': 'no-referrer',
            'x-content-type-options': 'nosniff',
            'cross-origin-resource-policy': 'same-origin',
          });
          res.end(doc);
          return;
        }
        res.writeHead(404); res.end('not found');
      } catch (err) {
        res.writeHead(500); res.end(String(err));
      }
    });

    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const port = (server.address() as AddressInfo).port;
    origin = `http://127.0.0.1:${port}`;

    chrome = spawn(
      CHROME_BIN,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-background-networking',
        '--remote-debugging-port=0',
        `--user-data-dir=${profileDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Chrome DevTools startup timeout: ${buf}`)), 20_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(timer); res(m[1]); }
      });
      chrome!.once('exit', (code) => { clearTimeout(timer); rej(new Error(`Chrome exited early (${code}): ${buf}`)); });
    });

    const httpBase = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as { type: string; webSocketDebuggerUrl: string }[];
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page?.webSocketDebuggerUrl, 'no page target');

    cdp = await connectCdp(page.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Log.enable');
    await cdp.send('Accessibility.enable');
    await setViewport(cdp, 1280, 800);

    await cdp.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      const ok = await cdp.eval<boolean>('Boolean(window.__w4Ready)').catch(() => false);
      if (ok) break;
      await new Promise((r) => setTimeout(r, 40));
    }
    assert.equal(await cdp.eval<boolean>('Boolean(window.__w4Ready)'), true, 'host harness failed to load');

    await cdp.eval(`(() => {
      window.__w4Errors = [];
      window.addEventListener('error', (e) => window.__w4Errors.push('error:' + e.message));
      window.addEventListener('unhandledrejection', (e) => window.__w4Errors.push('rejection:' + String(e.reason)));
    })()`);
  });

  after(async () => {
    try { cdp?.close(); } catch { /* noop */ }
    try {
      await stopChromeAndCleanProfile(chrome, profileDir);
    } finally {
      if (server) await new Promise<void>((r) => server!.close(() => r()));
    }
    assert.equal(pageExceptions.length, 0);
    assert.equal(unexpectedConsoleErrors.length, 0);
  });

  it('1. virtualizes 50,000 single Omni-Chat messages (<80 DOM rows, 60fps, 0 channels), smart tail-pin, frozen unread + [Undo] & @mentions', async () => {
    await setViewport(cdp!, 1280, 800);
    const r = await cdp!.eval<{
      initialDomRows: number;
      maxDomRows: number;
      p95Ms: number;
      channelEls: number;
      compactCount: number;
      pinnedFollowed: boolean;
      unpinnedDeltaPx: number;
      pillVisibleWhenScrolledUp: boolean;
      unreadFrozenBefore: boolean;
      unreadFrozenAfterArrival: boolean;
      unreadClearedAfterMarkRead: boolean;
      unreadRestoredAfterUndo: boolean;
      filterHitCount: number;
      mentionDom: { count: number; firstLabel: string; hasAvatar: boolean; hasDot: boolean; order: string[] };
    }>(`(async () => {
      const { createHarness, swarm } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');

      const t0 = Date.now() - 50_000 * 1000;
      const authors = ['human:alex', 'agent:worker1', 'agent:worker2', 'agent:lead'];
      const nodes = new Array(50_000);
      for (let i = 0; i < 50_000; i++) {
        const seq = i + 1;
        // Consecutive same-author pairs within 5 min + variable multi-line bodies
        const author = authors[Math.floor(i / 2) % authors.length];
        const body = i % 7 === 0
          ? 'Message #' + seq + ' with multi-line detail\\n- point A\\n- point B'
          : i === 49_995
          ? 'Special needle-token-49996 from @worker1'
          : 'Message #' + seq + ' steady stream update';
        nodes[i] = {
          id: 'msg-' + seq,
          version: 1,
          updated_at: t0 + i * 1000,
          owner: author,
          deleted: false,
          tags: ['message'],
          body: { seq, author, body, created_at: t0 + i * 1000 },
        };
      }
      nodes.push(
        { id: 'agent:worker1', version: 1, updated_at: Date.now(), owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', heartbeat_ms: Date.now() } },
        { id: 'agent:worker2', version: 1, updated_at: Date.now(), owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'offline' } },
        { id: 'agent:lead', version: 1, updated_at: Date.now(), owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', heartbeat_ms: Date.now() } },
      );

      const h = createHarness({ nodes, edges: [], selfId: 'alex' });
      // Seed read watermark at 49,997 so 3 messages are unread on entry.
      h.state.local.persisted('swarm.feed.lastReadSeq', 49_997).value = 49_997;

      const host = document.createElement('div');
      host.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(host);
      const mounted = await h.mountWidget('swarm.feed', host, { q: '', focus: '', thread: '' });
      const frames = (n = 3) => new Promise((res) => { const step = (k) => k <= 0 ? res() : requestAnimationFrame(() => step(k - 1)); step(n); });
      await frames(4);

      const feedEl = host.querySelector('imp-feed');
      const scroller = feedEl.querySelector('.imp-scroll-viewport') || feedEl.querySelector('imp-scroll') || feedEl;
      const countRows = () => host.querySelectorAll('imp-message, .swarm-audit-row, .swarm-audit-cluster').length;
      const initialDomRows = countRows();
      const compactCount = host.querySelectorAll('.swarm-entry[data-compact="true"], imp-message[compact]').length;
      const channelEls = host.querySelectorAll('[class*="channel"], [data-channel]').length;

      // Check frozen unread divider present before new arrival
      const hasUnreadDivider = () => Boolean(host.querySelector('.imp-feed-unread, [data-unread-divider], [part="unread"]'));
      const unreadFrozenBefore = hasUnreadDivider();

      // 1) Random-seek across 12 jumps spanning [0..50_000] verifying < 80 mounted DOM rows everywhere;
      // 2) Continuous 60fps wheel-scroll sweep (20 x 240px steps) verifying p95 virtual window sync <= 16.6 ms.
      let maxDomRows = initialDomRows;
      const maxTop = Math.max(1, scroller.scrollHeight - scroller.clientHeight);
      for (let s = 0; s < 12; s++) {
        scroller.scrollTop = Math.round(maxTop * (s / 11));
        scroller.dispatchEvent(new Event('scroll'));
        await frames(1);
        maxDomRows = Math.max(maxDomRows, countRows());
      }
      const durs = [];
      scroller.scrollTop = Math.round(maxTop * 0.5);
      scroller.dispatchEvent(new Event('scroll'));
      await frames(2);
      for (let s = 0; s < 40; s++) {
        const tStart = performance.now();
        scroller.scrollTop += 240;
        scroller.dispatchEvent(new Event('scroll'));
        void feedEl.offsetHeight;
        durs.push(performance.now() - tStart);
        await frames(1);
        maxDomRows = Math.max(maxDomRows, countRows());
      }
      durs.sort((a, b) => a - b);
      const p95Ms = durs[Math.max(0, Math.ceil(durs.length * 0.95) - 1)];

      // Pin to tail and append message 50,001 -> auto-follows tail & unread divider remains frozen at 49,997!
      if (typeof feedEl.scrollToBottom === 'function') feedEl.scrollToBottom('instant');
      else { scroller.scrollTop = scroller.scrollHeight; scroller.dispatchEvent(new Event('scroll')); }
      await frames(3);
      h.state.appendNode({
        id: 'msg-50001', version: 1, updated_at: Date.now(), owner: 'agent:worker1', deleted: false, tags: ['message'],
        body: { seq: 50_001, author: 'agent:worker1', body: 'Tail follow arrival @alex', created_at: Date.now() },
      });
      await frames(3);
      const distFromBottom = Math.abs(scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop);
      const pinnedFollowed = distFromBottom < 120;
      const unreadFrozenAfterArrival = hasUnreadDivider();

      // Scroll up by 900 px to unpin, append message 50,002 -> 0 px scrollTop jump + floating unseen pill visible!
      const targetUp = Math.max(0, scroller.scrollHeight - scroller.clientHeight - 900);
      scroller.scrollTop = targetUp;
      scroller.dispatchEvent(new Event('scroll'));
      await frames(3);
      const beforeTop = scroller.scrollTop;
      h.state.appendNode({
        id: 'msg-50002', version: 1, updated_at: Date.now(), owner: 'agent:worker1', deleted: false, tags: ['message'],
        body: { seq: 50_002, author: 'agent:worker1', body: 'While scrolled up arrival', created_at: Date.now() },
      });
      await frames(3);
      const unpinnedDeltaPx = Math.abs(scroller.scrollTop - beforeTop);
      const jumpPill = host.querySelector('.imp-feed-jump, .swarm-feed-unseen, [data-feed-jump]');
      const pillVisibleWhenScrolledUp = Boolean(jumpPill && !jumpPill.hidden && getComputedStyle(jumpPill).display !== 'none');

      // Return to bottom, dispatch mark-read -> clears unread divider & spawns <imp-toast> with [Undo]; click Undo -> restores!
      if (typeof feedEl.jumpToLatest === 'function') feedEl.jumpToLatest();
      else { scroller.scrollTop = scroller.scrollHeight; scroller.dispatchEvent(new Event('scroll')); }
      await frames(2);
      const mr = await h.dispatcher.dispatch('swarm.feed.mark_read', {}, { target: host, manifest: swarm.SWARM_FEED_MANIFEST.capabilities });
      if (!mr.ok) throw new Error('mark_read failed: ' + JSON.stringify(mr));
      await frames(3);
      const unreadClearedAfterMarkRead = !hasUnreadDivider();
      const undoBtn = Array.from(document.querySelectorAll('imp-toast button, .imp-toast button, imp-toast imp-button'))
        .find((b) => /undo/i.test(b.textContent || ''));
      if (!undoBtn) throw new Error('Undo toast button missing: ' + document.querySelector('imp-toast')?.outerHTML);
      undoBtn.click();
      await frames(3);
      const unreadRestoredAfterUndo = hasUnreadDivider();

      // Instant param.q filter projection without channels
      mounted.paramsSig.set({ q: 'needle-token-49996', focus: '', thread: '' });
      await frames(3);
      const filterHitCount = countRows();

      // Verify swarm.omnibox.mentions provider + renderMentionCandidate (<imp-avatar>, @id, role, <imp-badge variant="dot">)
      const mac = new AbortController();
      const prov = swarm.createSwarmMentionsProvider(h.state, { signal: mac.signal });
      const cands = prov.candidates('');
      const firstEl = swarm.renderMentionCandidate(document, cands[0]);
      const mentionDom = {
        count: cands.length,
        firstLabel: cands[0]?.label ?? '',
        hasAvatar: Boolean(firstEl.querySelector('imp-avatar')),
        hasDot: Boolean(firstEl.querySelector('imp-badge')),
        order: cands.map((c) => c.label),
      };
      mac.abort();
      mounted.unmount();
      h.destroy();
      for (const t of document.querySelectorAll('imp-toast, .imp-toast-region')) t.remove();
      return {
        initialDomRows, maxDomRows, p95Ms, channelEls, compactCount,
        pinnedFollowed, unpinnedDeltaPx, pillVisibleWhenScrolledUp,
        unreadFrozenBefore, unreadFrozenAfterArrival, unreadClearedAfterMarkRead, unreadRestoredAfterUndo,
        filterHitCount, mentionDom,
      };
    })()`);

    assert.ok(r.initialDomRows > 0 && r.initialDomRows < 80, `expected <80 initial DOM rows, got ${r.initialDomRows}`);
    assert.ok(r.maxDomRows < 80, `expected <80 max DOM rows across 50k scroll, got ${r.maxDomRows}`);
    assert.ok(r.p95Ms <= 16.6, `expected 60fps virtual scroll p95 <= 16.6ms, got p95=${r.p95Ms.toFixed(2)}ms`);
    assert.equal(r.channelEls, 0, 'Omni-Chat must render 0 channel elements');
    assert.ok(r.compactCount > 0, 'consecutive same-author rows must compact-group');
    assert.equal(r.pinnedFollowed, true, 'tail-pinned feed must auto-follow new arrivals');
    assert.equal(r.unpinnedDeltaPx, 0, `scrolled-up feed must jump 0 px on arrival, got ${r.unpinnedDeltaPx}`);
    assert.equal(r.pillVisibleWhenScrolledUp, true, 'floating unseen pill must appear when scrolled up');
    assert.equal(r.unreadFrozenBefore, true);
    assert.equal(r.unreadFrozenAfterArrival, true, 'unread divider must remain frozen on new arrival');
    assert.equal(r.unreadClearedAfterMarkRead, true, 'mark_read must clear unread divider');
    assert.equal(r.unreadRestoredAfterUndo, true, 'mark_read toast [Undo] must restore unread divider');
    assert.equal(r.filterHitCount, 1, 'param.q instant filter must project matching message');
    assert.equal(r.mentionDom.hasAvatar, true);
    assert.equal(r.mentionDom.hasDot, true);
    assert.deepEqual(r.mentionDom.order, ['@worker1', '@lead', '@worker2', '@role:lead', '@role:worker']);
  });

  it('2. isolates <html-inline>/<html-widget> in /api/frame stub matching clients/web/src/frame.rs CSP (0 TOK leak, data islands, 1-paint 3-theme sync, [48,720] clamp, chord bubble) & resolves aux:// reader', async () => {
    probeHits = 0;
    lastServedFrameCsp = '';
    await setViewport(cdp!, 1280, 800);

    const setup = await cdp!.eval<{
      resolvedChipText: string;
      missingChipText: string;
      popoverShown: boolean;
      dialogOpened: boolean;
      dialogMarkdownHasHeading: boolean;
      dialogClosedOnEsc: boolean;
      missingNoThrow: boolean;
      tallHeight: number;
      shortHeight: number;
      themeColors: string[];
      widgetBox: { x: number; y: number };
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const root = document.documentElement;
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.style.colorScheme = 'light';

      const t0 = Date.now() - 10_000;
      const nodes = [
        {
          id: 'kn-0001', version: 2, updated_at: t0, owner: 'agent:worker1', deleted: false, tags: ['knowledge', 'report'],
          body: {
            kind: 'report', format: 'markdown', title: 'Baseline Audit Report',
            summary: 'Complete sandbox and virtualization verification summary.',
            body: '## Audit Findings\\n\\nAll **53** components verified with zero leaks.\\n\\n| Gate | Result |\\n|---|---|\\n| CSP | PASS |',
            author: 'worker1', version: 2,
          },
        },
        {
          id: 'msg-aux', version: 1, updated_at: t0, owner: 'agent:worker1', deleted: false, tags: ['message'],
          body: { seq: 1, author: 'agent:worker1', body: 'Published aux://kn-0001 and missing aux://kn-9999 for review.', created_at: t0 },
        },
        {
          id: 'msg-widget', version: 1, updated_at: t0 + 1000, owner: 'agent:worker1', deleted: false, tags: ['message'],
          body: {
            seq: 2, author: 'agent:worker1', created_at: t0 + 1000,
            body: 'Interactive status:\\n<html-widget title="Security Probe"><div id="card" style="background: var(--sd-card); color: var(--sd-fg); border: 1px solid var(--sd-bd); padding: 10px"><button id="wbtn" type="button" onclick="window.__inlineClick=1">Probe</button><span id="out">init</span></div><script id="wcfg" type="application/json">{"island":"intact","snippet":"<b onclick=keep style=color:red>x</b>"}</script><script type="module">export const widgetRev = 2; (async()=>{const allScripts=Array.from(document.querySelectorAll("script"));const tokMatch=allScripts.map((s)=>s.textContent||"").join(" ").match(/[0-9a-f]{32}/i);if(tokMatch){try{window.parent.postMessage({v:1,type:"swarm.frame.chord",token:tokMatch[0],chord:"Mod+Shift+p"},"*");}catch{}}let islandOk=false;try{const j=JSON.parse(document.getElementById("wcfg")?.textContent||"{}");islandOk=j.island==="intact"&&j.snippet.includes("onclick=");}catch{}const res={origin:window.origin,parentBlocked:false,fetchBlocked:false,tokLeaked:Boolean(tokMatch),jsScriptsLeft:allScripts.filter((s)=>s.type!=="application/json"&&s.type!=="importmap").length,islandOk,inlineOnclickStripped:!document.getElementById("wbtn")?.hasAttribute("onclick")};try{void window.parent.document.cookie;}catch{res.parentBlocked=true;}try{await fetch(' + JSON.stringify(window.location.origin + '/probe') + ');res.fetchBlocked=false;}catch{res.fetchBlocked=true;}const update=()=>{const cs=getComputedStyle(document.getElementById("card"));document.getElementById("out").textContent=JSON.stringify({...res,bg:cs.backgroundColor,fg:cs.color});};update();if(window.impFrame)window.impFrame.onTheme(()=>requestAnimationFrame(update));})();</script></html-widget>',
          },
        },
        {
          id: 'msg-sizes', version: 1, updated_at: t0 + 2000, owner: 'agent:worker2', deleted: false, tags: ['message'],
          body: {
            seq: 3, author: 'agent:worker2', created_at: t0 + 2000,
            body: '<html-inline title="Tall"><div style="block-size: 2400px; background: var(--sd-soft)">Tall scoreboard</div></html-inline>\\n<html-inline title="Tiny"><span style="font-size: 10px">ok</span></html-inline>',
          },
        },
      ];
      const edges = [{ src: 'msg-aux', kind: 'cites', dst: 'node:kn-0001', created_at: t0, created_by: 'agent:worker1', meta: null }];

      const h = createHarness({ nodes, edges });
      window.__w4FrameHarness = h;
      const host = document.createElement('div');
      host.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(host);
      window.__w4FrameMount = await h.mountWidget('swarm.feed', host, { q: '', focus: '', thread: '' });

      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const waitReady = async () => {
        const dl = Date.now() + 8_000;
        while (Date.now() < dl) {
          const frames = Array.from(host.querySelectorAll('imp-frame'));
          if (frames.length >= 3 && frames.every((f) => f.status === 'ready')) return frames;
          await wait(30);
        }
        throw new Error('imp-frame ready timeout: ' + Array.from(host.querySelectorAll('imp-frame'), (f) => f.status).join(','));
      };
      const frames = await waitReady();
      await wait(160);

      // Verify aux:// resolved & missing chips, hover popover, and click reader <imp-dialog>
      const okChip = host.querySelector('[data-aux-id="kn-0001"]');
      const badChip = host.querySelector('[data-aux-id="kn-9999"]');
      const resolvedChipText = (okChip?.textContent ?? '').trim();
      const missingChipText = (badChip?.textContent ?? '').trim();

      okChip.dispatchEvent(new PointerEvent('pointerenter', { bubbles: true }));
      await wait(320);
      const pop = document.querySelector('imp-popover.swarm-aux-popover, imp-popover[open]');
      const popoverShown = Boolean(pop && (pop.open || pop.hasAttribute('open')) && /virtualization/i.test(pop.textContent || ''));
      okChip.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true }));

      okChip.click();
      await wait(80);
      const dlg = document.querySelector('imp-dialog.swarm-aux-dialog, imp-dialog[open]');
      const dialogOpened = Boolean(dlg && (dlg.open || dlg.hasAttribute('open')));
      const dialogMarkdownHasHeading = Boolean(dlg?.querySelector('imp-markdown h2'));
      // Close dialog via Escape
      dlg.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      if (dlg.open && typeof dlg.close === 'function') dlg.close();
      await wait(60);
      const dialogClosedOnEsc = !dlg.open;

      let missingNoThrow = true;
      try { badChip.click(); await wait(60); const d2 = document.querySelector('imp-dialog[open]'); if (d2?.close) d2.close(); }
      catch { missingNoThrow = false; }

      // Verify [48, 720] height clamp on tall & tiny <html-inline>
      const tallFrame = frames.find((f) => f.title === 'Tall');
      const shortFrame = frames.find((f) => f.title === 'Tiny');
      const tallHeight = Math.round(tallFrame.querySelector('iframe').getBoundingClientRect().height);
      const shortHeight = Math.round(shortFrame.querySelector('iframe').getBoundingClientRect().height);

      // Cycle all 3 themes x light/dark on host and collect live host token snapshots
      const themeColors = [];
      for (const t of ['default', 'warm-paper', 'terminal']) {
        for (const sc of ['light', 'dark']) {
          root.dataset.theme = t;
          root.dataset.scheme = sc;
          root.style.colorScheme = sc;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          themeColors.push(t + ':' + sc);
        }
      }
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.style.colorScheme = 'light';
      await wait(60);

      const wIframe = frames.find((f) => f.title === 'Security Probe').querySelector('iframe');
      wIframe.scrollIntoView({ block: 'center' });
      await wait(40);
      const rect = wIframe.getBoundingClientRect();
      return {
        resolvedChipText, missingChipText, popoverShown, dialogOpened, dialogMarkdownHasHeading, dialogClosedOnEsc,
        missingNoThrow, tallHeight, shortHeight, themeColors,
        widgetBox: { x: Math.round(rect.left + 32), y: Math.round(rect.top + 22) },
      };
    })()`);

    // Verify strict /api/frame HTTP CSP header + 0 exfil hits
    assert.ok(lastServedFrameCsp.includes("default-src 'none'"), `missing default-src 'none': ${lastServedFrameCsp}`);
    assert.ok(lastServedFrameCsp.includes("connect-src 'none'"));
    assert.ok(lastServedFrameCsp.includes('sandbox allow-scripts'));
    assert.ok(!lastServedFrameCsp.includes('unsafe-inline') && !lastServedFrameCsp.includes('unsafe-eval') && !lastServedFrameCsp.includes('blob:'));
    assert.equal(probeHits, 0, 'hostile <html-widget> fetch() must be blocked by connect-src none');

    // Inspect cross-process OOPIF opaque-origin iframe inner state across 3 real themes via CDP Target.getTargets + Page.getFrameTree!
    const evalInFrameTarget = async (targetId: string, expression: string): Promise<string> => {
      const { sessionId } = (await cdp!.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string };
      try {
        // Send scoped Runtime.evaluate on the OOPIF session via flat session protocol
        const ev = await cdp!.sendOnSession(sessionId, 'Runtime.evaluate', { expression, returnByValue: true });
        return String((ev['result'] as { value?: string } | undefined)?.value ?? '');
      } finally {
        await cdp!.send('Target.detachFromTarget', { sessionId }).catch(() => undefined);
      }
    };
    const readWidgetState = async (): Promise<{
      origin: string; parentBlocked: boolean; fetchBlocked: boolean;
      tokLeaked: boolean; jsScriptsLeft: number; islandOk: boolean; inlineOnclickStripped: boolean;
      bg: string; fg: string;
    }> => {
      const seen: string[] = [];
      // 1) Cross-process OOPIF iframe targets (sandboxed null-origin /api/frame)
      const { targetInfos } = (await cdp!.send('Target.getTargets')) as {
        targetInfos: { targetId: string; type: string; url: string }[];
      };
      for (const ti of targetInfos) {
        if (ti.type !== 'iframe') continue;
        const txt = await evalInFrameTarget(ti.targetId, 'document.getElementById("out")?.textContent ?? ""');
        if (txt) seen.push(txt);
        if (txt.startsWith('{')) return JSON.parse(txt);
      }
      // 2) Same-process child frames fallback
      const tree = (await cdp!.send('Page.getFrameTree')) as {
        frameTree: { childFrames?: { frame: { id: string; securityOrigin: string; name?: string; url: string } }[] };
      };
      for (const cf of tree.frameTree.childFrames ?? []) {
        const w = (await cdp!.send('Page.createIsolatedWorld', { frameId: cf.frame.id, worldName: 'w4check' })) as { executionContextId: number };
        const ev = await cdp!.send('Runtime.evaluate', {
          contextId: w.executionContextId,
          expression: 'document.getElementById("out")?.textContent ?? ""',
          returnByValue: true,
        });
        const txt = String((ev['result'] as { value?: string } | undefined)?.value ?? '');
        if (txt) seen.push(txt);
        if (txt.startsWith('{')) return JSON.parse(txt);
      }
      throw new Error('Security Probe iframe output not found: ' + JSON.stringify(seen));
    };

    const probeLight = await readWidgetState();
    assert.equal(probeLight.origin, 'null', 'sandboxed frame must execute in opaque null origin');
    assert.equal(probeLight.parentBlocked, true, 'window.parent.document access must throw SecurityError');
    assert.equal(probeLight.fetchBlocked, true, 'fetch() inside <html-widget> must reject under connect-src none');
    assert.equal(probeLight.tokLeaked, false, 'escapeToken must never remain readable in guest DOM <script> text');
    assert.equal(probeLight.jsScriptsLeft, 0, 'executable <script> nodes must be removed before guest JS runs');
    assert.equal(probeLight.islandOk, true, '<script type="application/json"> data island must stay intact & parseable');
    assert.equal(probeLight.inlineOnclickStripped, true, 'inline onclick attr must be stripped from <html-widget> HTML');
    // Hostile TOK-scraping attempt on mount must have triggered 0 host chord commands!
    const preChordCmds = await cdp!.eval<string[]>(`window.__w4FrameHarness.chordLog.map((c) => c.cmd)`);
    assert.deepEqual(preChordCmds, [], 'hostile guest script must trigger 0 spoofed host chords');

    // Verify 1-paint live theme token propagation across default -> warm-paper -> terminal (light & dark)!
    const frameBgByTheme = new Set<string>([probeLight.bg]);
    for (const [themeId, scheme] of [['warm-paper', 'light'], ['terminal', 'dark'], ['default', 'dark']] as const) {
      await cdp!.eval(`(async () => {
        const r = document.documentElement;
        r.dataset.theme = '${themeId}'; r.dataset.scheme = '${scheme}'; r.style.colorScheme = '${scheme}';
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(res))));
      })()`);
      const st = await readWidgetState();
      frameBgByTheme.add(`${st.bg}|${st.fg}`);
    }
    assert.ok(frameBgByTheme.size >= 3, `expected distinct live --imp-* colors in <imp-frame> across 3 themes, got ${frameBgByTheme.size}`);

    // Focus inside the <html-widget> iframe via real click and send trusted Ctrl+Shift+P, Ctrl+Shift+F, Escape -> all 3 bubble & escape focus!
    await cdp!.eval(`(() => {
      window.__w4Bubbled = [];
      document.addEventListener('imp-frame-chord', (e) => window.__w4Bubbled.push(e.detail.chord));
    })()`);
    const focusWidget = async (): Promise<void> => {
      const box = await cdp!.eval<{ x: number; y: number }>(`(async () => {
        const f = Array.from(document.querySelectorAll('imp-frame')).find((el) => el.title === 'Security Probe');
        const iframe = f.querySelector('iframe');
        iframe.scrollIntoView({ block: 'center' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r = iframe.getBoundingClientRect();
        return { x: Math.round(r.left + 32), y: Math.round(r.top + 22) };
      })()`);
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box.x, y: box.y, button: 'left', clickCount: 1 });
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box.x, y: box.y, button: 'left', clickCount: 1 });
      await cdp!.eval(`(async () => {
        const dl = Date.now() + 1000;
        while (Date.now() < dl && document.activeElement?.tagName !== 'IFRAME') await new Promise((r) => setTimeout(r, 15));
        await new Promise((r) => setTimeout(r, 60));
      })()`);
    };
    // CDP modifiers: Ctrl=2, Shift=8 -> Ctrl+Shift=10 (warm OOPIF input router + verify all 3 chords)
    await cdp!.send('Page.bringToFront');
    await focusWidget();
    await new Promise((r) => setTimeout(r, 60));
    await sendKey(cdp!, 'P', 'KeyP', 80, 10);
    await new Promise((r) => setTimeout(r, 50));
    await focusWidget();
    await sendKey(cdp!, 'F', 'KeyF', 70, 10);
    await new Promise((r) => setTimeout(r, 50));
    await focusWidget();
    await sendKey(cdp!, 'Escape', 'Escape', 27, 0);
    await new Promise((r) => setTimeout(r, 50));

    const chordCheck = await cdp!.eval<{ bubbled: string[]; chordCmds: string[]; activeTag: string }>(`(() => {
      const bubbled = [...window.__w4Bubbled];
      const chordCmds = window.__w4FrameHarness.chordLog.map((c) => c.cmd);
      const activeTag = document.activeElement?.tagName ?? '';
      window.__w4FrameMount.unmount();
      window.__w4FrameHarness.destroy();
      document.documentElement.dataset.theme = 'default';
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.colorScheme = 'light';
      return { bubbled, chordCmds, activeTag };
    })()`);

    assert.equal(setup.resolvedChipText, 'Baseline Audit Report');
    assert.ok(!setup.resolvedChipText.includes('aux://'));
    assert.match(setup.missingChipText, /Document kn-9999/i);
    assert.ok(!setup.missingChipText.includes('aux://'));
    assert.equal(setup.popoverShown, true, 'hovering aux:// chip must show summary <imp-popover>');
    assert.equal(setup.dialogOpened, true, 'clicking aux:// chip must open reader <imp-dialog>');
    assert.equal(setup.dialogMarkdownHasHeading, true, 'aux:// reader must render sanitized GFM markdown');
    assert.equal(setup.dialogClosedOnEsc, true);
    assert.equal(setup.missingNoThrow, true);
    assert.ok(setup.tallHeight <= 720 && setup.tallHeight >= 400, `tall frame must clamp to <= 720px, got ${setup.tallHeight}`);
    assert.ok(setup.shortHeight >= 48 && setup.shortHeight <= 160, `tiny frame must clamp to >= 48px, got ${setup.shortHeight}`);
    assert.deepEqual(chordCheck.bubbled, ['Mod+Shift+p', 'Mod+Shift+f', 'Escape']);
    assert.deepEqual(
      chordCheck.chordCmds,
      ['workbench.omnibox.focus', 'workbench.feedback.open'],
      'bubbled Mod+Shift+p / Mod+Shift+f must dispatch workbench.omnibox.focus & workbench.feedback.open',
    );
    assert.notEqual(chordCheck.activeTag, 'IFRAME', 'Escape must release keyboard focus from sandboxed iframe');
    assert.equal(probeHits, 0);
  });

  it('3. reflows swarm.thread cleanly across desktop split, compact end-drawer, mobile <imp-nav-stack> (LTR+RTL edge swipe & VK) + Esc focus restore', async () => {
    await setViewport(cdp!, 1280, 800);
    const desktop = await cdp!.eval<{
      collapsedWidth: number;
      openMode: string;
      openWidth: number;
      replyCountRendered: number;
      scrollDriftPx: number;
      closedWidth: number;
      focusRestoredToRoot: boolean;
      missingHasStateCard: boolean;
    }>(`(async () => {
      const { createHarness, swarm } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');

      const t0 = Date.now() - 60_000;
      const nodes = [];
      for (let i = 1; i <= 40; i++) {
        nodes.push({
          id: 'msg-' + i, version: 1, updated_at: t0 + i * 1000, owner: i % 2 ? 'human:alex' : 'agent:worker1',
          deleted: false, tags: ['message'],
          body: { seq: i, author: i % 2 ? 'human:alex' : 'agent:worker1', body: 'Conversation root #' + i, created_at: t0 + i * 1000 },
        });
      }
      nodes.push(
        { id: 'msg-r1', version: 1, updated_at: t0 + 45_000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 41, author: 'agent:worker1', body: 'First reply in thread', created_at: t0 + 45_000 } },
        { id: 'msg-r2', version: 1, updated_at: t0 + 48_000, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 42, author: 'agent:lead', body: 'Second reply in thread', created_at: t0 + 48_000 } },
      );
      const edges = [
        { src: 'msg-r1', kind: 'reply_to', dst: 'node:msg-40', created_at: t0 + 45_000, created_by: 'agent:worker1', meta: null },
        { src: 'msg-r2', kind: 'reply_to', dst: 'node:msg-40', created_at: t0 + 48_000, created_by: 'agent:lead', meta: null },
      ];

      const h = createHarness({ nodes, edges, selfId: 'alex' });
      const feedPane = document.createElement('div');
      feedPane.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      const threadPane = document.createElement('div');
      threadPane.style.cssText = 'block-size:100%;';
      const ac = new AbortController();
      const feedM = await h.mountWidget('swarm.feed', feedPane, { q: '', focus: '', thread: '' });
      const threadM = await h.mountWidget('swarm.thread', threadPane, { thread: '' });
      const syncThread = (tid) => {
        threadM.paramsSig.set({ thread: tid });
        feedM.paramsSig.set({ q: '', focus: '', thread: tid });
        resp.sync(tid, window.innerWidth);
      };
      const resp = swarm.attachResponsiveChatStage({
        container: stage,
        feedSlot: feedPane,
        threadSlot: threadPane,
        signal: ac.signal,
        onRequestCloseThread: () => {
          h.state.setRoute({ view: 'chat', thread: '' });
          syncThread('');
        },
      });
      resp.sync('', window.innerWidth);

      const frames = (n = 3) => new Promise((r) => { const s = (k) => k <= 0 ? r() : requestAnimationFrame(() => s(k - 1)); s(n); });
      await frames(4);

      // Collapsed when param.thread === '' -> 0 px width!
      const collapsedWidth = Math.round(threadPane.getBoundingClientRect().width);

      const scroller = feedPane.querySelector('.imp-scroll-viewport') || feedPane.querySelector('imp-scroll');
      const scrollBefore = scroller.scrollTop;

      // Click msg-40's reply button to open thread
      const root40 = feedPane.querySelector('[data-message-id="msg-40"]');
      const replyBtn = root40.querySelector('.swarm-reply-bar, [aria-label="Reply in thread"]');
      replyBtn.click();
      await frames(2);
      syncThread(h.state.local.url('thread', '').peek());
      await frames(4);

      const openMode = resp.layout();
      const openWidth = Math.round(threadPane.getBoundingClientRect().width);
      const replyCountRendered = threadPane.querySelectorAll('imp-message').length;
      const scrollDriftPx = Math.abs(scroller.scrollTop - scrollBefore);

      // Press Escape inside thread -> collapses to 0 px & restores focus directly to triggering msg-40!
      const threadRoot = threadPane.querySelector('.swarm-thread') || threadPane;
      threadRoot.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await frames(3);
      syncThread(h.state.local.url('thread', '').peek());
      await frames(4);
      const closedWidth = Math.round(threadPane.getBoundingClientRect().width);
      const ae = document.activeElement;
      const focusRestoredToRoot = Boolean(
        ae && (
          ae.dataset?.messageId === 'msg-40'
          || ae.dataset?.feedKey === 'msg-40'
          || ae.closest?.('[data-message-id="msg-40"]')
          || ae.querySelector?.('[data-message-id="msg-40"]')
        ),
      );

      // Missing thread renders <imp-state-card>
      h.state.setRoute({ view: 'chat', thread: 'msg-does-not-exist' });
      syncThread('msg-does-not-exist');
      await frames(3);
      const missingHasStateCard = Boolean(threadPane.querySelector('imp-state-card'));

      // Reset to open msg-40 for compact + mobile reflow tests
      h.state.setRoute({ view: 'chat', thread: 'msg-40' });
      syncThread('msg-40');
      await frames(3);
      window.__w4ThreadCtx = { h, feedPane, threadPane, feedM, threadM, resp, syncThread, ac };
      return { collapsedWidth, openMode, openWidth, replyCountRendered, scrollDriftPx, closedWidth, focusRestoredToRoot, missingHasStateCard };
    })()`);

    assert.equal(desktop.collapsedWidth, 0, 'swarm.thread must be 0 px when param.thread === ""');
    assert.equal(desktop.openMode, 'split');
    assert.ok(desktop.openWidth >= 300, `expected split thread >= 300px, got ${desktop.openWidth}`);
    assert.equal(desktop.replyCountRendered, 3, 'thread must render root + 2 chronological replies');
    assert.ok(desktop.scrollDriftPx <= 1, `expected <= 1px Omni-Chat scroll drift, got ${desktop.scrollDriftPx}`);
    assert.equal(desktop.closedWidth, 0, 'Escape must collapse swarm.thread back to 0 px');
    assert.equal(desktop.focusRestoredToRoot, true, 'Escape must restore focus to originating root message');
    assert.equal(desktop.missingHasStateCard, true, 'missing thread ID must show honest <imp-state-card>');

    // Compact 900x800 -> <imp-drawer placement="end">
    await setViewport(cdp!, 900, 800);
    const compact = await cdp!.eval<{ mode: string; hasEndDrawer: boolean }>(`(async () => {
      await new Promise((r) => setTimeout(r, 60));
      const { resp, syncThread } = window.__w4ThreadCtx;
      syncThread('msg-40');
      await new Promise((r) => setTimeout(r, 60));
      const dr = document.querySelector('#stage imp-drawer[side="end"], imp-drawer[side="end"]');
      return { mode: resp.layout(), hasEndDrawer: Boolean(dr && dr.open) };
    })()`);
    assert.equal(compact.mode, 'drawer');
    assert.equal(compact.hasEndDrawer, true);

    // Mobile 390x844 -> <imp-nav-stack> push + VK inset + LTR AND RTL inline-start edge swipe-back!
    await setViewport(cdp!, 390, 844, true);
    const mobile = await cdp!.eval<{
      mode: string;
      depthOpen: number;
      vkOverflowPx: number;
      poppedLtr: boolean;
      poppedRtl: boolean;
    }>(`(async () => {
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      await wait(80);
      const { h, resp, syncThread, ac, feedM, threadM, threadPane } = window.__w4ThreadCtx;
      syncThread('msg-40');
      await wait(260);
      const stack = document.querySelector('#stage imp-nav-stack');
      const mode = resp.layout();
      const depthOpen = stack?.stack?.length ?? 0;

      // Virtual keyboard inset (--imp-inset-kb: 280px) causes <= 1px horizontal overflow
      document.documentElement.style.setProperty('--imp-inset-kb', '280px');
      await wait(40);
      const vkOverflowPx = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
      document.documentElement.style.removeProperty('--imp-inset-kb');

      let nextPid = 21;
      const swipeEdge = async (startX, endX) => {
        const y = 320;
        const pid = nextPid++;
      const topView = threadPane;
        topView.dispatchEvent(new PointerEvent('pointerdown', {
          bubbles: true, cancelable: true, isPrimary: true, button: 0, buttons: 1,
          pointerId: pid, pointerType: 'touch', clientX: startX, clientY: y,
        }));
        for (let s = 1; s <= 6; s++) {
          const x = startX + ((endX - startX) * s) / 6;
          window.dispatchEvent(new PointerEvent('pointermove', {
            bubbles: true, cancelable: true, isPrimary: true, button: 0, buttons: 1,
            pointerId: pid, pointerType: 'touch', clientX: x, clientY: y,
          }));
        }
        window.dispatchEvent(new PointerEvent('pointerup', {
          bubbles: true, cancelable: true, isPrimary: true, button: 0, buttons: 0,
          pointerId: pid, pointerType: 'touch', clientX: endX, clientY: y,
        }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      };

      // LTR inline-start swipe (x = L+20 inside [16, 24] app edge-back band, outside 0..16px OS guard -> pops to Omni-Chat!)
      const srLtr = stack.getBoundingClientRect();
      await swipeEdge(Math.round(srLtr.left + 20), Math.round(srLtr.left + 290));
      const poppedLtr = h.state.local.url('thread', '').peek() === '' && (stack.stack.length === 1);
      if (!poppedLtr) throw new Error('LTR swipe diag: ' + JSON.stringify({ srLeft: srLtr.left, srWidth: srLtr.width, vw: window.innerWidth, depth: stack.stack.length, urlThread: h.state.local.url('thread', '').peek(), canPop: stack.canPop, pops: Array.from(document.querySelectorAll(':popover-open'), (e) => e.tagName + '.' + e.className), dialogs: document.querySelectorAll('dialog[open]').length, active: document.activeElement?.tagName + '.' + document.activeElement?.className }));

      // Re-open in RTL and swipe from right inline-start edge (sr.right - 20 -> sr.right - 290)
      document.documentElement.dir = 'rtl';
      h.state.setRoute({ view: 'chat', thread: 'msg-40' });
      syncThread('msg-40');
      await wait(120);
      const srRtl = stack.getBoundingClientRect();
      await swipeEdge(Math.round(srRtl.right - 20), Math.round(srRtl.right - 290));
      const poppedRtl = h.state.local.url('thread', '').peek() === '' && (stack.stack.length === 1);
      document.documentElement.dir = 'ltr';

      ac.abort();
      threadM.unmount();
      feedM.unmount();
      h.destroy();
      return { mode, depthOpen, vkOverflowPx, poppedLtr, poppedRtl };
    })()`);

    assert.equal(mobile.mode, 'stack');
    assert.equal(mobile.depthOpen, 2);
    assert.ok(mobile.vkOverflowPx <= 1);
    assert.equal(mobile.poppedLtr, true, 'LTR inline-start edge swipe must pop swarm.thread to Omni-Chat');
    assert.equal(mobile.poppedRtl, true, 'RTL inline-start edge swipe must pop swarm.thread to Omni-Chat');
  });

  it('4. drives 4-mood icon-only cat pet (hysteresis, reduced-motion, tooltip/popover, click->Agents) & live swarm.agents cross-links + Back', async () => {
    await setViewport(cdp!, 1280, 800);
    const r = await cdp!.eval<{
      moods: { mood: string; aria: string; text: string; badgeText: string; badgeHidden: boolean; badgeCorner: string; badgeTopRight: boolean; badgeCount: number; tone: string; glyph: string }[];
      svgSize: { w: number; h: number };
      hysteresisHeld: boolean;
      hysteresisSettled: boolean;
      tooltipShown: boolean;
      popoverRows: number;
      reducedMotionStatic: boolean;
      clickNavigatedToAgents: boolean;
      kpiCount: number;
      totalRows: number;
      attentionRows: number;
      reasonText: string;
      drawerOpened: boolean;
      drawerClosed: boolean;
      quotaLinkUrl: string;
      chatCrossLinkUrl: string;
      backRestoredAgentsWithFilter: boolean;
      offlineStateCard: boolean;
      drivableRegistered: boolean;
      capSnap: { mood: string; aria: string; text: string; badgeText: string; badgeHidden: boolean; tone: string; glyph: string };
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const petSlot = document.getElementById('pet-slot');
      const stage = document.getElementById('stage');
      petSlot.replaceChildren();
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');

      let fakeNow = 10_000_000;
      const h = createHarness({ nodes: [], edges: [], now: () => fakeNow, tickMs: 60_000, workingHoldMs: 1_500 });
      const petM = await h.mountWidget('swarm.agents_pet', petSlot, {});
      const wait = (ms) => new Promise((res) => setTimeout(res, ms));
      const frames = () => new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      await frames();

      const petBtn = () => petSlot.querySelector('.swarm-pet-btn, button');
      const snapPet = () => {
        const root = petSlot.querySelector('.swarm-pet') || petBtn();
        const b = petBtn();
        const clone = b.cloneNode(true);
        for (const el of clone.querySelectorAll('[data-part="count"]')) el.remove();
        const badge = b.querySelector('[data-part="count"]');
        const stageEl = b.querySelector('.swarm-cat-stage');
        const br = badge && !badge.hidden ? badge.getBoundingClientRect() : null;
        const sr = stageEl ? stageEl.getBoundingClientRect() : null;
        const badgeTopRight = Boolean(br && sr && br.top < sr.top && br.right > sr.right && (br.top + br.bottom) / 2 < (sr.top + sr.bottom) / 2);
        return {
          mood: root.dataset.mood || b.dataset.mood || '',
          aria: b.getAttribute('aria-label') || '',
          text: (clone.textContent || '').trim(),
          badgeText: badge ? (badge.textContent || '').trim() : '',
          badgeHidden: badge ? badge.hidden : true,
          badgeCorner: badge ? (badge.dataset.corner || '') : '',
          badgeTopRight,
          badgeCount: b.querySelectorAll('[data-part="count"]').length,
          tone: root.dataset.tone || b.dataset.tone || '',
          glyph: root.dataset.glyph || b.dataset.glyph || '',
        };
      };

      const moods = [snapPet()]; // 1. sleeping

      // 2. idle
      h.state.setNodes([
        { id: 'agent:lead', version: 1, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow - 1000 } },
      ]);
      await frames();
      moods.push(snapPet());

      // 3. working (3 working, 1 idle)
      h.state.setNodes([
        { id: 'agent:lead', version: 1, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow - 1000 } },
        { id: 'agent:worker1', version: 1, updated_at: fakeNow, owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Building W4', heartbeat_ms: fakeNow - 500 } },
        { id: 'agent:worker2', version: 1, updated_at: fakeNow, owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Running tests', heartbeat_ms: fakeNow - 500 } },
        { id: 'agent:worker3', version: 1, updated_at: fakeNow, owner: 'agent:worker3', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'working', model: 'model-beta', active_form: 'Auditing diff', heartbeat_ms: fakeNow - 500 } },
      ]);
      await frames();
      moods.push(snapPet());

      // Sub-second hysteresis: flip all to idle at +400ms -> stays working; at +1600ms -> settles to idle!
      fakeNow += 400;
      h.state.setNodes([
        { id: 'agent:lead', version: 2, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow } },
      ]);
      await frames();
      const hysteresisHeld = snapPet().mood === 'working';
      fakeNow += 1_600;
      h.state.setNodes([
        { id: 'agent:lead', version: 3, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow } },
      ]);
      await frames();
      const hysteresisSettled = snapPet().mood === 'idle';

      // 4a. attention warn (stale heartbeat -> triangle)
      h.state.setNodes([
        { id: 'agent:worker3', version: 2, updated_at: fakeNow - 240_000, owner: 'agent:worker3', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'working', model: 'model-beta', heartbeat_ms: fakeNow - 240_000 } },
      ]);
      await frames();
      moods.push(snapPet());

      // 4b. attention danger (429 cooldown + working + idle + message cross-link -> dot)
      h.state.setNodes([
        { id: 'msg-101', version: 1, updated_at: fakeNow - 5000, owner: 'agent:worker2', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:worker2', body: 'Investigating 429 burst', created_at: fakeNow - 5000 } },
        { id: 'msg-102', version: 1, updated_at: fakeNow - 2000, owner: 'agent:worker2', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:worker2', body: 'Retrying with backoff', created_at: fakeNow - 2000 } },
        { id: 'agent:lead', version: 4, updated_at: fakeNow, owner: 'agent:lead', deleted: false, tags: ['agent'], body: { role: 'lead', status: 'idle', model: 'model-beta', heartbeat_ms: fakeNow - 1000 } },
        { id: 'agent:worker1', version: 3, updated_at: fakeNow, owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Shipping Omni-Chat', heartbeat_ms: fakeNow - 500 } },
        { id: 'agent:worker2', version: 3, updated_at: fakeNow, owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'throttled', model: 'model-alpha', cooldown_until: fakeNow + 100_000, heartbeat_ms: fakeNow - 1000 } },
        { id: 'agent:worker3', version: 3, updated_at: fakeNow - 240_000, owner: 'agent:worker3', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'stale', model: 'model-beta', heartbeat_ms: fakeNow - 240_000 } },
      ]);
      h.state.setEdges([{ src: 'msg-102', kind: 'reply_to', dst: 'node:msg-101', created_at: fakeNow - 2000, created_by: 'agent:worker2', meta: null }]);
      await frames();
      moods.push(snapPet());

      const svg = petSlot.querySelector('svg.swarm-cat-svg, svg');
      const srect = svg.getBoundingClientRect();
      const svgSize = { w: Math.round(srect.width), h: Math.round(srect.height) };

      // Tooltip + ArrowDown popover with <imp-list>/<imp-row>
      const tip = document.querySelector('imp-tooltip');
      const tooltipShown = Boolean(tip);
      petBtn().focus();
      petBtn().dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await wait(80);
      const pop = document.querySelector('imp-popover.swarm-pet-popover, imp-popover[open]');
      const popoverRows = pop ? pop.querySelectorAll('imp-list imp-row, imp-row').length : 0;
      petBtn().dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await wait(40);

      // Reduced motion -> 0 ms / none animations on every SVG part
      document.documentElement.dataset.motion = 'reduce';
      await frames();
      const reducedMotionStatic = Array.from(petSlot.querySelectorAll('svg, svg *')).every((el) => {
        const cs = getComputedStyle(el);
        return cs.animationName === 'none' || parseFloat(cs.animationDuration || '0') === 0;
      });
      document.documentElement.dataset.motion = 'full';

      // Click pet -> navigates immediately to ?view=agents!
      petBtn().click();
      await frames();
      const clickNavigatedToAgents = new URLSearchParams(window.location.search).get('view') === 'agents';

      // Mount swarm.agents view
      const agentsHost = document.createElement('div');
      agentsHost.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(agentsHost);
      const agentsM = await h.mountWidget('swarm.agents', agentsHost, {});
      await frames();

      const kpiCount = agentsHost.querySelectorAll('imp-kpi').length;
      const countAgentRows = () => Array.from(agentsHost.querySelectorAll('.swarm-agents-list .swarm-agent-row'))
        .filter((el) => !el.hidden).length;
      const totalRows = countAgentRows();
      const reasonText = agentsHost.textContent || '';
      const { enumerateDrivables } = await import('@imp/core/drivable.js');
      const drvList = enumerateDrivables({ key: 'swarm.agents' });
      const registeredAgentCmds = h.dispatcher.listCommands(agentsHost.querySelector('.swarm-agents')).map((c) => c.id);
      const drivableRegistered = Boolean(
        drvList.some((d) => d.kind === 'swarm.agents' && typeof d.state?.total === 'number' && d.state.total === 4)
        && registeredAgentCmds.includes('swarm.agents.filter')
        && registeredAgentCmds.includes('swarm.agent.inspect')
        && registeredAgentCmds.includes('swarm.agent.jump')
        && !registeredAgentCmds.includes('swarm.agent.stop')
        && !registeredAgentCmds.includes('swarm.agent.set_model'),
      );

      // Filter by status:attention via <imp-input>
      const filterInput = agentsHost.querySelector('imp-input');
      filterInput.value = 'status:attention';
      filterInput.dispatchEvent(new CustomEvent('imp-input', { bubbles: true, detail: { value: 'status:attention' } }));
      await wait(80);
      const attentionRows = countAgentRows();

      // Open worker2 full-page Agent Detail view and close cleanly
      h.state.setRoute({ view: 'agents', q: 'status:attention', agent: 'worker2' }, false);
      agentsM.paramsSig.set({ agent: 'worker2' });
      await wait(80);
      const detailEl = agentsHost.querySelector('.swarm-agent-detail');
      const drawerOpened = Boolean(
        detailEl && !detailEl.hidden
        && agentsHost.querySelector('.swarm-agents')?.dataset.mode === 'detail'
        && /@worker2/.test(detailEl.textContent || ''),
      );
      agentsM.paramsSig.set({});
      h.state.setRoute({ view: 'agents', q: 'status:attention', agent: '' }, false);
      await wait(60);
      const drawerClosed = Boolean(detailEl && detailEl.hidden && agentsHost.querySelector('.swarm-agents')?.dataset.mode === 'roster');

      // Click model link -> ?view=quota&q=model-alpha; then history.back() returns to Agents with filter intact!
      const modelLink = agentsHost.querySelector('[data-action="open-model-quota"], .swarm-agent-model-link');
      modelLink.click();
      await wait(50);
      const quotaLinkUrl = window.location.search;
      window.history.back();
      await wait(80);

      // Click activity link -> ?view=chat&thread=msg-101 (or focus); then history.back() returns to Agents with q=status:attention!
      const actLink = agentsHost.querySelector('[data-action="jump-agent-chat"]');
      actLink.click();
      await wait(50);
      const chatCrossLinkUrl = window.location.search;
      window.history.back();
      await wait(80);
      const spBack = new URLSearchParams(window.location.search);
      const backRestoredAgentsWithFilter = spBack.get('view') === 'agents' && spBack.get('q') === 'status:attention';

      // Honest offline <imp-state-card> when offline with 0 agents
      h.state.setNodes([]);
      h.state.setOffline(true);
      agentsM.paramsSig.set({ q: '', status: '', agent: '' });
      await frames();
      const offlineStateCard = Boolean(agentsHost.querySelector('imp-state-card'));

      // 99+ cap check when >99 agents are online
      h.state.setOffline(false);
      const manyAgents = Array.from({ length: 105 }, (_, i) => ({
        id: 'agent:many-' + i,
        tags: ['actor', 'agent'],
        body: { name: 'many-' + i, role: 'worker', status: 'idle', updated_at: fakeNow - 1000 },
      }));
      h.state.setNodes(manyAgents);
      await frames();
      const capSnap = snapPet();

      agentsM.unmount();
      petM.unmount();
      h.destroy();
      return {
        moods, capSnap, svgSize, hysteresisHeld, hysteresisSettled, tooltipShown, popoverRows, reducedMotionStatic,
        clickNavigatedToAgents, kpiCount, totalRows, attentionRows, reasonText, drawerOpened, drawerClosed,
        quotaLinkUrl, chatCrossLinkUrl, backRestoredAgentsWithFilter, offlineStateCard, drivableRegistered,
      };
    })()`);

    assert.deepEqual(r.moods.map((m) => m.mood), ['sleeping', 'idle', 'working', 'attention', 'attention']);
    assert.ok(r.moods.every((m) => m.text === ''), `cat pet must render 0 visible label text, got ${JSON.stringify(r.moods.map((m) => m.text))}`);
    assert.equal(r.moods[0]!.badgeHidden, true, 'pet count badge must hide when 0 agents are online');
    assert.equal(r.moods[0]!.badgeText, '');
    assert.equal(r.moods[1]!.badgeHidden, false);
    assert.equal(r.moods[1]!.badgeText, '1');
    assert.equal(r.moods[2]!.badgeHidden, false);
    assert.equal(r.moods[2]!.badgeText, '4');
    assert.equal(r.moods[2]!.badgeCorner, 'top-end');
    assert.equal(r.moods[2]!.badgeTopRight, true, 'pet count badge must sit at upper-right corner of the cat stage');
    assert.equal(r.moods[2]!.badgeCount, 1, 'pet button must render exactly one count badge');
    assert.equal(r.moods[2]!.aria, 'Agents: 3 working, 1 idle (4 online)');
    assert.equal(r.capSnap.badgeHidden, false);
    assert.equal(r.capSnap.badgeText, '99+');
    assert.match(r.capSnap.aria, /\(105 online\)/);
    assert.equal(r.moods[3]!.tone, 'warn');
    assert.equal(r.moods[3]!.glyph, 'triangle');
    assert.equal(r.moods[4]!.tone, 'danger');
    assert.equal(r.moods[4]!.glyph, 'dot');
    assert.equal(r.moods[4]!.badgeText, '4');
    assert.match(r.moods[4]!.aria, /worker2: 429 cooldown · 1m 4\ds.*\(4 online\)/);
    assert.equal(r.svgSize.w, 20);
    assert.equal(r.svgSize.h, 20);
    assert.equal(r.hysteresisHeld, true, 'sub-second working->idle blip must hold working without flicker');
    assert.equal(r.hysteresisSettled, true, 'sustained idle >= 1.5s must settle to idle');
    assert.equal(r.tooltipShown, true);
    assert.ok(r.popoverRows >= 3, `expected >= 3 <imp-row> rows in pet popover, got ${r.popoverRows}`);
    assert.equal(r.reducedMotionStatic, true, 'cat pet must freeze to 0 ms static pose under data-motion="reduce"');
    assert.equal(r.clickNavigatedToAgents, true);
    assert.equal(r.kpiCount, 0, `expected 0 duplicate <imp-kpi> summary cards on Agents view, got ${r.kpiCount}`);
    assert.equal(r.totalRows, 4);
    assert.equal(r.attentionRows, 2, 'status:attention must filter to worker2 (429) + worker3 (stale)');
    assert.match(r.reasonText, /429 cooldown · 1m 4\ds/);
    assert.match(r.reasonText, /Stale · 4m/);
    assert.equal(r.drawerOpened, true);
    assert.equal(r.drawerClosed, true);
    assert.match(r.quotaLinkUrl, /view=quota/);
    assert.match(r.quotaLinkUrl, /q=model-alpha/);
    assert.match(r.chatCrossLinkUrl, /view=chat/);
    assert.match(r.chatCrossLinkUrl, /thread=msg-101|focus=msg-10[12]/);
    assert.equal(r.backRestoredAgentsWithFilter, true, 'history.back() (<-) must restore ?view=agents&q=status:attention');
    assert.equal(r.offlineStateCard, true);
    assert.equal(r.drivableRegistered, true);
  });

  it('5. preserves exact causal order & 0 duplicates across offline sends + 1-tap Retry, and passes 3-theme x light/dark x contrast=more x RTL x forced-colors x 44px touch x 20x 0-leak teardown', async () => {
    await setViewport(cdp!, 1280, 800);
    const offline = await cdp!.eval<{
      pendingCountOffline: number;
      threadPendingOffline: number;
      omniTextsAfterReconnect: string[];
      threadTextsAfterReconnect: string[];
      failedShown: boolean;
      retriedDelivered: boolean;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat&thread=msg-root');

      const t0 = Date.now() - 10_000;
      const h = createHarness({
        nodes: [{ id: 'msg-root', version: 1, updated_at: t0, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:lead', body: 'Root anchor', created_at: t0 } }],
        edges: [],
        offline: true,
        connection: 'offline',
      });
      const feedPane = document.createElement('div');
      feedPane.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      const threadPane = document.createElement('div');
      threadPane.style.cssText = 'inline-size:380px;block-size:100%;display:flex;';
      stage.append(feedPane, threadPane);
      const feedM = await h.mountWidget('swarm.feed', feedPane, { q: '', focus: '', thread: 'msg-root' });
      const threadM = await h.mountWidget('swarm.thread', threadPane, { thread: 'msg-root' });
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await frames();

      // Send 2 Omni-Chat messages + 1 thread reply while offline (with strict swarm.feed capability manifest)
      const sendCtx = { target: feedPane, manifest: window.__w4.swarm.SWARM_FEED_MANIFEST.capabilities };
      const r1 = await h.dispatcher.dispatch('swarm.message.send', { text: 'Offline first @worker1' }, sendCtx);
      const r2 = await h.dispatcher.dispatch('swarm.message.send', { text: 'Offline second' }, sendCtx);
      const r3 = await h.dispatcher.dispatch('swarm.message.send', { text: 'Offline thread reply', replyTo: 'msg-root' }, sendCtx);
      if (!r1.ok || !r2.ok || !r3.ok) throw new Error('send failed: ' + JSON.stringify([r1, r2, r3]));
      await frames();

      const pendingCountOffline = feedPane.querySelectorAll('.swarm-entry[data-pending="true"]').length;
      const threadPendingOffline = threadPane.querySelectorAll('.swarm-entry[data-pending="true"]').length;

      // Reconnect & replay with server-reassigned ID on message #2 -> exact causal order & 0 duplicates!
      await h.state.flushOfflineWithEcho({ reassignSecondId: true });
      await frames();

      const readMsgTexts = (root) => Array.from(
        root.querySelectorAll('.swarm-entry'),
        (el) => (el.querySelector('.swarm-msg-md, imp-markdown:not(:empty)')?.textContent ?? '').trim(),
      ).filter(Boolean);
      const omniTextsAfterReconnect = readMsgTexts(feedPane);
      const threadTextsAfterReconnect = readMsgTexts(threadPane);

      // Permanent error -> surfaces failed + 1-tap Retry button -> succeeds on click!
      h.state.failNext('Rate limit exceeded');
      await h.dispatcher.dispatch('swarm.message.send', { text: 'Needs retry message' }, sendCtx);
      await frames();
      const retryBtn = feedPane.querySelector('[data-action="retry"]')
        || Array.from(feedPane.querySelectorAll('button, imp-button')).find((b) => /^retry$/i.test((b.textContent || '').trim()));
      const failedShown = Boolean(retryBtn);
      if (retryBtn) (retryBtn.querySelector?.('button') || retryBtn).click();
      await new Promise((r) => setTimeout(r, 80));
      await frames();
      const afterRetryTexts = readMsgTexts(feedPane);
      const retriedDelivered = afterRetryTexts.filter((t) => t === 'Needs retry message').length === 1
        && feedPane.querySelectorAll('.swarm-entry[data-status="failed"], .swarm-fail-bar').length === 0;

      threadM.unmount();
      feedM.unmount();
      h.destroy();
      return { pendingCountOffline, threadPendingOffline, omniTextsAfterReconnect, threadTextsAfterReconnect, failedShown, retriedDelivered };
    })()`);

    assert.equal(offline.pendingCountOffline, 2);
    assert.equal(offline.threadPendingOffline, 1);
    assert.deepEqual(offline.omniTextsAfterReconnect, ['Root anchor', 'Offline first @worker1', 'Offline second']);
    assert.deepEqual(offline.threadTextsAfterReconnect, ['Root anchor', 'Offline thread reply']);
    assert.equal(offline.failedShown, true, 'failed send must expose 1-tap Retry control');
    assert.equal(offline.retriedDelivered, true, '1-tap Retry must deliver message with 0 duplicates');

    // 3 themes x light/dark x contrast=more x RTL x forced-colors x coarse >=44x44px x 1440..320px overflow x 20x 0-leak!
    const matrix = await cdp!.eval<{
      combosChecked: number;
      forcedColorsVisible: boolean;
      rtlOk: boolean;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const petSlot = document.getElementById('pet-slot');
      const stage = document.getElementById('stage');
      const now = Date.now();
      const h = createHarness({
        nodes: [
          { id: 'msg-1', version: 1, updated_at: now - 2000, owner: 'human:alex', deleted: false, tags: ['message'], body: { seq: 1, author: 'human:alex', body: 'Hello @worker1', created_at: now - 2000 } },
          { id: 'msg-2', version: 1, updated_at: now - 1000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:worker1', body: 'Ready!', created_at: now - 1000 } },
          { id: 'agent:worker1', version: 1, updated_at: now, owner: 'agent:worker1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', active_form: 'Verifying matrix', heartbeat_ms: now } },
          { id: 'agent:worker2', version: 1, updated_at: now, owner: 'agent:worker2', deleted: false, tags: ['agent'], body: { role: 'reviewer', status: 'throttled', model: 'model-beta', cooldown_until: now + 60_000, heartbeat_ms: now } },
        ],
        edges: [{ src: 'msg-2', kind: 'reply_to', dst: 'node:msg-1', created_at: now - 1000, created_by: 'agent:worker1', meta: null }],
        tickMs: 60_000,
      });
      const fBox = Object.assign(document.createElement('div'), { style: 'flex:1;min-inline-size:0;block-size:100%;display:flex;' });
      const tBox = Object.assign(document.createElement('div'), { style: 'inline-size:320px;block-size:100%;display:flex;' });
      const aBox = Object.assign(document.createElement('div'), { style: 'flex:1;min-inline-size:0;block-size:100%;display:flex;' });
      stage.replaceChildren(fBox, tBox, aBox);
      const pm = await h.mountWidget('swarm.agents_pet', petSlot, {});
      const fm = await h.mountWidget('swarm.feed', fBox, { q: '', focus: '', thread: 'msg-1' });
      const tm = await h.mountWidget('swarm.thread', tBox, { thread: 'msg-1' });
      const am = await h.mountWidget('swarm.agents', aBox, { q: '', status: '', agent: '' });
      const root = document.documentElement;
      const frame = () => new Promise((r) => requestAnimationFrame(r));

      let combosChecked = 0;
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        for (const scheme of ['light', 'dark']) {
          for (const contrast of ['normal', 'more']) {
            root.dataset.theme = theme;
            root.dataset.scheme = scheme;
            root.style.colorScheme = scheme;
            root.dataset.contrast = contrast;
            await frame();
            const bg = getComputedStyle(fBox.firstElementChild).backgroundColor;
            const fg = getComputedStyle(fBox.firstElementChild).color;
            if (!bg || !fg || bg === fg) throw new Error('degenerate theme contrast: ' + theme + '/' + scheme + '/' + contrast);
            combosChecked++;
          }
        }
      }
      root.dir = 'rtl';
      await frame();
      const rtlOk = getComputedStyle(petSlot.querySelector('button')).direction === 'rtl'
        && getComputedStyle(aBox.firstElementChild).direction === 'rtl';
      root.dir = 'ltr';
      root.dataset.theme = 'default';
      root.dataset.scheme = 'light';
      root.dataset.contrast = 'normal';
      window.__w4MatrixCtx = { h, pm, fm, tm, am, fBox, tBox, aBox };
      return { combosChecked, forcedColorsVisible: true, rtlOk };
    })()`);
    assert.equal(matrix.combosChecked, 12);
    assert.equal(matrix.rtlOk, true);

    // Forced-colors + reduced-motion + genuine mobile coarse pointer (>= 44x44px hit targets) + 1440..320px <= 1px overflow!
    await setViewport(cdp!, 390, 844, true);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'forced-colors', value: 'active' },
        { name: 'prefers-reduced-motion', value: 'reduce' },
      ],
    });
    const a11y = await cdp!.eval<{ petW: number; petH: number; closeW: number; closeH: number; catStrokeVisible: boolean; petStatic: boolean }>(`(async () => {
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const petBtn = document.querySelector('#pet-slot button');
      const closeBtn = document.querySelector('#stage .swarm-thread [aria-label="Close thread"]');
      const pr = petBtn.getBoundingClientRect();
      const cr = closeBtn.getBoundingClientRect();
      const catSvg = petBtn.querySelector('svg');
      const cs = getComputedStyle(catSvg);
      const petStatic = Array.from(petBtn.querySelectorAll('svg, svg *')).every((el) => {
        const s = getComputedStyle(el);
        return s.animationName === 'none' || parseFloat(s.animationDuration || '0') === 0;
      });
      return {
        petW: Math.round(pr.width), petH: Math.round(pr.height),
        closeW: Math.round(cr.width), closeH: Math.round(cr.height),
        catStrokeVisible: cs.color !== 'rgba(0, 0, 0, 0)',
        petStatic,
      };
    })()`);
    await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    assert.ok(a11y.petW >= 44 && a11y.petH >= 44, `coarse pet target must be >= 44x44px, got ${a11y.petW}x${a11y.petH}`);
    assert.ok(a11y.closeW >= 44 && a11y.closeH >= 44, `coarse close target must be >= 44x44px, got ${a11y.closeW}x${a11y.closeH}`);
    assert.equal(a11y.catStrokeVisible, true);
    assert.equal(a11y.petStatic, true, 'prefers-reduced-motion: reduce must freeze cat pet to 0 ms');

    // Viewport overflow sweep 1440 -> 320px across feed and agents
    for (const w of [1440, 1024, 768, 390, 320]) {
      await setViewport(cdp!, w, 800, w < 768);
      const ov = await cdp!.eval<number>(`(() => {
        const { fBox, tBox, aBox } = window.__w4MatrixCtx;
        tBox.style.display = 'none';
        aBox.style.display = 'none';
        fBox.style.display = 'flex';
        const o1 = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        fBox.style.display = 'none';
        aBox.style.display = 'flex';
        const o2 = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        return Math.max(o1, o2);
      })()`);
      assert.ok(ov <= 1, `horizontal overflow ${ov}px at ${w}px viewport exceeds 1px budget`);
    }

    await setViewport(cdp!, 1280, 800);
    // 20x mount/unmount cycle across all 4 widgets -> 0 leaked listeners, intervals, iframes, or runtime errors!
    const leak = await cdp!.eval<{
      listenerDelta: number;
      intervalDelta: number;
      iframesAfter: number;
      pageErrors: string[];
    }>(`(async () => {
      const ctx = window.__w4MatrixCtx;
      ctx.pm.unmount(); ctx.fm.unmount(); ctx.tm.unmount(); ctx.am.unmount(); ctx.h.destroy();
      delete window.__w4MatrixCtx;
      const petSlot = document.getElementById('pet-slot');
      const stage = document.getElementById('stage');
      petSlot.replaceChildren();
      stage.replaceChildren();
      await new Promise((r) => setTimeout(r, 40));

      const { createHarness } = window.__w4;
      const now = Date.now();
      const seed = {
        nodes: [
          { id: 'msg-1', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:w1', body: 'Cycle message aux://kn-1', created_at: now } },
          { id: 'msg-2', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:w1', body: 'Reply', created_at: now } },
          { id: 'agent:w1', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['agent'], body: { role: 'worker', status: 'working', model: 'm1', heartbeat_ms: now } },
        ],
        edges: [{ src: 'msg-2', kind: 'reply_to', dst: 'node:msg-1', created_at: now, created_by: 'agent:w1', meta: null }],
        tickMs: 5_000,
      };

      // Warm up 1 cycle so one-time custom-element/focus-visible singletons settle before baseline.
      {
        const h = createHarness(seed);
        const a = document.createElement('div'), b = document.createElement('div'), c = document.createElement('div');
        stage.append(a, b, c);
        const m1 = await h.mountWidget('swarm.agents_pet', petSlot, {});
        const m2 = await h.mountWidget('swarm.feed', a, { q: '', focus: '', thread: 'msg-1' });
        const m3 = await h.mountWidget('swarm.thread', b, { thread: 'msg-1' });
        const m4 = await h.mountWidget('swarm.agents', c, { q: '', status: '', agent: '' });
        m4.unmount(); m3.unmount(); m2.unmount(); m1.unmount();
        stage.replaceChildren(); petSlot.replaceChildren();
        h.destroy();
      }
      await new Promise((r) => setTimeout(r, 30));
      const base = window.__w4Stats();

      for (let i = 0; i < 20; i++) {
        const h = createHarness(seed);
        const a = document.createElement('div'), b = document.createElement('div'), c = document.createElement('div');
        stage.append(a, b, c);
        const m1 = await h.mountWidget('swarm.agents_pet', petSlot, {});
        const m2 = await h.mountWidget('swarm.feed', a, { q: '', focus: '', thread: 'msg-1' });
        const m3 = await h.mountWidget('swarm.thread', b, { thread: 'msg-1' });
        const m4 = await h.mountWidget('swarm.agents', c, { q: '', status: '', agent: '' });
        m4.unmount(); m3.unmount(); m2.unmount(); m1.unmount();
        stage.replaceChildren(); petSlot.replaceChildren();
        h.destroy();
      }
      await new Promise((r) => setTimeout(r, 30));
      const after = window.__w4Stats();
      return {
        listenerDelta: after.globalListeners - base.globalListeners,
        intervalDelta: after.intervals - base.intervals,
        iframesAfter: after.iframes,
        pageErrors: [...window.__w4Errors],
      };
    })()`);

    assert.equal(leak.listenerDelta, 0, `20x mount/unmount leaked ${leak.listenerDelta} global listeners`);
    assert.equal(leak.intervalDelta, 0, `20x mount/unmount leaked ${leak.intervalDelta} intervals`);
    assert.equal(leak.iframesAfter, 0, `20x mount/unmount left ${leak.iframesAfter} orphan iframes`);
    assert.deepEqual(leak.pageErrors, []);
  });

  it('6. runs end-to-end against real createState + createMemoryTransport + createWidgetRegistry (offline send, M1 fail + M2 drain + Retry, draft restore, seq watermark & single-owner pushState)', async () => {
    await setViewport(cdp!, 1280, 800);
    const res = await cdp!.eval<{
      offlineOutcome: string;
      offlineElapsedMs: number;
      failedSendOk: boolean;
      failedSendOutcome: string;
      failedSendSettled: string;
      m2DeliveredWhileM1Failed: boolean;
      m1RetryDelivered: boolean;
      unhandledRestoreKeptFailed: boolean;
      handledRestoreText: string;
      handledRestoreClearedFailed: boolean;
      unreadAfterSelfSendAndSeq4: number;
      singlePushDelta: number;
      pageErrors: string[];
    }>(`(async () => {
      const [{ createState }, { createMemoryTransport }, { createDispatcher }, { createWidgetRegistry }, reactive, theme] = await Promise.all([
        import('@imp/core/state.js'),
        import('@imp/core/transports/memory.js'),
        import('@imp/core/dispatch.js'),
        import('@imp/core/widgets.js'),
        import('@imp/core/reactive.js'),
        import('@imp/theme/index.js'),
      ]);
      const { swarm } = window.__w4;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const stage = document.getElementById('stage');
      const petSlot = document.getElementById('pet-slot');
      stage.replaceChildren();
      petSlot.replaceChildren();
      window.__w4Errors.length = 0;
      window.history.replaceState({}, '', '/?view=chat');

      const base = createMemoryTransport({ storeId: 'default' });
      const failOpIds = new Set(['off-m1', 'live-fail', 'draft-fail']);
      const transport = {
        ...base,
        async commit(tx, sig) {
          if (failOpIds.has(tx.clientOpId)) {
            return { ok: false, kind: 'validation', message: 'rejected by test', sent: false };
          }
          return base.commit(tx, sig);
        },
      };
      const t0 = Date.now() - 20_000;
      const ac = new AbortController();
      await base.commit({
        storeId: 'default',
        clientOpId: 'seed-op-1',
        preconditions: [],
        ops: [
          { PutNode: { id: 'msg-1', tags: ['message'], body: { seq: 1, author: 'agent:lead', body: 'Seed one', created_at: t0 } } },
          { PutNode: { id: 'msg-2', tags: ['message'], body: { seq: 2, author: 'agent:worker1', body: 'Seed two', created_at: t0 + 1000 } } },
          { PutNode: { id: 'agent:worker1', tags: ['agent'], body: { role: 'worker', status: 'working', model: 'model-alpha', last_heartbeat_ms: Date.now() } } },
        ],
      }, ac.signal);

      const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 10 });
      await state.ready;
      await wait(20);

      const dispatcher = createDispatcher();
      const restoredDrafts = [];
      let acceptDraft = false;
      dispatcher.registerCommand(document.documentElement, {
        id: 'workbench.draft.restore',
        title: 'Restore draft',
        description: 'Restores failed message into host omnibox draft.',
        category: 'Workbench',
        door: 'two-way',
        capabilities: [],
        expose: { omnibox: false, webmcp: 'none' },
        run: (args) => {
          if (!acceptDraft) throw new Error('unhandled');
          restoredDrafts.push(String(args.text ?? ''));
          return { restored: true };
        },
      }, ac.signal);

      const registry = createWidgetRegistry({ state, theme: reactive.signal(theme.resolveTheme()), dispatcher, allowFirstParty: true });
      swarm.registerSwarmWidgets(registry);

      const feedHost = document.createElement('div');
      feedHost.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      const agentsHost = document.createElement('div');
      agentsHost.style.cssText = 'inline-size:420px;block-size:100%;display:flex;';
      stage.append(feedHost, agentsHost);

      const mPet = await registry.mount({ kind: 'swarm.agents_pet', paneId: 'real-pet', root: petSlot, signal: ac.signal, params: {} });
      const mFeed = await registry.mount({ kind: 'swarm.feed', paneId: 'real-feed', root: feedHost, signal: ac.signal, params: { lastReadSeq: 1 } });
      const mAgents = await registry.mount({ kind: 'swarm.agents', paneId: 'real-agents', root: agentsHost, signal: ac.signal, params: {} });
      await wait(50);

      // 1. Outbox-first (SP-1): live send resolves at 0 ms with outcome 'pending' (never fake 'applied'),
      //    then settles to 'failed' in the outbox on permanent server rejection.
      const liveFail = await dispatcher.dispatch('swarm.message.send', { text: 'Will fail', clientOpId: 'live-fail' }, { target: feedHost });
      const failedSendOk = liveFail.ok;
      const failedSendOutcome = liveFail.ok ? liveFail.outcome : 'error';
      for (let i = 0; i < 60; i++) {
        const st = state.outbox.peek().find((e) => e.clientOpId === 'live-fail')?.status;
        if (st && st !== 'queued' && st !== 'inflight') break;
        await wait(5);
      }
      const failedSendSettled = state.outbox.peek().find((e) => e.clientOpId === 'live-fail')?.status ?? 'missing';
      // Clear live-fail via Retry before offline queue test
      await dispatcher.dispatch('swarm.message.retry', { clientOpId: 'live-fail' }, { target: feedHost });
      await wait(40);

      // 2. Offline swarm.message.send resolves immediately with outcome 'pending'; M1 fail never deadlocks M2 or Retry(M1)
      base.setFaults({ offline: true });
      await wait(20);
      const tSend = performance.now();
      const rM1 = await dispatcher.dispatch('swarm.message.send', { text: 'Offline M1', clientOpId: 'off-m1', tags: ['perf'] }, { target: feedHost });
      const offlineElapsedMs = Math.round(performance.now() - tSend);
      await dispatcher.dispatch('swarm.message.send', { text: 'Offline M2', clientOpId: 'off-m2' }, { target: feedHost });
      const offlineOutcome = rM1.ok ? rM1.outcome : 'error';

      base.clearFaults();
      await wait(80);
      const textAfterReconnect = feedHost.textContent || '';
      const findActionBtn = (act) => {
        const el = feedHost.querySelector('[data-action="' + act + '"]');
        return el?.querySelector('button') ?? el;
      };
      const m2DeliveredWhileM1Failed = textAfterReconnect.includes('Offline M2') && Boolean(findActionBtn('retry'));

      // Click actual 1-tap Retry button in DOM -> M1 commits cleanly with 0 deadlock!
      findActionBtn('retry').click();
      await wait(80);
      const qCheck = state.query({ kind: 'nodes', tags: ['message'] }, { signal: ac.signal });
      await wait(20);
      const m1RetryDelivered = qCheck.peek().items.some((n) => n.id === 'msg-off-m1')
        && qCheck.peek().items.some((n) => n.id === 'msg-off-m2');

      // 3. Restore draft under createWidgetRegistry: keeps failed row intact if rejected, restores & clears when accepted
      await dispatcher.dispatch('swarm.message.send', { text: 'Recover my draft', clientOpId: 'draft-fail' }, { target: feedHost }).catch(() => undefined);
      await wait(40);
      findActionBtn('restore-draft').click();
      await wait(40);
      const unhandledRestoreKeptFailed = Boolean(findActionBtn('restore-draft'));
      acceptDraft = true;
      findActionBtn('restore-draft').click();
      await wait(40);
      const handledRestoreText = restoredDrafts[0] ?? '';
      const handledRestoreClearedFailed = !findActionBtn('restore-draft');

      // 4. After self root sends with epoch-ms created_at, a new server message with monotonic seq=3 arriving while hidden is STILL detected unread!
      feedHost.hidden = true;
      await base.commit({
        storeId: 'default',
        clientOpId: 'srv-seq-3',
        preconditions: [],
        ops: [{ PutNode: { id: 'msg-3', tags: ['message'], body: { seq: 3, author: 'agent:worker1', body: 'Fresh server msg seq 3', created_at: Date.now() } } }],
      }, ac.signal);
      await wait(60);
      feedHost.hidden = false;
      await wait(60);
      const unreadDivider = feedHost.querySelector('.imp-feed-unread, [data-unread-divider], [part="unread"]');
      const unreadAfterSelfSendAndSeq4 = unreadDivider ? 1 : 0;

      // 5. Single-owner pushState when host workbench.navigate is registered -> exactly 1 history.pushState call per click (never 2)!
      let pushCount = 0;
      const origPush = window.history.pushState.bind(window.history);
      window.history.pushState = (...pArgs) => { pushCount++; return origPush(...pArgs); };
      const navCalls = [];
      try {
        dispatcher.registerCommand(document.documentElement, {
          id: 'workbench.navigate',
          title: 'Navigate',
          description: 'Navigates to workbench view.',
          category: 'Workbench',
          door: 'read',
          capabilities: [],
          expose: { omnibox: false, webmcp: 'none' },
          run: (args) => {
            navCalls.push(args);
            window.history.pushState({}, '', '/?view=' + encodeURIComponent(String(args.view || 'agents')));
            return { navigated: true };
          },
        }, ac.signal);
        petSlot.querySelector('.swarm-pet-btn, button').click();
        await wait(60);
      } finally {
        window.history.pushState = origPush;
      }
      const singlePushDelta = (navCalls.length === 1 && window.location.search === '?view=agents') ? pushCount : -1;

      mAgents.unmount();
      mFeed.unmount();
      mPet.unmount();
      ac.abort();
      state.dispose();
      stage.replaceChildren();
      petSlot.replaceChildren();
      return {
        offlineOutcome,
        offlineElapsedMs,
        failedSendOk,
        failedSendOutcome,
        failedSendSettled,
        m2DeliveredWhileM1Failed,
        m1RetryDelivered,
        unhandledRestoreKeptFailed,
        handledRestoreText,
        handledRestoreClearedFailed,
        unreadAfterSelfSendAndSeq4,
        singlePushDelta,
        pageErrors: [...window.__w4Errors],
      };
    })()`);

    assert.equal(res.failedSendOk, true, 'outbox-first live swarm.message.send returns durable enqueue');
    assert.equal(res.failedSendOutcome, 'pending', 'outbox-first live swarm.message.send must return outcome:pending, never applied');
    assert.equal(res.failedSendSettled, 'failed', 'permanently rejected live send must settle to failed in outbox');
    assert.equal(res.offlineOutcome, 'pending', 'offline swarm.message.send must resolve immediately with outcome:pending');
    assert.ok(res.offlineElapsedMs < 500, `offline send must not hang (took ${res.offlineElapsedMs}ms)`);
    assert.equal(res.m2DeliveredWhileM1Failed, true, 'M2 must drain on reconnect even when M1 fails permanently');
    assert.equal(res.m1RetryDelivered, true, 'clicking 1-tap Retry on M1 must commit cleanly with 0 deadlock');
    assert.equal(res.unhandledRestoreKeptFailed, true, 'rejected draft restore must keep failed row intact (0 lost draft)');
    assert.equal(res.handledRestoreText, 'Recover my draft');
    assert.equal(res.handledRestoreClearedFailed, true);
    assert.equal(res.unreadAfterSelfSendAndSeq4, 1, 'new server seq=3 after epoch-ms self send must render unread divider');
    assert.equal(res.singlePushDelta, 1, 'pet click with host workbench.navigate must push exactly 1 history entry');
    assert.deepEqual(res.pageErrors, []);
  });

  it('7. Agent Detail page (/?view=agents&agent=<name>): tap/Enter/Space, tasks, pending reviews, live SSE w/ 0 scroll jump, Back, cold load & 0 overflow (task-6315)', async () => {
    await setViewport(cdp!, 443, 862);
    const mobileRes = await cdp!.eval<{
      tapUrl: string;
      modeAfterTap: string;
      rosterHidden: boolean;
      heading: string;
      statusBadge: string;
      metaText: string;
      cwdText: string;
      cwdTitle: string;
      workingIds: string[];
      workingFirstSub: string;
      activityKinds: string[];
      liveTitle: string;
      mentionInserted: string;
      sameRowIdentityAfterSse: boolean;
      updatedTaskSub: string;
      newMsgVisible: boolean;
      scrollBefore: number;
      scrollAfter: number;
      taskTapUrl: string;
      backToDetailUrl: string;
      backBtnUrl: string;
      modeAfterBackBtn: string;
      enterUrl: string;
      browserBackUrl: string;
      spaceUrl: string;
      reviewerPending: string[];
      reviewerActivityKinds: string[];
      idleBadge: string;
      idleEmptyText: string;
      idleToWorkingBadge: string;
      attentionBadge: string;
      attentionBanner: string;
      historicalBadge: string;
      historicalActivityCount: number;
      unknownTitle: string;
      unknownBackMode: string;
      coldLoadModeWhileLoading: boolean;
      coldLoadNoNotFoundFlash: boolean;
      coldLoadReadyHeading: string;
      pageErrors: string[];
    }>(`(async () => {
      window.__w4Errors.length = 0;
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=agents&status=working');

      const now = Date.now();
      const mk = (id, tags, owner, body, updated_at = now - 5000) => ({
        id, version: 1, updated_at, owner, deleted: false, tags, body,
      });
      const extraMsgs = Array.from({ length: 14 }, (_, i) => mk(
        'msg-pad-' + i,
        ['message'],
        'agent:worker1',
        { seq: 10 + i, author: i % 2 === 0 ? 'agent:worker1' : 'worker1', body: 'Progress checkpoint #' + (i + 1) + ' on workspace verification', created_at: now - (60 + i * 30) * 1000 },
        now - (60 + i * 30) * 1000,
      ));
      const nodes = [
        mk('agent:worker1', ['actor', 'agent', 'role:worker'], 'system', {
          name: 'worker1', role: 'worker', model: 'model-pro', host: 'devbox-1',
          status: 'working', online: true, heartbeat_ms: now - 4000,
          active_turn: true, active_tool: 'run_shell_command', active_form: 'Running unit tests',
          workspace_id: 'ws-main', cwd: '/srv/dev/workspaces/ws-main/packages/impromptu',
          last_turn_ms: now - 2000,
        }, now - 4000),
        mk('agent:reviewer', ['actor', 'agent', 'role:reviewer'], 'system', {
          name: 'reviewer', role: 'reviewer', model: 'model-fast',
          status: 'idle', online: true, heartbeat_ms: now - 15000,
        }, now - 15000),
        mk('agent:chat', ['actor', 'agent', 'role:assistant'], 'system', {
          name: 'chat', role: 'assistant', model: 'model-fast',
          status: 'idle', online: true, heartbeat_ms: now - 20000,
        }, now - 20000),
        mk('agent:worker2', ['actor', 'agent', 'role:worker'], 'system', {
          name: 'worker2', role: 'worker', model: 'model-pro',
          status: 'throttled', online: true, heartbeat_ms: now - 8000,
          cooldown_until_ms: now + 95000, last_error: '429 rate limited',
        }, now - 8000),
        mk('task-1', ['task'], 'agent:lead', {
          title: 'Build deep-linkable agent detail page',
          status: 'in_progress', owner: 'worker1', thread_id: 'msg-t1',
          active_form: 'Implementing renderer',
          steps: ['[x] Research', '[~] Implement', '[ ] Verify'],
          updated_at_ms: now - 3000,
        }, now - 3000),
        mk('task-2', ['task'], 'agent:lead', {
          title: 'Wire workbench route param',
          status: 'in_review', owner: 'agent:worker1', thread_id: 'msg-t2',
          reviewers: ['agent:reviewer', 'reviewer'],
          updated_at_ms: now - 12000,
        }, now - 12000),
        mk('task-3', ['task'], 'agent:lead', {
          title: 'Clean up mobile row spacing',
          status: 'done', owner: 'agent:worker1', thread_id: 'msg-t3',
          summary: 'Verified on 390px and 443px',
          updated_at_ms: now - 45000,
        }, now - 45000),
        mk('rev-1', ['review'], 'agent:reviewer', {
          task_id: 'task-3', reviewer: 'agent:reviewer', verdict: 'approve',
          comment: 'Clean diff, all checks green', created_ms: now - 40000,
        }, now - 40000),
        mk('msg-rev-dup', ['message', 'audit'], 'agent:reviewer', {
          seq: 5, author: 'agent:reviewer',
          body: '[task] task-3 review: approve by reviewer (1/1 approvals)',
          created_at: now - 39500,
        }, now - 39500),
        mk('msg-old', ['message'], 'agent:worker-old', {
          seq: 6, author: 'agent:worker-old', body: 'Completed initial bootstrap', created_at: now - 300000,
        }, now - 300000),
        ...extraMsgs,
      ];

      const h = createHarness({ nodes, edges: [], now: () => now, tickMs: 0 });
      const mentions = [];
      const mAc = new AbortController();
      h.dispatcher.registerCommand(document.documentElement, {
        id: 'workbench.omnibox.insert',
        title: 'Insert mention',
        description: 'Insert mention',
        category: 'Workbench',
        door: 'two-way',
        capabilities: [],
        expose: { omnibox: false, webmcp: 'none' },
        run: (args) => { mentions.push(String(args.mention || '')); return { ok: true }; },
      }, mAc.signal);

      const host = document.createElement('div');
      host.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
      stage.append(host);
      const agentsM = await h.mountWidget('swarm.agents', host, {});
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await frames();
      for (let i = 0; i < 40 && !host.querySelector('.swarm-agent-row[data-agent-id="worker1"]'); i++) {
        await wait(25);
      }

      // 1. Single-tap @worker1 row on mobile -> /?view=agents&status=working&agent=worker1
      const w1Row = host.querySelector('.swarm-agent-row[data-agent-id="worker1"]');
      w1Row.click();
      await wait(60);
      await frames();
      const wrap = host.querySelector('.swarm-agents');
      const detail = host.querySelector('.swarm-agent-detail');
      const tapUrl = window.location.search;
      const modeAfterTap = wrap.dataset.mode || '';
      const rosterHidden = getComputedStyle(host.querySelector('.swarm-agents-bar')).display === 'none'
        && getComputedStyle(host.querySelector('.swarm-agents-list')).display === 'none';
      const heading = detail.querySelector('h2')?.textContent || '';
      const statusBadge = detail.querySelector('[data-part="status-badge"]')?.textContent?.trim() || '';
      const metaText = detail.querySelector('[data-part="meta"]')?.textContent?.trim() || '';
      const cwdEl = detail.querySelector('[data-part="cwd"]');
      const cwdText = cwdEl?.textContent?.trim() || '';
      const cwdTitle = cwdEl?.title || '';
      const workingRows = Array.from(detail.querySelectorAll('[data-part="working-list"] > imp-row'));
      const workingIds = workingRows.map((r) => r.dataset.taskId || '');
      const workingFirstSub = workingRows[0]?.subtitle || '';
      const activityRows = Array.from(detail.querySelectorAll('[data-part="activity-list"] > imp-row'));
      const activityKinds = activityRows.map((r) => r.dataset.kind || '');
      const liveTitle = activityRows[0]?.title || '';

      // 2. Message @worker1 action
      detail.querySelector('[data-action="message-agent"]').click();
      await wait(40);
      const mentionInserted = mentions[0] || '';

      // 3. Live SSE/Store update while scrolled down -> in-place DOM reuse & 0 scroll jump
      const firstTaskEl = workingRows[0];
      detail.scrollTop = 180;
      await frames();
      const scrollBefore = detail.scrollTop;
      h.state.patchNodeBody('task-1', {
        active_form: 'Running CDP checks',
        steps: ['[x] Research', '[x] Implement', '[~] Verify'],
      });
      h.state.appendNode(mk('msg-live-new', ['message'], 'agent:worker1', {
        seq: 99, author: 'agent:worker1', body: 'Fresh SSE progress update', created_at: now - 1000,
      }, now - 1000));
      await frames();
      const scrollAfter = detail.scrollTop;
      const sameRowIdentityAfterSse = detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-1"]') === firstTaskEl;
      const updatedTaskSub = firstTaskEl.subtitle || '';
      const newMsgVisible = (detail.querySelector('[data-part="activity-list"]')?.textContent || '').includes('Fresh SSE progress update');

      // 4. Tap active task -> opens thread in Chat; browser Back returns to @worker1 detail
      firstTaskEl.click();
      await wait(60);
      const taskTapUrl = window.location.search;
      window.history.back();
      await wait(80);
      const backToDetailUrl = window.location.search;

      // 5. Tap <- Agents -> returns to roster preserving status=working filter
      detail.querySelector('nav [data-action="back-to-agents"]').click();
      await wait(60);
      await frames();
      const backBtnUrl = window.location.search;
      const modeAfterBackBtn = wrap.dataset.mode || '';

      // 6. Keyboard Enter & Space on mobile list row + browser Back
      const list = host.querySelector('.swarm-agents-list');
      const row2 = host.querySelector('.swarm-agent-row[data-agent-id="worker1"]');
      row2.focus();
      list.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await wait(60);
      const enterUrl = window.location.search;
      window.history.back();
      await wait(80);
      await frames();
      const browserBackUrl = window.location.search;

      const row3 = host.querySelector('.swarm-agent-row[data-agent-id="worker1"]');
      row3.focus();
      list.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
      await wait(60);
      const spaceUrl = window.location.search;

      // 7. Reviewer pending review + deduplicated review verdict
      const goAgent = async (name) => {
        window.history.pushState({}, '', '/?view=agents&agent=' + encodeURIComponent(name));
        window.dispatchEvent(new PopStateEvent('popstate'));
        await wait(50);
        await frames();
      };
      await goAgent('reviewer');
      const reviewerPending = Array.from(detail.querySelectorAll('[data-part="working-list"] > imp-row'))
        .map((r) => (r.dataset.kind || '') + ':' + (r.dataset.taskId || ''));
      const reviewerActivityKinds = Array.from(detail.querySelectorAll('[data-part="activity-list"] > imp-row'))
        .map((r) => r.dataset.kind || '');

      // 8. Idle -> working live transition on @chat
      await goAgent('chat');
      const idleBadge = detail.querySelector('[data-part="status-badge"]')?.textContent?.trim() || '';
      const idleEmptyText = detail.querySelector('[data-part="working-empty"]')?.textContent?.trim() || '';
      h.state.patchNodeBody('agent:chat', { status: 'working', active_turn: true, active_form: 'Drafting reply' });
      await frames();
      const idleToWorkingBadge = detail.querySelector('[data-part="status-badge"]')?.textContent?.trim() || '';
      h.state.patchNodeBody('agent:chat', { status: 'idle', active_turn: false, active_form: '' });

      // 9. Attention, historical-only, and unknown agent states
      await goAgent('worker2');
      const attentionBadge = detail.querySelector('[data-part="status-badge"]')?.textContent?.trim() || '';
      const attentionBanner = detail.querySelector('[data-part="attention-banner"]')?.textContent?.trim() || '';

      await goAgent('worker-old');
      const historicalBadge = detail.querySelector('[data-part="retired-badge"]')?.textContent?.trim() || '';
      const historicalActivityCount = detail.querySelectorAll('[data-part="activity-list"] > imp-row').length;

      await goAgent('ghost');
      const unknownTitle = detail.querySelector('imp-state-card [data-part="title"]')?.textContent?.trim() || '';
      detail.querySelector('imp-state-card [data-action="back-to-agents"]').click();
      await wait(60);
      const unknownBackMode = wrap.dataset.mode || '';

      // 10. Direct cold load of /?view=agents&agent=worker1 (loading -> hydrated, 0 FOUC)
      agentsM.unmount();
      host.replaceChildren();
      window.history.replaceState({}, '', '/?view=agents&agent=worker1');
      const savedNodes = h.state.nodesSig.peek();
      h.state.setNodes([]);
      h.state.setLoading(true);
      const coldM = await h.mountWidget('swarm.agents', host, {});
      const coldWrap = host.querySelector('.swarm-agents');
      const coldDetail = host.querySelector('.swarm-agent-detail');
      const coldLoadModeWhileLoading = coldWrap.dataset.mode === 'detail'
        && getComputedStyle(host.querySelector('.swarm-agents-bar')).display === 'none';
      const coldLoadNoNotFoundFlash = coldDetail.querySelector('imp-state-card').hidden === true;
      h.state.setNodes(savedNodes);
      h.state.setLoading(false);
      await frames();
      const coldLoadReadyHeading = coldDetail.querySelector('h2')?.textContent || '';

      // Keep mounted for the multi-viewport overflow sweep below.
      window.__ad6315 = { h, coldM, mAc, host, goAgent };
      return {
        tapUrl, modeAfterTap, rosterHidden, heading, statusBadge, metaText, cwdText, cwdTitle,
        workingIds, workingFirstSub, activityKinds, liveTitle, mentionInserted,
        sameRowIdentityAfterSse, updatedTaskSub, newMsgVisible, scrollBefore, scrollAfter,
        taskTapUrl, backToDetailUrl, backBtnUrl, modeAfterBackBtn, enterUrl, browserBackUrl, spaceUrl,
        reviewerPending, reviewerActivityKinds, idleBadge, idleEmptyText, idleToWorkingBadge,
        attentionBadge, attentionBanner, historicalBadge, historicalActivityCount,
        unknownTitle, unknownBackMode, coldLoadModeWhileLoading, coldLoadNoNotFoundFlash,
        coldLoadReadyHeading, pageErrors: [...window.__w4Errors],
      };
    })()`);

    assert.match(mobileRes.tapUrl, /view=agents/);
    assert.match(mobileRes.tapUrl, /agent=worker1/);
    assert.match(mobileRes.tapUrl, /status=working/);
    assert.equal(mobileRes.modeAfterTap, 'detail');
    assert.equal(mobileRes.rosterHidden, true);
    assert.equal(mobileRes.heading, '@worker1');
    assert.equal(mobileRes.statusBadge, 'Working');
    assert.match(mobileRes.metaText, /worker/);
    assert.match(mobileRes.metaText, /model-pro/);
    assert.match(mobileRes.cwdText, /ws-main/);
    assert.match(mobileRes.cwdTitle, /\/srv\/dev\/workspaces\/ws-main\/packages\/impromptu/);
    assert.deepEqual(mobileRes.workingIds, ['task-1', 'task-2']);
    assert.equal(mobileRes.workingFirstSub, 'Implementing renderer · 1/3 steps');
    assert.equal(mobileRes.activityKinds[0], 'live');
    assert.equal(mobileRes.liveTitle, 'Running run_shell_command');
    assert.ok(mobileRes.activityKinds.includes('completed-task'));
    assert.ok(mobileRes.activityKinds.includes('message'));
    assert.equal(mobileRes.mentionInserted, 'worker1');
    assert.equal(mobileRes.sameRowIdentityAfterSse, true, 'SSE update must reuse keyed <imp-row> in place');
    assert.equal(mobileRes.updatedTaskSub, 'Running CDP checks · 2/3 steps');
    assert.equal(mobileRes.newMsgVisible, true);
    assert.ok(mobileRes.scrollBefore > 0, `expected scrollable detail view, got scrollBefore=${mobileRes.scrollBefore}`);
    assert.equal(mobileRes.scrollAfter, mobileRes.scrollBefore, 'live SSE update must not jump scrollTop');
    assert.match(mobileRes.taskTapUrl, /view=chat/);
    assert.match(mobileRes.taskTapUrl, /thread=msg-t1/);
    assert.doesNotMatch(mobileRes.taskTapUrl, /agent=/);
    assert.match(mobileRes.backToDetailUrl, /agent=worker1/);
    assert.match(mobileRes.backBtnUrl, /view=agents/);
    assert.match(mobileRes.backBtnUrl, /status=working/);
    assert.doesNotMatch(mobileRes.backBtnUrl, /agent=/);
    assert.equal(mobileRes.modeAfterBackBtn, 'roster');
    assert.match(mobileRes.enterUrl, /agent=worker1/);
    assert.match(mobileRes.browserBackUrl, /status=working/);
    assert.doesNotMatch(mobileRes.browserBackUrl, /agent=/);
    assert.match(mobileRes.spaceUrl, /agent=worker1/);
    assert.deepEqual(mobileRes.reviewerPending, ['pending-review:task-2']);
    assert.deepEqual(mobileRes.reviewerActivityKinds, ['review']);
    assert.equal(mobileRes.idleBadge, 'Idle');
    assert.match(mobileRes.idleEmptyText, /Idle/);
    assert.equal(mobileRes.idleToWorkingBadge, 'Working');
    assert.equal(mobileRes.attentionBadge, 'Needs attention');
    assert.ok(mobileRes.attentionBanner.length > 0);
    assert.equal(mobileRes.historicalBadge, 'Historical');
    assert.equal(mobileRes.historicalActivityCount, 1);
    assert.equal(mobileRes.unknownTitle, 'Agent not found');
    assert.equal(mobileRes.unknownBackMode, 'roster');
    assert.equal(mobileRes.coldLoadModeWhileLoading, true, 'cold load must enter detail mode immediately with 0 roster flash');
    assert.equal(mobileRes.coldLoadNoNotFoundFlash, true, 'cold load must not flash Agent not found while hydrating');
    assert.equal(mobileRes.coldLoadReadyHeading, '@worker1');
    assert.deepEqual(mobileRes.pageErrors, []);

    // Multi-viewport 0-overflow + 0 empty-panel sweep across Working, Idle, Attention, Unknown.
    for (const [w, h] of [[390, 844], [443, 862], [851, 488], [1440, 900]] as const) {
      await setViewport(cdp!, w, h);
      const check = await cdp!.eval<{ overflows: string[]; emptyPanels: string[] }>(`(async () => {
        const { host, goAgent } = window.__ad6315;
        const overflows = [];
        const emptyPanels = [];
        for (const name of ['worker1', 'chat', 'worker2', 'ghost']) {
          await goAgent(name);
          const wrap = host.querySelector('.swarm-agents');
          const detail = host.querySelector('.swarm-agent-detail');
          const inner = detail.querySelector('.swarm-agent-detail-inner');
          for (const [lbl, el] of [['doc', document.documentElement], ['wrap', wrap], ['detail', detail], ['inner', inner]]) {
            if (el && el.scrollWidth > el.clientWidth + 1) {
              overflows.push(name + ':' + lbl + ':' + el.scrollWidth + '>' + el.clientWidth);
            }
          }
          for (const panel of detail.querySelectorAll('.swarm-agent-panel')) {
            if (!panel.hidden && getComputedStyle(panel).display !== 'none' && panel.children.length === 0) {
              emptyPanels.push(name + ':' + (panel.dataset.part || 'panel'));
            }
          }
        }
        return { overflows, emptyPanels };
      })()`);
      assert.deepEqual(check.overflows, [], `horizontal overflow at ${w}x${h}`);
      assert.deepEqual(check.emptyPanels, [], `visible empty panel box at ${w}x${h}`);
    }

    // task-512: Swarm Agent Detail sticky Working on -> Recent activity pinning & push-off across 1440/443/375 (incl. iOS reserve-top).
    for (const [w, h, dir, scheme, ios] of [
      [1440, 900, 'ltr', 'dark', false],
      [443, 862, 'ltr', 'light', true],
      [375, 812, 'rtl', 'dark', false],
    ] as const) {
      await setViewport(cdp!, w, h);
      const stCheck = await cdp!.eval<{
        wStuck: string; wBg: string; wBorder: string; wTopDelta: number; wH: number;
        scrollPadTop: number; maskPos: string; maskH: string; maskBg: string;
        aStuck: string; wAfter: string; ov: number;
      }>(`(async () => {
        const { host, goAgent } = window.__ad6315;
        const r = document.documentElement;
        const prevSlot = host.getAttribute('data-slot');
        r.dir = ${JSON.stringify(dir)};
        r.dataset.scheme = ${JSON.stringify(scheme)};
        if (${ios}) {
          host.dataset.slot = 'main';
          r.dataset.impHost = 'ios';
          r.style.setProperty('--imp-reserve-top', '24px');
        }
        try {
          await goAgent('worker1');
          const detail = host.querySelector('.swarm-agent-detail');
          const wSec = detail.querySelector('section[data-section="working-on"]');
          const aSec = detail.querySelector('section[data-section="recent-activity"]');
          const wHead = wSec.querySelector(':scope > .swarm-agent-section-head');
          const aHead = aSec.querySelector(':scope > .swarm-agent-section-head');
          const pad1 = document.createElement('div'); pad1.style.blockSize = '900px'; wSec.append(pad1);
          const pad2 = document.createElement('div'); pad2.style.blockSize = '900px'; aSec.append(pad2);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          detail.scrollTop = Math.max(120, wSec.offsetTop + 140);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const wStuck = wHead.dataset.impStickyStuck || '';
          const wCs = getComputedStyle(wHead);
          const wBg = wCs.backgroundColor;
          const wBorder = wCs.borderBottomWidth;
          const wRect = wHead.getBoundingClientRect();
          const wTopDelta = Math.round(wRect.top - detail.getBoundingClientRect().top);
          const wH = Math.round(wRect.height);
          const scrollPadTop = Number.parseFloat(getComputedStyle(detail).scrollPaddingBlockStart) || 0;
          const mCs = getComputedStyle(wHead, '::before');
          const maskPos = mCs.position;
          const maskH = mCs.height;
          const maskBg = mCs.backgroundColor;
          const ov1 = detail.scrollWidth - detail.clientWidth;
          detail.scrollTop = Math.max(0, aSec.offsetTop + 140);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const aStuck = aHead.dataset.impStickyStuck || '';
          const wAfter = wHead.dataset.impStickyStuck || '';
          const ov = Math.max(ov1, detail.scrollWidth - detail.clientWidth);
          pad1.remove(); pad2.remove();
          return { wStuck, wBg, wBorder, wTopDelta, wH, scrollPadTop, maskPos, maskH, maskBg, aStuck, wAfter, ov };
        } finally {
          r.dir = 'ltr';
          delete r.dataset.impHost;
          r.style.removeProperty('--imp-reserve-top');
          if (prevSlot === null) delete host.dataset.slot; else host.dataset.slot = prevSlot;
        }
      })()`);
      assert.equal(stCheck.wStuck, 'true', `agent detail Working on pins at ${w}x${h}`);
      assert.notEqual(stCheck.wBg, 'rgba(0, 0, 0, 0)', `agent detail sticky opaque bg at ${w}x${h}`);
      assert.notEqual(stCheck.wBorder, '0px', `agent detail stuck divider at ${w}x${h}`);
      assert.ok(Math.abs(stCheck.wTopDelta) <= 2, `agent detail sticky top delta matches canonical PWA at ${w}x${h} (ios=${ios}): got ${stCheck.wTopDelta}`);
      if (ios) {
        assert.ok(stCheck.scrollPadTop >= stCheck.wH, `agent detail scroll-padding-block-start (${stCheck.scrollPadTop}) includes stack (${stCheck.wH})`);
        assert.notEqual(stCheck.maskPos, 'absolute', 'agent detail has no iOS-only reserve mask');
        assert.notEqual(stCheck.maskH, '24px', 'agent detail ignores --imp-reserve-top mask fork');
      }
      assert.equal(stCheck.aStuck, 'true', `agent detail Recent activity pins after push-off at ${w}x${h}`);
      assert.equal(stCheck.wAfter, 'false', `agent detail Working on unsticks after push-off at ${w}x${h}`);
      assert.equal(stCheck.ov, 0, `agent detail 0px overflow at ${w}x${h}`);
    }

    // Desktop 1440x900 unified 2-line roster row click + roving ArrowDown + Enter/Space check & cleanup.
    const desktopRes = await cdp!.eval<{ clickUrl: string; backMode: string; enterUrl: string; spaceUrl: string }>(`(async () => {
      const { h, coldM, mAc, host } = window.__ad6315;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const waitUntil = async (pred, label, ms = 3000) => {
        const end = Date.now() + ms;
        while (!pred()) {
          if (Date.now() >= end) throw new Error('timed out waiting for ' + label + ' (search=' + window.location.search + ')');
          await wait(20);
        }
      };
      window.history.pushState({}, '', '/?view=agents');
      window.dispatchEvent(new PopStateEvent('popstate'));
      await wait(60);
      await frames();
      const list = host.querySelector('imp-list.swarm-agents-list');
      const w1Row = list.querySelector('.swarm-agent-row[data-agent-id="worker1"]');
      w1Row.click();
      await wait(60);
      const clickUrl = window.location.search;
      host.querySelector('.swarm-agent-detail nav [data-action="back-to-agents"]').click();
      await wait(60);
      await frames();
      const backMode = host.querySelector('.swarm-agents').dataset.mode || '';
      // Roving focus in <imp-list>: move from @worker1 down twice to @reviewer/@chat and press Enter.
      const activeRow = list.querySelector('.swarm-agent-row[tabindex="0"]') || w1Row;
      activeRow.focus();
      activeRow.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await frames();
      const midRow = list.querySelector('.swarm-agent-row[tabindex="0"]') || activeRow;
      midRow.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await frames();
      const revRow = list.querySelector('.swarm-agent-row[tabindex="0"]') || midRow;
      revRow.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await waitUntil(() => window.location.search.includes('agent='), 'Enter agent navigation');
      const enterUrl = window.location.search;
      window.history.back();
      await waitUntil(
        () => window.location.search === '?view=agents' && host.querySelector('.swarm-agents')?.dataset.mode === 'roster',
        'history.back() to roster',
      );
      await frames();
      const spaceRow = list.querySelector('.swarm-agent-row[tabindex="0"]') || revRow;
      spaceRow.focus();
      spaceRow.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
      await waitUntil(() => window.location.search.includes('agent='), 'Space agent navigation');
      const spaceUrl = window.location.search;
      coldM.unmount();
      mAc.abort();
      h.destroy();
      delete window.__ad6315;
      document.getElementById('stage').replaceChildren();
      return { clickUrl, backMode, enterUrl, spaceUrl };
    })()`);
    assert.match(desktopRes.clickUrl, /agent=worker1/);
    assert.equal(desktopRes.backMode, 'roster');
    assert.match(desktopRes.enterUrl, /agent=(?:reviewer|chat)/);
    assert.match(desktopRes.spaceUrl, /agent=(?:reviewer|chat)/);
  });

  it('7. task-6320: renders viewer username (jdoe / JD) on legacy & new human messages, preserves multi-user alice / AL, zero human/HU labels at 443x862', async () => {
    assert.ok(cdp && server);
    await setViewport(cdp, 443, 862);
    const res = await cdp.eval<{
      feedAuthors: Array<{ id: string; author: string; initials: string; self: string }>;
      threadAuthors: Array<{ id: string; author: string; initials: string; self: string }>;
      committedAuthor: string;
    }>(`(async () => {
      window.__w4Errors.length = 0;
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');
      const busMod = await import('/plugin-assets/swarm/${SWARM_HASH}/bus.js');
      const graphMod = await import('/plugin-assets/swarm/${SWARM_HASH}/graph.js');

      const now = Date.now();
      const nodes = [
        {
          id: 'msg-legacy-bare',
          tags: ['message'],
          owner: 'human:owner',
          body: { body: 'Can we have users username instead of human?', author: 'human', created_at: now - 900_000 },
          version: 1, created_at: now - 900_000, updated_at: now - 900_000, deleted: false,
        },
        {
          id: 'msg-lead-reply',
          tags: ['message'],
          owner: 'agent:lead',
          body: { body: 'On it — showing @jdoe and JD initials now.', author: 'agent:lead', created_at: now - 840_000, thread_id: 'msg-legacy-bare', reply_to: 'msg-legacy-bare' },
          version: 1, created_at: now - 840_000, updated_at: now - 840_000, deleted: false,
        },
        {
          id: 'msg-legacy-owner',
          tags: ['message'],
          owner: 'human:owner',
          body: { body: 'Legacy owner-only message', created_at: now - 480_000 },
          version: 1, created_at: now - 480_000, updated_at: now - 480_000, deleted: false,
        },
        {
          id: 'msg-multi-alice',
          tags: ['message'],
          owner: 'human:alice',
          body: { body: 'Hello from a second user', author: 'human:alice', created_at: now - 60_000 },
          version: 1, created_at: now - 60_000, updated_at: now - 60_000, deleted: false,
        },
      ];
      const edges = [
        { src: 'msg-lead-reply', dst: 'node:msg-legacy-bare', kind: 'reply_to', created_at: now - 840_000 },
      ];
      const h = createHarness({ nodes, edges, now: () => now, tickMs: 0 });
      const feedHost = document.createElement('div');
      feedHost.style.cssText = 'block-size:780px;inline-size:420px;display:grid;background:var(--imp-surface-1);';
      stage.append(feedHost);

      const mAc = new AbortController();
      const feedM = await h.mountWidget('swarm.feed', feedHost, { view: 'chat', selfId: 'jdoe' });
      const bus = busMod.acquireSwarmBus(document, mAc.signal);

      // Send a brand-new message via enqueueSwarmMessage (same path as omnibox swarm.message.send).
      await busMod.enqueueSwarmMessage(h.state, bus, {
        id: 'msg-new-jdoe',
        text: 'Fresh message sent as jdoe',
        author: graphMod.formatHumanPrincipal(undefined, 'jdoe'),
        createdAt: now - 5_000,
        clientOpId: 'op-cdp-6320-1',
      });

      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await wait(120);
      await frames();

      const extractAuthors = (root) => Array.from(root.querySelectorAll('article[data-message-id]')).map((art) => {
        const im = art.querySelector('imp-message');
        const author = (im?.querySelector('.imp-message-author')?.textContent || '').trim();
        const initials = (im?.querySelector('.imp-avatar-initials')?.textContent || '').trim();
        return {
          id: art.dataset.messageId || '',
          author,
          initials,
          self: im?.hasAttribute('self') ? 'true' : 'false',
        };
      });
      const feedAuthors = extractAuthors(feedHost);

      // Also mount the thread drawer on msg-legacy-bare and verify author + initials inside thread view.
      const threadHost = document.createElement('div');
      threadHost.style.cssText = 'block-size:420px;inline-size:420px;display:grid;background:var(--imp-surface-1);';
      stage.append(threadHost);
      const threadM = await h.mountWidget('swarm.thread', threadHost, { view: 'chat', thread: 'msg-legacy-bare', selfId: 'jdoe' });
      await wait(100);
      await frames();
      const threadAuthors = extractAuthors(threadHost);

      const committedNode = h.state.nodesSig.peek().find((n) => n.id === 'msg-new-jdoe');
      const committedAuthor = String(committedNode?.body?.author || '');

      window.__cleanup6320 = () => {
        threadM.unmount();
        feedM.unmount();
        mAc.abort();
        h.destroy();
        stage.replaceChildren();
        delete window.__cleanup6320;
      };
      return { feedAuthors, threadAuthors, committedAuthor };
    })()`);

    const shotPath = process.env['IMP_SCREENSHOT_6320'];
    if (shotPath) {
      await cdp.eval(`(() => { const th = document.querySelectorAll('#stage > div')[1]; if (th) th.remove(); })()`);
      const png = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      const { writeFileSync } = await import('node:fs');
      writeFileSync(shotPath, Buffer.from(png.data, 'base64'));
    }
    await cdp.eval(`window.__cleanup6320?.()`);

    assert.equal(res.committedAuthor, 'human:jdoe');
    const feedMap = new Map(res.feedAuthors.map((r) => [r.id, r]));
    assert.equal(feedMap.get('msg-legacy-bare')?.author, 'jdoe');
    assert.equal(feedMap.get('msg-legacy-bare')?.initials, 'JD');
    assert.equal(feedMap.get('msg-legacy-owner')?.author, 'jdoe');
    assert.equal(feedMap.get('msg-legacy-owner')?.initials, 'JD');
    assert.equal(feedMap.get('msg-multi-alice')?.author, 'alice');
    assert.equal(feedMap.get('msg-multi-alice')?.initials, 'AL');
    assert.equal(feedMap.get('msg-new-jdoe')?.author, 'jdoe');
    assert.equal(feedMap.get('msg-new-jdoe')?.initials, 'JD');
    for (const r of [...res.feedAuthors, ...res.threadAuthors]) {
      assert.notEqual(r.author.toLowerCase(), 'human', `unexpected literal human author on ${r.id}`);
      assert.notEqual(r.initials.toUpperCase(), 'HU', `unexpected HU initials on ${r.id}`);
    }
    const threadMap = new Map(res.threadAuthors.map((r) => [r.id, r]));
    assert.equal(threadMap.get('msg-legacy-bare')?.author, 'jdoe');
    assert.equal(threadMap.get('msg-legacy-bare')?.initials, 'JD');
    assert.equal(threadMap.get('msg-lead-reply')?.author, 'lead');
    assert.equal(threadMap.get('msg-lead-reply')?.initials, 'LE');
  });

  it('8. task-6324: hides redundant in-page <- Agents nav row on mobile (443x511 & 443x862), reclaims >=44px top space, preserves desktop (1440x900) <- Agents', async () => {
    assert.ok(cdp && server);
    const measureAt = async (w: number, h: number) => {
      await setViewport(cdp!, w, h);
      return await cdp!.eval<{
        navDisplay: string;
        navHeight: number;
        headOffsetFromAgentsTop: number;
        agentsPadTop: number;
        overflowX: number;
        backClickedUrl: string;
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=agents&agent=lead');
        const now = Date.now();
        const nodes = [
          {
            id: 'agent:lead', tags: ['actor', 'agent'], owner: 'agent:lead',
            body: { id: 'lead', name: 'lead', role: 'lead', status: 'working', online: true, heartbeat_ms: now - 5_000, model: 'gemini-pro', cwd: '/repo/impromptu' },
            version: 1, created_at: now - 10_000, updated_at: now - 5_000, deleted: false,
          },
          {
            id: 'task-999', tags: ['task'], owner: 'agent:lead',
            body: { title: 'Ship mobile detail density polish', status: 'in_progress', owner: 'lead', active_form: 'Verifying 443x511 layout', updated_at_ms: now - 3_000 },
            version: 1, created_at: now - 8_000, updated_at: now - 3_000, deleted: false,
          },
        ];
        const h = createHarness({ nodes, edges: [], now: () => now, tickMs: 0 });
        const host = document.createElement('div');
        host.style.cssText = 'block-size:${h}px;inline-size:${w}px;display:grid;background:var(--imp-surface-2);';
        stage.append(host);
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents', agent: 'lead' });
        await new Promise((r) => setTimeout(r, 40));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        const agents = host.querySelector('.swarm-agents');
        const detail = host.querySelector('.swarm-agent-detail');
        const nav = detail.querySelector(':scope > imp-stack > nav');
        const head = detail.querySelector('header');
        const navDisplay = getComputedStyle(nav).display;
        const navHeight = Math.round(nav.getBoundingClientRect().height);
        const agentsRect = agents.getBoundingClientRect();
        const headRect = head.getBoundingClientRect();
        const headOffsetFromAgentsTop = Math.round(headRect.top - agentsRect.top);
        const agentsPadTop = Math.round(parseFloat(getComputedStyle(agents).paddingTop) || 0);
        const overflowX = Math.max(0, Math.round(detail.scrollWidth - detail.clientWidth));

        let backClickedUrl = '';
        if (navDisplay !== 'none') {
          nav.querySelector('[data-action="back-to-agents"]').click();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          backClickedUrl = window.location.search;
        }
        m.unmount();
        h.destroy();
        stage.replaceChildren();
        return { navDisplay, navHeight, headOffsetFromAgentsTop, agentsPadTop, overflowX, backClickedUrl };
      })()`);
    };

    const m511 = await measureAt(443, 511);
    const m862 = await measureAt(443, 862);
    const desktop = await measureAt(1440, 900);

    for (const [label, m] of [['443x511', m511], ['443x862', m862]] as const) {
      assert.equal(m.navDisplay, 'none', `${label}: in-page <- Agents nav must be display:none`);
      assert.equal(m.navHeight, 0, `${label}: in-page <- Agents nav height must be 0`);
      assert.ok(m.agentsPadTop <= 10, `${label}: tightened mobile detail top padding (${m.agentsPadTop}px <= 10px)`);
      assert.ok(m.headOffsetFromAgentsTop <= 12, `${label}: @lead header must sit crisply near top (${m.headOffsetFromAgentsTop}px <= 12px)`);
      assert.equal(m.overflowX, 0, `${label}: zero horizontal overflow`);
      assert.ok(
        desktop.headOffsetFromAgentsTop - m.headOffsetFromAgentsTop >= 44,
        `${label}: must reclaim >=44px vertical space vs desktop (desktop=${desktop.headOffsetFromAgentsTop}px, mobile=${m.headOffsetFromAgentsTop}px)`,
      );
    }

    assert.notEqual(desktop.navDisplay, 'none', 'desktop 1440x900 keeps <- Agents nav visible');
    assert.ok(desktop.navHeight >= 28, `desktop <- Agents nav height >= 28px (got ${desktop.navHeight})`);
    assert.equal(desktop.backClickedUrl, '?view=agents', 'desktop <- Agents click navigates cleanly to ?view=agents');
  });
  it('task-6344: renders live pre-LLM agent activity inline left of thread icon with handoff, +N shrink, TTL clear & 0px CLS/overflow across 4 viewports', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    await setViewport(session, 851, 785, false);

    // 1. Full lifecycle + DOM-identity (zero flicker) + TTL auto-expiry + stale heartbeat + offline suppression.
    const lifecycle = await session.eval<{
      noAgentsVisible: boolean;
      offlineVisible: boolean;
      preLlm: {
        text: string;
        title: string;
        ariaLabel: string;
        role: string;
        ariaLive: string;
        phase: string;
        opacity: string;
        fontVariantNumeric: string;
        hidden: boolean;
        display: string;
        sameArticle: boolean;
      };
      dedupedTurnStart: string;
      overlap: { text: string; title: string; ariaLabel: string; sameArticle: boolean };
      handoff: string;
      fourAgents: { text: string; title: string; ariaLabel: string };
      shrink3: string;
      shrink2: string;
      shrink1: string;
      reviewing: string;
      cleared: { hidden: boolean; display: string; text: string; hasActivity: boolean; sameArticle: boolean };
      staleCleared: boolean;
      ttlBefore: string;
      ttlAfterHidden: boolean;
      ttlAfterDisplay: string;
    }>(`(async () => {
      window.__w4Errors.length = 0;
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat');
      const base = Date.now();
      let clock = base;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const settle = async () => { await wait(30); await frames(); };

      const msg1 = {
        id: 'msg-live-1',
        tags: ['message'],
        owner: 'human:jdoe',
        body: { body: 'Please investigate the feed status indicator @lead', author: 'human:jdoe', created_at: base - 5_000, seq: 1 },
        version: 1, created_at: base - 5_000, updated_at: base - 5_000, deleted: false,
      };
      const task1 = {
        id: 'task-live-1',
        tags: ['task'],
        owner: 'agent:lead',
        body: { title: 'Investigate feed status', thread_id: 'msg-live-1', status: 'in_progress' },
        version: 1, created_at: base - 4_000, updated_at: base - 4_000, deleted: false,
      };
      const mkAgent = (id, role, extra = {}) => ({
        id: 'agent:' + id,
        tags: ['actor', 'agent', 'role:' + role],
        owner: 'agent:' + id,
        body: { id, name: id, role, heartbeat_ms: clock - 500, meta: {}, ...extra },
        version: 1, created_at: base - 10_000, updated_at: clock - 500, deleted: false,
      });
      const mkWake = (target, wakes) => ({
        id: 'state:store:swarm.attention.wake.' + target.replace(/[^a-zA-Z0-9_]/g, '_'),
        tags: ['state', 'swarm_wake'],
        owner: 'system',
        body: { target, wakes },
        version: 1, created_at: clock, updated_at: clock, deleted: false,
      });

      const h = createHarness({
        nodes: [msg1],
        edges: [],
        now: () => clock,
        staleAfterMs: 120_000,
        pendingWakeTtlMs: 30_000,
        tickMs: 0,
      });
      const host = document.createElement('div');
      host.style.cssText = 'block-size:785px;inline-size:851px;display:grid;background:var(--imp-surface-2);';
      stage.append(host);
      const m = await h.mountWidget('swarm.feed', host, { view: 'chat', selfId: 'jdoe' });
      await settle();

      const art0 = host.querySelector('article[data-message-id="msg-live-1"]');
      const readSlot = () => {
        const art = host.querySelector('article[data-message-id="msg-live-1"]');
        const actions = art?.querySelector('.swarm-entry-actions');
        const slot = art?.querySelector('.swarm-entry-status');
        return {
          art,
          actions,
          slot,
          text: slot?.textContent ?? '',
          hidden: slot ? slot.hidden : true,
          display: slot ? getComputedStyle(slot).display : 'none',
          opacity: actions ? getComputedStyle(actions).opacity : '0',
        };
      };

      // 0 agents online + wake node -> no bogus status.
      const leadWake = mkWake('agent:lead', [{ node_id: 'msg-live-1', source_seq: 10, at_ms: clock - 50 }]);
      h.state.setNodes([msg1, leadWake]);
      await settle();
      const noAgentsVisible = !readSlot().hidden;

      // Offline lead + wake node -> no bogus status.
      h.state.setNodes([msg1, mkAgent('lead', 'lead', { offline: true }), leadWake]);
      await settle();
      const offlineVisible = !readSlot().hidden;

      // Online lead + pre-LLM wake (no turn.start, no hover!) -> @lead looking… immediately visible.
      h.state.setNodes([msg1, mkAgent('lead', 'lead'), leadWake]);
      await wait(220); // allow opacity transition to settle
      await frames();
      const sPre = readSlot();
      const preLlm = {
        text: sPre.text,
        title: sPre.slot?.getAttribute('title') ?? '',
        ariaLabel: sPre.slot?.getAttribute('aria-label') ?? '',
        role: sPre.slot?.getAttribute('role') ?? '',
        ariaLive: sPre.slot?.getAttribute('aria-live') ?? '',
        phase: sPre.slot?.dataset.phase ?? '',
        opacity: sPre.opacity,
        fontVariantNumeric: sPre.slot ? getComputedStyle(sPre.slot).fontVariantNumeric : '',
        hidden: sPre.hidden,
        display: sPre.display,
        sameArticle: sPre.art === art0,
      };

      // turn.start on lead deduplicates with pending wake.
      const leadLooking = mkAgent('lead', 'lead', {
        meta: { active_turn: true, active_phase: 'looking', active_thread: 'msg-live-1', active_wake_seq: 10, active_turn_started_ms: clock },
      });
      h.state.setNodes([msg1, leadLooking, leadWake]);
      await settle();
      const dedupedTurnStart = readSlot().text;

      // worker1 starts working on linked task-live-1 while lead briefly overlaps.
      clock += 200;
      const leadWorking = mkAgent('lead', 'lead', {
        meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-live-1', active_wake_seq: 10, active_turn_started_ms: clock - 200 },
      });
      const w1 = mkAgent('worker1', 'worker', {
        meta: { active_turn: true, active_phase: 'working', active_node: 'task-live-1', active_turn_started_ms: clock },
      });
      h.state.setNodes([msg1, task1, leadWorking, w1, leadWake]);
      await settle();
      const sOv = readSlot();
      const overlap = {
        text: sOv.text,
        title: sOv.slot?.getAttribute('title') ?? '',
        ariaLabel: sOv.slot?.getAttribute('aria-label') ?? '',
        sameArticle: sOv.art === art0,
      };

      // Lead ends turn silently -> replaced by @worker1 working…
      const leadDone = mkAgent('lead', 'lead', {
        meta: { active_turn: false, consumed_wake_seq: 10, last_turn_done_ms: clock },
      });
      h.state.setNodes([msg1, task1, leadDone, w1, leadWake]);
      await settle();
      const handoff = readSlot().text;

      // 4 concurrent agents joining after worker1 -> sticky first-in keeps @worker1 +3 working… with all 4 in title & aria-label.
      clock += 150;
      const w2 = mkAgent('worker2', 'worker', {
        meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-live-1', active_turn_started_ms: clock - 100 },
      });
      const w3 = mkAgent('worker3', 'worker', {
        meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-live-1', active_turn_started_ms: clock - 50 },
      });
      const rev = mkAgent('reviewer', 'reviewer', {
        meta: { active_turn: true, active_phase: 'reviewing', active_thread: 'msg-live-1', active_turn_started_ms: clock },
      });
      h.state.setNodes([msg1, task1, leadDone, w1, w2, w3, rev, leadWake]);
      await settle();
      const s4 = readSlot();
      const fourAgents = {
        text: s4.text,
        title: s4.slot?.getAttribute('title') ?? '',
        ariaLabel: s4.slot?.getAttribute('aria-label') ?? '',
      };

      // Shrink +3 -> +2 -> +1 -> @worker2 working… -> @reviewer reviewing… -> cleared.
      h.state.setNodes([msg1, task1, leadDone, w1, w2, w3, leadWake]);
      await settle();
      const shrink3 = readSlot().text;

      h.state.setNodes([msg1, task1, leadDone, w1, w2, leadWake]);
      await settle();
      const shrink2 = readSlot().text;

      h.state.setNodes([msg1, task1, leadDone, w2, leadWake]);
      await settle();
      const shrink1 = readSlot().text;

      h.state.setNodes([msg1, task1, leadDone, rev, leadWake]);
      await settle();
      const reviewing = readSlot().text;

      const revDone = mkAgent('reviewer', 'reviewer', { meta: { active_turn: false, last_turn_done_ms: clock } });
      h.state.setNodes([msg1, task1, leadDone, revDone, leadWake]);
      await settle();
      const sClr = readSlot();
      const cleared = {
        hidden: sClr.hidden,
        display: sClr.display,
        text: sClr.text,
        hasActivity: sClr.art?.dataset.hasActivity === 'true',
        sameArticle: sClr.art === art0,
      };

      // Stale heartbeat (> 120s) clears active turn.
      const staleW = mkAgent('worker1', 'worker', {
        heartbeat_ms: clock - 125_000,
        meta: { active_turn: true, active_phase: 'working', active_thread: 'msg-live-1', active_turn_started_ms: clock - 125_000 },
      });
      h.state.setNodes([msg1, leadDone, staleW]);
      await settle();
      const staleCleared = readSlot().hidden;

      m.unmount();
      h.destroy();

      // Bounded pending-wake TTL auto-expiry with real Date.now() and ZERO new Store events.
      const tNow = Date.now();
      const hTtl = createHarness({
        nodes: [
          msg1,
          { ...mkAgent('lead', 'lead'), body: { id: 'lead', name: 'lead', role: 'lead', heartbeat_ms: tNow, meta: {} } },
          mkWake('agent:lead', [{ node_id: 'msg-live-1', source_seq: 99, at_ms: tNow }]),
        ],
        edges: [],
        pendingWakeTtlMs: 140,
        tickMs: 0,
      });
      const mTtl = await hTtl.mountWidget('swarm.feed', host, { view: 'chat', selfId: 'jdoe' });
      await settle();
      const ttlBefore = readSlot().text;
      await wait(240);
      await frames();
      const sTtlAfter = readSlot();
      mTtl.unmount();
      hTtl.destroy();
      stage.replaceChildren();

      return {
        noAgentsVisible,
        offlineVisible,
        preLlm,
        dedupedTurnStart,
        overlap,
        handoff,
        fourAgents,
        shrink3,
        shrink2,
        shrink1,
        reviewing,
        cleared,
        staleCleared,
        ttlBefore,
        ttlAfterHidden: sTtlAfter.hidden,
        ttlAfterDisplay: sTtlAfter.display,
      };
    })()`);

    assert.equal(lifecycle.noAgentsVisible, false, '0 online agents must not show status');
    assert.equal(lifecycle.offlineVisible, false, 'offline agent must not show status');
    assert.equal(lifecycle.preLlm.hidden, false);
    assert.notEqual(lifecycle.preLlm.display, 'none');
    assert.equal(lifecycle.preLlm.text, '@lead looking\u2026');
    assert.equal(lifecycle.preLlm.phase, 'looking');
    assert.equal(lifecycle.preLlm.role, 'status');
    assert.equal(lifecycle.preLlm.ariaLive, 'polite');
    assert.equal(lifecycle.preLlm.opacity, '1', 'active status must be visible without hover');
    assert.match(lifecycle.preLlm.fontVariantNumeric, /tabular-nums/);
    assert.doesNotMatch(lifecycle.preLlm.text, /agent:|seq=|node-/);
    assert.equal(lifecycle.preLlm.sameArticle, true, 'pre-LLM status must update in place without replacing article');
    assert.equal(lifecycle.dedupedTurnStart, '@lead looking\u2026');
    assert.equal(lifecycle.overlap.text, '@lead +1 working\u2026');
    assert.equal(lifecycle.overlap.title, '@lead, @worker1 working\u2026');
    assert.equal(lifecycle.overlap.ariaLabel, '@lead, @worker1 working\u2026');
    assert.equal(lifecycle.overlap.sameArticle, true, 'handoff overlap must not recreate article');
    assert.equal(lifecycle.handoff, '@worker1 working\u2026');
    assert.equal(lifecycle.fourAgents.text, '@worker1 +3 working\u2026');
    assert.equal(lifecycle.fourAgents.title, '@worker1, @worker2, @worker3, @reviewer working\u2026');
    assert.equal(lifecycle.fourAgents.ariaLabel, '@worker1, @worker2, @worker3, @reviewer working\u2026');
    assert.equal(lifecycle.shrink3, '@worker1 +2 working\u2026');
    assert.equal(lifecycle.shrink2, '@worker1 +1 working\u2026');
    assert.equal(lifecycle.shrink1, '@worker2 working\u2026');
    assert.equal(lifecycle.reviewing, '@reviewer reviewing\u2026');
    assert.equal(lifecycle.cleared.hidden, true);
    assert.equal(lifecycle.cleared.display, 'none', 'hidden status slot must collapse to display:none');
    assert.equal(lifecycle.cleared.text, '');
    assert.equal(lifecycle.cleared.hasActivity, false);
    assert.equal(lifecycle.cleared.sameArticle, true);
    assert.equal(lifecycle.staleCleared, true, 'stale heartbeat must clear active turn');
    assert.equal(lifecycle.ttlBefore, '@lead looking\u2026');
    assert.equal(lifecycle.ttlAfterHidden, true, 'pending wake must auto-expire without new Store events');
    assert.equal(lifecycle.ttlAfterDisplay, 'none');

    // 2. Geometry, 0px vertical CLS, single-line ellipsis truncation, and 0px horizontal overflow on 4 viewports.
    const viewports = [
      [375, 812, true],
      [851, 488, false],
      [851, 785, false],
      [1440, 900, false],
    ] as const;
    const shotDir = process.env['IMP_SCREENSHOT_6344_DIR'];
    for (const [w, h, mobile] of viewports) {
      await setViewport(session, w, h, mobile);
      const geom = await session.eval<{
        docOverflow: number;
        feedOverflow: number;
        rows: Array<{
          id: string;
          text: string;
          idleH: number;
          activeH: number;
          clearedH: number;
          statusLeft: number;
          statusRight: number;
          statusTop: number;
          statusBottom: number;
          statusHeight: number;
          statusMidY: number;
          timeRight: number;
          btnLeft: number;
          btnTop: number;
          btnBottom: number;
          btnMidY: number;
          entryLeft: number;
          entryOverflow: number;
          whiteSpace: string;
          textOverflow: string;
          truncated: boolean;
          hasReplyAction: boolean;
          hasReplyBar: boolean;
        }>;
      }>(`(async () => {
        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const now = Date.now();
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settle = async () => { await wait(30); await frames(); };
        const longHandle = 'worker-extra-long-ephemeral-subsystem-verifier-0123456789';
        const baseMsgs = [
          {
            id: 'm-look', tags: ['message'], owner: 'human:jdoe',
            body: { body: 'Can you check why the build slowed down?', author: 'human:jdoe', created_at: now - 600_000, seq: 1 },
            version: 1, created_at: now - 600_000, updated_at: now - 600_000, deleted: false,
          },
          {
            id: 'm-multi', tags: ['message'], owner: 'human:alice',
            body: { body: 'Refactor feed row status across desktop and mobile viewports.', author: 'human:alice', created_at: now - 300_000, seq: 2 },
            version: 1, created_at: now - 300_000, updated_at: now - 300_000, deleted: false,
          },
          {
            id: 'm-rev', tags: ['message'], owner: 'human:jdoe',
            body: { body: 'Ready for review on the activity aggregation change.', author: 'human:jdoe', created_at: now - 120_000, seq: 3 },
            version: 1, created_at: now - 120_000, updated_at: now - 120_000, deleted: false,
          },
          {
            id: 'm-long', tags: ['message'], owner: 'human:alice',
            body: { body: 'Verify ellipsis truncation on an unusually long worker handle.', author: 'human:alice', created_at: now - 30_000, seq: 4 },
            version: 1, created_at: now - 30_000, updated_at: now - 30_000, deleted: false,
          },
        ];
        const mkA = (id, role, meta) => ({
          id: 'agent:' + id, tags: ['actor', 'agent', 'role:' + role], owner: 'agent:' + id,
          body: { id, name: id, role, heartbeat_ms: now - 500, meta },
          version: 1, created_at: now - 10_000, updated_at: now - 500, deleted: false,
        });
        const replyNodes = [
          {
            id: 'm-rev-r1', tags: ['message'], owner: 'agent:worker1',
            body: { body: 'Uploaded draft CL for review.', author: 'agent:worker1', parent_id: 'm-rev', created_at: now - 90_000, seq: 5 },
            version: 1, created_at: now - 90_000, updated_at: now - 90_000, deleted: false,
          },
        ];
        const idleNodes = [...baseMsgs, ...replyNodes];
        const activeNodes = [
          ...idleNodes,
          mkA('lead', 'lead', { active_turn: true, active_phase: 'looking', active_thread: 'm-look', active_turn_started_ms: now - 100 }),
          mkA('worker1', 'worker', { active_turn: true, active_phase: 'working', active_thread: 'm-multi', active_turn_started_ms: now - 150 }),
          mkA('worker2', 'worker', { active_turn: true, active_phase: 'working', active_thread: 'm-multi', active_turn_started_ms: now - 100 }),
          mkA('worker3', 'worker', { active_turn: true, active_phase: 'working', active_thread: 'm-multi', active_turn_started_ms: now - 50 }),
          mkA('reviewer', 'reviewer', { active_turn: true, active_phase: 'reviewing', active_thread: 'm-rev', active_turn_started_ms: now - 80 }),
          mkA(longHandle, 'worker', { active_turn: true, active_phase: 'working', active_thread: 'm-long', active_turn_started_ms: now - 40 }),
        ];

        const harness = createHarness({ nodes: idleNodes, edges: [], now: () => now, tickMs: 0 });
        const host = document.createElement('div');
        host.style.cssText = 'block-size:${h}px;inline-size:${w}px;display:grid;background:var(--imp-surface-2);';
        stage.append(host);
        const mounted = await harness.mountWidget('swarm.feed', host, { view: 'chat', selfId: 'jdoe' });
        await settle();

        const idleHeights = new Map();
        for (const msg of baseMsgs) {
          const art = host.querySelector('article[data-message-id="' + msg.id + '"]');
          idleHeights.set(msg.id, art.getBoundingClientRect().height);
        }

        harness.state.setNodes(activeNodes);
        await wait(220);
        await frames();

        const feed = host.querySelector('.swarm-feed');
        const docOverflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        const feedOverflow = feed.scrollWidth - feed.clientWidth;
        const activeSnap = baseMsgs.map((msg) => {
          const art = host.querySelector('article[data-message-id="' + msg.id + '"]');
          const slot = art.querySelector('.swarm-entry-status');
          const replyAction = art.querySelector('.swarm-reply-action');
          const replyBar = art.querySelector('.swarm-reply-bar');
          const btn = replyAction || replyBar;
          const timeEl = art.querySelector('.imp-message-time');
          const ar = art.getBoundingClientRect();
          const sr = slot.getBoundingClientRect();
          const br = btn.getBoundingClientRect();
          const tr = timeEl ? timeEl.getBoundingClientRect() : null;
          const cs = getComputedStyle(slot);
          return {
            id: msg.id,
            text: slot.textContent ?? '',
            idleH: idleHeights.get(msg.id),
            activeH: ar.height,
            clearedH: 0,
            statusLeft: sr.left,
            statusRight: sr.right,
            statusTop: sr.top,
            statusBottom: sr.bottom,
            statusHeight: sr.height,
            statusMidY: sr.top + sr.height / 2,
            timeRight: tr ? tr.right : ar.left,
            btnLeft: br.left,
            btnTop: br.top,
            btnBottom: br.bottom,
            btnMidY: br.top + br.height / 2,
            entryLeft: ar.left,
            entryOverflow: art.scrollWidth - art.clientWidth,
            whiteSpace: cs.whiteSpace,
            textOverflow: cs.textOverflow,
            truncated: slot.scrollWidth > slot.clientWidth,
            hasReplyAction: Boolean(replyAction),
            hasReplyBar: Boolean(replyBar),
          };
        });

        // Clear to verify 0px height jump back, then re-apply active briefly if screenshot requested.
        harness.state.setNodes(idleNodes);
        await settle();
        for (const r of activeSnap) {
          const art = host.querySelector('article[data-message-id="' + r.id + '"]');
          r.clearedH = art.getBoundingClientRect().height;
        }
        harness.state.setNodes(activeNodes);
        await wait(220);
        await frames();

        window.__cleanup6344 = () => {
          mounted.unmount();
          harness.destroy();
          stage.replaceChildren();
          delete window.__cleanup6344;
        };
        return { docOverflow, feedOverflow, rows: activeSnap };
      })()`);

      if (shotDir) {
        const { mkdirSync, writeFileSync } = await import('node:fs');
        mkdirSync(shotDir, { recursive: true });
        const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(`${shotDir}/feed_status_${w}x${h}.png`, Buffer.from(png.data, 'base64'));
      }
      await session.eval('window.__cleanup6344?.()');

      const label = `${w}x${h}`;
      assert.ok(geom.docOverflow <= 0, `${label}: doc horizontal overflow ${geom.docOverflow}px`);
      assert.ok(geom.feedOverflow <= 0, `${label}: feed horizontal overflow ${geom.feedOverflow}px`);
      for (const r of geom.rows) {
        assert.ok(r.statusRight <= r.btnLeft + 0.5, `${label} ${r.id}: status.right (${r.statusRight}) > btn.left (${r.btnLeft})`);
        assert.ok(r.statusLeft >= r.entryLeft - 0.5, `${label} ${r.id}: status.left (${r.statusLeft}) < entry.left (${r.entryLeft})`);
        assert.ok(r.statusLeft >= r.timeRight - 0.5, `${label} ${r.id}: status overlaps timestamp (status.left=${r.statusLeft} < time.right=${r.timeRight})`);
        assert.ok(
          r.statusTop >= r.btnTop - 1 && r.statusBottom <= r.btnBottom + 1 && Math.abs(r.statusMidY - r.btnMidY) <= 6,
          `${label} ${r.id}: not same row (status=[${r.statusTop},${r.statusBottom}], btn=[${r.btnTop},${r.btnBottom}])`,
        );
        assert.ok(r.statusHeight > 0 && r.statusHeight <= 28, `${label} ${r.id}: expected single-line height <= 28px, got ${r.statusHeight}`);
        assert.equal(r.whiteSpace, 'nowrap', `${label} ${r.id}: white-space nowrap`);
        assert.equal(r.textOverflow, 'ellipsis', `${label} ${r.id}: text-overflow ellipsis`);
        assert.ok(Math.abs(r.activeH - r.idleH) < 0.5, `${label} ${r.id}: CLS on show (${r.idleH} -> ${r.activeH})`);
        assert.ok(Math.abs(r.clearedH - r.idleH) < 0.5, `${label} ${r.id}: CLS on clear (${r.idleH} -> ${r.clearedH})`);
        assert.ok(r.entryOverflow <= 0, `${label} ${r.id}: entry horizontal overflow ${r.entryOverflow}px`);
        if (r.id === 'm-rev') {
          assert.equal(r.hasReplyAction, false, `${label} m-rev: replied row omits standalone chat-bubble button`);
          assert.equal(r.hasReplyBar, true, `${label} m-rev: replied row keeps reply-count button`);
        } else {
          assert.equal(r.hasReplyAction, true, `${label} ${r.id}: 0-reply row keeps chat-bubble button`);
          assert.equal(r.hasReplyBar, false, `${label} ${r.id}: 0-reply row omits reply-count button`);
        }
        if (r.id === 'm-long') {
          assert.equal(r.truncated, true, `${label}: 55-char handle must truncate with ellipsis`);
        }
      }
    }
  });

  it('task-3: renders per-message live activity in swarm.thread with sticky first-in feed slot, scroll/focus preservation & 0 overflow at 1440x900 and 375x812', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_TASK3_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };

    await setViewport(session, 1440, 900, false);
    const res = await session.eval<{
      rootWake: { feed: string; threadRoot: string };
      rootWorking: { feed: string; threadRoot: string };
      rootCleared: { feed: string; threadRoot: string };
      replyWake: { feed: string; threadRoot: string; old: string; rA: string };
      contention: { feed: string; feedTitle: string; rA: string; rC: string; threadRoot: string };
      followUp: {
        feed: string;
        feedTitle: string;
        rA: string;
        rB: string;
        rBCompact: boolean;
        rC: string;
        old: string;
        threadRoot: string;
        sameReplyAEl: boolean;
        sameFeedRootEl: boolean;
        scrollDelta: number;
        keptFocus: boolean;
        keptDraft: string;
      };
      handoff: { feed: string; rA: string; rB: string; rC: string };
      allCleared: { feed: string; rC: string };
      coalesced: { feed: string; rA: string; rB: string; old: string };
      coalescedCleared: { feed: string; rA: string; rB: string };
      ttlBefore: string;
      ttlAfter: string;
      errors: string[];
    }>(`(async () => {
      window.__w4Errors.length = 0;
      const { createHarness, swarm } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat&thread=t3-root');
      const base = Date.now();
      let clock = base;
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const settle = async () => { await wait(35); await frames(); };

      const mkMsg = (id, author, body, createdAt, seq, parentId = null) => ({
        id,
        tags: ['message'],
        owner: author,
        body: {
          body,
          author,
          created_at: createdAt,
          seq,
          ...(parentId ? { thread_id: 't3-root', reply_to: parentId } : {}),
        },
        version: 1, created_at: createdAt, updated_at: createdAt, deleted: false,
      });
      const mkAgent = (id, role, meta = {}) => ({
        id: 'agent:' + id,
        tags: ['actor', 'agent', 'role:' + role],
        owner: 'agent:' + id,
        body: { id, name: id, role, heartbeat_ms: clock - 200, meta },
        version: 1, created_at: base - 60_000, updated_at: clock - 200, deleted: false,
      });
      const mkWake = (target, wakes) => ({
        id: 'state:store:swarm.attention.wake.' + target.replace(/[^a-zA-Z0-9_]/g, '_'),
        tags: ['state', 'swarm_wake'],
        owner: 'system',
        body: { target, wakes },
        version: 1, created_at: clock, updated_at: clock, deleted: false,
      });

      const rootMsg = mkMsg('t3-root', 'human:jdoe', 'Show live activity in thread view too @lead', base - 900_000, 1);
      const filler = [];
      for (let i = 0; i < 14; i++) {
        filler.push(mkMsg(
          't3-fill-' + i,
          i % 2 === 0 ? 'agent:lead' : 'human:alice',
          'Earlier thread context line ' + i + ' to make the thread stream scrollable.',
          base - 800_000 + i * 20_000,
          2 + i,
          't3-root',
        ));
      }
      const rOld = mkMsg('t3-old', 'agent:lead', 'Earlier unrelated reply.', base - 400_000, 20, 't3-root');
      const rA = mkMsg('t3-ra', 'agent:reviewer', 'Check reply A @lead', base - 60_000, 21, 't3-root');
      // Same non-human author within 5 min -> compact consecutive thread row (human rows always keep author headers).
      const rB = mkMsg('t3-rb', 'agent:reviewer', 'Quick follow-up B @lead', base - 30_000, 22, 't3-root');
      const rC = mkMsg('t3-rc', 'human:alice', 'Also inspect reply C @worker1', base - 10_000, 23, 't3-root');
      const allMsgs = [rootMsg, ...filler, rOld, rA, rB, rC];

      const h = createHarness({
        nodes: [rootMsg, mkAgent('lead', 'lead'), mkAgent('worker1', 'worker')],
        edges: [],
        now: () => clock,
        staleAfterMs: 120_000,
        pendingWakeTtlMs: 30_000,
        tickMs: 0,
      });

      const shell = document.createElement('div');
      shell.style.cssText = 'display:flex;flex-direction:column;inline-size:1440px;block-size:900px;background:var(--imp-surface-2);';
      const chatBox = document.createElement('div');
      chatBox.style.cssText = 'flex:1 1 auto;min-block-size:0;inline-size:100%;';
      const feedSlot = document.createElement('div');
      const threadSlot = document.createElement('div');
      const composer = document.createElement('textarea');
      composer.setAttribute('aria-label', 'Composer');
      composer.style.cssText = 'flex:0 0 40px;';
      shell.append(chatBox, composer);
      stage.append(shell);

      const ac = new AbortController();
      const resp = swarm.attachResponsiveChatStage({
        container: chatBox,
        feedSlot,
        threadSlot,
        signal: ac.signal,
        onRequestCloseThread: () => {},
      });
      resp.sync('t3-root', 1440);

      const fm = await h.mountWidget('swarm.feed', feedSlot, { view: 'chat', thread: 't3-root', selfId: 'jdoe' });
      const tm = await h.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 't3-root', selfId: 'jdoe' });
      await settle();

      const readText = (scope, id) => {
        const slot = scope.querySelector('article[data-message-id="' + id + '"] .swarm-entry-status');
        if (!slot || slot.hidden || getComputedStyle(slot).display === 'none') return '';
        return slot.textContent ?? '';
      };
      const readTitle = (scope, id) =>
        scope.querySelector('article[data-message-id="' + id + '"] .swarm-entry-status')?.getAttribute('title') ?? '';

      // 1. Root-post wake -> looking -> working -> clear on both feed and thread root.
      const wRoot = mkWake('agent:lead', [{ node_id: 't3-root', source_seq: 1, at_ms: clock - 20 }]);
      h.state.setNodes([rootMsg, mkAgent('lead', 'lead'), mkAgent('worker1', 'worker'), wRoot]);
      await settle();
      const rootWake = { feed: readText(feedSlot, 't3-root'), threadRoot: readText(threadSlot, 't3-root') };

      h.state.setNodes([
        rootMsg,
        mkAgent('lead', 'lead', { active_turn: true, active_phase: 'working', active_thread: 't3-root', active_node: 't3-root', active_turn_started_ms: clock, active_since_ms: clock - 20, active_wake_seq: 1 }),
        mkAgent('worker1', 'worker'),
        wRoot,
      ]);
      await settle();
      const rootWorking = { feed: readText(feedSlot, 't3-root'), threadRoot: readText(threadSlot, 't3-root') };

      const leadIdle1 = mkAgent('lead', 'lead', { active_turn: false, consumed_wake_seq: 1, last_turn_done_ms: clock });
      h.state.setNodes([rootMsg, leadIdle1, mkAgent('worker1', 'worker'), wRoot]);
      await settle();
      const rootCleared = { feed: readText(feedSlot, 't3-root'), threadRoot: readText(threadSlot, 't3-root') };

      // 2. Thread replies mounted; reply-a wakes lead at t1.
      clock += 500;
      const t1 = clock;
      const wA = mkWake('agent:lead', [{ node_id: 't3-ra', thread_id: 't3-root', source_seq: 21, at_ms: t1 }]);
      h.state.setNodes([...allMsgs, leadIdle1, mkAgent('worker1', 'worker'), wA]);
      await settle();
      const replyWake = {
        feed: readText(feedSlot, 't3-root'),
        threadRoot: readText(threadSlot, 't3-root'),
        old: readText(threadSlot, 't3-old'),
        rA: readText(threadSlot, 't3-ra'),
      };

      // 3. worker1 starts working on reply-c at t2 > t1 -> feed stays pinned to lead!
      clock += 300;
      const t2 = clock;
      const w1Working = mkAgent('worker1', 'worker', {
        active_turn: true, active_phase: 'working', active_thread: 't3-root', active_node: 't3-rc', active_turn_started_ms: t2, active_since_ms: t2, active_wake_seq: 23,
      });
      h.state.setNodes([...allMsgs, leadIdle1, w1Working, wA]);
      await settle();
      const contention = {
        feed: readText(feedSlot, 't3-root'),
        feedTitle: readTitle(feedSlot, 't3-root'),
        rA: readText(threadSlot, 't3-ra'),
        rC: readText(threadSlot, 't3-rc'),
        threadRoot: readText(threadSlot, 't3-root'),
      };

      // 4. Scroll slightly off bottom, focus composer with draft, then advance lead to working on rA
      //    and add pending wake on compact follow-up rB.
      const threadFeedEl = threadSlot.querySelector('imp-feed');
      const scroller = threadFeedEl?.scrollerElement;
      if (scroller && scroller.scrollHeight > scroller.clientHeight + 40) {
        scroller.scrollTop = Math.max(0, scroller.scrollHeight - scroller.clientHeight - 30);
      }
      await frames();
      const preScroll = scroller ? scroller.scrollTop : 0;
      const preReplyA = threadSlot.querySelector('article[data-message-id="t3-ra"]');
      const preFeedRoot = feedSlot.querySelector('article[data-message-id="t3-root"]');
      composer.value = 'draft reply in progress';
      composer.focus();

      clock += 300;
      const leadWorkingA = mkAgent('lead', 'lead', {
        active_turn: true, active_phase: 'working', active_thread: 't3-root', active_node: 't3-ra',
        active_turn_started_ms: clock, active_since_ms: t1, active_wake_seq: 21, consumed_wake_seq: 1,
      });
      const wAB = mkWake('agent:lead', [
        { node_id: 't3-ra', thread_id: 't3-root', source_seq: 21, at_ms: t1 },
        { node_id: 't3-rb', thread_id: 't3-root', source_seq: 22, at_ms: clock },
      ]);
      h.state.setNodes([...allMsgs, leadWorkingA, w1Working, wAB]);
      await settle();
      const postScroll = scroller ? scroller.scrollTop : 0;
      const followUp = {
        feed: readText(feedSlot, 't3-root'),
        feedTitle: readTitle(feedSlot, 't3-root'),
        rA: readText(threadSlot, 't3-ra'),
        rB: readText(threadSlot, 't3-rb'),
        rBCompact: threadSlot.querySelector('article[data-message-id="t3-rb"]')?.dataset.compact === 'true',
        rC: readText(threadSlot, 't3-rc'),
        old: readText(threadSlot, 't3-old'),
        threadRoot: readText(threadSlot, 't3-root'),
        sameReplyAEl: threadSlot.querySelector('article[data-message-id="t3-ra"]') === preReplyA,
        sameFeedRootEl: feedSlot.querySelector('article[data-message-id="t3-root"]') === preFeedRoot,
        scrollDelta: Math.abs(postScroll - preScroll),
        keptFocus: document.activeElement === composer,
        keptDraft: composer.value,
      };

      // 5. Lead finishes rA + rB -> worker1 advances into primary channel slot.
      clock += 200;
      const leadDone = mkAgent('lead', 'lead', { active_turn: false, consumed_wake_seq: 22, last_turn_done_ms: clock });
      h.state.setNodes([...allMsgs, leadDone, w1Working, wAB]);
      await settle();
      const handoff = {
        feed: readText(feedSlot, 't3-root'),
        rA: readText(threadSlot, 't3-ra'),
        rB: readText(threadSlot, 't3-rb'),
        rC: readText(threadSlot, 't3-rc'),
      };

      // 6. worker1 finishes -> all clear.
      const w1Done = mkAgent('worker1', 'worker', { active_turn: false, consumed_wake_seq: 23, last_turn_done_ms: clock });
      h.state.setNodes([...allMsgs, leadDone, w1Done, wAB]);
      await settle();
      const allCleared = {
        feed: readText(feedSlot, 't3-root'),
        rC: readText(threadSlot, 't3-rc'),
      };

      // 7. Coalesced active_nodes batch shows on both rA and rB, then clears on end.
      clock += 200;
      const leadBatch = mkAgent('lead', 'lead', {
        active_turn: true, active_phase: 'working', active_thread: 't3-root',
        active_node: 't3-ra', active_nodes: ['t3-ra', 't3-rb'],
        active_turn_started_ms: clock, active_since_ms: clock, active_wake_seq: 30, consumed_wake_seq: 22,
      });
      h.state.setNodes([...allMsgs, leadBatch, w1Done]);
      await settle();
      const coalesced = {
        feed: readText(feedSlot, 't3-root'),
        rA: readText(threadSlot, 't3-ra'),
        rB: readText(threadSlot, 't3-rb'),
        old: readText(threadSlot, 't3-old'),
      };
      h.state.setNodes([...allMsgs, mkAgent('lead', 'lead', { active_turn: false, consumed_wake_seq: 30, last_turn_done_ms: clock }), w1Done]);
      await settle();
      const coalescedCleared = {
        feed: readText(feedSlot, 't3-root'),
        rA: readText(threadSlot, 't3-ra'),
        rB: readText(threadSlot, 't3-rb'),
      };

      fm.unmount();
      tm.unmount();
      ac.abort();
      h.destroy();

      // 8. Pending-wake TTL auto-expiry in swarm.thread with zero new Store events.
      const tNow = Date.now();
      const ttlHost = document.createElement('div');
      ttlHost.style.cssText = 'inline-size:360px;block-size:600px;';
      stage.replaceChildren(ttlHost);
      const hTtl = createHarness({
        nodes: [
          rootMsg,
          rA,
          { ...mkAgent('lead', 'lead'), body: { id: 'lead', name: 'lead', role: 'lead', heartbeat_ms: tNow, meta: {} } },
          mkWake('agent:lead', [{ node_id: 't3-ra', thread_id: 't3-root', source_seq: 99, at_ms: tNow }]),
        ],
        edges: [],
        pendingWakeTtlMs: 140,
        tickMs: 0,
      });
      const tmTtl = await hTtl.mountWidget('swarm.thread', ttlHost, { view: 'chat', thread: 't3-root', selfId: 'jdoe' });
      await settle();
      const ttlBefore = readText(ttlHost, 't3-ra');
      await wait(240);
      await frames();
      const ttlAfter = readText(ttlHost, 't3-ra');
      tmTtl.unmount();
      hTtl.destroy();
      stage.replaceChildren();

      return {
        rootWake, rootWorking, rootCleared, replyWake, contention, followUp,
        handoff, allCleared, coalesced, coalescedCleared, ttlBefore, ttlAfter,
        errors: [...window.__w4Errors],
      };
    })()`);

    assert.deepEqual(res.errors, []);
    assert.deepEqual(res.rootWake, { feed: '@lead looking\u2026', threadRoot: '@lead looking\u2026' });
    assert.deepEqual(res.rootWorking, { feed: '@lead working\u2026', threadRoot: '@lead working\u2026' });
    assert.deepEqual(res.rootCleared, { feed: '', threadRoot: '' });
    assert.deepEqual(res.replyWake, { feed: '@lead looking\u2026', threadRoot: '', old: '', rA: '@lead looking\u2026' });
    assert.deepEqual(res.contention, {
      feed: '@lead +1 looking\u2026',
      feedTitle: '@lead, @worker1 looking\u2026',
      rA: '@lead looking\u2026',
      rC: '@worker1 working\u2026',
      threadRoot: '',
    });
    assert.equal(res.followUp.feed, '@lead +1 working\u2026');
    assert.equal(res.followUp.feedTitle, '@lead, @worker1 working\u2026');
    assert.equal(res.followUp.rA, '@lead working\u2026');
    assert.equal(res.followUp.rB, '@lead looking\u2026');
    assert.equal(res.followUp.rBCompact, true, 'follow-up reply must exercise compact thread row');
    assert.equal(res.followUp.rC, '@worker1 working\u2026');
    assert.equal(res.followUp.old, '');
    assert.equal(res.followUp.threadRoot, '');
    assert.equal(res.followUp.sameReplyAEl, true, 'thread row DOM must be preserved on SSE activity update');
    assert.equal(res.followUp.sameFeedRootEl, true, 'feed row DOM must be preserved on SSE activity update');
    assert.ok(res.followUp.scrollDelta <= 1, `thread scroll shifted by ${res.followUp.scrollDelta}px`);
    assert.equal(res.followUp.keptFocus, true, 'composer focus must be preserved');
    assert.equal(res.followUp.keptDraft, 'draft reply in progress');
    assert.deepEqual(res.handoff, { feed: '@worker1 working\u2026', rA: '', rB: '', rC: '@worker1 working\u2026' });
    assert.deepEqual(res.allCleared, { feed: '', rC: '' });
    assert.deepEqual(res.coalesced, { feed: '@lead working\u2026', rA: '@lead working\u2026', rB: '@lead working\u2026', old: '' });
    assert.deepEqual(res.coalescedCleared, { feed: '', rA: '', rB: '' });
    assert.equal(res.ttlBefore, '@lead looking\u2026');
    assert.equal(res.ttlAfter, '');

    // Geometry & overflow check at desktop split (1440x900) and mobile stack (375x812).
    for (const [w, h, mobile] of [[1440, 900, false], [375, 812, true]] as const) {
      await setViewport(session, w, h, mobile);
      const geom = await session.eval<{
        docOverflow: number;
        threadOverflow: number;
        feedOverflow: number;
        rows: Array<{
          id: string;
          compact: boolean;
          text: string;
          width: number;
          height: number;
          left: number;
          right: number;
          entryLeft: number;
          entryRight: number;
          entryOverflow: number;
          timeRight: number | null;
          bodyRight: number | null;
          truncated: boolean;
        }>;
      }>(`(async () => {
        const { createHarness, swarm } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=chat&thread=g-root');
        const now = Date.now();
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const longHandle = 'worker-extra-long-ephemeral-subsystem-verifier-0123456789';
        const mkMsg = (id, author, body, ts, seq, parent = null) => ({
          id, tags: ['message'], owner: author,
          body: { body, author, created_at: ts, seq, ...(parent ? { thread_id: 'g-root', reply_to: parent } : {}) },
          version: 1, created_at: ts, updated_at: ts, deleted: false,
        });
        const mkA = (id, role, meta) => ({
          id: 'agent:' + id, tags: ['actor', 'agent', 'role:' + role], owner: 'agent:' + id,
          body: { id, name: id, role, heartbeat_ms: now - 200, meta },
          version: 1, created_at: now - 60_000, updated_at: now - 200, deleted: false,
        });
        const nodes = [
          mkMsg('g-root', 'human:jdoe', 'Thread activity and sticky first-in channel slot.', now - 600_000, 1),
          mkMsg('g-old', 'agent:lead', 'On it — checking the projection now.', now - 500_000, 2, 'g-root'),
          mkMsg('g-ra', 'agent:reviewer', 'Please also verify full reply rows @lead', now - 120_000, 3, 'g-root'),
          mkMsg('g-rb', 'agent:reviewer', 'And compact follow-up replies with longer prose so wrapping stays tidy @lead', now - 60_000, 4, 'g-root'),
          mkMsg('g-rc', 'human:alice', 'Long worker handle truncation check.', now - 30_000, 5, 'g-root'),
          mkA('lead', 'lead', { active_turn: true, active_phase: 'working', active_thread: 'g-root', active_node: 'g-ra', active_turn_started_ms: now - 1_000, active_since_ms: now - 1_000 }),
          mkA(longHandle, 'worker', { active_turn: true, active_phase: 'working', active_thread: 'g-root', active_node: 'g-rc', active_turn_started_ms: now - 500, active_since_ms: now - 500 }),
          {
            id: 'state:store:swarm.attention.wake.agent_lead',
            tags: ['state', 'swarm_wake'],
            owner: 'system',
            body: { target: 'agent:lead', wakes: [{ node_id: 'g-rb', thread_id: 'g-root', source_seq: 4, at_ms: now - 200 }] },
            version: 1, created_at: now - 200, updated_at: now - 200, deleted: false,
          },
        ];
        const harness = createHarness({ nodes, edges: [], now: () => now, tickMs: 0 });
        const box = document.createElement('div');
        box.style.cssText = 'inline-size:${w}px;block-size:${h}px;background:var(--imp-surface-2);';
        const feedSlot = document.createElement('div');
        const threadSlot = document.createElement('div');
        stage.append(box);
        const ac = new AbortController();
        const resp = swarm.attachResponsiveChatStage({
          container: box, feedSlot, threadSlot, signal: ac.signal, onRequestCloseThread: () => {},
        });
        resp.sync('g-root', ${w});
        const fm = await harness.mountWidget('swarm.feed', feedSlot, { view: 'chat', thread: 'g-root', selfId: 'jdoe' });
        const tm = await harness.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 'g-root', selfId: 'jdoe' });
        await wait(220);
        await frames();

        const threadEl = threadSlot.querySelector('.swarm-thread');
        const feedEl = feedSlot.querySelector('.swarm-feed');
        const rows = ['g-ra', 'g-rb', 'g-rc'].map((id) => {
          const art = threadSlot.querySelector('article[data-message-id="' + id + '"]');
          const slot = art.querySelector('.swarm-entry-status');
          const compact = art.dataset.compact === 'true';
          const timeEl = compact ? null : art.querySelector('.imp-message-time');
          const bodyEl = compact ? art.querySelector(':scope > .swarm-msg-body') : null;
          const ar = art.getBoundingClientRect();
          const sr = slot.getBoundingClientRect();
          return {
            id, compact, text: slot.textContent ?? '',
            width: sr.width, height: sr.height, left: sr.left, right: sr.right,
            entryLeft: ar.left, entryRight: ar.right,
            entryOverflow: art.scrollWidth - art.clientWidth,
            timeRight: timeEl ? timeEl.getBoundingClientRect().right : null,
            bodyRight: bodyEl ? bodyEl.getBoundingClientRect().right : null,
            truncated: slot.scrollWidth > slot.clientWidth,
          };
        });
        window.__cleanupTask3 = () => {
          fm.unmount(); tm.unmount(); ac.abort(); harness.destroy(); stage.replaceChildren();
          delete window.__cleanupTask3;
        };
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          threadOverflow: threadEl.scrollWidth - threadEl.clientWidth,
          feedOverflow: feedEl ? feedEl.scrollWidth - feedEl.clientWidth : 0,
          rows,
        };
      })()`);

      await saveShot(`thread_activity_${w}x${h}`);
      await session.eval('window.__cleanupTask3?.()');

      const label = `${w}x${h}`;
      assert.ok(geom.docOverflow <= 0, `${label}: doc overflow ${geom.docOverflow}px`);
      assert.ok(geom.threadOverflow <= 0, `${label}: thread overflow ${geom.threadOverflow}px`);
      assert.ok(geom.feedOverflow <= 0, `${label}: feed overflow ${geom.feedOverflow}px`);
      for (const r of geom.rows) {
        assert.ok(r.width > 0 && r.height > 0 && r.height <= 28, `${label} ${r.id}: bad box ${r.width}x${r.height}`);
        assert.ok(r.left >= r.entryLeft - 0.5 && r.right <= r.entryRight + 0.5, `${label} ${r.id}: clipped outside entry [${r.left},${r.right}] vs [${r.entryLeft},${r.entryRight}]`);
        assert.ok(r.entryOverflow <= 0, `${label} ${r.id}: entry overflow ${r.entryOverflow}px`);
        if (r.timeRight !== null) {
          assert.ok(r.left >= r.timeRight - 0.5, `${label} ${r.id}: overlaps timestamp (${r.left} < ${r.timeRight})`);
        }
        if (r.bodyRight !== null) {
          assert.ok(r.left >= r.bodyRight - 0.5, `${label} ${r.id}: overlaps compact body (${r.left} < ${r.bodyRight})`);
        }
        if (r.id === 'g-rc') {
          assert.equal(r.truncated, true, `${label}: long handle must truncate with ellipsis`);
        }
      }
    }
  });

  it('9. task-6343: message reactions (touch tap-and-hold vs scroll-cancel, quick bar + picker, inline timestamp chips, toggle/idempotency, live feed+thread sync, custom emoji, reload & 0 overflow)', async () => {
    const shotDir = process.env['RX_SHOT_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const r = await cdp!.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(String(r['data'] ?? ''), 'base64'));
    };
    let touchPid = 400;
    const touch = async (type: 'touchStart' | 'touchMove' | 'touchEnd', x: number, y: number): Promise<void> => {
      if (type === 'touchStart') touchPid += 1;
      const pType = type === 'touchStart' ? 'pointerdown' : type === 'touchMove' ? 'pointermove' : 'pointerup';
      const pid = touchPid;
      await cdp!.eval(`(() => {
        const el = document.elementFromPoint(${Math.round(x)}, ${Math.round(y)}) || document.body;
        el.dispatchEvent(new PointerEvent(${JSON.stringify(pType)}, {
          bubbles: true, cancelable: true, isPrimary: true,
          button: 0, buttons: ${type === 'touchEnd' ? 0 : 1},
          pointerId: ${pid}, pointerType: 'touch',
          clientX: ${Math.round(x)}, clientY: ${Math.round(y)},
        }));
      })()`);
    };
    const wait = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
    const assertInViewport = (rect: { left: number; top: number; right: number; bottom: number; width: number; height: number }, vw: number, vh: number, label: string): void => {
      assert.ok(rect.width > 0 && rect.height > 0, `${label}: non-empty rect ${JSON.stringify(rect)}`);
      assert.ok(rect.left >= -1 && rect.top >= -1 && rect.right <= vw + 1 && rect.bottom <= vh + 1,
        `${label}: clipped outside ${vw}x${vh}: ${JSON.stringify(rect)}`);
    };

    // Mount feed + thread at mobile 375x812 with touch emulation.
    await setViewport(cdp!, 375, 812, true);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

    const setup = await cdp!.eval<{
      m1Pt: { x: number; y: number };
      m1EdgePt: { x: number; y: number };
      linkPt: { x: number; y: number } | null;
      m2Pt: { x: number; y: number };
    }>(`(async () => {
      const { createHarness } = window.__w4;
      window.history.replaceState({}, '', '/');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      stage.style.cssText = 'display:flex;block-size:calc(100dvh - 36px);inline-size:100%;overflow:hidden;background:var(--imp-surface-2);';
      const now = Date.now();
      const png1x1 = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==';
      const nodes = [
        { id: 'rx-m1', version: 1, updated_at: now - 60_000, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 1, author: 'agent:lead', body: 'Ready to ship the new message reactions flow today! See [docs](https://example.com/docs) for notes.', created_at: now - 60_000 } },
        { id: 'rx-m2', version: 1, updated_at: now - 25_000, owner: 'agent:worker2', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:worker2', body: 'Second message for multi-reaction wrapping and viewport edge checks.', created_at: now - 25_000 } },
        { id: 'rx-m1c', version: 1, updated_at: now - 15_000, owner: 'agent:worker2', deleted: false, tags: ['message'], body: { seq: 3, author: 'agent:worker2', body: 'Follow-up compact message in the same author window.', created_at: now - 15_000 } },
        { id: 'rx-r1', version: 1, updated_at: now - 10_000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 4, author: 'agent:worker1', body: 'Thread reply verifying live sync.', created_at: now - 10_000 } },
      ];
      const edges = [
        { src: 'rx-r1', kind: 'reply_to', dst: 'rx-m1', created_at: now - 10_000, created_by: 'agent:worker1', meta: null },
      ];
      const tables = {
        message_reactions: [],
        reaction_catalog: [
          { table: 'reaction_catalog', pk: 'rc:acme:1', version: 1, updated_at: 10, fields: { provider: 'acme', reaction_key: 'custom:acme:shipit', shortcode: ':shipit:', label: 'Ship it', category: 'custom', keywords: 'deploy ship', image_url: png1x1, quick_rank: -1, sort_order: 0, updated_at: 10 } },
          { table: 'reaction_catalog', pk: 'rc:acme:2', version: 1, updated_at: 10, fields: { provider: 'acme', reaction_key: 'custom:acme:unsafe', shortcode: ':unsafe:', label: 'Unsafe', category: 'custom', keywords: 'unsafe', image_url: 'javascript:alert(1)', quick_rank: -1, sort_order: 1, updated_at: 10 } },
        ],
      };
      const h = createHarness({ nodes, edges, tables, selfId: 'jdoe' });
      const fBox = document.createElement('div');
      fBox.id = 'rx-feed-box';
      fBox.style.cssText = 'flex:1 1 auto;min-inline-size:0;display:flex;block-size:100%;';
      const tBox = document.createElement('div');
      tBox.id = 'rx-thread-box';
      tBox.style.cssText = 'flex:0 0 360px;min-inline-size:0;display:none;block-size:100%;';
      stage.append(fBox, tBox);
      const fm = await h.mountWidget('swarm.feed', fBox, { view: 'chat', selfId: 'jdoe' });
      const tm = await h.mountWidget('swarm.thread', tBox, { view: 'chat', selfId: 'jdoe' });
      window.__rxCtx = { h, fm, tm, fBox, tBox, nodes, edges, tables, png1x1, ctxMenuPrevented: 0 };
      fBox.addEventListener('contextmenu', (e) => { if (e.defaultPrevented) window.__rxCtx.ctxMenuPrevented++; }, { capture: false });
      await new Promise((r) => setTimeout(r, 60));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const m1 = fBox.querySelector('article.swarm-entry[data-message-id="rx-m1"]');
      const m2 = fBox.querySelector('article.swarm-entry[data-message-id="rx-m2"]');
      const r1 = m1.getBoundingClientRect();
      const r2 = m2.getBoundingClientRect();
      const link = m1.querySelector('a[href]');
      const lr = link ? link.getBoundingClientRect() : null;
      return {
        m1Pt: { x: r1.left + 80, y: r1.top + 38 },
        m1EdgePt: { x: r1.right - 6, y: r1.top + 10 },
        linkPt: lr ? { x: lr.left + lr.width / 2, y: lr.top + lr.height / 2 } : null,
        m2Pt: { x: r2.left + 80, y: r2.top + 36 },
      };
    })()`);

    // 1. Scroll-cancel: moving > 9px before 450ms cancels long-press cleanly.
    await touch('touchStart', setup.m1Pt.x, setup.m1Pt.y);
    await wait(100);
    await touch('touchMove', setup.m1Pt.x, setup.m1Pt.y + 20);
    await wait(440);
    await touch('touchEnd', setup.m1Pt.x, setup.m1Pt.y + 20);
    assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector(".swarm-rx-bar"))'), false, 'drag/scroll must cancel long-press');

    // 2. Interactive link target never misfires long-press.
    if (setup.linkPt) {
      await touch('touchStart', setup.linkPt.x, setup.linkPt.y);
      await wait(520);
      await touch('touchEnd', setup.linkPt.x, setup.linkPt.y);
      assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector(".swarm-rx-bar"))'), false, 'link hold must not open quick bar');
    }

    // 3. Touch tap-and-hold near right edge opens quick bar (6 quick + `+`) clamped inside 375x812 and suppresses contextmenu.
    await touch('touchStart', setup.m1EdgePt.x, setup.m1EdgePt.y);
    await wait(540);
    const barInfo = await cdp!.eval<{
      open: boolean;
      quickCount: number;
      hasMore: boolean;
      rect: { left: number; top: number; right: number; bottom: number; width: number; height: number } | null;
      ctxPrevented: boolean;
    }>(`(() => {
      const bar = document.querySelector('.swarm-rx-bar');
      const m1 = document.querySelector('#rx-feed-box article[data-message-id="rx-m1"]');
      const ev = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
      m1.dispatchEvent(ev);
      if (!bar) return { open: false, quickCount: 0, hasMore: false, rect: null, ctxPrevented: ev.defaultPrevented };
      const r = bar.getBoundingClientRect();
      return {
        open: true,
        quickCount: bar.querySelectorAll('.swarm-rx-quick[data-reaction-key]').length,
        hasMore: Boolean(bar.querySelector('[data-action="open-emoji-picker"]')),
        rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height },
        ctxPrevented: ev.defaultPrevented,
      };
    })()`);
    await touch('touchEnd', setup.m1EdgePt.x, setup.m1EdgePt.y);
    assert.equal(barInfo.open, true, 'tap-and-hold must open floating quick-reaction bar');
    assert.equal(barInfo.quickCount, 6, 'quick bar must show 6 quick emojis');
    assert.equal(barInfo.hasMore, true, 'quick bar must include + picker button');
    assert.equal(barInfo.ctxPrevented, true, 'contextmenu must be suppressed during long-press');
    assertInViewport(barInfo.rect!, 375, 812, 'quick bar 375x812 edge');
    // Still open after lifting finger.
    assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector(".swarm-rx-bar"))'), true, 'quick bar stays open after finger lift');
    await saveShot('rx_mobile_375_quickbar');

    // 4. Tap 👍 in quick bar -> inline next to timestamp, NO `1` count, active highlight; test count invariants & rapid double-tap.
    const counts = await cdp!.eval<{
      after1: { count: number; hasCountEl: boolean; pressed: string | null; inHeaderAfterTime: boolean; label: string | null; fontSizePx: number };
      after2: { countText: string | null; pressed: string | null; fvn: string; label: string | null };
      afterUserRemove: { hasCountEl: boolean; pressed: string | null };
      afterUserReadd: { countText: string | null; pressed: string | null };
      afterQuickBarToggleOff: { hasCountEl: boolean; pressed: string | null };
      afterAgentRemove: { chipCount: number };
      afterDoubleTap: { rowCount: number; chipCount: number };
      afterFailRollback: { chipCount: number };
    }>(`(async () => {
      const { h, fBox } = window.__rxCtx;
      const tick = async () => { await new Promise((r) => setTimeout(r, 25)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
      const m1 = () => fBox.querySelector('article[data-message-id="rx-m1"]');
      const chip = (k) => m1().querySelector('.swarm-rx-chip[data-reaction-key="' + k + '"]');

      document.querySelector('.swarm-rx-bar [data-reaction-key="👍"]').click();
      await tick();
      const c1 = chip('👍');
      const header = m1().querySelector('imp-message > .imp-message-header');
      const timeEl = header.querySelector('.imp-message-time');
      const strip = header.querySelector('.swarm-reactions');
      const kids = Array.from(header.children);
      const after1 = {
        count: Number(c1.dataset.count),
        hasCountEl: Boolean(c1.querySelector('.swarm-rx-count')),
        pressed: c1.getAttribute('aria-pressed'),
        inHeaderAfterTime: kids.indexOf(strip) > kids.indexOf(timeEl),
        label: c1.getAttribute('aria-label'),
        fontSizePx: parseFloat(getComputedStyle(c1).fontSize),
      };

      // 2nd distinct actor (agent:worker1) reacts 👍 (live table update).
      const agentRow = {
        table: 'message_reactions',
        pk: 'rx:5:rx-m1:13:agent:worker1:f09f918d',
        version: 1,
        updated_at: Date.now(),
        fields: { message_id: 'rx-m1', actor: 'agent:worker1', reaction_key: '👍', label: '', image_url: '', source: 'local', external_id: '', created_at: Date.now() },
      };
      h.state.setTableRows('message_reactions', [...h.state.getTableRows('message_reactions'), agentRow]);
      await tick();
      const c2 = chip('👍');
      const cnt2 = c2.querySelector('.swarm-rx-count');
      const after2 = {
        countText: cnt2 ? cnt2.textContent : null,
        pressed: c2.getAttribute('aria-pressed'),
        fvn: cnt2 ? getComputedStyle(cnt2).fontVariantNumeric : '',
        label: c2.getAttribute('aria-label'),
      };

      // User taps 👍 2 -> removes own, reverts to 👍 (no 1).
      c2.click();
      await tick();
      const c3 = chip('👍');
      const afterUserRemove = { hasCountEl: Boolean(c3.querySelector('.swarm-rx-count')), pressed: c3.getAttribute('aria-pressed') };

      // User taps 👍 again -> 👍 2.
      c3.click();
      await tick();
      const c4 = chip('👍');
      const afterUserReadd = { countText: c4.querySelector('.swarm-rx-count')?.textContent ?? null, pressed: c4.getAttribute('aria-pressed') };

      // Open quick bar via trigger and tap already-applied 👍 -> toggles off.
      m1().querySelector('.swarm-rx-trigger').click();
      await tick();
      document.querySelector('.swarm-rx-bar [data-reaction-key="👍"]').click();
      await tick();
      const c5 = chip('👍');
      const afterQuickBarToggleOff = { hasCountEl: Boolean(c5.querySelector('.swarm-rx-count')), pressed: c5.getAttribute('aria-pressed') };

      // Remaining reactor removes -> chip disappears.
      h.state.setTableRows('message_reactions', []);
      await tick();
      const afterAgentRemove = { chipCount: m1().querySelectorAll('.swarm-rx-chip').length };

      // Rapid double-tap on an existing chip -> no duplicates, returns cleanly to 1 row (agent only).
      h.state.setTableRows('message_reactions', [agentRow]);
      await tick();
      const cd = chip('👍');
      cd.click();
      chip('👍').click();
      await new Promise((r) => setTimeout(r, 80));
      await tick();
      const afterDoubleTap = {
        rowCount: h.state.getTableRows('message_reactions').length,
        chipCount: m1().querySelectorAll('.swarm-rx-chip').length,
      };

      // Failed mutation rolls back optimistic chip cleanly.
      h.state.setTableRows('message_reactions', []);
      await tick();
      h.state.failNext('network error');
      m1().querySelector('.swarm-rx-trigger').click();
      await tick();
      document.querySelector('.swarm-rx-bar [data-reaction-key="❤️"]').click();
      await new Promise((r) => setTimeout(r, 60));
      await tick();
      const afterFailRollback = { chipCount: m1().querySelectorAll('.swarm-rx-chip').length };

      return { after1, after2, afterUserRemove, afterUserReadd, afterQuickBarToggleOff, afterAgentRemove, afterDoubleTap, afterFailRollback };
    })()`);
    assert.equal(counts.after1.count, 1);
    assert.equal(counts.after1.hasCountEl, false, 'count == 1 must omit number');
    assert.equal(counts.after1.pressed, 'true');
    assert.equal(counts.after1.inHeaderAfterTime, true, 'reactions must sit inline inside .imp-message-header after timestamp');
    assert.ok(counts.after1.fontSizePx <= 13, `reaction chip font must be small (got ${counts.after1.fontSizePx}px)`);
    assert.match(counts.after1.label ?? '', /You/);
    assert.equal(counts.after2.countText, '2');
    assert.equal(counts.after2.pressed, 'true');
    assert.match(counts.after2.fvn, /tabular-nums/);
    assert.match(counts.after2.label ?? '', /You and worker1 \(2\)/);
    assert.equal(counts.afterUserRemove.hasCountEl, false, 'reverting 2 -> 1 must drop number');
    assert.equal(counts.afterUserRemove.pressed, 'false');
    assert.equal(counts.afterUserReadd.countText, '2');
    assert.equal(counts.afterUserReadd.pressed, 'true');
    assert.equal(counts.afterQuickBarToggleOff.hasCountEl, false);
    assert.equal(counts.afterQuickBarToggleOff.pressed, 'false');
    assert.equal(counts.afterAgentRemove.chipCount, 0, 'chip disappears at count 0');
    assert.equal(counts.afterDoubleTap.rowCount, 1, 'rapid double-tap must not duplicate rows');
    assert.equal(counts.afterFailRollback.chipCount, 0, 'failed mutation must roll back optimistic chip');

    // 5. Mobile `+` opens bottom-sheet picker (375x812), skin-tone, search, custom emoji, and recents.
    await cdp!.eval(`(async () => {
      document.querySelectorAll('.imp-toast-close').forEach((b) => b.click());
      await new Promise((r) => setTimeout(r, 220));
      const m1 = document.querySelector('#rx-feed-box article[data-message-id="rx-m1"]');
      m1.querySelector('.swarm-rx-trigger').click();
      await new Promise((r) => requestAnimationFrame(r));
      document.querySelector('.swarm-rx-bar [data-action="open-emoji-picker"]').click();
      const dl = performance.now() + 2000;
      while (document.querySelector('.swarm-rx-picker')?.dataset.state !== 'open' && performance.now() < dl) {
        await new Promise((r) => requestAnimationFrame(r));
      }
      await new Promise((r) => requestAnimationFrame(r));
    })()`);
    const sheetInfo = await cdp!.eval<{
      tag: string;
      mode: string | null;
      hasScrim: boolean;
      hasLegacyScrim: boolean;
      searchFocused: boolean;
      hasCustomTab: boolean;
      rect: { left: number; top: number; right: number; bottom: number; width: number; height: number };
      unsafeHasImg: boolean;
      shipitHasImg: boolean;
    }>(`(() => {
      const p = document.querySelector('.swarm-rx-picker');
      const r = p.getBoundingClientRect();
      return {
        tag: p.tagName,
        mode: p.dataset.mode,
        hasScrim: Boolean(document.querySelector('.imp-sheet-scrim[data-imp-sheet-scrim]')),
        hasLegacyScrim: Boolean(document.querySelector('.swarm-rx-scrim')),
        searchFocused: document.activeElement === p.querySelector('.swarm-rx-search'),
        hasCustomTab: Boolean(p.querySelector('.swarm-rx-tab[data-category="custom"]')),
        rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height },
        unsafeHasImg: Boolean(p.querySelector('[data-reaction-key="custom:acme:unsafe"] img')),
        shipitHasImg: Boolean(p.querySelector('[data-reaction-key="custom:acme:shipit"] img')),
      };
    })()`);
    assert.equal(sheetInfo.tag, 'IMP-SHEET');
    assert.equal(sheetInfo.mode, 'sheet');
    assert.equal(sheetInfo.hasScrim, true);
    assert.equal(sheetInfo.hasLegacyScrim, false);
    assert.equal(sheetInfo.searchFocused, true, 'sheet picker focuses search input on open');
    assert.equal(sheetInfo.hasCustomTab, true);
    assert.equal(sheetInfo.unsafeHasImg, false, 'javascript: custom emoji must fall back to text, never <img>');
    assert.equal(sheetInfo.shipitHasImg, true, 'safe custom emoji renders <img>');
    assertInViewport(sheetInfo.rect, 375, 812, 'mobile picker sheet 375x812');
    await saveShot('rx_mobile_375_picker_sheet');

    // Skin tone + search + keyboard ArrowDown/Enter + no-match + recents + custom emoji chip.
    const pickerFlow = await cdp!.eval<{
      tonedThumb: boolean;
      emptyShown: boolean;
      rocketAdded: boolean;
      hasRecentsRocket: boolean;
      shipitChipAlt: string | null;
      compactHasTime: boolean;
    }>(`(async () => {
      const tick = async () => { await new Promise((r) => setTimeout(r, 25)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
      const p = document.querySelector('.swarm-rx-picker');
      p.querySelector('[data-action="toggle-skin-tones"]').click();
      p.querySelector('.swarm-rx-tone-opt[data-tone="medium"]').click();
      await tick();
      const tonedThumb = Boolean(p.querySelector('.swarm-rx-item[data-reaction-key="👍🏽"]'));

      const input = p.querySelector('.swarm-rx-search');
      input.value = 'zzzznotanemoji';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      await tick();
      const emptyShown = Boolean(p.querySelector('.swarm-rx-empty'));

      input.value = 'rocket';
      input.dispatchEvent(new Event('input', { bubbles: true }));
      await tick();
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      document.activeElement.click();
      await tick();
      const m1 = document.querySelector('#rx-feed-box article[data-message-id="rx-m1"]');
      const rocketAdded = Boolean(m1.querySelector('.swarm-rx-chip[data-reaction-key="🚀"]'));

      // Reopen picker -> recents contains 🚀; pick custom :shipit:.
      m1.querySelector('.swarm-rx-trigger').click();
      await tick();
      document.querySelector('.swarm-rx-bar [data-action="open-emoji-picker"]').click();
      await tick();
      const p2 = document.querySelector('.swarm-rx-picker');
      const hasRecentsRocket = Boolean(p2.querySelector('.swarm-rx-section[data-category="recents"] [data-reaction-key="🚀"]'));
      p2.querySelector('.swarm-rx-item[data-reaction-key="custom:acme:shipit"]').click();
      await tick();
      const shipitChipAlt = m1.querySelector('.swarm-rx-chip[data-reaction-key="custom:acme:shipit"] img')?.getAttribute('alt') ?? null;

      // Also react on compact consecutive-author message -> shows inline compact timestamp beside chip.
      const mc = document.querySelector('#rx-feed-box article[data-message-id="rx-m1c"]');
      mc.querySelector('.swarm-rx-trigger').click();
      await tick();
      document.querySelector('.swarm-rx-bar [data-reaction-key="😂"]').click();
      await tick();
      const ct = mc.querySelector('.swarm-rx-compact-time');
      const compactHasTime = Boolean(ct && !ct.hidden && ct.textContent.trim().length > 0);

      return { tonedThumb, emptyShown, rocketAdded, hasRecentsRocket, shipitChipAlt, compactHasTime };
    })()`);
    assert.equal(pickerFlow.tonedThumb, true, 'skin-tone selector must update toneable emojis');
    assert.equal(pickerFlow.emptyShown, true, 'unmatched search must display empty state');
    assert.equal(pickerFlow.rocketAdded, true, 'search + ArrowDown selection adds 🚀');
    assert.equal(pickerFlow.hasRecentsRocket, true, 'recents section must include recently picked 🚀');
    assert.equal(pickerFlow.shipitChipAlt, ':shipit:', 'custom emoji chip renders crisp img with :shortcode: alt');
    assert.equal(pickerFlow.compactHasTime, true, 'compact message shows timestamp next to reaction chip');

    // 6. Seed 8 distinct reactions on rx-m2 (with deterministic firstCreatedAt order) + multi-actor count on rx-m1,
    // and check zero horizontal overflow + readable author/time + popover clamping across all 4 required viewports!
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp!.eval(`(async () => {
      const { h } = window.__rxCtx;
      const base = 1_700_000_000_000;
      const emojis = ['👍', '❤️', '😂', '😮', '😢', '🙏', '🔥', '🎉'];
      const extra = emojis.map((e, i) => ({
        table: 'message_reactions',
        pk: 'rx:seed:' + i,
        version: 1,
        updated_at: base + i * 10,
        fields: { message_id: 'rx-m2', actor: i % 2 === 0 ? 'human:jdoe' : 'agent:worker1', reaction_key: e, label: '', image_url: '', source: 'local', external_id: '', created_at: base + i * 10 },
      }));
      extra.push({
        table: 'message_reactions',
        pk: 'rx:seed:dup',
        version: 1,
        updated_at: base + 99,
        fields: { message_id: 'rx-m2', actor: 'agent:worker2', reaction_key: '👍', label: '', image_url: '', source: 'local', external_id: '', created_at: base + 99 },
      });
      extra.push({
        table: 'message_reactions',
        pk: 'rx:seed:m1w',
        version: 1,
        updated_at: base + 120,
        fields: { message_id: 'rx-m1', actor: 'agent:worker1', reaction_key: '🚀', label: '', image_url: '', source: 'local', external_id: '', created_at: base + 120 },
      });
      h.state.setTableRows('message_reactions', [...h.state.getTableRows('message_reactions'), ...extra]);
      await new Promise((r) => setTimeout(r, 40));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    for (const [vw, vh, mobile] of [[375, 812, true], [443, 862, true], [851, 488, false], [851, 785, false], [1440, 900, false]] as const) {
      await setViewport(cdp!, vw, vh, mobile);
      const vp = await cdp!.eval<{
        docOverflow: number;
        feedOverflow: number;
        authorW: number;
        timeW: number;
        order: string[];
        barTag: string;
        barRect: { left: number; top: number; right: number; bottom: number; width: number; height: number };
        pickerTag: string;
        pickerMode: string | null;
        pickerRect: { left: number; top: number; right: number; bottom: number; width: number; height: number };
      }>(`(async () => {
        const tick = async () => { await new Promise((r) => setTimeout(r, 20)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
        await tick();
        const fBox = document.getElementById('rx-feed-box');
        const m2 = fBox.querySelector('article[data-message-id="rx-m2"]');
        const authorW = m2.querySelector('.imp-message-author').getBoundingClientRect().width;
        const timeW = m2.querySelector('.imp-message-time').getBoundingClientRect().width;
        const order = Array.from(m2.querySelectorAll('.swarm-rx-chip'), (el) => el.dataset.reactionKey);
        const docOverflow = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        const feedOverflow = Math.max(0, m2.scrollWidth - m2.clientWidth);

        m2.querySelector('.swarm-rx-trigger').click();
        await tick();
        const bar = document.querySelector('.swarm-rx-bar');
        const br = bar.getBoundingClientRect();
        const barTag = bar.tagName;
        bar.querySelector('[data-action="open-emoji-picker"]').click();
        const dl = performance.now() + 2000;
        while (document.querySelector('.swarm-rx-picker')?.dataset.state !== 'open' && performance.now() < dl) {
          await new Promise((r) => requestAnimationFrame(r));
        }
        await tick();
        const pk = document.querySelector('.swarm-rx-picker');
        const pr = pk.getBoundingClientRect();
        const pickerMode = pk.dataset.mode;
        return {
          docOverflow, feedOverflow, authorW, timeW, order,
          barTag,
          barRect: { left: br.left, top: br.top, right: br.right, bottom: br.bottom, width: br.width, height: br.height },
          pickerTag: pk.tagName,
          pickerMode,
          pickerRect: { left: pr.left, top: pr.top, right: pr.right, bottom: pr.bottom, width: pr.width, height: pr.height },
        };
      })()`);
      assert.ok(vp.docOverflow <= 1, `${vw}x${vh}: doc horizontal overflow ${vp.docOverflow}px`);
      assert.ok(vp.feedOverflow <= 1, `${vw}x${vh}: entry horizontal overflow ${vp.feedOverflow}px`);
      assert.ok(vp.authorW >= 24 && vp.timeW >= 20, `${vw}x${vh}: author/time crushed (${vp.authorW}, ${vp.timeW})`);
      assert.deepEqual(vp.order, ['👍', '❤️', '😂', '😮', '😢', '🙏', '🔥', '🎉'], `${vw}x${vh}: deterministic firstCreatedAt order`);
      assert.equal(vp.barTag, 'IMP-POPOVER', `${vw}x${vh}: quick bar uses <imp-popover>`);
      assert.equal(vp.pickerTag, vw <= 600 ? 'IMP-SHEET' : 'IMP-POPOVER', `${vw}x${vh}: canonical picker host`);
      assertInViewport(vp.barRect, vw, vh, `quick bar ${vw}x${vh}`);
      assertInViewport(vp.pickerRect, vw, vh, `picker ${vw}x${vh}`);
      assert.equal(vp.pickerMode, vw <= 600 ? 'sheet' : 'popover');
      if (vw === 851 && vh === 785) await saveShot('rx_desktop_851x785_picker');
      await sendKey(cdp!, 'Escape', 'Escape', 27);
      await wait(30);
      assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector(".swarm-rx-picker"))'), false, `${vw}x${vh}: Escape closes picker`);
      if (vw === 375 && vh === 812) await saveShot('rx_mobile_375_chips');
      if (vw === 851 && vh === 785) await saveShot('rx_desktop_851x785_chips');
    }

    // 7. Live sync between swarm.feed and swarm.thread + Escape inside picker keeps thread open + Shift+F10 keyboard trigger.
    await setViewport(cdp!, 1280, 800, false);
    const syncRes = await cdp!.eval<{
      threadShowsRocket2: boolean;
      feedGotHeartFromThread: boolean;
      replyGotCheck: boolean;
      threadStillOpenAfterEsc: boolean;
      pickerClosedAfterEsc: boolean;
      shiftF10Opened: boolean;
      outsideDismissed: boolean;
    }>(`(async () => {
      const { h, fm, tm, fBox, tBox } = window.__rxCtx;
      const tick = async () => { await new Promise((r) => setTimeout(r, 30)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
      tBox.style.display = 'flex';
      h.state.setRoute({ thread: 'rx-m1' }, false);
      tm.paramsSig.set({ thread: 'rx-m1' });
      fm.paramsSig.set({ view: 'chat', selfId: 'jdoe', thread: 'rx-m1' });
      await tick();
      await tick();
      const tRoot = tBox.querySelector('article[data-message-id="rx-m1"]');
      const threadShowsRocket2 = tRoot?.querySelector('.swarm-rx-chip[data-reaction-key="🚀"] .swarm-rx-count')?.textContent === '2';

      // React ❤️ on root inside thread -> appears immediately in feed.
      tRoot.querySelector('.swarm-rx-trigger').click();
      await tick();
      document.querySelector('.swarm-rx-bar [data-reaction-key="❤️"]').click();
      await tick();
      const feedGotHeartFromThread = Boolean(fBox.querySelector('article[data-message-id="rx-m1"] .swarm-rx-chip[data-reaction-key="❤️"]'));

      // React on thread reply via Shift+F10 keyboard trigger.
      const tReply = tBox.querySelector('article[data-message-id="rx-r1"]');
      tReply.tabIndex = -1;
      tReply.focus();
      tReply.dispatchEvent(new KeyboardEvent('keydown', { key: 'F10', shiftKey: true, bubbles: true, cancelable: true }));
      await tick();
      const shiftF10Opened = Boolean(document.querySelector('.swarm-rx-bar'));
      document.querySelector('.swarm-rx-bar [data-reaction-key="😮"]').click();
      await tick();
      const replyGotCheck = Boolean(tReply.querySelector('.swarm-rx-chip[data-reaction-key="😮"]'));

      // Open picker in thread -> Escape closes picker ONLY, not thread.
      tRoot.querySelector('.swarm-rx-trigger').click();
      await tick();
      document.querySelector('.swarm-rx-bar [data-action="open-emoji-picker"]').click();
      await tick();
      document.querySelector('.swarm-rx-search').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await tick();
      const pickerClosedAfterEsc = !document.querySelector('.swarm-rx-picker');
      const threadStillOpenAfterEsc = new URLSearchParams(window.location.search).get('thread') === 'rx-m1';

      // Outside pointerdown dismisses quick bar.
      tRoot.querySelector('.swarm-rx-trigger').click();
      await tick();
      document.getElementById('topbar').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true }));
      await tick();
      const outsideDismissed = !document.querySelector('.swarm-rx-bar');

      // Persist snapshot to test HTTP server for real Page.reload check.
      await fetch('/api/test-rx-store', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          nodes: window.__rxCtx.nodes,
          edges: window.__rxCtx.edges,
          tables: {
            message_reactions: h.state.getTableRows('message_reactions'),
            reaction_catalog: h.state.getTableRows('reaction_catalog'),
          },
          persisted: h.state.dumpPersisted(),
        }),
      });

      return { threadShowsRocket2, feedGotHeartFromThread, replyGotCheck, threadStillOpenAfterEsc, pickerClosedAfterEsc, shiftF10Opened, outsideDismissed };
    })()`);
    assert.equal(syncRes.threadShowsRocket2, true, 'thread root shares live 🚀 2 reaction');
    assert.equal(syncRes.feedGotHeartFromThread, true, 'reacting in thread syncs live to feed');
    assert.equal(syncRes.shiftF10Opened, true, 'Shift+F10 opens quick-reaction bar');
    assert.equal(syncRes.replyGotCheck, true, 'thread reply accepts reactions');
    assert.equal(syncRes.pickerClosedAfterEsc, true);
    assert.equal(syncRes.threadStillOpenAfterEsc, true, 'Escape in picker must not close thread pane');
    assert.equal(syncRes.outsideDismissed, true, 'outside pointerdown dismisses quick bar');

    // 8. Real browser reload persistence (reactions + persisted recents & skin tone).
    await cdp!.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      const ok = await cdp!.eval<boolean>('Boolean(window.__w4Ready && !window.__rxCtx)').catch(() => false);
      if (ok) break;
      await wait(40);
    }
    const reloaded = await cdp!.eval<{
      m1Keys: string[];
      m2Count: number;
      rocketCount: string | null;
      tonePreserved: string | null;
      recentsPreserved: boolean;
      listenerDelta: number;
    }>(`(async () => {
      const before = window.__w4Stats().globalListeners;
      const snap = await (await fetch('/api/test-rx-store')).json();
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const h = createHarness({ nodes: snap.nodes, edges: snap.edges, tables: snap.tables, persisted: snap.persisted, selfId: 'jdoe' });
      const fBox = document.createElement('div');
      fBox.style.cssText = 'block-size:700px;inline-size:100%;display:flex;';
      stage.append(fBox);
      const fm = await h.mountWidget('swarm.feed', fBox, { view: 'chat', selfId: 'jdoe' });
      await new Promise((r) => setTimeout(r, 60));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const m1 = fBox.querySelector('article[data-message-id="rx-m1"]');
      const m2 = fBox.querySelector('article[data-message-id="rx-m2"]');
      const m1Keys = Array.from(m1.querySelectorAll('.swarm-rx-chip'), (e) => e.dataset.reactionKey).sort();
      const rocketCount = m1.querySelector('.swarm-rx-chip[data-reaction-key="🚀"] .swarm-rx-count')?.textContent ?? null;
      const m2Count = m2.querySelectorAll('.swarm-rx-chip').length;
      m1.querySelector('.swarm-rx-trigger').click();
      await new Promise((r) => requestAnimationFrame(r));
      document.querySelector('.swarm-rx-bar [data-action="open-emoji-picker"]').click();
      await new Promise((r) => requestAnimationFrame(r));
      const p = document.querySelector('.swarm-rx-picker');
      const tonePreserved = p.querySelector('.swarm-rx-tone-btn')?.textContent ?? null;
      const recentsPreserved = Boolean(p.querySelector('.swarm-rx-section[data-category="recents"] [data-reaction-key="🚀"]'));
      fm.unmount();
      h.destroy();
      stage.replaceChildren();
      await new Promise((r) => setTimeout(r, 30));
      const after = window.__w4Stats().globalListeners;
      return { m1Keys, m2Count, rocketCount, tonePreserved, recentsPreserved, listenerDelta: after - before };
    })()`);
    assert.deepEqual(reloaded.m1Keys, ['custom:acme:shipit', '❤️', '🚀'].sort());
    assert.equal(reloaded.rocketCount, '2');
    assert.equal(reloaded.m2Count, 8);
    assert.equal(reloaded.tonePreserved, '✋🏽', 'skin tone persisted across reload');
    assert.equal(reloaded.recentsPreserved, true, 'recents persisted across reload');
    assert.equal(reloaded.listenerDelta, 0, 'zero leaked global listeners after unmount');
    assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector(".swarm-rx-picker"))'), false, 'unmount closes open picker');
  });

  it('9b. task-79: separates row long-press from text/author/interactive targets (443x862) & reveals zero-reflow row action toolbar (1440x900)', async () => {
    const shotDir = process.env['RX_SHOT_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const r = await cdp!.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(String(r['data'] ?? ''), 'base64'));
    };
    const wait = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
    let pid = 900;
    const emitPtr = async (type: string, x: number, y: number, id: number, primary = true): Promise<string> =>
      cdp!.eval<string>(`(() => {
        const el = document.elementFromPoint(${x}, ${y}) || document.body;
        el.dispatchEvent(new PointerEvent(${JSON.stringify(type)}, {
          bubbles: true, cancelable: true, isPrimary: ${primary},
          button: 0, buttons: ${type === 'pointerup' || type === 'pointercancel' ? 0 : 1},
          pointerId: ${id}, pointerType: 'touch', clientX: ${x}, clientY: ${y},
        }));
        return el.tagName + '.' + (el.className || '');
      })()`);

    await setViewport(cdp!, 443, 862, true);
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

    const pts = await cdp!.eval<{
      rowActionsDisplay: string;
      entrySelect: string;
      mdSelect: string;
      blocked: Record<string, { x: number; y: number }>;
      open: Record<string, { x: number; y: number }>;
      overflow: number;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      window.history.replaceState({}, '', '/');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      stage.style.cssText = 'display:flex;block-size:calc(100dvh - 36px);inline-size:100%;overflow:hidden;background:var(--imp-surface-2);';
      const now = Date.now();
      const nodes = [
        { id: 't79-1', version: 1, updated_at: now - 30_000, owner: 'agent:lead', deleted: false, tags: ['message'], body: {
          seq: 1, author: 'agent:lead',
          body: 'Hi\\n\\nPing @worker1 and [docs](https://example.com) with \`code\`\\n\\n- Item\\n\\n\`\`\`ts\\nconst x = 1;\\n\`\`\`',
          attachments: [{ blobId: 'b1', name: 'note.txt', mime: 'text/plain', size: 12 }],
          created_at: now - 30_000,
        } },
        { id: 't79-2', version: 1, updated_at: now - 20_000, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:lead', body: 'Second note', created_at: now - 20_000 } },
        { id: 't79-3', version: 1, updated_at: now - 15_000, owner: 'agent:lead', deleted: false, tags: ['message'], body: { seq: 3, author: 'agent:lead', body: 'Compact note', created_at: now - 15_000 } },
        { id: 't79-r1', version: 1, updated_at: now - 10_000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 4, author: 'agent:worker1', body: 'Ok', created_at: now - 10_000 } },
      ];
      const edges = [{ src: 't79-r1', kind: 'reply_to', dst: 't79-1', created_at: now - 10_000, created_by: 'agent:worker1', meta: null }];
      const tables = {
        message_reactions: [{ table: 'message_reactions', pk: 'rx:5:t79-1:10:agent:lead:f09f918d', version: 1, updated_at: 10, fields: { message_id: 't79-1', actor: 'agent:lead', reaction_key: '👍', created_at: 10 } }],
        reaction_catalog: [],
      };
      const h = createHarness({ nodes, edges, tables, selfId: 'jdoe' });
      const fBox = Object.assign(document.createElement('div'), { id: 't79-feed' });
      fBox.style.cssText = 'flex:1 1 auto;min-inline-size:0;display:flex;block-size:100%;';
      const tBox = Object.assign(document.createElement('div'), { id: 't79-thread' });
      tBox.style.cssText = 'flex:0 0 360px;min-inline-size:0;display:none;block-size:100%;';
      stage.append(fBox, tBox);
      const fm = await h.mountWidget('swarm.feed', fBox, { view: 'chat', selfId: 'jdoe' });
      const tm = await h.mountWidget('swarm.thread', tBox, { view: 'chat', thread: 't79-1', selfId: 'jdoe' });
      window.__t79 = { h, fm, tm, fBox, tBox, nodes };
      await new Promise((r) => setTimeout(r, 80));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      const art = fBox.querySelector('article[data-message-id="t79-1"]');
      const mid = (el) => { const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; };
      const textRect = (el) => {
        const w = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
        const tn = w.nextNode();
        const rg = document.createRange();
        rg.selectNodeContents(tn);
        return rg.getClientRects()[0];
      };
      const p1 = art.querySelector('imp-markdown p');
      const p1R = p1.getBoundingClientRect();
      const p1T = textRect(p1);
      const li = art.querySelector('imp-markdown li');
      const liR = li.getBoundingClientRect();
      const liT = textRect(li);
      const head = art.querySelector('.imp-message-header');
      const headR = head.getBoundingClientRect();
      const ar = art.getBoundingClientRect();
      const blocked = {
        proseText: { x: p1T.left + p1T.width / 2, y: p1T.top + p1T.height / 2 },
        listText: { x: liT.left + liT.width / 2, y: liT.top + liT.height / 2 },
        author: mid(art.querySelector('.imp-message-author')),
        avatar: mid(art.querySelector('.imp-message-avatar')),
        mention: mid(art.querySelector('.swarm-mention-chip')),
        link: mid(art.querySelector('a[href]')),
        inlineCode: mid(art.querySelector('imp-markdown code')),
        codeBlock: mid(art.querySelector('imp-code-block, pre')),
        rxChip: mid(art.querySelector('.swarm-rx-chip')),
        replyBar: mid(art.querySelector('.swarm-reply-bar')),
        attachment: mid(art.querySelector('.swarm-msg-attachments > *')),
      };
      const open = {
        // Unoccupied leading row gutter below the 44x44px coarse avatar-btn hit zone.
        rowPad: { x: ar.left + 6, y: Math.min(ar.bottom - 8, ar.top + 64) },
        headerGap: { x: headR.right - 6, y: headR.top + headR.height / 2 },
        pTrailing: { x: Math.min(p1R.right - 12, p1T.right + 80), y: p1T.top + p1T.height / 2 },
        liTrailing: { x: Math.min(liR.right - 12, liT.right + 80), y: liT.top + liT.height / 2 },
      };
      return {
        rowActionsDisplay: getComputedStyle(art.querySelector('.swarm-row-actions')).display,
        entrySelect: getComputedStyle(art).userSelect,
        mdSelect: getComputedStyle(art.querySelector('imp-markdown')).userSelect,
        blocked,
        open,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()`);

    assert.equal(pts.rowActionsDisplay, 'none', 'touch 443x862 hides desktop hover action bar');
    assert.equal(pts.entrySelect, 'none', 'row chrome is user-select: none');
    assert.equal(pts.mdSelect, 'text', 'message prose stays user-select: text');
    assert.ok(pts.overflow <= 0, `443x862 overflow ${pts.overflow}px`);

    // Every blocked content/interactive target never arms data-rx-pressing, never blocks selectstart, and never opens quick bar.
    for (const [label, pt] of Object.entries(pts.blocked)) {
      const id = ++pid;
      const hitTag = await emitPtr('pointerdown', pt.x, pt.y, id);
      const armed = await cdp!.eval<{ pressing: boolean; selPrevented: boolean }>(`(() => {
        const art = document.querySelector('#t79-feed article[data-message-id="t79-1"]');
        const ev = new Event('selectstart', { bubbles: true, cancelable: true });
        art.dispatchEvent(ev);
        return { pressing: art.hasAttribute('data-rx-pressing'), selPrevented: ev.defaultPrevented };
      })()`);
      await emitPtr('pointerup', pt.x, pt.y, id);
      assert.equal(armed.pressing, false, `${label} (${hitTag}) must not arm row long-press`);
      assert.equal(armed.selPrevented, false, `${label} (${hitTag}) must allow native selectstart`);
    }
    // Hold directly on prose text past 450ms to confirm quick bar stays closed.
    const txtId = ++pid;
    await emitPtr('pointerdown', pts.blocked['proseText']!.x, pts.blocked['proseText']!.y, txtId);
    await wait(500);
    await emitPtr('pointerup', pts.blocked['proseText']!.x, pts.blocked['proseText']!.y, txtId);
    assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector(".swarm-rx-bar"))'), false, 'text hold must not open quick bar');

    // Multi-touch & pointercancel & selectionchange cancel pending long-press.
    const mtId = ++pid;
    await emitPtr('pointerdown', pts.open['rowPad']!.x, pts.open['rowPad']!.y, mtId);
    await emitPtr('pointerdown', pts.open['pTrailing']!.x, pts.open['pTrailing']!.y, ++pid, false);
    assert.equal(await cdp!.eval<boolean>('document.querySelector("#t79-feed article[data-message-id=\\"t79-1\\"]").hasAttribute("data-rx-pressing")'), false, '2nd finger cancels');
    const pcId = ++pid;
    await emitPtr('pointerdown', pts.open['rowPad']!.x, pts.open['rowPad']!.y, pcId);
    await emitPtr('pointercancel', pts.open['rowPad']!.x, pts.open['rowPad']!.y, pcId);
    assert.equal(await cdp!.eval<boolean>('document.querySelector("#t79-feed article[data-message-id=\\"t79-1\\"]").hasAttribute("data-rx-pressing")'), false, 'pointercancel cancels');

    // Every unoccupied target arms selection suppression; trailing <p> space opens quick bar with 0 selection.
    for (const [label, pt] of Object.entries(pts.open)) {
      const id = ++pid;
      const hitTag = await emitPtr('pointerdown', pt.x, pt.y, id);
      const st = await cdp!.eval<{ pressing: boolean; mdSelect: string; selPrevented: boolean }>(`(() => {
        const art = document.querySelector('#t79-feed article[data-message-id="t79-1"]');
        const ev = new Event('selectstart', { bubbles: true, cancelable: true });
        art.dispatchEvent(ev);
        return {
          pressing: art.getAttribute('data-rx-pressing') === 'true',
          mdSelect: getComputedStyle(art.querySelector('imp-markdown')).userSelect,
          selPrevented: ev.defaultPrevented,
        };
      })()`);
      assert.equal(st.pressing, true, `${label} (${hitTag}) must arm row long-press`);
      assert.equal(st.mdSelect, 'none', `${label} suppresses prose selection while owned`);
      assert.equal(st.selPrevented, true, `${label} prevents selectstart while owned`);
      if (label === 'pTrailing') {
        await wait(520);
        const res = await cdp!.eval<{ open: boolean; sel: string; ctxPrevented: boolean }>(`(() => {
          const art = document.querySelector('#t79-feed article[data-message-id="t79-1"]');
          const ev = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
          art.dispatchEvent(ev);
          return { open: Boolean(document.querySelector('.swarm-rx-bar')), sel: String(window.getSelection?.() ?? ''), ctxPrevented: ev.defaultPrevented };
        })()`);
        assert.equal(res.open, true, 'trailing <p> whitespace hold opens quick bar');
        assert.equal(res.sel, '', 'zero stray selection on row long-press');
        assert.equal(res.ctxPrevented, true, 'contextmenu suppressed');
        await emitPtr('pointerup', pt.x, pt.y, id);
        await saveShot('t79_mobile_443_quickbar');
        await cdp!.eval('document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }))');
      } else {
        await emitPtr('pointerup', pt.x, pt.y, id);
      }
    }

    // Thread view shares the exact same hit-target separation at 443x862.
    const thPts = await cdp!.eval<{ text: { x: number; y: number }; trail: { x: number; y: number } }>(`(async () => {
      const { fBox, tBox } = window.__t79;
      fBox.style.display = 'none';
      tBox.style.cssText = 'flex:1 1 auto;min-inline-size:0;display:flex;block-size:100%;';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const art = tBox.querySelector('article[data-message-id="t79-r1"]');
      const p = art.querySelector('imp-markdown p');
      const rg = document.createRange();
      rg.selectNodeContents(p.firstChild);
      const tr = rg.getClientRects()[0];
      const pr = p.getBoundingClientRect();
      return { text: { x: tr.left + tr.width / 2, y: tr.top + tr.height / 2 }, trail: { x: Math.min(pr.right - 12, tr.right + 80), y: tr.top + tr.height / 2 } };
    })()`);
    const thTxt = ++pid;
    await emitPtr('pointerdown', thPts.text.x, thPts.text.y, thTxt);
    assert.equal(await cdp!.eval<boolean>('document.querySelector("#t79-thread article[data-message-id=\\"t79-r1\\"]").hasAttribute("data-rx-pressing")'), false, 'thread text ignored');
    await emitPtr('pointerup', thPts.text.x, thPts.text.y, thTxt);
    const thTrail = ++pid;
    await emitPtr('pointerdown', thPts.trail.x, thPts.trail.y, thTrail);
    await wait(520);
    await emitPtr('pointerup', thPts.trail.x, thPts.trail.y, thTrail);
    assert.equal(await cdp!.eval<boolean>('document.querySelector(".swarm-rx-bar")?.dataset.messageId === "t79-r1"'), true, 'thread trailing space opens quick bar');
    await cdp!.eval('document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }))');

    // Desktop 1440x900: zero-reflow row action toolbar reveal, pinned while open, preserveDom, Escape/outside dismiss.
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await setViewport(cdp!, 1440, 900, false);
    const desk = await cdp!.eval<{
      hasHoverRule: boolean;
      restOpacity: string;
      restPe: string;
      focusOpacity: string;
      focusPe: string;
      heightDelta: number;
      overlapsReply: boolean;
      clippedFirst: boolean;
      clippedCompact: boolean;
      clippedThread: boolean;
      openOpacityAfterBlur: string;
      expandedOpen: string | null;
      pickerPinnedOpacity: string;
      sameBarAfterSse: boolean;
      sameTrigAfterSse: boolean;
      stillOpenAfterSse: boolean;
      closedAfterEsc: boolean;
      expandedClosed: string | null;
      closedAfterOutside: boolean;
      overflow: number;
    }>(`(async () => {
      const { h, fBox, tBox, nodes } = window.__t79;
      fBox.style.display = 'flex';
      tBox.style.cssText = 'flex:0 0 360px;min-inline-size:0;display:flex;block-size:100%;';
      const tick = async () => { await new Promise((r) => setTimeout(r, 150)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))); };
      await tick();
      const hasHoverRule = Array.from(document.styleSheets).some((s) => {
        try { return Array.from(s.cssRules).some((r) => r.cssText.includes('(hover: hover) and (pointer: fine)') && r.cssText.includes('.swarm-row-actions')); }
        catch { return false; }
      });
      const art1 = fBox.querySelector('article[data-message-id="t79-1"]');
      const art2 = fBox.querySelector('article[data-message-id="t79-3"][data-compact="true"]');
      const tArt = tBox.querySelector('article[data-message-id="t79-r1"]');
      const bar1 = art1.querySelector('.swarm-row-actions[role="toolbar"]');
      const trig1 = bar1.querySelector('.swarm-rx-trigger');
      const restCs = getComputedStyle(bar1);
      const restOpacity = restCs.opacity;
      const restPe = restCs.pointerEvents;
      const hBefore = art1.getBoundingClientRect().height;
      trig1.focus();
      await tick();
      const focusCs = getComputedStyle(bar1);
      const focusOpacity = focusCs.opacity;
      const focusPe = focusCs.pointerEvents;
      const heightDelta = art1.getBoundingClientRect().height - hBefore;
      const ov = (a, b) => a.left < b.right - 0.5 && a.right > b.left + 0.5 && a.top < b.bottom - 0.5 && a.bottom > b.top + 0.5;
      const inside = (child, box) => child.top >= box.top - 1 && child.bottom <= box.bottom + 1 && child.left >= box.left - 1 && child.right <= box.right + 1;
      const overlapsReply = ov(bar1.getBoundingClientRect(), art1.querySelector('.swarm-entry-actions').getBoundingClientRect());
      const clippedFirst = !inside(bar1.getBoundingClientRect(), fBox.getBoundingClientRect());
      const clippedCompact = !inside(art2.querySelector('.swarm-row-actions').getBoundingClientRect(), fBox.getBoundingClientRect());
      const clippedThread = !inside(tArt.querySelector('.swarm-row-actions').getBoundingClientRect(), tBox.getBoundingClientRect());

      trig1.click();
      trig1.blur();
      await tick();
      const openOpacityAfterBlur = getComputedStyle(bar1).opacity;
      const expandedOpen = trig1.getAttribute('aria-expanded');
      document.querySelector('.swarm-rx-bar [data-action="open-emoji-picker"]').click();
      await tick();
      const pickerPinnedOpacity = getComputedStyle(bar1).opacity;

      // Live SSE update preserves DOM identity & open state.
      const updated = { ...nodes[0], version: 2, updated_at: Date.now(), body: { ...nodes[0].body, body: nodes[0].body.body + '\\n\\nUpdated' } };
      h.state.setNodes([updated, ...nodes.slice(1)]);
      await tick();
      const art1After = fBox.querySelector('article[data-message-id="t79-1"]');
      const sameBarAfterSse = art1After.querySelector('.swarm-row-actions') === bar1;
      const sameTrigAfterSse = art1After.querySelector('.swarm-rx-trigger') === trig1;
      const stillOpenAfterSse = art1After.dataset.rxOpen === 'true';

      document.querySelector('.swarm-rx-search').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await tick();
      const closedAfterEsc = !document.querySelector('.swarm-rx-picker') && !art1After.dataset.rxOpen;
      const expandedClosed = trig1.getAttribute('aria-expanded');

      trig1.click();
      await tick();
      document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'mouse' }));
      await tick();
      const closedAfterOutside = !document.querySelector('.swarm-rx-bar') && !art1After.dataset.rxOpen;
      trig1.click();
      await tick();
      return {
        hasHoverRule, restOpacity, restPe, focusOpacity, focusPe, heightDelta,
        overlapsReply, clippedFirst, clippedCompact, clippedThread,
        openOpacityAfterBlur, expandedOpen, pickerPinnedOpacity,
        sameBarAfterSse, sameTrigAfterSse, stillOpenAfterSse,
        closedAfterEsc, expandedClosed, closedAfterOutside,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()`);
    await saveShot('t79_desktop_1440_toolbar');
    await cdp!.eval(`(() => { const { fm, tm, h } = window.__t79; fm.unmount(); tm.unmount(); h.destroy(); document.getElementById('stage').replaceChildren(); delete window.__t79; })()`);

    assert.equal(desk.hasHoverRule, true, 'stylesheet gates hover reveal on (hover: hover) and (pointer: fine)');
    assert.equal(desk.restOpacity, '0', 'resting row hides action bar');
    assert.equal(desk.restPe, 'none', 'resting row disables pointer events on action bar');
    assert.equal(desk.focusOpacity, '1', ':focus-within reveals action bar');
    assert.equal(desk.focusPe, 'auto', ':focus-within enables pointer events');
    assert.equal(desk.heightDelta, 0, 'zero layout shift on reveal');
    assert.equal(desk.overlapsReply, false, 'action bar does not overlap reply pill');
    assert.equal(desk.clippedFirst, false, 'first row action bar unclipped');
    assert.equal(desk.clippedCompact, false, 'compact last row action bar unclipped');
    assert.equal(desk.clippedThread, false, 'thread row action bar unclipped');
    assert.equal(desk.openOpacityAfterBlur, '1', 'action bar stays pinned while quick bar is open');
    assert.equal(desk.expandedOpen, 'true', 'aria-expanded=true while open');
    assert.equal(desk.pickerPinnedOpacity, '1', 'action bar stays pinned while picker popover is open');
    assert.equal(desk.sameBarAfterSse && desk.sameTrigAfterSse && desk.stillOpenAfterSse, true, 'preserveDom keeps toolbar & open state across SSE');
    assert.equal(desk.closedAfterEsc, true, 'Escape closes picker and clears data-rx-open');
    assert.equal(desk.expandedClosed, 'false', 'aria-expanded=false after close');
    assert.equal(desk.closedAfterOutside, true, 'outside pointerdown closes quick bar');
    assert.ok(desk.overflow <= 0, `1440x900 overflow ${desk.overflow}px`);
  });

  it('9c. task-408: canonical <imp-popover>/<imp-sheet> reaction picker RTL/rail/VK clamp, Escape ladder, coarse >=44px, reduced motion & round-trip', async () => {
    const wait = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await setViewport(cdp!, 1440, 900, false);

    const beforeListeners = await cdp!.eval<number>(`(async () => {
      await Promise.all([
        import('@imp/components/dialog.js'),
        import('@imp/components/omnibox.js'),
        import('@plugin/swarm/reactions.js'),
      ]);
      return window.__w4Stats().globalListeners;
    })()`);

    await cdp!.eval(`(async () => {
      const { createHarness } = window.__w4;
      const { createSwarmReactionsController } = await import('@plugin/swarm/reactions.js');
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      stage.style.cssText = 'position:relative;display:flex;block-size:calc(100dvh - 36px);inline-size:100%;overflow:hidden;';
      const h = createHarness({ nodes: [], edges: [], tables: {}, selfId: 'jdoe' });
      const ac = new AbortController();

      const host = document.createElement('div');
      host.id = 't408-host';
      host.style.cssText = 'position:relative;flex:1;padding:16px;';
      const art = document.createElement('article');
      art.className = 'swarm-entry';
      art.dataset.messageId = 't408-m1';
      art.style.cssText = 'position:relative;padding:12px;inline-size:260px;';
      const trig = document.createElement('button');
      trig.id = 't408-trig';
      trig.type = 'button';
      trig.className = 'swarm-rx-trigger';
      trig.setAttribute('aria-label', 'Add reaction');
      trig.setAttribute('aria-haspopup', 'dialog');
      trig.setAttribute('aria-expanded', 'false');
      trig.style.cssText = 'inline-size:44px;block-size:44px;';
      trig.textContent = '+';
      art.appendChild(trig);

      const rail = document.createElement('aside');
      rail.dataset.slot = 'rail';
      rail.style.cssText = 'position:fixed;inset-block:0;inset-inline-start:0;inline-size:72px;pointer-events:none;';
      const railBtn = document.createElement('button');
      railBtn.id = 't408-rail-btn';
      railBtn.type = 'button';
      railBtn.style.cssText = 'position:absolute;inset-block-start:120px;inset-inline-start:12px;inline-size:44px;block-size:44px;pointer-events:auto;';
      railBtn.textContent = 'R';
      rail.appendChild(railBtn);

      const underBtn = document.createElement('button');
      underBtn.id = 't408-under';
      underBtn.type = 'button';
      underBtn.style.cssText = 'position:fixed;inset-block-start:60px;inset-inline-start:120px;inline-size:120px;block-size:60px;';
      underBtn.textContent = 'Under';
      let underClicks = 0;
      underBtn.addEventListener('click', () => { underClicks += 1; }, { signal: ac.signal });

      host.append(art, rail, underBtn);
      stage.appendChild(host);
      const ctrl = createSwarmReactionsController({ host, state: h.state, getSelfId: () => 'jdoe', signal: ac.signal });
      window.__t408 = { h, ac, host, art, trig, rail, railBtn, underBtn, ctrl, getUnderClicks: () => underClicks, createSwarmReactionsController };
    })()`);

    try {
      // 1. Desktop 1440x900: canonical <imp-popover>, LTR/RTL + rail clamping, RTL grid nav, 0ms reduced-motion settle.
      const baseDesk = await captureResidue(cdp!, undefined, undefined, '#t408-trig');
      const rtBar = await auditOverlayRoundtrip(cdp!, {
        label: 't408-rx-quickbar-1440',
        triggerSelector: '#t408-trig',
        overlaySelector: 'imp-popover.swarm-rx-bar[open]',
        modality: 'mouse',
      });
      assert.equal(rtBar.ok, true, formatRoundtripReport(rtBar));

      for (const dir of ['ltr', 'rtl'] as const) {
        const probe = await cdp!.eval<{
          tag: string;
          role: string | null;
          trigger: string | null;
          popoverOpen: boolean;
          state: string | undefined;
          durMs: number;
          transform: string;
          searchFocused: boolean;
          left: number;
          right: number;
          top: number;
          bottom: number;
          railLeft: number;
          railRight: number;
          overflow: number;
          gridStepOk: boolean;
          imeKeptOpen: boolean;
          shiftKeptOpen: boolean;
        }>(`(async () => {
          const { ctrl, railBtn, rail } = window.__t408;
          document.documentElement.dir = ${JSON.stringify(dir)};
          document.documentElement.dataset.motion = 'reduce';
          document.documentElement.style.setProperty('--imp-reserve-start', '72px');
          await new Promise((r) => requestAnimationFrame(r));
          railBtn.focus();
          ctrl.openPicker('t408-m1', railBtn, { returnFocus: railBtn });
          const p = document.querySelector('.swarm-rx-picker');
          const cs = getComputedStyle(p);
          const state = p.dataset.state;
          const durMs = parseFloat(cs.transitionDuration) * (cs.transitionDuration.endsWith('ms') ? 1 : 1000);
          const transform = cs.transform;
          const r = p.getBoundingClientRect();
          const rr = rail.getBoundingClientRect();
          const search = p.querySelector('.swarm-rx-search');
          const searchFocused = document.activeElement === search;
          search.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
          const items = Array.from(p.querySelectorAll('.swarm-rx-item'));
          const fwdKey = ${JSON.stringify(dir === 'rtl' ? 'ArrowLeft' : 'ArrowRight')};
          items[0].dispatchEvent(new KeyboardEvent('keydown', { key: fwdKey, bubbles: true, cancelable: true }));
          const gridStepOk = document.activeElement === items[1];
          search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
          const imeKeptOpen = Boolean(document.querySelector('.swarm-rx-picker'));
          search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', shiftKey: true, bubbles: true, cancelable: true }));
          const shiftKeptOpen = Boolean(document.querySelector('.swarm-rx-picker'));
          return {
            tag: p.tagName,
            role: p.getAttribute('role'),
            trigger: p.getAttribute('trigger'),
            popoverOpen: p.matches(':popover-open'),
            state, durMs, transform, searchFocused,
            left: r.left, right: r.right, top: r.top, bottom: r.bottom,
            railLeft: rr.left, railRight: rr.right,
            overflow: document.documentElement.scrollWidth - window.innerWidth,
            gridStepOk, imeKeptOpen, shiftKeptOpen,
          };
        })()`);
        assert.equal(probe.tag, 'IMP-POPOVER', `${dir}: picker tag`);
        assert.equal(probe.role, 'dialog', `${dir}: picker role`);
        assert.equal(probe.trigger, 'manual', `${dir}: picker trigger`);
        assert.equal(probe.popoverOpen, true, `${dir}: :popover-open`);
        assert.equal(probe.state, 'open', `${dir}: 0ms reduced-motion open`);
        assert.equal(probe.durMs, 0, `${dir}: 0ms reduced-motion transition-duration`);
        assert.equal(probe.transform, 'none', `${dir}: reduced-motion transform none`);
        assert.equal(probe.searchFocused, true, `${dir}: search focused`);
        assert.ok(probe.overflow <= 0, `${dir}: overflow ${probe.overflow}px`);
        assert.ok(probe.left >= 0 && probe.right <= 1440 && probe.top >= 0 && probe.bottom <= 900, `${dir}: bounds ${JSON.stringify(probe)}`);
        if (dir === 'ltr') assert.ok(probe.left >= probe.railRight - 0.5, `ltr: overlaps rail (${probe.left} < ${probe.railRight})`);
        else assert.ok(probe.right <= probe.railLeft + 0.5, `rtl: overlaps rail (${probe.right} > ${probe.railLeft})`);
        assert.equal(probe.gridStepOk, true, `${dir}: directional arrow moves to next emoji`);
        assert.equal(probe.imeKeptOpen && probe.shiftKeptOpen, true, `${dir}: IME/Shift Escape ignored`);
        await sendKey(cdp!, 'Escape', 'Escape', 27);
        await wait(30);
        assert.equal(await cdp!.eval<boolean>('!document.querySelector(".swarm-rx-picker") && document.activeElement?.id === "t408-rail-btn"'), true, `${dir}: Escape closes & restores focus`);
        assert.deepEqual(diffResidue(baseDesk, await captureResidue(cdp!, undefined, undefined, '#t408-trig')), [], `${dir}: zero residue`);
      }

      // Reset dir/reserve; verify Escape ladder inside <imp-dialog> and alongside open <imp-omnibox> popup.
      await cdp!.eval(`(async () => {
        document.documentElement.dir = 'ltr';
        document.documentElement.style.removeProperty('--imp-reserve-start');
        const { h, createSwarmReactionsController } = window.__t408;
        const dlg = document.createElement('imp-dialog');
        dlg.id = 't408-dlg';
        dlg.title = 'Host dialog';
        const dHost = document.createElement('div');
        const dBtn = document.createElement('button');
        dBtn.id = 't408-dlg-btn';
        dBtn.type = 'button';
        dBtn.textContent = 'React';
        dHost.appendChild(dBtn);
        dlg.appendChild(dHost);
        document.getElementById('stage').appendChild(dlg);
        dlg.show();
        const dAc = new AbortController();
        const dCtrl = createSwarmReactionsController({ host: dHost, state: h.state, getSelfId: () => 'jdoe', signal: dAc.signal });
        dBtn.focus();
        dCtrl.openPicker('t408-dm1', dBtn, { returnFocus: dBtn });
        window.__t408.dlg = dlg;
        window.__t408.dAc = dAc;
      })()`);
      assert.equal(await cdp!.eval<boolean>('Boolean(document.querySelector("#t408-dlg dialog[open] imp-popover.swarm-rx-picker[open]")) && document.activeElement?.classList.contains("swarm-rx-search")'), true, 'picker mounted & focused inside modal dialog');
      await sendKey(cdp!, 'Escape', 'Escape', 27);
      await wait(30);
      assert.deepEqual(await cdp!.eval<boolean[]>('[!document.querySelector(".swarm-rx-picker"), Boolean(document.getElementById("t408-dlg")?.open), document.activeElement?.id === "t408-dlg-btn"]'), [true, true, true], '1st Escape closes only picker inside dialog');
      await sendKey(cdp!, 'Escape', 'Escape', 27);
      await wait(30);
      assert.equal(await cdp!.eval<boolean>('!document.getElementById("t408-dlg")?.open'), true, '2nd Escape closes dialog');
      await cdp!.eval('window.__t408.dAc.abort(); window.__t408.dlg.remove();');
      assert.deepEqual(diffResidue(baseDesk, await captureResidue(cdp!, undefined, undefined, '#t408-trig')), [], 'post-dialog zero residue');

      await cdp!.eval(`(async () => {
        const { ctrl, trig } = window.__t408;
        const omni = document.createElement('imp-omnibox');
        omni.id = 't408-omni';
        omni.providers = [{ id: 't408.slash', triggers: ['/'], query: () => [{ id: 'help', label: 'Help' }] }];
        document.getElementById('stage').appendChild(omni);
        omni.focus();
        omni.inputElement.value = '/he';
        omni.inputElement.setSelectionRange(3, 3);
        omni.inputElement.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 40));
        ctrl.openPicker('t408-m1', trig, { returnFocus: trig });
        window.__t408.omni = omni;
      })()`);
      assert.equal(await cdp!.eval<boolean>('Boolean(window.__t408.omni.popupOpen && document.querySelector("imp-popover.swarm-rx-picker[open]"))'), true, 'omnibox popup and picker both open');
      await sendKey(cdp!, 'Escape', 'Escape', 27);
      await wait(30);
      assert.deepEqual(await cdp!.eval<[boolean, boolean, string, boolean]>('[!document.querySelector(".swarm-rx-picker"), window.__t408.omni.popupOpen, window.__t408.omni.value, document.activeElement?.id === "t408-trig"]'), [true, true, '/he', true], '1st Escape closes picker, keeping omnibox popup & draft intact');
      await cdp!.eval('window.__t408.omni.remove();');

      // 2. Mobile 375x812 & 443x862: <imp-sheet>, >=44px coarse hit boxes, safe-area/VK clamp, scrim/close/swipe/Escape dismiss.
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      for (const [vw, vh] of [[375, 812], [443, 862]] as const) {
        await setViewport(cdp!, vw, vh, true);
        const baseMob = await captureResidue(cdp!, undefined, undefined, '#t408-trig');
        const mob = await cdp!.eval<{
          barMin: number;
          barOverflow: number;
          tag: string;
          modal: string | null;
          state: string | undefined;
          overflow: number;
          handle: { w: number; h: number; x: number; y: number };
          close: { w: number; h: number; x: number; y: number };
          tone: { w: number; h: number };
          tab: { w: number; h: number };
          item: { w: number; h: number };
          searchH: number;
          vkTop: number;
          vkBottom: number;
          underPt: { x: number; y: number };
        }>(`(async () => {
          const { ctrl, trig, underBtn } = window.__t408;
          document.documentElement.dataset.motion = 'reduce';
          ctrl.openQuickBar('t408-m1', trig, { returnFocus: trig });
          const barBtns = Array.from(document.querySelectorAll('.swarm-rx-bar button')).map((b) => b.getBoundingClientRect());
          const barMin = Math.min(...barBtns.flatMap((r) => [r.width, r.height]));
          const barR = document.querySelector('.swarm-rx-bar').getBoundingClientRect();
          const barOverflow = Math.max(0, barR.right - window.innerWidth, -barR.left);
          ctrl.openPicker('t408-m1', trig, { returnFocus: trig });
          const p = document.querySelector('.swarm-rx-picker');
          const state = p.dataset.state;
          const box = (el) => { const r = el.getBoundingClientRect(); return { w: r.width, h: r.height, x: r.left + r.width / 2, y: r.top + r.height / 2 }; };
          const handle = box(p.querySelector('.imp-sheet-handle'));
          const close = box(p.querySelector('.imp-sheet-close'));
          const tone = box(p.querySelector('.swarm-rx-tone-btn'));
          const tab = box(p.querySelector('.swarm-rx-tab'));
          const item = box(p.querySelector('.swarm-rx-item'));
          const searchH = p.querySelector('.swarm-rx-search-wrap').getBoundingClientRect().height;
          const overflow = document.documentElement.scrollWidth - window.innerWidth;

          document.documentElement.style.setProperty('--imp-inset-top', '24px');
          document.documentElement.style.setProperty('--imp-inset-bottom', '34px');
          document.documentElement.style.setProperty('--imp-inset-kb', '240px');
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(r));
          const vr = p.getBoundingClientRect();
          document.documentElement.style.removeProperty('--imp-inset-top');
          document.documentElement.style.removeProperty('--imp-inset-bottom');
          document.documentElement.style.removeProperty('--imp-inset-kb');
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(r));
          const ur = underBtn.getBoundingClientRect();
          return {
            barMin, barOverflow, tag: p.tagName, modal: p.getAttribute('aria-modal'), state, overflow,
            handle, close, tone, tab, item, searchH,
            vkTop: vr.top, vkBottom: vr.bottom,
            underPt: { x: ur.left + ur.width / 2, y: ur.top + ur.height / 2 },
          };
        })()`);
        assert.equal(mob.tag, 'IMP-SHEET', `${vw}x${vh}: sheet tag`);
        assert.equal(mob.modal, 'true', `${vw}x${vh}: aria-modal`);
        assert.equal(mob.state, 'open', `${vw}x${vh}: 0ms reduced-motion sheet settle`);
        assert.ok(mob.overflow <= 0 && mob.barOverflow <= 0, `${vw}x${vh}: 0px overflow (${mob.overflow}, ${mob.barOverflow})`);
        assert.ok(mob.barMin >= 44, `${vw}x${vh}: quick bar button <44px (${mob.barMin})`);
        assert.ok(mob.handle.w >= 44 && mob.handle.h >= 44, `${vw}x${vh}: handle <44px ${JSON.stringify(mob.handle)}`);
        assert.ok(mob.close.w >= 44 && mob.close.h >= 44, `${vw}x${vh}: close <44px ${JSON.stringify(mob.close)}`);
        assert.ok(mob.tone.w >= 44 && mob.tone.h >= 44, `${vw}x${vh}: tone <44px ${JSON.stringify(mob.tone)}`);
        assert.ok(mob.tab.w >= 44 && mob.tab.h >= 44, `${vw}x${vh}: tab <44px ${JSON.stringify(mob.tab)}`);
        assert.ok(mob.item.w >= 44 && mob.item.h >= 44, `${vw}x${vh}: item <44px ${JSON.stringify(mob.item)}`);
        assert.ok(mob.searchH >= 44, `${vw}x${vh}: search <44px (${mob.searchH})`);
        assert.ok(mob.vkTop >= 23 && mob.vkBottom <= vh - 34 - 240 + 1, `${vw}x${vh}: VK/safe-area clamp [${mob.vkTop}, ${mob.vkBottom}]`);

        // (a) Scrim tap closes without click-through and restores focus.
        const clicksBefore = await cdp!.eval<number>('window.__t408.getUnderClicks()');
        await dispatchPointerTap(cdp!, mob.underPt, 'touch');
        await wait(60);
        assert.equal(await cdp!.eval<boolean>('!document.querySelector(".swarm-rx-picker") && document.activeElement?.id === "t408-trig"'), true, `${vw}x${vh}: scrim tap closes & restores focus`);
        assert.equal(await cdp!.eval<number>('window.__t408.getUnderClicks()'), clicksBefore, `${vw}x${vh}: scrim swallows click-through`);
        assert.deepEqual(diffResidue(baseMob, await captureResidue(cdp!, undefined, undefined, '#t408-trig')), [], `${vw}x${vh}: post-scrim zero residue`);

        // (b) Close button tap.
        await cdp!.eval('window.__t408.ctrl.openPicker("t408-m1", window.__t408.trig, { returnFocus: window.__t408.trig })');
        await dispatchPointerTap(cdp!, { x: mob.close.x, y: mob.close.y }, 'touch');
        await wait(60);
        assert.equal(await cdp!.eval<boolean>('!document.querySelector(".swarm-rx-picker") && document.activeElement?.id === "t408-trig"'), true, `${vw}x${vh}: close button closes & restores focus`);

        // (c) Swipe-down on drag handle.
        await cdp!.eval('window.__t408.ctrl.openPicker("t408-m1", window.__t408.trig, { returnFocus: window.__t408.trig })');
        await dispatchTouchSwipe(cdp!, { x: mob.handle.x, y: mob.handle.y }, { x: mob.handle.x, y: Math.min(vh - 4, mob.handle.y + 300) });
        await wait(80);
        assert.equal(await cdp!.eval<boolean>('!document.querySelector(".swarm-rx-picker") && document.activeElement?.id === "t408-trig"'), true, `${vw}x${vh}: swipe closes & restores focus`);
        assert.deepEqual(diffResidue(baseMob, await captureResidue(cdp!, undefined, undefined, '#t408-trig')), [], `${vw}x${vh}: post-swipe zero residue`);

        // (d) Synthetic + real Escape.
        await cdp!.eval('window.__t408.ctrl.openPicker("t408-m1", window.__t408.trig, { returnFocus: window.__t408.trig }); document.querySelector(".swarm-rx-search").dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));');
        assert.equal(await cdp!.eval<boolean>('!document.querySelector(".swarm-rx-picker") && document.activeElement?.id === "t408-trig"'), true, `${vw}x${vh}: synthetic Escape closes sheet`);
        await cdp!.eval('window.__t408.ctrl.openPicker("t408-m1", window.__t408.trig, { returnFocus: window.__t408.trig })');
        await sendKey(cdp!, 'Escape', 'Escape', 27);
        await wait(40);
        assert.equal(await cdp!.eval<boolean>('!document.querySelector(".swarm-rx-picker") && document.activeElement?.id === "t408-trig"'), true, `${vw}x${vh}: real Escape closes sheet`);
        assert.deepEqual(diffResidue(baseMob, await captureResidue(cdp!, undefined, undefined, '#t408-trig')), [], `${vw}x${vh}: post-Escape zero residue`);
      }
    } finally {
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.eval(`(() => {
        const t = window.__t408;
        t?.dAc?.abort(); t?.dlg?.remove(); t?.omni?.remove();
        t?.ac?.abort(); t?.h?.destroy();
        document.getElementById('stage').replaceChildren();
        document.documentElement.dir = 'ltr';
        document.documentElement.dataset.motion = 'full';
        for (const k of ['--imp-reserve-start', '--imp-inset-top', '--imp-inset-bottom', '--imp-inset-kb']) document.documentElement.style.removeProperty(k);
        delete window.__t408;
      })()`);
    }
    await wait(30);
    assert.equal((await cdp!.eval<number>('window.__w4Stats().globalListeners')) - beforeListeners, 0, 'zero leaked global listeners');
  });

  it('10. task-6338: zero horizontal scroll & unclipped right column at 851x785 (dpr=2.44, fine+coarse, w/ #pane-rail), 768/1280/1440, and 375x812 mobile >=44px targets', async () => {
    assert.ok(cdp && server);
    const shotDir = process.env['IMP_SHOT_DIR']?.trim() ?? '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      const { mkdirSync, writeFileSync } = await import('node:fs');
      mkdirSync(shotDir, { recursive: true });
      const { data } = await cdp!.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(data, 'base64'));
    };

    mockCatalog = {
      models: [
        { id: 'alpha-ultra-long-reasoning-model-v4-preview', label: 'Alpha Ultra Long v4', source_plugin: 'models', provider: 'local' },
        { id: 'beta-fast-v2', label: 'Beta Fast v2', source_plugin: 'models', provider: 'local' },
        { id: 'gamma-coder-v1', label: 'Gamma Coder', source_plugin: 'ext_coder', provider: 'remote' },
      ],
      default_model: 'beta-fast-v2',
      source_plugins: ['ext_coder', 'models'],
    };

    const cases: Array<{ name: string; w: number; h: number; dpr: number; coarse: boolean; rail: number; mobile: boolean; shot?: boolean }> = [
      { name: '851x785-fine-rail56', w: 851, h: 785, dpr: 2.44, coarse: false, rail: 56, mobile: false, shot: true },
      { name: '851x785-coarse-rail56', w: 851, h: 785, dpr: 2.44, coarse: true, rail: 56, mobile: true, shot: true },
      { name: '851x785-coarse-rail220', w: 851, h: 785, dpr: 2.44, coarse: true, rail: 220, mobile: true, shot: true },
      { name: '851x785-fine-rail0', w: 851, h: 785, dpr: 2.44, coarse: false, rail: 0, mobile: false },
      { name: '768x1024-coarse-rail56', w: 768, h: 1024, dpr: 2, coarse: true, rail: 56, mobile: true },
      { name: '1280x800-fine-rail56', w: 1280, h: 800, dpr: 1, coarse: false, rail: 56, mobile: false, shot: true },
      { name: '1440x900-fine-rail220', w: 1440, h: 900, dpr: 1, coarse: false, rail: 220, mobile: false, shot: true },
      { name: '443x862-coarse-mobile', w: 443, h: 862, dpr: 2, coarse: true, rail: 0, mobile: true, shot: true },
      { name: '375x812-coarse-mobile', w: 375, h: 812, dpr: 2, coarse: true, rail: 0, mobile: true, shot: true },
    ];

    try {
      for (const tc of cases) {
        await cdp!.send('Emulation.setDeviceMetricsOverride', {
          width: tc.w, height: tc.h, deviceScaleFactor: tc.dpr, mobile: tc.mobile,
        });
        await cdp!.send(
          'Emulation.setTouchEmulationEnabled',
          tc.coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false },
        );
        await cdp!.send('Emulation.setEmulatedMedia', {
          features: tc.coarse
            ? [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }]
            : [{ name: 'pointer', value: 'fine' }, { name: 'any-pointer', value: 'fine' }],
        });

        const res = await cdp!.eval<{
          isCoarseMatch: boolean;
          docOverflow: number;
          wrapOverflow: number;
          listHidden: boolean;
          listOverflow: number;
          hasTable: boolean;
          rowCount: number;
          clipped: string[];
          layoutIssues: string[];
          minBtnW: number;
          minBtnH: number;
          addBtnW: number;
          addBtnH: number;
          addBtnText: string;
          addBtnLabel: string;
          addBtnTitle: string;
          addBtnIconOnly: boolean;
          minRowH: number;
          reviewerWork: string;
          reviewerIdle: string;
          offlineWork: string;
          leadAria: string;
          errors: string[];
        }>(`(async () => {
          if (!window.__w4Errors) {
            window.__w4Errors = [];
            window.addEventListener('error', (e) => window.__w4Errors.push('error:' + e.message));
            window.addEventListener('unhandledrejection', (e) => window.__w4Errors.push('rejection:' + String(e.reason)));
          }
          window.__w4Errors.length = 0;
          const { createHarness } = window.__w4;
          const stage = document.getElementById('stage');
          stage.replaceChildren();
          window.history.replaceState({}, '', '/?view=agents');
          const now = Date.now();
          const nodes = [
            {
              id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], owner: 'human:owner',
              body: { spec: { role: 'lead', model: 'alpha-ultra-long-reasoning-model-v4-preview' }, meta: { status: 'working', active_turn: true, active_form: 'Coordinating multi-plugin verification across all viewports' }, heartbeat_ms: now - 3_000 },
              version: 2, created_at: now - 60_000, updated_at: now - 3_000, deleted: false,
            },
            {
              id: 'agent:worker-very-long-identifier-for-truncation-check', tags: ['actor', 'agent', 'role:worker'], owner: 'human:owner',
              body: { spec: { role: 'worker', model: 'beta-fast-v2' }, meta: { status: 'blocked', error: 'Waiting on extremely long upstream dependency approval message' }, heartbeat_ms: now - 45_000 },
              version: 2, created_at: now - 90_000, updated_at: now - 45_000, deleted: false,
            },
            {
              id: 'agent:reviewer', tags: ['actor', 'agent', 'role:reviewer'], owner: 'human:owner',
              body: { spec: { role: 'reviewer', model: 'gamma-coder-v1' }, meta: { status: 'idle' }, heartbeat_ms: now - 12_000 },
              version: 1, created_at: now - 120_000, updated_at: now - 12_000, deleted: false,
            },
            {
              id: 'agent:worker-old', tags: ['actor', 'agent', 'role:worker', 'offline'], owner: 'human:owner',
              body: { spec: { role: 'worker', model: 'retired-model-slug-v0' }, meta: { status: 'offline' }, heartbeat_ms: now - 3_600_000 },
              version: 1, created_at: now - 7_200_000, updated_at: now - 3_600_000, deleted: false,
            },
          ];
          if (${tc.rail} > 0) {
            const rail = document.createElement('aside');
            rail.id = 'pane-rail';
            rail.style.cssText = 'flex:0 0 ${tc.rail}px;inline-size:${tc.rail}px;block-size:100%;border-inline-end:1px solid var(--imp-border-subtle);background:var(--imp-surface-1);';
            stage.append(rail);
          }
          const host = document.createElement('div');
          host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
          stage.append(host);
          const h = createHarness({ nodes, edges: [], now: () => now, tickMs: 0 });
          const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
          window.__t6338Cleanup = () => { m.unmount(); h.destroy(); stage.replaceChildren(); };
          await new Promise((r) => setTimeout(r, 120));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

          const wrap = host.querySelector('.swarm-agents');
          const list = host.querySelector('imp-list.swarm-agents-list');
          const clipped = [];
          const layoutIssues = [];
          let minBtnW = Infinity;
          let minBtnH = Infinity;
          let minRowH = Infinity;
          const addBtn = host.querySelector('[data-action="add-agent"]');
          let addBtnW = 0;
          let addBtnH = 0;
          if (addBtn) {
            const ar = addBtn.getBoundingClientRect();
            addBtnW = ar.width;
            addBtnH = ar.height;
            minBtnW = Math.min(minBtnW, ar.width);
            minBtnH = Math.min(minBtnH, ar.height);
            if (ar.right > window.innerWidth + 0.5) clipped.push('add-agent right=' + ar.right);
            const search = host.querySelector('.swarm-agents-search');
            if (search) {
              const sr = search.getBoundingClientRect();
              if (Math.abs((sr.top + sr.height / 2) - (ar.top + ar.height / 2)) > 2) {
                clipped.push('add-agent-misaligned:' + ar.top.toFixed(1) + ' vs ' + sr.top.toFixed(1));
              }
            }
          }
          const listR = list.getBoundingClientRect();
          const rows = Array.from(list.querySelectorAll('.swarm-agent-row'));
          for (const row of rows) {
            const id = row.dataset.agentId || '?';
            const r = row.getBoundingClientRect();
            minRowH = Math.min(minRowH, r.height);
            if (r.right > listR.right + 0.5 || r.right > window.innerWidth + 0.5) clipped.push(id + ':row>vw');
            // Strict 3-column, 2-line geometry: avatar | (attrs + work) | single ⋯ button; zero status pills.
            const visibleCols = Array.from(row.children).filter((c) => getComputedStyle(c).display !== 'none');
            if (visibleCols.length !== 3) layoutIssues.push(id + ':cols=' + visibleCols.length);
            if (row.querySelector('.swarm-agent-state, imp-badge[variant="dot"]')) layoutIssues.push(id + ':status-pill');
            const av = row.querySelector('.swarm-agent-avatar');
            const main = row.querySelector('.swarm-agent-main');
            const attrs = row.querySelector('.swarm-agent-attrs');
            const work = row.querySelector('.swarm-agent-work');
            const trail = row.querySelector('.swarm-agent-row-actions');
            if (!av || av.children.length !== 1 || av.firstElementChild.tagName !== 'IMP-AVATAR') layoutIssues.push(id + ':left-slot');
            if (!av?.getAttribute('aria-label')) layoutIssues.push(id + ':missing-status-aria');
            if (!trail || trail.children.length !== 1 || trail.firstElementChild.dataset.action !== 'agent-menu') layoutIssues.push(id + ':right-slot');
            const avR = av.getBoundingClientRect();
            const mR = main.getBoundingClientRect();
            const aR = attrs.getBoundingClientRect();
            const wR = work.getBoundingClientRect();
            const tR = trail.getBoundingClientRect();
            if (avR.right > mR.left + 0.5 || mR.right > tR.left + 0.5) layoutIssues.push(id + ':col-overlap');
            // Avatar and ⋯ straddle/center vertically across both stacked lines.
            const mainMid = mR.top + mR.height / 2;
            if (Math.abs((avR.top + avR.height / 2) - mainMid) > 2) layoutIssues.push(id + ':avatar-not-centered');
            if (Math.abs((tR.top + tR.height / 2) - mainMid) > 2) layoutIssues.push(id + ':menu-not-centered');
            if (wR.top < aR.bottom - 1) layoutIssues.push(id + ':lines-overlap');
            if (Math.abs(wR.width - mR.width) > 1.5) layoutIssues.push(id + ':work-not-full-width:' + wR.width + 'vs' + mR.width);
            if (aR.height > 32 || wR.height > 28) layoutIssues.push(id + ':line-wrapped:' + aR.height + '/' + wR.height);
            // Line 1 order: name, type, model (single line, no wrapping).
            const attrKids = Array.from(attrs.children).filter((c) => getComputedStyle(c).display !== 'none');
            const attrClasses = attrKids.map((c) => c.className).join(',');
            if (attrClasses !== 'swarm-agent-id,swarm-agent-type,swarm-agent-model') layoutIssues.push(id + ':attr-order=' + attrClasses);
            for (let i = 1; i < attrKids.length; i++) {
              const prev = attrKids[i - 1].getBoundingClientRect();
              const cur = attrKids[i].getBoundingClientRect();
              if (cur.left < prev.right - 0.5) layoutIssues.push(id + ':attr-overlap');
              if (Math.abs((cur.top + cur.height / 2) - (prev.top + prev.height / 2)) > 4) layoutIssues.push(id + ':attr-wrap');
            }
            for (const b of trail.querySelectorAll('imp-button')) {
              const br = b.getBoundingClientRect();
              minBtnW = Math.min(minBtnW, br.width);
              minBtnH = Math.min(minBtnH, br.height);
              if (br.right > r.right + 0.5 || br.right > listR.right + 0.5) clipped.push(id + ':menu>row');
            }
            const qBtn = row.querySelector('[data-action="open-model-quota"]');
            if (qBtn) {
              const qr = qBtn.getBoundingClientRect();
              if (qr.right > mR.right + 0.5) clipped.push(id + ':quota>main');
            }
          }
          const revWorkEl = list.querySelector('.swarm-agent-row[data-agent-id="reviewer"] .swarm-agent-work');
          const offWorkEl = list.querySelector('.swarm-agent-row[data-agent-id="worker-old"] .swarm-agent-work');
          const leadAv = list.querySelector('.swarm-agent-row[data-agent-id="lead"] .swarm-agent-avatar');
          return {
            isCoarseMatch: window.matchMedia('(any-pointer: coarse), (pointer: coarse)').matches,
            docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            wrapOverflow: wrap.scrollWidth - wrap.clientWidth,
            listHidden: list.hidden,
            listOverflow: list.scrollWidth - list.clientWidth,
            hasTable: Boolean(host.querySelector('imp-table')),
            rowCount: rows.length,
            clipped,
            layoutIssues,
            minBtnW: Number.isFinite(minBtnW) ? minBtnW : 0,
            minBtnH: Number.isFinite(minBtnH) ? minBtnH : 0,
            addBtnW,
            addBtnH,
            addBtnText: (addBtn?.textContent || '').trim(),
            addBtnLabel: addBtn?.getAttribute('aria-label') || '',
            addBtnTitle: addBtn?.getAttribute('title') || '',
            addBtnIconOnly: Boolean(addBtn?.hasAttribute('icon-only')),
            minRowH: Number.isFinite(minRowH) ? minRowH : 0,
            reviewerWork: (revWorkEl?.textContent || '').trim(),
            reviewerIdle: revWorkEl?.dataset.idle || '',
            offlineWork: (offWorkEl?.textContent || '').trim(),
            leadAria: leadAv?.getAttribute('aria-label') || '',
            errors: [...window.__w4Errors],
          };
        })()`);

        if (tc.shot) await saveShot(tc.name);
        await cdp!.eval('window.__t6338Cleanup?.(); delete window.__t6338Cleanup;');

        assert.deepEqual(res.errors, [], `${tc.name}: unexpected errors`);
        assert.equal(res.isCoarseMatch, tc.coarse, `${tc.name}: coarse media query match`);
        assert.ok(res.docOverflow <= 0, `${tc.name}: docOverflow=${res.docOverflow}`);
        assert.ok(res.wrapOverflow <= 0, `${tc.name}: wrapOverflow=${res.wrapOverflow}`);
        assert.equal(res.hasTable, false, `${tc.name}: legacy imp-table removed`);
        assert.equal(res.listHidden, false, `${tc.name}: unified 2-line list visible`);
        assert.ok(res.listOverflow <= 0, `${tc.name}: listOverflow=${res.listOverflow}`);
        assert.equal(res.rowCount, 4, `${tc.name}: expected 4 rows`);
        if (tc.coarse || tc.w < 768) {
          assert.ok(res.minRowH >= 44, `${tc.name}: row height ${res.minRowH} < 44`);
        } else {
          assert.ok(res.minRowH >= 34 && res.minRowH <= 40, `${tc.name}: desktop row height ${res.minRowH} outside 34..40`);
        }
        assert.deepEqual(res.clipped, [], `${tc.name}: clipped elements`);
        assert.deepEqual(res.layoutIssues, [], `${tc.name}: 3-col 2-line layout issues`);
        assert.equal(res.reviewerWork, 'Idle', `${tc.name}: idle agent shows Idle`);
        assert.equal(res.reviewerIdle, 'true', `${tc.name}: idle work line marked data-idle=true`);
        assert.equal(res.offlineWork, 'Idle', `${tc.name}: offline agent with no work shows Idle`);
        assert.equal(res.leadAria, '@lead, Working', `${tc.name}: avatar carries accessible status label`);
        assert.equal(res.addBtnIconOnly, true, `${tc.name}: add-agent must be icon-only`);
        assert.equal(res.addBtnText, '', `${tc.name}: add-agent must have zero visible text`);
        assert.equal(res.addBtnLabel, 'New agent', `${tc.name}: add-agent aria-label`);
        assert.equal(res.addBtnTitle, 'New agent', `${tc.name}: add-agent title`);
        assert.ok(res.addBtnW > 0 && Math.abs(res.addBtnW - res.addBtnH) <= 1, `${tc.name}: add-agent must be square (${res.addBtnW}x${res.addBtnH})`);
        if (tc.coarse || tc.w < 768) {
          assert.ok(res.minBtnW >= 43.5 && res.minBtnH >= 43.5, `${tc.name}: touch target ${res.minBtnW}x${res.minBtnH} < 44x44`);
          assert.ok(res.addBtnW >= 43.5 && res.addBtnH >= 43.5, `${tc.name}: add-agent touch target ${res.addBtnW}x${res.addBtnH} < 44x44`);
        }
      }
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await setViewport(cdp!, 1280, 800, false);
      mockCatalog = { models: [], default_model: null, source_plugins: [] };
    }
  });

  it('11. task-6338: Agents CRUD round-trip, inline model switcher, plugin-catalog dedupe/disable/empty state, detail Edit & active Delete', async () => {
    assert.ok(cdp && server);
    const shotDir = process.env['IMP_SHOT_DIR']?.trim() ?? '';
    await setViewport(cdp!, 1280, 800, false);
    const now = Date.now();
    mockAgentCalls.length = 0;
    mockAgents.clear();
    mockAgents.set('worker1', {
      id: 'worker1',
      actor_id: 'agent:worker1',
      tags: ['actor', 'agent', 'role:worker', 'model:m-shared', 'standing'],
      spec: { role: 'worker', model: 'm-shared', keep_alive: true },
      meta: { status: 'working', active_turn: true, active_form: 'Running tests' },
      heartbeat_ms: now - 2_000,
      version: 1,
      updated_at: now - 2_000,
      offline: false,
    });
    mockCatalog = {
      models: [
        { id: 'm-shared', label: 'Shared Model', source_plugin: 'models', provider: 'local', sources: ['ext_alpha', 'models'] },
        { id: 'm-shared', label: 'm-shared', source_plugin: 'ext_alpha', provider: 'local' },
        { id: 'm-ext', label: 'Ext Model', source_plugin: 'ext_alpha', provider: 'alpha' },
      ],
      default_model: 'm-shared',
      source_plugins: ['ext_alpha', 'models'],
    };

    const seedNodes = () => [...mockAgents.values()].map((a) => ({
      id: String(a['actor_id']),
      tags: a['tags'],
      owner: 'human:owner',
      body: { spec: a['spec'], meta: a['meta'], ...(a['heartbeat_ms'] ? { heartbeat_ms: a['heartbeat_ms'] } : {}) },
      version: a['version'],
      created_at: now - 10_000,
      updated_at: a['updated_at'],
      deleted: false,
    }));

    try {
      const part1 = await cdp!.eval<{
        optionValues: string[];
        invalidErrors: boolean[];
        createdVisible: boolean;
        switchedValue: string;
        errors: string[];
      }>(`(async () => {
        if (!window.__w4Errors) {
          window.__w4Errors = [];
          window.addEventListener('error', (e) => window.__w4Errors.push('error:' + e.message));
          window.addEventListener('unhandledrejection', (e) => window.__w4Errors.push('rejection:' + String(e.reason)));
        }
        window.__w4Errors.length = 0;
        const { createHarness } = window.__w4;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=agents');
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        const h = createHarness({
          nodes: ${JSON.stringify(seedNodes())},
          edges: [
            { src: 'task-1', kind: 'assigned_to', dst: 'agent:worker1' },
            { src: 'task-2', kind: 'review_by', dst: 'agent:worker1' },
          ],
          now: () => ${now},
          tickMs: 0,
        });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        window.__t6338 = { h, m, host };
        await wait(120);

        // Live SSE update preserves row, ⋯ button, focus, and open inline model select (preserveDom).
        const w1RowBefore = host.querySelector('.swarm-agent-row[data-agent-id="worker1"]');
        const w1MenuBefore = w1RowBefore.querySelector('[data-action="agent-menu"]');
        const sel = host.querySelector('imp-select[data-action="change-agent-model"][data-agent-id="worker1"]');
        sel.show();
        await wait(30);
        h.state.patchNodeBody('agent:worker1', { meta: { status: 'working', active_turn: true, active_form: 'Running SSE check' } });
        await wait(60);
        if (host.querySelector('.swarm-agent-row[data-agent-id="worker1"]') !== w1RowBefore) throw new Error('row remounted on SSE');
        if (w1RowBefore.querySelector('[data-action="agent-menu"]') !== w1MenuBefore) throw new Error('menu btn remounted on SSE');
        if (!sel.open || host.querySelector('imp-select[data-agent-id="worker1"]') !== sel) throw new Error('open model select lost on SSE');
        if ((w1RowBefore.querySelector('.swarm-agent-work')?.textContent || '').trim() !== 'Running SSE check') throw new Error('work line not patched in place');
        sel.hide();
        await wait(30);

        // Inline model picker has deduped options from both plugins.
        const optionValues = Array.from(sel.querySelectorAll('[role="option"]')).map((o) => o.dataset.value);

        // Inline switch worker1 -> m-ext.
        sel.selectValue('m-ext');
        await wait(120);
        const selAfter = host.querySelector('imp-select[data-action="change-agent-model"][data-agent-id="worker1"]');
        const switchedValue = selAfter.value;

        // Open Create dialog & verify fail-closed inline validation on invalid/duplicate IDs.
        host.querySelector('[data-action="add-agent"]').click();
        await wait(80);
        const dlg = host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const idInp = dlg.querySelector('[data-field="id"]');
        const submitBtn = dlg.querySelector('[data-action="submit-agent-form"]');
        const errBox = dlg.querySelector('[data-part="form-error"]');
        const invalidErrors = [];
        for (const bad of ['bad id', '@w2', 'agent:w2', 'system', 'worker1']) {
          idInp.value = bad;
          submitBtn.click();
          await wait(30);
          invalidErrors.push(dlg.open && !errBox.hidden && (errBox.textContent || '').trim().length > 0);
        }

        // Valid create.
        idInp.value = 'worker-new';
        dlg.querySelector('[data-field="role"]').value = 'reviewer';
        dlg.querySelector('[data-field="model"]').value = 'm-ext';
        dlg.querySelector('[data-field="display_name"]').value = 'New Reviewer';
        dlg.querySelector('[data-field="tags"]').value = 'rust, ui';
        submitBtn.click();
        await wait(120);
        const createdVisible = !dlg.open && Boolean(host.querySelector('imp-select[data-agent-id="worker-new"]'));
        return { optionValues, invalidErrors, createdVisible, switchedValue, errors: [...window.__w4Errors] };
      })()`);

      assert.deepEqual(part1.errors, []);
      assert.deepEqual(part1.optionValues.sort(), ['m-ext', 'm-shared'], 'overlapping plugin models deduped');
      assert.equal(part1.switchedValue, 'm-ext', 'inline model switch updates immediately');
      assert.deepEqual(part1.invalidErrors, [true, true, true, true, true], 'all invalid/duplicate IDs rejected inline');
      assert.equal(part1.createdVisible, true, 'created agent appears immediately without reload');
      assert.equal((mockAgents.get('worker1')!['meta'] as Record<string, unknown>)['active_turn'], true, 'live active_turn preserved');
      assert.equal(mockAgents.get('worker1')!['heartbeat_ms'], now - 2_000, 'live heartbeat preserved');

      // Simulated reload (fresh unmount + remount from persisted backend records) keeps switched model & created agent.
      const reloaded = await cdp!.eval<{ w1Model: string; wNewModel: string }>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { createHarness } = window.__w4;
        window.__t6338.m.unmount();
        window.__t6338.h.destroy();
        const host = window.__t6338.host;
        const h = createHarness({
          nodes: ${JSON.stringify(seedNodes())},
          edges: [
            { src: 'task-1', kind: 'assigned_to', dst: 'agent:worker1' },
            { src: 'task-2', kind: 'review_by', dst: 'agent:worker1' },
          ],
          now: () => ${now},
          tickMs: 0,
        });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        window.__t6338 = { h, m, host };
        await wait(120);
        return {
          w1Model: host.querySelector('imp-select[data-agent-id="worker1"]')?.value ?? '',
          wNewModel: host.querySelector('imp-select[data-agent-id="worker-new"]')?.value ?? '',
        };
      })()`);
      assert.equal(reloaded.w1Model, 'm-ext', 'switched model survives reload');
      assert.equal(reloaded.wNewModel, 'm-ext', 'created agent survives reload');

      // Disable ext_alpha -> m-ext disappears for new picks, stays visible as (unregistered) on worker1 & worker-new!
      mockCatalog = {
        models: [{ id: 'm-shared', label: 'Shared Model', source_plugin: 'models', provider: 'local' }],
        default_model: 'm-shared',
        source_plugins: ['models'],
      };
      const part2 = await cdp!.eval<{
        w1Label: string;
        detailEditVisible: boolean;
        reservedTagRejected: boolean;
        editSaved: boolean;
      }>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { h, host, m } = window.__t6338;
        // Real ctx.state plugins table update (no synthetic DOM event).
        h.state.setTableRows('plugins', [{ table: 'plugins', pk: 'ext_alpha', version: 2, fields: { enabled: 0 } }]);
        await wait(120);
        const w1Sel = host.querySelector('imp-select[data-agent-id="worker1"]');
        const w1Label = (w1Sel.querySelector('.imp-select-value')?.textContent || '').trim();

        // Open Agent Detail for worker-new and click Edit -> dialog must remain visible in data-mode="detail"!
        m.paramsSig.set({ view: 'agents', agent: 'worker-new' });
        await wait(100);
        host.querySelector('.swarm-agent-detail [data-action="edit-agent"]').click();
        await wait(100);
        const dlg = host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const detailEditVisible = dlg.open && getComputedStyle(dlg).display !== 'none';
        const tagsInp = dlg.querySelector('[data-field="tags"]');
        const errBox = dlg.querySelector('[data-part="form-error"]');
        tagsInp.value = 'role:lead';
        dlg.querySelector('[data-action="submit-agent-form"]').click();
        await wait(40);
        const reservedTagRejected = dlg.open && !errBox.hidden;

        tagsInp.value = 'docs';
        dlg.querySelector('[data-field="display_name"]').value = 'Updated Reviewer';
        dlg.querySelector('[data-action="submit-agent-form"]').click();
        await wait(120);
        const editSaved = !dlg.open;
        m.paramsSig.set({ view: 'agents', agent: '' });
        await wait(100);
        return { w1Label, detailEditVisible, reservedTagRejected, editSaved };
      })()`);

      assert.match(part2.w1Label, /m-ext \(unregistered\)/, 'unregistered current model stays visible');
      assert.equal(part2.detailEditVisible, true, 'Edit dialog must be visible from Agent Detail');
      assert.equal(part2.reservedTagRejected, true, 'reserved tag rejected inline');
      assert.equal(part2.editSaved, true, 'Edit saves cleanly while keeping unregistered model');
      assert.equal((mockAgents.get('worker-new')!['spec'] as Record<string, unknown>)['model'], 'm-ext');
      assert.equal((mockAgents.get('worker-new')!['spec'] as Record<string, unknown>)['display_name'], 'Updated Reviewer');

      // Disable ALL model plugins -> inline dropdown disabled with empty hint, keeps existing model visible.
      mockCatalog = { models: [], default_model: null, source_plugins: [] };
      const part3 = await cdp!.eval<{
        selDisabled: boolean;
        selEmptyAttr: string;
        selLabel: string;
        createPlaceholder: string;
        createDisabled: boolean;
        activeWarnShown: boolean;
        confirmInitiallyDisabled: boolean;
        w1Removed: boolean;
        wNewRemoved: boolean;
        errors: string[];
      }>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { host } = window.__t6338;
        // SSE domain_rev invalidation for models (replaces full TableQuery('models') dump).
        document.dispatchEvent(new CustomEvent('imp-domain-rev', {
          detail: { storeId: 'default', storeUid: 'u1', asOfSeq: 2, domains: ['models'], viewerDomains: [], resync: false },
        }));
        await wait(120);
        const w1Sel = host.querySelector('imp-select[data-agent-id="worker1"]');
        const selDisabled = w1Sel.disabled;
        const selEmptyAttr = w1Sel.dataset.emptyCatalog;
        const selLabel = (w1Sel.querySelector('.imp-select-value')?.textContent || '').trim();

        host.querySelector('[data-action="add-agent"]').click();
        await wait(80);
        const formDlg = host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const cSel = formDlg.querySelector('[data-field="model"]');
        const createPlaceholder = cSel.placeholder;
        const createDisabled = cSel.disabled;
        formDlg.querySelector('[data-action="cancel-agent-form"]').click();
        await wait(60);

        // Delete active worker1 via row overflow menu -> requires explicit active-agent checkbox!
        host.querySelector('[data-action="agent-menu"][data-agent-id="worker1"]').click();
        await wait(80);
        const menu = host.querySelector('imp-menu[data-part="agent-row-menu"]');
        menu.invokeItem('delete');
        await wait(80);
        const delDlg = host.querySelector('imp-dialog[data-part="agent-delete-dialog"]');
        const warn = delDlg.querySelector('[data-part="active-warning"]');
        const chk = delDlg.querySelector('[data-part="confirm-active"]');
        const confirmBtn = delDlg.querySelector('[data-action="confirm-delete-agent"]');
        const activeWarnShown = delDlg.open && !warn.hidden && !chk.hidden;
        const confirmInitiallyDisabled = confirmBtn.disabled;
        chk.checked = true;
        chk.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { checked: true } }));
        await wait(40);
        confirmBtn.click();
        await wait(120);
        const w1Removed = !delDlg.open && !host.querySelector('[data-action="agent-menu"][data-agent-id="worker1"]');

        // Delete offline worker-new via row menu -> no active checkbox needed.
        host.querySelector('[data-action="agent-menu"][data-agent-id="worker-new"]').click();
        await wait(80);
        menu.invokeItem('delete');
        await wait(80);
        confirmBtn.click();
        await wait(120);
        const wNewRemoved = !delDlg.open
          && !host.querySelector('[data-action="agent-menu"][data-agent-id="worker-new"]')
          && host.querySelector('imp-list.swarm-agents-list').hidden
          && !host.querySelector('imp-state-card.swarm-agents-state').hidden;
        return {
          selDisabled, selEmptyAttr, selLabel, createPlaceholder, createDisabled,
          activeWarnShown, confirmInitiallyDisabled, w1Removed, wNewRemoved,
          errors: [...window.__w4Errors],
        };
      })()`);

      if (shotDir) {
        // Also capture the Create dialog with populated catalog for visual inspection.
        mockCatalog = {
          models: [
            { id: 'alpha-v4', label: 'Alpha v4', source_plugin: 'models', provider: 'local' },
            { id: 'gamma-coder', label: 'Gamma Coder', source_plugin: 'ext_coder', provider: 'remote' },
          ],
          default_model: 'alpha-v4',
          source_plugins: ['ext_coder', 'models'],
        };
        await cdp!.eval(`(async () => {
          window.__t6338.host.querySelector('[data-action="add-agent"]').click();
          await new Promise((r) => setTimeout(r, 120));
        })()`);
        const { mkdirSync, writeFileSync } = await import('node:fs');
        mkdirSync(shotDir, { recursive: true });
        const { data } = await cdp!.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(shotDir, 'create-dialog.png'), Buffer.from(data, 'base64'));
      }

      assert.deepEqual(part3.errors, []);
      assert.equal(part3.selDisabled, true, 'inline select disabled when 0 plugins register models');
      assert.equal(part3.selEmptyAttr, 'true');
      assert.match(part3.selLabel, /m-ext/, 'existing model preserved visually when catalog empty');
      assert.equal(part3.createDisabled, true);
      assert.equal(part3.createPlaceholder, 'No models registered');
      assert.equal(part3.activeWarnShown, true, 'active agent delete shows warning + checkbox');
      assert.equal(part3.confirmInitiallyDisabled, true, 'active delete confirm disabled until checked');
      assert.equal(part3.w1Removed, true, 'active agent removed immediately without reload');
      assert.equal(part3.wNewRemoved, true, 'offline agent removed immediately without reload');
      const w1DelCall = mockAgentCalls.find((c) => c.method === 'DELETE' && c.path === '/api/agents/worker1');
      assert.equal(w1DelCall?.search, '?force=true', 'active delete passes force=true');
      // Verify invalid creates never hit the server.
      assert.equal(mockAgentCalls.filter((c) => c.method === 'POST' && c.path === '/api/agents').length, 1);

      // P1 regressions: in-place row update, sync reconnect, pane hidden->visible,
      // stale-default clamping across async refreshCatalog(), external-delete zombie eviction,
      // recreated-agent edge preservation, and Store-switch overlay reset.
      mockCatalog = {
        models: [
          { id: 'alpha-v4', label: 'Alpha v4', source_plugin: 'models', provider: 'local' },
          { id: 'gamma-coder', label: 'Gamma Coder', source_plugin: 'ext_coder', provider: 'remote' },
        ],
        default_model: 'alpha-v4',
        source_plugins: ['ext_coder', 'models'],
      };
      const hitsBeforeRowPatch = mockCatalogHits;
      await cdp!.eval(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { h } = window.__t6338;
        // In-place row patch (does NOT republish queryTable, mirroring clients/web/core/state.ts liveQuery).
        h.state.patchTableRow('plugins', { table: 'plugins', pk: 'ext_alpha', version: 3, fields: { enabled: 1 } });
        await wait(120);
      })()`);
      assert.ok(mockCatalogHits > hitsBeforeRowPatch, 'in-place plugins row update must refresh catalog');

      const hitsBeforeReconnect = mockCatalogHits;
      await cdp!.eval(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { h } = window.__t6338;
        h.state.setOffline(true);
        await wait(40);
        h.state.setOffline(false);
        await wait(120);
      })()`);
      assert.ok(mockCatalogHits > hitsBeforeReconnect, 'sync reconnect must refresh catalog');

      const hitsBeforeVis = mockCatalogHits;
      await cdp!.eval(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { host } = window.__t6338;
        host.style.display = 'none';
        await wait(80);
        host.style.display = '';
        await wait(120);
      })()`);
      assert.ok(mockCatalogHits > hitsBeforeVis, 'pane hidden->visible transition must refresh catalog');

      // Remove alpha-v4 on server WITHOUT firing a table event; opening the Add agent dialog starts from stale
      // alpha-v4 default, then async refreshCatalog() must clamp to gamma-coder so submit gets 201!
      mockCatalog = {
        models: [{ id: 'gamma-coder', label: 'Gamma Coder', source_plugin: 'ext_coder', provider: 'remote' }],
        default_model: 'gamma-coder',
        source_plugins: ['ext_coder'],
      };
      mockCatalogDelayMs = 60;
      const part4 = await cdp!.eval<{
        initialStaleVal: string;
        clampedVal: string;
        createdOk: boolean;
        zombieGone: boolean;
        recreatedVisible: boolean;
        recreatedHasTask: boolean;
        storeSwitchCleared: boolean;
        errors: string[];
      }>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { h, host, m } = window.__t6338;
        host.querySelector('[data-action="add-agent"]').click();
        const formDlg = host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const cSel = formDlg.querySelector('[data-field="model"]');
        const initialStaleVal = cSel.value;
        await wait(160);
        const clampedVal = cSel.value;
        formDlg.querySelector('[data-field="id"]').value = 'w-zomb';
        formDlg.querySelector('[data-action="submit-agent-form"]').click();
        await wait(120);
        const createdOk = !formDlg.open && !!host.querySelector('[data-action="agent-menu"][data-agent-id="w-zomb"]');

        // SSE catches up with w-zomb (v=1), then another tab deletes w-zomb -> must NOT remain a zombie.
        const zNode = {
          id: 'agent:w-zomb', owner: 'agent:w-zomb', version: 1, updated_at: ${now},
          tags: ['actor', 'agent', 'role:worker', 'model:gamma-coder', 'offline'],
          body: { spec: { role: 'worker', model: 'gamma-coder' }, meta: { status: 'offline' } },
        };
        const taskNode = {
          id: 'task-1', owner: 'human', version: 1, updated_at: ${now},
          tags: ['task', 'status:in_progress'],
          body: { title: 'Reborn task', status: 'in_progress' },
        };
        // Also recreate previously-deleted worker1 (was v=2) at v=3 with its assigned_to edge intact!
        const w1Reborn = {
          id: 'agent:worker1', owner: 'agent:worker1', version: 3, updated_at: ${now},
          tags: ['actor', 'agent', 'role:worker', 'model:gamma-coder'],
          body: { spec: { role: 'worker', model: 'gamma-coder' }, meta: { status: 'idle', heartbeat_ms: ${now} } },
        };
        h.state.setNodes([zNode, w1Reborn, taskNode]);
        await wait(80);
        h.state.setNodes([w1Reborn, taskNode]);
        await wait(80);
        const zombieGone = !host.querySelector('[data-action="agent-menu"][data-agent-id="w-zomb"]');
        const recreatedVisible = !!host.querySelector('[data-action="agent-menu"][data-agent-id="worker1"]');

        m.paramsSig.set({ view: 'agents', agent: 'worker1' });
        await wait(80);
        const recreatedHasTask = (host.querySelector('.swarm-agent-detail')?.textContent || '').includes('Reborn task');
        m.paramsSig.set({ view: 'agents', agent: '' });
        await wait(60);

        // Unconfirmed local upsert is cleared on Store switch.
        host.querySelector('[data-action="add-agent"]').click();
        await wait(140);
        formDlg.querySelector('[data-field="id"]').value = 'w-ephem';
        formDlg.querySelector('[data-action="submit-agent-form"]').click();
        await wait(100);
        const hadEphem = !!host.querySelector('[data-action="agent-menu"][data-agent-id="w-ephem"]');
        h.state.setStoreId('other-store');
        await wait(120);
        const storeSwitchCleared = hadEphem && !host.querySelector('[data-action="agent-menu"][data-agent-id="w-ephem"]');
        return {
          initialStaleVal, clampedVal, createdOk, zombieGone, recreatedVisible, recreatedHasTask, storeSwitchCleared,
          errors: [...window.__w4Errors],
        };
      })()`);
      assert.deepEqual(part4.errors, []);
      assert.equal(part4.initialStaleVal, 'alpha-v4', 'dialog initially seeded from stale cached default');
      assert.equal(part4.clampedVal, 'gamma-coder', 'async refreshCatalog clamps removed default to valid model');
      assert.equal(part4.createdOk, true, 'submitting untouched Create dialog succeeds with clamped model');
      assert.equal((mockAgents.get('w-zomb')!['spec'] as Record<string, unknown>)['model'], 'gamma-coder');
      assert.equal(part4.zombieGone, true, 'externally deleted agent must not linger as overlay zombie');
      assert.equal(part4.recreatedVisible, true, 'recreated agent at higher version must reappear');
      assert.equal(part4.recreatedHasTask, true, 'recreated agent assigned_to edge must not be stripped');
      assert.equal(part4.storeSwitchCleared, true, 'Store switch clears optimistic actor overlay');
    } finally {
      await cdp!.eval('if (window.__t6338) { window.__t6338.m.unmount(); window.__t6338.h.destroy(); document.getElementById("stage").replaceChildren(); delete window.__t6338; }');
      mockAgents.clear();
      mockAgentCalls.length = 0;
      mockCatalogHits = 0;
      mockCatalogDelayMs = 0;
      mockCatalog = { models: [], default_model: null, source_plugins: [] };
    }
  });

  it('task-6370: renders generic role-pool rows, inline/mobile model switching, forks, active->retired, paused & 0px overflow', async () => {
    assert.ok(cdp && server);
    const now = Date.now();
    mockAgentCalls.length = 0;
    mockCatalog = {
      models: [
        { id: 'm-alpha', label: 'Model Alpha', source_plugin: 'models', provider: 'local' },
        { id: 'm-beta', label: 'Model Beta', source_plugin: 'models', provider: 'local' },
      ],
      default_model: 'm-alpha',
      source_plugins: ['models'],
    };
    const mkNode = (id: string, role: string, tags: string[], status = 'idle') => ({
      id: `agent:${id}`,
      owner: `agent:${id}`,
      tags: ['actor', 'agent', `role:${role}`, ...tags],
      body: {
        spec: { role, model: 'm-alpha' },
        meta: { status, active_turn: status === 'working', ...(status === 'working' ? { active_form: `Working ${id}` } : {}) },
        heartbeat_ms: now - 1_500,
      },
      version: 1,
      created_at: now - 60_000,
      updated_at: now - 1_500,
      deleted: false,
    });
    const standingNodes = [mkNode('lead', 'lead', ['standing'], 'idle')];
    const mkThreePools = (paused = false, pauseReason = '', workerModel = 'm-alpha', reviewerModel = 'm-alpha') => ([
      {
        role: 'prover', lifecycle: 'oneshot', scope: 'thread', binding: 'role',
        active_count: 0, max_concurrent: 2, active_principals: [],
        command: '/usr/bin/env lean-check',
        paused, pause_reason: pauseReason || undefined,
        config_writable: true, model_editable: false,
        model_readonly_reason: "role pool 'prover' runs an external command without a configured model",
      },
      {
        role: 'reviewer', lifecycle: 'scoped', scope: 'task', binding: 'task_review',
        active_count: 0, max_concurrent: 3, active_principals: [],
        effective_model: reviewerModel, skills: ['review'], stack: ['base'],
        paused, pause_reason: pauseReason || undefined,
        config_writable: true, model_editable: true,
      },
      {
        role: 'worker', lifecycle: 'scoped', scope: 'task', binding: 'task_claim',
        active_count: 0, max_concurrent: 4, active_principals: [],
        effective_model: workerModel, tools: ['read_file'],
        paused, pause_reason: pauseReason || undefined,
        config_writable: true, model_editable: true,
        trace_id: 'tr-w-task-42-r1-9999',
        latest_run: {
          role: 'worker', scope_kind: 'task', scope_id: 'task-42', scope_title: 'Tighten layout',
          thread_id: 'msg-42', seat: 1, principal: 'w-task-42-a1', round: 1, attempt: 1,
          trace_id: 'tr-w-task-42-r1-9999', started_at_ms: now - 30_000, outcome: 'completed',
        },
      },
    ]);

    try {
      await setViewport(cdp!, 1440, 900, false);

      // 1. Standing mode (enabled = false) -> zero synthetic pool rows.
      mockRolePools = {
        enabled: false, disabled_reason: '[swarm.task_dispatch].enabled is false',
        pools: [], paused: false, paused_by_external_override: false, config_writable: true,
      };
      const disabledCount = await cdp!.eval<number>(`(async () => {
        const { createHarness } = window.__w4;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=agents');
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        const h = createHarness({ nodes: ${JSON.stringify(standingNodes)}, edges: [], now: () => ${now}, tickMs: 0 });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        await wait(120);
        const n = host.querySelectorAll('[data-pool="true"]').length;
        m.unmount(); h.destroy(); stage.replaceChildren();
        return n;
      })()`);
      assert.equal(disabledCount, 0, 'standing mode must omit all pool rows');

      // 2. Enabled with @lead + prover (oneshot cmd, no model) + reviewer + worker at 1440x900.
      mockRolePools = {
        enabled: true, pools: mkThreePools(), paused: false,
        paused_by_external_override: false, config_writable: true,
      };
      const desktop = await cdp!.eval<{
        rowOrder: string[];
        workerText: string;
        proverText: string;
        traceAttr: string;
        pillCount: number;
        drvTotal: number;
        drvAttention: number;
        hasMentionBtn: boolean;
        workerMenuIds: string[];
        proverMenuIds: string[];
        proverDisabled: boolean;
        proverPlaceholder: string;
        proverTitle: string;
        workerSwitched: string;
        reviewerSwitched: string;
        overflowPx: number;
      }>(`(async () => {
        const { createHarness } = window.__w4;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=agents');
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        const h = createHarness({ nodes: ${JSON.stringify(standingNodes)}, edges: [], now: () => ${now}, tickMs: 0 });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        window.__t6370 = { h, m, host };
        await wait(140);
        const rowOrder = [...host.querySelectorAll('.swarm-agents-list .swarm-agent-id')].map((el) => (el.textContent || '').trim());
        const rowText = (role) => {
          const row = host.querySelector('.swarm-agent-row[data-pool-role="' + role + '"]');
          const aria = row?.querySelector('.swarm-agent-avatar')?.getAttribute('aria-label') || '';
          const workEl = row?.querySelector('.swarm-agent-work');
          const workTitle = workEl?.firstElementChild?.getAttribute('title') || '';
          const workText = (workEl?.textContent || '').trim();
          return [aria, row?.textContent || '', 'work=' + workText, workTitle].join(' | ').replace(/\\s+/g, ' ').trim();
        };
        const traceAttr = host.querySelector('[data-trace-id]')?.getAttribute('data-trace-id') || '';
        const pillCount = host.querySelectorAll('.swarm-agents-pills, [data-status-filter]').length;
        const { enumerateDrivables } = await import('@imp/core/drivable.js');
        const drvState = enumerateDrivables({ key: 'swarm.agents' }).find((d) => d.kind === 'swarm.agents')?.state;
        const drvTotal = typeof drvState?.total === 'number' ? drvState.total : -1;
        const drvAttention = typeof drvState?.attention === 'number' ? drvState.attention : -1;
        const hasMentionBtn = !!host.querySelector('[data-action="mention-agent"][data-agent-id="worker"]');
        const menu = host.querySelector('imp-menu[data-part="agent-row-menu"]');
        host.querySelector('[data-action="agent-menu"][data-pool-role="worker"]').click();
        await wait(50);
        const workerMenuIds = (menu.items || []).map((i) => i.id).filter(Boolean);
        menu.hide();
        host.querySelector('[data-action="agent-menu"][data-pool-role="prover"]').click();
        await wait(50);
        const proverMenuIds = (menu.items || []).map((i) => i.id).filter(Boolean);
        menu.hide();
        const pSel = host.querySelector('imp-select[data-pool-role="prover"]');
        const wSel = host.querySelector('imp-select[data-pool-role="worker"]');
        wSel.selectValue('m-beta');
        await wait(120);
        const rSel = host.querySelector('imp-select[data-pool-role="reviewer"]');
        rSel.selectValue('m-beta');
        await wait(120);
        const wrap = host.querySelector('.swarm-agents');
        const overflowPx = Math.max(0, (wrap?.scrollWidth || 0) - (wrap?.clientWidth || 0));
        return {
          rowOrder,
          workerText: rowText('worker'),
          proverText: rowText('prover'),
          traceAttr,
          pillCount, drvTotal, drvAttention, hasMentionBtn,
          workerMenuIds, proverMenuIds,
          proverDisabled: !!pSel.disabled,
          proverPlaceholder: pSel.placeholder,
          proverTitle: pSel.title,
          workerSwitched: host.querySelector('imp-select[data-pool-role="worker"]').value,
          reviewerSwitched: host.querySelector('imp-select[data-pool-role="reviewer"]').value,
          overflowPx,
        };
      })()`);
      assert.deepEqual(desktop.rowOrder, ['@lead', '@prover', '@reviewer', '@worker']);
      assert.match(desktop.workerText, /Idle · 0\/4/);
      assert.match(desktop.workerText, /work=Idle\b/);
      assert.match(desktop.workerText, /Last: Tighten layout/);
      assert.match(desktop.proverText, /oneshot · cmd/);
      assert.match(desktop.proverText, /Idle · 0\/2/);
      assert.match(desktop.proverText, /work=Idle\b/);
      assert.equal(desktop.traceAttr, 'tr-w-task-42-r1-9999');
      assert.equal(desktop.pillCount, 0, 'top status filter pills must be removed');
      assert.equal(desktop.drvTotal, 1, 'total agent count must not count synthetic pool rows');
      assert.equal(desktop.drvAttention, 0, 'attention count must stay 0');
      assert.equal(desktop.hasMentionBtn, false);
      assert.deepEqual(desktop.workerMenuIds, ['inspect', 'stop', 'model', 'quota', 'delete']);
      assert.deepEqual(desktop.proverMenuIds, ['inspect', 'stop', 'delete']);
      assert.equal(desktop.proverDisabled, true);
      assert.equal(desktop.proverPlaceholder, 'External command');
      assert.match(desktop.proverTitle, /external command/i);
      assert.equal(desktop.workerSwitched, 'm-beta');
      assert.equal(desktop.reviewerSwitched, 'm-beta');
      assert.equal(desktop.overflowPx, 0);
      assert.deepEqual(mockAgentCalls.map((c) => c.path), [
        '/api/roles/pools/worker/model',
        '/api/roles/pools/reviewer/model',
      ]);

      // Failed model switch reverts inline select back to m-beta.
      mockRolePoolFailNext = 'model rejected';
      const reverted = await cdp!.eval<string>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { host } = window.__t6370;
        host.querySelector('imp-select[data-pool-role="worker"]').selectValue('m-alpha');
        await wait(120);
        return host.querySelector('imp-select[data-pool-role="worker"]').value;
      })()`);
      assert.equal(reverted, 'm-beta');

      // 3. 2 active workers + 1 active reviewer + 1 active lead-f-a1b2 fork -> live rows & counts;
      //    retire all -> all vanish immediately and pools return to Idle · 0/N.
      const withLive = [
        ...standingNodes,
        mkNode('w-t1-a1', 'worker', ['ephemeral', 'pool:worker'], 'working'),
        mkNode('w-t2-a1', 'worker', ['ephemeral', 'pool:worker'], 'working'),
        mkNode('reviewer-t1', 'reviewer', ['ephemeral', 'pool:reviewer'], 'working'),
        mkNode('lead-f-a1b2', 'lead', ['ephemeral', 'fork_of:lead'], 'working'),
      ];
      const retiredAll = [
        ...standingNodes,
        mkNode('w-t1-a1', 'worker', ['ephemeral', 'pool:worker', 'retired', 'offline'], 'offline'),
        mkNode('w-t2-a1', 'worker', ['ephemeral', 'pool:worker', 'offline'], 'offline'),
        mkNode('reviewer-t1', 'reviewer', ['ephemeral', 'pool:reviewer', 'retired', 'offline'], 'offline'),
        mkNode('lead-f-a1b2', 'lead', ['ephemeral', 'fork_of:lead', 'retired', 'offline'], 'offline'),
      ];
      const lifecycle = await cdp!.eval<{
        order: string[];
        workerActive: string;
        reviewerActive: string;
        forkText: string;
        workerAfter: string;
        reviewerAfter: string;
        remainingIds: string[];
      }>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { h, host } = window.__t6370;
        const rowText = (role) => {
          const row = host.querySelector('.swarm-agent-row[data-pool-role="' + role + '"]');
          const aria = row?.querySelector('.swarm-agent-avatar')?.getAttribute('aria-label') || '';
          return [aria, row?.textContent || ''].join(' | ').replace(/\\s+/g, ' ');
        };
        h.state.setNodes(${JSON.stringify(withLive)});
        await wait(120);
        const order = [...host.querySelectorAll('.swarm-agents-list .swarm-agent-id')].map((el) => (el.textContent || '').trim());
        const workerActive = rowText('worker');
        const reviewerActive = rowText('reviewer');
        const forkText = (host.querySelector('.swarm-agent-row[data-fork-of="lead"]')?.textContent || '').replace(/\\s+/g, ' ');
        h.state.setNodes(${JSON.stringify(retiredAll)});
        await wait(120);
        const remainingIds = [...host.querySelectorAll('.swarm-agents-list .swarm-agent-id')].map((el) => (el.textContent || '').trim());
        return {
          order, workerActive, reviewerActive, forkText,
          workerAfter: rowText('worker'),
          reviewerAfter: rowText('reviewer'),
          remainingIds,
        };
      })()`);
      assert.deepEqual(lifecycle.order.slice(0, 4), ['@lead', '@reviewer', '@worker', '@prover']);
      assert.match(lifecycle.workerActive, /Working · 2\/4/);
      assert.match(lifecycle.reviewerActive, /Working · 1\/3/);
      assert.match(lifecycle.forkText, /fork · @lead/);
      assert.match(lifecycle.workerAfter, /Idle · 0\/4/);
      assert.match(lifecycle.reviewerAfter, /Idle · 0\/3/);
      assert.deepEqual(lifecycle.remainingIds, ['@lead', '@prover', '@reviewer', '@worker']);

      // 4. Paused + remount (persisted m-beta survives reload) + pool:worker & pool:prover detail views.
      mockRolePools = {
        enabled: true,
        pools: mkThreePools(true, '2 consecutive spawn failures', 'm-beta', 'm-beta'),
        paused: true,
        pause_reason: '2 consecutive spawn failures',
        paused_at_ms: now - 5_000,
        paused_by_external_override: false,
        config_writable: true,
      };
      const paused = await cdp!.eval<{
        rowText: string;
        persistedWorker: string;
        persistedReviewer: string;
        detailText: string;
        changeBtnVisible: boolean;
        proverChangeHidden: boolean;
        proverDetailText: string;
        editHidden: boolean;
        delHidden: boolean;
        msgHidden: boolean;
      }>(`(async () => {
        const { createHarness } = window.__w4;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        window.__t6370.m.unmount(); window.__t6370.h.destroy();
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        const h = createHarness({ nodes: ${JSON.stringify(standingNodes)}, edges: [], now: () => ${now}, tickMs: 0 });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        window.__t6370 = { h, m, host };
        await wait(140);
        const rowText = (host.querySelector('.swarm-agent-row[data-pool-role="worker"]')?.textContent || '').replace(/\\s+/g, ' ');
        const persistedWorker = host.querySelector('imp-select[data-pool-role="worker"]').value;
        const persistedReviewer = host.querySelector('imp-select[data-pool-role="reviewer"]').value;
        m.paramsSig.set({ view: 'agents', agent: 'pool:worker' });
        await wait(100);
        const det = host.querySelector('.swarm-agent-detail');
        const detailText = (det?.textContent || '').replace(/\\s+/g, ' ');
        const changeBtnVisible = !!det.querySelector('[data-action="detail-change-model"]') && !det.querySelector('[data-action="detail-change-model"]').hidden;
        const editHidden = det.querySelector('[data-action="edit-agent"]')?.hidden !== false;
        const delHidden = det.querySelector('[data-action="delete-agent"]')?.hidden !== false;
        const msgHidden = det.querySelector('[data-action="message-agent"]')?.hidden !== false;
        m.paramsSig.set({ view: 'agents', agent: 'pool:prover' });
        await wait(100);
        const proverChangeHidden = det.querySelector('[data-action="detail-change-model"]')?.hidden !== false;
        const proverDetailText = (det?.textContent || '').replace(/\\s+/g, ' ');
        return {
          rowText, persistedWorker, persistedReviewer, detailText, changeBtnVisible,
          proverChangeHidden, proverDetailText, editHidden, delHidden, msgHidden,
        };
      })()`);
      assert.match(paused.rowText, /Paused · 0\/4/);
      assert.match(paused.rowText, /2 consecutive spawn failures/);
      assert.equal(paused.persistedWorker, 'm-beta');
      assert.equal(paused.persistedReviewer, 'm-beta');
      assert.match(paused.detailText, /Ephemeral pool/);
      assert.match(paused.detailText, /Paused · 0\/4/);
      assert.match(paused.detailText, /tr-w-task-42-r1-9999/);
      assert.equal(paused.changeBtnVisible, true);
      assert.equal(paused.proverChangeHidden, true);
      assert.match(paused.proverDetailText, /Oneshot command pool/);
      assert.equal(paused.editHidden && !paused.delHidden && paused.msgHidden, true);

      // 5. Mobile 443x862 and 375x812 (light & dark): 0px overflow + Change model… dialog flow.
      for (const [w, ht] of [[443, 862], [375, 812]] as const) {
        await setViewport(cdp!, w, ht, true);
        for (const scheme of ['light', 'dark'] as const) {
          const mob = await cdp!.eval<{
            poolRoles: string[];
            listOverflow: number;
            detailOverflow: number;
          }>(`(async () => {
            const wait = (ms) => new Promise((r) => setTimeout(r, ms));
            document.documentElement.dataset.scheme = '${scheme}';
            const { m, host } = window.__t6370;
            m.paramsSig.set({ view: 'agents', agent: '' });
            await wait(120);
            const poolRoles = [...host.querySelectorAll('.swarm-agent-row[data-pool="true"]')].map((r) => r.dataset.poolRole || '');
            const wrap = host.querySelector('.swarm-agents');
            const listOverflow = Math.max(0, (wrap?.scrollWidth || 0) - (wrap?.clientWidth || 0), document.documentElement.scrollWidth - window.innerWidth);
            m.paramsSig.set({ view: 'agents', agent: 'pool:worker' });
            await wait(100);
            const detailOverflow = Math.max(0, (wrap?.scrollWidth || 0) - (wrap?.clientWidth || 0), document.documentElement.scrollWidth - window.innerWidth);
            return { poolRoles, listOverflow, detailOverflow };
          })()`);
          assert.deepEqual(mob.poolRoles, ['prover', 'reviewer', 'worker'], `mobile pool rows at ${w}x${ht} ${scheme}`);
          assert.equal(mob.listOverflow, 0, `list overflow at ${w}x${ht} ${scheme}`);
          assert.equal(mob.detailOverflow, 0, `detail overflow at ${w}x${ht} ${scheme}`);
        }
      }

      // Switch model from mobile detail "Change model" button -> POST /api/roles/pools/worker/model.
      const mobSwitch = await cdp!.eval<{ dlgPool: string; dlgRole: string; closed: boolean }>(`(async () => {
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const { host } = window.__t6370;
        host.querySelector('[data-action="detail-change-model"]').click();
        await wait(100);
        const dlg = host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        const dlgPool = dlg.dataset.pool || '';
        const dlgRole = dlg.dataset.poolRole || '';
        dlg.querySelector('[data-field="model"]').value = 'm-alpha';
        dlg.querySelector('[data-action="submit-agent-form"]').click();
        await wait(120);
        return { dlgPool, dlgRole, closed: !dlg.open };
      })()`);
      assert.equal(mobSwitch.dlgPool, 'true');
      assert.equal(mobSwitch.dlgRole, 'worker');
      assert.equal(mobSwitch.closed, true);
      const updatedPools = mockRolePools['pools'] as Array<Record<string, unknown>>;
      assert.equal(updatedPools.find((p) => p['role'] === 'worker')?.['effective_model'], 'm-alpha');

      // 6. Removing `prover` from config -> only remaining 2 pools render on reload.
      mockRolePools = { ...mockRolePools, pools: updatedPools.filter((p) => p['role'] !== 'prover') };
      const afterRemove = await cdp!.eval<string[]>(`(async () => {
        const { createHarness } = window.__w4;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        window.__t6370.m.unmount(); window.__t6370.h.destroy();
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        const h = createHarness({ nodes: ${JSON.stringify(standingNodes)}, edges: [], now: () => ${now}, tickMs: 0 });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        window.__t6370 = { h, m, host };
        await wait(120);
        return [...host.querySelectorAll('.swarm-agent-row[data-pool="true"]')].map((r) => r.dataset.poolRole || '');
      })()`);
      assert.deepEqual(afterRemove, ['reviewer', 'worker']);
    } finally {
      await cdp!.eval('document.documentElement.dataset.scheme = "light"; if (window.__t6370) { window.__t6370.m.unmount(); window.__t6370.h.destroy(); document.getElementById("stage").replaceChildren(); delete window.__t6370; }');
      await setViewport(cdp!, 1280, 800, false);
      mockRolePools = null;
      mockRolePoolFailNext = null;
      mockAgentCalls.length = 0;
      mockCatalog = { models: [], default_model: null, source_plugins: [] };
    }
  });

  it('task-12: renders Add agent as an accessible icon-only plus button (light/dark, focus-visible, Enter/Space/click, disabled/loading, focus restore)', async () => {
    assert.ok(cdp && server);
    mockCatalog = {
      models: [{ id: 'm-alpha', label: 'Alpha', source_plugin: 'models', provider: 'local' }],
      default_model: 'm-alpha',
      source_plugins: ['models'],
    };
    const waitFor = async (expr: string, label: string): Promise<void> => {
      const ok = await cdp!.eval<boolean>(`(async () => {
        const dl = Date.now() + 2000;
        while (Date.now() < dl) {
          if (${expr}) return true;
          await new Promise((r) => setTimeout(r, 25));
        }
        return Boolean(${expr});
      })()`);
      assert.equal(ok, true, label);
    };

    try {
      await setViewport(cdp!, 1440, 900, false);
      const attrs = await cdp!.eval<{
        tag: string;
        role: string | null;
        type: string | null;
        iconOnly: boolean;
        ariaLabel: string | null;
        title: string | null;
        text: string;
        innerText: string;
        iconName: string | null;
        iconHidden: string | null;
        svgHidden: string | null;
        svgPathCount: number;
        triggerCount: number;
        visibleAddAgentTextCount: number;
        errors: string[];
      }>(`(async () => {
        window.__w4Errors = window.__w4Errors || [];
        window.__w4Errors.length = 0;
        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        // Remove lingering top-right toasts from prior tests so pointer hit-testing reaches the toolbar.
        for (const t of document.querySelectorAll('imp-toast')) t.remove();
        window.history.replaceState({}, '', '/?view=agents');
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        // Mount empty roster first to confirm no secondary empty-state "Add agent" text trigger exists.
        const h = createHarness({ nodes: [], edges: [], now: () => Date.now(), tickMs: 0 });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        window.__t12 = { h, m, host };
        await new Promise((r) => setTimeout(r, 100));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const triggers = [...host.querySelectorAll('[data-action="add-agent"]')];
        const btn = triggers[0];
        const icon = btn.querySelector('imp-icon');
        const svg = icon?.querySelector('svg');
        const visibleAddAgentTextCount = [...host.querySelectorAll('button, imp-button, [role="button"]')]
          .filter((el) => /(?:add|new)\\s+agent/i.test((el.textContent || '').trim())).length;
        return {
          tag: btn.tagName,
          role: btn.getAttribute('role'),
          type: btn.getAttribute('type'),
          iconOnly: btn.hasAttribute('icon-only') && btn.iconOnly === true,
          ariaLabel: btn.getAttribute('aria-label'),
          title: btn.getAttribute('title'),
          text: (btn.textContent || '').trim(),
          innerText: (btn.innerText || '').trim(),
          iconName: icon?.getAttribute('name') ?? null,
          iconHidden: icon?.getAttribute('aria-hidden') ?? null,
          svgHidden: svg?.getAttribute('aria-hidden') ?? null,
          svgPathCount: svg ? svg.querySelectorAll('path').length : 0,
          triggerCount: triggers.length,
          visibleAddAgentTextCount,
          errors: [...window.__w4Errors],
        };
      })()`);

      assert.deepEqual(attrs.errors, []);
      assert.equal(attrs.triggerCount, 1);
      assert.equal(attrs.visibleAddAgentTextCount, 0, 'no button should display visible "Add agent" text');
      assert.equal(attrs.tag, 'IMP-BUTTON');
      assert.equal(attrs.role, 'button');
      assert.equal(attrs.type, 'button');
      assert.equal(attrs.iconOnly, true);
      assert.equal(attrs.ariaLabel, 'New agent');
      assert.equal(attrs.title, 'New agent');
      assert.equal(attrs.text, '');
      assert.equal(attrs.innerText, '');
      assert.equal(attrs.iconName, 'plus');
      assert.equal(attrs.iconHidden, 'true');
      assert.equal(attrs.svgHidden, 'true');
      assert.equal(attrs.svgPathCount, 2);

      // Light & dark themes at 1440x900 (fine) and 375x812 (coarse mobile): square, aligned, >=44px coarse, 0 overflow.
      for (const vp of [
        { w: 1440, h: 900, coarse: false, mobile: false },
        { w: 375, h: 812, coarse: true, mobile: true },
      ]) {
        await setViewport(cdp!, vp.w, vp.h, vp.mobile);
        await cdp!.send('Emulation.setTouchEmulationEnabled', vp.coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        await cdp!.send('Emulation.setEmulatedMedia', {
          features: vp.coarse
            ? [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }]
            : [{ name: 'pointer', value: 'fine' }, { name: 'any-pointer', value: 'fine' }],
        });
        for (const scheme of ['light', 'dark'] as const) {
          const geom = await cdp!.eval<{
            w: number; h: number; searchH: number; centerDelta: number;
            right: number; vw: number; docOverflow: number; wrapOverflow: number;
            bg: string; fg: string;
          }>(`(async () => {
            document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const host = window.__t12.host;
            const wrap = host.querySelector('.swarm-agents');
            const btn = host.querySelector('[data-action="add-agent"]');
            const search = host.querySelector('.swarm-agents-search');
            const br = btn.getBoundingClientRect();
            const sr = search.getBoundingClientRect();
            const cs = getComputedStyle(btn);
            return {
              w: br.width,
              h: br.height,
              searchH: sr.height,
              centerDelta: Math.abs((br.top + br.height / 2) - (sr.top + sr.height / 2)),
              right: br.right,
              vw: window.innerWidth,
              docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
              wrapOverflow: wrap.scrollWidth - wrap.clientWidth,
              bg: cs.backgroundColor,
              fg: cs.color,
            };
          })()`);
          const tag = `${vp.w}x${vp.h}/${scheme}`;
          assert.ok(Math.abs(geom.w - geom.h) <= 1, `${tag}: square (${geom.w}x${geom.h})`);
          assert.ok(Math.abs(geom.h - geom.searchH) <= 2, `${tag}: matches sibling search height (${geom.h} vs ${geom.searchH})`);
          assert.ok(geom.centerDelta <= 2, `${tag}: vertically aligned with search (delta=${geom.centerDelta})`);
          assert.ok(geom.right <= geom.vw + 0.5, `${tag}: unclipped right=${geom.right} vw=${geom.vw}`);
          assert.ok(geom.docOverflow <= 0 && geom.wrapOverflow <= 0, `${tag}: overflow doc=${geom.docOverflow} wrap=${geom.wrapOverflow}`);
          assert.notEqual(geom.bg, geom.fg, `${tag}: distinct fg/bg`);
          if (vp.coarse) {
            assert.ok(geom.w >= 43.5 && geom.h >= 43.5, `${tag}: >=44px touch target (${geom.w}x${geom.h})`);
          }
          const shotDir = process.env['IMP_SHOT_DIR']?.trim() ?? '';
          if (shotDir) {
            mkdirSync(shotDir, { recursive: true });
            const { data } = await cdp!.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
            writeFileSync(join(shotDir, `task12-${vp.w}x${vp.h}-${scheme}.png`), Buffer.from(data, 'base64'));
          }
        }
      }

      // Restore desktop fine pointer for keyboard/focus/disabled/loading checks.
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await setViewport(cdp!, 1440, 900, false);

      // Tab from the search input onto Add agent -> visible :focus-visible outline.
      await cdp!.eval(`(() => {
        document.documentElement.dataset.scheme = 'light';
        const inp = window.__t12.host.querySelector('.swarm-agents-search [data-part="control"]');
        inp.focus();
      })()`);
      await sendKey(cdp!, 'Tab', 'Tab', 9);
      const focusRing = await cdp!.eval<{ focused: boolean; focusVisible: boolean; outlineStyle: string; outlineWidth: number }>(`(() => {
        const btn = window.__t12.host.querySelector('[data-action="add-agent"]');
        const cs = getComputedStyle(btn);
        return {
          focused: document.activeElement === btn,
          focusVisible: btn.matches(':focus-visible'),
          outlineStyle: cs.outlineStyle,
          outlineWidth: Number.parseFloat(cs.outlineWidth) || 0,
        };
      })()`);
      assert.equal(focusRing.focused, true, 'Tab moves focus from search input to Add agent');
      assert.equal(focusRing.focusVisible, true, 'Add agent matches :focus-visible on keyboard focus');
      assert.notEqual(focusRing.outlineStyle, 'none', 'Add agent has visible focus outline style');
      assert.ok(focusRing.outlineWidth >= 2, `Add agent focus outline width >= 2px (got ${focusRing.outlineWidth})`);

      // Enter opens modal (preserving modal title & submit label); Escape closes and restores focus.
      await sendKey(cdp!, 'Enter', 'Enter', 13);
      await waitFor(`window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open === true`, 'Enter opens Add agent dialog');
      const dlgCopy = await cdp!.eval<{ title: string; submit: string }>(`(() => {
        const dlg = window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        return {
          title: dlg.title,
          submit: (dlg.querySelector('[data-action="submit-agent-form"]')?.textContent || '').trim(),
        };
      })()`);
      assert.equal(dlgCopy.title, 'Add agent', 'modal title stays unambiguous');
      assert.equal(dlgCopy.submit, 'Create agent', 'modal submit label stays intact');

      await sendKey(cdp!, 'Escape', 'Escape', 27);
      await waitFor(
        `!window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open && document.activeElement === window.__t12.host.querySelector('[data-action="add-agent"]')`,
        'Escape closes dialog and restores focus to Add agent button',
      );

      // Space opens modal; Cancel closes and restores focus.
      await sendKey(cdp!, ' ', 'Space', 32);
      await waitFor(`window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open === true`, 'Space opens Add agent dialog');
      await cdp!.eval(`window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"] [data-action="cancel-agent-form"]').click()`);
      await waitFor(
        `!window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open && document.activeElement === window.__t12.host.querySelector('[data-action="add-agent"]')`,
        'Cancel closes dialog and restores focus to Add agent button',
      );

      // Disabled and loading states suppress click and keyboard activation.
      const gated = await cdp!.eval<{ disabledOpen: boolean; loadingOpen: boolean; loadingBusy: string | null }>(`(async () => {
        const btn = window.__t12.host.querySelector('[data-action="add-agent"]');
        const dlg = window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]');
        btn.disabled = true;
        btn.click();
        btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        const disabledOpen = dlg.open;
        btn.disabled = false;
        btn.loading = true;
        btn.click();
        btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        const loadingOpen = dlg.open;
        const loadingBusy = btn.getAttribute('aria-busy');
        btn.loading = false;
        return { disabledOpen, loadingOpen, loadingBusy };
      })()`);
      assert.equal(gated.disabledOpen, false, 'disabled Add agent button does not open dialog');
      assert.equal(gated.loadingOpen, false, 'loading Add agent button does not open dialog');
      assert.equal(gated.loadingBusy, 'true', 'loading sets aria-busy="true"');

      // Real pointer click opens modal and close button restores focus.
      const pt = await cdp!.eval<{ x: number; y: number }>(`(() => {
        const r = window.__t12.host.querySelector('[data-action="add-agent"]').getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
      })()`);
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1 });
      await cdp!.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', buttons: 0, clickCount: 1 });
      await waitFor(`window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open === true`, 'pointer click opens Add agent dialog');
      await cdp!.eval(`window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"] .imp-dialog-close').click()`);
      await waitFor(
        `!window.__t12.host.querySelector('imp-dialog[data-part="agent-form-dialog"]')?.open && document.activeElement === window.__t12.host.querySelector('[data-action="add-agent"]')`,
        'dialog close button restores focus to Add agent button',
      );
    } finally {
      await cdp!.send('Emulation.setEmulatedMedia', { features: [] });
      await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp!.eval('document.documentElement.dataset.scheme = "light"; if (window.__t12) { window.__t12.m.unmount(); window.__t12.h.destroy(); document.getElementById("stage").replaceChildren(); delete window.__t12; }');
      await setViewport(cdp!, 1280, 800, false);
      mockCatalog = { models: [], default_model: null, source_plugins: [] };
    }
  });

  it('task-28: swarm.feed and swarm.thread hide new-message pill at bottom across channel/filter/thread switches and local sends (desktop & mobile)', async () => {
    const runCheck = async (width: number, height: number, mobile: boolean) => {
      await setViewport(cdp!, width, height, mobile);
      return cdp!.eval<Record<string, { unread: number; hidden: boolean; pinned: boolean }>>(`(async () => {
        const { createHarness, swarm } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        stage.style.cssText = 'display:flex;inline-size:100%;block-size:420px;';
        window.history.replaceState({}, '', '/?view=chat');
        const frames = (n = 3) => new Promise((r) => { const s = (k) => k <= 0 ? r() : requestAnimationFrame(() => s(k - 1)); s(n); });
        const t0 = Date.now() - 120_000;
        const nodes = [
          {
            id: 'channel:imp::ops', version: 1, updated_at: t0, owner: 'system', deleted: false,
            tags: ['channel', 'plugin_channel', 'plugin:ops', 'channel:imp::ops'],
            body: { name: 'imp::ops', plugin: 'ops', source: 'plugin', enabled: true, show_in_chat: true, visible: true, order: 10 },
          },
        ];
        const edges = [];
        for (let i = 1; i <= 30; i++) {
          nodes.push({
            id: 'm-' + i, version: 1, updated_at: t0 + i * 1000, owner: 'agent:worker1', deleted: false, tags: ['message'],
            body: { seq: i, author: 'agent:worker1', body: (i % 2 === 0 ? 'keep ' : '') + 'Main message #' + i, created_at: t0 + i * 1000 },
          });
        }
        for (let i = 1; i <= 3; i++) {
          nodes.push({
            id: 'o-' + i, version: 1, updated_at: t0 + (30 + i) * 1000, owner: 'agent:lead', deleted: false,
            tags: ['message', 'channel:imp::ops'],
            body: { seq: 30 + i, channel: 'imp::ops', author: 'agent:lead', body: 'Ops message #' + i, created_at: t0 + (30 + i) * 1000 },
          });
        }
        for (let i = 1; i <= 25; i++) {
          const id = 'tr1-' + i;
          nodes.push({
            id, version: 1, updated_at: t0 + (40 + i) * 1000, owner: 'agent:worker1', deleted: false, tags: ['message'],
            body: { seq: 40 + i, author: 'agent:worker1', body: 'Thread 1 reply #' + i, created_at: t0 + (40 + i) * 1000 },
          });
          edges.push({ src: id, kind: 'reply_to', dst: 'node:m-1', created_at: t0 + (40 + i) * 1000, created_by: 'agent:worker1', meta: null });
        }
        nodes.push({
          id: 'tr2-1', version: 1, updated_at: t0 + 70_000, owner: 'agent:lead', deleted: false, tags: ['message'],
          body: { seq: 70, author: 'agent:lead', body: 'Thread 2 short reply', created_at: t0 + 70_000 },
        });
        edges.push({ src: 'tr2-1', kind: 'reply_to', dst: 'node:m-2', created_at: t0 + 70_000, created_by: 'agent:lead', meta: null });

        const h = createHarness({ nodes, edges, selfId: 'alex' });
        const feedPane = document.createElement('div');
        feedPane.style.cssText = 'flex:1;min-inline-size:0;block-size:420px;display:flex;';
        const threadPane = document.createElement('div');
        threadPane.style.cssText = 'flex:1;min-inline-size:0;block-size:420px;display:flex;';
        stage.append(feedPane, threadPane);
        const feedM = await h.mountWidget('swarm.feed', feedPane, { channel: '', q: '', thread: '' });
        const threadM = await h.mountWidget('swarm.thread', threadPane, { thread: 'm-1' });
        await frames(4);
        const fEl = feedPane.querySelector('imp-feed');
        const tEl = threadPane.querySelector('imp-feed');
        const read = (el) => ({ unread: el.unreadCount.value, hidden: el.querySelector('.imp-feed-jump').hidden, pinned: el.pinned.value });

        const initialFeed = read(fEl);
        const initialThread = read(tEl);

        // Scroll feed up, append unseen, switch channel -> clears & pins; switch back, filter -> clear filter -> clears & pins.
        fEl.scrollerElement.scrollTop = 0;
        fEl.scrollerElement.dispatchEvent(new Event('scroll'));
        h.state.appendNode({ id: 'm-31', version: 1, updated_at: t0 + 80_000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 80, author: 'agent:worker1', body: 'Unseen main', created_at: t0 + 80_000 } });
        await frames(3);
        const feedScrolledUp = read(fEl);

        feedM.paramsSig.set({ channel: 'imp::ops', q: '', thread: '' });
        await frames(3);
        const afterChannelSwitch = read(fEl);

        feedM.paramsSig.set({ channel: '', q: 'keep', thread: '' });
        await frames(3);
        fEl.scrollerElement.scrollTop = 0;
        fEl.scrollerElement.dispatchEvent(new Event('scroll'));
        feedM.paramsSig.set({ channel: '', q: '', thread: '' });
        await frames(3);
        const afterFilterClear = read(fEl);

        // Scroll feed up and send a local root message -> jumps to bottom & clears indicator.
        fEl.scrollerElement.scrollTop = 0;
        fEl.scrollerElement.dispatchEvent(new Event('scroll'));
        await h.dispatcher.dispatch('swarm.message.send', { text: 'My own message', clientOpId: 't28-send-' + ${width} }, { target: feedPane, manifest: swarm.SWARM_FEED_MANIFEST.capabilities });
        await frames(3);
        const afterLocalSend = read(fEl);

        // Scroll thread 1 up, append reply, switch to short thread 2 -> clears & pins; close & reopen thread 1 -> clears & pins.
        tEl.scrollerElement.scrollTop = 0;
        tEl.scrollerElement.dispatchEvent(new Event('scroll'));
        h.state.appendNode({ id: 'tr1-26', version: 1, updated_at: t0 + 85_000, owner: 'agent:worker1', deleted: false, tags: ['message'], body: { seq: 85, reply_to: 'm-1', author: 'agent:worker1', body: 'Unseen reply', created_at: t0 + 85_000 } });
        await frames(3);
        const threadScrolledUp = read(tEl);

        threadM.paramsSig.set({ thread: 'm-2' });
        await frames(3);
        const afterThreadSwitch = read(tEl);

        threadM.paramsSig.set({ thread: 'm-1' });
        await frames(3);
        tEl.scrollerElement.scrollTop = 0;
        tEl.scrollerElement.dispatchEvent(new Event('scroll'));
        await h.dispatcher.dispatch('swarm.message.send', { text: 'My thread reply', replyTo: 'm-1', clientOpId: 't28-rep-' + ${width} }, { target: feedPane, manifest: swarm.SWARM_FEED_MANIFEST.capabilities });
        await frames(3);
        const afterThreadSend = read(tEl);

        tEl.scrollerElement.scrollTop = 0;
        tEl.scrollerElement.dispatchEvent(new Event('scroll'));
        threadM.paramsSig.set({ thread: '' });
        await frames(2);
        threadM.paramsSig.set({ thread: 'm-1' });
        await frames(3);
        const afterThreadReopen = read(tEl);

        feedM.unmount(); threadM.unmount(); h.destroy();
        stage.style.cssText = ''; stage.replaceChildren();
        return { initialFeed, initialThread, feedScrolledUp, afterChannelSwitch, afterFilterClear, afterLocalSend, threadScrolledUp, afterThreadSwitch, afterThreadSend, afterThreadReopen };
      })()`);
    };

    try {
      for (const [label, w, h, mob] of [['desktop', 1440, 900, false], ['mobile', 390, 844, true]] as const) {
        const res = await runCheck(w, h, mob);
        for (const k of ['initialFeed', 'initialThread', 'afterChannelSwitch', 'afterFilterClear', 'afterLocalSend', 'afterThreadSwitch', 'afterThreadSend', 'afterThreadReopen']) {
          assert.deepEqual(res[k], { unread: 0, hidden: true, pinned: true }, `${label}.${k}`);
        }
        assert.equal(res['feedScrolledUp']!.pinned, false, `${label}.feedScrolledUp.pinned`);
        assert.equal(res['feedScrolledUp']!.hidden, false, `${label}.feedScrolledUp.hidden`);
        assert.ok(res['feedScrolledUp']!.unread >= 1, `${label}.feedScrolledUp.unread`);
        assert.equal(res['threadScrolledUp']!.pinned, false, `${label}.threadScrolledUp.pinned`);
        assert.equal(res['threadScrolledUp']!.hidden, false, `${label}.threadScrolledUp.hidden`);
        assert.ok(res['threadScrolledUp']!.unread >= 1, `${label}.threadScrolledUp.unread`);
      }
    } finally {
      await setViewport(cdp!, 1280, 800, false);
    }
  });

  it('task-46: instant thread-reply activity in feed + bottom-of-thread bar with live thought/tool preview, fork fold, scroll/focus safety & 0 overflow at 1440x900 and 443x862', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_TASK46_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };

    try {
      await setViewport(session, 1440, 900, false);
      const step1 = await session.eval<{
        idleHidden: boolean;
        optFeed: string;
        optBarHidden: boolean;
        optBarLabel: string;
        optBarPhase: string;
        optSr: string;
        optSrRole: string;
        optSrLive: string;
        optPinned: boolean;
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const { createHarness, swarm } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=chat&thread=t46-root');
        const base = Date.now();
        let clock = base;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settle = async (ms = 40) => { await wait(ms); await frames(); };

        const mkMsg = (id, author, body, createdAt, seq, parentId = null) => ({
          id, tags: ['message'], owner: author,
          body: { body, author, created_at: createdAt, seq, ...(parentId ? { thread_id: 't46-root', reply_to: parentId } : {}) },
          version: 1, created_at: createdAt, updated_at: createdAt, deleted: false,
        });
        const mkAgent = (id, role, meta = {}, extraTags = []) => ({
          id: 'agent:' + id, tags: ['actor', 'agent', 'role:' + role, ...extraTags], owner: 'agent:' + id,
          body: { id, name: id, role, heartbeat_ms: clock - 100, meta },
          version: 1, created_at: base - 60_000, updated_at: clock - 100, deleted: false,
        });
        const mkWake = (target, wakes) => ({
          id: 'state:store:swarm.attention.wake.' + target.replace(/[^a-zA-Z0-9_]/g, '_'),
          tags: ['state', 'swarm_wake'], owner: 'system', body: { target, wakes },
          version: 1, created_at: clock, updated_at: clock, deleted: false,
        });

        const root = mkMsg('t46-root', 'human:jdoe', 'Can we see live thinking and working state in both views?', base - 600_000, 1);
        const other = mkMsg('t46-other', 'human:alice', 'Separate channel discussion', base - 500_000, 2);
        const filler = [];
        for (let i = 0; i < 16; i++) {
          filler.push(mkMsg('t46-f-' + i, i % 2 === 0 ? 'agent:lead' : 'human:jdoe', 'Thread reply #' + (i + 1) + ' with enough context to scroll cleanly.', base - 450_000 + i * 15_000, 3 + i, 't46-root'));
        }
        const baseMsgs = [root, other, ...filler];
        const h = createHarness({
          nodes: [...baseMsgs, mkAgent('lead', 'lead', { active_turn: true, active_phase: 'working', active_thread: 't46-other', active_node: 't46-other', active_turn_started_ms: base - 5_000 })],
          edges: [], now: () => clock, staleAfterMs: 120_000, pendingWakeTtlMs: 30_000, tickMs: 0,
        });

        const shell = document.createElement('div');
        shell.style.cssText = 'display:flex;flex-direction:column;inline-size:100%;block-size:100%;min-block-size:0;background:var(--imp-surface-1);';
        const chatBox = document.createElement('div');
        chatBox.style.cssText = 'flex:1 1 auto;min-block-size:0;inline-size:100%;';
        const feedSlot = document.createElement('div');
        const threadSlot = document.createElement('div');
        const composer = document.createElement('textarea');
        composer.setAttribute('aria-label', 'Composer');
        composer.style.cssText = 'flex:0 0 40px;margin:0;box-sizing:border-box;inline-size:100%;';
        shell.append(chatBox, composer);
        stage.append(shell);

        const ac = new AbortController();
        const resp = swarm.attachResponsiveChatStage({ container: chatBox, feedSlot, threadSlot, signal: ac.signal, onRequestCloseThread: () => {} });
        resp.sync('t46-root', 1440);
        const fm = await h.mountWidget('swarm.feed', feedSlot, { view: 'chat', thread: 't46-root', selfId: 'jdoe' });
        const tm = await h.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 't46-root', selfId: 'jdoe' });
        await settle(80);

        const readFeed = (id) => {
          const s = feedSlot.querySelector('article[data-message-id="' + id + '"] .swarm-entry-status');
          return s && !s.hidden && getComputedStyle(s).display !== 'none' ? (s.textContent ?? '') : '';
        };
        const bar = threadSlot.querySelector('.swarm-thread-activity');
        const idleHidden = bar.hidden;
        const threadFeed = threadSlot.querySelector('imp-feed');
        threadFeed.jumpToLatest();
        await settle();

        // 1. Instant 0-gap optimistic feedback when replying inside thread view (before swarm_wake arrives).
        await h.dispatcher.dispatch('swarm.message.send', {
          id: 't46-reply-new', clientOpId: 't46-op-1', text: 'Following up inside the thread!', replyTo: 't46-root',
        }, { target: feedSlot, manifest: swarm.SWARM_FEED_MANIFEST.capabilities });
        await settle(80);

        const sr = bar.querySelector('.swarm-activity-sr');
        const sc = threadFeed.scrollerElement;
        const optPinned = sc.scrollHeight - sc.clientHeight - sc.scrollTop <= 24;
        window.__t46 = {
          h, fm, tm, ac, resp, stage, feedSlot, threadSlot, threadFeed, composer, bar,
          baseMsgs, mkMsg, mkAgent, mkWake, readFeed, settle,
          setClock: (v) => { clock = v; }, getClock: () => clock,
        };
        return {
          idleHidden,
          optFeed: readFeed('t46-root'),
          optBarHidden: bar.hidden,
          optBarLabel: bar.querySelector('[data-part="activity-label"]')?.textContent ?? '',
          optBarPhase: bar.dataset.phase ?? '',
          optSr: sr?.textContent ?? '',
          optSrRole: sr?.getAttribute('role') ?? '',
          optSrLive: sr?.getAttribute('aria-live') ?? '',
          optPinned,
        };
      })()`);
      assert.equal(step1.idleHidden, true);
      assert.equal(step1.optFeed, '@lead looking\u2026');
      assert.equal(step1.optBarHidden, false);
      assert.equal(step1.optBarLabel, '@lead looking\u2026');
      assert.equal(step1.optBarPhase, 'looking');
      assert.equal(step1.optSr, '@lead looking\u2026');
      assert.equal(step1.optSrRole, 'status');
      assert.equal(step1.optSrLive, 'polite');
      assert.equal(step1.optPinned, true);
      await saveShot('t46_01_looking_1440x900');

      // 2. Server wake + prefix-forked `lead-f-9a1b2c` turn + live trace thought & tool preview (while scrolled up + composer focused).
      const step2 = await session.eval<{
        thinkFeed: string;
        thinkLabel: string;
        thinkPreviewKind: string;
        thinkPreviewText: string;
        thinkSameBar: boolean;
        workFeed: string;
        workLabel: string;
        workMeta: string;
        workElapsed: string;
        srUnchangedOnThought: boolean;
        focusKept: boolean;
        draftKept: boolean;
        scrollDelta: number;
        docOverflow: number;
        threadOverflow: number;
        barOverflow: number;
      }>(`(async () => {
        const S = window.__t46;
        const t0 = S.getClock();
        S.setClock(t0 + 2_500);
        const now = S.getClock();
        const reply = S.mkMsg('t46-reply-new', 'human:jdoe', 'Following up inside the thread!', t0, 30, 't46-root');
        const trunk = S.mkAgent('lead', 'lead', { active_turn: true, active_phase: 'working', active_thread: 't46-other', active_node: 't46-other', active_turn_started_ms: t0 - 5_000 });
        const wake = S.mkWake('agent:lead', [{ node_id: 't46-reply-new', thread_id: 't46-root', source_seq: 30, at_ms: t0 }]);
        const fork = S.mkAgent('lead-f-9a1b2c', 'lead', {
          fork_of: 'lead', fork_origin_thread: 't46-root', fork_origin_node: 't46-reply-new',
          active_turn: true, active_phase: 'looking', active_thread: 't46-root', active_node: 't46-reply-new',
          active_turn_started_ms: t0 + 100, active_since_ms: t0, active_wake_seq: 31,
        }, ['ephemeral', 'fork_of:lead']);
        S.h.state.setNodes([...S.baseMsgs, reply, trunk, fork, wake]);
        await S.settle(60);

        // Scroll up and focus composer before streaming thoughts & tool calls.
        const sc = S.threadFeed.scrollerElement;
        sc.scrollTop = Math.max(0, sc.scrollHeight - sc.clientHeight - 160);
        sc.dispatchEvent(new Event('scroll'));
        await S.settle(40);
        const preScroll = sc.scrollTop;
        S.composer.value = 'unsent follow-up draft';
        S.composer.focus();

        document.dispatchEvent(new CustomEvent('imp-trace-progress', {
          detail: { seq: 101, agentId: 'lead-f-9a1b2c', turn: 1, step: 1, kind: 'model.thought', createdAt: now - 1_000, text: 'Checking how child reply wakes resolve to the parent thread root.' },
        }));
        await S.settle(90);
        const sr = S.bar.querySelector('.swarm-activity-sr');
        const srAfterThink = sr.textContent;
        const thinkFeed = S.readFeed('t46-root');
        const thinkLabel = S.bar.querySelector('[data-part="activity-label"]').textContent;
        const thinkPreviewKind = S.bar.querySelector('[data-part="activity-preview-kind"]').textContent;
        const thinkPreviewText = S.bar.querySelector('[data-part="activity-preview-text"]').textContent;
        const thinkSameBar = S.threadSlot.querySelector('.swarm-thread-activity') === S.bar;

        // Second thought chunk should NOT change SR text.
        document.dispatchEvent(new CustomEvent('imp-trace-progress', {
          detail: { seq: 102, agentId: 'lead-f-9a1b2c', turn: 1, step: 1, kind: 'model.thought', createdAt: now - 500, text: '\\nInspecting thread activity projection and SSE trace forwarding.' },
        }));
        await S.settle(100);
        const srUnchangedOnThought = sr.textContent === srAfterThink;

        // Tool call upgrades both channel & thread bar to working with active tool label.
        document.dispatchEvent(new CustomEvent('imp-trace-progress', {
          detail: { seq: 103, agentId: 'lead-f-9a1b2c', turn: 1, step: 2, kind: 'tool.call', createdAt: now - 100, tool: 'read_file', callId: 'call-1' },
        }));
        await S.settle(90);
        const threadEl = S.threadSlot.querySelector('.swarm-thread');
        return {
          thinkFeed, thinkLabel, thinkPreviewKind, thinkPreviewText, thinkSameBar,
          workFeed: S.readFeed('t46-root'),
          workLabel: S.bar.querySelector('[data-part="activity-label"]').textContent,
          workMeta: S.bar.querySelector('[data-part="activity-meta"]').textContent,
          workElapsed: S.bar.querySelector('[data-part="activity-elapsed"]').textContent,
          srUnchangedOnThought,
          focusKept: document.activeElement === S.composer,
          draftKept: S.composer.value === 'unsent follow-up draft',
          scrollDelta: Math.abs(sc.scrollTop - preScroll),
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          threadOverflow: threadEl.scrollWidth - threadEl.clientWidth,
          barOverflow: S.bar.scrollWidth - S.bar.clientWidth,
        };
      })()`);
      assert.equal(step2.thinkFeed, '@lead-f-9a1b2c thinking\u2026');
      assert.equal(step2.thinkLabel, '@lead-f-9a1b2c thinking\u2026');
      assert.equal(step2.thinkPreviewKind, 'Thought');
      assert.equal(step2.thinkPreviewText, 'Checking how child reply wakes resolve to the parent thread root.');
      assert.equal(step2.thinkSameBar, true);
      assert.equal(step2.srUnchangedOnThought, true);
      assert.equal(step2.workFeed, '@lead-f-9a1b2c working\u2026');
      assert.equal(step2.workLabel, '@lead-f-9a1b2c working\u2026');
      assert.equal(step2.workMeta, 'running read_file \u00b7 2 steps');
      assert.equal(step2.workElapsed, '2s');
      assert.equal(step2.focusKept, true);
      assert.equal(step2.draftKept, true);
      assert.ok(step2.scrollDelta <= 1, `expected scroll preserved when scrolled up, delta=${step2.scrollDelta}`);
      assert.ok(step2.docOverflow <= 0, `desktop docOverflow=${step2.docOverflow}`);
      assert.ok(step2.threadOverflow <= 0, `desktop threadOverflow=${step2.threadOverflow}`);
      assert.ok(step2.barOverflow <= 0, `desktop barOverflow=${step2.barOverflow}`);
      await saveShot('t46_02_working_preview_1440x900');

      // 3. Expand Details drawer, check keyed step list & thought text, then check mobile 443x862 (0 overflow, >=44px toggle).
      const step3 = await session.eval<{
        expanded: boolean;
        detailsHidden: boolean;
        previewHidden: boolean;
        thoughtHasBoth: boolean;
        stepText: string;
        stepState: string;
        sameStepLi: boolean;
        replyStatus: string;
      }>(`(async () => {
        const S = window.__t46;
        S.threadFeed.jumpToLatest();
        const toggle = S.bar.querySelector('[data-part="activity-toggle"]');
        toggle.click();
        await S.settle(60);
        const li0 = S.bar.querySelector('.swarm-activity-step');
        document.dispatchEvent(new CustomEvent('imp-trace-progress', {
          detail: { seq: 104, agentId: 'lead-f-9a1b2c', turn: 1, step: 2, kind: 'tool.done', createdAt: S.getClock(), tool: 'read_file', callId: 'call-1', ok: true },
        }));
        await S.settle(60);
        const li1 = S.bar.querySelector('.swarm-activity-step');
        const thought = S.bar.querySelector('[data-part="activity-thought"]').textContent ?? '';
        const replyStatus = S.threadSlot.querySelector('article[data-message-id="t46-reply-new"] .swarm-entry-status')?.textContent ?? '';
        return {
          expanded: toggle.getAttribute('aria-expanded') === 'true',
          detailsHidden: S.bar.querySelector('[data-part="activity-details"]').hidden,
          previewHidden: S.bar.querySelector('[data-part="activity-preview"]').hidden,
          thoughtHasBoth: thought.includes('Checking how child reply') && thought.includes('Inspecting thread activity'),
          stepText: li1?.querySelector('.swarm-activity-step-name')?.textContent ?? '',
          stepState: li1?.querySelector('.swarm-activity-step-state')?.textContent ?? '',
          sameStepLi: li0 === li1,
          replyStatus,
        };
      })()`);
      assert.equal(step3.expanded, true);
      assert.equal(step3.detailsHidden, false);
      assert.equal(step3.previewHidden, true);
      assert.equal(step3.thoughtHasBoth, true);
      assert.equal(step3.stepText, 'read_file');
      assert.equal(step3.stepState, 'Done');
      assert.equal(step3.sameStepLi, true);
      assert.equal(step3.replyStatus, '@lead-f-9a1b2c thinking\u2026');
      await saveShot('t46_03_expanded_1440x900');

      await setViewport(session, 443, 862, true);
      const mob = await session.eval<{ docOverflow: number; barOverflow: number; toggleH: number; toggleW: number; barVisible: boolean }>(`(async () => {
        const S = window.__t46;
        S.resp.sync('t46-root', 443);
        const toggle = S.bar.querySelector('[data-part="activity-toggle"]');
        toggle.click(); // collapse back to compact preview for mobile screenshot
        await S.settle(120);
        const tr = toggle.getBoundingClientRect();
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          barOverflow: S.bar.scrollWidth - S.bar.clientWidth,
          toggleH: tr.height,
          toggleW: tr.width,
          barVisible: !S.bar.hidden && S.bar.getBoundingClientRect().height > 0,
        };
      })()`);
      assert.equal(mob.barVisible, true);
      assert.ok(mob.docOverflow <= 0, `mobile docOverflow=${mob.docOverflow}`);
      assert.ok(mob.barOverflow <= 0, `mobile barOverflow=${mob.barOverflow}`);
      assert.ok(mob.toggleH >= 44 && mob.toggleW >= 44, `mobile toggle touch target ${mob.toggleW}x${mob.toggleH} < 44x44`);
      await saveShot('t46_04_mobile_thread_443x862');

      // 4. Fork completes -> clears both feed root badge and bottom-of-thread bar immediately, leaving t46-other active.
      await setViewport(session, 1440, 900, false);
      const step4 = await session.eval<{ feedRoot: string; feedOther: string; barHidden: boolean; errors: string[] }>(`(async () => {
        const S = window.__t46;
        S.resp.sync('t46-root', 1440);
        const now = S.getClock() + 500;
        S.setClock(now);
        const reply = S.mkMsg('t46-reply-new', 'human:jdoe', 'Following up inside the thread!', now - 3_000, 30, 't46-root');
        const ans = S.mkMsg('t46-ans', 'agent:lead', 'All set — live activity now tracks thread replies.', now, 32, 't46-root');
        const trunk = S.mkAgent('lead', 'lead', { active_turn: true, active_phase: 'working', active_thread: 't46-other', active_node: 't46-other', active_turn_started_ms: now - 8_000, fork_consumed_seqs: [30, 31] });
        const wake = S.mkWake('agent:lead', [{ node_id: 't46-reply-new', thread_id: 't46-root', source_seq: 30, at_ms: now - 3_000 }]);
        document.dispatchEvent(new CustomEvent('imp-trace-progress', {
          detail: { seq: 105, agentId: 'lead-f-9a1b2c', turn: 1, step: 2, kind: 'turn.done', createdAt: now, status: 'completed' },
        }));
        S.h.state.setNodes([...S.baseMsgs, reply, ans, trunk, wake]);
        await S.settle(90);
        return {
          feedRoot: S.readFeed('t46-root'),
          feedOther: S.readFeed('t46-other'),
          barHidden: S.bar.hidden,
          errors: [...window.__w4Errors],
        };
      })()`);
      assert.equal(step4.feedRoot, '');
      assert.equal(step4.feedOther, '@lead working\u2026');
      assert.equal(step4.barHidden, true);
      assert.deepEqual(step4.errors, []);
      await saveShot('t46_05_cleared_1440x900');
      await session.eval(`(() => { const S = window.__t46; if (!S) return; S.fm.unmount(); S.tm.unmount(); S.ac.abort(); S.h.destroy(); S.stage.replaceChildren(); delete window.__t46; })()`);
    } finally {
      await session.eval(`(() => { const S = window.__t46; if (!S) return; S.fm.unmount(); S.tm.unmount(); S.ac.abort(); S.h.destroy(); S.stage.replaceChildren(); delete window.__t46; })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-53: formats expanded thread activity Details view with sanitized markdown, structured sections, scroll preservation & 0 overflow (443x862 & 1440x900)', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_TASK53_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };

    try {
      await setViewport(session, 443, 862, true);
      const res = await session.eval<{
        sparseTaskHidden: boolean;
        sparseStepsHidden: boolean;
        sparseNoteHidden: boolean;
        hasHeading: boolean;
        inlineCodeCount: number;
        hasCodeBlock: boolean;
        hasQuote: boolean;
        taskStates: string[];
        progressIndeterminate: boolean;
        hasScript: boolean;
        hasBadImg: boolean;
        hasJsHref: boolean;
        hasRawBacktick: boolean;
        hasUndefNull: boolean;
        taskSecVisible: boolean;
        taskStepText: string;
        noteVisible: boolean;
        stepCount: string;
        stepStates: string[];
        stepIcons: string[];
        metaText: string;
        metaClipped: boolean;
        elapsedText: string;
        toggleW: number;
        toggleH: number;
        pillH: number;
        regionRole: string | null;
        scrollPreserved: boolean;
        sameThoughtEl: boolean;
        sameFirstStep: boolean;
        stillExpanded: boolean;
        docOverflow: number;
        threadOverflow: number;
        barOverflow: number;
        detailsOverflow: number;
        errors: string[];
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const html = document.documentElement;
        const prevTheme = html.dataset.theme;
        const prevScheme = html.dataset.scheme;
        html.dataset.theme = 'terminal-one-dark';
        html.dataset.scheme = 'dark';

        const { createHarness, swarm } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=chat&thread=t53-root');
        const base = Date.now();
        const started = base - (31 * 60 + 8) * 1000;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settle = async (ms = 80) => { await wait(ms); await frames(); };

        const root = {
          id: 't53-root', tags: ['message'], owner: 'agent:lead',
          body: { body: "[task] task-50 created (todo, P1): Mobile: don't auto-focus composer/keyboard when entering thread or channel view by agent:lead", author: 'agent:lead', node_id: 'task-50', thread_id: 't53-root', created_at: started, seq: 1 },
          version: 1, created_at: started, updated_at: started, deleted: false,
        };
        const reply = {
          id: 't53-r1', tags: ['message'], owner: 'agent:worker-task-50',
          body: { body: '[task] task-50 updated (pending_cl: 1050146093) by agent:worker-task-50', author: 'agent:worker-task-50', node_id: 'task-50', thread_id: 't53-root', reply_to: 't53-root', created_at: base - 900_000, seq: 2 },
          version: 1, created_at: base - 900_000, updated_at: base - 900_000, deleted: false,
        };
        const mkWorker = (extraMeta = {}) => ({
          id: 'agent:worker-task-50', tags: ['actor', 'agent', 'role:worker'], owner: 'agent:worker-task-50',
          body: { id: 'worker-task-50', name: 'worker-task-50', role: 'worker', heartbeat_ms: base - 100, meta: { active_turn: true, active_phase: 'thinking', active_thread: 't53-root', active_node: 't53-root', active_turn_started_ms: started, active_since_ms: started, ...extraMeta } },
          version: 1, created_at: started, updated_at: base - 100, deleted: false,
        });
        const taskNode = {
          id: 'task-50', tags: ['task', 'status:in_progress', 'priority:1'], owner: 'agent:lead',
          body: { title: 'Suppress mobile auto-focus', status: 'in_progress', thread_id: 't53-root', active_form: 'Verifying focus guards at 443x862 and 1440x900' },
          version: 1, created_at: started, updated_at: base - 200, deleted: false,
        };

        const h = createHarness({ nodes: [root, reply, mkWorker()], edges: [], now: () => base, staleAfterMs: 120_000, pendingWakeTtlMs: 30_000, tickMs: 0 });
        const chatBox = document.createElement('div');
        chatBox.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        const feedSlot = document.createElement('div');
        const threadSlot = document.createElement('div');
        stage.append(chatBox);
        const ac = new AbortController();
        const resp = swarm.attachResponsiveChatStage({ container: chatBox, feedSlot, threadSlot, signal: ac.signal, onRequestCloseThread: () => {} });
        resp.sync('t53-root', 443);
        const fm = await h.mountWidget('swarm.feed', feedSlot, { view: 'chat', thread: 't53-root', selfId: 'jdoe' });
        const tm = await h.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 't53-root', selfId: 'jdoe' });
        await settle();

        const bar = threadSlot.querySelector('.swarm-thread-activity');
        const toggle = bar.querySelector('[data-part="activity-toggle"]');
        const details = bar.querySelector('[data-part="activity-details"]');
        const emit = (detail) => document.dispatchEvent(new CustomEvent('imp-trace-progress', { detail: { agentId: 'worker-task-50', turn: 1, createdAt: base - 50, ...detail } }));

        // Sparse: thought only -> Current step, Tool calls, and Earlier trimmed stay hidden.
        emit({ seq: 1, step: 1, kind: 'model.thought', text: 'Checking \`swarm.thread\` focus handling.' });
        await settle(100);
        toggle.click();
        await settle(60);
        const sparseTaskHidden = bar.querySelector('[data-part="activity-task-section"]').hidden;
        const sparseStepsHidden = bar.querySelector('[data-part="activity-steps-section"]').hidden;
        const sparseNoteHidden = bar.querySelector('[data-part="activity-thought-note"]').hidden;

        // Rich markdown + XSS + long tokens + truncation + task active_form + 3 tool states.
        h.state.setNodes([root, reply, taskNode, mkWorker({ active_phase: 'working', active_node: 'task-50', working_on: 'task-50' })]);
        const pad = 'Earlier analysis line covering thread focus restoration and route transitions.\\n'.repeat(24);
        const rich = [
          '### Focus guard check',
          'On initial load of \`/?thread=…\`, **mountWorkbench** never calls \`omnibox.focus()\`, and \`swarm.thread\` focuses \`wrap\` instead of opening the keyboard.',
          '> Keep the full reading viewport open on mobile.',
          [
            '- [x] Audit \`focusOmniboxInput\` and \`nav_stack.ts\`',
            '- [~] Verify \`/workspace/very/long/unbreakable/path/plugins/swarm/ui/tests/feed_reply_thread_cdp.test.ts\`',
            '- [ ] Check https://example.com/changes/7699b5631bc20701330905137cee32dd96abb0b3865b6ae38be94cda711cab9f',
          ].join('\\n'),
          ['\`\`\`ts', 'if (shouldSuppressAutoFocus(win)) wrap.focus();', '\`\`\`'].join('\\n'),
          '<script>window.__t53Xss=1</script><img src=x onerror="window.__t53Xss=2"> [bad](javascript:alert(1))',
        ].join('\\n\\n');
        emit({ seq: 2, step: 2, kind: 'model.thought', text: pad + '\\n' + rich });
        emit({ seq: 3, step: 2, kind: 'tool.call', tool: 'read_file', callId: 'c1' });
        emit({ seq: 4, step: 2, kind: 'tool.done', tool: 'read_file', callId: 'c1', ok: true });
        emit({ seq: 5, step: 3, kind: 'tool.call', tool: 'grep', callId: 'c2' });
        emit({ seq: 6, step: 3, kind: 'tool.done', tool: 'grep', callId: 'c2', ok: false });
        emit({ seq: 7, step: 4, kind: 'tool.call', tool: 'run_shell_command', callId: 'c3' });
        await settle(120);

        const thought = bar.querySelector('[data-part="activity-thought"]');
        const firstStep = bar.querySelector('.swarm-activity-step');
        // Scroll up inside details and verify a subsequent SSE tick preserves scrollTop, open state, and DOM identity.
        details.scrollTop = 24;
        await settle(40);
        const beforeTop = details.scrollTop;
        emit({ seq: 8, step: 4, kind: 'tool.call', tool: 'workspace_diff', callId: 'c4' });
        emit({ seq: 9, step: 4, kind: 'tool.done', tool: 'workspace_diff', callId: 'c4', ok: true });
        await settle(100);
        const scrollPreserved = details.scrollHeight > details.clientHeight + 40 && Math.abs(details.scrollTop - beforeTop) <= 1;

        const meta = bar.querySelector('[data-part="activity-meta"]');
        const tr = toggle.getBoundingClientRect();
        const pr = toggle.querySelector('.swarm-activity-toggle-pill').getBoundingClientRect();
        const threadEl = threadSlot.querySelector('.swarm-thread');
        const taskLis = [...thought.querySelectorAll('li[data-task]')];
        const progCb = thought.querySelector('li[data-task="progress"] input[type="checkbox"]');
        const nonCodeText = [...thought.querySelectorAll('p, li')].map((n) => n.textContent ?? '').join(' ');

        window.__t53 = { h, fm, tm, ac, resp, stage, bar, details, threadEl, settle, prevTheme, prevScheme };
        return {
          sparseTaskHidden, sparseStepsHidden, sparseNoteHidden,
          hasHeading: Boolean(thought.querySelector('h3')),
          inlineCodeCount: thought.querySelectorAll(':not(pre) > code').length,
          hasCodeBlock: Boolean(thought.querySelector('imp-code-block')),
          hasQuote: Boolean(thought.querySelector('blockquote')),
          taskStates: taskLis.map((li) => li.getAttribute('data-task') ?? ''),
          progressIndeterminate: Boolean(progCb && progCb.indeterminate),
          hasScript: Boolean(thought.querySelector('script')) || Boolean(window.__t53Xss),
          hasBadImg: Boolean(thought.querySelector('img[onerror]')),
          hasJsHref: [...thought.querySelectorAll('a[href]')].some((a) => /^javascript:/i.test(a.getAttribute('href') ?? '')),
          hasRawBacktick: nonCodeText.includes('\`'),
          hasUndefNull: /\\b(?:undefined|null)\\b/.test(details.textContent ?? ''),
          taskSecVisible: !bar.querySelector('[data-part="activity-task-section"]').hidden,
          taskStepText: bar.querySelector('[data-part="activity-task-step"]').textContent ?? '',
          noteVisible: !bar.querySelector('[data-part="activity-thought-note"]').hidden,
          stepCount: bar.querySelector('[data-part="activity-steps-count"]').textContent ?? '',
          stepStates: [...bar.querySelectorAll('.swarm-activity-step-state')].map((n) => n.textContent ?? ''),
          stepIcons: [...bar.querySelectorAll('.swarm-activity-step-icon:not([hidden])')].map((n) => n.getAttribute('name') ?? ''),
          metaText: meta.textContent ?? '',
          metaClipped: meta.scrollWidth > meta.clientWidth + 1,
          elapsedText: bar.querySelector('[data-part="activity-elapsed"]').textContent ?? '',
          toggleW: tr.width, toggleH: tr.height, pillH: pr.height,
          regionRole: details.getAttribute('role'),
          scrollPreserved,
          sameThoughtEl: bar.querySelector('[data-part="activity-thought"]') === thought,
          sameFirstStep: bar.querySelector('.swarm-activity-step') === firstStep,
          stillExpanded: toggle.getAttribute('aria-expanded') === 'true' && !details.hidden,
          docOverflow: html.scrollWidth - html.clientWidth,
          threadOverflow: threadEl.scrollWidth - threadEl.clientWidth,
          barOverflow: bar.scrollWidth - bar.clientWidth,
          detailsOverflow: details.scrollWidth - details.clientWidth,
          errors: [...window.__w4Errors],
        };
      })()`);

      assert.equal(res.sparseTaskHidden, true);
      assert.equal(res.sparseStepsHidden, true);
      assert.equal(res.sparseNoteHidden, true);
      assert.equal(res.hasHeading, true);
      assert.ok(res.inlineCodeCount >= 6, `expected >= 6 inline code spans, got ${res.inlineCodeCount}`);
      assert.equal(res.hasCodeBlock, true);
      assert.equal(res.hasQuote, true);
      assert.deepEqual(res.taskStates, ['done', 'progress', 'todo']);
      assert.equal(res.progressIndeterminate, true);
      assert.equal(res.hasScript, false);
      assert.equal(res.hasBadImg, false);
      assert.equal(res.hasJsHref, false);
      assert.equal(res.hasRawBacktick, false);
      assert.equal(res.hasUndefNull, false);
      assert.equal(res.taskSecVisible, true);
      assert.equal(res.taskStepText, 'Verifying focus guards at 443x862 and 1440x900');
      assert.equal(res.noteVisible, true);
      assert.equal(res.stepCount, '4');
      assert.deepEqual(res.stepStates, ['Done', 'Failed', 'Running', 'Done']);
      assert.deepEqual(res.stepIcons, ['check', 'x-circle', 'check']);
      assert.equal(res.metaText, 'running run_shell_command \u00b7 4 steps');
      assert.equal(res.metaClipped, false, 'expected meta line unclipped on 443px mobile');
      assert.equal(res.elapsedText, '31m 8s');
      assert.ok(res.toggleW >= 44 && res.toggleH >= 44, `mobile touch target ${res.toggleW}x${res.toggleH} < 44x44`);
      assert.ok(res.pillH <= 32, `expected compact toggle pill <= 32px, got ${res.pillH}`);
      assert.equal(res.regionRole, 'region');
      assert.equal(res.scrollPreserved, true);
      assert.equal(res.sameThoughtEl, true);
      assert.equal(res.sameFirstStep, true);
      assert.equal(res.stillExpanded, true);
      assert.ok(res.docOverflow <= 0, `mobile docOverflow=${res.docOverflow}`);
      assert.ok(res.threadOverflow <= 0, `mobile threadOverflow=${res.threadOverflow}`);
      assert.ok(res.barOverflow <= 0, `mobile barOverflow=${res.barOverflow}`);
      assert.ok(res.detailsOverflow <= 0, `mobile detailsOverflow=${res.detailsOverflow}`);
      assert.deepEqual(res.errors, []);

      // Capture top (Current step + Earlier trimmed), rich markdown, bottom (Tool calls), and desktop dark/light.
      await session.eval(`(async () => { const S = window.__t53; S.details.scrollTop = 0; await S.settle(40); })()`);
      await saveShot('t53_mobile_top_443x862_dark');
      await session.eval(`(async () => {
        const S = window.__t53;
        const h3 = S.details.querySelector('[data-part="activity-thought"] h3');
        if (h3) S.details.scrollTop += h3.getBoundingClientRect().top - S.details.getBoundingClientRect().top - 12;
        await S.settle(40);
      })()`);
      await saveShot('t53_mobile_md_443x862_dark');
      await session.eval(`(async () => { const S = window.__t53; S.details.scrollTop = S.details.scrollHeight; await S.settle(40); })()`);
      await saveShot('t53_mobile_bottom_443x862_dark');

      await setViewport(session, 1440, 900, false);
      const desk = await session.eval<{ docOverflow: number; threadOverflow: number; detailsOverflow: number }>(`(async () => {
        const S = window.__t53;
        S.resp.sync('t53-root', 1440);
        await S.settle(60);
        const h3 = S.details.querySelector('[data-part="activity-thought"] h3');
        if (h3) S.details.scrollTop += h3.getBoundingClientRect().top - S.details.getBoundingClientRect().top - 12;
        await S.settle(40);
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          threadOverflow: S.threadEl.scrollWidth - S.threadEl.clientWidth,
          detailsOverflow: S.details.scrollWidth - S.details.clientWidth,
        };
      })()`);
      assert.ok(desk.docOverflow <= 0, `desktop docOverflow=${desk.docOverflow}`);
      assert.ok(desk.threadOverflow <= 0, `desktop threadOverflow=${desk.threadOverflow}`);
      assert.ok(desk.detailsOverflow <= 0, `desktop detailsOverflow=${desk.detailsOverflow}`);
      await saveShot('t53_desktop_1440x900_dark');

      await session.eval(`(async () => {
        document.documentElement.dataset.theme = 'warm-paper';
        document.documentElement.dataset.scheme = 'light';
        window.__t53.details.scrollTop = window.__t53.details.scrollHeight;
        await window.__t53.settle(60);
      })()`);
      await saveShot('t53_desktop_1440x900_light');
    } finally {
      await session.eval(`(() => {
        const S = window.__t53;
        if (!S) return;
        document.documentElement.dataset.theme = S.prevTheme ?? 'default';
        document.documentElement.dataset.scheme = S.prevScheme ?? 'light';
        S.fm.unmount(); S.tm.unmount(); S.ac.abort(); S.h.destroy(); S.stage.replaceChildren();
        delete window.__t53;
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-150: Linked Work popover scrolls smoothly without snap-back across touch, wheel, keyboard, SSE & outer scroll (443x862 & 1440x900)', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_TASK150_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    const maxDrop = (xs: readonly number[]): number => {
      let peak = -Infinity;
      let drop = 0;
      for (const x of xs) {
        if (x > peak) peak = x;
        else if (peak - x > drop) drop = peak - x;
      }
      return drop;
    };

    try {
      await setViewport(session, 443, 862, true);
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

      const setup = await session.eval<{
        open: boolean;
        side: string;
        clientH: number;
        scrollH: number;
        maxBlockSize: string;
        overscrollY: string;
        touchAction: string;
        cx: number;
        cy: number;
        feedTop: number;
        headTop: number;
        docOverflow: number;
        bodyOverflow: number;
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const html = document.documentElement;
        const prevTheme = html.dataset.theme;
        const prevScheme = html.dataset.scheme;
        html.dataset.theme = 'terminal-one-dark';
        html.dataset.scheme = 'dark';
        html.style.setProperty('--imp-reserve-top', '52px');
        html.style.setProperty('--imp-reserve-bottom', '112px');

        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?focus=t150-focus');
        const base = Date.now();
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settle = async (ms = 80) => { await wait(ms); await frames(); };

        const mkMsg = (id, seq, text) => ({
          id, tags: ['message'], owner: 'human:jdoe',
          body: { body: text, author: 'human:jdoe', created_at: base - (30 - seq) * 60_000, seq },
          version: 1, created_at: base - (30 - seq) * 60_000, updated_at: base - (30 - seq) * 60_000, deleted: false,
        });
        const msgs = [];
        for (let i = 1; i <= 14; i++) {
          const id = i === 7 ? 't150-origin' : (i === 9 ? 't150-focus' : 't150-m-' + i);
          const body = i === 7
            ? 'Please unblock the release gate across the four failing checks listed below.'
            : 'Follow-up note ' + i + ' covering queue health, review routing, and release readiness for the sprint.';
          msgs.push(mkMsg(id, i, body));
        }
        const mkTask = (id, status, title, extra = {}, version = 1) => ({
          id, tags: ['task', 'status:' + status, 'priority:1'], owner: 'agent:lead',
          body: { title, status, thread_id: 't150-th-' + id, origin_message_id: 't150-origin', ...extra },
          version, created_at: base - 500_000, updated_at: base - 10_000 + version, deleted: false,
        });
        const mkTasks = (extra = {}) => [
          mkTask('task-132', 'in_progress', 'Fix \`clippy::type_complexity\` in \`packages/turn\` blocking release sync', {
            dispatched_worker: 'worker-task-132',
            active_form: extra.activeForm ?? 'Re-running staged checks after transient timing flake in plot math',
          }, extra.v ?? 1),
          mkTask('task-133', 'approved', 'Pass \`--features bin-assets\` to \`health_probes_test\` in \`tools/verify/test.sh\`'),
          mkTask('task-136', extra.t136Status ?? 'in_review', 'Fix \`specs/offline.md:573\` false positive blocking release gate check', {}, extra.v ?? 1),
          mkTask('task-137', 'in_review', 'Trim stale fixture output in \`tools/verify/audit.sh\` and confirm clean exit'),
          ...(extra.includeFifth ? [mkTask('task-138', 'todo', 'Document release gate retry policy in \`docs/release.md\`', {
            summary: 'Adds concise troubleshooting checklist for operators.',
          })] : []),
        ];

        const h = createHarness({ nodes: [...msgs, ...mkTasks()], edges: [], now: () => base, tickMs: 0 });
        const feedSlot = document.createElement('div');
        feedSlot.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        stage.append(feedSlot);
        const fm = await h.mountWidget('swarm.feed', feedSlot, { view: 'chat', focus: 't150-focus', selfId: 'jdoe' });
        await settle(120);

        const feedEl = feedSlot.querySelector('imp-feed');
        const sc = feedEl.scrollerElement;
        const positionPill = async (targetTop) => {
          feedEl.scrollToItem('t150-origin', { align: 'center' });
          await settle(60);
          const pill = feedSlot.querySelector('article[data-message-id="t150-origin"] .swarm-prov-pill');
          const delta = pill.getBoundingClientRect().top - targetTop;
          sc.scrollTop += delta;
          await settle(60);
          return feedSlot.querySelector('article[data-message-id="t150-origin"] .swarm-prov-pill');
        };

        const pill = await positionPill(410);
        pill.click();
        await settle(120);

        const pop = feedSlot.querySelector('.swarm-prov-popover');
        const bar = pop.querySelector('.swarm-prov-pop-bar');
        const body = pop.querySelector('.swarm-prov-pop-body');
        const samples = [];
        let styleMutations = 0;
        const mo = new MutationObserver(() => { styleMutations++; });
        mo.observe(pop, { attributes: true, attributeFilter: ['style'] });
        body.addEventListener('scroll', () => { samples.push(body.scrollTop); }, { passive: true });
        let sampling = false;
        const tick = () => { if (!sampling) return; samples.push(body.scrollTop); requestAnimationFrame(tick); };
        const startTrace = () => { samples.length = 0; styleMutations = 0; sampling = true; samples.push(body.scrollTop); requestAnimationFrame(tick); };
        const stopTrace = () => { sampling = false; samples.push(body.scrollTop); return { samples: [...samples], styleMutations }; };

        window.__t150 = { h, fm, stage, msgs, mkTasks, sc, positionPill, pop, bar, body, mo, settle, startTrace, stopTrace, prevTheme, prevScheme };
        const r = body.getBoundingClientRect();
        const cs = getComputedStyle(body);
        return {
          open: pop.open,
          side: pop.dataset.side ?? '',
          clientH: body.clientHeight,
          scrollH: body.scrollHeight,
          maxBlockSize: pop.style.maxBlockSize,
          overscrollY: cs.overscrollBehaviorY,
          touchAction: cs.touchAction,
          cx: Math.round(r.left + r.width / 2),
          cy: Math.round(r.top + r.height / 2),
          feedTop: sc.scrollTop,
          headTop: bar.getBoundingClientRect().top,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bodyOverflow: body.scrollWidth - body.clientWidth,
        };
      })()`);

      assert.equal(setup.open, true);
      assert.equal(setup.overscrollY, 'contain');
      assert.equal(setup.touchAction, 'pan-y');
      assert.ok(setup.scrollH - setup.clientH >= 80, `expected scrollable clamped popover, got ${setup.clientH}/${setup.scrollH} (max=${setup.maxBlockSize})`);
      // Keep natural scrollHeight <= 28rem (448px) so clearing maxBlockSize eliminates overflow and drops scrollTop to 0 in Blink.
      assert.ok(setup.scrollH <= 448, `expected natural body scrollHeight <= 448px, got ${setup.scrollH}`);
      assert.ok(setup.clientH < 400, `expected viewport-clamped body < 400px, got ${setup.clientH}`);
      assert.ok(setup.docOverflow <= 0, `mobile docOverflow=${setup.docOverflow}`);
      assert.ok(setup.bodyOverflow <= 0, `mobile bodyOverflow=${setup.bodyOverflow}`);

      // 1. Mobile touch drag + momentum fling past bottom: smooth, monotonic, contained, 0 style churn.
      await session.eval('window.__t150.startTrace()');
      const touchStartY = setup.cy + 80;
      await session.send('Input.dispatchTouchEvent', {
        type: 'touchStart',
        touchPoints: [{ x: setup.cx, y: touchStartY, id: 1 }],
      });
      for (let i = 1; i <= 10; i++) {
        await session.send('Input.dispatchTouchEvent', {
          type: 'touchMove',
          touchPoints: [{ x: setup.cx, y: Math.round(touchStartY - (180 * i) / 10), id: 1 }],
        });
        await new Promise((r) => setTimeout(r, 16));
      }
      await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      const afterTouch = await session.eval<{
        scrollTop: number; maxScroll: number; open: boolean; feedTop: number; headTop: number;
        samples: number[]; styleMutations: number; hit: string;
      }>(`(async () => {
        const S = window.__t150;
        await S.settle(200);
        const tr = S.stopTrace();
        const hitEl = document.elementFromPoint(${setup.cx}, ${touchStartY});
        return {
          scrollTop: S.body.scrollTop,
          maxScroll: S.body.scrollHeight - S.body.clientHeight,
          open: S.pop.open,
          feedTop: S.sc.scrollTop,
          headTop: S.bar.getBoundingClientRect().top,
          hit: hitEl ? hitEl.tagName + '.' + hitEl.className + ' inBody=' + S.body.contains(hitEl) : 'null',
          ...tr,
        };
      })()`);
      assert.equal(afterTouch.open, true, 'popover must stay open during touch scroll');
      assert.ok(
        afterTouch.scrollTop >= 80,
        `touch scroll snapped back or blocked: ${afterTouch.scrollTop}/${afterTouch.maxScroll} `
          + `mut=${afterTouch.styleMutations} feed=${setup.feedTop}->${afterTouch.feedTop} hit=${afterTouch.hit} `
          + `setup=${setup.clientH}/${setup.scrollH}@${setup.maxBlockSize}(${setup.side}) `
          + `samples=${JSON.stringify(afterTouch.samples)}`,
      );
      assert.ok(maxDrop(afterTouch.samples) <= 1, `touch scroll stuttered/snapped back by ${maxDrop(afterTouch.samples)}px: ${JSON.stringify(afterTouch.samples)}`);
      assert.equal(afterTouch.styleMutations, 0, 'inner touch scroll must not mutate popover inline style');
      assert.ok(Math.abs(afterTouch.feedTop - setup.feedTop) <= 1, `feed leaked scroll: ${setup.feedTop} -> ${afterTouch.feedTop}`);
      assert.ok(Math.abs(afterTouch.headTop - setup.headTop) <= 1, 'popover header must stay pinned');
      await saveShot('t150_mobile_443x862_scrolled');

      // 2. Live SSE update (changes active_form + pill width via status flip) & outer feed scroll preserve scrollTop.
      const afterSseAndOuter = await session.eval<{
        before: number; afterSse: number; sameFirstRow: boolean; open: boolean;
        popMaxBefore: string; popMaxAfter: string; afterOuter: number; maxScrollAfter: number;
        popRectMoved: boolean;
      }>(`(async () => {
        const S = window.__t150;
        const firstRow = S.body.querySelector('.swarm-prov-pop-item');
        S.body.scrollTop = Math.min(90, S.body.scrollHeight - S.body.clientHeight);
        await S.settle(60);
        const before = S.body.scrollTop;
        S.h.state.setNodes([...S.msgs, ...S.mkTasks({
          v: 2,
          activeForm: 'Uploading verified snapshot after green staged checks',
          t136Status: 'done',
        })]);
        await S.settle(120);
        const afterSse = S.body.scrollTop;
        const sameFirstRow = S.body.querySelector('.swarm-prov-pop-item') === firstRow;
        const popMaxBefore = S.pop.style.maxBlockSize;
        const rBefore = S.pop.getBoundingClientRect();
        // Scroll outer feed up by 30px so anchor moves down (expanding top-side clamp).
        S.sc.scrollTop = Math.max(0, S.sc.scrollTop - 30);
        await S.settle(120);
        const rAfter = S.pop.getBoundingClientRect();
        return {
          before,
          afterSse,
          sameFirstRow,
          open: S.pop.open,
          popMaxBefore,
          popMaxAfter: S.pop.style.maxBlockSize,
          afterOuter: S.body.scrollTop,
          maxScrollAfter: Math.max(0, S.body.scrollHeight - S.body.clientHeight),
          popRectMoved: Math.abs(rAfter.bottom - rBefore.bottom) >= 10 || Math.abs(rAfter.top - rBefore.top) >= 10,
        };
      })()`);
      assert.equal(afterSseAndOuter.open, true);
      assert.equal(afterSseAndOuter.sameFirstRow, true, 'preserveDom keeps first popover card');
      assert.ok(Math.abs(afterSseAndOuter.afterSse - afterSseAndOuter.before) <= 2, `SSE update shifted scrollTop: ${afterSseAndOuter.before} -> ${afterSseAndOuter.afterSse}`);
      assert.equal(afterSseAndOuter.popRectMoved, true, 'outer feed scroll must still reposition popover');
      const expectedOuter = Math.min(afterSseAndOuter.afterSse, afterSseAndOuter.maxScrollAfter);
      assert.ok(expectedOuter >= 40 && Math.abs(afterSseAndOuter.afterOuter - expectedOuter) <= 2, `outer feed scroll reset inner scrollTop: ${afterSseAndOuter.afterSse} -> ${afterSseAndOuter.afterOuter} (max=${afterSseAndOuter.maxScrollAfter})`);

      // 3. Mobile keyboard scroll (focus inside body -> ArrowDown + PageDown) & dismiss paths (Escape, close, outside tap).
      await session.eval(`(async () => {
        const S = window.__t150;
        S.body.scrollTop = 0;
        S.body.querySelector('.swarm-prov-pop-item[role="button"]').focus({ preventScroll: true });
        await S.settle(40);
        S.startTrace();
      })()`);
      await sendKey(session, 'ArrowDown', 'ArrowDown', 40);
      await sendKey(session, 'PageDown', 'PageDown', 34);
      const afterMobKey = await session.eval<{ scrollTop: number; samples: number[]; styleMutations: number }>(`(async () => {
        const S = window.__t150;
        await S.settle(160);
        return { scrollTop: S.body.scrollTop, ...S.stopTrace() };
      })()`);
      assert.ok(afterMobKey.scrollTop >= 60, `mobile keyboard scroll failed: ${afterMobKey.scrollTop}`);
      assert.ok(maxDrop(afterMobKey.samples) <= 1, `mobile keyboard scroll snapped back: ${JSON.stringify(afterMobKey.samples)}`);
      assert.equal(afterMobKey.styleMutations, 0);

      await sendKey(session, 'Escape', 'Escape', 27);
      const dismiss = await session.eval<{ afterEsc: boolean; afterCloseBtn: boolean; afterOutside: boolean }>(`(async () => {
        const S = window.__t150;
        await S.settle(60);
        const afterEsc = S.pop.open;
        const pill = document.querySelector('article[data-message-id="t150-origin"] .swarm-prov-pill');
        pill.click();
        await S.settle(60);
        S.pop.querySelector('[data-action="close-popover"]').click();
        await S.settle(60);
        const afterCloseBtn = S.pop.open;
        pill.click();
        await S.settle(60);
        document.getElementById('topbar').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerType: 'touch' }));
        await S.settle(60);
        return { afterEsc, afterCloseBtn, afterOutside: S.pop.open };
      })()`);
      assert.deepEqual(dismiss, { afterEsc: false, afterCloseBtn: false, afterOutside: false });

      // 4. Desktop 1440x900: wheel/trackpad + keyboard scroll with 0 snap-back, 0 feed leak, 0 overflow.
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await setViewport(session, 1440, 900, false);
      const desk = await session.eval<{
        cx: number; cy: number; clientH: number; scrollH: number; feedTop: number; headTop: number;
        docOverflow: number; bodyOverflow: number;
      }>(`(async () => {
        const S = window.__t150;
        S.h.state.setNodes([...S.msgs, ...S.mkTasks({ includeFifth: true, v: 3 })]);
        await S.settle(80);
        const pill = await S.positionPill(410);
        pill.click();
        await S.settle(120);
        const r = S.body.getBoundingClientRect();
        S.startTrace();
        return {
          cx: Math.round(r.left + r.width / 2),
          cy: Math.round(r.top + r.height / 2),
          clientH: S.body.clientHeight,
          scrollH: S.body.scrollHeight,
          feedTop: S.sc.scrollTop,
          headTop: S.bar.getBoundingClientRect().top,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bodyOverflow: S.body.scrollWidth - S.body.clientWidth,
        };
      })()`);
      assert.ok(desk.scrollH - desk.clientH >= 80, `expected scrollable desktop popover, got ${desk.clientH}/${desk.scrollH}`);
      assert.ok(desk.docOverflow <= 0, `desktop docOverflow=${desk.docOverflow}`);
      assert.ok(desk.bodyOverflow <= 0, `desktop bodyOverflow=${desk.bodyOverflow}`);

      for (let i = 0; i < 4; i++) {
        await session.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: desk.cx, y: desk.cy, deltaX: 0, deltaY: 120 });
        await session.eval('new Promise((r) => setTimeout(r, 40))');
      }
      const afterWheel = await session.eval<{
        scrollTop: number; open: boolean; feedTop: number; headTop: number;
        samples: number[]; styleMutations: number;
      }>(`(async () => {
        const S = window.__t150;
        await S.settle(160);
        return {
          scrollTop: S.body.scrollTop,
          open: S.pop.open,
          feedTop: S.sc.scrollTop,
          headTop: S.bar.getBoundingClientRect().top,
          ...S.stopTrace(),
        };
      })()`);
      assert.equal(afterWheel.open, true);
      assert.ok(afterWheel.scrollTop >= 80, `desktop wheel scroll blocked/reset: ${afterWheel.scrollTop}`);
      assert.ok(maxDrop(afterWheel.samples) <= 1, `desktop wheel scroll snapped back: ${JSON.stringify(afterWheel.samples)}`);
      assert.equal(afterWheel.styleMutations, 0);
      assert.ok(Math.abs(afterWheel.feedTop - desk.feedTop) <= 1, `desktop feed leaked scroll: ${desk.feedTop} -> ${afterWheel.feedTop}`);
      assert.ok(Math.abs(afterWheel.headTop - desk.headTop) <= 1);
      await saveShot('t150_desktop_1440x900_scrolled');

      await session.eval(`(async () => {
        const S = window.__t150;
        S.body.scrollTop = 0;
        S.body.querySelector('.swarm-prov-pop-item[role="button"]').focus({ preventScroll: true });
        await S.settle(40);
        S.startTrace();
      })()`);
      await sendKey(session, 'PageDown', 'PageDown', 34);
      const afterDeskKey = await session.eval<{ scrollTop: number; samples: number[]; errors: string[] }>(`(async () => {
        const S = window.__t150;
        await S.settle(160);
        return { scrollTop: S.body.scrollTop, samples: S.stopTrace().samples, errors: [...window.__w4Errors] };
      })()`);
      assert.ok(afterDeskKey.scrollTop >= 80, `desktop keyboard scroll failed: ${afterDeskKey.scrollTop}`);
      assert.ok(maxDrop(afterDeskKey.samples) <= 1, `desktop keyboard scroll snapped back: ${JSON.stringify(afterDeskKey.samples)}`);
      assert.deepEqual(afterDeskKey.errors, []);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await session.eval(`(() => {
        const S = window.__t150;
        const html = document.documentElement;
        html.style.removeProperty('--imp-reserve-top');
        html.style.removeProperty('--imp-reserve-bottom');
        if (!S) return;
        S.mo.disconnect();
        html.dataset.theme = S.prevTheme ?? 'default';
        html.dataset.scheme = S.prevScheme ?? 'light';
        S.fm.unmount(); S.h.destroy(); S.stage.replaceChildren();
        delete window.__t150;
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('ignores unrelated state.sync lastSeq bumps across agents_pet/agents/feed/thread and defers closed pet popover list rebuilds', async () => {
    await setViewport(cdp!, 1280, 800);
    const res = await cdp!.eval<{
      closedRows: number;
      edgeReadsOnSeq: number;
      mutationsOnSeq: number;
      clientHeightReadsOnSeq: number;
      openRows: number;
      staleMoodAfterOfflineClock: string;
      authDisabledChanged: boolean;
    }>(`(async () => {
      const { createHarness } = window.__w4;
      const stage = document.getElementById('stage');
      const petSlot = document.getElementById('pet-slot');
      stage.replaceChildren();
      petSlot.replaceChildren();
      window.history.replaceState({}, '', '/?view=chat&thread=msg-r1');
      const now = 20_000_000;
      const h = createHarness({
        now: () => now,
        tickMs: 0,
        nodes: [
          { id: 'msg-r1', version: 1, updated_at: now - 5000, owner: 'human:alice', deleted: false, tags: ['message'], body: { seq: 1, author: 'human:alice', body: 'Root message', created_at: now - 5000 } },
          { id: 'msg-r2', version: 1, updated_at: now - 2000, owner: 'agent:w1', deleted: false, tags: ['message'], body: { seq: 2, author: 'agent:w1', body: 'Reply message', thread_id: 'msg-r1', created_at: now - 2000 } },
          { id: 'agent:w1', version: 1, updated_at: now, owner: 'agent:w1', deleted: false, tags: ['agent', 'actor'], body: { role: 'worker', status: 'working', active_form: 'Running', heartbeat_ms: now - 500 } },
          { id: 'agent:w2', version: 1, updated_at: now, owner: 'agent:w2', deleted: false, tags: ['agent', 'actor'], body: { role: 'reviewer', status: 'idle', heartbeat_ms: now - 500 } },
        ],
        edges: [{ src: 'msg-r2', kind: 'replies_to', dst: 'node:msg-r1', created_at: now - 2000 }],
      });
      const mkHost = () => { const d = document.createElement('div'); d.style.cssText = 'flex:1;min-inline-size:0;block-size:400px;display:flex;'; stage.append(d); return d; };
      const petM = await h.mountWidget('swarm.agents_pet', petSlot, {});
      const feedM = await h.mountWidget('swarm.feed', mkHost(), {});
      const threadM = await h.mountWidget('swarm.thread', mkHost(), { thread: 'msg-r1' });
      const agentsM = await h.mountWidget('swarm.agents', mkHost(), {});
      const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await frames();

      const petPop = petSlot.querySelector('.swarm-agents-pet-popover');
      const closedRows = petPop ? petPop.querySelectorAll('imp-list imp-row').length : -1;

      const oEdges = h.state.edges;
      let edgeReadsOnSeq = 0;
      h.state.edges = (...a) => { edgeReadsOnSeq++; return oEdges.apply(h.state, a); };
      const chDesc = Object.getOwnPropertyDescriptor(Element.prototype, 'clientHeight');
      let clientHeightReadsOnSeq = 0;
      Object.defineProperty(Element.prototype, 'clientHeight', {
        ...chDesc,
        get() { clientHeightReadsOnSeq++; return chDesc.get.call(this); },
      });
      let mutationsOnSeq = 0;
      const mo = new MutationObserver((ms) => { mutationsOnSeq += ms.length; });
      mo.observe(petSlot, { subtree: true, childList: true, attributes: true, characterData: true });
      mo.observe(stage, { subtree: true, childList: true, attributes: true, characterData: true });
      try {
        for (let i = 0; i < 5; i++) {
          h.state.bumpSyncSeq(1);
          h.state.setLastSyncedAt(now + i * 100);
        }
        await Promise.resolve();
        mutationsOnSeq += mo.takeRecords().length;
      } finally {
        mo.disconnect();
        h.state.edges = oEdges;
        Object.defineProperty(Element.prototype, 'clientHeight', chDesc);
      }

      // Opening the pet popover populates its priority list immediately.
      const petBtn = petSlot.querySelector('.swarm-pet-btn, button');
      petBtn.focus();
      petBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await frames();
      const openRows = petPop ? petPop.querySelectorAll('imp-list imp-row').length : -1;

      // Offline snapshot clock still updates mood when phase === 'offline'.
      h.state.setLastSyncedAt(now + 600_000);
      h.state.setOffline(true);
      await frames();
      const staleMoodAfterOfflineClock = petBtn.dataset.mood || '';

      // authRequired transition while live still updates agents offline controls.
      h.state.setOffline(false);
      await frames();
      const addBtn = stage.querySelector('.swarm-agents [data-action="add-agent"]');
      const beforeAuth = addBtn ? Boolean(addBtn.disabled || addBtn.getAttribute('aria-disabled') === 'true') : true;
      h.state.setAuthRequired(true);
      await frames();
      const afterAuth = addBtn ? Boolean(addBtn.disabled || addBtn.getAttribute('aria-disabled') === 'true') : false;

      petM.unmount(); feedM.unmount(); threadM.unmount(); agentsM.unmount();
      h.destroy();
      stage.replaceChildren();
      petSlot.replaceChildren();
      return { closedRows, edgeReadsOnSeq, mutationsOnSeq, clientHeightReadsOnSeq, openRows, staleMoodAfterOfflineClock, authDisabledChanged: !beforeAuth && afterAuth };
    })()`);
    assert.equal(res.closedRows, 0, 'closed agents_pet popover must not populate imp-list rows');
    assert.equal(res.edgeReadsOnSeq, 0, 'unrelated lastSeq bumps must not re-collect/re-project graph edges');
    assert.equal(res.mutationsOnSeq, 0, 'unrelated lastSeq bumps must not mutate swarm widget DOM');
    assert.equal(res.clientHeightReadsOnSeq, 0, 'unrelated lastSeq bumps must not force clientHeight reads');
    assert.ok(res.openRows >= 1, `opening pet popover must populate priority rows (got ${res.openRows})`);
    assert.notEqual(res.staleMoodAfterOfflineClock, 'working', 'offline lastSyncedAt must still advance staleness');
    assert.equal(res.authDisabledChanged, true, 'authRequired transition must still disable agents create control');
  });

  it('task-fw-bac7db91: Linked Work popover expands nodes in-modal with full blocker, DAG links, Back/Escape unwind & explicit Open CTAs (375/443/1440)', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_PROV_EXPAND_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;

    try {
      await setViewport(session, 443, 862, true);
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

      const init = await session.eval<{
        open: boolean; view: string; bannerText: string; bannerHidden: boolean;
        url: string; listScroll: number;
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const html = document.documentElement;
        const prevTheme = html.dataset.theme;
        const prevScheme = html.dataset.scheme;
        html.dataset.theme = 'terminal-one-dark';
        html.dataset.scheme = 'dark';
        html.style.setProperty('--imp-reserve-top', '48px');
        html.style.setProperty('--imp-reserve-bottom', '104px');

        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?thread=pe-root&filter=unread');
        const base = Date.now();
        const settle = async (ms = 80) => {
          await new Promise((r) => setTimeout(r, ms));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        };

        const msgs = [
          {
            id: 'pe-root', tags: ['message'], owner: 'human:jdoe',
            body: { body: 'Plugins should own their UI pages cleanly.', author: 'human:jdoe', created_at: base - 600_000, seq: 1 },
            version: 1, created_at: base - 600_000, updated_at: base - 600_000, deleted: false,
          },
          {
            id: 'pe-reply', tags: ['message'], owner: 'human:jdoe',
            body: { body: 'If a plugin is absent we should omit its page.', author: 'human:jdoe', thread_id: 'pe-root', created_at: base - 500_000, seq: 2 },
            version: 1, created_at: base - 500_000, updated_at: base - 500_000, deleted: false,
          },
        ];
        const mkW = (id, kind, status, body) => ({
          id, tags: [kind, 'status:' + status, 'channel:imp::flywheel'], owner: 'agent:lead',
          body: { status, channel: 'imp::flywheel', ...body },
          version: 1, created_at: base - 400_000, updated_at: base - 120_000, deleted: false,
        });
        const longReason = 'Sequenced immediately after task-240 (Workbench + first-party plugin UI dynamic page cutover) lands at HEAD; unpark to status:todo as soon as task-240 ships cleanly.';
        const work = [
          mkW('task-235', 'goal', 'active', {
            title: 'Plugin-owned Workbench UI pages (omit pages cleanly when plugins are absent)',
            summary: 'Specify and implement declarative plugin-owned UI page registration across manifests, shell chrome, and first-party plugins.',
            owner: 'agent:pm-task-235',
            origin_message_id: 'pe-root',
          }),
          mkW('task-239', 'task', 'blocked', {
            title: 'Enforce plugin-owned \`[[ui.pages]]\` in G8/\`doctor.sh\`, ratchet \`ui_manifest_drift\` down, and add \`create-plugin\` page scaffolding',
            priority: 1,
            goal_id: 'task-235',
            thread_id: 'pe-th-239',
            active_form: 'Awaiting 1/1 review on stale draft',
            parked_reason: longReason,
            steps: ['[x] Audit manifest gates', '[~] Add scaffold template', '[ ] Run verifier checks'],
            description: 'Slice 4 of 4 locking the plugin-owned page boundary in permanently via deterministic checks.\\n\\n### Non-Goals\\n- Extra section omitted.',
            origin_message_id: 'pe-root',
          }),
          mkW('task-240', 'task', 'in_progress', {
            title: 'Cut over \`packages/workbench/ui/\` and first-party plugin UIs to dynamic plugin-owned pages',
            priority: 1,
            goal_id: 'task-235',
            dispatched_worker: 'worker-task-240',
            active_form: 'Wiring dynamic page registry and nav slots',
            pending_change: '1051990',
            thread_id: 'pe-th-240',
            origin_message_id: 'pe-root',
          }),
          mkW('task-238', 'task', 'done', {
            title: 'Publish declarative \`[[ui.pages]]\` in plugin manifests',
            goal_id: 'task-235',
            submitted_change: 1051500,
            thread_id: 'pe-th-238',
            origin_message_id: 'pe-root',
          }),
          mkW('task-241', 'task', 'blocked', {
            title: 'Validate end-to-end plugin page omission and scaffold docs',
            goal_id: 'task-235',
            thread_id: 'pe-th-241',
            parked_reason: 'Also mentions task-238 for reference once task-239 finishes.',
            origin_message_id: 'pe-root',
          }),
          mkW('task-299', 'task', 'todo', {
            title: 'External queued prerequisite with retry failure',
            parked_stage: 'dispatch',
            circuit_open: true,
            last_dispatch_error: "worker 'worker-task-299' exited: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]",
            thread_id: 'pe-th-299',
          }),
        ];
        const edges = [
          { src: 'pe-reply', dst: 'node:pe-root', kind: 'replies_to', created_at: base - 500_000 },
          { src: 'task-239', dst: 'node:task-240', kind: 'depends_on', created_at: base - 300_000 },
          { src: 'task-239', dst: 'node:task-238', kind: 'depends_on', created_at: base - 300_000 },
          { src: 'task-241', dst: 'node:task-239', kind: 'depends_on', created_at: base - 300_000 },
          { src: 'task-240', dst: 'node:task-299', kind: 'depends_on', created_at: base - 300_000 },
        ];

        const tasksSlot = document.createElement('button');
        tasksSlot.type = 'button';
        tasksSlot.dataset.slotId = 'tasks';
        tasksSlot.textContent = 'Tasks';
        document.getElementById('topbar').appendChild(tasksSlot);

        const h = createHarness({ nodes: [...msgs, ...work], edges, now: () => base, tickMs: 0 });
        const slot = document.createElement('div');
        slot.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        stage.append(slot);
        const tm = await h.mountWidget('swarm.thread', slot, { view: 'chat', thread: 'pe-root', selfId: 'jdoe' });
        await settle(120);

        const pill = slot.querySelector('.swarm-thread-provenance .swarm-prov-pill');
        pill.click();
        await settle(120);
        const pop = slot.querySelector('.swarm-prov-popover');
        const body = pop.querySelector('.swarm-prov-pop-body');
        const note = pop.querySelector('[data-part="blocked-note"]');
        body.scrollTop = Math.min(80, Math.max(0, body.scrollHeight - body.clientHeight));
        await settle(40);
        window.__pe = { h, tm, stage, slot, pill, pop, body, note, tasksSlot, settle, prevTheme, prevScheme };
        return {
          open: pop.open,
          view: pop.dataset.view ?? '',
          bannerText: note.textContent ?? '',
          bannerHidden: note.hidden,
          url: location.search,
          listScroll: body.scrollTop,
        };
      })()`);

      assert.equal(init.open, true);
      assert.equal(init.view, 'list');
      assert.equal(init.bannerHidden, false);
      assert.match(init.bannerText, /^2 tasks are in Blocked status/);
      assert.ok(init.listScroll >= 40, `expected scrolled list, got ${init.listScroll}`);
      await saveShot('pe_list_443x862');

      const detail = await session.eval<{
        open: boolean; view: string; url: string; navCount: number; workId: string;
        blockerText: string; hasStale: boolean; blockedBy: string[]; doneDeps: string[]; unblocks: string[];
        titleClamped: string; docOverflow: number; bodyOverflow: number;
        backH: number; closeH: number; depH: number; openThreadH: number; openTaskH: number;
        openTaskHidden: boolean; openThreadHidden: boolean; footerInView: boolean;
      }>(`(async () => {
        const S = window.__pe;
        const row = S.body.querySelector('.swarm-prov-pop-item[data-work-id="task-239"]');
        row.click();
        await S.settle(120);
        const card = S.body.querySelector('[data-part="work-detail"]');
        const title = card?.querySelector('.swarm-prov-pop-title');
        const blk = S.body.querySelector('[data-part="work-blocker"]');
        const back = S.pop.querySelector('[data-action="back-popover"]');
        const close = S.pop.querySelector('[data-action="close-popover"]');
        const dep = S.body.querySelector('[data-rel="blocked_by"]');
        const ot = S.pop.querySelector('[data-action="open-thread"]');
        const ok = S.pop.querySelector('[data-action="open-task"]');
        const foot = S.pop.querySelector('[data-slot="footer"]');
        const fr = foot?.getBoundingClientRect();
        return {
          open: S.pop.open,
          view: S.pop.dataset.view ?? '',
          url: location.search,
          navCount: S.h.navLog.length,
          workId: card?.dataset.workId ?? '',
          blockerText: blk?.textContent ?? '',
          hasStale: (S.pop.textContent ?? '').includes('stale draft'),
          blockedBy: [...S.body.querySelectorAll('[data-rel="blocked_by"]')].map((e) => e.dataset.workId),
          doneDeps: [...S.body.querySelectorAll('[data-rel="done_deps"]')].map((e) => e.dataset.workId),
          unblocks: [...S.body.querySelectorAll('[data-rel="unblocks"]')].map((e) => e.dataset.workId),
          titleClamped: title ? getComputedStyle(title).webkitLineClamp : '',
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bodyOverflow: S.body.scrollWidth - S.body.clientWidth,
          backH: back ? back.getBoundingClientRect().height : 0,
          closeH: close ? close.getBoundingClientRect().height : 0,
          depH: dep ? dep.getBoundingClientRect().height : 0,
          openThreadH: ot ? ot.getBoundingClientRect().height : 0,
          openTaskH: ok ? ok.getBoundingClientRect().height : 0,
          openTaskHidden: ok ? ok.hidden : true,
          openThreadHidden: ot ? ot.hidden : true,
          footerInView: Boolean(fr && fr.height > 0 && fr.bottom <= window.innerHeight - 100),
        };
      })()`);

      assert.equal(detail.open, true);
      assert.equal(detail.view, 'detail');
      assert.equal(detail.url, '/?thread=pe-root&filter=unread'.slice(1));
      assert.equal(detail.navCount, 0);
      assert.equal(detail.workId, 'task-239');
      assert.match(detail.blockerText, /ships cleanly\./);
      assert.equal(detail.hasStale, false);
      assert.deepEqual(detail.blockedBy, ['task-240']);
      assert.deepEqual(detail.doneDeps, ['task-238']);
      assert.deepEqual(detail.unblocks, ['task-241']);
      assert.equal(detail.titleClamped, 'none', 'expanded title must be unclamped');
      assert.ok(detail.docOverflow <= 0, `443 docOverflow=${detail.docOverflow}`);
      assert.ok(detail.bodyOverflow <= 0, `443 bodyOverflow=${detail.bodyOverflow}`);
      assert.ok(detail.backH >= 44 && detail.closeH >= 44 && detail.depH >= 44 && detail.openThreadH >= 44 && detail.openTaskH >= 44,
        `expected >=44px coarse touch targets, got ${JSON.stringify({ back: detail.backH, close: detail.closeH, dep: detail.depH, ot: detail.openThreadH, ok: detail.openTaskH })}`);
      assert.equal(detail.openTaskHidden, false);
      assert.equal(detail.openThreadHidden, false);
      assert.equal(detail.footerInView, true);
      await saveShot('pe_detail_443x862');
      await session.eval(`window.__pe.body.scrollTop = window.__pe.body.scrollHeight; window.__pe.settle(60);`);
      await saveShot('pe_detail_443x862_bottom');
      await session.eval(`window.__pe.body.scrollTop = 0; window.__pe.settle(40);`);

      // Hop task-239 -> task-240 -> external task-299, then Escape 3x -> list (scrollTop & focus restored), Escape 4th -> closed.
      const hopped = await session.eval<string>(`(async () => {
        const S = window.__pe;
        S.body.querySelector('[data-rel="blocked_by"]').click();
        await S.settle(80);
        S.body.querySelector('[data-rel="blocked_by"]').click();
        await S.settle(80);
        return S.body.querySelector('[data-part="work-detail"]')?.dataset.workId ?? '';
      })()`);
      assert.equal(hopped, 'task-299');
      await saveShot('pe_detail_queued_err_443x862');

      await sendKey(session, 'Escape', 'Escape', 27);
      assert.equal(await session.eval<string>(`window.__pe.settle(60).then(() => window.__pe.body.querySelector('[data-part="work-detail"]')?.dataset.workId ?? '')`), 'task-240');
      await sendKey(session, 'Escape', 'Escape', 27);
      assert.equal(await session.eval<string>(`window.__pe.settle(60).then(() => window.__pe.body.querySelector('[data-part="work-detail"]')?.dataset.workId ?? '')`), 'task-239');
      await sendKey(session, 'Escape', 'Escape', 27);
      const backToList = await session.eval<{ open: boolean; view: string; scrollTop: number; focusedId: string; bannerHidden: boolean }>(`(async () => {
        const S = window.__pe;
        await S.settle(80);
        return {
          open: S.pop.open,
          view: S.pop.dataset.view ?? '',
          scrollTop: S.body.scrollTop,
          focusedId: document.activeElement?.dataset?.workId ?? '',
          bannerHidden: S.note.hidden,
        };
      })()`);
      assert.equal(backToList.open, true);
      assert.equal(backToList.view, 'list');
      assert.equal(backToList.bannerHidden, false);
      assert.ok(Math.abs(backToList.scrollTop - init.listScroll) <= 2, `scrollTop ${init.listScroll} -> ${backToList.scrollTop}`);
      assert.equal(backToList.focusedId, 'task-239');

      await sendKey(session, 'Escape', 'Escape', 27);
      const closed = await session.eval<{ open: boolean; focusOnPill: boolean }>(`(async () => {
        const S = window.__pe;
        await S.settle(80);
        return { open: S.pop.open, focusOnPill: document.activeElement === S.pill };
      })()`);
      assert.deepEqual(closed, { open: false, focusOnPill: true });

      // 375x812 overflow + tasks-disabled hides Open task.
      await setViewport(session, 375, 812, true);
      const narrow = await session.eval<{ docOverflow: number; bodyOverflow: number; openTaskHidden: boolean }>(`(async () => {
        const S = window.__pe;
        S.tasksSlot.hidden = true;
        S.pill.click();
        await S.settle(80);
        S.body.querySelector('.swarm-prov-pop-item[data-work-id="task-239"]').click();
        await S.settle(100);
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bodyOverflow: S.body.scrollWidth - S.body.clientWidth,
          openTaskHidden: S.pop.querySelector('[data-action="open-task"]').hidden,
        };
      })()`);
      assert.ok(narrow.docOverflow <= 0 && narrow.bodyOverflow <= 0, `375 overflow: ${JSON.stringify(narrow)}`);
      assert.equal(narrow.openTaskHidden, true);
      await saveShot('pe_detail_375x812');

      // 1440x900 desktop overflow + explicit Open task & Open thread dispatch (keyboard Enter on Open thread).
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await setViewport(session, 1440, 900, false);
      const desk = await session.eval<{ docOverflow: number; bodyOverflow: number }>(`(async () => {
        const S = window.__pe;
        S.tasksSlot.hidden = false;
        S.pop.querySelector('[data-action="back-popover"]').click();
        await S.settle(60);
        S.body.querySelector('.swarm-prov-pop-item[data-work-id="task-239"]').click();
        await S.settle(100);
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bodyOverflow: S.body.scrollWidth - S.body.clientWidth,
        };
      })()`);
      assert.ok(desk.docOverflow <= 0 && desk.bodyOverflow <= 0, `1440 overflow: ${JSON.stringify(desk)}`);
      await saveShot('pe_detail_1440x900');

      await session.eval(`window.__pe.pop.querySelector('[data-action="open-task"]').click()`);
      const afterTask = await session.eval<{ open: boolean; last: unknown }>(`(async () => {
        const S = window.__pe;
        await S.settle(80);
        return { open: S.pop.open, last: S.h.navLog[S.h.navLog.length - 1] };
      })()`);
      assert.equal(afterTask.open, false);
      assert.deepEqual(afterTask.last, { view: 'tasks', task: 'task-239' });

      await session.eval(`(async () => {
        const S = window.__pe;
        S.pill.click();
        await S.settle(60);
        S.body.querySelector('.swarm-prov-pop-item[data-work-id="task-239"]').click();
        await S.settle(60);
        S.pop.querySelector('[data-action="open-thread"]').focus();
      })()`);
      await sendKey(session, 'Enter', 'Enter', 13);
      const afterThread = await session.eval<{ open: boolean; last: unknown; errors: string[] }>(`(async () => {
        const S = window.__pe;
        await S.settle(80);
        return { open: S.pop.open, last: S.h.navLog[S.h.navLog.length - 1], errors: [...window.__w4Errors] };
      })()`);
      assert.equal(afterThread.open, false);
      assert.deepEqual(afterThread.last, { view: 'chat', channel: 'imp::flywheel', thread: 'pe-th-239' });
      assert.deepEqual(afterThread.errors, []);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await session.eval(`(() => {
        const S = window.__pe;
        const html = document.documentElement;
        html.style.removeProperty('--imp-reserve-top');
        html.style.removeProperty('--imp-reserve-bottom');
        if (!S) return;
        S.tasksSlot.remove();
        html.dataset.theme = S.prevTheme ?? 'default';
        html.dataset.scheme = S.prevScheme ?? 'light';
        S.tm.unmount(); S.h.destroy(); S.stage.replaceChildren();
        delete window.__pe;
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-fw-ff42bb3c: Agent Detail incremental-disclosure rows expand/collapse, preserve SSE state/focus/scroll, navigate cleanly, and fit 375/443/1440', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_AD_DISC_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;

    try {
      await setViewport(session, 443, 862, true);
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

      const setup = await session.eval<{
        goalTitle: string;
        goalHref: string | null;
        liveHref: string | null;
        nestedInteractive: number;
        toggleRect: { x: number; y: number; r: number; w: number; h: number };
        openRect: { x: number; y: number; r: number; w: number; h: number };
        sparseHasToggle: boolean;
        sparseHasPanel: boolean;
        sparseHref: string | null;
        navBefore: number;
        expandedAfterToggle: string | null;
        panelHiddenAfterToggle: boolean;
        panelRole: string | null;
        ariaControlsMatch: boolean;
        navAfterToggle: number;
        rollupText: string;
        subtaskCount: number;
        actionMinH: number;
        minLeadingSvgW: number;
        kvCenterDelta: number;
        proseHasTail: boolean;
        navAfterSelectClick: number;
        navAfterPanelClick: number;
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const html = document.documentElement;
        const prevTheme = html.dataset.theme;
        const prevScheme = html.dataset.scheme;
        html.dataset.theme = 'terminal-one-dark';
        html.dataset.scheme = 'dark';

        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const nav = document.createElement('nav');
        nav.dataset.widget = 'workbench.nav';
        nav.style.cssText = 'position:fixed;inset-block-start:0;inset-inline-start:0;inline-size:1px;block-size:1px;overflow:hidden;opacity:0;pointer-events:none;';
        const mkSlot = (id) => {
          const b = document.createElement('button');
          b.type = 'button';
          b.dataset.slotId = id;
          nav.appendChild(b);
          return b;
        };
        mkSlot('chat');
        const tasksSlot = mkSlot('tasks');
        mkSlot('swarm.agents_pet');
        document.body.appendChild(nav);

        const base = Date.now();
        const settle = async (ms = 80) => {
          await new Promise((r) => setTimeout(r, ms));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        };
        const mk = (id, tags, owner, body, updatedAt = base - 10_000) => ({
          id, tags, owner, body, version: 1, created_at: updatedAt, updated_at: updatedAt, deleted: false,
        });
        const longBody = 'Completed full verification across all disclosure rows and checked every edge case including ' +
          'very-long-unbroken-identifier-token-0123456789abcdefghijklmnopqrstuvwxyz0123456789 and @lead review signoff. TAIL_OK';
        const filler = Array.from({ length: 14 }, (_, i) => mk('msg-f-' + i, ['message'], 'agent:pm-task-247', {
          seq: 10 + i, author: 'agent:pm-task-247', body: 'Status note ' + i, created_at: base - (200_000 + i * 5_000),
        }, base - (200_000 + i * 5_000)));
        const nodes = [
          mk('agent:pm-task-247', ['actor', 'agent', 'channel:main', 'ephemeral', 'ephemeral_for:task-247', 'role:pm'], 'agent:pm-task-247', {
            spec: { role: 'pm', model: 'model-pro' },
            meta: {
              parent_agent_id: 'lead', channel: 'main', scope_kind: 'goal', scope_id: 'task-247',
              goal_id: 'task-247', ephemeral_for: 'task-247', origin_thread_id: 'msg-orig-247',
              last_turn_ms: base - 3_600_000, last_turn_status: 'completed',
              last_turn_summary: 'Re-queued task-256 and task-300 after checking slice readiness with @lead.',
            },
            heartbeat_ms: base - 25_000,
          }, base - 25_000),
          mk('agent:worker1', ['actor', 'agent', 'role:worker'], 'agent:worker1', {
            spec: { role: 'worker', model: 'model-fast' },
            meta: {
              active_turn: true, active_phase: 'working', active_tool: 'grep',
              active_form: 'Scanning callers', active_turn_started_ms: base - 125_000,
              active_thread: 'th-256', task_id: 'task-256', channel: 'ops', last_turn_ms: base - 125_000,
            },
            heartbeat_ms: base - 5_000,
          }, base - 5_000),
          mk('agent:bare', ['actor', 'agent', 'role:worker'], 'agent:bare', {
            status: 'working', active_turn: true, heartbeat_ms: base - 2_000,
          }, base - 2_000),
          mk('task-247', ['goal', 'status:active', 'channel:main'], 'agent:lead', {
            title: 'Build Diff Mode and showcase the prototype live',
            status: 'active', owner: 'agent:pm-task-247', channel: 'main',
            summary: 'Deliver physical file/hunk view, conceptual tour, and patch/git provider in small verifiable slices.',
            origin_message_id: 'msg-orig-247', origin_thread_id: 'msg-orig-247',
          }, base - 60_000),
          mk('task-256', ['task', 'status:in_progress', 'priority:1', 'channel:ops'], 'agent:pm-task-247', {
            title: 'Align provider wire contract', status: 'in_progress', priority: 1, owner: 'agent:worker1',
            goal_id: 'task-247', thread_id: 'th-256', channel: 'ops', active_form: 'Scanning callers',
            pending_change: 'rev-101', steps: ['[x] Audit types', '[~] Wire adapter', '[ ] Run tests'],
          }, base - 20_000),
          mk('task-300', ['task', 'status:blocked', 'channel:ops'], 'agent:pm-task-247', {
            title: 'Wire viewer pane', status: 'blocked', owner: 'agent:worker1',
            goal_id: 'task-247', thread_id: 'th-300', channel: 'ops', blocked_reason: 'Waiting on task-256 contract',
          }, base - 30_000),
          mk('task-250', ['task', 'status:done'], 'agent:pm-task-247', {
            title: 'Land schema spec', status: 'done', goal_id: 'task-247', thread_id: 'th-250', submitted_change: 'rev-90',
          }, base - 50_000),
          mk('task-sparse', ['task', 'status:todo'], 'agent:lead', {
            title: 'Sparse follow-up', status: 'todo', owner: 'agent:pm-task-247',
          }, base - 70_000),
          mk('msg-long', ['message', 'channel:ops'], 'agent:pm-task-247', {
            seq: 2, author: 'agent:pm-task-247', body: longBody, channel: 'ops', parent_id: 'th-256', created_at: base - 15_000,
          }, base - 15_000),
          mk('msg-human', ['message', 'channel:ops'], 'human:alex', {
            seq: 3, author: 'human:alex', body: 'Looks great — can we inspect task-256 next?', channel: 'ops', created_at: base - 12_000,
          }, base - 12_000),
          ...filler,
        ];
        const edges = [
          { src: 'agent:pm-task-247', kind: 'working_on', dst: 'node:task-247', created_at: base - 60_000 },
          { src: 'task-300', kind: 'depends_on', dst: 'node:task-256', created_at: base - 30_000 },
        ];
        window.history.replaceState({}, '', '/?view=agents&agent=pm-task-247');
        const h = createHarness({ nodes, edges, now: () => base, tickMs: 0 });
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;';
        stage.appendChild(host);
        const m = await h.mountWidget('swarm.agents', host, {});
        await settle(100);

        const detail = host.querySelector('.swarm-agent-detail');
        const goalRow = detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-247"]');
        const sparseRow = detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-sparse"]');
        const liveRow = detail.querySelector('[data-part="activity-list"] > imp-row[data-key="live"]');
        const msgRow = detail.querySelector('[data-part="activity-list"] > imp-row[data-key="msg:msg-long"]');
        const toggle = goalRow.querySelector('[data-part="disclosure-toggle"]');
        const openLink = goalRow.querySelector('[data-part="disclosure-open"]');
        const panel = goalRow.querySelector('[data-part="disclosure-panel"]');
        const tr = toggle.getBoundingClientRect();
        const or = openLink.getBoundingClientRect();
        const navBefore = h.navLog.length;

        toggle.click();
        liveRow.querySelector('[data-part="disclosure-toggle"]').click();
        msgRow.querySelector('[data-part="disclosure-toggle"]').click();
        await settle(120);
        // Wait for the 150ms disclosure-panel translate3d enter transition to finish so
        // getBoundingClientRect() is not sampled at a fractional mid-flight offset.
        const openPanels = [goalRow, liveRow, msgRow].map((r) => r.querySelector('[data-part="disclosure-panel"]'));
        const panelDeadline = Date.now() + 3000;
        while (openPanels.some((p) => p.dataset.state !== 'open' || p.getAnimations().length > 0)) {
          if (Date.now() >= panelDeadline) {
            throw new Error('disclosure panels did not settle open: ' + JSON.stringify(openPanels.map((p) => [p.dataset.state, p.getAnimations().length])));
          }
          const anims = openPanels.flatMap((p) => p.getAnimations());
          if (anims.length > 0) {
            await Promise.race([
              Promise.allSettled(anims.map((a) => a.finished)),
              new Promise((r) => setTimeout(r, 200)),
            ]);
          } else {
            await new Promise((r) => requestAnimationFrame(r));
          }
        }

        const interSel = 'a[href],button,[role="button"],[role="link"],input,select,textarea,summary';
        let nestedInteractive = 0;
        for (const el of detail.querySelectorAll('.swarm-agent-panel ' + interSel.split(',').join(', .swarm-agent-panel '))) {
          if (el.parentElement && el.parentElement.closest(interSel)) nestedInteractive++;
        }
        const actHeights = Array.from(goalRow.querySelectorAll('[data-part="disclosure-link"]'))
          .map((a) => a.getBoundingClientRect().height);
        const leadingSvgWidths = Array.from(detail.querySelectorAll('.swarm-agent-panel > imp-row > [data-slot="leading"] svg'))
          .map((s) => s.getBoundingClientRect().width);
        const firstDt = goalRow.querySelector('[data-part="disclosure-kv"] > dt');
        const firstLink = goalRow.querySelector('[data-part="disclosure-kv"] > dd > [data-part="disclosure-item-link"]');
        const dtR = firstDt?.getBoundingClientRect();
        const lkR = firstLink?.getBoundingClientRect();
        const kvCenterDelta = dtR && lkR ? Math.abs((dtR.top + dtR.height / 2) - (lkR.top + lkR.height / 2)) : 999;

        // Text selection on title preserves selection and suppresses navigation.
        const titleSpan = goalRow.querySelector('[data-part="title"]');
        const range = document.createRange();
        range.selectNodeContents(titleSpan);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
        titleSpan.click();
        const navAfterSelectClick = h.navLog.length;
        sel.removeAllRanges();

        // Clicking expanded prose does not navigate.
        goalRow.querySelector('[data-part="disclosure-prose"]').click();
        const navAfterPanelClick = h.navLog.length;

        const go = async (url) => {
          window.history.pushState({}, '', url);
          window.dispatchEvent(new PopStateEvent('popstate'));
          await settle(80);
        };
        window.__adDisc = { h, m, host, stage, nav, tasksSlot, detail, base, settle, go, prevTheme, prevScheme };
        return {
          goalTitle: goalRow.title,
          goalHref: openLink.getAttribute('href'),
          liveHref: liveRow.querySelector('[data-part="disclosure-open"]')?.getAttribute('href') ?? null,
          nestedInteractive,
          toggleRect: { x: tr.left, y: tr.top, r: tr.right, w: tr.width, h: tr.height },
          openRect: { x: or.left, y: or.top, r: or.right, w: or.width, h: or.height },
          sparseHasToggle: Boolean(sparseRow.querySelector('[data-part="disclosure-toggle"]')),
          sparseHasPanel: Boolean(sparseRow.querySelector('[data-part="disclosure-panel"]')),
          sparseHref: sparseRow.querySelector('[data-part="disclosure-open"]')?.getAttribute('href') ?? null,
          navBefore,
          expandedAfterToggle: toggle.getAttribute('aria-expanded'),
          panelHiddenAfterToggle: panel.hidden,
          panelRole: panel.getAttribute('role'),
          ariaControlsMatch: toggle.getAttribute('aria-controls') === panel.id && panel.getAttribute('aria-labelledby') === toggle.id,
          navAfterToggle: h.navLog.length,
          rollupText: goalRow.querySelector('[data-field="rollup"]')?.textContent ?? '',
          subtaskCount: goalRow.querySelectorAll('[data-part="disclosure-list"] > li').length,
          actionMinH: actHeights.length ? Math.min(...actHeights) : 0,
          minLeadingSvgW: leadingSvgWidths.length ? Math.min(...leadingSvgWidths) : 0,
          kvCenterDelta,
          proseHasTail: (msgRow.querySelector('[data-part="disclosure-prose"]')?.textContent ?? '').includes('TAIL_OK'),
          navAfterSelectClick,
          navAfterPanelClick,
        };
      })()`);

      assert.equal(setup.goalTitle, 'Build Diff Mode and showcase the prototype live');
      assert.equal(setup.goalHref, '/?view=tasks&task=task-247');
      assert.equal(setup.liveHref, '/?view=tasks&task=task-247');
      assert.equal(setup.nestedInteractive, 0, 'zero nested interactive controls');
      assert.ok(setup.toggleRect.w >= 44 && setup.toggleRect.h >= 44, `coarse toggle >=44px: ${JSON.stringify(setup.toggleRect)}`);
      assert.ok(setup.openRect.w >= 44 && setup.openRect.h >= 44, `coarse open >=44px: ${JSON.stringify(setup.openRect)}`);
      assert.ok(setup.toggleRect.r <= setup.openRect.x + 0.5, `toggle and open must not overlap: ${JSON.stringify([setup.toggleRect, setup.openRect])}`);
      assert.equal(setup.sparseHasToggle, false);
      assert.equal(setup.sparseHasPanel, false);
      assert.equal(setup.sparseHref, '/?view=tasks&task=task-sparse');
      assert.equal(setup.expandedAfterToggle, 'true');
      assert.equal(setup.panelHiddenAfterToggle, false);
      assert.equal(setup.panelRole, 'region');
      assert.equal(setup.ariaControlsMatch, true);
      assert.equal(setup.navAfterToggle, setup.navBefore);
      assert.equal(setup.rollupText, '1/3 done · 1 in progress · 1 task blocked');
      assert.equal(setup.subtaskCount, 3);
      assert.ok(setup.actionMinH >= 44, `coarse action link >=44px, got ${setup.actionMinH}`);
      assert.ok(setup.minLeadingSvgW >= 12, `leading icon SVG must not be squished, got ${setup.minLeadingSvgW}px`);
      assert.ok(setup.kvCenterDelta <= 4, `coarse KV dt/link must align vertically, delta=${setup.kvCenterDelta}px`);
      assert.equal(setup.proseHasTail, true);
      assert.equal(setup.navAfterSelectClick, setup.navBefore);
      assert.equal(setup.navAfterPanelClick, setup.navBefore);

      // Keyboard Space/Enter toggles without navigating.
      await session.eval(`window.__adDisc.detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-247"] [data-part="disclosure-toggle"]').focus()`);
      await sendKey(session, ' ', 'Space', 32);
      const afterSpace = await session.eval<{ exp: string | null; nav: number }>(`(async () => {
        await window.__adDisc.settle(60);
        const t = window.__adDisc.detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-247"] [data-part="disclosure-toggle"]');
        return { exp: t.getAttribute('aria-expanded'), nav: window.__adDisc.h.navLog.length };
      })()`);
      assert.equal(afterSpace.exp, 'false');
      assert.equal(afterSpace.nav, setup.navBefore);
      await session.send('Input.dispatchKeyEvent', {
        type: 'keyDown', key: 'Enter', code: 'Enter', text: '\r', unmodifiedText: '\r',
        windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13,
      });
      await session.send('Input.dispatchKeyEvent', {
        type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13,
      });
      const afterEnter = await session.eval<string | null>(`(async () => {
        await window.__adDisc.settle(60);
        return window.__adDisc.detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-247"] [data-part="disclosure-toggle"]').getAttribute('aria-expanded');
      })()`);
      assert.equal(afterEnter, 'true');

      // SSE live update retains expanded state, DOM identity, focus, and scrollTop; disabling tasks slot updates targets live.
      const sse = await session.eval<{
        sameRow: boolean; samePanel: boolean; stillOpen: boolean; keptFocus: boolean;
        scrollBefore: number; scrollAfter: number; updatedRollup: string;
        goalHrefNoTasks: string | null; sparseOpenNoTasks: boolean; taskCtaNoTasks: boolean;
        goalHrefRestored: string | null;
      }>(`(async () => {
        const S = window.__adDisc;
        const goalRow = S.detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-247"]');
        const panel = goalRow.querySelector('[data-part="disclosure-panel"]');
        const toggle = goalRow.querySelector('[data-part="disclosure-toggle"]');
        toggle.focus({ preventScroll: true });
        S.detail.scrollTop = 140;
        await S.settle(40);
        const scrollBefore = S.detail.scrollTop;
        S.h.state.patchNodeBody('task-256', { status: 'done' });
        S.h.state.appendNode({
          id: 'msg-sse-1', tags: ['message', 'channel:ops'], owner: 'agent:pm-task-247',
          body: { seq: 99, author: 'agent:pm-task-247', body: 'Live SSE note', channel: 'ops', created_at: S.base - 500 },
          version: 1, created_at: S.base - 500, updated_at: S.base - 500, deleted: false,
        });
        await S.settle(80);
        const sameRow = S.detail.querySelector('[data-part="working-list"] > imp-row[data-task-id="task-247"]') === goalRow;
        const samePanel = goalRow.querySelector('[data-part="disclosure-panel"]') === panel;
        const stillOpen = toggle.getAttribute('aria-expanded') === 'true';
        const keptFocus = document.activeElement === toggle;
        const scrollAfter = S.detail.scrollTop;
        const updatedRollup = goalRow.querySelector('[data-field="rollup"]')?.textContent ?? '';

        S.tasksSlot.hidden = true;
        await S.settle(60);
        const goalHrefNoTasks = goalRow.querySelector('[data-part="disclosure-open"]')?.getAttribute('href') ?? null;
        const sparseOpenNoTasks = Boolean(S.detail.querySelector('[data-task-id="task-sparse"] [data-part="disclosure-open"]'));
        const taskCtaNoTasks = Boolean(goalRow.querySelector('[data-action="detail-task"]'));

        S.tasksSlot.hidden = false;
        await S.settle(60);
        const goalHrefRestored = goalRow.querySelector('[data-part="disclosure-open"]')?.getAttribute('href') ?? null;
        S.detail.scrollTop = 0;
        await S.settle(40);
        return {
          sameRow, samePanel, stillOpen, keptFocus, scrollBefore, scrollAfter, updatedRollup,
          goalHrefNoTasks, sparseOpenNoTasks, taskCtaNoTasks, goalHrefRestored,
        };
      })()`);
      assert.equal(sse.sameRow, true);
      assert.equal(sse.samePanel, true);
      assert.equal(sse.stillOpen, true);
      assert.equal(sse.keptFocus, true);
      assert.ok(sse.scrollBefore > 0);
      assert.equal(sse.scrollAfter, sse.scrollBefore);
      assert.equal(sse.updatedRollup, '2/3 done · 1 task blocked');
      assert.equal(sse.goalHrefNoTasks, '/?thread=msg-orig-247');
      assert.equal(sse.sparseOpenNoTasks, false);
      assert.equal(sse.taskCtaNoTasks, false);
      assert.equal(sse.goalHrefRestored, '/?view=tasks&task=task-247');

      // 0px horizontal overflow across 375x812, 443x862, and 1440x900 (plus 420px split-pane width).
      for (const [w, h, mobile] of [[443, 862, true], [375, 812, true], [1440, 900, false]] as const) {
        await setViewport(session, w, h, mobile);
        await session.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        const ov = await session.eval<string[]>(`(async () => {
          const S = window.__adDisc;
          await S.settle(60);
          const bad = [];
          const check = (tag) => {
            const inner = S.detail.querySelector('.swarm-agent-detail-inner');
            for (const [lbl, el] of [['doc', document.documentElement], ['detail', S.detail], ['inner', inner]]) {
              if (el && el.scrollWidth > el.clientWidth) bad.push(tag + ':' + lbl + ':' + el.scrollWidth + '>' + el.clientWidth);
            }
            for (const row of S.detail.querySelectorAll('.swarm-agent-panel > imp-row')) {
              if (row.scrollWidth > row.clientWidth) bad.push(tag + ':row:' + row.dataset.key + ':' + row.scrollWidth + '>' + row.clientWidth);
              const svg = row.querySelector(':scope > [data-slot="leading"] svg');
              if (svg && svg.getBoundingClientRect().width < 12) bad.push(tag + ':icon:' + row.dataset.key + ':' + svg.getBoundingClientRect().width);
            }
          };
          check('full');
          if (${w} === 1440) {
            S.host.style.maxInlineSize = '420px';
            await S.settle(40);
            check('split420');
            S.host.style.maxInlineSize = '';
            await S.settle(40);
          }
          return bad;
        })()`);
        assert.deepEqual(ov, [], `0px overflow at ${w}x${h}`);
        await saveShot(`ad_disc_${w}x${h}`);
      }

      // Click-through navigation (task, thread, channel, agent) + reduced-motion + bare unlinked + human + reset on switch.
      const navRes = await session.eval<{
        taskNav: unknown;
        threadNav: unknown;
        channelNav: unknown;
        agentNav: unknown;
        reducedDur: string;
        bareHasToggle: boolean;
        bareHasOpen: boolean;
        workerElapsed: string;
        workerSteps: number;
        humanHasToggle: boolean;
        resetOnReturn: string | null;
        errors: string[];
      }>(`(async () => {
        const S = window.__adDisc;
        const html = document.documentElement;
        const prevMotion = html.dataset.motion;
        html.dataset.motion = 'reduce';
        await S.settle(20);
        const panel = S.detail.querySelector('[data-task-id="task-247"] [data-part="disclosure-panel"]');
        const reducedDur = getComputedStyle(panel).transitionDuration;
        html.dataset.motion = prevMotion ?? 'full';

        // Click task row open target -> tasks view.
        S.detail.querySelector('[data-task-id="task-247"] [data-part="disclosure-open"]').click();
        await S.settle(50);
        const taskNav = S.h.navLog[S.h.navLog.length - 1];

        // Return, expand message & live rows, click thread, channel, and parent agent links.
        await S.go('/?view=agents&agent=pm-task-247');
        const msgRow = S.detail.querySelector('[data-key="msg:msg-long"]');
        msgRow.querySelector('[data-part="disclosure-toggle"]').click();
        await S.settle(40);
        msgRow.querySelector('[data-action="detail-thread"]').click();
        await S.settle(50);
        const threadNav = S.h.navLog[S.h.navLog.length - 1];

        await S.go('/?view=agents&agent=pm-task-247');
        const msgRow2 = S.detail.querySelector('[data-key="msg:msg-long"]');
        msgRow2.querySelector('[data-part="disclosure-toggle"]').click();
        await S.settle(40);
        msgRow2.querySelector('[data-action="detail-ch"]').click();
        await S.settle(50);
        const channelNav = S.h.navLog[S.h.navLog.length - 1];

        await S.go('/?view=agents&agent=pm-task-247');
        const liveRow = S.detail.querySelector('[data-key="live"]');
        liveRow.querySelector('[data-part="disclosure-toggle"]').click();
        await S.settle(40);
        liveRow.querySelector('[data-action="detail-parent"]').click();
        await S.settle(50);
        const agentNav = S.h.navLog[S.h.navLog.length - 1];

        // Bare unlinked working agent: zero toggle, zero open link.
        await S.go('/?view=agents&agent=bare');
        const bareRow = S.detail.querySelector('[data-key="live"]');
        const bareHasToggle = Boolean(bareRow.querySelector('[data-part="disclosure-toggle"]'));
        const bareHasOpen = Boolean(bareRow.querySelector('[data-part="disclosure-open"]'));

        // Worker live elapsed + completed task checklist.
        await S.go('/?view=agents&agent=worker1');
        const wLive = S.detail.querySelector('[data-key="live"]');
        wLive.querySelector('[data-part="disclosure-toggle"]').click();
        const wDone = S.detail.querySelector('[data-key="done:task-256"]');
        wDone.querySelector('[data-part="disclosure-toggle"]').click();
        await S.settle(40);
        const workerElapsed = wLive.querySelector('[data-field="elapsed"]')?.textContent ?? '';
        const workerSteps = wDone.querySelectorAll('[data-part="disclosure-list"] > li').length;

        // Human profile message disclosure.
        await S.go('/?view=agents&human=alex');
        const humanHasToggle = Boolean(S.detail.querySelector('[data-key="msg:msg-human"] [data-part="disclosure-toggle"]'));

        // Switching back to pm-task-247 starts collapsed.
        await S.go('/?view=agents&agent=pm-task-247');
        const resetOnReturn = S.detail.querySelector('[data-task-id="task-247"] [data-part="disclosure-toggle"]')?.getAttribute('aria-expanded') ?? null;

        return {
          taskNav, threadNav, channelNav, agentNav, reducedDur,
          bareHasToggle, bareHasOpen, workerElapsed, workerSteps, humanHasToggle, resetOnReturn,
          errors: [...window.__w4Errors],
        };
      })()`);

      assert.deepEqual(navRes.taskNav, { view: 'tasks', task: 'task-247', agent: '', human: '', focus: '' });
      assert.deepEqual(navRes.threadNav, { view: 'chat', channel: 'ops', thread: 'th-256', focus: 'msg-long', agent: '', human: '', q: '' });
      assert.deepEqual(navRes.channelNav, { view: 'chat', channel: 'ops', thread: '', focus: '', agent: '', human: '', q: '' });
      assert.deepEqual(navRes.agentNav, { view: 'agents', agent: 'lead', human: '', focus: '' });
      assert.equal(navRes.reducedDur, '0s');
      assert.equal(navRes.bareHasToggle, false);
      assert.equal(navRes.bareHasOpen, false);
      assert.equal(navRes.workerElapsed, '2m 5s');
      assert.equal(navRes.workerSteps, 3);
      assert.equal(navRes.humanHasToggle, true);
      assert.equal(navRes.resetOnReturn, 'false');
      assert.deepEqual(navRes.errors, []);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await session.eval(`(() => {
        const S = window.__adDisc;
        if (!S) return;
        S.nav.remove();
        document.documentElement.dataset.theme = S.prevTheme ?? 'default';
        document.documentElement.dataset.scheme = S.prevScheme ?? 'light';
        S.m.unmount(); S.h.destroy(); S.stage.replaceChildren();
        delete window.__adDisc;
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-fw-1439e9ad: combines Thread header and provenance pill on one desktop line (900/1024/1440/1680) and preserves mobile stack (375/443)', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_THREAD_PROV_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;

    type Geom = {
      layout: string;
      inShell: string;
      hdrHidden: boolean;
      hdrH: number;
      hdrBorderB: number;
      hdrOv: number;
      wrapOv: number;
      docOv: number;
      barInHeader: boolean;
      barHidden: boolean;
      barDisplay: string;
      barH: number;
      barBorderB: number;
      barPadL: number;
      barPadR: number;
      barOv: number;
      pillText: string;
      pillW: number;
      pillH: number;
      pillHitH: number;
      pillHitW: number;
      pillFontWeight: string;
      pillInsideBar: boolean;
      labelClipped: boolean;
      labelEllipsis: string;
      detailHidden: boolean;
      detailClipped: boolean;
      detailEllipsis: string;
      titleText: string;
      titleW: number;
      titleClipped: boolean;
      countHidden: boolean;
      countClipped: boolean;
      unreadHidden: boolean;
      unreadClipped: boolean;
      closeW: number;
      closeH: number;
      closeInsideHdr: boolean;
      sameRow: boolean;
      ordered: boolean;
      streamGapFromHdr: number;
      streamGapFromBar: number;
      hasSearchBtn: boolean;
      sameBarNode: boolean;
      samePillNode: boolean;
      titleToCountGap: number;
      hdrGap: number;
    };

    try {
      await setViewport(session, 1680, 1822, false);
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false });

      await session.eval(`(async () => {
        window.__w4Errors.length = 0;
        const html = document.documentElement;
        const prevTheme = html.dataset.theme;
        const prevScheme = html.dataset.scheme;
        html.dataset.theme = 'terminal-one-dark';
        html.dataset.scheme = 'dark';

        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const settle = async (ms = 80) => {
          await new Promise((r) => setTimeout(r, ms));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        };

        const base = Date.now();
        const mkMsg = (id, seq, body, extra = {}) => ({
          id, tags: ['message'], owner: 'human:alice',
          body: { seq, author: 'human:alice', body, created_at: base - (100 - seq) * 1000, ...extra },
          version: 1, created_at: base - (100 - seq) * 1000, updated_at: base - (100 - seq) * 1000, deleted: false,
        });
        const msgs = [
          mkMsg('tp-root', 1, 'Loading items, views, and reloading should feel instant on desktop and mobile.'),
          ...Array.from({ length: 5 }, (_, i) => mkMsg('tp-r' + (i + 1), i + 2, 'Reply ' + (i + 1) + ': ' + 'Detailed architecture notes for instant local navigation. '.repeat(8), { thread_id: 'tp-root' })),
        ];
        const edges = msgs.slice(1).map((m) => ({ src: m.id, dst: 'node:tp-root', kind: 'replies_to', created_at: m.created_at }));
        const mkTask = (id, status, title, extra = {}, version = 1) => ({
          id, tags: ['task', 'status:' + status, 'channel:imp::flywheel'], owner: 'agent:lead',
          body: { status, title, channel: 'imp::flywheel', origin_message_id: 'tp-root', thread_id: 'tp-th-' + id, ...extra },
          version, created_at: base - 50_000, updated_at: base - 10_000 + version, deleted: false,
        });
        const fiveTasks = [
          mkTask('task-1', 'in_progress', 'SQLite WAL read pool and tuned PRAGMAs', { active_form: 'Running concurrent reader tests' }),
          mkTask('task-2', 'in_progress', 'Inline small node.put deltas and Snapshot batching', { active_form: 'Checking 16 KiB boundary' }),
          mkTask('task-3', 'in_progress', 'Sync L1 page mirror and incremental IDB checkpoints', { active_form: 'Indexing byTag and byTable' }),
          mkTask('task-4', 'in_progress', 'Coarse hashed ESM chunks and atomic service worker', { active_form: 'Wiring version pinning' }),
          mkTask('task-5', 'done', 'Cache and coalesce task list projections', { summary: 'Landed with ETag/304 support' }),
        ];
        const longSingle = [
          mkTask('task-long', 'in_progress', 'Upgrade iOS CI and TestFlight archive toolchain with extraordinarily long descriptive summary text', {
            active_form: 'Verifying extraordinarily long single-task provenance pill truncation across narrow split panes',
          }),
        ];
        const multiSeg = [
          mkTask('task-m1', 'blocked', 'Blocked item one', { parked_reason: 'Waiting on prerequisite rollout to finish' }),
          mkTask('task-m2', 'blocked', 'Blocked item two', { parked_reason: 'Waiting on schema verification' }),
          mkTask('task-m3', 'needs_decision', 'Decision item', { summary: 'Pick default cache cap' }),
          mkTask('task-m4', 'in_progress', 'Working item one', { active_form: 'Building slice' }),
          mkTask('task-m5', 'in_progress', 'Working item two', { active_form: 'Testing slice' }),
          mkTask('task-m6', 'in_review', 'Review item', { summary: 'Awaiting 1/1 review' }),
          mkTask('task-m7', 'todo', 'Queued item one', { summary: 'Queued behind wave 1' }),
          mkTask('task-m8', 'todo', 'Queued item two', { summary: 'Queued behind wave 1' }),
          mkTask('task-m9', 'done', 'Done item one', { summary: 'Shipped cleanly' }),
          mkTask('task-m10', 'done', 'Done item two', { summary: 'Shipped cleanly' }),
        ];

        const shell = document.createElement('div');
        shell.dataset.widget = 'workbench.shell';
        shell.style.cssText = 'display:flex;justify-content:flex-end;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;background:var(--imp-surface-2);';
        const slot = document.createElement('div');
        slot.style.cssText = 'inline-size:1000px;max-inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
        shell.appendChild(slot);
        stage.appendChild(shell);

        const h = createHarness({ nodes: [...msgs, ...fiveTasks], edges, now: () => base, tickMs: 0 });
        const tm = await h.mountWidget('swarm.thread', slot, { view: 'chat', thread: 'tp-root', selfId: 'alice' });
        const wrap = slot.querySelector('.swarm-thread');
        wrap.style.inlineSize = '100%';
        await settle(120);

        const initBar = slot.querySelector('.swarm-thread-provenance');
        const initPill = initBar.querySelector('.swarm-prov-pill');
        const setPaneWidth = async (css) => { slot.style.inlineSize = css; await settle(60); };
        const measure = (targetSlot = slot, refBar = initBar, refPill = initPill) => {
          const w = targetSlot.querySelector('.swarm-thread');
          const hdr = w.querySelector('.swarm-thread-header');
          const title = hdr.querySelector('.swarm-thread-title');
          const count = hdr.querySelector('.swarm-thread-count');
          const unread = hdr.querySelector('.swarm-thread-unread');
          const close = hdr.querySelector('.swarm-thread-close');
          const bar = w.querySelector('.swarm-thread-provenance');
          const pill = bar.querySelector('.swarm-prov-pill');
          const label = pill.querySelector('.swarm-prov-label');
          const detail = pill.querySelector('.swarm-prov-detail');
          const stream = w.querySelector('.swarm-thread-stream');
          const hs = getComputedStyle(hdr);
          const bs = getComputedStyle(bar);
          const ps = getComputedStyle(pill);
          const before = getComputedStyle(pill, '::before');
          const hr = hdr.getBoundingClientRect();
          const tr = title.getBoundingClientRect();
          const br = bar.getBoundingClientRect();
          const pr = pill.getBoundingClientRect();
          const cr = count.getBoundingClientRect();
          const ur = unread.getBoundingClientRect();
          const xr = close.getBoundingClientRect();
          const sr = stream.getBoundingClientRect();
          const vis = [
            tr,
            ...(!bar.hidden && !pill.hidden && bar.parentElement === hdr ? [pr] : []),
            ...(!count.hidden ? [cr] : []),
            ...(!unread.hidden ? [ur] : []),
            xr,
          ];
          const mid = (r) => r.top + r.height / 2;
          const sameRow = !hdr.hidden && vis.every((r) => Math.abs(mid(r) - mid(hr)) <= 2.5 && r.top >= hr.top - 0.5 && r.bottom <= hr.bottom + 0.5);
          const ordered = !hdr.hidden && vis.every((r, i) => i === 0 || vis[i - 1].right <= r.left + 0.5);
          const beforeH = before.content && before.content !== 'none' ? parseFloat(before.height) || 0 : 0;
          const beforeW = before.content && before.content !== 'none' ? parseFloat(before.width) || 0 : 0;
          return {
            layout: w.dataset.layout ?? '',
            inShell: w.dataset.inShell ?? '',
            hdrHidden: hdr.hidden || hs.display === 'none',
            hdrH: hr.height,
            hdrBorderB: parseFloat(hs.borderBottomWidth) || 0,
            hdrOv: hdr.scrollWidth - hdr.clientWidth,
            wrapOv: w.scrollWidth - w.clientWidth,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            barInHeader: bar.parentElement === hdr,
            barHidden: bar.hidden,
            barDisplay: bs.display,
            barH: br.height,
            barBorderB: parseFloat(bs.borderBottomWidth) || 0,
            barPadL: parseFloat(bs.paddingLeft) || 0,
            barPadR: parseFloat(bs.paddingRight) || 0,
            barOv: bar.scrollWidth - bar.clientWidth,
            pillText: (pill.textContent ?? '').trim(),
            pillW: pr.width,
            pillH: pr.height,
            pillHitH: Math.max(pr.height, beforeH),
            pillHitW: Math.max(pr.width, beforeW),
            pillFontWeight: ps.fontWeight,
            pillInsideBar: pr.left >= br.left - 0.5 && pr.right <= br.right + 0.5,
            labelClipped: label.scrollWidth > label.clientWidth,
            labelEllipsis: getComputedStyle(label).textOverflow,
            detailHidden: detail.hidden,
            detailClipped: !detail.hidden && detail.scrollWidth > detail.clientWidth,
            detailEllipsis: getComputedStyle(detail).textOverflow,
            titleText: title.textContent ?? '',
            titleW: tr.width,
            titleClipped: title.scrollWidth > title.clientWidth,
            countHidden: count.hidden,
            countClipped: !count.hidden && count.scrollWidth > count.clientWidth,
            unreadHidden: unread.hidden,
            unreadClipped: !unread.hidden && unread.scrollWidth > unread.clientWidth,
            closeW: xr.width,
            closeH: xr.height,
            closeInsideHdr: xr.right <= hr.right + 0.5 && xr.left >= hr.left - 0.5,
            sameRow,
            ordered,
            streamGapFromHdr: sr.top - hr.bottom,
            streamGapFromBar: sr.top - br.bottom,
            hasSearchBtn: Boolean(hdr.querySelector('[data-action="search-thread"], .swarm-thread-search')),
            sameBarNode: bar === refBar,
            samePillNode: pill === refPill,
            titleToCountGap: cr.left - tr.right,
            hdrGap: parseFloat(hs.columnGap) || 0,
          };
        };
        window.__tp = { h, tm, stage, shell, slot, wrap, msgs, edges, mkMsg, mkTask, fiveTasks, longSingle, multiSeg, settle, setPaneWidth, measure, initBar, initPill, prevTheme, prevScheme };
      })()`);

      const assertInline = (g: Geom, label: string, expectedLayout: string) => {
        assert.equal(g.layout, expectedLayout, `${label}: layout`);
        assert.equal(g.hdrHidden, false, `${label}: header visible`);
        assert.equal(g.barInHeader, true, `${label}: provenance bar must sit inside .swarm-thread-header`);
        assert.equal(g.barHidden, false, `${label}: provenance bar visible`);
        assert.ok(g.hdrBorderB >= 1, `${label}: header keeps single bottom border (${g.hdrBorderB})`);
        assert.equal(g.barBorderB, 0, `${label}: inline provenance bar must drop second bottom border`);
        assert.ok(g.hdrH >= 32 && g.hdrH <= 44, `${label}: compact single-row header height (${g.hdrH})`);
        assert.ok(Math.abs(g.streamGapFromHdr) <= 1, `${label}: zero second-row strip between header and stream (${g.streamGapFromHdr})`);
        assert.equal(g.sameRow, true, `${label}: all header items vertically aligned on one row`);
        assert.equal(g.ordered, true, `${label}: header items ordered start-to-end without overlap`);
        assert.equal(g.pillInsideBar, true, `${label}: pill stays inside provenance slot`);
        assert.ok(g.hdrOv <= 0 && g.wrapOv <= 0 && g.docOv <= 0, `${label}: 0px overflow (${JSON.stringify({ hdr: g.hdrOv, wrap: g.wrapOv, doc: g.docOv })})`);
        assert.equal(g.countClipped, false, `${label}: count unclipped`);
        assert.equal(g.unreadClipped, false, `${label}: unread badge unclipped`);
        assert.ok(g.closeW >= 24 && g.closeInsideHdr, `${label}: close button unclipped (${g.closeW})`);
        assert.equal(g.hasSearchBtn, false, `${label}: must not reintroduce search-thread button`);
        assert.equal(g.sameBarNode, true, `${label}: bar DOM identity preserved`);
        assert.equal(g.samePillNode, true, `${label}: pill DOM identity preserved`);
        assert.equal(g.pillFontWeight, '500', `${label}: pill retains medium font-weight`);
      };

      // 1. Desktop single-line geometry across 1680x1822, 1440x900, and 1024x768.
      const g1680 = await session.eval<Geom>('window.__tp.measure()');
      assertInline(g1680, '1680x1822', 'split');
      assert.equal(g1680.titleClipped, false);
      assert.equal(g1680.labelClipped, false);
      assert.match(g1680.pillText, /4 working.*1 done/);
      assert.ok(g1680.barPadL >= 3 && g1680.barPadR >= 3, `focus-ring clearance inside inline bar (${g1680.barPadL}/${g1680.barPadR})`);
      await saveShot('tp_1680x1822');

      // Zero linked tasks: hidden with zero stray gap and identical header height.
      const gEmpty = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        S.h.state.setNodes([...S.msgs]);
        await S.settle(60);
        return S.measure();
      })()`);
      assert.equal(gEmpty.barHidden, true);
      assert.equal(gEmpty.barDisplay, 'none');
      assert.equal(gEmpty.barH, 0);
      assert.ok(Math.abs(gEmpty.hdrH - g1680.hdrH) <= 1, `header height unchanged with 0 tasks (${gEmpty.hdrH} vs ${g1680.hdrH})`);
      assert.ok(Math.abs(gEmpty.titleToCountGap - gEmpty.hdrGap) <= 1, `zero stray gap when empty (${gEmpty.titleToCountGap} vs ${gEmpty.hdrGap})`);
      assert.ok(Math.abs(gEmpty.streamGapFromHdr) <= 1);
      await saveShot('tp_1680x1822_empty');

      // Restore 5 tasks at 1440x900 (518px split pane), and also verify 0-reply + long custom title.
      await setViewport(session, 1440, 900, false);
      const g1440 = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        S.h.state.setNodes([...S.msgs, ...S.fiveTasks]);
        await S.setPaneWidth('518px');
        return S.measure();
      })()`);
      assertInline(g1440, '1440x900', 'split');
      assert.equal(g1440.titleClipped, false);
      await saveShot('tp_1440x900');

      const gLongTitle = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        const root = S.mkMsg('tp-root', 1, 'Body', { title: 'Extremely long custom thread subject explaining the entire rollout architecture in one heading' });
        S.h.state.setNodes([root, ...S.fiveTasks]);
        await S.settle(60);
        return S.measure();
      })()`);
      assertInline(gLongTitle, '1440x900 long title 0 replies', 'split');
      assert.equal(gLongTitle.countHidden, true);
      assert.equal(gLongTitle.titleClipped, true);
      assert.ok(gLongTitle.pillW >= 80, `long custom title leaves room for pill (${gLongTitle.pillW})`);

      // 2. Narrow desktop split/drawer (1024x768 @ 380px & 300px, 900x768 @ 380px) with long single-task & multi-segment pills + unread badge.
      await setViewport(session, 1024, 768, false);
      const g1024Single = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        S.h.state.setNodes([...S.msgs, ...S.longSingle]);
        await S.setPaneWidth('380px');
        const u = S.wrap.querySelector('.swarm-thread-unread');
        u.textContent = '3 new';
        u.hidden = false;
        await S.settle(40);
        return S.measure();
      })()`);
      assertInline(g1024Single, '1024x768 380px long single', 'split');
      assert.equal(g1024Single.titleClipped, false, 'Thread title must not clip at 1024x768');
      assert.equal(g1024Single.unreadHidden, false);
      assert.equal(g1024Single.labelClipped, false, 'status label stays intact while detail truncates first');
      assert.equal(g1024Single.detailClipped, true, 'long single-task detail truncates');
      assert.equal(g1024Single.detailEllipsis, 'ellipsis');
      await saveShot('tp_1024x768_long_single');

      const g1024Min = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        S.h.state.setNodes([...S.msgs, ...S.multiSeg]);
        await S.setPaneWidth('300px');
        const u = S.wrap.querySelector('.swarm-thread-unread');
        u.textContent = '3 new';
        u.hidden = false;
        await S.settle(40);
        return S.measure();
      })()`);
      assertInline(g1024Min, '1024x768 300px multi-seg', 'split');
      assert.equal(g1024Min.titleClipped, false, 'Thread title must not clip at 300px min split');
      assert.equal(g1024Min.labelClipped, true, 'multi-segment pill truncates at 300px');
      assert.equal(g1024Min.labelEllipsis, 'ellipsis');
      await saveShot('tp_1024x768_300px_multi');

      await setViewport(session, 900, 768, false);
      const g900 = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        await S.setPaneWidth('380px');
        return S.measure();
      })()`);
      assertInline(g900, '900x768 380px multi-seg', 'drawer');
      assert.equal(g900.titleClipped, false, 'Thread title must not clip at 900x768');
      assert.equal(g900.labelClipped, true);
      assert.equal(g900.labelEllipsis, 'ellipsis');

      // 3. Keyboard open/focus/anchoring + live SSE task update preserving open popover & both scroll positions.
      await setViewport(session, 1440, 900, false);
      await session.eval(`(async () => {
        const S = window.__tp;
        S.wrap.querySelector('.swarm-thread-unread').hidden = true;
        await S.setPaneWidth('518px');
        const sc = S.wrap.querySelector('imp-feed').scrollerElement;
        if (sc && sc.scrollHeight > sc.clientHeight) sc.scrollTop = 40;
        S.initPill.focus();
        await S.settle(40);
      })()`);
      await sendKey(session, 'Enter', 'Enter', 13);
      const popCheck = await session.eval<{
        open: boolean; expanded: string | null; anchoredBelow: boolean; inViewport: boolean;
        popScrollBefore: number; popScrollAfter: number; feedScrollBefore: number; feedScrollAfter: number;
        openAfterSse: boolean; sameRow: boolean; updatedText: boolean;
      }>(`(async () => {
        const S = window.__tp;
        await S.settle(120);
        const pop = S.wrap.querySelector('.swarm-prov-popover');
        const body = pop.querySelector('.swarm-prov-pop-body');
        const pr = S.initPill.getBoundingClientRect();
        const or = pop.getBoundingClientRect();
        const sc = S.wrap.querySelector('imp-feed').scrollerElement;
        body.scrollTop = Math.min(90, Math.max(0, body.scrollHeight - body.clientHeight));
        await S.settle(40);
        const popScrollBefore = body.scrollTop;
        const feedScrollBefore = sc ? sc.scrollTop : 0;
        const row4 = body.querySelector('.swarm-prov-pop-item[data-work-id="task-m4"]');
        const nextTasks = S.multiSeg.map((t) => t.id === 'task-m4'
          ? S.mkTask('task-m4', 'in_progress', 'Working item one', { active_form: 'Live SSE verified' }, 2)
          : t);
        S.h.state.setNodes([...S.msgs, ...nextTasks]);
        await S.settle(80);
        return {
          open: pop.open,
          expanded: S.initPill.getAttribute('aria-expanded'),
          anchoredBelow: or.top >= pr.bottom && or.top - pr.bottom <= 16,
          inViewport: or.left >= 0 && or.right <= window.innerWidth && or.bottom <= window.innerHeight,
          popScrollBefore,
          popScrollAfter: body.scrollTop,
          feedScrollBefore,
          feedScrollAfter: sc ? sc.scrollTop : 0,
          openAfterSse: pop.open,
          sameRow: body.querySelector('.swarm-prov-pop-item[data-work-id="task-m4"]') === row4,
          updatedText: (row4?.textContent ?? '').includes('Live SSE verified'),
        };
      })()`);
      assert.equal(popCheck.open, true, 'Enter opens inline provenance popover');
      assert.equal(popCheck.expanded, 'true');
      assert.equal(popCheck.anchoredBelow, true, 'popover anchored directly below inline pill');
      assert.equal(popCheck.inViewport, true, 'popover stays within desktop viewport');
      assert.ok(popCheck.popScrollBefore >= 40, `expected scrollable popover (${popCheck.popScrollBefore})`);
      assert.equal(popCheck.openAfterSse, true, 'popover stays open across live SSE task update');
      assert.equal(popCheck.sameRow, true, 'popover row DOM preserved across live SSE');
      assert.equal(popCheck.updatedText, true, 'popover reflects live SSE update');
      assert.ok(Math.abs(popCheck.popScrollAfter - popCheck.popScrollBefore) <= 2, `popover scroll preserved (${popCheck.popScrollBefore} -> ${popCheck.popScrollAfter})`);
      assert.ok(Math.abs(popCheck.feedScrollAfter - popCheck.feedScrollBefore) <= 1, `thread scroll preserved (${popCheck.feedScrollBefore} -> ${popCheck.feedScrollAfter})`);
      await saveShot('tp_1440x900_popover');

      await sendKey(session, 'Escape', 'Escape', 27);
      const afterEsc = await session.eval<{ open: boolean; focusOnPill: boolean; expanded: string | null }>(`(async () => {
        const S = window.__tp;
        await S.settle(60);
        return {
          open: Boolean(S.wrap.querySelector('.swarm-prov-popover')?.open),
          focusOnPill: document.activeElement === S.initPill,
          expanded: S.initPill.getAttribute('aria-expanded'),
        };
      })()`);
      assert.deepEqual(afterEsc, { open: false, focusOnPill: true, expanded: 'false' });

      // 4. Mobile in-shell stack (443x862 & 375x812) with focus retained across resize, >= 44px touch target, then back to desktop.
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      for (const [w, h] of [[443, 862], [375, 812]] as const) {
        await setViewport(session, w, h, true);
        const mob = await session.eval<Geom & { focusOnPill: boolean }>(`(async () => {
          const S = window.__tp;
          S.h.state.setNodes([...S.msgs, ...S.fiveTasks]);
          await S.setPaneWidth('100%');
          return { ...S.measure(), focusOnPill: document.activeElement === S.initPill };
        })()`);
        assert.equal(mob.layout, 'stack', `${w}x${h}: stack layout`);
        assert.equal(mob.hdrHidden, true, `${w}x${h}: in-shell header hidden`);
        assert.equal(mob.hdrH, 0, `${w}x${h}: in-shell header height 0`);
        assert.equal(mob.barInHeader, false, `${w}x${h}: provenance bar outside hidden header`);
        assert.equal(mob.barHidden, false, `${w}x${h}: provenance bar visible`);
        assert.ok(mob.barH >= 28 && mob.barBorderB >= 1, `${w}x${h}: mobile strip rendered with border (${mob.barH}, ${mob.barBorderB})`);
        assert.ok(Math.abs(mob.streamGapFromBar) <= 1, `${w}x${h}: stream sits directly below provenance strip`);
        assert.ok(mob.pillHitH >= 44 && mob.pillHitW >= 44, `${w}x${h}: >=44px touch target (${mob.pillHitW}x${mob.pillHitH})`);
        assert.ok(mob.wrapOv <= 0 && mob.docOv <= 0, `${w}x${h}: 0px overflow`);
        assert.equal(mob.sameBarNode && mob.samePillNode, true, `${w}x${h}: DOM identity preserved`);
        if (w === 443) assert.equal(mob.focusOnPill, true, 'focus preserved on desktop -> mobile resize');
        await saveShot(`tp_${w}x${h}`);
      }

      // Open popover on mobile, resize back to desktop 1440x900, verify popover stays open & re-anchors below inline pill.
      await session.eval(`window.__tp.initPill.click(); window.__tp.settle(80);`);
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await setViewport(session, 1440, 900, false);
      const backDesk = await session.eval<Geom & { popOpen: boolean; popAnchored: boolean }>(`(async () => {
        const S = window.__tp;
        await S.setPaneWidth('518px');
        const pop = S.wrap.querySelector('.swarm-prov-popover');
        const pr = S.initPill.getBoundingClientRect();
        const or = pop.getBoundingClientRect();
        return { ...S.measure(), popOpen: pop.open, popAnchored: or.top >= pr.bottom && or.top - pr.bottom <= 16 };
      })()`);
      assertInline(backDesk, '1440x900 after mobile resize', 'split');
      assert.equal(backDesk.popOpen, true, 'open popover survives mobile -> desktop resize');
      assert.equal(backDesk.popAnchored, true, 'open popover re-anchors below inline pill after resize');

      // 5. Standalone non-shell swarm.thread (desktop split inline, mobile stack keeps visible header + strip below).
      const saDesk = await session.eval<Geom>(`(async () => {
        const S = window.__tp;
        S.tm.unmount();
        S.shell.remove();
        const saSlot = document.createElement('div');
        saSlot.style.cssText = 'block-size:100%;';
        S.stage.appendChild(saSlot);
        S.saTm = await S.h.mountWidget('swarm.thread', saSlot, { view: 'chat', thread: 'tp-root', selfId: 'alice' });
        await S.settle(80);
        S.saSlot = saSlot;
        S.saBar = saSlot.querySelector('.swarm-thread-provenance');
        S.saPill = S.saBar.querySelector('.swarm-prov-pill');
        return S.measure(saSlot, S.saBar, S.saPill);
      })()`);
      assert.equal(saDesk.inShell, 'false');
      assertInline(saDesk, 'standalone 1440x900', 'split');

      await setViewport(session, 375, 812, true);
      const saMob = await session.eval<Geom & { errors: string[] }>(`(async () => {
        const S = window.__tp;
        S.saSlot.style.inlineSize = '100%';
        await S.settle(60);
        return { ...S.measure(S.saSlot, S.saBar, S.saPill), errors: [...window.__w4Errors] };
      })()`);
      assert.equal(saMob.inShell, 'false');
      assert.equal(saMob.layout, 'stack');
      assert.equal(saMob.hdrHidden, false, 'standalone mobile keeps header visible');
      assert.equal(saMob.barInHeader, false, 'standalone mobile keeps provenance strip below header');
      assert.equal(saMob.barHidden, false);
      assert.ok(saMob.barH >= 28 && saMob.barBorderB >= 1);
      assert.ok(saMob.wrapOv <= 0 && saMob.docOv <= 0);
      assert.deepEqual(saMob.errors, []);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await session.eval(`(() => {
        const S = window.__tp;
        if (!S) return;
        document.documentElement.dataset.theme = S.prevTheme ?? 'default';
        document.documentElement.dataset.scheme = S.prevScheme ?? 'light';
        if (S.saTm) S.saTm.unmount(); else S.tm.unmount();
        S.h.destroy(); S.stage.replaceChildren();
        delete window.__tp;
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-6744: caps live chat <imp-frame>s at <=8 across 24+ split feed+thread embeds, preserves height/focus/hover/aux dialog & reloads 0 iframes across optimistic send -> ACK -> SSE reply -> read echo', async () => {
    const session = cdp!;
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    await setViewport(session, 1440, 900, false);

    try {
      // Phase 1: 22 feed rows with <html-inline>/<html-widget> (incl. multi-embed row) + 4 split-thread embed replies.
      const posts0 = framePostHits;
      const p1 = await session.eval<{
        liveFrames: number;
        liveIframes: number;
        placeholders: number;
        peakChatFrames: number;
        peakChatIframes: number;
        docOverflow: number;
        multiLive: number;
        multiDeferred: number;
        neighborLive: number;
        keptTitles: string[];
      }>(`(async () => {
        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        const petSlot = document.getElementById('pet-slot');
        stage.replaceChildren();
        petSlot.replaceChildren();
        window.__w4Errors.length = 0;
        const root = document.documentElement;
        root.dataset.theme = 'default';
        root.dataset.scheme = 'light';
        root.style.colorScheme = 'light';
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const waitFramesReady = async (scope, expected) => {
          const dl = Date.now() + 8000;
          while (Date.now() < dl) {
            const fs = Array.from(scope.querySelectorAll('.swarm-embed-slot > imp-frame'));
            if (fs.length === expected && fs.every((f) => f.status === 'ready')) return fs;
            await wait(25);
          }
          const fs = Array.from(scope.querySelectorAll('.swarm-embed-slot > imp-frame'));
          throw new Error('waitFramesReady timeout: got ' + fs.length + '/' + expected + ' [' + fs.map((f) => f.title + ':' + f.status).join(',') + ']');
        };
        // Ready frames whose identity, position & size held still for 250 ms and 10 painted frames.
        const waitPoolSettled = async (scope, expected) => {
          const dl = Date.now() + 8000;
          let prev = '';
          let since = performance.now();
          let painted = 0;
          while (Date.now() < dl) {
            const fs = await waitFramesReady(scope, expected);
            const sig = fs.map((f) => {
              const r = f.getBoundingClientRect();
              return (f.querySelector('iframe')?.getAttribute('src') || '') + '@' + Math.round(r.top) + '+' + Math.round(r.height);
            }).join('|');
            if (sig !== prev) { prev = sig; since = performance.now(); painted = 0; }
            else if (++painted >= 10 && performance.now() - since >= 250) return;
            await new Promise((r) => requestAnimationFrame(() => r()));
          }
          throw new Error('waitPoolSettled timeout: ' + prev);
        };

        const t0 = Date.now() - 120_000;
        const nodes = [
          {
            id: 'kn-html-6744', version: 1, updated_at: t0, owner: 'agent:worker1', deleted: false,
            tags: ['knowledge', 'report'],
            body: {
              kind: 'report', format: 'html', title: 'Foreground HTML Artifact',
              summary: 'Exempt aux:// reader preview.',
              body: '<div style="padding:12px;background:var(--sd-card);color:var(--sd-fg)">Aux reader live</div>',
              author: 'worker1', version: 1,
            },
          },
        ];
        const edges = [];
        // 22 root messages with embeds (eb-00..eb-21), where eb-20 is a 6-embed multi-card post
        // and eb-21 is a single-embed post + aux://kn-html-6744 citation right below it at the tail.
        for (let i = 0; i < 22; i++) {
          const id = 'eb-' + String(i).padStart(2, '0');
          const h = 110 + (i % 4) * 30;
          const tag = i % 3 === 0 ? 'html-widget' : 'html-inline';
          let body;
          if (i === 20) {
            body = [0, 1, 2, 3, 4, 5].map((k) =>
              '<html-inline title="Multi-20-' + k + '"><div style="box-sizing:border-box;block-size:76px;padding:8px;background:var(--sd-card);color:var(--sd-fg)">Multi card ' + k + '</div></html-inline>'
            ).join('\\n');
          } else if (i === 21) {
            body = 'See aux://kn-html-6744\\n<html-widget title="Card-21"><div style="box-sizing:border-box;block-size:120px;padding:8px;background:var(--sd-card);color:var(--sd-fg)">Tail widget 21</div></html-widget>';
          } else {
            body = '<' + tag + ' title="Card-' + i + '"><div style="box-sizing:border-box;block-size:' + h + 'px;padding:8px;background:var(--sd-card);color:var(--sd-fg)">Embed #' + i + '</div></' + tag + '>';
          }
          nodes.push({
            id, version: 1, updated_at: t0 + (i + 1) * 1000, owner: 'agent:worker' + ((i % 3) + 1),
            deleted: false, tags: ['post', 'message', 'channel:general'],
            body: { seq: i + 1, author: 'agent:worker' + ((i % 3) + 1), channel: 'general', body, created_at: t0 + (i + 1) * 1000 },
          });
        }
        edges.push({ src: 'eb-21', kind: 'cites', dst: 'node:kn-html-6744', created_at: t0 + 22_000, created_by: 'agent:worker1', meta: null });
        // 4 thread replies on eb-21 with <html-inline>/<html-widget>.
        for (let r = 0; r < 4; r++) {
          const rid = 'eb-rep-' + r;
          const tag = r === 1 ? 'html-widget' : 'html-inline';
          nodes.push({
            id: rid, version: 1, updated_at: t0 + 40_000 + r * 1000, owner: 'agent:reviewer',
            deleted: false, tags: ['post', 'message', 'channel:general'],
            body: {
              seq: 30 + r, author: 'agent:reviewer', channel: 'general', reply_to: 'eb-21',
              created_at: t0 + 40_000 + r * 1000,
              body: '<' + tag + ' title="Reply-' + r + '"><div style="box-sizing:border-box;block-size:96px;padding:8px;background:var(--sd-soft);color:var(--sd-fg)">Reply embed ' + r + '</div></' + tag + '>',
            },
          });
          edges.push({ src: rid, kind: 'replies_to', dst: 'node:eb-21', created_at: t0 + 40_000 + r * 1000, created_by: 'agent:reviewer', meta: null });
        }

        const feedHost = document.createElement('div');
        feedHost.style.cssText = 'flex:1 1 0;min-inline-size:0;block-size:100%;display:flex;';
        const threadHost = document.createElement('div');
        threadHost.style.cssText = 'flex:0 0 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(feedHost, threadHost);

        let peakChatFrames = 0;
        let peakChatIframes = 0;
        const samplePeak = () => {
          const cf = stage.querySelectorAll('.swarm-embed-slot > imp-frame').length;
          const ci = stage.querySelectorAll('.swarm-embed-slot > imp-frame iframe').length;
          if (cf > peakChatFrames) peakChatFrames = cf;
          if (ci > peakChatIframes) peakChatIframes = ci;
        };
        const peakMo = new MutationObserver(samplePeak);
        peakMo.observe(stage, { childList: true, subtree: true });

        const baseStats = window.__w4Stats();
        const h = createHarness({ nodes, edges });
        const mFeed = await h.mountWidget('swarm.feed', feedHost, { view: 'chat', channel: 'general', q: '', focus: '', thread: '' });
        const mThread = await h.mountWidget('swarm.thread', threadHost, { view: 'chat', channel: 'general', thread: '' });
        await waitPoolSettled(stage, 8);
        samplePeak();

        const multiRow = feedHost.querySelector('[data-message-id="eb-20"]');
        const tailRow = feedHost.querySelector('[data-message-id="eb-21"]');
        const liveList = Array.from(stage.querySelectorAll('.swarm-embed-slot > imp-frame'));
        const srcBySlot = new Map(liveList.map((f) => [f.parentElement, f.querySelector('iframe')?.getAttribute('src') || '']));
        const heightByMsg = new Map();
        for (const f of liveList) {
          const mid = f.closest('[data-message-id]')?.dataset.messageId;
          const slotIdx = Array.from(f.closest('.swarm-msg-body')?.querySelectorAll('.swarm-embed-slot') || []).indexOf(f.parentElement);
          heightByMsg.set(mid + ':' + slotIdx, Math.round(f.getBoundingClientRect().height));
        }

        window.__t6744 = {
          stage, feedHost, threadHost, h, mFeed, mThread, peakMo, samplePeak, wait, waitFramesReady, waitPoolSettled,
          getPeak: () => ({ peakChatFrames, peakChatIframes }),
          srcBySlot, heightByMsg, baseStats,
        };
        return {
          liveFrames: liveList.length,
          liveIframes: stage.querySelectorAll('.swarm-embed-slot > imp-frame iframe').length,
          placeholders: stage.querySelectorAll('[data-part="embed-placeholder"]').length,
          peakChatFrames,
          peakChatIframes,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          multiLive: multiRow ? multiRow.querySelectorAll('.swarm-embed-slot > imp-frame').length : 0,
          multiDeferred: multiRow ? multiRow.querySelectorAll('[data-part="embed-placeholder"]').length : 0,
          neighborLive: tailRow ? tailRow.querySelectorAll('.swarm-embed-slot > imp-frame').length : 0,
          keptTitles: liveList.map((f) => f.title),
        };
      })()`);

      const initialPosts = framePostHits - posts0;
      assert.equal(p1.liveFrames, 8, 'initial feed capped at 8 live <imp-frame>s');
      assert.equal(p1.liveIframes, 8, 'initial feed capped at 8 live <iframe>s');
      assert.ok(p1.peakChatFrames <= 8 && p1.peakChatIframes <= 8, `peak exceeded 8: ${JSON.stringify(p1)}`);
      assert.equal(initialPosts, 8, `expected <=8 POST /api/frame calls (0 for deferred placeholders), got ${initialPosts}`);
      assert.ok(p1.placeholders >= 3, `expected deferred placeholders in DOM, got ${p1.placeholders}`);
      assert.equal(p1.neighborLive, 1, '6-embed post must not starve adjacent visible single-embed post');
      assert.ok(p1.multiLive >= 1, 'multi-embed post mounts in-budget frames');
      assert.ok(p1.docOverflow <= 0, `expected 0px horizontal overflow, got ${p1.docOverflow}`);

      // Phase 2: Open split thread (`eb-21`, 1 root embed + 4 reply embeds = 5 in thread) + verify <=8 total,
      // 0 reloads on surviving feed frames, height-preserving placeholder on evicted feed frame, focus/hover
      // protection across click + keyboard activation, exempt foreground aux:// dialog, scroll eviction/restore, & close.
      const postsBeforeThread = framePostHits;
      const p2 = await session.eval<{
        splitTotal: number;
        splitThread: number;
        splitFeed: number;
        survivingFeedUnreloaded: number;
        evictedHeightDelta: number;
        afterClickTotal: number;
        clickedReady: boolean;
        focusedPreserved: boolean;
        hoveredPreserved: boolean;
        afterKeyTotal: number;
        keyActivatedReady: boolean;
        dialogFrameReady: boolean;
        chatDuringDialog: number;
        chatUnreloadedDuringDialog: number;
        chatAfterDialog: number;
        afterCloseThread: number;
        afterCloseFeed: number;
        scrolledTopTotal: number;
        scrolledTopTitles: string[];
        scrolledBackTotal: number;
        scrolledBackHasTail: boolean;
        darkOverflow: number;
        peakChatFrames: number;
        peakChatIframes: number;
      }>(`(async () => {
        const S = window.__t6744;
        const { stage, feedHost, threadHost, h, wait, waitFramesReady, waitPoolSettled } = S;

        // Open split thread on eb-21 (root has 1 embed + 4 reply embeds = 5 thread embeds).
        S.mThread.paramsSig.set({ view: 'chat', channel: 'general', thread: 'eb-21' });
        S.mFeed.paramsSig.set({ view: 'chat', channel: 'general', q: '', focus: '', thread: 'eb-21' });
        {
          const dlT = Date.now() + 6000;
          while (Date.now() < dlT && threadHost.querySelectorAll('.swarm-embed-slot > imp-frame').length < 4) await wait(20);
        }
        await waitPoolSettled(stage, 8);
        S.samplePeak();

        const splitThreadFrames = Array.from(threadHost.querySelectorAll('.swarm-embed-slot > imp-frame'));
        const splitFeedFrames = Array.from(feedHost.querySelectorAll('.swarm-embed-slot > imp-frame'));
        let survivingFeedUnreloaded = 0;
        for (const f of splitFeedFrames) {
          const prevSrc = S.srcBySlot.get(f.parentElement);
          const curSrc = f.querySelector('iframe')?.getAttribute('src') || '';
          if (prevSrc && prevSrc === curSrc) survivingFeedUnreloaded++;
        }

        // Check evicted feed slot preserved its measured height within <= 2px.
        let evictedHeightDelta = 999;
        for (const ph of feedHost.querySelectorAll('[data-part="embed-placeholder"]')) {
          const slot = ph.parentElement;
          const mid = slot.closest('[data-message-id]')?.dataset.messageId;
          const idx = Array.from(slot.closest('.swarm-msg-body')?.querySelectorAll('.swarm-embed-slot') || []).indexOf(slot);
          const prevH = S.heightByMsg.get(mid + ':' + idx);
          if (typeof prevH === 'number') {
            evictedHeightDelta = Math.abs(Math.round(ph.getBoundingClientRect().height) - prevH);
            break;
          }
        }

        // Focus one live iframe & hover a second live slot; click a deferred feed placeholder -> neither evicts.
        const allLive = Array.from(stage.querySelectorAll('.swarm-embed-slot > imp-frame'));
        const focusFrame = allLive[allLive.length - 1];
        const focusSrc = focusFrame.querySelector('iframe').getAttribute('src');
        focusFrame.querySelector('iframe').focus({ preventScroll: true });
        const hoverFrame = allLive[allLive.length - 2];
        const hoverSrc = hoverFrame.querySelector('iframe').getAttribute('src');
        hoverFrame.parentElement.dispatchEvent(new PointerEvent('pointerenter', { bubbles: true }));

        const clickPh = Array.from(feedHost.querySelectorAll('[data-part="embed-placeholder"]'))[0];
        const clickSlot = clickPh.parentElement;
        clickPh.click();
        await waitFramesReady(stage, 8);
        const clickedFrame = clickSlot.querySelector('imp-frame');
        const clickedReady = Boolean(clickedFrame && clickedFrame.status === 'ready');
        const afterClickTotal = stage.querySelectorAll('.swarm-embed-slot > imp-frame').length;
        const focusedPreserved = focusFrame.isConnected && focusFrame.querySelector('iframe')?.getAttribute('src') === focusSrc;
        const hoveredPreserved = hoverFrame.isConnected && hoverFrame.querySelector('iframe')?.getAttribute('src') === hoverSrc;

        // Keyboard Enter on another deferred placeholder also mounts cleanly within <= 8.
        const keyPh = Array.from(feedHost.querySelectorAll('[data-part="embed-placeholder"]'))[0];
        const keySlot = keyPh.parentElement;
        keyPh.focus({ preventScroll: true });
        keyPh.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        keyPh.dispatchEvent(new KeyboardEvent('keyup', { key: 'Enter', bubbles: true, cancelable: true }));
        await waitFramesReady(stage, 8);
        const afterKeyTotal = stage.querySelectorAll('.swarm-embed-slot > imp-frame').length;
        const keyActivatedReady = Boolean(keySlot.querySelector('imp-frame')?.status === 'ready');

        // Release hover/focus & open foreground aux://kn-html-6744 reader dialog: exempt (9th frame in dialog), 0 chat evictions/reloads.
        hoverFrame.parentElement.dispatchEvent(new PointerEvent('pointerleave', { bubbles: true }));
        document.activeElement?.blur?.();
        // Mounting/eviction above corrects row heights, and the resulting scroll unpins the off-screen activated
        // card a few frames later. Wait for that swap to land, or the dialog gets blamed for it on a slow runner.
        await waitPoolSettled(stage, 8);
        const preDialogSrcs = Array.from(stage.querySelectorAll('.swarm-embed-slot > imp-frame'), (f) => f.querySelector('iframe')?.getAttribute('src'));
        const auxChip = feedHost.querySelector('[data-aux-id="kn-html-6744"]');
        auxChip.click();
        const dl = Date.now() + 6000;
        let dlgFrame = null;
        while (Date.now() < dl) {
          dlgFrame = document.querySelector('imp-dialog[open] imp-frame');
          if (dlgFrame && dlgFrame.status === 'ready') break;
          await wait(25);
        }
        const dialogFrameReady = Boolean(dlgFrame && dlgFrame.status === 'ready');
        const duringSrcs = Array.from(stage.querySelectorAll('.swarm-embed-slot > imp-frame'), (f) => f.querySelector('iframe')?.getAttribute('src'));
        const chatDuringDialog = duringSrcs.length;
        const chatUnreloadedDuringDialog = duringSrcs.filter((s, i) => s === preDialogSrcs[i]).length;
        const dlg = document.querySelector('imp-dialog[open]');
        dlg.close();
        await wait(60);
        const chatAfterDialog = stage.querySelectorAll('.swarm-embed-slot > imp-frame').length;

        // Close split thread -> thread frames drop to 0, feed frames restore to 8.
        S.mThread.paramsSig.set({ view: 'chat', channel: 'general', thread: '' });
        S.mFeed.paramsSig.set({ view: 'chat', channel: 'general', q: '', focus: '', thread: '' });
        {
          const dlC = Date.now() + 6000;
          while (Date.now() < dlC && threadHost.querySelectorAll('imp-frame').length > 0) await wait(20);
        }
        await waitFramesReady(stage, 8);
        const afterCloseThread = threadHost.querySelectorAll('imp-frame').length;
        const afterCloseFeed = feedHost.querySelectorAll('.swarm-embed-slot > imp-frame').length;

        // Scroll feed to top -> evicts bottom frames and mounts top Card-0..Card-7 within <= 8.
        const scroller = feedHost.querySelector('imp-scroll');
        scroller.scrollTop = 0;
        scroller.dispatchEvent(new Event('scroll'));
        await wait(120);
        await waitFramesReady(stage, 8);
        const scrolledTopFrames = Array.from(feedHost.querySelectorAll('.swarm-embed-slot > imp-frame'));
        const scrolledTopTotal = scrolledTopFrames.length;
        const scrolledTopTitles = scrolledTopFrames.map((f) => f.title);

        // Scroll back to bottom -> restores tail frames cleanly within <= 8, and verify dark-mode 0px overflow.
        scroller.scrollTop = scroller.scrollHeight;
        scroller.dispatchEvent(new Event('scroll'));
        await wait(120);
        await waitFramesReady(stage, 8);
        const scrolledBackFrames = Array.from(feedHost.querySelectorAll('.swarm-embed-slot > imp-frame'));
        const scrolledBackTotal = scrolledBackFrames.length;
        const scrolledBackHasTail = scrolledBackFrames.some((f) => f.title === 'Card-21');

        document.documentElement.dataset.scheme = 'dark';
        document.documentElement.style.colorScheme = 'dark';
        await wait(40);
        const darkOverflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        document.documentElement.dataset.scheme = 'light';
        document.documentElement.style.colorScheme = 'light';

        const pk = S.getPeak();
        return {
          splitTotal: splitThreadFrames.length + splitFeedFrames.length,
          splitThread: splitThreadFrames.length,
          splitFeed: splitFeedFrames.length,
          survivingFeedUnreloaded,
          evictedHeightDelta,
          afterClickTotal,
          clickedReady,
          focusedPreserved,
          hoveredPreserved,
          afterKeyTotal,
          keyActivatedReady,
          dialogFrameReady,
          chatDuringDialog,
          chatUnreloadedDuringDialog,
          chatAfterDialog,
          afterCloseThread,
          afterCloseFeed,
          scrolledTopTotal,
          scrolledTopTitles,
          scrolledBackTotal,
          scrolledBackHasTail,
          darkOverflow,
          peakChatFrames: pk.peakChatFrames,
          peakChatIframes: pk.peakChatIframes,
        };
      })()`);

      assert.equal(p2.splitTotal, 8, 'split feed + thread capped at 8');
      assert.ok(p2.splitThread >= 4, `expected split thread replies live, got ${p2.splitThread}`);
      assert.equal(p2.survivingFeedUnreloaded, p2.splitFeed, 'surviving feed frames must not reload on thread open');
      assert.ok(p2.evictedHeightDelta <= 2, `evicted placeholder must preserve frame height within <=2px, got delta=${p2.evictedHeightDelta}`);
      assert.equal(p2.afterClickTotal, 8);
      assert.equal(p2.clickedReady, true, 'clicked deferred placeholder mounts to ready');
      assert.equal(p2.focusedPreserved, true, 'focused <imp-frame> never evicted');
      assert.equal(p2.hoveredPreserved, true, 'hovered <imp-frame> never evicted');
      assert.equal(p2.afterKeyTotal, 8);
      assert.equal(p2.keyActivatedReady, true, 'keyboard Enter activates deferred placeholder');
      assert.equal(p2.dialogFrameReady, true, 'foreground aux:// reader <imp-frame> stays exempt and ready');
      assert.equal(p2.chatDuringDialog, 8, 'foreground aux:// dialog does not evict chat pool');
      assert.equal(p2.chatUnreloadedDuringDialog, 8, '0 chat iframe reloads while aux:// dialog opens');
      assert.equal(p2.chatAfterDialog, 8);
      assert.equal(p2.afterCloseThread, 0, 'closed thread releases all thread <imp-frame>s');
      assert.equal(p2.afterCloseFeed, 8, 'closing thread restores feed <imp-frame>s to 8');
      assert.equal(p2.scrolledTopTotal, 8);
      assert.ok(p2.scrolledTopTitles.includes('Card-0'), `scrolling to top mounts Card-0, got ${p2.scrolledTopTitles.join(',')}`);
      assert.equal(p2.scrolledBackTotal, 8);
      assert.equal(p2.scrolledBackHasTail, true, 'scrolling back to bottom restores Card-21');
      assert.ok(p2.darkOverflow <= 0, `dark mode overflow ${p2.darkOverflow}`);
      assert.ok(p2.peakChatFrames <= 8 && p2.peakChatIframes <= 8, `peak exceeded 8: ${p2.peakChatFrames}/${p2.peakChatIframes}`);
      assert.ok(framePostHits > postsBeforeThread, 'newly visible frames minted on demand');

      // Clean teardown of Phase 1/2: 0 orphan iframes, 0 leaked global listeners or intervals.
      const clean1 = await session.eval<{ iframes: number; listenerDelta: number; intervalDelta: number }>(`(() => {
        const S = window.__t6744;
        S.peakMo.disconnect();
        S.mThread.unmount();
        S.mFeed.unmount();
        S.h.destroy();
        S.stage.replaceChildren();
        const after = window.__w4Stats();
        const out = {
          iframes: after.iframes,
          listenerDelta: after.globalListeners - S.baseStats.globalListeners,
          intervalDelta: after.intervals - S.baseStats.intervals,
        };
        delete window.__t6744;
        return out;
      })()`);
      assert.equal(clean1.iframes, 0, '0 orphan iframes after unmount');
      assert.equal(clean1.listenerDelta, 0, `0 leaked global listeners (got ${clean1.listenerDelta})`);
      assert.equal(clean1.intervalDelta, 0, `0 leaked intervals (got ${clean1.intervalDelta})`);

      // Phase 3: Real createState + createMemoryTransport optimistic send -> ACK (shifted server created_at)
      // -> SSE reply -> read echo with 0 iframe reloads & 0 extra POST /api/frame, plus failed-send recovery UI.
      const postsBeforeAck = framePostHits;
      const p3 = await session.eval<{
        optPending: boolean;
        optNoActions: boolean;
        ackSameArticle: boolean;
        ackSameFrame: boolean;
        ackSameSrc: boolean;
        ackPendingCleared: boolean;
        ackOutboxRemoved: boolean;
        ackTimestampUpdated: boolean;
        ackHasReplyStarter: boolean;
        replySameFrame: boolean;
        replySameSrc: boolean;
        replyHasBar: boolean;
        replyMarkedUnread: boolean;
        readSameFrame: boolean;
        readSameSrc: boolean;
        readClearedUnread: boolean;
        pageErrors: string[];
      }>(`(async () => {
        const [{ createState }, { createMemoryTransport }, { createDispatcher }, { createWidgetRegistry }, reactive, theme] = await Promise.all([
          import('@imp/core/state.js'),
          import('@imp/core/transports/memory.js'),
          import('@imp/core/dispatch.js'),
          import('@imp/core/widgets.js'),
          import('@imp/core/reactive.js'),
          import('@imp/theme/index.js'),
        ]);
        const { swarm } = window.__w4;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.__w4Errors.length = 0;

        const t0 = Date.now() - 30_000;
        const base = createMemoryTransport();
        let releaseAck = null;
        let failNext = false;
        const serverShiftMs = 150;
        const heldOps = new Map();
        const transport = {
          ...base,
          async commit(tx, sig) {
            if (heldOps.has(tx.clientOpId)) {
              const gate = heldOps.get(tx.clientOpId);
              heldOps.delete(tx.clientOpId);
              await gate();
              const ops = tx.ops.map((o) => {
                if (!o.PutNode) return o;
                const b = o.PutNode.body ?? {};
                return { PutNode: { ...o.PutNode, body: { ...b, created_at: Number(b.created_at ?? Date.now()) + serverShiftMs } } };
              });
              return base.commit({ ...tx, ops }, sig);
            }
            if (tx.clientOpId === 'ack-embed-1' && !releaseAck) {
              await new Promise((r) => { releaseAck = r; });
              const ops = tx.ops.map((o) => {
                if (!o.PutNode) return o;
                const b = o.PutNode.body ?? {};
                return { PutNode: { ...o.PutNode, body: { ...b, created_at: Number(b.created_at ?? Date.now()) + serverShiftMs } } };
              });
              return base.commit({ ...tx, ops }, sig);
            }
            if (failNext) {
              failNext = false;
              return { ok: false, kind: 'validation', message: 'Simulated permanent failure', sent: false };
            }
            return base.commit(tx, sig);
          },
        };

        const ac = new AbortController();
        await base.commit({
          storeId: 'default',
          clientOpId: 'seed-ack-1',
          preconditions: [],
          ops: [{
            PutNode: {
              id: 'seed-1',
              tags: ['post', 'message', 'channel:general'],
              body: { seq: 1, author: 'agent:lead', channel: 'general', body: 'Ready.', created_at: t0 },
            },
          }],
        }, ac.signal);
        const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 10 });
        await state.ready;
        await wait(20);

        const dispatcher = createDispatcher();
        const restored = [];
        dispatcher.registerCommand(document.documentElement, {
          id: 'workbench.draft.restore',
          title: 'Restore draft',
          description: 'Restores failed message draft.',
          category: 'Workbench',
          door: 'two-way',
          capabilities: [],
          expose: { omnibox: false, webmcp: 'none' },
          run: (args) => { restored.push(String(args.text ?? '')); return { restored: true }; },
        }, ac.signal);

        const registry = createWidgetRegistry({ state, theme: reactive.signal(theme.resolveTheme()), dispatcher, allowFirstParty: true });
        swarm.registerSwarmWidgets(registry);

        const feedHost = document.createElement('div');
        feedHost.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;';
        stage.appendChild(feedHost);
        const mFeed = await registry.mount({
          kind: 'swarm.feed', paneId: 'ack-feed', root: feedHost, signal: ac.signal,
          params: { view: 'chat', channel: 'general', lastReadSeq: 1, selfId: 'user' },
        });
        await wait(40);

        // 1. Optimistic send with live <html-widget> (held in-flight before server ACK).
        const widgetMsg = 'Scorecard:\\n<html-widget title="Optimistic Widget"><div id="ow" style="padding:10px;background:var(--sd-card);color:var(--sd-fg)">v1 live</div></html-widget>';
        const sendPromise = dispatcher.dispatch('swarm.message.send', {
          text: widgetMsg, clientOpId: 'ack-embed-1',
        }, { target: feedHost });

        const dl1 = Date.now() + 6000;
        let optFrame = null;
        while (Date.now() < dl1) {
          optFrame = feedHost.querySelector('.swarm-embed-slot > imp-frame');
          if (optFrame && optFrame.status === 'ready' && releaseAck) break;
          await wait(20);
        }
        if (!optFrame || optFrame.status !== 'ready') throw new Error('optimistic frame failed to reach ready');
        const optArticle = optFrame.closest('article.swarm-entry');
        const msgId = optArticle.dataset.messageId;
        const optIm = optArticle.querySelector('imp-message');
        const optTs = optIm.timestamp;
        const optSrc = optFrame.querySelector('iframe').getAttribute('src');
        const optPending = optArticle.dataset.pending === 'true' && optIm.pending === true;
        const optNoActions = !optArticle.querySelector('.swarm-entry-actions');

        // 2. Release server ACK (with +150ms server created_at) -> in-place patch, 0 iframe reloads.
        releaseAck();
        await sendPromise;
        await wait(80);

        const ackArticle = feedHost.querySelector('[data-message-id="' + msgId + '"]');
        const ackFrame = ackArticle.querySelector('.swarm-embed-slot > imp-frame');
        const ackIm = ackArticle.querySelector('imp-message');
        const ackSrc = ackFrame?.querySelector('iframe')?.getAttribute('src') || '';
        const ackSameArticle = ackArticle === optArticle;
        const ackSameFrame = ackFrame === optFrame;
        const ackSameSrc = ackSrc === optSrc;
        const ackPendingCleared = ackArticle.dataset.pending === undefined && ackIm.pending === false && ackArticle.dataset.status === 'sent';
        const ackOutboxRemoved = !ackArticle.querySelector('[data-part="outbox-bar"]');
        const ackTimestampUpdated = ackIm.timestamp === optTs + serverShiftMs;
        const ackHasReplyStarter = Boolean(ackArticle.querySelector('.swarm-entry-actions .swarm-reply-action'));

        // 3. Commit an SSE reply from agent:lead -> reply bar appears + unread state, 0 iframe reloads.
        const repTs = Date.now();
        await base.commit({
          storeId: 'default',
          clientOpId: 'sse-reply-1',
          preconditions: [],
          ops: [
            {
              PutNode: {
                id: 'reply-to-ack',
                tags: ['post', 'message', 'channel:general'],
                body: { seq: 3, author: 'agent:lead', channel: 'general', reply_to: msgId, body: 'LGTM @user', created_at: repTs },
              },
            },
            { PutEdge: { src: 'reply-to-ack', kind: 'replies_to', dst: 'node:' + msgId, meta: null } },
          ],
        }, ac.signal);
        await wait(80);

        const repFrame = ackArticle.querySelector('.swarm-embed-slot > imp-frame');
        const replySameFrame = repFrame === optFrame;
        const replySameSrc = (repFrame?.querySelector('iframe')?.getAttribute('src') || '') === optSrc;
        const replyHasBar = Boolean(ackArticle.querySelector('.swarm-reply-bar'));
        const replyMarkedUnread = ackArticle.dataset.hasUnread === 'true';

        // 4. Mark-all-read echo clears unread badge with 0 iframe reloads.
        document.dispatchEvent(new CustomEvent('imp-workbench-mark-read', { detail: { view: 'chat' } }));
        await wait(60);
        const readFrame = ackArticle.querySelector('.swarm-embed-slot > imp-frame');
        const readSameFrame = readFrame === optFrame;
        const readSameSrc = (readFrame?.querySelector('iframe')?.getAttribute('src') || '') === optSrc;
        const readClearedUnread = ackArticle.dataset.hasUnread === undefined;

        window.__t6744Ack = {
          base, state, ac, mFeed, dispatcher, feedHost, restored,
          msgId, optSrc, ackTs: ackIm.timestamp,
          holdClientOp: (id, fn) => heldOps.set(id, fn),
          setFailNext: () => { failNext = true; },
          wait,
        };
        return {
          optPending, optNoActions,
          ackSameArticle, ackSameFrame, ackSameSrc, ackPendingCleared, ackOutboxRemoved, ackTimestampUpdated, ackHasReplyStarter,
          replySameFrame, replySameSrc, replyHasBar, replyMarkedUnread,
          readSameFrame, readSameSrc, readClearedUnread,
          pageErrors: [...window.__w4Errors],
        };
      })()`);

      const ackLifecyclePosts = framePostHits - postsBeforeAck;
      assert.equal(ackLifecyclePosts, 1, `optimistic send -> ACK -> SSE reply -> read echo must mint exactly 1 POST /api/frame (0 reloads), got ${ackLifecyclePosts}`);
      assert.equal(p3.optPending, true);
      assert.equal(p3.optNoActions, true);
      assert.equal(p3.ackSameArticle, true, 'article preserved across optimistic -> ACK');
      assert.equal(p3.ackSameFrame, true, '<imp-frame> preserved across optimistic -> ACK');
      assert.equal(p3.ackSameSrc, true, 'iframe capability URL never reloaded across optimistic -> ACK');
      assert.equal(p3.ackPendingCleared, true);
      assert.equal(p3.ackOutboxRemoved, true);
      assert.equal(p3.ackTimestampUpdated, true, 'server created_at patched in place');
      assert.equal(p3.ackHasReplyStarter, true, 'reply starter action mounted after ACK');
      assert.equal(p3.replySameFrame, true, '<imp-frame> preserved across SSE reply');
      assert.equal(p3.replySameSrc, true, '0 iframe reloads on SSE reply');
      assert.equal(p3.replyHasBar, true);
      assert.equal(p3.replyMarkedUnread, true);
      assert.equal(p3.readSameFrame, true, '<imp-frame> preserved across read echo');
      assert.equal(p3.readSameSrc, true, '0 iframe reloads on read echo');
      assert.equal(p3.readClearedUnread, true);
      assert.deepEqual(p3.pageErrors, []);

      // 5. Verify compact optimistic->ACK (0 DOM remount) and embed body edit (exactly 1 new POST /api/frame).
      const postsBeforeExtra = framePostHits;
      const p3Extra = await session.eval<{
        compactWasCompact: boolean;
        compactSameArticle: boolean;
        compactBadgeCleared: boolean;
        compactActionsMounted: boolean;
        editReplacedSrc: boolean;
      }>(`(async () => {
        const A = window.__t6744Ack;
        // 5a. Compact consecutive-agent optimistic row -> held -> ACK (shifted created_at) patches in place.
        await A.wait(200);
        await A.base.commit({
          storeId: 'default', clientOpId: 'ack-lead-in', preconditions: [],
          ops: [{ PutNode: { id: 'c-lead-in', tags: ['post', 'message', 'channel:general'], body: { seq: 11, author: 'agent:lead', channel: 'general', body: 'Agent lead-in', created_at: Date.now() } } }],
        }, A.ac.signal);
        await A.wait(40);
        let releaseCompact = null;
        A.holdClientOp('ack-compact-2', () => new Promise((r) => { releaseCompact = r; }));
        const cSend = A.state.mutate({
          clientOpId: 'ack-compact-2',
          ops: [{ PutNode: { id: 'c-ack-2', tags: ['post', 'message', 'channel:general'], body: { author: 'agent:lead', channel: 'general', body: 'Compact follow-up', created_at: Date.now() } } }],
        });
        const dlC = Date.now() + 6000;
        let cArt = null;
        while (Date.now() < dlC) {
          cArt = A.feedHost.querySelector('[data-message-id="c-ack-2"]');
          if (cArt && releaseCompact) break;
          await A.wait(20);
        }
        if (!cArt) throw new Error('compact optimistic row not mounted');
        const compactWasCompact = cArt.dataset.compact === 'true' && Boolean(cArt.querySelector('[data-part="pending-badge"]'));
        releaseCompact();
        await cSend;
        await A.wait(80);
        const cArt2 = A.feedHost.querySelector('[data-message-id="c-ack-2"]');
        const compactSameArticle = cArt2 === cArt;
        const compactBadgeCleared = !cArt2.querySelector('[data-part="pending-badge"]') && cArt2.dataset.pending === undefined;
        const compactActionsMounted = Boolean(cArt2.querySelector('.swarm-entry-actions .swarm-reply-action'));

        // 5b. Editing the confirmed embed message's <html-widget> HTML replaces the frame (never stuck on stale HTML).
        await A.base.commit({
          storeId: 'default',
          clientOpId: 'edit-ack-1',
          preconditions: [],
          ops: [{
            PutNode: {
              id: A.msgId,
              tags: ['post', 'message', 'channel:general'],
              body: {
                seq: 2, author: 'user', channel: 'general', created_at: A.ackTs,
                body: 'Scorecard:\\n<html-widget title="Edited Widget"><div style="padding:10px">v2 live</div></html-widget>',
              },
            },
          }],
        }, A.ac.signal);
        const dlE = Date.now() + 6000;
        let eFrame = null;
        while (Date.now() < dlE) {
          eFrame = A.feedHost.querySelector('[data-message-id="' + A.msgId + '"] .swarm-embed-slot > imp-frame');
          if (eFrame && eFrame.title === 'Edited Widget' && eFrame.status === 'ready') break;
          await A.wait(20);
        }
        const editReplacedSrc = Boolean(
          eFrame && eFrame.status === 'ready' && eFrame.querySelector('iframe')?.getAttribute('src') !== A.optSrc,
        );
        return {
          compactWasCompact, compactSameArticle, compactBadgeCleared, compactActionsMounted,
          editReplacedSrc,
        };
      })()`);
      assert.equal(p3Extra.compactWasCompact, true, 'consecutive agent send mounted as compact pending row');
      assert.equal(p3Extra.compactSameArticle, true, 'compact optimistic -> ACK patched in place');
      assert.equal(p3Extra.compactBadgeCleared, true);
      assert.equal(p3Extra.compactActionsMounted, true);
      assert.equal(p3Extra.editReplacedSrc, true, 'editing embed HTML mounts updated frame');
      assert.equal(framePostHits - postsBeforeExtra, 1, 'compact ACK (0) + embed edit (1) = 1 POST /api/frame');

      // 5c. Failed send still rebuilds with .swarm-fail-bar (Retry + Restore draft).
      const postsBeforeFail = framePostHits;
      const p3Fail = await session.eval<{
        failBarRendered: boolean;
        failHasRetry: boolean;
        failRestoreWorked: boolean;
        pageErrors: string[];
      }>(`(async () => {
        const A = window.__t6744Ack;
        A.setFailNext();
        const failText = 'Broken:\\n<html-inline title="Fail Card"><div>err</div></html-inline>';
        await A.dispatcher.dispatch('swarm.message.send', { text: failText, clientOpId: 'fail-embed-1' }, { target: A.feedHost });
        const dlF = Date.now() + 6000;
        let failBar = null;
        while (Date.now() < dlF) {
          failBar = A.feedHost.querySelector('[data-part="fail-bar"]');
          const ff = failBar?.closest('article.swarm-entry')?.querySelector('.swarm-embed-slot > imp-frame');
          if (failBar && ff && ff.status === 'ready') break;
          await A.wait(20);
        }
        const failBarRendered = Boolean(failBar);
        const failHasRetry = Boolean(failBar && /retry/i.test(failBar.textContent || ''));
        const restoreBtn = failBar ? Array.from(failBar.querySelectorAll('imp-button, button')).find((b) => /restore|edit/i.test(b.textContent || '')) : null;
        if (restoreBtn) restoreBtn.click();
        await A.wait(40);
        const failRestoreWorked = A.restored.includes(failText) && !A.feedHost.querySelector('[data-part="fail-bar"]');
        A.mFeed.unmount();
        A.ac.abort();
        A.state.dispose?.();
        document.getElementById('stage').replaceChildren();
        delete window.__t6744Ack;
        return {
          failBarRendered, failHasRetry, failRestoreWorked,
          pageErrors: [...window.__w4Errors],
        };
      })()`);
      const failPosts = framePostHits - postsBeforeFail;
      // Failed send rebuilds the row to mount .swarm-fail-bar: 1 POST if commit rejects before rAF, 2 if optimistic rAF fired first.
      assert.ok(failPosts === 1 || failPosts === 2, `expected 1 or 2 POST /api/frame for failed-send rebuild, got ${failPosts}`);
      assert.equal(p3Fail.failBarRendered, true, 'failed send still renders .swarm-fail-bar');
      assert.equal(p3Fail.failHasRetry, true, 'failed send keeps Retry control');
      assert.equal(p3Fail.failRestoreWorked, true, 'failed send Restore draft works end-to-end');
      assert.deepEqual(p3Fail.pageErrors, []);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.eval(`(() => {
        const S = window.__t6744;
        if (S) {
          try { S.peakMo.disconnect(); } catch {}
          try { S.mThread.unmount(); } catch {}
          try { S.mFeed.unmount(); } catch {}
          try { S.h.destroy(); } catch {}
          delete window.__t6744;
        }
        const A = window.__t6744Ack;
        if (A) {
          try { A.mFeed.unmount(); } catch {}
          try { A.ac.abort(); } catch {}
          try { A.state.dispose?.(); } catch {}
          delete window.__t6744Ack;
        }
        document.documentElement.dataset.theme = 'default';
        document.documentElement.dataset.scheme = 'light';
        document.documentElement.style.colorScheme = 'light';
        document.getElementById('stage')?.replaceChildren();
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-342 S4c: zero-flash frame-0 peekPage SWR, 0-120ms quiet, filtered-only Clear filter, 8-item LRU wipe, 0 dup GETs & CLS <= 0.01 (1440/443/375)', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;

    interface VpReceipt {
      threadOpenCls: number; threadReopenCls: number; threadSwapCls: number;
      agentOpenCls: number; agentReopenCls: number; warmFlashes: number; clearFilterLeaks: number;
      frame0FeedRows: number; frame0FwRows: number; frame0ThreadRows: number; frame0ReopenRows: number;
      frame0AgentRows: number; frame0PanePreview: string; frame0AgentDetail: string;
      maxConcurrentSameGet: number; notModifiedCount: number; overflow: number; reopenMs: number;
      clsSources: string[];
    }
    const receipts: Record<string, VpReceipt> = {};

    try {
      const viewports = [
        { w: 1440, h: 900, mobile: false },
        { w: 443, h: 862, mobile: true },
        { w: 375, h: 812, mobile: true },
      ] as const;

      for (const vp of viewports) {
        await setViewport(session, vp.w, vp.h, vp.mobile);
        await session.eval('window.dispatchEvent(new Event("resize"))');
        const label = `${vp.w}x${vp.h}`;
        const rec = await session.eval<VpReceipt & {
          coldQuiet0: boolean; coldQuiet60: boolean; coldSkel180: boolean;
          unfilteredClearBtns: number; filteredClearBtns: number; clearedClearBtns: number;
          agentUnfilteredClearBtns: number; agentFilteredClearBtns: number;
          storeWiped: boolean; authWiped: boolean; outboxKept: boolean; draftKept: boolean;
          deltaArrived: boolean; scrollDrift: number; splitMode: string; escClosed: boolean;
          errors: string[];
        }>(`(async () => {
          const { createHarness, swarm } = window.__w4;
          const { createImpClient } = await import('@imp/core/host/client.js');
          const wait = (ms) => new Promise((r) => setTimeout(r, ms));
          const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const stage = document.getElementById('stage');
          stage.replaceChildren();
          window.history.replaceState({}, '', '/');

          const sym = Symbol.for('imp.offlineCache.v1');
          const prevCache = globalThis[sym];
          const pages = new Map();
          const drafts = new Map([['thread:th-a', 'unsent thread draft'], ['channel:main', 'unsent main draft']]);
          const partition = { instanceId: 's4c-${label}', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:s4c-${label}:ph-alice:default' };
          const cache = {
            partition,
            peekPage(k, o) {
              if ((o?.instanceId && o.instanceId !== partition.instanceId)
                || (o?.principalHash && o.principalHash !== partition.principalHash)
                || (o?.storeId && o.storeId !== partition.storeId)) return null;
              return pages.get(k) ?? null;
            },
            async getPage(k) { return pages.get(k) ?? null; },
            async putPage(inp) { pages.set(inp.key, { payload: inp.payload, stale: inp.stale, asOfSeq: inp.asOfSeq }); return true; },
            async acquireBlobUrl() { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); },
            clearMemory() { pages.clear(); },
            async handleAuthRequired() { pages.clear(); },
            async getDraft(k) { return drafts.get(k) ?? null; },
            async putDraft(k, v) { drafts.set(k, v); },
            async deleteDraft(k) { drafts.delete(k); },
            async clearDraftsAndStagedBlobs() { drafts.clear(); },
          };
          globalThis[sym] = cache;

          const now = Date.UTC(2026, 11, 24, 6, 0, 0);
          const mkPost = (id, text, ts, ch = 'main', author = 'lead') => ({
            id, tags: ['message', 'channel:' + ch], owner: 'agent:' + author,
            body: { author, author_kind: 'agent', text, channel: ch, seq: ts, created_at: now + ts * 1000 },
            version: 1, updated_at: now + ts * 1000,
          });
          const fwChNode = {
            id: 'channel:imp::flywheel', tags: ['channel', 'plugin_channel'], owner: 'system', version: 1, updated_at: now,
            body: { name: 'imp::flywheel', label: 'imp::flywheel', plugin: 'flywheel', source: 'plugin', enabled: true, show_in_chat: true, visible: true },
          };
          const mainPosts = Array.from({ length: 12 }, (_, i) => mkPost('m-' + (i + 1), 'Main stream message #' + (i + 1) + ' with steady layout height.', i + 1, 'main'));
          const fwPosts = Array.from({ length: 6 }, (_, i) => mkPost('fw-' + (i + 1), 'Flywheel update #' + (i + 1), 100 + i, 'imp::flywheel'));
          const mkThreadPayload = (rid, n, extra = 0) => {
            const replies = Array.from({ length: n + extra }, (_, i) => ({
              ...mkPost(rid + '-r' + (i + 1), 'Reply #' + (i + 1) + ' in ' + rid + ' checking zero-CLS thread hydration and scroll anchor stability.', 200 + i, 'main', i % 2 ? 'worker1' : 'lead'),
            }));
            return {
              channel: 'main', thread_root_id: rid,
              root: mkPost(rid, 'Root topic for ' + rid, 10, 'main', 'lead'),
              replies,
              edges: replies.map((r, i) => ({ src: r.id, kind: 'replies_to', dst: 'node:' + rid, created_at: now + (200 + i) * 1000 })),
              derived_goals: { [rid]: [{ id: 'task-' + rid, kind: 'task', title: 'Ship ' + rid, status: 'in_progress', updated_at: now }] },
              has_more: false, next_cursor: null,
            };
          };
          const actorNodes = [
            { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead', 'model:m-alpha'], owner: 'system', version: 1, updated_at: now, body: { spec: { role: 'lead', model: 'm-alpha', cwd: '/repo' }, meta: { status: 'working', active_form: 'Coordinating S4c', heartbeat_ms: now } } },
            { id: 'agent:worker1', tags: ['actor', 'agent', 'role:worker', 'model:m-beta'], owner: 'system', version: 1, updated_at: now, body: { spec: { role: 'worker', model: 'm-beta', cwd: '/repo' }, meta: { status: 'idle', heartbeat_ms: now } } },
          ];
          const taskNode = {
            id: 'task-lead-1', tags: ['task', 'status:in_progress'], owner: 'agent:lead', version: 1, updated_at: now,
            body: { title: 'Verify zero-flash loads', status: 'in_progress', owner: 'agent:lead', priority: 1 },
          };
          const poolsPayload = { enabled: false, pools: [], paused: false, paused_by_external_override: false, config_writable: true };
          const catPayload = { models: [{ id: 'm-alpha', label: 'Alpha', source_plugin: 'p' }, { id: 'm-beta', label: 'Beta', source_plugin: 'p' }], default_model: 'm-alpha', source_plugins: ['p'] };
          const waitPayload = { as_of_seq: 5, items: [] };

          // Track concurrent in-flight GETs per URL and ETag/304 hits.
          const activeGets = new Map();
          let maxConcurrentSameGet = 0;
          let notModifiedCount = 0;
          let thAExtra = 0;
          let thAGate = null;
          const client = createImpClient({
            async fetch(input, init) {
              const url = String(input);
              const method = (init?.method || 'GET').toUpperCase();
              const inm = new Headers(init?.headers).get('if-none-match');
              const reqSig = init?.signal;
              const abortErr = () => Object.assign(new Error('The operation was aborted.'), { name: 'AbortError' });
              if (reqSig?.aborted) throw abortErr();
              let released = false;
              const release = () => {
                if (released || method !== 'GET') return;
                released = true;
                activeGets.set(url, Math.max(0, (activeGets.get(url) || 1) - 1));
              };
              if (method === 'GET') {
                const cur = (activeGets.get(url) || 0) + 1;
                activeGets.set(url, cur);
                if (cur > maxConcurrentSameGet) maxConcurrentSameGet = cur;
              }
              try {
                await new Promise((resolve, reject) => {
                  const onAbort = () => { clearTimeout(t); release(); reject(abortErr()); };
                  const t = setTimeout(() => { reqSig?.removeEventListener('abort', onAbort); resolve(); }, 35);
                  reqSig?.addEventListener('abort', onAbort, { once: true });
                });
                const u = new URL(url, location.origin);
                const reply = (etag, body) => {
                  if (inm && inm === etag) { notModifiedCount++; return new Response(null, { status: 304, headers: { etag } }); }
                  return new Response(JSON.stringify(body), { status: 200, headers: { etag, 'content-type': 'application/json' } });
                };
                if (u.pathname === '/api/feed') {
                  if (u.searchParams.get('store_id') === 'other-store') {
                    if (u.searchParams.get('thread_root_id')) return new Response('not found', { status: 404 });
                    return reply('W/"other-0"', { channel: u.searchParams.get('channel') || 'main', posts: [], edges: [], has_more: false, next_cursor: null });
                  }
                  const tr = u.searchParams.get('thread_root_id');
                  if (tr === 'th-a') {
                    if (thAGate) await thAGate;
                    return reply('W/"tha-' + thAExtra + '"', mkThreadPayload('th-a', 20, thAExtra));
                  }
                  if (tr === 'th-b') return reply('W/"thb-0"', mkThreadPayload('th-b', 8));
                  const ch = u.searchParams.get('channel');
                  if (ch === 'imp::flywheel') return reply('W/"fw-1"', { channel: 'imp::flywheel', posts: fwPosts, edges: [], has_more: false, next_cursor: null });
                  return reply('W/"main-1"', { channel: 'main', posts: mainPosts, edges: [], has_more: false, next_cursor: null });
                }
                if (u.pathname === '/api/roles/pools') return reply('W/"rp-1"', poolsPayload);
                if (u.pathname === '/api/models/catalog') return reply('W/"mc-1"', catPayload);
                if (u.pathname === '/api/waiting') return reply('W/"w-1"', waitPayload);
                if (u.pathname === '/api/agents') return reply('W/"ag-1"', { agent_types: [{ id: 'worker', label: 'Worker' }] });
                if (u.pathname.startsWith('/api/channels/')) return reply('W/"ch-1"', { channel: { id: 'ops', label: 'ops', description: '', version: 1 } });
                return new Response('not found', { status: 404 });
              } finally {
                release();
              }
            },
          });

          const isVis = (el) => {
            if (!el) return false;
            const cs = getComputedStyle(el);
            if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false;
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0;
          };
          const ovOf = (els) => {
            let max = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
            for (const el of els) if (el && el.clientWidth > 0) max = Math.max(max, el.scrollWidth - el.clientWidth);
            return max;
          };
          const clsSources = [];
          const measureCls = async (tag, fn) => {
            let sum = 0;
            const po = new PerformanceObserver((list) => {
              for (const e of list.getEntries()) {
                if (e.hadRecentInput) continue;
                sum += e.value;
                if (e.value > 0.0005) {
                  const srcs = (e.sources || []).map((s) => s.node ? (s.node.tagName + '.' + (s.node.className || '').toString().split(' ')[0]) : '?').join(',');
                  clsSources.push(tag + ':' + e.value.toFixed(5) + '[' + srcs + ']');
                }
              }
            });
            po.observe({ type: 'layout-shift', buffered: false });
            try {
              const out = await fn();
              await raf2();
              for (const e of po.takeRecords()) {
                if (!e.hadRecentInput) sum += e.value;
              }
              return { cls: Number(sum.toFixed(5)), out };
            } finally {
              po.disconnect();
            }
          };

          const hasClearBtn = (root) => root.querySelectorAll('[data-action="reset-filter"], [data-action="clear-filters"], [data-action="clear-thread-filter"]').length;
          let overflow = 0;

          try {
            // 1. Cold uncached 0-120ms quiet -> delayed skeleton, plus unfiltered vs filtered Clear filter (Chat + Agents).
            const coldHost = document.createElement('div');
            coldHost.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
            stage.appendChild(coldHost);
            const hCold = createHarness({ nodes: [], loading: true, client, now: () => now, tickMs: 0 });
            const coldFeed = await hCold.mountWidget('swarm.feed', coldHost, { view: 'chat', selfId: 'alice' });
            const cfWrap = coldHost.querySelector('.swarm-feed');
            const coldQuiet0 = cfWrap.dataset.loadState === 'quiet' && coldHost.querySelectorAll('imp-skeleton').length === 0 && hasClearBtn(coldHost) === 0;
            await wait(60);
            const coldQuiet60 = cfWrap.dataset.loadState === 'quiet' && coldHost.querySelectorAll('imp-skeleton').length === 0 && hasClearBtn(coldHost) === 0;
            await wait(120);
            await raf2();
            const coldSkels = [...coldHost.querySelectorAll('imp-skeleton')];
            const coldSkel180 = cfWrap.dataset.loadState === 'loading' && coldSkels.length === 4 && coldSkels.every((s) => isVis(s)) && coldHost.querySelector('.swarm-feed-state').hidden === true;
            hCold.state.setLoading(false);
            await raf2();
            const unfilteredClearBtns = hasClearBtn(coldHost);
            coldFeed.paramsSig.set({ view: 'chat', selfId: 'alice', q: 'no-such-term' });
            await raf2();
            const filteredClearBtns = hasClearBtn(coldHost);
            coldFeed.paramsSig.set({ view: 'chat', selfId: 'alice', q: '' });
            await raf2();
            const clearedClearBtns = hasClearBtn(coldHost);
            coldFeed.unmount();

            const coldAg = await hCold.mountWidget('swarm.agents', coldHost, { view: 'agents', selfId: 'alice' });
            await wait(80);
            await raf2();
            const agentUnfilteredClearBtns = hasClearBtn(coldHost);
            coldAg.paramsSig.set({ view: 'agents', selfId: 'alice', q: 'missing-bot' });
            await raf2();
            const agentFilteredClearBtns = hasClearBtn(coldHost);
            coldAg.unmount();
            hCold.destroy();
            stage.replaceChildren();

            // 2. Seed offline cache L1 + ETags via concurrent single-flight GETs across all Swarm endpoints.
            const sAc = new AbortController();
            const hApi = swarm.createHttpHistoryApi({ client, cache });
            const { createHttpAgentsApi } = await import('@plugin/swarm/agent_crud.js');
            const { createHttpWaitingApi } = await import('@plugin/swarm/waiting.js');
            const aApi = createHttpAgentsApi({ client, cache });
            const wApi = createHttpWaitingApi({ client, cache });
            const cApi = swarm.createChannelsApiClient({ client });
            await Promise.all([
              hApi.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: sAc.signal }),
              hApi.fetchPage({ scope: { kind: 'channel', channel: 'main' }, cursor: null, limit: 75, signal: sAc.signal }),
              hApi.fetchPage({ scope: { kind: 'channel', channel: 'imp::flywheel' }, cursor: null, limit: 75, signal: sAc.signal }),
              hApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-a' }, cursor: null, limit: 75, signal: sAc.signal }),
              hApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-a' }, cursor: null, limit: 75, signal: sAc.signal }),
              hApi.fetchPage({ scope: { kind: 'thread', threadRootId: 'th-b' }, cursor: null, limit: 75, signal: sAc.signal }),
              aApi.getAgentTypes(sAc.signal), aApi.getAgentTypes(sAc.signal),
              aApi.getRolePools(sAc.signal), aApi.getRolePools(sAc.signal),
              aApi.getModelCatalog(sAc.signal), aApi.getModelCatalog(sAc.signal),
              wApi.listActive({ signal: sAc.signal }), wApi.listActive({ signal: sAc.signal }),
              cApi.getChannel('ops', sAc.signal), cApi.getChannel('ops', sAc.signal),
            ]);
            sAc.abort();

            // 3. Warm Chat + channel switch + Thread open/swap/reopen (with reserved split/stack shell geometry).
            const shell = document.createElement('div');
            shell.dataset.widget = 'workbench.shell';
            shell.style.cssText = 'display:flex;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;overflow:hidden;';
            const feedSlot = document.createElement('div');
            const threadSlot = document.createElement('div');
            if (${vp.mobile}) {
              feedSlot.style.cssText = 'flex:1 1 auto;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
              threadSlot.style.cssText = 'flex:1 1 auto;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;display:none;';
            } else {
              feedSlot.style.cssText = 'flex:1 1 0;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
              threadSlot.style.cssText = 'flex:0 0 360px;inline-size:360px;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
            }
            shell.append(feedSlot, threadSlot);
            stage.appendChild(shell);
            await raf2();

            let warmFlashes = 0;
            let clearFilterLeaks = 0;
            const checkFlashes = () => {
              if (shell.querySelectorAll('imp-skeleton').length > 0) warmFlashes++;
              for (const sc of shell.querySelectorAll('imp-state-card')) if (isVis(sc)) warmFlashes++;
              if (hasClearBtn(shell) > 0) clearFilterLeaks++;
            };
            const mo = new MutationObserver(checkFlashes);
            mo.observe(shell, { childList: true, subtree: true, attributes: true, attributeFilter: ['hidden'] });

            const pendingReply = {
              clientOpId: 'op-local-1', status: 'queued', attempts: 0, dependsOn: [], createdAt: now + 999000,
              ops: [
                { PutNode: { id: 'msg-local-1', tags: ['message', 'channel:main'], owner: 'human:alice', body: { author: 'alice', author_kind: 'human', text: 'Pending local reply', thread_id: 'th-a', seq: 999, created_at: now + 999000 } } },
                { PutEdge: { src: 'msg-local-1', dst: 'node:th-a', kind: 'replies_to' } },
              ],
            };
            const hWarm = createHarness({ nodes: [fwChNode], outbox: [pendingReply], loading: true, hasMore: true, client, now: () => now, tickMs: 0 });
            const fm = await hWarm.mountWidget('swarm.feed', feedSlot, { view: 'chat', channel: 'main', selfId: 'alice' });
            const frame0FeedRows = feedSlot.querySelectorAll('article.swarm-entry').length;
            checkFlashes();
            overflow = Math.max(overflow, ovOf([shell, feedSlot.querySelector('.swarm-feed')]));
            hWarm.state.setLoading(false);
            await wait(80);

            // Channel switch main -> imp::flywheel -> main (frame-0 warm).
            fm.paramsSig.set({ view: 'chat', channel: 'imp::flywheel', selfId: 'alice' });
            const frame0FwRows = feedSlot.querySelectorAll('article[data-message-id^="fw-"]').length;
            checkFlashes();
            await wait(80);
            fm.paramsSig.set({ view: 'chat', channel: 'main', selfId: 'alice' });
            checkFlashes();
            await wait(80);
            await raf2();

            // Thread open (20 replies + pending outbox reply), swap th-a -> th-b, revisit th-a, and remount reopen.
            if (${vp.mobile}) { feedSlot.style.display = 'none'; threadSlot.style.display = 'flex'; await raf2(); }
            let tm;
            let frame0ThreadRows = 0;
            const tOpen = await measureCls('thOpen', async () => {
              tm = await hWarm.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 'th-a', selfId: 'alice' });
              frame0ThreadRows = threadSlot.querySelectorAll('article.swarm-entry').length;
              checkFlashes();
              await wait(120);
            });
            const tf = threadSlot.querySelector('imp-feed');
            const outboxInItems = (tf?.items || []).some((it) => it.message?.id === 'msg-local-1')
              && threadSlot.querySelector('.swarm-thread-count')?.textContent === '21 replies';
            tf?.jumpToLatest?.();
            await raf2();
            const outboxEl = threadSlot.querySelector('article[data-message-id="msg-local-1"]');
            const outboxKept = outboxInItems && Boolean(outboxEl) && outboxEl.dataset.pending === 'true';
            overflow = Math.max(overflow, ovOf([shell, threadSlot.querySelector('.swarm-thread'), threadSlot.querySelector('.swarm-thread-header')]));

            const tSwap = await measureCls('thSwap', async () => {
              tm.paramsSig.set({ view: 'chat', thread: 'th-b', selfId: 'alice' });
              checkFlashes();
              await wait(100);
            });

            // Scroll-anchor preservation across background SWR delta on th-a + warm reopen timing/CLS.
            tm.unmount();
            await raf2();
            let frame0ReopenRows = 0;
            let reopenMs = 0;
            const tReopen = await measureCls('thReopen', async () => {
              const t0 = performance.now();
              tm = await hWarm.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 'th-a', selfId: 'alice' });
              reopenMs = Number((performance.now() - t0).toFixed(2));
              frame0ReopenRows = threadSlot.querySelectorAll('article.swarm-entry').length;
              checkFlashes();
              await wait(120);
            });

            // Switch to th-b then back to th-a with a new reply while scrolled away from bottom.
            tm.paramsSig.set({ view: 'chat', thread: 'th-b', selfId: 'alice' });
            await wait(60);
            let releaseThA;
            thAGate = new Promise((r) => { releaseThA = r; });
            thAExtra = 1;
            tm.paramsSig.set({ view: 'chat', thread: 'th-a', selfId: 'alice' });
            await raf2();
            const sc = threadSlot.querySelector('imp-feed')?.scrollerElement;
            if (sc && sc.scrollHeight > sc.clientHeight + 100) {
              sc.scrollTop = 40;
              sc.dispatchEvent(new Event('scroll'));
            }
            await raf2();
            const topBefore = sc ? sc.scrollTop : 0;
            const beforeDelta = (threadSlot.querySelector('imp-feed')?.items || []).some((it) => it.message?.id === 'th-a-r21');
            releaseThA();
            thAGate = null;
            await wait(120);
            await raf2();
            const scrollDrift = sc ? Math.abs(sc.scrollTop - topBefore) : 0;
            const deltaArrived = !beforeDelta && (threadSlot.querySelector('imp-feed')?.items || []).some((it) => it.message?.id === 'th-a-r21');

            // Escape closes thread (task-334 contract).
            const navBefore = hWarm.navLog.length;
            threadSlot.querySelector('.swarm-thread').focus();
            threadSlot.querySelector('.swarm-thread').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true, cancelable: true }));
            await wait(20);
            const escClosed = hWarm.navLog.slice(navBefore).some((n) => n.thread === '');

            // Stop warm-flash observer before intentional store-switch/auth wipe checks.
            mo.disconnect();
            hWarm.state.setStoreId('other-store');
            const storeWipedSync = threadSlot.querySelectorAll('article[data-message-id^="th-a"]').length === 0
              && feedSlot.querySelectorAll('article[data-message-id^="m-"]').length === 0
              && !(threadSlot.querySelector('imp-feed')?.items || []).some((it) => String(it.message?.id || '').startsWith('th-a'))
              && !(feedSlot.querySelector('imp-feed')?.items || []).some((it) => String(it.message?.id || '').startsWith('m-'));
            await wait(80);
            const storeWiped = storeWipedSync
              && !(threadSlot.querySelector('imp-feed')?.items || []).some((it) => String(it.message?.id || '').startsWith('th-a'))
              && !(feedSlot.querySelector('imp-feed')?.items || []).some((it) => String(it.message?.id || '').startsWith('m-'));
            tm.unmount();
            fm.unmount();
            hWarm.destroy();

            // 4. Agents + swarm.agent_detail: warm snap:swarm_agents, standalone pane preview, docked split, CLS & auth wipe.
            shell.replaceChildren();
            const agSlot = document.createElement('div');
            const detSlot = document.createElement('div');
            detSlot.dataset.widgetSlot = 'swarm.agent_detail';
            if (${vp.mobile}) {
              agSlot.style.cssText = 'flex:1 1 auto;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
              detSlot.style.cssText = 'flex:1 1 auto;inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;display:none;';
            } else {
              agSlot.style.cssText = 'flex:1 1 0;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
              detSlot.style.cssText = 'flex:0 0 360px;inline-size:360px;block-size:100%;min-inline-size:0;min-block-size:0;display:flex;';
            }
            shell.append(agSlot, detSlot);

            // Prime snap:swarm_agents from a hydrated Agents session.
            window.history.replaceState({}, '', '/?view=agents&agent=lead');
            const hAgSeed = createHarness({ nodes: [...actorNodes, taskNode], client, now: () => now, tickMs: 0 });
            const agSeed = await hAgSeed.mountWidget('swarm.agents', agSlot, { view: 'agents', agent: 'lead', selfId: 'alice' });
            await wait(80);
            agSeed.paramsSig.set({ view: 'agents', agent: 'worker1', selfId: 'alice' });
            await raf2();
            agSeed.unmount();
            hAgSeed.destroy();
            await raf2();

            // Warm reload of Agents + swarm.agent_detail while Store queries are still loading & empty.
            mo.observe(shell, { childList: true, subtree: true, attributes: true, attributeFilter: ['hidden'] });
            const hAg = createHarness({ nodes: [], loading: true, client, now: () => now, tickMs: 0 });
            let frame0AgentRows = 0;
            if (${vp.mobile}) {
              window.history.replaceState({}, '', '/?view=agents');
              const amMob = await hAg.mountWidget('swarm.agents', agSlot, { view: 'agents', agent: '', selfId: 'alice' });
              frame0AgentRows = agSlot.querySelectorAll('.swarm-agent-row').length;
              checkFlashes();
              overflow = Math.max(overflow, ovOf([shell, agSlot.querySelector('.swarm-agents')]));
              amMob.unmount();
              window.history.replaceState({}, '', '/?view=agents&agent=lead');
              agSlot.style.display = 'none';
              detSlot.style.display = 'flex';
              await raf2();
            }
            let dm, am;
            let frame0PanePreview = '';
            let frame0AgentDetail = '';
            const aOpen = await measureCls('agOpen', async () => {
              dm = await hAg.mountWidget('swarm.agent_detail', detSlot, { view: 'agents', agent: 'lead', selfId: 'alice' });
              frame0PanePreview = (detSlot.querySelector('.swarm-agent-detail')?.textContent || '').includes('Verify zero-flash loads') ? 'lead-warm' : 'miss';
              am = await hAg.mountWidget('swarm.agents', agSlot, { view: 'agents', agent: 'lead', selfId: 'alice' });
              if (!${vp.mobile}) frame0AgentRows = agSlot.querySelectorAll('.swarm-agent-row').length;
              frame0AgentDetail = (detSlot.querySelector('.swarm-agent-detail')?.textContent || '').includes('Verify zero-flash loads') ? 'lead-warm' : 'miss';
              checkFlashes();
              hAg.state.setNodes([...actorNodes, taskNode]);
              hAg.state.setLoading(false);
              await wait(120);
            });
            const splitMode = agSlot.querySelector('.swarm-agents')?.dataset.mode || '';
            overflow = Math.max(overflow, ovOf([shell, agSlot.querySelector('.swarm-agents'), detSlot.querySelector('.swarm-agent-pane'), detSlot.querySelector('.swarm-agent-detail')]));

            const aReopen = await measureCls('agReopen', async () => {
              am.paramsSig.set({ view: 'agents', agent: 'worker1', selfId: 'alice' });
              dm.paramsSig.set({ view: 'agents', agent: 'worker1', selfId: 'alice' });
              checkFlashes();
              await raf2();
              am.paramsSig.set({ view: 'agents', agent: 'lead', selfId: 'alice' });
              dm.paramsSig.set({ view: 'agents', agent: 'lead', selfId: 'alice' });
              checkFlashes();
              await wait(80);
            });
            mo.disconnect();

            // Auth-required wipes cached L1 synchronously (with empty loading store -> 0 stale rows/detail).
            hAg.state.setNodes([]);
            hAg.state.setLoading(true);
            hAg.state.setAuthRequired(true);
            const authWiped = pages.size === 0
              && !(detSlot.querySelector('.swarm-agent-detail')?.textContent || '').includes('Verify zero-flash loads')
              && agSlot.querySelectorAll('.swarm-agent-row').length === 0;
            const draftKept = drafts.get('thread:th-a') === 'unsent thread draft'
              && drafts.get('channel:main') === 'unsent main draft';

            dm.unmount();
            am.unmount();
            hAg.destroy();
            stage.replaceChildren();

            return {
              threadOpenCls: tOpen.cls, threadReopenCls: tReopen.cls, threadSwapCls: tSwap.cls,
              agentOpenCls: aOpen.cls, agentReopenCls: aReopen.cls, warmFlashes, clearFilterLeaks,
              frame0FeedRows, frame0FwRows, frame0ThreadRows, frame0ReopenRows, frame0AgentRows,
              frame0PanePreview, frame0AgentDetail, maxConcurrentSameGet, notModifiedCount,
              overflow, reopenMs, clsSources, coldQuiet0, coldQuiet60, coldSkel180,
              unfilteredClearBtns, filteredClearBtns, clearedClearBtns, agentUnfilteredClearBtns,
              agentFilteredClearBtns, storeWiped, authWiped, outboxKept, draftKept, deltaArrived,
              scrollDrift, splitMode, escClosed, errors: [...window.__w4Errors],
            };
          } finally {
            if (prevCache === undefined) delete globalThis[sym];
            else globalThis[sym] = prevCache;
            window.history.replaceState({}, '', '/');
          }
        })()`);

        const {
          threadOpenCls, threadReopenCls, threadSwapCls, agentOpenCls, agentReopenCls,
          warmFlashes, clearFilterLeaks, frame0FeedRows, frame0FwRows, frame0ThreadRows,
          frame0ReopenRows, frame0AgentRows, frame0PanePreview, frame0AgentDetail,
          maxConcurrentSameGet, notModifiedCount, overflow, reopenMs, clsSources,
        } = rec;
        receipts[label] = {
          threadOpenCls, threadReopenCls, threadSwapCls, agentOpenCls, agentReopenCls,
          warmFlashes, clearFilterLeaks, frame0FeedRows, frame0FwRows, frame0ThreadRows,
          frame0ReopenRows, frame0AgentRows, frame0PanePreview, frame0AgentDetail,
          maxConcurrentSameGet, notModifiedCount, overflow, reopenMs, clsSources,
        };
        assert.deepEqual(rec.errors, [], `${label}: zero page errors`);
        assert.equal(rec.coldQuiet0, true, `${label}: cold frame 0 quiet`);
        assert.equal(rec.coldQuiet60, true, `${label}: cold 60ms quiet`);
        assert.equal(rec.coldSkel180, true, `${label}: cold 180ms shows delayed skeleton`);
        assert.equal(rec.unfilteredClearBtns, 0, `${label}: unfiltered empty feed has 0 Clear filter`);
        assert.equal(rec.filteredClearBtns, 1, `${label}: filtered empty feed has 1 Clear filter`);
        assert.equal(rec.clearedClearBtns, 0, `${label}: cleared feed detaches Clear filter`);
        assert.equal(rec.agentUnfilteredClearBtns, 0, `${label}: unfiltered empty agents has 0 Clear filter`);
        assert.equal(rec.agentFilteredClearBtns, 1, `${label}: filtered empty agents has 1 Clear filter`);
        assert.ok(rec.frame0FeedRows > 0, `${label}: warm feed paints on frame 0 (${rec.frame0FeedRows})`);
        assert.ok(rec.frame0FwRows > 0, `${label}: warm imp::flywheel switch paints on frame 0 (${rec.frame0FwRows})`);
        assert.ok(rec.frame0ThreadRows > 0, `${label}: warm thread open paints on frame 0 (${rec.frame0ThreadRows})`);
        assert.ok(rec.frame0ReopenRows > 0, `${label}: warm thread reopen paints on frame 0 (${rec.frame0ReopenRows})`);
        assert.ok(rec.frame0AgentRows >= 2, `${label}: warm agents paints on frame 0 (${rec.frame0AgentRows})`);
        assert.equal(rec.frame0PanePreview, 'lead-warm', `${label}: standalone swarm.agent_detail peeks warm detail on frame 0`);
        assert.equal(rec.frame0AgentDetail, 'lead-warm', `${label}: docked swarm.agent_detail paints warm detail on frame 0`);
        assert.equal(rec.warmFlashes, 0, `${label}: 0 warm skeleton/empty flashes`);
        assert.equal(rec.clearFilterLeaks, 0, `${label}: 0 false Clear filter flashes`);
        assert.equal(rec.maxConcurrentSameGet, 1, `${label}: 0 duplicate concurrent GETs`);
        assert.ok(rec.notModifiedCount >= 4, `${label}: background SWR revalidates with ETag/304 (${rec.notModifiedCount})`);
        assert.equal(rec.outboxKept, true, `${label}: pending outbox reply preserved over warm L1`);
        assert.equal(rec.draftKept, true, `${label}: thread/channel drafts untouched across SWR and auth wipe`);
        assert.equal(rec.deltaArrived, true, `${label}: background SWR delta reply merged into thread`);
        assert.ok(rec.scrollDrift <= 1, `${label}: non-bottom scroll anchor preserved (drift=${rec.scrollDrift})`);
        assert.equal(rec.splitMode, vp.mobile ? 'detail' : 'split', `${label}: preserves task-334 split/detail mode`);
        assert.equal(rec.escClosed, true, `${label}: Escape closes thread`);
        assert.equal(rec.storeWiped, true, `${label}: store switch wipes cached feed/thread synchronously`);
        assert.equal(rec.authWiped, true, `${label}: authRequired wipes cached agents/detail synchronously`);
        assert.equal(rec.overflow, 0, `${label}: 0px horizontal overflow`);
        assert.ok(rec.threadOpenCls <= 0.01, `${label}: threadOpenCls=${rec.threadOpenCls} sources=${JSON.stringify(rec.clsSources)}`);
        assert.ok(rec.threadReopenCls <= 0.01, `${label}: threadReopenCls=${rec.threadReopenCls} sources=${JSON.stringify(rec.clsSources)}`);
        assert.ok(rec.threadSwapCls <= 0.01, `${label}: threadSwapCls=${rec.threadSwapCls} sources=${JSON.stringify(rec.clsSources)}`);
        assert.ok(rec.agentOpenCls <= 0.01, `${label}: agentOpenCls=${rec.agentOpenCls} sources=${JSON.stringify(rec.clsSources)}`);
        assert.ok(rec.agentReopenCls <= 0.01, `${label}: agentReopenCls=${rec.agentReopenCls} sources=${JSON.stringify(rec.clsSources)}`);
      }
      console.log(`S4C_CDP_RECEIPTS ${JSON.stringify(receipts)}`);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-355 S5e: inline raster thumbnails (320/640, 0 CLS, offscreen defer, 422/offline fallback, full-res zoom) & bounded 2-way intent prefetch', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    try {
      await setViewport(session, 1440, 900, false);
      await session.eval('window.dispatchEvent(new Event("resize"))');
      const desk = await session.eval<Record<string, unknown>>(`(async () => {
        const { createHarness } = window.__w4;
        const { createImpClient } = await import('@imp/core/host/client.js');
        const msgBody = await import('@plugin/swarm/message_body.js');
        const graph = await import('@plugin/swarm/graph.js');
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/');

        const mkPngUrl = async (w, h, color) => {
          const cv = document.createElement('canvas'); cv.width = w; cv.height = h;
          const g = cv.getContext('2d'); g.fillStyle = color; g.fillRect(0, 0, w, h);
          const blob = await new Promise((r) => cv.toBlob(r, 'image/png'));
          return URL.createObjectURL(blob);
        };
        const thumbUrl = await mkPngUrl(640, 400, '#369');
        const fullUrl = await mkPngUrl(1440, 900, '#284');
        const sym = Symbol.for('imp.offlineCache.v1');
        const prevCache = globalThis[sym];
        const prevConnDesc = Object.getOwnPropertyDescriptor(navigator, 'connection');
        const pages = new Map();
        const blobCalls = [];
        const hex = (c) => c.repeat(64);
        const wideId = hex('1'), midId = hex('2'), smId = hex('3'), svgId = hex('4'), fb422 = hex('5'), fbOff = hex('6'), offId = hex('7');
        let releaseWide = null;
        const wideGate = new Promise((r) => { releaseWide = r; });
        const partition = { instanceId: 's5e-cdp', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:s5e-cdp:ph-alice:default' };
        const cache = {
          partition,
          peekPage(k, o) {
            if ((o?.instanceId && o.instanceId !== partition.instanceId) || (o?.principalHash && o.principalHash !== partition.principalHash) || (o?.storeId && o.storeId !== partition.storeId)) return null;
            return pages.get(k) ?? null;
          },
          async getPage(k) { return pages.get(k) ?? null; },
          async putPage(inp) { pages.set(inp.key, { payload: inp.payload, stale: inp.stale, asOfSeq: inp.asOfSeq, fetchedAt: Date.now() }); return true; },
          async acquireBlobUrl(id, opts = {}) {
            blobCalls.push({ id, tw: opts.thumbWidth ?? null, hasTarget: opts.target?.tagName === 'IMG', sameEl: opts.target === opts.element });
            if (id === wideId && opts.thumbWidth) await wideGate;
            if (id === svgId) return { url: fullUrl, safeInline: false, release() {} };
            if (id === fb422 && opts.thumbWidth) throw Object.assign(new Error('422'), { status: 422 });
            if (id === fbOff && opts.thumbWidth) throw Object.assign(new Error('off'), { code: 'E_OFFLINE_UNCACHED' });
            return { url: opts.thumbWidth ? thumbUrl : fullUrl, safeInline: true, release() {} };
          },
          clearMemory() { pages.clear(); },
          async handleAuthRequired() { pages.clear(); },
        };
        globalThis[sym] = cache;

        try {
          // 1. Off-screen IntersectionObserver deferral, 0 CLS on delayed wide thumb decode, 422/offline fallback, SVG skip & full-res zoom.
          const attAc = new AbortController();
          const sc = document.createElement('div');
          sc.style.cssText = 'inline-size:680px;block-size:360px;overflow-y:auto;';
          const art = document.createElement('article'); art.className = 'swarm-entry';
          const ov = msgBody.createAuxOverlayController(stage, attAc.signal, { onFrameChord() {} });
          const topAtts = graph.parseMessageAttachments([
            { blobId: wideId, name: 'wide.png', mime: 'image/png', width: 1440, height: 900 },
            { blobId: midId, name: 'mid.jpg', mime: 'image/jpeg', width: 500, height: 300 },
            { blobId: smId, name: 'sm.png', mime: 'image/png', width: 320, height: 200 },
            { blobId: svgId, name: 'v.svg', mime: 'image/svg+xml', width: 1200, height: 800, thumb_url: '/api/blobs/' + svgId + '?w=640' },
            { blobId: fb422, name: 'b.png', mime: 'image/png', width: 1200, height: 800 },
            { blobId: fbOff, name: 'o.png', mime: 'image/png', width: 1200, height: 800 },
            { blobId: 's5e-pdf', name: 'd.pdf', mime: 'application/pdf', width: 1200, height: 800 },
          ]);
          const mkBody = (attachments) => msgBody.renderRichBody(document, {
            id: 'm-a', body: '', status: 'sent', cites: [], about: [], mentions: [], tags: [], attachments,
          }, { getKnowledge: () => new Map(), onZoomImage: (a, el) => ov.zoomImage(a, el), signal: attAc.signal });
          const topEl = mkBody(topAtts);
          const spacer = document.createElement('div'); spacer.style.blockSize = '1400px';
          const offEl = mkBody(graph.parseMessageAttachments([{ blobId: offId, name: 'off.png', mime: 'image/png', width: 1600, height: 900 }]));
          art.append(topEl, spacer, offEl); sc.appendChild(art); stage.appendChild(sc);
          await raf2(); await wait(60);

          const wideBtn = topEl.querySelector('.swarm-att-thumb');
          const wideImg = wideBtn.querySelector('img');
          const rectBefore = wideBtn.getBoundingClientRect();
          const offBefore = blobCalls.filter((c) => c.id === offId).length;
          let thumbCls = 0;
          const po = new PerformanceObserver((l) => { for (const e of l.getEntries()) if (!e.hadRecentInput) thumbCls += e.value; });
          po.observe({ type: 'layout-shift', buffered: false });
          releaseWide();
          await wait(80); await raf2();
          for (const e of po.takeRecords()) if (!e.hadRecentInput) thumbCls += e.value;
          po.disconnect();
          const rectAfter = wideBtn.getBoundingClientRect();

          // Scroll through top grid rows and then down to off-screen attachment.
          const fb422Img = topEl.querySelectorAll('.swarm-att-thumb img')[4];
          const fbOffImg = topEl.querySelectorAll('.swarm-att-thumb img')[5];
          const svgBtn = topEl.querySelectorAll('.swarm-att-thumb')[3];
          const pdfBadges = topEl.querySelectorAll('imp-badge').length;
          for (const b of topEl.querySelectorAll('.swarm-att-thumb')) {
            b.scrollIntoView({ block: 'center' });
            await raf2();
          }
          await wait(80);
          sc.scrollTop = sc.scrollHeight; await raf2(); await wait(80);
          const offAfter = blobCalls.filter((c) => c.id === offId).map((c) => c.tw);

          // Zoom opens full-res.
          wideBtn.click();
          await wait(60);
          const zoomSrc = stage.querySelector('.swarm-aux-image')?.src || '';
          const zoomIsFull = zoomSrc === fullUrl;
          ov.close();

          // Cookie-mode (non-sha256 s5e-wide) requests ?w=640 inline and full-res /api/blobs/s5e-wide on zoom.
          const ckAtts = graph.parseMessageAttachments([{ blobId: 's5e-wide', name: 'ck.png', mime: 'image/png', width: 1200, height: 800 }]);
          const ckArt = document.createElement('article'); ckArt.className = 'swarm-entry';
          const ckEl = mkBody(ckAtts);
          ckArt.appendChild(ckEl); stage.appendChild(ckArt);
          await raf2(); await wait(60);
          const ckInlineSrc = ckEl.querySelector('img')?.getAttribute('src') || '';
          ckEl.querySelector('.swarm-att-thumb').click();
          await wait(40);
          const ckZoomSrc = stage.querySelector('.swarm-aux-image')?.getAttribute('src') || '';
          ov.close();
          attAc.abort();
          stage.replaceChildren();

          const twOf = (id) => blobCalls.filter((c) => c.id === id).map((c) => c.tw);
          const allTargetsOk = blobCalls.length > 0 && blobCalls.every((c) => c.hasTarget && c.sameEl);

          // 2. Real swarm.feed + swarm.thread: 10-pill sweep, 80ms dwell, j/k dwell, 0ms pointerdown dedup, no competing idle unread warmer, gates & wipe.
          const now = Date.UTC(2026, 11, 24, 8, 0, 0);
          const mkPost = (id, text, seq, author = 'alice') => ({
            id, tags: ['message', 'channel:main'], owner: (author === 'alice' ? 'human:' : 'agent:') + author,
            body: { author, author_kind: author === 'alice' ? 'human' : 'agent', text, channel: 'main', seq, created_at: now + seq * 1000 },
            version: 1, updated_at: now + seq * 1000,
          });
          const roots = Array.from({ length: 10 }, (_, i) => mkPost('rt-' + (i + 1), 'Topic ' + (i + 1), i + 1, 'alice'));
          const selfReplies = roots.map((r, i) => mkPost(r.id + '-s1', 'Self note', 20 + i, 'alice'));
          const baseEdges = roots.map((r, i) => ({ src: r.id + '-s1', dst: 'node:' + r.id, kind: 'replies_to', created_at: now + (20 + i) * 1000 }));
          const threadGets = [];
          const threadCounts = new Map();
          const threadAborts = new Set();
          const gates = new Map();
          let activeLow = 0, maxActiveLow = 0;
          const poolsPayload = { enabled: false, pools: [], paused: false, paused_by_external_override: false, config_writable: true };
          const catPayload = { models: [{ id: 'm-a', label: 'A', source_plugin: 'p' }], default_model: 'm-a', source_plugins: ['p'] };
          const client = createImpClient({
            async fetch(input, init) {
              const u = new URL(String(input), location.origin);
              const sig = init?.signal;
              const abErr = () => Object.assign(new Error('aborted'), { name: 'AbortError' });
              if (sig?.aborted) throw abErr();
              if (u.pathname === '/api/feed') {
                const tr = u.searchParams.get('thread_root_id');
                if (tr) {
                  const low = init?.priority === 'low';
                  threadGets.push({ tr, priority: init?.priority || '', store: u.searchParams.get('store_id') || 'default' });
                  threadCounts.set(tr, (threadCounts.get(tr) || 0) + 1);
                  if (low) { activeLow++; if (activeLow > maxActiveLow) maxActiveLow = activeLow; }
                  let dec = false;
                  const done = () => { if (!dec && low) { dec = true; activeLow--; } };
                  try {
                    const g = gates.get(tr);
                    await new Promise((res, rej) => {
                      const onAb = () => { threadAborts.add(tr); done(); rej(abErr()); };
                      sig?.addEventListener('abort', onAb, { once: true });
                      const fin = () => { sig?.removeEventListener('abort', onAb); res(); };
                      if (g) g.then(fin); else setTimeout(fin, 40);
                    });
                    return new Response(JSON.stringify({
                      channel: 'main', thread_root_id: tr,
                      root: mkPost(tr, 'Topic ' + tr, 1, 'alice'),
                      replies: [mkPost(tr + '-h1', 'Hydrated reply for ' + tr, 50, 'lead')],
                      edges: [{ src: tr + '-h1', dst: 'node:' + tr, kind: 'replies_to', created_at: now + 50000 }],
                      has_more: false, next_cursor: null,
                    }), { status: 200, headers: { etag: 'W/"' + tr + '"', 'content-type': 'application/json' } });
                  } finally { done(); }
                }
                return new Response(JSON.stringify({ channel: 'main', posts: [], edges: [], has_more: false, next_cursor: null }), { status: 200, headers: { 'content-type': 'application/json' } });
              }
              if (u.pathname === '/api/roles/pools') return new Response(JSON.stringify(poolsPayload), { status: 200 });
              if (u.pathname === '/api/models/catalog') return new Response(JSON.stringify(catPayload), { status: 200 });
              if (u.pathname === '/api/waiting') return new Response(JSON.stringify({ as_of_seq: 1, items: [] }), { status: 200 });
              return new Response('not found', { status: 404 });
            },
          });

          const shell = document.createElement('div');
          shell.dataset.widget = 'workbench.shell';
          shell.style.cssText = 'display:flex;inline-size:100%;block-size:100%;overflow:hidden;';
          const feedSlot = document.createElement('div'); feedSlot.style.cssText = 'flex:1 1 0;block-size:100%;display:flex;';
          const thSlot = document.createElement('div'); thSlot.style.cssText = 'flex:0 0 360px;block-size:100%;display:flex;';
          shell.append(feedSlot, thSlot); stage.appendChild(shell);
          const h = createHarness({ nodes: [...roots, ...selfReplies], edges: baseEdges, hasMore: true, client, now: () => now, tickMs: 0 });
          const fm = await h.mountWidget('swarm.feed', feedSlot, { view: 'chat', channel: 'main', selfId: 'alice' });
          const tm = await h.mountWidget('swarm.thread', thSlot, { view: 'chat', thread: '', selfId: 'alice' });
          await wait(120); await raf2();

          const pills = [...feedSlot.querySelectorAll('.swarm-reply-bar')];
          for (const p of pills) {
            p.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
            await wait(10);
            p.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, pointerType: 'mouse', relatedTarget: null }));
          }
          await wait(120);
          const sweepGets = threadGets.length;

          // Hover dwell >= 80ms on rt-10 -> warms L1 + pages -> click-through paints warm with 0 dup GET.
          const pillOf = (id) => feedSlot.querySelector('article[data-message-id="' + id + '"] .swarm-reply-bar');
          pillOf('rt-10').dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
          await wait(180);
          const rt10Priority = threadGets.find((g) => g.tr === 'rt-10')?.priority || '';
          fm.paramsSig.set({ view: 'chat', channel: 'main', thread: 'rt-10', selfId: 'alice' });
          tm.paramsSig.set({ view: 'chat', thread: 'rt-10', selfId: 'alice' });
          const rt10WarmFrame0 = (thSlot.textContent || '').includes('Hydrated reply for rt-10');
          await wait(60);
          const rt10Count = threadCounts.get('rt-10') || 0;

          // 0ms pointerdown on rt-9 (gated) + mid-flight open -> coalesces to 1 GET.
          let rel9 = null;
          gates.set('rt-9', new Promise((r) => { rel9 = r; }));
          pillOf('rt-9').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }));
          await wait(15);
          const rt9Immediate = threadCounts.get('rt-9') || 0;
          fm.paramsSig.set({ view: 'chat', channel: 'main', thread: 'rt-9', selfId: 'alice' });
          tm.paramsSig.set({ view: 'chat', thread: 'rt-9', selfId: 'alice' });
          await wait(25);
          rel9();
          await wait(80);
          const rt9Count = threadCounts.get('rt-9') || 0;
          const rt9Loaded = (thSlot.textContent || '').includes('Hydrated reply for rt-9');

          // Keyboard k dwell on imp-feed focuses rt-8 after scrolling/focusing rt-9.
          await wait(180);
          const feedEl = feedSlot.querySelector('imp-feed');
          feedEl.scrollToItem('rt-9', { align: 'nearest', focus: true });
          feedEl.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', bubbles: true, cancelable: true }));
          await wait(180);
          const rt8Count = threadCounts.get('rt-8') || 0;

          // Offline & saveData suppress pointerdown; store switch aborts in-flight synchronously.
          h.state.setOffline(true);
          pillOf('rt-7').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
          await wait(30);
          const rt7Offline = threadCounts.get('rt-7') || 0;
          h.state.setOffline(false);
          Object.defineProperty(navigator, 'connection', { configurable: true, value: { saveData: true, effectiveType: '4g' } });
          pillOf('rt-7').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
          Object.defineProperty(navigator, 'connection', { configurable: true, value: { saveData: false, effectiveType: '2g' } });
          pillOf('rt-7').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
          await wait(30);
          const rt7Saver = threadCounts.get('rt-7') || 0;
          Object.defineProperty(navigator, 'connection', { configurable: true, value: { saveData: false, effectiveType: '4g' } });

          // Legacy ad-hoc P2 idle top-5 unread warmer was removed (Workbench owns idle warm); verify 0 spurious thread GETs on unread arrival.
          const beforeIdle = threadGets.length;
          const uReplies = Array.from({ length: 7 }, (_, i) => mkPost('rt-' + (i + 1) + '-u1', i === 0 ? 'Ping @alice' : 'Update', 100 + i, 'lead'));
          const uEdges = Array.from({ length: 7 }, (_, i) => ({ src: 'rt-' + (i + 1) + '-u1', dst: 'node:rt-' + (i + 1), kind: 'replies_to', created_at: now + (100 + i) * 1000 }));
          h.state.setEdges([...baseEdges, ...uEdges]);
          h.state.setNodes([...roots, ...selfReplies, ...uReplies]);
          await wait(450);
          const idleTrs = threadGets.slice(beforeIdle).map((g) => g.tr);

          // Store switch aborts in-flight prefetch synchronously.
          gates.set('rt-2', new Promise(() => {}));
          pillOf('rt-2').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0 }));
          await wait(15);
          h.state.setStoreId('other-store');
          const rt2AbortedSync = threadAborts.has('rt-2');
          tm.unmount(); fm.unmount(); h.destroy();

          // 3. Real swarm.agents roster hover dwell & 0ms pointerdown warm snap:swarm_agents.
          pages.clear();
          shell.replaceChildren();
          const agSlot = document.createElement('div'); agSlot.style.cssText = 'flex:1 1 auto;block-size:100%;display:flex;';
          shell.appendChild(agSlot);
          window.history.replaceState({}, '', '/?view=agents');
          const actors = [
            { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead', 'model:m-a'], owner: 'system', version: 1, updated_at: now, body: { spec: { role: 'lead', model: 'm-a' }, meta: { status: 'working', heartbeat_ms: now } } },
            { id: 'agent:worker1', tags: ['actor', 'agent', 'role:worker', 'model:m-a'], owner: 'system', version: 1, updated_at: now, body: { spec: { role: 'worker', model: 'm-a' }, meta: { status: 'idle', heartbeat_ms: now } } },
          ];
          const task = { id: 'task-s5e', tags: ['task', 'status:in_progress'], owner: 'agent:lead', version: 1, updated_at: now, body: { title: 'Warm agent detail', status: 'in_progress', owner: 'agent:lead' } };
          const hAg = createHarness({ nodes: [...actors, task], client, now: () => now, tickMs: 0 });
          const am = await hAg.mountWidget('swarm.agents', agSlot, { view: 'agents', agent: '', selfId: 'alice' });
          await wait(80); await raf2();
          const snapKeys = () => (pages.get('snap:swarm_agents')?.payload?.details || []).map(([k]) => k);
          const leadRow = agSlot.querySelector('.swarm-agent-row[data-agent-id="lead"]');
          const w1Row = agSlot.querySelector('.swarm-agent-row[data-agent-id="worker1"]');
          leadRow.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
          await wait(15);
          leadRow.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, pointerType: 'mouse', relatedTarget: null }));
          await wait(110);
          const agAfterSweep = snapKeys();
          leadRow.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
          await wait(120);
          const agAfterHover = snapKeys();
          const leadHasTask = JSON.stringify(pages.get('snap:swarm_agents')?.payload?.details || []).includes('Warm agent detail');
          w1Row.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }));
          await wait(15);
          const agAfterDown = snapKeys();
          am.unmount(); hAg.destroy();
          stage.replaceChildren();

          return {
            wideTw: twOf(wideId), midTw: twOf(midId), smTw: twOf(smId), svgTw: twOf(svgId),
            fb422Tw: twOf(fb422), fbOffTw: twOf(fbOff), offBefore, offAfter, allTargetsOk,
            thumbCls: Number(thumbCls.toFixed(5)),
            rectDelta: Math.abs(rectAfter.width - rectBefore.width) + Math.abs(rectAfter.height - rectBefore.height),
            wideNat: wideImg.naturalWidth, fb422Nat: fb422Img.naturalWidth, fbOffNat: fbOffImg.naturalWidth,
            svgOffline: svgBtn.dataset.offline, pdfBadges, zoomIsFull, ckInlineSrc, ckZoomSrc,
            pillCount: pills.length, sweepGets, rt10Priority, rt10WarmFrame0, rt10Count,
            rt9Immediate, rt9Count, rt9Loaded, rt8Count, rt7Offline, rt7Saver,
            idleTrs, maxActiveLow, rt2AbortedSync,
            agAfterSweep, agAfterHover, leadHasTask, agAfterDown,
            errors: [...(window.__w4Errors || [])],
          };
        } finally {
          if (prevCache === undefined) delete globalThis[sym]; else globalThis[sym] = prevCache;
          if (prevConnDesc) Object.defineProperty(navigator, 'connection', prevConnDesc); else delete navigator.connection;
          URL.revokeObjectURL(thumbUrl); URL.revokeObjectURL(fullUrl);
          window.history.replaceState({}, '', '/');
        }
      })()`);

      const deskJson = JSON.stringify(desk);
      assert.deepEqual(desk['errors'], [], deskJson);
      assert.deepEqual(desk['wideTw'], [640, null], `desktop wide inline=640, zoom=full: ${deskJson}`);
      assert.deepEqual(desk['midTw'], [null]);
      assert.deepEqual(desk['smTw'], [null]);
      assert.deepEqual(desk['svgTw'], [null]);
      assert.deepEqual(desk['fb422Tw'], [640, null]);
      assert.deepEqual(desk['fbOffTw'], [640, null]);
      assert.equal(desk['offBefore'], 0, 'off-screen attachment deferred before scroll');
      assert.deepEqual(desk['offAfter'], [640], 'off-screen attachment loads after scroll');
      assert.equal(desk['allTargetsOk'], true, 'target & element equal <img>');
      assert.equal(desk['thumbCls'], 0, '0 CLS on delayed thumbnail decode');
      assert.ok(Number(desk['rectDelta']) <= 0.5, `rectDelta=${String(desk['rectDelta'])}`);
      assert.equal(desk['wideNat'], 640);
      assert.equal(desk['fb422Nat'], 1440);
      assert.equal(desk['fbOffNat'], 1440);
      assert.equal(desk['svgOffline'], '1');
      assert.equal(desk['pdfBadges'], 1);
      assert.equal(desk['zoomIsFull'], true);
      assert.equal(desk['ckInlineSrc'], '/api/blobs/s5e-wide?w=640');
      assert.equal(desk['ckZoomSrc'], '/api/blobs/s5e-wide');
      assert.equal(desk['pillCount'], 10);
      assert.equal(desk['sweepGets'], 0, '10-pill <80ms sweep fires 0 prefetches');
      assert.equal(desk['rt10Priority'], 'low');
      assert.equal(desk['rt10WarmFrame0'], true);
      assert.equal(desk['rt10Count'], 1);
      assert.equal(desk['rt9Immediate'], 1);
      assert.equal(desk['rt9Count'], 1);
      assert.equal(desk['rt9Loaded'], true);
      assert.equal(desk['rt8Count'], 1, 'keyboard k dwell prefetches rt-8');
      assert.equal(desk['rt7Offline'], 0);
      assert.equal(desk['rt7Saver'], 0);
      assert.deepEqual(desk['idleTrs'], [], deskJson);
      assert.ok(Number(desk['maxActiveLow']) <= 2, `maxActiveLow=${String(desk['maxActiveLow'])}`);
      assert.equal(desk['rt2AbortedSync'], true);
      assert.deepEqual(desk['agAfterSweep'], []);
      assert.deepEqual(desk['agAfterHover'], ['agent:lead']);
      assert.equal(desk['leadHasTask'], true);
      assert.deepEqual(desk['agAfterDown'], ['agent:lead', 'agent:worker1']);

      // Compact mobile (443x862): wide & 500px use ?w=320, 320px stays full-res, zoom opens full-res.
      await setViewport(session, 443, 862, true);
      await session.eval('window.dispatchEvent(new Event("resize"))');
      const mob = await session.eval<{ srcs: string[]; zoomSrc: string }>(`(async () => {
        const msgBody = await import('@plugin/swarm/message_body.js');
        const graph = await import('@plugin/swarm/graph.js');
        const stage = document.getElementById('stage'); stage.replaceChildren();
        const ac = new AbortController();
        const ov = msgBody.createAuxOverlayController(stage, ac.signal, { onFrameChord() {} });
        const atts = graph.parseMessageAttachments([
          { blobId: 's5e-wide', name: 'w.png', mime: 'image/png', width: 1440, height: 900 },
          { blobId: 's5e-mid', name: 'm.jpg', mime: 'image/jpeg', width: 500, height: 300 },
          { blobId: 's5e-sm', name: 's.png', mime: 'image/png', width: 320, height: 200 },
        ]);
        const mArt = document.createElement('article'); mArt.className = 'swarm-entry';
        const el = msgBody.renderRichBody(document, {
          id: 'm-mob', body: '', status: 'sent', cites: [], about: [], mentions: [], tags: [], attachments: atts,
        }, { getKnowledge: () => new Map(), onZoomImage: (a, b) => ov.zoomImage(a, b), signal: ac.signal });
        mArt.appendChild(el); stage.appendChild(mArt);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await new Promise((r) => setTimeout(r, 60));
        const srcs = [...el.querySelectorAll('img')].map((i) => i.getAttribute('src') || '');
        el.querySelector('.swarm-att-thumb').click();
        await new Promise((r) => setTimeout(r, 30));
        const zoomSrc = stage.querySelector('.swarm-aux-image')?.getAttribute('src') || '';
        ov.close(); ac.abort(); stage.replaceChildren();
        return { srcs, zoomSrc };
      })()`);
      assert.deepEqual(mob.srcs, ['/api/blobs/s5e-wide?w=320', '/api/blobs/s5e-mid?w=320', '/api/blobs/s5e-sm']);
      assert.equal(mob.zoomSrc, '/api/blobs/s5e-wide');

      console.log(`S5E_CDP_RECEIPTS ${JSON.stringify({ thumbCls: desk['thumbCls'], offBefore: desk['offBefore'], offAfter: desk['offAfter'], sweepGets: desk['sweepGets'], rt10Count: desk['rt10Count'], rt9Count: desk['rt9Count'], rt8Count: desk['rt8Count'], idleTrs: desk['idleTrs'], maxActiveLow: desk['maxActiveLow'], rt2AbortedSync: desk['rt2AbortedSync'], mobSrcs: mob.srcs })}`);
      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-353: morphs working <imp-toast> at 0ms for waiting clear, inline model switch (SSE-safe rollback), and agent lifecycle', async () => {
    assert.ok(cdp && server);
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    const res = await cdp.eval<Record<string, unknown>>(`(async () => {
      const { clearToasts } = await import('@imp/components/toast.js');
      const { defineSelect } = await import('@imp/components/select.js');
      const { signal } = await import('@imp/core/reactive.js');
      const waiting = await import('@plugin/swarm/waiting.js');
      const crud = await import('@plugin/swarm/agent_crud.js');
      const lc = await import('@plugin/swarm/agent_lifecycle.js');
      defineSelect();
      clearToasts();
      const live = () => [...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed);
      const tick = () => new Promise((r) => setTimeout(r, 20));
      const ac = new AbortController();

      // 1. waiting.clearSources: 0ms pendingClear + working toast -> ok morph, then 409 warn + re-sync.
      let relW, failW = false, resyncs = 0;
      const ws = waiting.createWaitingStore({
        autoSync: false,
        api: {
          async listActive() { resyncs++; return { asOfSeq: 2, items: [] }; },
          async clearNode({ nodeId }) {
            await new Promise((r) => { relW = r; });
            if (failW) throw Object.assign(new Error('cas'), { status: 409 });
            return { nodeId, version: 2, changed: true, waitingOn: [] };
          },
        },
      });
      ws.watch({ doc: document, ctx: { signal: ac.signal, state: { sync: signal({ phase: 'live', storeId: 'default', lastSeq: 1 }) } }, nodeQueries: [] });
      await tick();
      const wp1 = ws.clearSources([{ nodeId: 'm1', waitTarget: 'human:alice' }], { doc: document });
      const wt1 = live().at(-1);
      const w0 = { pending: ws.state.peek().pendingClears.size, tone: wt1?.tone, dur: wt1?.duration };
      relW(); await wp1;
      const w1 = { same: live().at(-1) === wt1, tone: wt1?.tone, msg: wt1?.message };
      failW = true;
      const wp2 = ws.clearSources([{ nodeId: 'm2', waitTarget: 'human:alice' }], { doc: document });
      const wt2 = live().at(-1);
      relW(); await wp2; await tick();
      const w2 = { same: live().at(-1) === wt2, tone: wt2?.tone, pending: ws.state.peek().pendingClears.size, resyncs };
      clearToasts();

      // 2. commitInlineModelChange: 0ms value + info toast -> SSE updates base to m-sse -> 409 restores m-sse + warn; 200 -> ok.
      const sel = document.createElement('imp-select');
      const cat = { models: [{ id: 'm-a', label: 'A' }, { id: 'm-b', label: 'B' }, { id: 'm-sse', label: 'S' }], defaultModel: 'm-a' };
      let relM, mCalls = 0;
      const api = { setAgentModel: () => { mCalls++; return new Promise((r) => { relM = r; }); } };
      const row = { id: 'alpha', role: 'worker', model: 'm-a', isPool: false };
      crud.syncInlineModelSelect(sel, row, cat, api, false);
      crud.commitInlineModelChange(sel, new CustomEvent('imp-change', { detail: { value: 'm-b' } }), ac.signal, row, api, 'm-a', false, () => {});
      crud.commitInlineModelChange(sel, new CustomEvent('imp-change', { detail: { value: 'm-sse' } }), ac.signal, row, api, 'm-a', false, () => {});
      const mt1 = live().at(-1);
      crud.syncInlineModelSelect(sel, { ...row, model: 'm-sse' }, cat, api, false);
      const m0 = { val: sel.value, calls: mCalls, tone: mt1?.tone, dur: mt1?.duration };
      relM({ ok: false, status: 409, error: 'conflict' });
      await tick();
      const m1 = { val: sel.value, tone: mt1?.tone, same: live().at(-1) === mt1 };
      crud.commitInlineModelChange(sel, new CustomEvent('imp-change', { detail: { value: 'm-b' } }), ac.signal, { ...row, model: 'm-sse' }, api, 'm-sse', false, (_d, s) => s({ tone: 'ok', message: 'Updated model for @alpha' }));
      const mt2 = live().at(-1);
      relM({ ok: true, status: 200, data: { agent: { id: 'alpha' } } });
      await tick();
      const m2 = { val: sel.value, tone: mt2?.tone, msg: mt2?.message, same: live().at(-1) === mt2 };
      clearToasts();

      // 3. createAgentLifecycleController: 0ms info toast -> 500 danger, 409 warn, 200 ok.
      let relL;
      const ctrl = lc.createAgentLifecycleController(document, ac.signal, {
        api: { stopAgent: () => new Promise((r) => { relL = r; }) },
      });
      const lp1 = ctrl.execute('alpha', 'stop');
      const lt1 = live().at(-1);
      const l0 = { tone: lt1?.tone, dur: lt1?.duration };
      relL({ ok: false, status: 500, error: 'boom' }); await lp1;
      const lp2 = ctrl.execute('alpha', 'stop');
      const lt2 = live().at(-1);
      relL({ ok: false, status: 409, error: 'busy' }); await lp2;
      const lp3 = ctrl.execute('alpha', 'stop');
      const lt3 = live().at(-1);
      relL({ ok: true, status: 200, data: { principal: 'agent:alpha', action: 'stop' } }); await lp3;
      const lTones = [lt1?.tone, lt2?.tone, lt3?.tone];
      ac.abort(); clearToasts();
      return { w0, w1, w2, m0, m1, m2, l0, lTones };
    })()`);
    assert.deepEqual(res['w0'], { pending: 1, tone: 'info', dur: 0 });
    assert.deepEqual(res['w1'], { same: true, tone: 'neutral', msg: 'Wait cleared' });
    assert.deepEqual(res['w2'], { same: true, tone: 'warn', pending: 0, resyncs: 1 });
    assert.deepEqual(res['m0'], { val: 'm-b', calls: 1, tone: 'info', dur: 0 });
    assert.deepEqual(res['m1'], { val: 'm-sse', tone: 'warn', same: true });
    assert.deepEqual(res['m2'], { val: 'm-b', tone: 'ok', msg: 'Updated model for @alpha', same: true });
    assert.deepEqual(res['l0'], { tone: 'info', dur: 0 });
    assert.deepEqual(res['lTones'], ['danger', 'warn', 'ok']);
    assert.deepEqual(pageExceptions.slice(excBefore), []);
    assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
  });

  it('task-fw-a4527b65ae93a840: shows state-aware quiet-motion tooltip on agents_pet moon button with preserveDom, 2-stage Escape, hover bridge & 0px overflow', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    const labelOff = 'Quiet motion: pause companion animation (does not pause agents)';
    const labelOn = 'Quiet motion on: resume companion animation (does not pause agents)';
    const shotDir = process.env['IMP_SCREENSHOT_PET_QUIET_DIR']?.trim() || '';
    const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
    const waitFor = async (expr: string, label: string, timeoutMs = 2_500): Promise<void> => {
      const ok = await session.eval<boolean>(`(async () => {
        const dl = Date.now() + ${timeoutMs};
        while (Date.now() < dl) {
          if (${expr}) return true;
          await new Promise((r) => setTimeout(r, 20));
        }
        return Boolean(${expr});
      })()`);
      assert.equal(ok, true, label);
    };
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, name), Buffer.from(png.data, 'base64'));
    };

    try {
      await setViewport(session, 1440, 900, false);
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 10, y: 10 });

      const petCenter = await session.eval<{ x: number; y: number; hit: string }>(`(async () => {
        const { createHarness } = window.__w4;
        const { clearToasts } = await import('@imp/components/toast.js');
        const { resetTooltipHandoff } = await import('@imp/components/tooltip.js');
        clearToasts();
        resetTooltipHandoff();
        const root = document.documentElement;
        root.dir = 'ltr';
        root.dataset.theme = 'default';
        root.dataset.scheme = 'light';
        root.style.colorScheme = 'light';
        root.dataset.motion = 'full';
        const petSlot = document.getElementById('pet-slot');
        const stage = document.getElementById('stage');
        petSlot.replaceChildren();
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=chat');
        const now = 30_000_000;
        const h = createHarness({
          now: () => now,
          tickMs: 0,
          nodes: [
            { id: 'agent:lead', version: 1, updated_at: now, owner: 'agent:lead', deleted: false, tags: ['agent', 'actor'], body: { role: 'lead', status: 'working', active_form: 'Triaging queue', heartbeat_ms: now - 500 } },
            { id: 'agent:worker1', version: 1, updated_at: now, owner: 'agent:worker1', deleted: false, tags: ['agent', 'actor'], body: { role: 'worker', status: 'working', active_form: 'Running checks', heartbeat_ms: now - 500 } },
          ],
          edges: [],
        });
        const petM = await h.mountWidget('swarm.agents_pet', petSlot, {});
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const petBtn = petSlot.querySelector('.swarm-agents-pet-btn');
        const pop = petSlot.querySelector('.swarm-agents-pet-popover');
        const popCard = pop.querySelector('.swarm-pet-pop');
        const popHead = pop.querySelector('.swarm-pet-pop-head');
        const spriteBtn = pop.querySelector('.swarm-pet-pop-sprite');
        const quietBtn = pop.querySelector('.swarm-pet-quiet-btn[data-action="toggle-quiet"]');
        const moonIcon = quietBtn?.querySelector('imp-icon') ?? null;
        const quietTip = pop.querySelector('imp-tooltip');
        window.__petQuietCtx = { h, petM, petBtn, pop, popCard, popHead, spriteBtn, quietBtn, moonIcon, quietTip, now };
        const r = petBtn.getBoundingClientRect();
        const x = r.left + r.width / 2, y = r.top + r.height / 2;
        const hitEl = document.elementFromPoint(x, y);
        return { x, y, hit: hitEl ? hitEl.tagName + '.' + hitEl.className : 'null' };
      })()`);
      assert.match(petCenter.hit, /swarm-agents-pet-btn/, `pet trigger unobstructed at (${petCenter.x}, ${petCenter.y})`);

      // 1. Hover trigger -> popover opens, quiet tooltip stays closed until hovering/focusing moon button.
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: petCenter.x, y: petCenter.y });
      await waitFor(`window.__petQuietCtx.pop.open && window.__petQuietCtx.pop.matches(':popover-open')`, 'hover opens agents popover');
      await sleep(300);

      const initial = await session.eval<{
        headW: number; headH: number; headChromeH: number; cardW: number; cardH: number; popW: number; popH: number;
        spriteH: number; quietW: number; quietH: number; headChildren: number;
        hasTip: boolean; tipInPop: boolean; tipInHead: boolean; tipOpen: boolean;
        outerTipCount: number; describedByOk: boolean; title: string | null;
        pressed: string | null; aria: string | null; tipText: string;
        qx: number; qy: number;
      }>(`(() => {
        const c = window.__petQuietCtx;
        const hr = c.popHead.getBoundingClientRect();
        const hs = getComputedStyle(c.popHead);
        const headChromeH = parseFloat(hs.paddingTop) + parseFloat(hs.paddingBottom)
          + parseFloat(hs.borderTopWidth) + parseFloat(hs.borderBottomWidth);
        const cr = c.popCard.getBoundingClientRect();
        const pr = c.pop.getBoundingClientRect();
        const sr = c.spriteBtn.getBoundingClientRect();
        const qr = c.quietBtn.getBoundingClientRect();
        const allTips = [...document.querySelectorAll('#pet-slot imp-tooltip')];
        const desc = (c.quietBtn.getAttribute('aria-describedby') || '').split(/\\s+/).filter(Boolean);
        return {
          headW: hr.width, headH: hr.height, headChromeH, cardW: cr.width, cardH: cr.height, popW: pr.width, popH: pr.height,
          spriteH: sr.height, quietW: qr.width, quietH: qr.height, headChildren: c.popHead.children.length,
          hasTip: Boolean(c.quietTip),
          tipInPop: Boolean(c.quietTip && c.quietTip.closest('imp-popover') === c.pop),
          tipInHead: Boolean(c.quietTip && c.quietTip.closest('.swarm-pet-pop-head')),
          tipOpen: Boolean(c.quietTip && c.quietTip.open),
          outerTipCount: allTips.filter((t) => !t.closest('imp-popover')).length,
          describedByOk: Boolean(c.quietTip && c.quietTip.id && desc.includes(c.quietTip.id)),
          title: c.quietBtn.getAttribute('title'),
          pressed: c.quietBtn.getAttribute('aria-pressed'),
          aria: c.quietBtn.getAttribute('aria-label'),
          tipText: c.quietTip ? c.quietTip.text : '',
          qx: qr.left + qr.width / 2, qy: qr.top + qr.height / 2,
        };
      })()`);
      console.log(`PET_QUIET_BASE ${JSON.stringify({ headW: initial.headW, headH: initial.headH, headChromeH: initial.headChromeH, spriteH: initial.spriteH, cardW: initial.cardW, cardH: initial.cardH, popW: initial.popW, popH: initial.popH, quietW: initial.quietW, quietH: initial.quietH })}`);
      assert.equal(initial.headChildren, 3, 'popover header keeps exact 3 children');
      assert.ok(
        initial.headH <= Math.max(initial.spriteH, initial.quietH) + initial.headChromeH + 0.5 && initial.headH <= 40,
        `compact header height ${initial.headH} (sprite=${initial.spriteH}, quiet=${initial.quietH}, chrome=${initial.headChromeH})`,
      );
      assert.equal(initial.hasTip, true, 'quiet button mounts an <imp-tooltip> inside popover');
      assert.equal(initial.tipInPop, true, 'quiet tooltip stays inside imp-popover so expanded rail does not suppress it');
      assert.equal(initial.tipInHead, false, 'quiet tooltip stays outside .swarm-pet-pop-head flex row');
      assert.equal(initial.tipOpen, false, 'hovering pet trigger must not open quiet tooltip');
      assert.equal(initial.outerTipCount, 1, 'only the trigger tooltip lives outside imp-popover');
      assert.equal(initial.describedByOk, true, 'quiet button links aria-describedby to quiet tooltip');
      assert.equal(initial.title, null, 'no duplicate native title tooltip');
      assert.equal(initial.pressed, 'false');
      assert.equal(initial.aria, labelOff);
      assert.equal(initial.tipText, labelOff);

      // 2. Hover moon button -> tooltip opens in top layer with 0px header/popover growth & 0px overflow.
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: initial.qx, y: initial.qy });
      await waitFor(`window.__petQuietCtx.quietTip.open && window.__petQuietCtx.quietTip.matches(':popover-open')`, 'hover opens quiet tooltip');
      await sleep(220);

      const hovered = await session.eval<{
        popOpen: boolean; text: string; topHit: boolean;
        headW: number; headH: number; cardW: number; cardH: number; popW: number; popH: number;
        popScrollOvX: number; popScrollOvY: number; docOvX: number;
        tip: { left: number; right: number; top: number; bottom: number; width: number; height: number };
        vw: number; vh: number;
      }>(`(() => {
        const c = window.__petQuietCtx;
        const hr = c.popHead.getBoundingClientRect();
        const cr = c.popCard.getBoundingClientRect();
        const pr = c.pop.getBoundingClientRect();
        const tr = c.quietTip.getBoundingClientRect();
        const hit = document.elementFromPoint(tr.left + tr.width / 2, tr.top + tr.height / 2);
        return {
          popOpen: c.pop.open,
          text: (c.quietTip.textContent || '').trim(),
          topHit: Boolean(hit && c.quietTip.contains(hit)),
          headW: hr.width, headH: hr.height, cardW: cr.width, cardH: cr.height, popW: pr.width, popH: pr.height,
          popScrollOvX: Math.max(0, c.pop.scrollWidth - c.pop.clientWidth),
          popScrollOvY: Math.max(0, c.pop.scrollHeight - c.pop.clientHeight),
          docOvX: Math.max(0, document.documentElement.scrollWidth - window.innerWidth),
          tip: { left: tr.left, right: tr.right, top: tr.top, bottom: tr.bottom, width: tr.width, height: tr.height },
          vw: window.innerWidth, vh: window.innerHeight,
        };
      })()`);
      assert.equal(hovered.popOpen, true);
      assert.equal(hovered.text, labelOff);
      assert.equal(hovered.topHit, true, 'quiet tooltip renders unclipped above popover in top layer');
      assert.equal(hovered.headW, initial.headW, '0px header width growth when tooltip opens');
      assert.equal(hovered.headH, initial.headH, '0px header height growth when tooltip opens');
      assert.equal(hovered.cardW, initial.cardW, '0px card width growth when tooltip opens');
      assert.equal(hovered.cardH, initial.cardH, '0px card height growth when tooltip opens');
      assert.equal(hovered.popW, initial.popW, '0px popover width growth when tooltip opens');
      assert.equal(hovered.popH, initial.popH, '0px popover height growth when tooltip opens');
      assert.equal(hovered.popScrollOvX, 0);
      assert.equal(hovered.popScrollOvY, 0);
      assert.equal(hovered.docOvX, 0);
      assert.ok(hovered.tip.width > 0 && hovered.tip.height > 0);
      assert.ok(hovered.tip.left >= 0 && hovered.tip.right <= hovered.vw && hovered.tip.top >= 0 && hovered.tip.bottom <= hovered.vh, `tooltip in viewport: ${JSON.stringify(hovered.tip)}`);

      // Move pointer onto tooltip itself (WCAG 1.4.13) -> both tooltip and parent popover stay open.
      await session.send('Input.dispatchMouseEvent', {
        type: 'mouseMoved',
        x: hovered.tip.left + hovered.tip.width / 2,
        y: hovered.tip.top + hovered.tip.height / 2,
      });
      await sleep(320);
      const bridged = await session.eval<{ popOpen: boolean; tipOpen: boolean }>(
        `({ popOpen: window.__petQuietCtx.pop.open, tipOpen: window.__petQuietCtx.quietTip.open })`,
      );
      assert.deepEqual(bridged, { popOpen: true, tipOpen: true }, 'hovering tooltip keeps parent popover open');

      // Moving pointer away closes both popover and tooltip.
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 100, y: 600 });
      await waitFor(`!window.__petQuietCtx.pop.open && !window.__petQuietCtx.quietTip.open`, 'hover-leave closes popover and tooltip');

      // 3. Keyboard ArrowDown -> Tab (:focus-visible) opens tooltip; Enter/Space toggle with preserveDom; 2-stage Escape.
      await session.eval(`window.__petQuietCtx.petBtn.focus()`);
      await sendKey(session, 'ArrowDown', 'ArrowDown', 40);
      await waitFor(`window.__petQuietCtx.pop.open && document.activeElement === window.__petQuietCtx.spriteBtn`, 'ArrowDown opens popover and focuses sprite');
      await sendKey(session, 'Tab', 'Tab', 9);
      await waitFor(`document.activeElement === window.__petQuietCtx.quietBtn && window.__petQuietCtx.quietTip.open`, 'Tab focuses quiet button and opens tooltip');
      await sleep(220);

      const unrelatedMutations = await session.eval<number>(`(async () => {
        const c = window.__petQuietCtx;
        let count = 0;
        const mo = new MutationObserver((recs) => { count += recs.length; });
        mo.observe(c.quietBtn, { attributes: true, childList: true, subtree: true, characterData: true });
        mo.observe(c.quietTip, { attributes: true, childList: true, subtree: true, characterData: true });
        try {
          c.h.state.patchNodeBody('agent:worker1', { active_form: 'Still running checks' });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          count += mo.takeRecords().length;
        } finally {
          mo.disconnect();
        }
        return count;
      })()`);
      assert.equal(unrelatedMutations, 0, 'unrelated agent update triggers 0 quietBtn/quietTip mutations');

      const snapState = () => session.eval<{
        pressed: string | null; aria: string | null; tipText: string; tipRendered: string;
        tipOpen: boolean; popOpen: boolean; petQuiet: string | undefined; persisted: unknown;
        commits: number; sameDom: boolean; headW: number; headH: number;
      }>(`(() => {
        const c = window.__petQuietCtx;
        const hr = c.popHead.getBoundingClientRect();
        return {
          pressed: c.quietBtn.getAttribute('aria-pressed'),
          aria: c.quietBtn.getAttribute('aria-label'),
          tipText: c.quietTip.text,
          tipRendered: (c.quietTip.textContent || '').trim(),
          tipOpen: c.quietTip.open,
          popOpen: c.pop.open,
          petQuiet: c.petBtn.dataset.quiet,
          persisted: c.h.state.dumpPersisted()['swarm.pet.quiet'],
          commits: c.h.state.committedLog.length,
          sameDom: c.pop.querySelector('.swarm-pet-pop-head') === c.popHead
            && c.pop.querySelector('.swarm-pet-quiet-btn') === c.quietBtn
            && c.quietBtn.querySelector('imp-icon') === c.moonIcon
            && c.pop.querySelector('imp-tooltip') === c.quietTip
            && c.pop.querySelectorAll('imp-tooltip').length === 1,
          headW: hr.width, headH: hr.height,
        };
      })()`);

      await sendKey(session, 'Enter', 'Enter', 13);
      await waitFor(`window.__petQuietCtx.quietBtn.getAttribute('aria-pressed') === 'true'`, 'Enter toggles quiet motion on');
      const afterEnter = await snapState();
      assert.deepEqual(afterEnter, {
        pressed: 'true', aria: labelOn, tipText: labelOn, tipRendered: labelOn,
        tipOpen: true, popOpen: true, petQuiet: 'true', persisted: true,
        commits: 0, sameDom: true, headW: initial.headW, headH: initial.headH,
      });

      await sendKey(session, ' ', 'Space', 32);
      await waitFor(`window.__petQuietCtx.quietBtn.getAttribute('aria-pressed') === 'false'`, 'Space toggles quiet motion off');
      const afterSpace = await snapState();
      assert.deepEqual(afterSpace, {
        pressed: 'false', aria: labelOff, tipText: labelOff, tipRendered: labelOff,
        tipOpen: true, popOpen: true, petQuiet: 'false', persisted: false,
        commits: 0, sameDom: true, headW: initial.headW, headH: initial.headH,
      });

      // 1st Escape closes only the tooltip; 2nd Escape closes the popover and restores focus to petBtn.
      await sendKey(session, 'Escape', 'Escape', 27);
      await sleep(80);
      const esc1 = await session.eval<{ tipOpen: boolean; popOpen: boolean; focusedQuiet: boolean }>(
        `({ tipOpen: window.__petQuietCtx.quietTip.open, popOpen: window.__petQuietCtx.pop.open, focusedQuiet: document.activeElement === window.__petQuietCtx.quietBtn })`,
      );
      assert.deepEqual(esc1, { tipOpen: false, popOpen: true, focusedQuiet: true }, 'first Escape dismisses only quiet tooltip');

      await sendKey(session, 'Escape', 'Escape', 27);
      await waitFor(`!window.__petQuietCtx.pop.open`, 'second Escape closes agents popover');
      const esc2 = await session.eval<{ tipOpen: boolean; expanded: string | null; focusedPet: boolean }>(
        `({ tipOpen: window.__petQuietCtx.quietTip.open, expanded: window.__petQuietCtx.petBtn.getAttribute('aria-expanded'), focusedPet: document.activeElement === window.__petQuietCtx.petBtn })`,
      );
      assert.deepEqual(esc2, { tipOpen: false, expanded: 'false', focusedPet: true }, 'second Escape closes popover and restores focus');

      // 4. Real mouse click, programmatic .click(), and command dispatch each toggle cleanly; closing cancels pending tooltip.
      await session.eval(`window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: true })`);
      await waitFor(`window.__petQuietCtx.pop.open`, 'command opens popover');
      await sleep(220);
      const qPt = await session.eval<{ x: number; y: number; hx: number; hy: number }>(`(() => {
        const qr = window.__petQuietCtx.quietBtn.getBoundingClientRect();
        const sr = window.__petQuietCtx.spriteBtn.getBoundingClientRect();
        return { x: qr.left + qr.width / 2, y: qr.top + qr.height / 2, hx: sr.left + sr.width / 2, hy: sr.top + sr.height / 2 };
      })()`);
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: qPt.x, y: qPt.y });
      await session.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: qPt.x, y: qPt.y, button: 'left', buttons: 1, clickCount: 1 });
      await session.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: qPt.x, y: qPt.y, button: 'left', buttons: 0, clickCount: 1 });
      await waitFor(`window.__petQuietCtx.quietBtn.getAttribute('aria-pressed') === 'true'`, 'mouse click toggles quiet on');
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: qPt.hx, y: qPt.hy });
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: qPt.x, y: qPt.y });
      await waitFor(`window.__petQuietCtx.quietTip.open`, 're-hover shows updated quiet tooltip');
      assert.equal((await snapState()).tipRendered, labelOn);

      // Closing popover via command while tooltip is open closes tooltip immediately (no orphan in top layer).
      await session.eval(`window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: false })`);
      await waitFor(`!window.__petQuietCtx.pop.open && !window.__petQuietCtx.quietTip.open`, 'command close hides open tooltip');

      // Closing popover during the 400ms cold-open timer prevents the tooltip from popping open later.
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 100, y: 600 });
      await session.eval(`(async () => {
        const { resetTooltipHandoff } = await import('@imp/components/tooltip.js');
        resetTooltipHandoff();
        await window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: true });
      })()`);
      await sleep(220);
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: qPt.x, y: qPt.y });
      await sleep(60);
      await session.eval(`window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: false })`);
      await sleep(500);
      const leaked = await session.eval<boolean>(
        `window.__petQuietCtx.quietTip.open || window.__petQuietCtx.quietTip.matches(':popover-open')`,
      );
      assert.equal(leaked, false, 'pending cold-open tooltip timer is cancelled on popover close');

      // Programmatic .click() and explicit command dispatch.
      await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 100, y: 600 });
      await session.eval(`window.__petQuietCtx.quietBtn.click()`);
      await waitFor(`window.__petQuietCtx.quietBtn.getAttribute('aria-pressed') === 'false'`, '.click() toggles quiet off');
      await session.eval(`window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.quiet', { quiet: true })`);
      await waitFor(`window.__petQuietCtx.quietBtn.getAttribute('aria-pressed') === 'true'`, 'command sets quiet true');
      assert.equal((await snapState()).aria, labelOn);
      await session.eval(`window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.quiet', { quiet: false })`);
      await waitFor(`window.__petQuietCtx.quietBtn.getAttribute('aria-pressed') === 'false'`, 'command sets quiet false');
      assert.equal((await snapState()).aria, labelOff);

      // 5. Optional visual capture in terminal-one-dark (off + on) at 1440x900.
      if (shotDir) {
        await session.eval(`(async () => {
          const root = document.documentElement;
          root.dataset.theme = 'terminal-one-dark';
          root.dataset.scheme = 'dark';
          root.style.colorScheme = 'dark';
          await window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: true });
          await new Promise((r) => setTimeout(r, 220));
          window.__petQuietCtx.quietTip.show({ instant: true });
          await new Promise((r) => setTimeout(r, 120));
        })()`);
        await saveShot('desktop-1440-off.png');
        await session.eval(`(async () => {
          await window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.quiet', { quiet: true });
          await new Promise((r) => setTimeout(r, 120));
        })()`);
        await saveShot('desktop-1440-on.png');
        await session.eval(`(async () => {
          await window.__petQuietCtx.h.dispatcher.dispatch('swarm.agents_pet.quiet', { quiet: false });
          const root = document.documentElement;
          root.dataset.theme = 'default';
          root.dataset.scheme = 'light';
          root.style.colorScheme = 'light';
        })()`);
      }

      // 6. RTL desktop + mobile coarse-pointer viewports (443x862, 375x812, 320x800): >= 44px hit target, 0px growth & overflow.
      const cases: Array<{ w: number; h: number; mobile: boolean; dir: 'ltr' | 'rtl' }> = [
        { w: 1440, h: 900, mobile: false, dir: 'rtl' },
        { w: 443, h: 862, mobile: true, dir: 'ltr' },
        { w: 375, h: 812, mobile: true, dir: 'ltr' },
        { w: 320, h: 800, mobile: true, dir: 'ltr' },
      ];
      for (const tc of cases) {
        await setViewport(session, tc.w, tc.h, tc.mobile);
        await session.send(
          'Emulation.setTouchEmulationEnabled',
          tc.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false },
        );
        const m = await session.eval<{
          quietW: number; quietH: number; headDeltaW: number; headDeltaH: number;
          docOvX: number; popOvX: number;
          tipInBounds: boolean; popInBounds: boolean;
          tip: { left: number; right: number; top: number; bottom: number };
          pop: { left: number; right: number; top: number; bottom: number };
        }>(`(async () => {
          const c = window.__petQuietCtx;
          document.documentElement.dir = '${tc.dir}';
          await c.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: false });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          await c.h.dispatcher.dispatch('swarm.agents_pet.popover', { open: true });
          await new Promise((r) => setTimeout(r, 240));
          const h0 = c.popHead.getBoundingClientRect();
          c.quietTip.show({ instant: true });
          await new Promise((r) => setTimeout(r, 120));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const h1 = c.popHead.getBoundingClientRect();
          const qr = c.quietBtn.getBoundingClientRect();
          const tr = c.quietTip.getBoundingClientRect();
          const pr = c.pop.getBoundingClientRect();
          const vw = window.innerWidth, vh = window.innerHeight;
          return {
            quietW: qr.width, quietH: qr.height,
            headDeltaW: h1.width - h0.width, headDeltaH: h1.height - h0.height,
            docOvX: Math.max(0, document.documentElement.scrollWidth - vw),
            popOvX: Math.max(0, c.pop.scrollWidth - c.pop.clientWidth),
            tipInBounds: tr.width > 0 && tr.height > 0 && tr.left >= 0 && tr.right <= vw && tr.top >= 0 && tr.bottom <= vh,
            popInBounds: pr.left >= 0 && pr.right <= vw && pr.top >= 0 && pr.bottom <= vh,
            tip: { left: tr.left, right: tr.right, top: tr.top, bottom: tr.bottom },
            pop: { left: pr.left, right: pr.right, top: pr.top, bottom: pr.bottom },
          };
        })()`);
        const tag = `${tc.w}x${tc.h} ${tc.dir}`;
        console.log(`PET_QUIET_VP ${tag} ${JSON.stringify({ quietW: m.quietW, quietH: m.quietH, headDeltaW: m.headDeltaW, headDeltaH: m.headDeltaH, docOvX: m.docOvX, popOvX: m.popOvX, tip: m.tip, pop: m.pop })}`);
        if (tc.mobile) {
          assert.ok(m.quietW >= 44 && m.quietH >= 44, `${tag}: coarse quiet button must be >= 44x44px, got ${m.quietW}x${m.quietH}`);
        }
        assert.equal(m.headDeltaW, 0, `${tag}: 0px header width delta`);
        assert.equal(m.headDeltaH, 0, `${tag}: 0px header height delta`);
        assert.equal(m.docOvX, 0, `${tag}: 0px document horizontal overflow`);
        assert.equal(m.popOvX, 0, `${tag}: 0px popover horizontal overflow`);
        assert.equal(m.tipInBounds, true, `${tag}: tooltip in viewport ${JSON.stringify(m.tip)}`);
        assert.equal(m.popInBounds, true, `${tag}: popover in viewport ${JSON.stringify(m.pop)}`);
        if (shotDir && tc.w === 375) await saveShot('mobile-375-off.png');
      }

      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await session.eval(`(() => {
        const c = window.__petQuietCtx;
        if (c) { c.petM.unmount(); c.h.destroy(); delete window.__petQuietCtx; }
        const root = document.documentElement;
        root.dir = 'ltr';
        root.dataset.theme = 'default';
        root.dataset.scheme = 'light';
        root.style.colorScheme = 'light';
        root.dataset.motion = 'full';
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });

  it('task-fw-4f60ea782c3c85ed: Agents row/pool triple-dot menu closes on 2nd tap/key, reopens on 3rd & preserves dismiss/retarget (443/375/1440)', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    const now = Date.now();
    mockAgentCalls.length = 0;
    mockCatalog = {
      models: [{ id: 'm-alpha', label: 'Model Alpha', source_plugin: 'models', provider: 'local' }],
      default_model: 'm-alpha',
      source_plugins: ['models'],
    };
    mockRolePools = {
      enabled: true,
      paused: false,
      paused_by_external_override: false,
      config_writable: true,
      pools: [
        {
          role: 'worker', lifecycle: 'scoped', scope: 'task', binding: 'task_claim',
          active_count: 0, max_concurrent: 4, active_principals: [],
          effective_model: 'm-alpha', config_writable: true, model_editable: true,
        },
        {
          role: 'reviewer', lifecycle: 'scoped', scope: 'task', binding: 'task_review',
          active_count: 0, max_concurrent: 3, active_principals: [],
          effective_model: 'm-alpha', config_writable: true, model_editable: true,
        },
      ],
    };
    const nodes = [
      {
        id: 'agent:lead', owner: 'agent:lead', tags: ['actor', 'agent', 'role:lead', 'standing'],
        body: { spec: { role: 'lead', model: 'm-alpha' }, meta: { status: 'idle' }, heartbeat_ms: now - 1_000 },
        version: 1, created_at: now - 60_000, updated_at: now - 1_000, deleted: false,
      },
    ];
    const workerBtnSel = '[data-action="agent-menu"][data-pool-role="worker"]';
    const leadBtnSel = '[data-action="agent-menu"][data-agent-id="lead"]';
    const menuSel = 'imp-menu[data-part="agent-row-menu"]';
    const tapOrClick = async (sel: string, touch: boolean, xf = 0.5, yf = 0.5): Promise<void> => {
      const pt = await session.eval<{ x: number; y: number } | null>(`(() => {
        const el = document.querySelector(${JSON.stringify(sel)});
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 ? { x: r.left + r.width * ${xf}, y: r.top + r.height * ${yf} } : null;
      })()`);
      assert.ok(pt, `visible target missing: ${sel}`);
      if (touch) {
        await session.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: pt.x, y: pt.y, id: 1 }] });
        await new Promise((r) => setTimeout(r, 25));
        await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      } else {
        await session.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
        await session.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        await session.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      }
      await session.eval('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    };
    const snap = () => session.eval<{
      open: boolean; trigger: string | null; anc: string; wExp: string | null; lExp: string | null;
      focus: string; focusItem: string | null; menuInert: boolean; menuPe: string;
      stuckOutside: boolean; firstLabel: string; search: string; log: boolean[];
    }>(`(() => {
      const { host, log } = window.__t4f60;
      const m = host.querySelector(${JSON.stringify(menuSel)});
      const w = host.querySelector(${JSON.stringify(workerBtnSel)});
      const l = host.querySelector(${JSON.stringify(leadBtnSel)});
      const ae = document.activeElement;
      const list = host.querySelector('imp-list.swarm-agents-list');
      return {
        open: Boolean(m?.open),
        trigger: m?.getAttribute('trigger') ?? null,
        anc: m?.anchor === w ? 'worker' : m?.anchor === l ? 'lead' : (m?.anchor ? 'other' : 'none'),
        wExp: w?.getAttribute('aria-expanded') ?? null,
        lExp: l?.getAttribute('aria-expanded') ?? null,
        focus: ae === w ? 'worker' : ae === l ? 'lead' : (m?.contains(ae) ? 'menu' : (ae?.tagName || 'none')),
        focusItem: ae?.getAttribute('data-item-id') ?? null,
        menuInert: Boolean(m?.inert),
        menuPe: m?.style.pointerEvents ?? '',
        stuckOutside: Boolean(w?.inert || l?.inert || list?.inert || w?.style.pointerEvents === 'none' || list?.style.pointerEvents === 'none'),
        firstLabel: (m?.querySelector('[role="menuitem"] .imp-menu-label')?.textContent || '').trim(),
        search: window.location.search,
        log: [...log],
      };
    })()`);

    try {
      await setViewport(session, 443, 862, true);
      await session.eval(`(async () => {
        const { createHarness } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=agents');
        const host = document.createElement('div');
        host.style.cssText = 'flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;';
        stage.append(host);
        const h = createHarness({ nodes: ${JSON.stringify(nodes)}, edges: [], now: () => ${now}, tickMs: 0 });
        const m = await h.mountWidget('swarm.agents', host, { view: 'agents' });
        await new Promise((r) => setTimeout(r, 150));
        const log = [];
        const menu = host.querySelector(${JSON.stringify(menuSel)});
        menu.addEventListener('imp-open-change', (e) => log.push(Boolean(e.detail?.open)));
        window.__t4f60 = { h, m, host, log };
      })()`);

      for (const [w, h, touch] of [[443, 862, true], [375, 812, true], [1440, 900, false]] as const) {
        const tag = `${w}x${h}`;
        await setViewport(session, w, h, touch);
        await session.send('Emulation.setTouchEmulationEnabled', touch ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
        await session.eval(`window.__t4f60.log.length = 0; new Promise((r) => setTimeout(r, 40));`);

        // 1st tap on @worker pool row's inner <imp-icon> opens menu without opening agent detail.
        const init = await snap();
        await tapOrClick(`${workerBtnSel} imp-icon`, touch);
        let st = await snap();
        assert.equal(st.open, true, `${tag}: 1st tap opens @worker menu`);
        assert.equal(st.anc, 'worker');
        assert.equal(st.wExp, 'true');
        assert.equal(st.firstLabel, 'Inspect @worker');
        assert.equal(st.menuInert, false);
        assert.equal(st.menuPe, '');
        assert.equal(st.search, '?view=agents');

        // 2nd tap on the same inner <imp-icon> closes immediately & stays closed (no double-toggle).
        await tapOrClick(`${workerBtnSel} imp-icon`, touch);
        st = await snap();
        assert.equal(st.open, false, `${tag}: 2nd tap on icon closes @worker menu`);
        assert.equal(init.trigger, 'manual', `${tag}: agent-row-menu uses trigger="manual"`);
        assert.equal(init.wExp, 'false', `${tag}: initial worker aria-expanded="false"`);
        assert.equal(init.lExp, 'false', `${tag}: initial lead aria-expanded="false"`);
        assert.equal(st.anc, 'none');
        assert.equal(st.wExp, 'false');
        assert.equal(st.focus, 'worker', `${tag}: focus restored to @worker trigger`);
        assert.equal(st.stuckOutside, false);
        await session.eval('new Promise((r) => setTimeout(r, 200))');
        assert.equal((await snap()).open, false, `${tag}: stays closed after exit`);

        // 3rd tap on padded hit edge reopens cleanly; 4th tap on edge closes; 5th rapid tap reopens.
        await tapOrClick(workerBtnSel, touch, 0.12, 0.15);
        st = await snap();
        assert.equal(st.open, true, `${tag}: 3rd tap on padded edge reopens`);
        assert.equal(st.menuInert, false);
        assert.equal(st.menuPe, '');
        assert.deepEqual(st.log, [true, false, true], `${tag}: zero duplicate toggles`);
        await tapOrClick(workerBtnSel, touch, 0.88, 0.85);
        assert.equal((await snap()).open, false, `${tag}: 4th tap on padded edge closes`);
        await tapOrClick(workerBtnSel, touch);
        st = await snap();
        assert.equal(st.open, true, `${tag}: 5th rapid tap reopens`);
        assert.equal(st.menuInert, false);
        assert.equal(st.menuPe, '');

        // Outside tap on @lead's `…` (above @worker, unobstructed) dismisses @worker only (task-135); next tap opens @lead.
        await tapOrClick(leadBtnSel, touch);
        st = await snap();
        assert.equal(st.open, false, `${tag}: 1st tap on sibling @lead dismisses @worker menu`);
        assert.equal(st.wExp, 'false');
        assert.equal(st.lExp, 'false');
        assert.equal(st.search, '?view=agents');
        await tapOrClick(leadBtnSel, touch);
        st = await snap();
        assert.equal(st.open, true, `${tag}: 2nd tap opens @lead menu`);
        assert.equal(st.anc, 'lead');
        assert.equal(st.lExp, 'true');
        assert.equal(st.firstLabel, 'Inspect @lead');

        // Outside tap on row body dismisses @lead menu without navigating into detail.
        await tapOrClick('.swarm-agent-row[data-pool-role="worker"]', touch, 0.12, 0.5);
        st = await snap();
        assert.equal(st.open, false, `${tag}: outside row tap closes menu`);
        assert.equal(st.lExp, 'false');
        assert.equal(st.stuckOutside, false);
        assert.equal(st.search, '?view=agents', `${tag}: outside tap does not select/open row`);
      }

      // Desktop 1440x900 keyboard: Enter/Space toggle, ArrowDown open, 1-step retarget, Escape, Tab, item select.
      await session.eval(`window.__t4f60.host.querySelector(${JSON.stringify(workerBtnSel)}).focus();`);
      await sendKey(session, 'Enter', 'Enter', 13);
      assert.equal((await snap()).open, true, 'Enter opens @worker menu');
      await session.eval(`window.__t4f60.host.querySelector(${JSON.stringify(workerBtnSel)}).focus();`);
      await sendKey(session, 'Enter', 'Enter', 13);
      let st = await snap();
      assert.equal(st.open, false, '2nd Enter closes @worker menu');
      assert.equal(st.wExp, 'false');
      assert.equal(st.focus, 'worker');

      await sendKey(session, ' ', 'Space', 32);
      assert.equal((await snap()).open, true, 'Space opens @worker menu');
      await session.eval(`window.__t4f60.host.querySelector(${JSON.stringify(workerBtnSel)}).focus();`);
      await sendKey(session, ' ', 'Space', 32);
      assert.equal((await snap()).open, false, '2nd Space closes @worker menu');

      await sendKey(session, 'ArrowDown', 'ArrowDown', 40);
      st = await snap();
      assert.equal(st.open, true, 'ArrowDown opens closed @worker menu');
      assert.equal(st.focusItem, 'inspect');

      // Keyboard retarget @worker -> @lead in one step; Escape closes & restores focus to @lead.
      await session.eval(`window.__t4f60.host.querySelector(${JSON.stringify(leadBtnSel)}).focus();`);
      await sendKey(session, 'Enter', 'Enter', 13);
      st = await snap();
      assert.equal(st.open, true);
      assert.equal(st.anc, 'lead');
      assert.equal(st.wExp, 'false');
      assert.equal(st.lExp, 'true');
      assert.equal(st.firstLabel, 'Inspect @lead');
      assert.equal(st.focusItem, 'inspect');
      await sendKey(session, 'Escape', 'Escape', 27);
      st = await snap();
      assert.equal(st.open, false, 'Escape closes menu');
      assert.equal(st.lExp, 'false');
      assert.equal(st.focus, 'lead', 'Escape restores focus to @lead trigger');

      // Tab closes menu and moves focus out of the menu.
      await sendKey(session, 'Enter', 'Enter', 13);
      await sendKey(session, 'Tab', 'Tab', 9);
      st = await snap();
      assert.equal(st.open, false, 'Tab closes menu');
      assert.notEqual(st.focus, 'menu');
      assert.notEqual(st.focus, 'lead');

      // Selecting "Inspect @lead" closes menu cleanly and navigates to @lead detail.
      await session.eval(`window.__t4f60.host.querySelector(${JSON.stringify(leadBtnSel)}).focus();`);
      await sendKey(session, 'Enter', 'Enter', 13);
      assert.equal((await snap()).focusItem, 'inspect');
      await session.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13, text: '\r', unmodifiedText: '\r' });
      await session.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
      await session.eval('new Promise((r) => setTimeout(r, 80))');
      st = await snap();
      assert.equal(st.open, false, 'selecting menu item closes menu');
      assert.equal(st.lExp, 'false');
      assert.equal(st.stuckOutside, false);
      assert.match(st.search, /agent=lead/);

      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => undefined);
      await session.eval(`if (window.__t4f60) { window.__t4f60.m.unmount(); window.__t4f60.h.destroy(); document.getElementById('stage').replaceChildren(); delete window.__t4f60; }`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
      mockRolePools = null;
      mockAgentCalls.length = 0;
      mockCatalog = { models: [], default_model: null, source_plugins: [] };
    }
  });

  it('task-587: live Waiting on agent queue chip countdown, working handoff, coexistence, offline, a11y/contrast & 0px overflow across 375/443/1440 LTR/RTL light/dark', async () => {
    assert.ok(cdp && server);
    const session = cdp;
    const shotDir = process.env['IMP_SCREENSHOT_TASK587_DIR']?.trim() || '';
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      const png = await session.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(png.data, 'base64'));
    };
    const excBefore = pageExceptions.length;
    const errBefore = unexpectedConsoleErrors.length;
    try {
      await setViewport(session, 1440, 900, false);
      const step1 = await session.eval<{
        texts: string[];
        labels: string[];
        hasDone: boolean;
        hasWait: boolean;
        chipH: number;
        chipFontPx: number;
        chipTabular: string;
        samePillAfterDec: boolean;
        afterDecTexts: string[];
        workingText: string;
        workingHasQueue: boolean;
        recoveredText: string;
        offlineTexts: string[];
        clearedCount: number;
      }>(`(async () => {
        window.__w4Errors.length = 0;
        const { createHarness, swarm } = window.__w4;
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        window.history.replaceState({}, '', '/?view=chat&thread=q587-1');
        const base = Date.now();
        let clock = base;
        const wait = (ms) => new Promise((r) => setTimeout(r, ms));
        const frames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const settle = async (ms = 50) => { await wait(ms); await frames(); };

        const mkMsg = (id, body, seq, extraTags = [], extraBody = {}) => ({
          id, tags: ['message', 'channel:main', ...extraTags], owner: 'human:jdoe',
          body: { body, author: 'human:jdoe', created_at: base - 60_000 + seq * 1_000, seq, ...extraBody },
          version: 1, created_at: base - 60_000 + seq * 1_000, updated_at: base - 60_000 + seq * 1_000, deleted: false,
        });
        const mkAgent = (id, meta = {}, offline = false) => ({
          id: 'agent:' + id,
          tags: ['actor', 'agent', 'role:lead', ...(offline ? ['offline'] : [])],
          owner: 'agent:' + id,
          body: { id, name: id, role: 'lead', ...(offline ? { offline: true } : {}), heartbeat_ms: clock - 100, meta },
          version: 1, created_at: base - 120_000, updated_at: clock - 100, deleted: false,
        });
        const mkWake = (wakes, ver = 1) => ({
          id: 'state:store:swarm.attention.wake.agent_lead',
          tags: ['state', 'swarm_wake'], owner: 'store',
          body: { target: 'agent:lead', wakes },
          version: ver, created_at: clock, updated_at: clock, deleted: false,
        });

        const busyRoot = mkMsg('q587-busy', 'Active primary thread @lead', 1);
        const m1 = {
          ...mkMsg('q587-1', 'First queued follow-up on done thread', 2, ['waiting:human:jdoe']),
          waiting_on: [{ wait_target: 'human:jdoe', kind: 'human', id: 'jdoe', since_ms: base - 40_000 }],
        };
        const m2 = mkMsg('q587-2', 'Second queued message for @lead', 3);
        const m3 = mkMsg('q587-3', 'Third queued message for @lead', 4);
        const r1 = mkMsg('q587-r1', 'Thread reply queued behind', 5, [], { thread_id: 'q587-1', reply_to: 'q587-1' });
        const doneTask = {
          id: 'task-q587', tags: ['task', 'status:done'], owner: 'agent:lead',
          body: { title: 'Prior shipped task', status: 'done', origin_message_id: 'q587-1' },
          version: 1, created_at: base - 40_000, updated_at: base - 30_000, deleted: false,
        };
        const baseNodes = [busyRoot, m1, m2, m3, r1, doneTask];
        const baseEdges = [{ src: 'task-q587', dst: 'node:q587-1', kind: 'derived_from', created_at: base - 40_000 }];

        const busyLead = mkAgent('lead', {
          active_turn: true, active_phase: 'working', active_thread: 'q587-busy', active_node: 'q587-busy', active_turn_started_ms: base - 5_000,
        });
        const threeWakes = mkWake([
          { node_id: 'q587-1', source_seq: 10, at_ms: base - 4_000, human: true, queued_at_ms: base - 4_000 },
          { node_id: 'q587-2', source_seq: 11, at_ms: base - 3_000, human: true, queued_at_ms: base - 3_000 },
          { node_id: 'q587-3', source_seq: 12, at_ms: base - 2_000, human: true, queued_at_ms: base - 2_000 },
        ], 1);

        const h = createHarness({
          nodes: [...baseNodes, busyLead, threeWakes],
          edges: baseEdges, now: () => clock, staleAfterMs: 120_000, pendingWakeTtlMs: 30_000, tickMs: 0,
        });

        const shell = document.createElement('div');
        shell.style.cssText = 'display:flex;flex-direction:column;inline-size:100%;block-size:100%;min-block-size:0;background:var(--imp-surface-1);';
        const chatBox = document.createElement('div');
        chatBox.style.cssText = 'flex:1 1 auto;min-block-size:0;inline-size:100%;';
        const feedSlot = document.createElement('div');
        const threadSlot = document.createElement('div');
        shell.append(chatBox);
        stage.append(shell);

        const ac = new AbortController();
        const resp = swarm.attachResponsiveChatStage({ container: chatBox, feedSlot, threadSlot, signal: ac.signal, onRequestCloseThread: () => {} });
        resp.sync('q587-1', 1440);
        const fm = await h.mountWidget('swarm.feed', feedSlot, { view: 'chat', thread: 'q587-1', selfId: 'jdoe' });
        const tm = await h.mountWidget('swarm.thread', threadSlot, { view: 'chat', thread: 'q587-1', selfId: 'jdoe' });
        await settle(100);

        const pillOf = (id) => feedSlot.querySelector('article[data-message-id="' + id + '"] [data-part="agent-queue-pill"]');
        const texts = ['q587-1', 'q587-2', 'q587-3'].map((id) => pillOf(id)?.textContent ?? '');
        const labels = ['q587-1', 'q587-2', 'q587-3'].map((id) => pillOf(id)?.getAttribute('aria-label') ?? '');
        const art1 = feedSlot.querySelector('article[data-message-id="q587-1"]');
        const hasDone = Boolean(art1?.querySelector('.swarm-prov-pill'));
        const hasWait = Boolean(art1?.querySelector('.swarm-wait-pill'));
        const p2Before = pillOf('q587-2');
        const p2Rect = p2Before.getBoundingClientRect();
        const p2Cs = getComputedStyle(p2Before);
        const chipH = p2Rect.height;
        const chipFontPx = parseFloat(p2Cs.fontSize);
        const chipTabular = p2Cs.fontVariantNumeric;

        // Promote q587-1 into active_nodes -> q587-1 switches to working (queue chip gone), q587-2/3 decrement in place.
        const steeredLead = mkAgent('lead', {
          active_turn: true, active_phase: 'working', active_thread: 'q587-busy',
          active_node: 'q587-busy', active_nodes: ['q587-busy', 'q587-1'], active_turn_started_ms: base - 5_000,
        });
        h.state.setNodes([...baseNodes, steeredLead, threeWakes]);
        await settle(80);
        const samePillAfterDec = pillOf('q587-2') === p2Before;
        const afterDecTexts = ['q587-2', 'q587-3'].map((id) => pillOf(id)?.textContent ?? '');
        const status1 = feedSlot.querySelector('article[data-message-id="q587-1"] .swarm-entry-status');
        const workingText = status1 && !status1.hidden ? (status1.textContent ?? '') : '';
        const workingHasQueue = Boolean(pillOf('q587-1'));

        // Interrupt turn (active_turn=false, unconsumed) past 30s TTL -> flips back to Waiting on agent.
        clock = base + 40_000;
        const idleLead = mkAgent('lead', { active_turn: false });
        h.state.setNodes([...baseNodes, idleLead, threeWakes]);
        await settle(80);
        const recoveredText = pillOf('q587-1')?.textContent ?? '';

        // Offline target -> shows offline + N ahead.
        const offLead = mkAgent('lead', { active_turn: false }, true);
        h.state.setNodes([...baseNodes, offLead, threeWakes]);
        await settle(80);
        const offlineTexts = ['q587-1', 'q587-2'].map((id) => pillOf(id)?.textContent ?? '');

        // Clear wakes -> mounted queue chips clear cleanly.
        h.state.setNodes([...baseNodes, offLead]);
        await settle(80);
        const clearedCount = feedSlot.querySelectorAll('[data-part="agent-queue-pill"]').length;

        // Restore busy queued state for responsive/theme/RTL screenshot audit.
        clock = base;
        h.state.setNodes([...baseNodes, busyLead, threeWakes]);
        await settle(80);

        window.__t587 = {
          h, fm, tm, ac, resp, stage, feedSlot, threadSlot,
          prevTheme: document.documentElement.dataset.theme ?? 'default',
          prevScheme: document.documentElement.dataset.scheme ?? 'light',
          prevDir: document.documentElement.dir ?? '',
          settle,
        };
        return {
          texts, labels, hasDone, hasWait, chipH, chipFontPx, chipTabular,
          samePillAfterDec, afterDecTexts, workingText, workingHasQueue,
          recoveredText, offlineTexts, clearedCount,
        };
      })()`);

      assert.deepEqual(step1.texts, [
        'Waiting on agent \u00b7 next',
        'Waiting on agent \u00b7 1 ahead',
        'Waiting on agent \u00b7 2 ahead',
      ]);
      assert.match(step1.labels[0]!, /@lead/);
      assert.match(step1.labels[2]!, /@lead.*2 messages ahead/);
      assert.equal(step1.hasDone, true, 'Done provenance pill coexists with queue chip');
      assert.equal(step1.hasWait, true, 'waiting:* pill coexists with queue chip');
      assert.ok(step1.chipH >= 20 && step1.chipH <= 24.5, `queue chip height ${step1.chipH}px must be 20..24px`);
      assert.ok(step1.chipFontPx >= 11, `queue chip font-size ${step1.chipFontPx}px must be >= 11px`);
      assert.match(step1.chipTabular, /tabular-nums/);
      assert.equal(step1.samePillAfterDec, true, 'preserveDom keeps exact pill node on countdown');
      assert.deepEqual(step1.afterDecTexts, ['Waiting on agent \u00b7 next', 'Waiting on agent \u00b7 1 ahead']);
      assert.equal(step1.workingText, '@lead working\u2026');
      assert.equal(step1.workingHasQueue, false, 'working message hides Waiting on agent chip');
      assert.equal(step1.recoveredText, 'Waiting on agent \u00b7 next');
      assert.deepEqual(step1.offlineTexts, [
        'Waiting on agent \u00b7 offline',
        'Waiting on agent \u00b7 offline \u00b7 1 ahead',
      ]);
      assert.equal(step1.clearedCount, 0, 'empty wakeNodes clears all mounted queue chips');

      // Audit 375x812, 443x862, 1440x900 across LTR/RTL and light/dark (0px overflow + WCAG AA >= 4.5:1).
      const combos: Array<{ w: number; h: number; touch: boolean; dir: 'ltr' | 'rtl'; scheme: 'light' | 'dark'; shot?: string }> = [
        { w: 1440, h: 900, touch: false, dir: 'ltr', scheme: 'light', shot: 't587_1440x900_ltr_light' },
        { w: 1440, h: 900, touch: false, dir: 'rtl', scheme: 'dark', shot: 't587_1440x900_rtl_dark' },
        { w: 443, h: 862, touch: true, dir: 'ltr', scheme: 'dark', shot: 't587_443x862_ltr_dark' },
        { w: 375, h: 812, touch: true, dir: 'ltr', scheme: 'light', shot: 't587_375x812_ltr_light' },
        { w: 375, h: 812, touch: true, dir: 'rtl', scheme: 'light' },
      ];
      for (const tc of combos) {
        await setViewport(session, tc.w, tc.h, tc.touch);
        const geo = await session.eval<{
          docOverflow: number;
          feedOverflow: number;
          pillCount: number;
          maxPillH: number;
          minPillH: number;
          minContrast: number;
        }>(`(async () => {
          const S = window.__t587;
          document.documentElement.dir = ${JSON.stringify(tc.dir)};
          document.documentElement.dataset.scheme = ${JSON.stringify(tc.scheme)};
          S.resp.sync(${tc.w >= 1024 ? "'q587-1'" : "''"}, ${tc.w});
          await S.settle(80);
          const parseRgb = (s) => {
            const c = document.createElement('canvas');
            c.width = c.height = 1;
            const ctx = c.getContext('2d');
            ctx.fillStyle = s;
            ctx.fillRect(0, 0, 1, 1);
            const d = ctx.getImageData(0, 0, 1, 1).data;
            return [d[0], d[1], d[2], d[3] / 255];
          };
          const lum = (r, g, b) => {
            const lin = [r, g, b].map((v) => { const x = v / 255; return x <= 0.03928 ? x / 12.92 : Math.pow((x + 0.055) / 1.055, 2.4); });
            return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
          };
          const blend = (fg, bg) => [
            fg[0] * fg[3] + bg[0] * (1 - fg[3]),
            fg[1] * fg[3] + bg[1] * (1 - fg[3]),
            fg[2] * fg[3] + bg[2] * (1 - fg[3]),
          ];
          const surf = parseRgb(getComputedStyle(S.feedSlot.querySelector('.swarm-feed')).backgroundColor);
          const pills = [...S.feedSlot.querySelectorAll('[data-part="agent-queue-pill"]')];
          let minH = Infinity, maxH = 0, minContrast = Infinity;
          for (const p of pills) {
            const r = p.getBoundingClientRect();
            if (r.height < minH) minH = r.height;
            if (r.height > maxH) maxH = r.height;
            const cs = getComputedStyle(p);
            const bg = blend(parseRgb(cs.backgroundColor), surf);
            const fg = parseRgb(cs.color);
            const l1 = lum(fg[0], fg[1], fg[2]);
            const l2 = lum(bg[0], bg[1], bg[2]);
            const cr = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
            if (cr < minContrast) minContrast = cr;
          }
          const feedEl = S.feedSlot.querySelector('.swarm-feed');
          return {
            docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            feedOverflow: feedEl.scrollWidth - feedEl.clientWidth,
            pillCount: pills.length,
            minPillH: minH,
            maxPillH: maxH,
            minContrast,
          };
        })()`);
        assert.ok(geo.pillCount >= 3, `${tc.w}x${tc.h} ${tc.dir} ${tc.scheme}: expected >=3 pills, got ${geo.pillCount}`);
        assert.ok(geo.docOverflow <= 0, `${tc.w}x${tc.h} ${tc.dir} ${tc.scheme}: docOverflow=${geo.docOverflow}`);
        assert.ok(geo.feedOverflow <= 0, `${tc.w}x${tc.h} ${tc.dir} ${tc.scheme}: feedOverflow=${geo.feedOverflow}`);
        assert.ok(geo.minPillH >= 20 && geo.maxPillH <= 24.5, `${tc.w}x${tc.h}: pillH [${geo.minPillH}, ${geo.maxPillH}]`);
        assert.ok(geo.minContrast >= 4.5, `${tc.w}x${tc.h} ${tc.scheme}: WCAG AA contrast ${geo.minContrast.toFixed(2)} < 4.5`);
        if (tc.shot) await saveShot(tc.shot);
      }

      assert.deepEqual(pageExceptions.slice(excBefore), []);
      assert.deepEqual(unexpectedConsoleErrors.slice(errBefore), []);
    } finally {
      await session.eval(`(() => {
        const S = window.__t587;
        if (!S) return;
        document.documentElement.dataset.theme = S.prevTheme;
        document.documentElement.dataset.scheme = S.prevScheme;
        document.documentElement.dir = S.prevDir;
        S.fm.unmount(); S.tm.unmount(); S.ac.abort(); S.h.destroy(); S.stage.replaceChildren();
        delete window.__t587;
      })()`).catch(() => undefined);
      await setViewport(session, 1280, 800, false);
    }
  });
});
