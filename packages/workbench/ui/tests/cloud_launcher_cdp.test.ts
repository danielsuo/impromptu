// Headless-Chrome CDP verification for Settings -> Cloud & Migration and the 4-step Cloud
// Launcher drawer across 375/443/767/768/1024c/1024f/1440 + 600px container, dark/light,
// RTL, forced-colors, meter formatting, keyboard imp-action, and density budgets.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  auditFocusVisible,
  auditLayoutDensity,
  type DensityCdpEval,
} from '../../../../clients/web/tests/density_audit.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_SHOTS_DIR']?.trim() || process.env['IMP_SAVE_SCREENSHOTS']?.trim() || '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-cloud';

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MH = MANIFEST.asset_manifest_hash;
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
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildHtml(origin: string): string {
  const base = `${origin}/assets/${MH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const k of Object.keys(MANIFEST.assets)) {
    if (k.startsWith('ui/core/') && k.endsWith('.js')) {
      const r = k.slice('ui/core/'.length);
      imports[`@imp/core/${r}`] = `${base}/core/${r}`;
      imports[`@imp/core/${r.slice(0, -3)}`] = `${base}/core/${r}`;
    } else if (k.startsWith('ui/components/') && k.endsWith('.js')) {
      const r = k.slice('ui/components/'.length);
      imports[`@imp/components/${r}`] = `${base}/components/${r}`;
      imports[`@imp/components/${r.slice(0, -3)}`] = `${base}/components/${r}`;
    }
  }
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `<link rel="stylesheet" href="${base}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-contrast="normal" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="1111222233334444">
<meta name="imp-asset-manifest" content="1111222233334444">
<link rel="stylesheet" href="${base}/theme.css">
<link rel="stylesheet" href="${base}/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="${base}/theme/themes/warm-paper.css">
<link rel="stylesheet" href="${base}/boot.css">
${compCss}
${wbCss}
<style nonce="${NONCE}">html, body, #host { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; }</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="host"></div>
<script type="module" nonce="${NONCE}">
import { signal } from '@imp/core/reactive.js';
import * as themeMod from '@imp/theme';
import * as settingsMod from '@plugin/workbench/settings.js';
import * as cloudMod from '@plugin/workbench/cloud_launcher.js';
import * as topbarMod from '@plugin/workbench/topbar.js';
import * as onboardingMod from '@plugin/workbench/provider_onboarding.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = { signal, themeMod, settingsMod, cloudMod, topbarMod, onboardingMod };
window.__ready = true;
</script>
</body>
</html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  evalJs<T>(expr: string): Promise<T>;
  close(): void;
}

interface ContrastPair {
  readonly selector: string;
  readonly fg: string;
  readonly bg: string;
  readonly expectedToken: string;
  readonly expectedRgba: string;
  readonly ratio: number;
}

interface CloudAuditMetrics {
  readonly overflow: number;
  readonly secOverflow: number;
  readonly hiddenLeaks: readonly string[];
  readonly clippedPlaceholders: readonly string[];
  readonly missingLabels: readonly string[];
  readonly primaryCount: number;
  readonly minFontPx: number;
  readonly smallHits: readonly string[];
  readonly hitOverlaps: readonly string[];
  readonly switchWrapped: boolean;
  readonly paddingTopPx: number;
  readonly monoMargins: readonly string[];
  readonly summaryDisplays: readonly string[];
  readonly stepCols: number;
  readonly segCols: number;
  readonly targetInputWidthRatio: number;
  readonly maxButtonHeight: number;
}

interface MeterAudit {
  readonly part: string;
  readonly headerCount: number;
  readonly manualHeadCount: number;
  readonly valueText: string;
  readonly labelText: string;
  readonly status: string;
  readonly overflowPx: number;
}

describe('Settings -> Cloud & Migration & Launcher Drawer CDP (EC1-EC5)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  let densityCdp: DensityCdpEval;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data:;`,
        });
        res.end(buildHtml(origin));
        return;
      }
      if (u === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      let fp: string | null = null;
      if (u.startsWith(`/assets/${MH}/`)) {
        fp = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
      } else if (u.startsWith('/plugin-assets/workbench/')) {
        const rel = u.slice('/plugin-assets/workbench/'.length);
        const dir = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
        const cand = resolve(dir, rel);
        if (cand.startsWith(`${dir}/`) && existsSync(cand)) fp = cand;
      }
      if (fp && existsSync(fp)) {
        res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
        res.end(readFileSync(fp));
        return;
      }
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-cloud-cdp-'));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        `--user-data-dir=${tmpDir}`,
        '--remote-debugging-port=0',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 20_000);
      chr.stderr?.on('data', (c) => {
        buf += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) { clearTimeout(t); res(m[1]!); }
      });
    });
    const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'Chrome must expose a page target');
    const ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise<void>((r, rej) => {
      ws.addEventListener('open', () => r(), { once: true });
      ws.addEventListener('error', rej, { once: true });
    });
    let seq = 0;
    const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: Record<string, unknown>;
        error?: { message?: string };
      };
      if (m.id !== undefined) {
        const p = pending.get(m.id);
        if (!p) return;
        pending.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        pageErrors.push(JSON.stringify(m.params?.['exceptionDetails'] ?? m.params));
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        consoleErrors.push(JSON.stringify(m.params['args']));
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const evalJs = async <T>(expr: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
      return (r['result'] as { value: T }).value;
    };
    cdp = { send, evalJs, close: () => ws.close() };
    densityCdp = { eval: evalJs, send };
    await Promise.all([send('Page.enable'), send('Runtime.enable')]);
  });

  after(async () => {
    cdp?.close();
    if (chr && chr.exitCode === null) {
      chr.kill('SIGTERM');
      await Promise.race([new Promise((r) => chr.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
      if (chr.exitCode === null) chr.kill('SIGKILL');
    }
    if (srv) await new Promise<void>((r) => srv.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  async function setViewport(
    width: number,
    height: number,
    coarse: boolean,
    dpr = 1,
    theme: 'terminal-one-dark' | 'default' = 'terminal-one-dark',
    colorScheme: 'dark' | 'light' = 'dark',
    dir: 'ltr' | 'rtl' = 'ltr',
    hostWidthPx?: number,
  ): Promise<void> {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile: coarse });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: coarse });
    await cdp.evalJs(`(async () => {
      const { themeMod } = window.__mod;
      themeMod.setTheme({ theme: ${JSON.stringify(theme)} }, { persist: false });
      themeMod.setUserPrefs({ theme: ${JSON.stringify(theme)}, colorScheme: ${JSON.stringify(colorScheme)} });
      document.documentElement.dir = ${JSON.stringify(dir)};
      const host = document.getElementById('host');
      if (host) {
        if (${hostWidthPx ?? 0} > 0) {
          host.style.inlineSize = ${JSON.stringify(hostWidthPx ? `${hostWidthPx}px` : '')};
        } else {
          host.style.removeProperty('inline-size');
        }
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  }

  async function waitDrawerSettled(): Promise<void> {
    await cdp.evalJs(`(async () => {
      const deadline = Date.now() + 1500;
      while (Date.now() < deadline) {
        const drw = document.querySelector('[data-part="cloud-launcher-drawer"]');
        if (!drw) break;
        const st = drw.dataset.state;
        if (st !== 'entering' && st !== 'exiting') break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  }

  async function saveShot(name: string): Promise<void> {
    if (!SHOT_DIR) return;
    await waitDrawerSettled();
    await cdp.evalJs(`(async () => {
      document.querySelectorAll('imp-toast').forEach((t) => t.remove());
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(shot['data']), 'base64'));
  }

  async function dispatchKey(key: string, code: string, vk: number): Promise<void> {
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyDown',
      key,
      code,
      windowsVirtualKeyCode: vk,
      nativeVirtualKeyCode: vk,
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key,
      code,
      windowsVirtualKeyCode: vk,
      nativeVirtualKeyCode: vk,
    });
    await cdp.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  }

  async function loadPageAndMountSettings(mode: 'populated' | 'idle' | 'error' | 'loading' | 'post_cutover' = 'populated'): Promise<void> {
    await cdp.send('Page.navigate', { url: `${origin}/` });
    await cdp.evalJs(`(async () => {
      while (!window.__ready) await new Promise((r) => setTimeout(r, 15));
    })()`);
    await cdp.evalJs(`(async () => {
      const { signal, settingsMod } = window.__mod;
      const mode = ${JSON.stringify(mode)};
      const DIGEST = 'sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b';
      const MIB = 1024 * 1024;
      const healthSnap = {
        schema_version: 1,
        full_metrics: true,
        sampled_at_utc: '2026-12-28T06:00:00Z',
        backend: 'postgres',
        cloud_provider: 'gcp',
        connect_mode: 'tailscale',
        ingress_mode: 'tailscale',
        postgres_mode: 'local',
        postgres_pool: { schema: 'public', scope: 'default', max_connections: 12, statement_cache_capacity: 64, listen: true },
        free_tier_expires_months: 12,
        free_tier_expiry: { expires_months: 12, days_remaining: 18, notice_active: true, dismissible: true, dismissed: false },
        mem_total_bytes: 137_438_953_472,
        mem_used_bytes: 68_719_476_736,
        swap_total_bytes: 0,
        swap_used_bytes: 0,
        zram_active: false,
        disk_total_bytes: 2_000_000_000_000,
        disk_used_bytes: 1_500_000_000_000,
        egress_month: '2026-12',
        egress_used_bytes: 920 * MIB,
        egress_cap_bytes: 1024 * MIB,
        egress_warning_bytes: 750 * MIB,
        egress_conserve_bytes: 900 * MIB,
        egress_state: 'conserve',
        egress_conserve_enabled: true,
        egress_conserve_active: true,
        reboot_required: true,
        last_backup_utc: '2026-12-28T05:00:00Z',
      };
      const mirrorSnap = {
        schema_version: 1,
        mirror_id: 'mir_cdp_1',
        phase: 'tailing',
        source: { kind: 'sqlite', uri: 'sqlite:///var/lib/impromptu/store.db', head_seq: 48210 },
        target: { kind: 'https', uri: 'https://imp.example.ts.net', head_seq: 48207 },
        snapshot_progress_pct: 100,
        lag_events: 3,
        lag_ms: 1200,
        bytes_synced: 68_719_476_736,
        include_blobs: true,
        redact_secrets: false,
        cutover_eligible: false,
        counts: { active_nodes: 1280, deleted_nodes: 14, edges: 3420, table_rows: 8900, blobs: 64 },
        parity: {
          algorithm: 'sha256',
          verified_at_seq: 48210,
          source_digest: DIGEST,
          target_digest: DIGEST,
          match: true,
          mismatch_sections: [],
          sections: {
            nodes: DIGEST,
            edges: DIGEST,
            table_rows: DIGEST,
            blobs: DIGEST,
            events: DIGEST,
            policy_nodes: DIGEST,
            ac_protocol_nodes: DIGEST,
          },
        },
      };
      const postCutoverMig = {
        ok: true,
        status: 'completed',
        step: 8,
        target_url: 'https://imp.example.ts.net',
        fence_seq: 48210,
        promoted_seq: 48211,
        target_head_seq: 48211,
        read_only_fenced: true,
      };
      const state = {
        health: healthSnap,
        mirror: mode === 'populated' || mode === 'post_cutover' ? mirrorSnap : null,
        migration: mode === 'post_cutover' ? postCutoverMig : null,
        startCalls: 0,
        cutoverCalls: 0,
        sseEmit: null,
        resolvePendingHealth: null,
      };
      window.__cloudState = state;
      const cloudApi = {
        getHealth: async () => {
          if (mode === 'error') throw new Error('Cloud health endpoint unreachable (503).');
          if (mode === 'loading') {
            return await new Promise((res) => { state.resolvePendingHealth = () => res(state.health); });
          }
          return state.health;
        },
        patchHealth: async (req) => {
          state.health = {
            ...state.health,
            ...(req.egress_conserve_enabled !== undefined ? { egress_conserve_enabled: req.egress_conserve_enabled } : {}),
            ...(req.dismiss_free_tier_notice ? { free_tier_expiry: { ...state.health.free_tier_expiry, dismissed: true, notice_active: false } } : {}),
          };
          return state.health;
        },
        probeTarget: async (targetUrl) => ({
          target_url: targetUrl,
          ready: true,
          readyz_status: 200,
          hello_status: 200,
          store_ok: true,
          instance_id: 'inst_cdp_1',
          store_uid: 'suid_cdp_1',
        }),
        connectTarget: async (req) => ({
          target_url: req.target_url,
          instance_id: 'inst_cdp_1',
          store_uid: 'suid_cdp_1',
          secret_key: 'cloud_target_inst_cdp_1',
          connected_at_utc: '2026-12-28T06:00:00Z',
        }),
        getMirrorStatus: async () => state.mirror,
        startMirror: async () => { state.startCalls++; return state.mirror ?? mirrorSnap; },
        stopMirror: async () => {
          if (state.mirror) state.mirror = { ...state.mirror, phase: 'stopped', cutover_eligible: false };
          return state.mirror;
        },
        getMigrationStatus: async () => state.migration,
        planMigration: async () => ({
          ok: true,
          eligible: true,
          source: 'sqlite:///var/lib/impromptu/store.db',
          target: 'https://imp.example.ts.net',
          head_seq: 48210,
          parity_digest: DIGEST,
          active_turn_count: 0,
          drain_timeout_secs: 15,
          rollback_mode: 'source-resume',
        }),
        cutoverMigration: async () => { state.cutoverCalls++; state.migration = postCutoverMig; return postCutoverMig; },
        rollbackMigration: async () => { state.migration = { ok: true, status: 'rolled_back', rolled_back: true, read_only_fenced: false }; return state.migration; },
        subscribeEvents: (onEv) => { state.sseEmit = onEv; return () => {}; },
      };

      const snap = signal({
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: false,
        unmodeledSections: [],
        sections: [
          {
            id: 'general',
            category: 'general',
            title: 'General',
            order: 0,
            fields: [],
          },
        ],
      });
      const ac = new AbortController();
      window.__cloudAc = ac;
      const q = signal('');
      const modOnly = signal(false);
      const sec = signal('cloud');
      settingsMod.mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: 'h1', exists: true }),
          patchSettings: async () => ({ ok: true, snapshot: snap.peek(), changedPaths: [], requiresRestart: [] }),
          requestRestart: async () => false,
        },
        snapshot: snap,
        query: q,
        setQuery: (v) => q.set(v),
        modifiedOnly: modOnly,
        setModifiedOnly: (v) => modOnly.set(v),
        section: sec,
        setSection: (v) => sec.set(v),
        cloud: {
          api: cloudApi,
          getApprovedBy: () => 'alice',
          onOpenLauncher: (step) => { window.__lastLauncherOpenStep = step; },
        },
        signal: ac.signal,
      });

      const deadline = Date.now() + 4000;
      while (Date.now() < deadline) {
        const root = document.querySelector('[data-part="cloud-settings"]');
        if (root) {
          if (mode === 'loading') break;
          if (mode === 'error' && root.querySelector('[data-part="cloud-health-error"]')) break;
          if (mode !== 'error' && root.querySelector('[data-part="cloud-meter-ram"]')) break;
        }
        await new Promise((r) => setTimeout(r, 20));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  }

  async function measureCloud(scopeSelector: string): Promise<CloudAuditMetrics> {
    return cdp.evalJs<CloudAuditMetrics>(`(() => {
      const de = document.documentElement;
      const scope = document.querySelector(${JSON.stringify(scopeSelector)});
      if (!scope) throw new Error('missing scope: ' + ${JSON.stringify(scopeSelector)});

      const isVis = (el) => {
        if (!(el instanceof Element)) return false;
        if (el.closest('[inert]')) return false;
        const closed = el.closest('details:not([open])');
        if (closed) {
          const sum = el.closest('summary');
          if (!sum || sum.parentElement !== closed) return false;
        }
        for (let c = el; c && c !== de; c = c.parentElement) {
          const cs = getComputedStyle(c);
          if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        }
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };

      const hiddenLeaks = [];
      for (const el of scope.querySelectorAll('[hidden]:not([hidden="until-found"])')) {
        const cs = getComputedStyle(el);
        if (cs.display === 'none') continue;
        let ancHidden = false;
        for (let c = el.parentElement; c && c !== de; c = c.parentElement) {
          if (getComputedStyle(c).display === 'none') { ancHidden = true; break; }
        }
        if (!ancHidden) hiddenLeaks.push((el.dataset.part || el.tagName) + ':' + cs.display);
      }

      const canvas = document.createElement('canvas');
      const ctx = canvas.getContext('2d');
      const clippedPlaceholders = [];
      const missingLabels = [];
      for (const inp of scope.querySelectorAll('imp-input')) {
        if (!isVis(inp)) continue;
        const inner = inp.querySelector('input');
        const ph = inner?.getAttribute('placeholder') || inp.getAttribute('placeholder') || '';
        if (inner && ph && ctx) {
          const cs = getComputedStyle(inner);
          ctx.font = cs.font || (cs.fontWeight + ' ' + cs.fontSize + ' ' + cs.fontFamily);
          const textW = ctx.measureText(ph).width;
          const availW = inner.clientWidth;
          if (textW > availW + 1) {
            clippedPlaceholders.push((inp.dataset.part || 'input') + ':' + Math.round(textW) + '>' + Math.round(availW) + '("' + ph + '")');
          }
        }
        const field = inp.closest('.imp-wb-cloud-field, imp-field');
        const lbl = field?.querySelector('label, .imp-wb-cloud-label, [data-part="label"]');
        if (!(lbl && isVis(lbl) && lbl.textContent.trim().length > 0)) {
          missingLabels.push(inp.dataset.part || 'imp-input');
        }
      }

      const primaryCount = [...scope.querySelectorAll('imp-button[variant="primary"]')].filter(isVis).length;

      let minFontPx = 999;
      for (const el of scope.querySelectorAll('*')) {
        if (!isVis(el)) continue;
        const hasText = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim().length > 0);
        if (!hasText) continue;
        minFontPx = Math.min(minFontPx, parseFloat(getComputedStyle(el).fontSize));
      }

      const interactive = [
        ...scope.querySelectorAll('.imp-wb-cloud-step-btn, .imp-wb-cloud-seg-btn, .imp-wb-cloud-cta, .imp-wb-cloud-link, .imp-wb-cloud-details > summary, imp-button, imp-input, imp-select, imp-switch, imp-checkbox'),
      ].filter(isVis);
      const smallHits = [];
      const hitOverlaps = [];
      let maxButtonHeight = 0;
      for (let i = 0; i < interactive.length; i++) {
        const el = interactive[i];
        const r = el.getBoundingClientRect();
        if (el.tagName === 'IMP-BUTTON' || el.classList.contains('imp-wb-cloud-step-btn')) {
          maxButtonHeight = Math.max(maxButtonHeight, Math.round(r.height));
        }
        if (r.width < 43.5 || r.height < 43.5) {
          smallHits.push((el.dataset.action || el.dataset.part || el.className || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
        }
        for (let j = i + 1; j < interactive.length; j++) {
          const el2 = interactive[j];
          if (el.contains(el2) || el2.contains(el)) continue;
          const r2 = el2.getBoundingClientRect();
          const ox = Math.min(r.right, r2.right) - Math.max(r.left, r2.left);
          const oy = Math.min(r.bottom, r2.bottom) - Math.max(r.top, r2.top);
          if (ox > 1 && oy > 1) {
            hitOverlaps.push((el.dataset.action || el.dataset.part || el.tagName) + 'x' + (el2.dataset.action || el2.dataset.part || el2.tagName));
          }
        }
      }

      let switchWrapped = false;
      const sw = scope.querySelector('[data-part="cloud-egress-conserve-toggle"]');
      if (sw && isVis(sw)) {
        const row = sw.parentElement;
        const lbl = row?.querySelector('.imp-wb-cloud-copy');
        if (lbl && isVis(lbl)) {
          const sr = sw.getBoundingClientRect();
          const lr = lbl.getBoundingClientRect();
          if (sr.top >= lr.bottom - 1) switchWrapped = true;
        }
      }

      const cloudRoot = scope.matches('.imp-wb-cloud') ? scope : scope.querySelector('.imp-wb-cloud');
      const paddingTopPx = cloudRoot ? Math.round(parseFloat(getComputedStyle(cloudRoot).paddingTop) || 0) : 0;
      const monoMargins = [...scope.querySelectorAll('.imp-wb-cloud-mono')].filter(isVis).map((m) => {
        const cs = getComputedStyle(m);
        return cs.marginTop + '/' + cs.marginBottom;
      });
      const summaryDisplays = [...scope.querySelectorAll('.imp-wb-cloud-details > summary')].filter(isVis).map((s) => getComputedStyle(s).display);

      const stepper = scope.querySelector('.imp-wb-cloud-steps');
      const stepCols = stepper && isVis(stepper)
        ? getComputedStyle(stepper).gridTemplateColumns.trim().split(/\\s+/).filter(Boolean).length
        : 0;
      const seg = [...scope.querySelectorAll('.imp-wb-cloud-seg')].find(isVis);
      const segCols = seg
        ? getComputedStyle(seg).gridTemplateColumns.trim().split(/\\s+/).filter(Boolean).length
        : 0;

      const tInp = scope.querySelector('[data-part="cloud-settings-target-input"], [data-part="cloud-target-input"]');
      let targetInputWidthRatio = 0;
      if (tInp && isVis(tInp) && tInp.parentElement) {
        const ir = tInp.getBoundingClientRect();
        const pr = tInp.parentElement.getBoundingClientRect();
        targetInputWidthRatio = pr.width > 0 ? Math.round((ir.width / pr.width) * 100) / 100 : 0;
      }

      const overflow = Math.max(0, Math.round(de.scrollWidth - de.clientWidth));
      const secOverflow = Math.max(0, Math.round(scope.scrollWidth - scope.clientWidth));
      return {
        overflow,
        secOverflow,
        hiddenLeaks,
        clippedPlaceholders,
        missingLabels,
        primaryCount,
        minFontPx: minFontPx === 999 ? 0 : Math.round(minFontPx * 10) / 10,
        smallHits,
        hitOverlaps,
        switchWrapped,
        paddingTopPx,
        monoMargins,
        summaryDisplays,
        stepCols,
        segCols,
        targetInputWidthRatio,
        maxButtonHeight,
      };
    })()`);
  }

  async function measureContrast(scopeSelector: string): Promise<{
    readonly undefinedTokens: readonly string[];
    readonly pairs: readonly ContrastPair[];
  }> {
    return cdp.evalJs(`(() => {
      const rootCs = getComputedStyle(document.documentElement);
      const undefinedTokens = [];
      const seen = new Set();
      for (const sh of document.adoptedStyleSheets) {
        let css = '';
        try { css = [...sh.cssRules].map((r) => r.cssText).join('\\n'); } catch {}
        if (!css.includes('imp-wb-cloud')) continue;
        for (const m of css.matchAll(/var\\((--imp-[a-z0-9-]+)\\)/gi)) {
          const tok = m[1];
          if (seen.has(tok)) continue;
          seen.add(tok);
          if (!rootCs.getPropertyValue(tok).trim()) undefinedTokens.push(tok);
        }
      }

      const canvas = document.createElement('canvas');
      canvas.width = 1;
      canvas.height = 1;
      const ctx = canvas.getContext('2d', { willReadFrequently: true });
      const toRgba = (raw) => {
        if (!ctx || !raw || raw === 'transparent') return [0, 0, 0, 0];
        ctx.clearRect(0, 0, 1, 1);
        ctx.fillStyle = 'rgba(0,0,0,0)';
        ctx.fillStyle = raw;
        ctx.fillRect(0, 0, 1, 1);
        const d = ctx.getImageData(0, 0, 1, 1).data;
        return [d[0], d[1], d[2], d[3] / 255];
      };
      const composite = (fg, bg) => {
        const a = fg[3] + bg[3] * (1 - fg[3]);
        if (a <= 0) return [0, 0, 0, 0];
        return [
          (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
          (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
          (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
          a,
        ];
      };
      const lum = (rgba) => {
        const lin = (c) => { const s = c / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
        return 0.2126 * lin(rgba[0]) + 0.7152 * lin(rgba[1]) + 0.0722 * lin(rgba[2]);
      };
      const contrast = (fg, bg) => {
        const l1 = lum(fg), l2 = lum(bg);
        return Math.round(((Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05)) * 100) / 100;
      };
      const effBg = (el) => {
        const stack = [];
        for (let c = el; c; c = c.parentElement) {
          const b = toRgba(getComputedStyle(c).backgroundColor);
          if (b[3] > 0) stack.push(b);
          if (b[3] >= 0.995) break;
        }
        let acc = [0, 0, 0, 1];
        for (let i = stack.length - 1; i >= 0; i--) acc = composite(stack[i], acc);
        return acc;
      };
      const rgbaKey = (arr) => arr.slice(0, 3).map((v) => Math.round(v)).join(',');

      const scope = document.querySelector(${JSON.stringify(scopeSelector)});
      const pairs = [];
      const check = (sel, token) => {
        const el = scope?.querySelector(sel);
        if (!el) return;
        const r = el.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) return;
        const cs = getComputedStyle(el);
        const fg = toRgba(cs.color);
        const bg = effBg(el);
        const probe = document.createElement('span');
        probe.style.color = 'var(' + token + ')';
        document.body.append(probe);
        const exp = toRgba(getComputedStyle(probe).color);
        probe.remove();
        pairs.push({
          selector: sel,
          fg: rgbaKey(fg),
          bg: rgbaKey(bg),
          expectedToken: token,
          expectedRgba: rgbaKey(exp),
          ratio: contrast(composite(fg, bg), bg),
        });
      };
      check('.imp-wb-cloud-cta', '--imp-accent-fg');
      check('.imp-wb-cloud-link', '--imp-accent-text');
      return { undefinedTokens, pairs };
    })()`);
  }

  async function measureMeters(): Promise<readonly MeterAudit[]> {
    return cdp.evalJs(`(() => {
      const root = document.querySelector('[data-part="cloud-settings"]');
      if (!root) return [];
      const out = [];
      for (const part of ['cloud-meter-ram', 'cloud-meter-swap', 'cloud-meter-disk', 'cloud-meter-egress']) {
        const tile = root.querySelector('[data-part="' + part + '"]');
        if (!tile) continue;
        const meter = tile.querySelector('imp-meter');
        const headers = meter ? meter.querySelectorAll('[data-part="header"]') : [];
        const manualHeads = tile.querySelectorAll(':scope > .imp-wb-cloud-sb');
        const valEl = meter?.querySelector('[data-part="value"]');
        const lblEl = meter?.querySelector('[data-part="label"]');
        out.push({
          part,
          headerCount: headers.length,
          manualHeadCount: manualHeads.length,
          valueText: (valEl?.textContent || '').trim(),
          labelText: (lblEl?.textContent || '').trim(),
          status: meter?.dataset?.status || '',
          overflowPx: Math.max(0, Math.round(tile.scrollWidth - tile.clientWidth)),
        });
      }
      return out;
    })()`);
  }

  it('EC1 & EC2: contrast across themes + forced-colors, 0 undefined tokens, single-header percent meters & neutral 0 B swap', async () => {
    await loadPageAndMountSettings('populated');
    await setViewport(443, 862, true, 2, 'terminal-one-dark', 'dark', 'ltr');

    // Expand launcher cards and select AWS so both .imp-wb-cloud-cta and .imp-wb-cloud-link are visible.
    await cdp.evalJs(`(async () => {
      const btn = document.querySelector('[data-action="toggle-launcher-cards"]');
      btn.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('[data-part="cloud-provider-option"][data-provider="aws"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    for (const [theme, scheme] of [
      ['terminal-one-dark', 'dark'],
      ['default', 'light'],
      ['default', 'dark'],
    ] as const) {
      await setViewport(1440, 900, false, 1, theme, scheme, 'ltr');
      const ct = await measureContrast('[data-part="cloud-settings"]');
      assert.deepEqual(ct.undefinedTokens, [], `EC1 (${theme}/${scheme}): 0 undefined --imp-* tokens`);
      assert.equal(ct.pairs.length, 2, `EC1 (${theme}/${scheme}): both cta and link measured`);
      for (const p of ct.pairs) {
        assert.equal(p.fg, p.expectedRgba, `EC1 (${theme}/${scheme}): ${p.selector} must resolve to ${p.expectedToken}`);
        assert.ok(p.ratio >= 4.5, `EC1 (${theme}/${scheme}): ${p.selector} contrast ${p.ratio}:1 < 4.5:1`);
      }
    }
    await setViewport(1440, 900, false, 1, 'default', 'light', 'ltr');
    await saveShot('cloud_settings_1440_default_light');

    // Forced-colors check.
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'forced-colors', value: 'active' }],
    });
    const fc = await cdp.evalJs<{ ctaBorder: string; segBorder: string }>(`(() => {
      const cta = document.querySelector('.imp-wb-cloud-cta');
      const seg = document.querySelector('.imp-wb-cloud-seg-btn[aria-pressed="true"]');
      return {
        ctaBorder: cta ? getComputedStyle(cta).borderTopWidth : '0px',
        segBorder: seg ? getComputedStyle(seg).borderTopWidth : '0px',
      };
    })()`);
    assert.notEqual(fc.ctaBorder, '0px', 'EC1 forced-colors: CTA must have visible border');
    assert.notEqual(fc.segBorder, '0px', 'EC1 forced-colors: active seg-btn must have visible border');
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });

    // EC2: Large-byte & 0 B swap <imp-meter> tiles at 443px & 1440px.
    for (const [w, h, coarse] of [[443, 862, true], [1440, 900, false]] as const) {
      await setViewport(w, h, coarse, 1, 'terminal-one-dark', 'dark', 'ltr');
      const meters = await measureMeters();
      assert.equal(meters.length, 4, `EC2 (${w}): all 4 meters rendered`);
      for (const m of meters) {
        assert.equal(m.manualHeadCount, 0, `EC2 (${w}): ${m.part} must not have duplicate manual header`);
        assert.equal(m.headerCount, 1, `EC2 (${w}): ${m.part} must have 1 <imp-meter> header`);
        assert.match(m.valueText, /%$/, `EC2 (${w}): ${m.part} value "${m.valueText}" must be formatted as percent`);
        assert.equal(/\d{4,}/.test(m.valueText), false, `EC2 (${w}): ${m.part} must not display raw byte count`);
        assert.equal(m.overflowPx, 0, `EC2 (${w}): ${m.part} must have 0px overflow`);
      }
      const swap = meters.find((m) => m.part === 'cloud-meter-swap')!;
      assert.equal(swap.status, 'neutral', `EC2 (${w}): 0 B swap must have data-status="neutral", got "${swap.status}"`);
      assert.equal(swap.valueText, '0%', `EC2 (${w}): 0 B swap must display 0%`);
    }
  });

  it('EC3: 375/443/767/768/1024c/1024f/1440 + 600px container + RTL, coarse hits, placeholders & density audit', async () => {
    await loadPageAndMountSettings('populated');

    // Expand free-tier cards and select AWS so links, selects, seg-btns, CTAs & details>summary are all exercised.
    await cdp.evalJs(`(async () => {
      document.querySelector('[data-action="toggle-launcher-cards"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('[data-part="cloud-provider-option"][data-provider="aws"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    // 443x862 (owner feedback viewport) & 375x812 coarse mobile.
    for (const [name, w, h] of [['443', 443, 862], ['375', 375, 812]] as const) {
      await setViewport(w, h, true, 1, 'terminal-one-dark', 'dark', 'ltr');
      const m = await measureCloud('[data-part="cloud-settings"]');
      assert.equal(m.overflow, 0, `EC3 ${name}: 0px doc overflow`);
      assert.equal(m.secOverflow, 0, `EC3 ${name}: 0px section overflow`);
      assert.deepEqual(m.hiddenLeaks, [], `EC3 ${name}: 0 hidden leaks`);
      assert.deepEqual(m.clippedPlaceholders, [], `EC3 ${name}: 0 clipped placeholders`);
      assert.deepEqual(m.missingLabels, [], `EC3 ${name}: visible labels required`);
      assert.equal(m.switchWrapped, false, `EC3 ${name}: egress switch must not wrap onto 2nd line`);
      assert.ok(m.paddingTopPx >= 6, `EC3 ${name}: .imp-wb-cloud top padding >= 6px, got ${m.paddingTopPx}`);
      assert.ok(m.minFontPx >= 11, `EC3 ${name}: min font >= 11px, got ${m.minFontPx}`);
      assert.deepEqual(m.smallHits, [], `EC3 ${name}: coarse hits >= 44x44px`);
      assert.deepEqual(m.hitOverlaps, [], `EC3 ${name}: 0 hit overlaps`);
      assert.ok(m.summaryDisplays.every((d) => d === 'list-item'), `EC3 ${name}: <summary> keeps native list-item marker`);
      assert.ok(m.targetInputWidthRatio >= 0.95, `EC3 ${name}: narrow input full-width, got ratio ${m.targetInputWidthRatio}`);
      await saveShot(`cloud_settings_${name}_tod_dark`);
    }

    // 767px vs 768px seam.
    await setViewport(767, 900, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const m767 = await measureCloud('[data-part="cloud-settings"]');
    assert.equal(m767.segCols, 1, 'EC3 767px: mobile 1-col seg');
    assert.ok(m767.targetInputWidthRatio >= 0.95, 'EC3 767px: mobile full-width input');
    assert.deepEqual(m767.clippedPlaceholders, [], 'EC3 767px: 0 clipped placeholders');

    await setViewport(768, 1024, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const m768 = await measureCloud('[data-part="cloud-settings"]');
    assert.equal(m768.overflow, 0, 'EC3 768px: 0px overflow');
    assert.equal(m768.segCols, 2, 'EC3 768px: transitions cleanly to 2-col seg');
    assert.ok(m768.targetInputWidthRatio < 0.9, `EC3 768px: transitions to inline row, got ratio ${m768.targetInputWidthRatio}`);
    assert.deepEqual(m768.clippedPlaceholders, [], 'EC3 768px: 0 clipped placeholders');
    assert.deepEqual(m768.smallHits, [], 'EC3 768px coarse: >= 44x44px hits');
    await saveShot('cloud_settings_768_tod_dark');

    // 1024x768 coarse: >= 44x44px hits without collapsing into mobile columns.
    await setViewport(1024, 768, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const m1024c = await measureCloud('[data-part="cloud-settings"]');
    assert.equal(m1024c.overflow, 0, 'EC3 1024c: 0px overflow');
    assert.deepEqual(m1024c.smallHits, [], 'EC3 1024c: >= 44x44px hits');
    assert.deepEqual(m1024c.hitOverlaps, [], 'EC3 1024c: 0 hit overlaps');
    assert.ok(m1024c.targetInputWidthRatio < 0.9, 'EC3 1024c: stays multi-column inline row');
    assert.deepEqual(m1024c.clippedPlaceholders, [], 'EC3 1024c: 0 clipped placeholders');
    await saveShot('cloud_settings_1024_coarse_tod_dark');

    // 1024x768 fine & 1440x900 fine (touch emulation disabled): compact controls.
    for (const [name, w, h] of [['1024f', 1024, 768], ['1440', 1440, 900]] as const) {
      await setViewport(w, h, false, 1, 'terminal-one-dark', 'dark', 'ltr');
      const m = await measureCloud('[data-part="cloud-settings"]');
      assert.equal(m.overflow, 0, `EC3 ${name}: 0px overflow`);
      assert.equal(m.secOverflow, 0, `EC3 ${name}: 0px section overflow`);
      assert.deepEqual(m.clippedPlaceholders, [], `EC3 ${name}: 0 clipped placeholders`);
      assert.ok(m.maxButtonHeight < 44, `EC3 ${name}: fine pointer stays compact (< 44px), got ${m.maxButtonHeight}`);
      assert.equal(m.switchWrapped, false, `EC3 ${name}: switch does not wrap`);
      for (const mm of m.monoMargins) assert.equal(mm, '0px/0px', `EC3 ${name}: .imp-wb-cloud-mono margin: 0`);
    }
    await saveShot('cloud_settings_1440_tod_dark');

    // Shared density_audit.ts check at 1440x900 & 443x862.
    const d1440 = await auditLayoutDensity(densityCdp, {
      name: 'cloud-settings-1440',
      mobile: false,
      scopeSelector: '[data-part="cloud-settings"]',
      checkFontFloor: true,
      checkContrast: true,
      checkHitTargets: false,
      maxOverflowPx: 0,
      clsMode: 'none',
    });
    assert.deepEqual(d1440.violations, [], `density_audit 1440 violations: ${d1440.violations.join('; ')}`);

    await setViewport(443, 862, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const d443 = await auditLayoutDensity(densityCdp, {
      name: 'cloud-settings-443',
      mobile: true,
      scopeSelector: '[data-part="cloud-settings"]',
      checkFontFloor: true,
      checkContrast: true,
      checkHitTargets: true,
      maxOverflowPx: 0,
      clsMode: 'none',
    });
    assert.deepEqual(d443.violations, [], `density_audit 443 violations: ${d443.violations.join('; ')}`);

    // 600px split-pane container at 1440x900 fine: triggers @container (max-inline-size: 40rem).
    await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr', 600);
    const m600 = await measureCloud('[data-part="cloud-settings"]');
    assert.equal(m600.secOverflow, 0, 'EC3 600px split: 0px overflow');
    assert.ok(m600.targetInputWidthRatio >= 0.95, `EC3 600px split: @container makes input full-width, got ${m600.targetInputWidthRatio}`);
    assert.equal(m600.segCols, 1, 'EC3 600px split: @container stacks seg to 1 col');
    assert.deepEqual(m600.clippedPlaceholders, [], 'EC3 600px split: 0 clipped placeholders');
    await saveShot('cloud_settings_600_split_tod_dark');

    // RTL at 443x862 & 1440x900.
    await setViewport(443, 862, true, 1, 'terminal-one-dark', 'dark', 'rtl');
    const mRtl = await measureCloud('[data-part="cloud-settings"]');
    assert.equal(mRtl.overflow, 0, 'EC3 RTL 443: 0px overflow');
    assert.deepEqual(mRtl.clippedPlaceholders, [], 'EC3 RTL 443: 0 clipped placeholders');
    assert.equal(mRtl.switchWrapped, false, 'EC3 RTL 443: switch does not wrap');
    await saveShot('cloud_settings_443_rtl_tod_dark');

    // Focus-visible audit on cloud controls.
    await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr');
    const focusSamples = await auditFocusVisible(densityCdp, [
      '.imp-wb-cloud-cta',
      '.imp-wb-cloud-seg-btn',
      '.imp-wb-cloud-link',
      '.imp-wb-cloud-details > summary',
    ]);
    assert.equal(focusSamples.length, 4, 'EC1/EC3: focus-visible audited on 4 control classes');
    for (const s of focusSamples) {
      assert.equal(s.ok, true, `focus-visible failed on ${s.selector}: outline=${s.outlineWidthPx}px alpha=${s.outlineAlpha} clipped=${s.clippedBy}`);
    }
  });

  it('EC4: health error/loading states, [hidden] toggle, <= 1 primary CTA across Settings states & Drawer Steps 1-4', async () => {
    // Error state: shows cloud-health-error and 0 'Loading instance health…' text.
    await loadPageAndMountSettings('error');
    await setViewport(443, 862, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const errCheck = await cdp.evalJs<{ hasError: boolean; hasLoading: boolean }>(`(() => {
      const card = document.querySelector('[data-part="cloud-health-card"]');
      return {
        hasError: Boolean(card?.querySelector('[data-part="cloud-health-error"]')),
        hasLoading: (card?.textContent || '').includes('Loading instance health'),
      };
    })()`);
    assert.equal(errCheck.hasError, true, 'EC4: health error callout shown');
    assert.equal(errCheck.hasLoading, false, 'EC4: error state must not show Loading instance health copy');
    await saveShot('cloud_settings_error_443_tod_dark');

    // Loading state: shows loading copy and 0 error callout.
    await loadPageAndMountSettings('loading');
    const loadCheck = await cdp.evalJs<{ hasError: boolean; hasLoading: boolean }>(`(() => {
      const card = document.querySelector('[data-part="cloud-health-card"]');
      return {
        hasError: Boolean(card?.querySelector('[data-part="cloud-health-error"]')),
        hasLoading: (card?.textContent || '').includes('Loading instance health'),
      };
    })()`);
    assert.equal(loadCheck.hasError, false, 'EC4: loading state has no error callout');
    assert.equal(loadCheck.hasLoading, true, 'EC4: loading state shows Loading instance health');

    // Idle Settings -> <= 1 primary (Connect Target), then connect target -> <= 1 primary (Start Live Mirror).
    await loadPageAndMountSettings('idle');
    await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr');
    const idlePrimary = await cdp.evalJs<string[]>(`(() => {
      const root = document.querySelector('[data-part="cloud-settings"]');
      return [...root.querySelectorAll('imp-button[variant="primary"]')].map((b) => b.dataset.action || '');
    })()`);
    assert.deepEqual(idlePrimary, ['connect-cloud-target'], 'EC4 idle: only Connect Target is primary');

    // Connect a target -> Start Live Mirror becomes the single primary CTA.
    const pinnedPrimary = await cdp.evalJs<string[]>(`(async () => {
      const root = document.querySelector('[data-part="cloud-settings"]');
      const inp = root.querySelector('[data-part="cloud-settings-target-input"]');
      inp.value = 'https://imp.example.ts.net';
      inp.dispatchEvent(new CustomEvent('imp-input', { detail: { value: inp.value }, bubbles: true }));
      root.querySelector('[data-action="connect-cloud-target"]').click();
      await new Promise((r) => setTimeout(r, 40));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return [...root.querySelectorAll('imp-button[variant="primary"]')].map((b) => b.dataset.action || '');
    })()`);
    assert.deepEqual(pinnedPrimary, ['start-live-mirror'], 'EC4 pinned: only Start Live Mirror is primary');

    // Populated mirroring state -> <= 1 primary.
    await loadPageAndMountSettings('populated');
    const mirrorMetrics = await measureCloud('[data-part="cloud-settings"]');
    assert.ok(mirrorMetrics.primaryCount <= 1, `EC4 mirroring: <= 1 primary CTA, got ${mirrorMetrics.primaryCount}`);

    // Post-cutover state -> <= 1 primary + Open Cloud Workbench -> verbatim.
    await loadPageAndMountSettings('post_cutover');
    const postCheck = await cdp.evalJs<{ primaryCount: number; openLabel: string }>(`(() => {
      const root = document.querySelector('[data-part="cloud-settings"]');
      return {
        primaryCount: root.querySelectorAll('imp-button[variant="primary"]').length,
        openLabel: root.querySelector('[data-part="open-cloud-workbench"]')?.textContent?.trim() || '',
      };
    })()`);
    assert.ok(postCheck.primaryCount <= 1, `EC4 post-cutover: <= 1 primary CTA, got ${postCheck.primaryCount}`);
    assert.equal(postCheck.openLabel, 'Open Cloud Workbench ->', 'EC4 post-cutover: Open Cloud Workbench -> preserved verbatim');

    // Toggling Tailscale <-> pairing hides inactive hint (display: none) with pruned [hidden] rule.
    const hintToggle = await cdp.evalJs<{ tsBefore: string; pairBefore: string; tsAfter: string; pairAfter: string }>(`(async () => {
      const root = document.querySelector('[data-part="cloud-settings"]');
      root.querySelector('[data-action="toggle-launcher-cards"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      root.querySelector('[data-part="cloud-provider-option"][data-provider="aws"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const card = root.querySelector('[data-part="cloud-provider-card"][data-provider="aws"]');
      const ts = card.querySelector('[data-part="tailscale-hint"]');
      const pair = card.querySelector('[data-part="pairing-hint"]');
      const tsBefore = getComputedStyle(ts).display;
      const pairBefore = getComputedStyle(pair).display;
      card.querySelector('[data-mode="pairing"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        tsBefore,
        pairBefore,
        tsAfter: getComputedStyle(ts).display,
        pairAfter: getComputedStyle(pair).display,
      };
    })()`);
    assert.notEqual(hintToggle.tsBefore, 'none');
    assert.equal(hintToggle.pairBefore, 'none', 'EC4: pairing-hint hidden by unlayered [hidden]');
    assert.equal(hintToggle.tsAfter, 'none', 'EC4: tailscale-hint hidden after toggle');
    assert.notEqual(hintToggle.pairAfter, 'none');

    // Drawer Steps 1-4 (incl. demo handoff, coarse 1024x768, mobile 375x812, desktop 1440x900).
    await cdp.evalJs(`(async () => {
      const { cloudMod } = window.__mod;
      const drw = cloudMod.mountCloudLauncherDrawer(document.body, {
        demoMode: true,
        providerStatuses: [{ id: 'claude', label: 'Claude', verified: true }],
        fetchFn: async () => { throw new TypeError('Failed to fetch'); },
        onOpenExternal: (u) => { window.__openedExt = u; },
      });
      window.__drw = drw;
      drw.open(1);
    })()`);
    await waitDrawerSettled();

    // Drawer Step 1 (2-stage Choose Cloud -> Configure) at 1440x900 fine & 1024x768 coarse.
    await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr');
    const ds1Choose = await cdp.evalJs<{ opts: string[]; cards: string[]; selects: number; top: number }>(`(() => {
      const drw = document.querySelector('[data-part="cloud-launcher-drawer"]');
      return {
        opts: [...drw.querySelectorAll('[data-part="cloud-provider-option"]')].map((e) => e.dataset.provider),
        cards: [...drw.querySelectorAll('[data-part="cloud-provider-card"]')].map((e) => e.dataset.provider),
        selects: drw.querySelectorAll('imp-select').length,
        top: Math.round(drw.getBoundingClientRect().top),
      };
    })()`);
    assert.deepEqual(ds1Choose, { opts: ['aws', 'gcp', 'azure'], cards: [], selects: 0, top: 0 },
      'EC4 drawer Step 1 starts with compact selector cards only (0 forms) and top=0 without topbar');
    const ds1Pick = await measureCloud('[data-part="cloud-launcher-drawer"]');
    assert.equal(ds1Pick.stepCols, 4, 'EC3/EC4 drawer Step 1 1440: 4-col stepper');
    assert.ok(ds1Pick.primaryCount <= 1, `EC4 drawer Step 1 choose: <= 1 primary CTA, got ${ds1Pick.primaryCount}`);
    await saveShot('cloud_drawer_step1_choose_1440_tod_dark');

    // Select GCP -> only GCP form + Change cloud + script-first deploy (0 console links); switch back -> focus restored -> select AWS.
    const ds1Switch = await cdp.evalJs<{ gcpCards: string[]; hasBack: boolean; hasScriptUx: boolean; badHrefs: string[]; restoredProvider: string | null; awsCards: string[] }>(`(async () => {
      const drw = document.querySelector('[data-part="cloud-launcher-drawer"]');
      drw.querySelector('[data-part="cloud-provider-option"][data-provider="gcp"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const gcpCards = [...drw.querySelectorAll('[data-part="cloud-provider-card"]')].map((e) => e.dataset.provider);
      const back = drw.querySelector('[data-action="change-cloud-provider"]');
      const hasBack = Boolean(back && back.textContent.includes('Change cloud'));
      const cmdTxt = drw.querySelector('[data-part="cloud-deploy-command"]')?.textContent || '';
      const hasScriptUx = cmdTxt.includes('launch.sh')
        && cmdTxt.includes('--provider gcp')
        && Boolean(drw.querySelector('[data-action="deploy-with-lead"]'))
        && Boolean(drw.querySelector('[data-action="copy-deploy-script"]'))
        && !drw.querySelector('[data-part="cloud-launch-link"]');
      const badHrefs = [...drw.querySelectorAll('a[href]')].map((a) => a.href)
        .filter((h) => /cloudshell|s3\\.amazonaws\\.com|portal\\.azure\\.com|console\\.aws\\.amazon\\.com/i.test(h));
      back.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const restoredProvider = document.activeElement?.dataset?.provider ?? null;
      drw.querySelector('[data-part="cloud-provider-option"][data-provider="aws"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const awsCards = [...drw.querySelectorAll('[data-part="cloud-provider-card"]')].map((e) => e.dataset.provider);
      return { gcpCards, hasBack, hasScriptUx, badHrefs, restoredProvider, awsCards };
    })()`);
    assert.deepEqual(ds1Switch, { gcpCards: ['gcp'], hasBack: true, hasScriptUx: true, badHrefs: [], restoredProvider: 'gcp', awsCards: ['aws'] });

    const ds1 = await measureCloud('[data-part="cloud-launcher-drawer"]');
    assert.equal(ds1.stepCols, 4, 'EC3/EC4 drawer Step 1 1440: 4-col stepper');
    assert.equal(ds1.segCols, 2, 'EC3/EC4 drawer Step 1 1440: 2-col seg');
    assert.ok(ds1.primaryCount <= 1, `EC4 drawer Step 1: <= 1 primary CTA, got ${ds1.primaryCount}`);
    assert.deepEqual(ds1.hiddenLeaks, [], 'EC4 drawer Step 1: 0 hidden leaks');
    await saveShot('cloud_drawer_step1_1440_tod_dark');

    await setViewport(1024, 768, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const ds1c = await measureCloud('[data-part="cloud-launcher-drawer"]');
    assert.equal(ds1c.stepCols, 4, 'EC3 drawer Step 1 1024c: keeps 4-col stepper');
    assert.deepEqual(ds1c.smallHits, [], 'EC3 drawer Step 1 1024c: >= 44x44px hits on step-btn/seg-btn/cta/link/summary/select/button');
    assert.deepEqual(ds1c.hitOverlaps, [], 'EC3 drawer Step 1 1024c: 0 hit overlaps');

    // Drawer Step 2 at 375x812 (clipped placeholder & mobile layout) and 1024x768 coarse + demo handoff.
    await cdp.evalJs(`window.__drw.setStep(2)`);
    await setViewport(375, 812, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const ds2m = await measureCloud('[data-part="cloud-launcher-drawer"]');
    assert.equal(ds2m.stepCols, 2, 'EC3 drawer Step 2 375: 2-col stepper');
    assert.deepEqual(ds2m.clippedPlaceholders, [], 'EC3 drawer Step 2 375: 0 clipped placeholders');
    assert.deepEqual(ds2m.missingLabels, [], 'EC3 drawer Step 2 375: visible label required');
    assert.ok(ds2m.primaryCount <= 1, `EC4 drawer Step 2 idle: <= 1 primary CTA, got ${ds2m.primaryCount}`);
    await saveShot('cloud_drawer_step2_375_tod_dark');

    // Trigger demo CORS fallback handoff -> verify secret scrubbing & <= 1 primary CTA.
    const pairSecret = 'CDP_PAIR_SECRET_991';
    const handoffCheck = await cdp.evalJs<{ primaryCount: number; leaked: boolean; phase: string }>(`(async () => {
      const drw = document.querySelector('[data-part="cloud-launcher-drawer"]');
      const inp = drw.querySelector('[data-part="cloud-target-input"]');
      inp.value = 'https://imp.demo.ts.net/?pair=' + ${JSON.stringify(pairSecret)};
      inp.dispatchEvent(new CustomEvent('imp-input', { detail: { value: inp.value }, bubbles: true }));
      drw.querySelector('[data-action="connect-cloud-target"]').click();
      await new Promise((r) => setTimeout(r, 40));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const curInp = drw.querySelector('[data-part="cloud-target-input"]');
      return {
        primaryCount: drw.querySelectorAll('imp-button[variant="primary"]').length,
        leaked: (drw.textContent || '').includes(${JSON.stringify(pairSecret)}) || String(curInp?.value || '').includes(${JSON.stringify(pairSecret)}),
        phase: drw.querySelector('[data-part="cloud-connect-status"]')?.dataset?.phase || '',
      };
    })()`);
    assert.equal(handoffCheck.phase, 'cors_fallback');
    assert.equal(handoffCheck.leaked, false, 'EC5: pairing token must never leak in DOM or input value');
    assert.ok(handoffCheck.primaryCount <= 1, `EC4 drawer Step 2 handoff: <= 1 primary CTA, got ${handoffCheck.primaryCount}`);

    await setViewport(1024, 768, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const ds2c = await measureCloud('[data-part="cloud-launcher-drawer"]');
    assert.deepEqual(ds2c.smallHits, [], 'EC3 drawer Step 2 1024c: >= 44x44px hits');
    await saveShot('cloud_drawer_step2_1024_coarse_tod_dark');

    // Drawer Steps 3 & 4.
    for (const s of [3, 4] as const) {
      await cdp.evalJs(`window.__drw.setStep(${s})`);
      await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr');
      const m = await measureCloud('[data-part="cloud-launcher-drawer"]');
      assert.ok(m.primaryCount <= 1, `EC4 drawer Step ${s}: <= 1 primary CTA, got ${m.primaryCount}`);
      assert.equal(m.secOverflow, 0, `EC4 drawer Step ${s}: 0px overflow`);
    }
    await cdp.evalJs(`window.__drw.dispose()`);
  });

  it('EC5: Enter/Space imp-action parity, aria-expanded + focus preservation, disabled guard, Escape focus restore & OneWay gate', async () => {
    await loadPageAndMountSettings('populated');
    await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr');

    // Focus toggle-launcher-cards and verify initial aria-expanded="false".
    const initExpanded = await cdp.evalJs<string | null>(`(() => {
      const btn = document.querySelector('[data-action="toggle-launcher-cards"]');
      btn.focus();
      return btn.getAttribute('aria-expanded');
    })()`);
    assert.equal(initExpanded, 'false', 'EC5: toggle-launcher-cards starts with aria-expanded="false"');

    // Press Enter -> expands cards, syncs aria-expanded="true", preserves focus on toggle button.
    await dispatchKey('Enter', 'Enter', 13);
    const afterEnter = await cdp.evalJs<{ expanded: string | null; cardsVisible: boolean; activeAction: string | null }>(`(() => {
      const btn = document.querySelector('[data-action="toggle-launcher-cards"]');
      return {
        expanded: btn?.getAttribute('aria-expanded') ?? null,
        cardsVisible: Boolean(document.querySelector('[data-part="cloud-provider-cards"]')),
        activeAction: document.activeElement?.dataset?.action ?? null,
      };
    })()`);
    assert.equal(afterEnter.expanded, 'true', 'EC5: Enter expands launcher cards (aria-expanded="true")');
    assert.equal(afterEnter.cardsVisible, true, 'EC5: Enter renders launcher cards');
    assert.equal(afterEnter.activeAction, 'toggle-launcher-cards', 'EC5: focus preserved on toggle-launcher-cards after Enter');

    // Press Space -> collapses cards, syncs aria-expanded="false", preserves focus.
    await dispatchKey(' ', 'Space', 32);
    const afterSpace = await cdp.evalJs<{ expanded: string | null; cardsVisible: boolean; activeAction: string | null }>(`(() => {
      const btn = document.querySelector('[data-action="toggle-launcher-cards"]');
      return {
        expanded: btn?.getAttribute('aria-expanded') ?? null,
        cardsVisible: Boolean(document.querySelector('[data-part="cloud-provider-cards"]')),
        activeAction: document.activeElement?.dataset?.action ?? null,
      };
    })()`);
    assert.equal(afterSpace.expanded, 'false', 'EC5: Space collapses launcher cards (aria-expanded="false")');
    assert.equal(afterSpace.cardsVisible, false, 'EC5: Space removes launcher cards');
    assert.equal(afterSpace.activeAction, 'toggle-launcher-cards', 'EC5: focus preserved on toggle-launcher-cards after Space');

    // Disabled button (cutover-to-target while lag_events == 3) does NOT fire on Enter/Space/click.
    await cdp.evalJs(`(() => {
      const cut = document.querySelector('[data-action="cutover-to-target"]');
      cut.focus();
    })()`);
    await dispatchKey('Enter', 'Enter', 13);
    await dispatchKey(' ', 'Space', 32);
    const cutCount = await cdp.evalJs<number>(`window.__cloudState.cutoverCalls`);
    assert.equal(cutCount, 0, 'EC5: disabled cutover button must not fire on Enter/Space');

    // OneWay confirm gate opens on Start Live Mirror (activated via keyboard Enter).
    await cdp.evalJs(`(() => {
      const btn = document.querySelector('[data-action="start-live-mirror"]');
      btn.focus();
    })()`);
    await dispatchKey('Enter', 'Enter', 13);
    await cdp.evalJs(`new Promise((r) => setTimeout(r, 40))`);
    const gateOpen = await cdp.evalJs<boolean>(`(async () => {
      const g = document.querySelector('imp-confirm-gate');
      const ok = Boolean(g && g.open);
      if (g) {
        if (typeof g.cancel === 'function') g.cancel();
        else g.open = false;
      }
      const deadline = Date.now() + 2000;
      while (Date.now() < deadline) {
        const openDlg = document.querySelector('dialog[open]');
        const hostInert = Boolean(document.getElementById('host')?.inert);
        if (!openDlg && !hostInert) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return ok;
    })()`);
    assert.equal(gateOpen, true, 'EC5: Enter on Start Live Mirror opens OneWay <imp-confirm-gate>');

    // Drawer opens from trigger, closes on Escape, and restores focus to trigger.
    const focusedTrigger = await cdp.evalJs<string | null>(`(async () => {
      const { cloudMod } = window.__mod;
      const trigger = document.querySelector('[data-part="cloud-settings"] [data-action="open-cloud-launcher"]');
      trigger.scrollIntoView({ block: 'center' });
      trigger.focus();
      const got = document.activeElement?.dataset?.action ?? null;
      const drw = cloudMod.mountCloudLauncherDrawer(document.body, { demoMode: true });
      window.__escDrw = drw;
      drw.open(1);
      return got;
    })()`);
    assert.equal(focusedTrigger, 'open-cloud-launcher', 'EC5: trigger focused before drawer open');
    await waitDrawerSettled();
    await dispatchKey('Escape', 'Escape', 27);
    await waitDrawerSettled();
    const escState = await cdp.evalJs<{ isOpen: boolean; activeAction: string | null }>(`(() => {
      const isOpen = window.__escDrw.isOpen();
      const activeAction = document.activeElement?.dataset?.action ?? null;
      return { isOpen, activeAction };
    })()`);
    assert.equal(escState.isOpen, false, 'EC5: Escape closes cloud launcher drawer');
    assert.equal(escState.activeAction, 'open-cloud-launcher', 'EC5: Escape restores focus to opener trigger');

    // Reopen drawer and close via close button -> restores focus to trigger.
    await cdp.evalJs(`window.__escDrw.open(1)`);
    await waitDrawerSettled();
    await cdp.evalJs(`document.querySelector('[data-part="cloud-launcher-drawer"] .imp-drawer-close').click()`);
    await waitDrawerSettled();
    const closeBtnState = await cdp.evalJs<{ isOpen: boolean; activeAction: string | null }>(`(() => {
      const isOpen = window.__escDrw.isOpen();
      const activeAction = document.activeElement?.dataset?.action ?? null;
      window.__escDrw.dispose();
      return { isOpen, activeAction };
    })()`);
    assert.equal(closeBtnState.isOpen, false, 'EC5: close button closes cloud launcher drawer');
    assert.equal(closeBtnState.activeAction, 'open-cloud-launcher', 'EC5: close button restores focus to opener trigger');

    const csp = await cdp.evalJs<string[]>(`window.__cspViolations`);
    assert.deepEqual(csp, [], '0 CSP violations');
    assert.deepEqual(pageErrors, [], '0 page errors');
    assert.deepEqual(consoleErrors, [], '0 console errors');
  });

  it('EC6: Welcome chrome top-right demo pill, drawer select popup & onboarding handoff stay unclipped @ 390x844 & 1440x900 (Dark & Light)', async () => {
    const cases: readonly { w: number; h: number; coarse: boolean; scheme: 'dark' | 'light' }[] = [
      { w: 390, h: 844, coarse: true, scheme: 'dark' },
      { w: 390, h: 844, coarse: true, scheme: 'light' },
      { w: 1440, h: 900, coarse: false, scheme: 'dark' },
      { w: 1440, h: 900, coarse: false, scheme: 'light' },
    ];
    for (const c of cases) {
      await setViewport(c.w, c.h, c.coarse, 1, 'terminal-one-dark', c.scheme, 'ltr');
      const res = await cdp.evalJs<{
        vw: number;
        vh: number;
        docOv: number;
        crumbW: number;
        arrowGap: number;
        reloadLast: boolean;
        badBtns: string[];
      }>(`(async () => {
        window.__ec6Ac?.abort();
        window.__ec6Drw?.dispose();
        const { signal, cloudMod, topbarMod } = window.__mod;
        const ac = new AbortController();
        window.__ec6Ac = ac;
        const host = document.getElementById('host');
        host.replaceChildren();
        const tb = document.createElement('div');
        const views = document.createElement('div');
        views.style.padding = 'var(--imp-space-3)';
        host.append(tb, views);
        topbarMod.mountWorkbenchTopbar(tb, {
          view: signal('chat'),
          breadcrumbs: signal([{ label: 'Chat', viewId: 'chat' }, { label: 'main' }]),
          slots: signal([]),
          canGoBack: signal(false),
          dispatcher: { dispatch: async () => {} },
          signal: ac.signal,
        });
        const drw = cloudMod.mountCloudLauncherDrawer(document.body, { demoMode: true, signal: ac.signal });
        window.__ec6Drw = drw;
        cloudMod.mountCloudWelcomeChrome({
          topbarHost: tb,
          viewsHost: views,
          demoMode: true,
          showWelcome: true,
          onOpenCloudLauncher: () => drw.open(1),
          onTryDemo: () => {},
          onResetDemo: () => {},
          signal: ac.signal,
        });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const vw = window.innerWidth, vh = window.innerHeight;
        const right = tb.querySelector('.imp-wb-topbar-right');
        const crumb = tb.querySelector('.imp-wb-topbar-title').getBoundingClientRect();
        const txt = tb.querySelector('.imp-wb-cloud-pill-text').getBoundingClientRect();
        const arr = tb.querySelector('.imp-wb-cloud-pill-arrow').getBoundingClientRect();
        const badBtns = [];
        for (const btn of tb.querySelectorAll('[data-part="demo-cloud-pill"] imp-button, [data-action="reload-ui"]')) {
          const r = btn.getBoundingClientRect();
          const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
          const hit = (cx >= 0 && cx < vw && cy >= 0 && cy < vh) ? document.elementFromPoint(cx, cy) : null;
          if (r.left < -0.5 || r.right > vw + 0.5 || r.top < -0.5 || r.bottom > vh + 0.5 || !hit || !(btn.contains(hit) || hit.contains(btn))) {
            badBtns.push((btn.getAttribute('aria-label') || btn.textContent || '').trim() + ':' + JSON.stringify([Math.round(r.left), Math.round(r.right)]));
          }
        }
        return {
          vw, vh,
          docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          crumbW: crumb.width,
          arrowGap: arr.left - txt.right,
          reloadLast: right.lastElementChild?.getAttribute('data-action') === 'reload-ui',
          badBtns,
        };
      })()`);
      const tag = `${c.w}x${c.h}-${c.scheme}`;
      assert.equal(res.docOv, 0, `EC6 ${tag}: 0 horizontal overflow`);
      assert.ok(res.crumbW >= 60, `EC6 ${tag}: breadcrumb must remain visible (got ${res.crumbW}px)`);
      assert.ok(res.arrowGap >= 3, `EC6 ${tag}: explicit gap between pill label and arrow (got ${res.arrowGap}px)`);
      assert.equal(res.reloadLast, true, `EC6 ${tag}: demo pill must prepend before trailing reload icon`);
      assert.deepEqual(res.badBtns, [], `EC6 ${tag}: top-right buttons unclipped & unoccluded`);
      await saveShot(`welcome_chrome_${c.w}_${c.scheme}`);

      if (c.scheme === 'dark') {
        await cdp.evalJs(`window.__ec6Drw.open(1)`);
        await waitDrawerSettled();
        const drwCheck = await cdp.evalJs<{
          stepHeights: number[];
          popRect: [number, number, number, number] | null;
          vw: number;
          vh: number;
          chevTransform: string;
          occluded: string[];
        }>(`(async () => {
          const drw = document.querySelector('[data-part="cloud-launcher-drawer"]');
          const stepHeights = [...drw.querySelectorAll('.imp-wb-cloud-step-btn')].map((b) => Math.round(b.getBoundingClientRect().height));
          drw.querySelector('[data-part="cloud-provider-option"][data-provider="aws"]')?.click();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const sel = drw.querySelector('imp-select');
          sel.querySelector('.imp-select-trigger').click();
          await new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 220));
          const pop = sel.querySelector('.imp-select-popup:popover-open');
          const vw = window.innerWidth, vh = window.innerHeight;
          const occluded = [];
          if (pop) {
            for (const opt of pop.querySelectorAll('[role="option"]')) {
              const r = opt.getBoundingClientRect();
              const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
              if (!hit || !(opt.contains(hit) || hit.contains(opt))) occluded.push(opt.textContent.trim());
            }
          }
          const pr = pop ? pop.getBoundingClientRect() : null;
          return {
            stepHeights,
            popRect: pr ? [pr.left, pr.top, pr.right, pr.bottom] : null,
            vw, vh,
            chevTransform: getComputedStyle(sel.querySelector('.imp-select-chevron')).transform,
            occluded,
          };
        })()`);
        assert.ok(Math.max(...drwCheck.stepHeights) - Math.min(...drwCheck.stepHeights) <= 1,
          `EC6 ${tag}: drawer step pills must have equal height: ${JSON.stringify(drwCheck.stepHeights)}`);
        assert.ok(drwCheck.popRect !== null, `EC6 ${tag}: drawer select popup must open`);
        assert.ok(
          drwCheck.popRect[0] >= -0.5 && drwCheck.popRect[1] >= -0.5
            && drwCheck.popRect[2] <= drwCheck.vw + 0.5 && drwCheck.popRect[3] <= drwCheck.vh + 0.5,
          `EC6 ${tag}: drawer select popup clipped: ${JSON.stringify(drwCheck.popRect)}`,
        );
        assert.notEqual(drwCheck.chevTransform, 'none', `EC6 ${tag}: select chevron rotates on open`);
        assert.deepEqual(drwCheck.occluded, [], `EC6 ${tag}: drawer select options unoccluded`);
        await saveShot(`welcome_drawer_sel_${c.w}_${c.scheme}`);
      }
    }

    // Verify onboarding sheet -> Cloud Launcher handoff closes the modal sheet without persisting 'dismissed'.
    const handoff = await cdp.evalJs<{ sheetOpen: boolean; drawerOpen: boolean; stored: string | null }>(`(async () => {
      window.__ec6Drw?.close?.();
      const { onboardingMod } = window.__mod;
      const ac = new AbortController();
      const mem = new Map();
      const storage = { getItem: (k) => mem.get(k) ?? null, setItem: (k, v) => mem.set(k, v), removeItem: (k) => mem.delete(k) };
      const ob = onboardingMod.mountFirstRunOnboardingSheet(document.body, {
        api: { listSetup: async () => ({ plugins: [] }), togglePlugin: async () => ({}) },
        storage,
        storageKey: 'test:ob',
        onOpenCloudLauncher: () => window.__ec6Drw.open(1),
        signal: ac.signal,
      });
      ob.open(1);
      await new Promise((r) => setTimeout(r, 80));
      ob.element.querySelector('[data-action="open-cloud-launcher"]').click();
      await new Promise((r) => setTimeout(r, 80));
      const out = { sheetOpen: ob.isOpen(), drawerOpen: window.__ec6Drw.isOpen(), stored: mem.get('test:ob') ?? null };
      ob.dispose();
      ac.abort();
      window.__ec6Drw?.dispose();
      window.__ec6Ac?.abort();
      return out;
    })()`);
    assert.deepEqual(handoff, { sheetOpen: false, drawerOpen: true, stored: null },
      'EC6: launching Cloud Setup from Welcome sheet closes sheet without marking onboarding dismissed');

    // Verify open Cloud Setup drawer stays strictly below #pane-topbar and never occludes
    // Refresh or Debug/Feedback (#imp-wb-feedback-btn), including after dynamic topbar resize.
    for (const c of [
      { w: 1440, h: 900, coarse: false },
      { w: 390, h: 844, coarse: true },
    ]) {
      await setViewport(c.w, c.h, c.coarse, 1, 'terminal-one-dark', 'dark', 'ltr');
      const occ = await cdp.evalJs<{
        tbBottom: number;
        drwTop: number;
        resizedTbBottom: number;
        resizedDrwTop: number;
        occluded: string[];
        feedbackFound: boolean;
        reloadFound: boolean;
        feedbackClicks: number;
      }>(`(async () => {
        const { signal, cloudMod, topbarMod } = window.__mod;
        const ac = new AbortController();
        const host = document.getElementById('host');
        host.replaceChildren();
        const tb = document.createElement('div');
        tb.id = 'pane-topbar';
        host.append(tb);
        let feedbackClicks = 0;
        topbarMod.mountWorkbenchTopbar(tb, {
          view: signal('settings'),
          breadcrumbs: signal([{ label: 'Settings', viewId: 'settings' }, { label: 'Cloud' }]),
          slots: signal([]),
          canGoBack: signal(true),
          dispatcher: { dispatch: async () => {} },
          feedback: {
            enabled: signal(true),
            open: signal(false),
            onOpen: () => { feedbackClicks += 1; },
          },
          signal: ac.signal,
        });
        const drw = cloudMod.mountCloudLauncherDrawer(document.body, { demoMode: true, signal: ac.signal });
        drw.open(1);
        await new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 120));
        const reload = tb.querySelector('[data-action="reload-ui"]');
        const fb = tb.querySelector('#imp-wb-feedback-btn');
        const occluded = [];
        for (const [name, btn] of [['reload-ui', reload], ['imp-wb-feedback-btn', fb]]) {
          if (!btn) continue;
          const r = btn.getBoundingClientRect();
          const stack = document.elementsFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          const top = stack[0];
          if (!top || !(btn.contains(top) || top.contains(btn)) || stack.includes(drw.element)) {
            occluded.push(name + ':' + (top?.tagName || 'none'));
          }
        }
        fb?.click();
        const tbBottom = Math.ceil(tb.getBoundingClientRect().bottom);
        const drwTop = Math.round(drw.element.getBoundingClientRect().top);
        tb.style.minBlockSize = '88px';
        await new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 80));
        const resizedTbBottom = Math.ceil(tb.getBoundingClientRect().bottom);
        const resizedDrwTop = Math.round(drw.element.getBoundingClientRect().top);
        drw.dispose();
        ac.abort();
        return {
          tbBottom,
          drwTop,
          resizedTbBottom,
          resizedDrwTop,
          occluded,
          feedbackFound: Boolean(fb),
          reloadFound: Boolean(reload),
          feedbackClicks,
        };
      })()`);
      assert.equal(occ.reloadFound, true, `EC6 ${c.w}: reload-ui present`);
      assert.equal(occ.feedbackFound, true, `EC6 ${c.w}: #imp-wb-feedback-btn present`);
      assert.deepEqual(occ.occluded, [], `EC6 ${c.w}: topbar refresh & debug/feedback unoccluded`);
      assert.ok(occ.drwTop >= occ.tbBottom, `EC6 ${c.w}: drwTop ${occ.drwTop} >= tbBottom ${occ.tbBottom}`);
      assert.ok(occ.resizedDrwTop >= occ.resizedTbBottom && occ.resizedTbBottom >= 88,
        `EC6 ${c.w}: drawer tracks resized topbar (${occ.resizedDrwTop} >= ${occ.resizedTbBottom})`);
      assert.equal(occ.feedbackClicks, 1, `EC6 ${c.w}: feedback button clickable while drawer open`);
    }

    const csp = await cdp.evalJs<string[]>(`window.__cspViolations`);
    assert.deepEqual(csp, [], '0 CSP violations');
    assert.deepEqual(pageErrors, [], '0 page errors');
    assert.deepEqual(consoleErrors, [], '0 console errors');
  });
});
