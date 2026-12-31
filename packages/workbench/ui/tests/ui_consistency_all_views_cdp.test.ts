/**
 * Dynamic all-view headless Chrome CDP UI consistency contract suite (task-384).
 *
 * Discovers every registered/enabled page directly from the live server manifest
 * (`GET /api/mvp/plugins` + SSR `#imp-mvp-plugins` + `wb.pages`, containing zero
 * hardcoded sibling page or widget literals per G8) — covering `nav = "primary"`,
 * `nav = "actions"`, and `nav = "none"` views as well as newly added plugin pages
 * and reduced optional-plugin configurations — across desktop (`1440x900`) and
 * mobile (`375x812`, `443x862`):
 *   1. `0px` horizontal overflow and in-viewport active view containment.
 *   2. Zero raw `<select>`/`<option>`/`<optgroup>` or raw `<dialog>` (outside
 *      canonical `<imp-dialog>` / `<imp-confirm-gate>` primitives) and zero
 *      off-screen or rail-bleeding open popovers/overlays.
 *   3. Clean `Escape` dismiss and zero stuck `inert`, `pointer-events: none`,
 *      `data-slide-state`, or overlay scroll-lock on every openable split-detail
 *      pane and overlay surface (aux popovers, omnibox palette, feedback sheet/dialog,
 *      and sync popover).
 *   4. Trusted-input interaction round-trips via `clients/web/tests/interaction_roundtrip.ts`
 *      on discovered popup triggers (preferring inner `<imp-icon>` hits: open ->
 *      re-tap close -> reopen -> outside/backdrop tap -> `Tab` on menus ->
 *      `Escape` -> `Enter`/`Space` + `Escape`, `aria-expanded`, focus restore,
 *      zero residue), disclosures, filter `Escape` clear, and split-detail
 *      `Escape` + `Back` unwind.
 *   5. `0 ms` lateral primary view switching (synchronous active-view swap with
 *      zero pane slide state or stray slide animations).
 *   6. `0` console errors, `0` uncaught page errors, and `0` HTTP `>= 500` responses.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsSeedReply, dsSeedTask } from '../../../../clients/web/tests/direct_store_seed.ts';
import {
  composeMvpPlugins,
  parsePluginToml,
  readMvpPlugins,
  rmDirAsync,
  stageUiDirAssets,
  stopProcAndWait,
  writeUiDirMvpPlugins,
} from '../../../../clients/web/tests/static_plugin_harness.ts';
import {
  type PointerModality,
  type RoundtripReport,
  auditDetailUnwindRoundtrip,
  auditDisclosureRoundtrip,
  auditFilterEscapeRoundtrip,
  auditOverlayRoundtrip,
  formatRoundtripReport,
} from '../../../../clients/web/tests/interaction_roundtrip.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const WORKBENCH_PLUGIN = 'workbench';
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';

const VIEWPORTS = [
  { name: 'desktop-1440x900', width: 1440, height: 900, mobile: false },
  { name: 'mobile-375x812', width: 375, height: 812, mobile: true },
  { name: 'mobile-443x862', width: 443, height: 862, mobile: true },
] as const;

type ViewportSpec = (typeof VIEWPORTS)[number];

function findImpBin(): string | null {
  const targetDir = process.env['CARGO_TARGET_DIR']?.trim();
  const candidates = [
    process.env['IMP_BIN'],
    targetDir ? resolve(targetDir, 'debug/imp') : undefined,
    targetDir ? resolve(targetDir, 'release/imp') : undefined,
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  return candidates.find((p): p is string => Boolean(p && existsSync(p))) ?? null;
}

const IMP_BIN = findImpBin();
const SKIP = !CHROME && !REQUIRE
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : !IMP_BIN && !REQUIRE
    ? 'IMP_BIN unavailable (set IMP_BIN or CARGO_TARGET_DIR; set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createServer();
    s.listen(0, '127.0.0.1', () => {
      const a = s.address();
      if (!a || typeof a === 'string') {
        s.close();
        rej(new Error('failed to allocate loopback port'));
        return;
      }
      s.close((err) => (err ? rej(err) : res(a.port)));
    });
    s.on('error', rej);
  });
}

async function stopProc(proc: ChildProcess | null): Promise<void> {
  await stopProcAndWait(proc);
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<Cdp> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (err) => rej(new Error(`CDP WS error: ${String(err)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, {
    readonly res: (v: Record<string, unknown>) => void;
    readonly rej: (e: Error) => void;
    readonly timer: ReturnType<typeof setTimeout>;
  }>();
  const subs = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  const failAll = (msg: string): void => {
    for (const slot of pending.values()) {
      clearTimeout(slot.timer);
      slot.rej(new Error(msg));
    }
    pending.clear();
  };
  ws.addEventListener('close', () => failAll('CDP WebSocket closed'));
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const slot = pending.get(m.id);
      if (!slot) return;
      pending.delete(m.id);
      clearTimeout(slot.timer);
      if (m.error) slot.rej(new Error(m.error.message ?? 'CDP error'));
      else slot.res(m.result ?? {});
    } else if (m.method) {
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      const timer = setTimeout(() => {
        if (pending.delete(id)) rej(new Error(`CDP timeout on ${method}`));
      }, 30_000);
      pending.set(id, { res, rej, timer });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      let set = subs.get(method);
      if (!set) {
        set = new Set();
        subs.set(method, set);
      }
      set.add(fn);
      return () => { set?.delete(fn); };
    },
    close: () => {
      failAll('CDP closed');
      ws.close();
    },
  };
}

interface ManifestPage {
  readonly id: string;
  readonly plugin: string;
  readonly title: string;
  readonly nav: 'primary' | 'actions' | 'none';
  readonly navOrder: number;
  readonly navWidget?: string;
  readonly mode: 'module' | 'frame';
  readonly layout: 'pane' | 'split';
  readonly widget?: string;
  readonly detailWidget?: string;
  readonly detailParam?: string;
  readonly frameUrl?: string;
  readonly params: readonly string[];
  readonly filterParams: readonly string[];
  readonly unwindParams: readonly string[];
  readonly aliases: ReadonlyArray<{ readonly id: string; readonly params?: Readonly<Record<string, string>> }>;
}

interface WirePluginEntry {
  readonly name: string;
  readonly pages?: ReadonlyArray<{
    readonly id: string;
    readonly title?: string;
    readonly nav?: 'primary' | 'actions' | 'none';
    readonly navOrder?: number;
    readonly navWidget?: string;
    readonly mode?: 'module' | 'frame';
    readonly layout?: 'pane' | 'split';
    readonly widget?: string;
    readonly detailWidget?: string;
    readonly detailParam?: string;
    readonly frameUrl?: string;
    readonly params?: readonly string[];
    readonly filterParams?: readonly string[];
    readonly unwindParams?: readonly string[];
    readonly aliases?: ReadonlyArray<{ readonly id: string; readonly params?: Readonly<Record<string, string>> }>;
  }>;
}

interface WirePluginManifest {
  readonly enabled: readonly WirePluginEntry[];
  readonly disabled: readonly string[];
}

function extractManifestPages(manifest: WirePluginManifest): ManifestPage[] {
  const out: ManifestPage[] = [];
  for (const entry of manifest.enabled) {
    for (const pg of entry.pages ?? []) {
      out.push({
        id: pg.id,
        plugin: entry.name,
        title: pg.title ?? pg.id,
        nav: pg.nav ?? 'primary',
        navOrder: pg.navOrder ?? 100,
        ...(pg.navWidget ? { navWidget: pg.navWidget } : {}),
        mode: pg.mode ?? 'module',
        layout: pg.layout ?? 'pane',
        ...(pg.widget ? { widget: pg.widget } : {}),
        ...(pg.detailWidget ? { detailWidget: pg.detailWidget } : {}),
        ...(pg.detailParam ? { detailParam: pg.detailParam } : {}),
        ...(pg.frameUrl ? { frameUrl: pg.frameUrl } : {}),
        params: pg.params ?? [],
        filterParams: pg.filterParams ?? [],
        unwindParams: pg.unwindParams ?? [],
        aliases: pg.aliases ?? [],
      });
    }
  }
  return out;
}

interface WirePluginGroupDetail {
  readonly name?: string;
  readonly scope?: string;
  readonly pinned?: boolean;
}

interface WirePluginCatalogRow {
  readonly name?: string;
  readonly details?: {
    readonly scope?: string;
    readonly pinned?: boolean;
    readonly groups?: readonly WirePluginGroupDetail[];
  };
}

interface DiscoveredControl {
  readonly selector: string;
  readonly key: string;
  readonly hasPopup: string;
  readonly tagged: boolean;
}

interface DiscoveredViewControls {
  readonly popups: readonly DiscoveredControl[];
  readonly disclosures: readonly DiscoveredControl[];
  readonly filterInputSelector: string | null;
}

function buildDisableKeysByPlugin(
  rows: readonly WirePluginCatalogRow[],
): Map<string, { readonly pinned: boolean; readonly keys: readonly string[] }> {
  const out = new Map<string, { readonly pinned: boolean; readonly keys: readonly string[] }>();
  for (const row of rows) {
    const name = row.name?.trim();
    if (!name) continue;
    const det = row.details;
    const scope = det?.scope ?? '';
    const groups = det?.groups ?? [];
    const inScope = groups.filter((g) => !scope || !g.scope || g.scope === scope);
    const pinned = Boolean(det?.pinned) || inScope.some((g) => Boolean(g.pinned));
    const keys = new Set<string>([name]);
    for (const g of inScope) {
      if (!g.pinned && g.name) keys.add(g.name);
    }
    out.set(name, { pinned, keys: [...keys].sort() });
  }
  return out;
}

function readRepoPluginCatalogRows(repoRoot: string): WirePluginCatalogRow[] {
  const tomls: string[] = [];
  const agentToml = join(repoRoot, 'agent', 'plugin.toml');
  if (existsSync(agentToml)) tomls.push(agentToml);
  const pkgRoot = join(repoRoot, 'packages');
  if (existsSync(pkgRoot)) {
    for (const ent of readdirSync(pkgRoot, { withFileTypes: true })) {
      if (!ent.isDirectory()) continue;
      const p = join(pkgRoot, ent.name, 'plugin.toml');
      if (existsSync(p)) tomls.push(p);
    }
  }
  return tomls.map((p) => {
    const doc = parsePluginToml(p);
    return {
      name: typeof doc['name'] === 'string' ? doc['name'] : undefined,
      details: {
        scope: typeof doc['scope'] === 'string' ? doc['scope'] : undefined,
        pinned: doc['pinned'] === true,
        groups: Array.isArray(doc['groups']) ? (doc['groups'] as WirePluginGroupDetail[]) : [],
      },
    };
  });
}

interface StartedServer {
  readonly baseUrl: string;
  readonly tmpDir: string;
  readonly uiDir: string;
  readonly apiJson: (method: string, path: string, body?: unknown) => Promise<{ status: number; data: Record<string, unknown> }>;
  readonly stop: () => Promise<void>;
}

interface StartServerOptions {
  readonly extraToml?: string;
  readonly useUiDir?: boolean;
  readonly setup?: (tmpDir: string) => string;
}

async function startServer(opts: StartServerOptions = {}): Promise<StartedServer> {
  assert.ok(IMP_BIN, 'IMP_BIN required (set IMP_BIN or build target/debug/imp)');
  const port = await allocPort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-uic-srv-'));
  for (const sub of ['data', 'home', 'xdg', 'state']) {
    mkdirSync(join(tmpDir, sub), { recursive: true });
  }
  const uiDir = join(tmpDir, 'ui-dir');
  if (opts.useUiDir) mkdirSync(uiDir, { recursive: true });
  const setupToml = opts.setup ? opts.setup(tmpDir) : '';
  const cfg = join(tmpDir, 'xdg', 'config.toml');
  writeFileSync(
    cfg,
    [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      'theme = "terminal-one-dark"',
      'color_scheme = "dark"',
      ...(opts.useUiDir ? [`frontend_dir = ${JSON.stringify(uiDir)}`] : []),
      '',
      setupToml,
      opts.extraToml ?? '',
      '',
    ].join('\n'),
    { mode: 0o600 },
  );
  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const k of Object.keys(env)) {
    if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_') || k === 'IMP_CONFIG' || k === 'IMPROMPTU_CONFIG') {
      delete env[k];
    }
  }
  Object.assign(env, {
    HOME: join(tmpDir, 'home'),
    XDG_CONFIG_HOME: join(tmpDir, 'xdg'),
    XDG_STATE_HOME: join(tmpDir, 'state'),
    IMP_REPO_ROOT: REPO_ROOT,
    ...(opts.useUiDir ? {} : { IMP_UI_ASSETS_ROOT: REPO_ROOT }),
    IMP_STORE_NO_DAEMON: '1',
  });
  let log = '';
  const proc = spawn(
    IMP_BIN,
    [
      'serve', 'ui',
      '--config', cfg,
      '--state', join(tmpDir, 'data', 'store.db'),
      '--bind', '127.0.0.1',
      '--port', String(port),
      '--no-auth',
      '--no-hot-reload',
    ],
    { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
  );
  proc.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  let ready = false;
  try {
    for (let i = 0; i < 150 && !ready; i++) {
      if (proc.exitCode !== null) throw new Error(`imp ui exited ${proc.exitCode}: ${log}`);
      try {
        ready = (await fetch(`${baseUrl}/readyz`)).ok;
      } catch {
        // Wait for loopback listener.
      }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `imp ui did not become ready: ${log}`);
  } catch (err) {
    await stopProc(proc);
    await rmDirAsync(tmpDir);
    throw err;
  }
  const apiJson = async (
    method: string,
    path: string,
    body?: unknown,
  ): Promise<{ status: number; data: Record<string, unknown> }> => {
    const res = await fetch(`${baseUrl}${path}`, {
      method,
      headers: {
        Origin: baseUrl,
        Accept: 'application/json',
        ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
      },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
    });
    const text = await res.text();
    assert.ok(res.status < 500, `${method} ${path} returned HTTP ${res.status}: ${text}`);
    let data: Record<string, unknown> = {};
    if (text) {
      try {
        data = JSON.parse(text) as Record<string, unknown>;
      } catch (err) {
        if (res.status < 400) throw err;
      }
    }
    return { status: res.status, data };
  };
  return {
    baseUrl,
    tmpDir,
    uiDir,
    apiJson,
    stop: async () => {
      await stopProc(proc);
      await rmDirAsync(tmpDir);
    },
  };
}

interface SeededIds {
  readonly messageId: string;
  readonly taskId: string;
  readonly agentName: string;
}

async function seedGenericWorkspaceData(srv: StartedServer): Promise<SeededIds> {
  const rootMsg = await dsSeedReply(srv.baseUrl, { body: 'Consistency root post', channel: 'main' });
  const messageId = rootMsg.id;
  if (messageId) {
    await dsSeedReply(srv.baseUrl, { body: 'Consistency thread reply', channel: 'main', thread_id: messageId });
  }
  const taskRes = await dsSeedTask(srv.baseUrl, { title: 'Consistency audit item', status: 'in_progress' });
  const taskId = taskRes.id;
  const agentName = 'alpha';
  await dsCommit(srv.baseUrl, [{
    PutNode: {
      id: `agent:${agentName}`,
      tags: ['actor', 'agent', 'role:lead'],
      body: {
        name: agentName,
        spec: { role: 'lead', model: 'model-a' },
        meta: { status: 'idle', heartbeat_ms: Date.now() },
      },
    },
  }]);
  return { messageId, taskId, agentName };
}

interface ViewInvariantReport {
  readonly activeView: string;
  readonly containerFound: boolean;
  readonly containerHidden: boolean;
  readonly containerInert: boolean;
  readonly containerPointerEvents: string;
  readonly containerSlideState: string;
  readonly primaryInert: boolean;
  readonly primaryPointerEvents: string;
  readonly primaryMounted: boolean;
  readonly docOverflowPx: number;
  readonly bodyOverflowPx: number;
  readonly containerBleedPx: number;
  readonly scrollerOverflows: readonly string[];
  readonly rawSelects: readonly string[];
  readonly rawDialogs: readonly string[];
  readonly offscreenOverlays: readonly string[];
  readonly stuckInert: readonly string[];
  readonly stuckPointerNone: readonly string[];
  readonly scrollLocked: boolean;
  readonly viewportMatches: boolean;
  readonly strictSchemaSkipped: boolean;
}

interface LateralSwitchReport {
  readonly from: string;
  readonly to: string;
  readonly syncViewId: string;
  readonly toVisibleSync: boolean;
  readonly fromHiddenSync: boolean;
  readonly fromSlideState: string;
  readonly toSlideState: string;
  readonly slideAnimations: readonly string[];
  readonly toInert: boolean;
  readonly toPointerEvents: string;
}

interface OverlayCheckReport {
  readonly opened: boolean;
  readonly bleedPx: number;
  readonly railOverlapPx: number;
  readonly closedAfterEsc: boolean;
  readonly stuckAfterEsc: readonly string[];
  readonly scrollLockedAfterEsc: boolean;
}

describe('dynamic all-view UI consistency contract CDP (task-384)', { skip: SKIP }, () => {
  let chr: ChildProcess | null = null;
  let chrTmp = '';
  let cdp!: Cdp;
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const http5xx: string[] = [];

  const clearErrors = (): void => {
    consoleErrors.length = 0;
    pageErrors.length = 0;
    http5xx.length = 0;
  };

  const assertZeroErrors = (ctx: string): void => {
    assert.deepEqual(pageErrors, [], `${ctx}: expected 0 uncaught page errors`);
    assert.deepEqual(consoleErrors, [], `${ctx}: expected 0 console.error calls`);
    assert.deepEqual(http5xx, [], `${ctx}: expected 0 HTTP >= 500 responses`);
  };

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', {
      expression: `(async () => {\n${body}\n})()`,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'Runtime.evaluate failed');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFrames = async (count = 2): Promise<void> => {
    await ev(`
      for (let i = 0; i < ${count}; i++) {
        await new Promise((r) => requestAnimationFrame(r));
      }
    `);
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 10_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const deadline = performance.now() + ${timeoutMs};
      for (;;) {
        if (${expr}) return true;
        if (performance.now() >= deadline) return false;
        await new Promise((r) => requestAnimationFrame(r));
      }
    `);
    assert.equal(ok, true, `timed out waiting for ${label}`);
  };

  const setViewport = async (vp: ViewportSpec): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: vp.width,
      height: vp.height,
      deviceScaleFactor: 1,
      mobile: vp.mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', {
      enabled: vp.mobile,
      ...(vp.mobile ? { maxTouchPoints: 5 } : {}),
    });
    await ev(`document.querySelector('#shell')?.measure?.();`);
    await waitFrames(2);
  };

  const dispatchKey = async (key: string, code: string, vk: number): Promise<void> => {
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
  };

  const pressEscape = async (): Promise<void> => {
    await dispatchKey('Escape', 'Escape', 27);
  };

  const waitForAnimationsSettled = async (selector: string): Promise<void> => {
    await waitFor(
      `(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el) return true;
        return !el.dataset.slideState;
      })()`,
      `slide state settled on ${selector}`,
    );
    await waitFrames(2);
  };

  const openAndWaitView = async (pg: ManifestPage): Promise<void> => {
    await ev(`
      const wb = window.__impWorkbench;
      wb.closeDetail();
      wb.navigateView(${JSON.stringify(pg.id)});
    `);
    await waitFor(
      `(() => {
        const wb = window.__impWorkbench;
        if (!wb || wb.view.peek() !== ${JSON.stringify(pg.id)}) return false;
        const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
        if (!root || root.hidden) return false;
        if (${JSON.stringify(pg.mode)} === 'frame') {
          return Boolean(root.querySelector('imp-frame, iframe, imp-state-card'));
        }
        const slot = root.querySelector('[data-widget-slot]');
        if (!slot) return false;
        if (slot.childElementCount > 0) return true;
        // Only tolerate an empty slot when a bridged v2 widget's own strict paramsSchema
        // rejects the host-projected 'view' key (additionalProperties: false without 'view').
        // Every other registered view must finish mounting real DOM children.
        const wid = slot.dataset.widgetSlot ?? '';
        const ps = wid ? wb.widgets.get?.(wid)?.manifest?.paramsSchema : undefined;
        const rejectsHostView = Boolean(
          ps
          && ps.additionalProperties === false
          && !(ps.properties && Object.prototype.hasOwnProperty.call(ps.properties, 'view')),
        );
        return Boolean(wid && wb.pluginsSettled.peek() && rejectsHostView);
      })()`,
      `page "${pg.id}" (${pg.plugin}, nav=${pg.nav}, mode=${pg.mode}) mounted`,
    );
    await waitFrames(2);
  };

  const probeActiveView = async (pg: ManifestPage, vp: ViewportSpec): Promise<ViewInvariantReport> =>
    ev<ViewInvariantReport>(`
      const describeEl = (el) => {
        const tag = el.tagName.toLowerCase();
        const id = el.id ? '#' + el.id : '';
        const cls = typeof el.className === 'string' && el.className.trim()
          ? '.' + el.className.trim().split(/\\s+/).slice(0, 2).join('.')
          : '';
        return tag + id + cls;
      };
      const isVisible = (el) => {
        if (!(el instanceof HTMLElement) || el.hidden) return false;
        const cs = getComputedStyle(el);
        if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const docEl = document.documentElement;
      const body = document.body;
      const docOverflowPx = Math.max(0, Math.ceil(docEl.scrollWidth - vw));
      const bodyOverflowPx = body ? Math.max(0, Math.ceil(body.scrollWidth - vw)) : 0;

      const wb = window.__impWorkbench;
      const viewRoot = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
      const primaryPane = viewRoot instanceof HTMLElement
        ? (viewRoot.tagName.toLowerCase() === 'imp-split'
            ? viewRoot.querySelector(':scope > imp-pane')
            : viewRoot)
        : null;
      const primarySlot = (primaryPane ?? viewRoot)?.querySelector?.('[data-widget-slot]') ?? null;
      const vr = viewRoot instanceof HTMLElement ? viewRoot.getBoundingClientRect() : null;
      const containerBleedPx = vr && vr.width > 0
        ? Math.max(0, Math.round(Math.max(-vr.left, vr.right - vw)))
        : 0;

      const scrollerOverflows = [];
      if (viewRoot instanceof HTMLElement) {
        for (const el of viewRoot.querySelectorAll('*')) {
          if (!(el instanceof HTMLElement) || !isVisible(el)) continue;
          const cs = getComputedStyle(el);
          const ox = cs.overflowX;
          if (ox === 'auto' || ox === 'scroll') continue;
          const oy = cs.overflowY;
          if ((oy === 'auto' || oy === 'scroll') && el.scrollWidth > el.clientWidth + 1) {
            scrollerOverflows.push(describeEl(el) + ':' + Math.round(el.scrollWidth - el.clientWidth) + 'px');
          }
        }
      }

      const rawSelects = [...document.querySelectorAll('select, option, optgroup')]
        .filter((el) => !el.closest('imp-select'))
        .map(describeEl);
      const rawDialogs = [...document.querySelectorAll('dialog')]
        .filter((el) => !el.closest('imp-dialog, imp-confirm-gate'))
        .map(describeEl);

      const rail = document.querySelector('#shell [data-slot="rail"][data-nav-mode="rail"]');
      const railRect = rail instanceof HTMLElement && isVisible(rail) ? rail.getBoundingClientRect() : null;
      const overlayCandidates = new Set([
        ...document.querySelectorAll(
          'imp-popover[open], imp-tooltip[open], imp-menu[open], imp-select[open], imp-dialog[open], imp-confirm-gate[open], imp-drawer[open], imp-sheet[open], dialog[open], [role="dialog"], [role="alertdialog"], [role="tooltip"]',
        ),
        ...document.querySelectorAll('[popover]'),
      ]);
      const offscreenOverlays = [];
      for (const el of overlayCandidates) {
        if (!(el instanceof HTMLElement)) continue;
        const isPop = el.hasAttribute('popover');
        const popOpen = isPop && el.matches(':popover-open');
        const attrOpen = el.hasAttribute('open');
        if (isPop && !popOpen && !attrOpen) continue;
        if (!isVisible(el)) continue;
        const r = el.getBoundingClientRect();
        const bleed = Math.max(
          0,
          Math.round(Math.max(-r.left - 1, -r.top - 1, r.right - vw - 1, r.bottom - vh - 1)),
        );
        if (bleed > 0) {
          offscreenOverlays.push(describeEl(el) + ':bleed=' + bleed + 'px');
        }
        if (railRect && el.hasAttribute('data-imp-aux')) {
          const ix = Math.min(r.right, railRect.right) - Math.max(r.left, railRect.left);
          const iy = Math.min(r.bottom, railRect.bottom) - Math.max(r.top, railRect.top);
          if (ix > 1 && iy > 1) {
            offscreenOverlays.push(describeEl(el) + ':rail-overlap=' + Math.round(ix) + 'px');
          }
        }
      }

      const stuckInert = [];
      const stuckPointerNone = [];
      for (const target of [
        body,
        document.querySelector('#shell'),
        document.querySelector('#pane-topbar'),
        document.querySelector('#pane-bottombar'),
        primaryPane,
        primarySlot,
      ]) {
        if (!(target instanceof HTMLElement) || target.hidden) continue;
        if (target.inert) stuckInert.push(describeEl(target));
        const pe = getComputedStyle(target).pointerEvents;
        if (pe === 'none' && target.id !== 'pane-bottombar') {
          // Bottom bar wrapper itself may pass-through around child controls;
          // body, shell, topbar, and active view panes/slots must remain hit-testable.
          stuckPointerNone.push(describeEl(target));
        }
      }

      const slotWid = primarySlot?.dataset?.widgetSlot ?? '';
      const slotSchema = slotWid ? wb?.widgets?.get?.(slotWid)?.manifest?.paramsSchema : undefined;
      const strictSchemaSkipped = Boolean(
        ${JSON.stringify(pg.mode)} !== 'frame'
        && primarySlot
        && primarySlot.childElementCount === 0
        && slotSchema
        && slotSchema.additionalProperties === false
        && !(slotSchema.properties && Object.prototype.hasOwnProperty.call(slotSchema.properties, 'view')),
      );
      const primaryMounted = ${JSON.stringify(pg.mode)} === 'frame'
        ? Boolean(viewRoot?.querySelector('imp-frame, iframe, imp-state-card'))
        : Boolean(primarySlot && (primarySlot.childElementCount > 0 || strictSchemaSkipped));

      return {
        activeView: wb?.view.peek() ?? '',
        containerFound: viewRoot instanceof HTMLElement,
        containerHidden: viewRoot instanceof HTMLElement ? Boolean(viewRoot.hidden) : true,
        containerInert: viewRoot instanceof HTMLElement ? Boolean(viewRoot.inert) : false,
        containerPointerEvents: viewRoot instanceof HTMLElement ? getComputedStyle(viewRoot).pointerEvents : '',
        containerSlideState: viewRoot instanceof HTMLElement ? (viewRoot.dataset.slideState ?? '') : '',
        primaryInert: primaryPane instanceof HTMLElement ? Boolean(primaryPane.inert) : false,
        primaryPointerEvents: primaryPane instanceof HTMLElement ? getComputedStyle(primaryPane).pointerEvents : '',
        primaryMounted,
        docOverflowPx,
        bodyOverflowPx,
        containerBleedPx,
        scrollerOverflows,
        rawSelects,
        rawDialogs,
        offscreenOverlays,
        stuckInert,
        stuckPointerNone,
        scrollLocked: docEl.style.overflow === 'hidden',
        viewportMatches: vw === ${vp.width} && vh === ${vp.height},
        strictSchemaSkipped,
      };
    `);

  const assertCleanView = (label: string, pg: ManifestPage, vp: ViewportSpec, r: ViewInvariantReport): void => {
    const ctx = `${label} [${vp.name}] view="${pg.id}" (plugin=${pg.plugin}, nav=${pg.nav})`;
    assert.equal(r.viewportMatches, true, `${ctx}: viewport mismatch`);
    assert.equal(r.activeView, pg.id, `${ctx}: active view mismatch`);
    assert.equal(r.containerFound, true, `${ctx}: missing [data-wb-view="${pg.id}"]`);
    assert.equal(r.containerHidden, false, `${ctx}: active view container is hidden`);
    assert.equal(r.primaryMounted, true, `${ctx}: primary slot did not mount`);
    assert.equal(r.docOverflowPx, 0, `${ctx}: document horizontal overflow ${r.docOverflowPx}px`);
    assert.equal(r.bodyOverflowPx, 0, `${ctx}: body horizontal overflow ${r.bodyOverflowPx}px`);
    assert.equal(r.containerBleedPx, 0, `${ctx}: active container viewport bleed ${r.containerBleedPx}px`);
    assert.deepEqual(r.scrollerOverflows, [], `${ctx}: vertical scroller horizontal overflow`);
    assert.deepEqual(r.rawSelects, [], `${ctx}: raw <select>/<option>/<optgroup> found`);
    assert.deepEqual(r.rawDialogs, [], `${ctx}: raw <dialog> outside <imp-dialog>/<imp-confirm-gate> found`);
    assert.deepEqual(r.offscreenOverlays, [], `${ctx}: off-screen or rail-overlapping open overlay`);
    assert.equal(r.containerInert, false, `${ctx}: active view container stuck inert`);
    assert.equal(r.primaryInert, false, `${ctx}: primary pane stuck inert`);
    assert.notEqual(r.containerPointerEvents, 'none', `${ctx}: active container stuck pointer-events: none`);
    assert.notEqual(r.primaryPointerEvents, 'none', `${ctx}: primary pane stuck pointer-events: none`);
    assert.equal(r.containerSlideState, '', `${ctx}: lingering data-slide-state="${r.containerSlideState}"`);
    assert.deepEqual(r.stuckInert, [], `${ctx}: stuck inert surface`);
    assert.deepEqual(r.stuckPointerNone, [], `${ctx}: stuck pointer-events: none surface`);
    assert.equal(r.scrollLocked, false, `${ctx}: documentElement stuck overflow: hidden`);
    assertZeroErrors(ctx);
  };

  const detailSeedValue = (pg: ManifestPage, seeded: SeededIds): string => {
    const dp = pg.detailParam ?? '';
    if (dp === 'thread' && seeded.messageId) return seeded.messageId;
    if (dp === 'task' && seeded.taskId) return seeded.taskId;
    if (dp === 'agent' && seeded.agentName) return seeded.agentName;
    return `probe-${pg.id}-1`;
  };

  const auditSplitDetailEscape = async (
    label: string,
    pg: ManifestPage,
    vp: ViewportSpec,
    seeded: SeededIds,
  ): Promise<void> => {
    assert.equal(pg.layout, 'split');
    assert.ok(pg.detailParam, `${label}: split page "${pg.id}" missing detailParam`);
    await openAndWaitView(pg);
    const seedVal = detailSeedValue(pg, seeded);
    const viewSel = `[data-wb-view=${JSON.stringify(pg.id)}]`;
    const opened = await ev<boolean>(`
      const wb = window.__impWorkbench;
      // Blur editable input so Escape hits the split-detail layer cleanly.
      if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
      return wb.openDetail(${JSON.stringify(seedVal)}, { pageId: ${JSON.stringify(pg.id)}, focusOmnibox: false });
    `);
    assert.equal(opened, true, `${label} [${vp.name}] split "${pg.id}": openDetail returned false`);
    await waitFor(
      `(() => {
        const sp = document.querySelector(${JSON.stringify(viewSel)});
        const panes = sp ? sp.querySelectorAll(':scope > imp-pane') : [];
        const dp = panes[1];
        return Boolean(dp && !dp.hidden && dp.getBoundingClientRect().width > 0);
      })()`,
      `${label} [${vp.name}] split "${pg.id}" detail pane visible`,
    );
    await waitForAnimationsSettled(`${viewSel} > imp-pane:nth-of-type(2)`);

    // While detail is open: 0px horizontal overflow, zero raw select/dialog, zero off-screen overlays,
    // and open detail pane itself is interactive (neither inert nor pointer-events: none).
    const openState = await ev<{
      docOverflowPx: number;
      detailInert: boolean;
      detailPe: string;
      detailBleedPx: number;
      rawSelects: number;
      rawDialogs: number;
    }>(`
      const vw = window.innerWidth;
      const sp = document.querySelector(${JSON.stringify(viewSel)});
      const dp = sp.querySelectorAll(':scope > imp-pane')[1];
      const r = dp.getBoundingClientRect();
      return {
        docOverflowPx: Math.max(0, Math.ceil(document.documentElement.scrollWidth - vw)),
        detailInert: Boolean(dp.inert),
        detailPe: getComputedStyle(dp).pointerEvents,
        detailBleedPx: Math.max(0, Math.round(Math.max(-r.left - 1, r.right - vw - 1))),
        rawSelects: [...document.querySelectorAll('select, option, optgroup')].filter((e) => !e.closest('imp-select')).length,
        rawDialogs: [...document.querySelectorAll('dialog')].filter((e) => !e.closest('imp-dialog, imp-confirm-gate')).length,
      };
    `);
    const ctx = `${label} [${vp.name}] split-detail "${pg.id}"`;
    assert.equal(openState.docOverflowPx, 0, `${ctx}: open detail horizontal overflow`);
    assert.equal(openState.detailBleedPx, 0, `${ctx}: open detail bleeds outside viewport`);
    assert.equal(openState.detailInert, false, `${ctx}: open detail pane must not be inert`);
    assert.notEqual(openState.detailPe, 'none', `${ctx}: open detail pane must be hit-testable`);
    assert.equal(openState.rawSelects, 0, `${ctx}: raw <select> inside open detail`);
    assert.equal(openState.rawDialogs, 0, `${ctx}: raw <dialog> inside open detail`);
    const openProbe = await probeActiveView(pg, vp);
    assert.deepEqual(openProbe.offscreenOverlays, [], `${ctx}: off-screen overlay while detail open`);

    // Dismiss via real Escape key (blur any auto-focused editable input first; if a page opened
    // an inner sub-overlay first, at most 2 Escapes must close the detail cleanly).
    await ev(`
      const ae = document.activeElement;
      if (ae instanceof HTMLInputElement || ae instanceof HTMLTextAreaElement || (ae instanceof HTMLElement && ae.isContentEditable)) {
        ae.blur();
      }
    `);
    await pressEscape();
    const closedOnFirst = await ev<boolean>(`
      const deadline = performance.now() + 1500;
      const dpKey = ${JSON.stringify(pg.detailParam)};
      for (;;) {
        const cur = window.__impWorkbench.params.peek()[dpKey] ?? '';
        if (!cur) return true;
        if (performance.now() >= deadline) return false;
        await new Promise((r) => requestAnimationFrame(r));
      }
    `);
    if (!closedOnFirst) {
      await pressEscape();
    }
    await waitFor(
      `(() => {
        const wb = window.__impWorkbench;
        const cur = wb.params.peek()[${JSON.stringify(pg.detailParam)}] ?? '';
        if (cur) return false;
        const sp = document.querySelector(${JSON.stringify(viewSel)});
        const panes = sp ? sp.querySelectorAll(':scope > imp-pane') : [];
        const lp = panes[0];
        const dp = panes[1];
        return Boolean(lp && dp && dp.hidden && !dp.dataset.slideState && !lp.hidden);
      })()`,
      `${ctx}: Escape closes detail pane and settles exit slide`,
    );
    await waitFrames(2);

    const afterState = await probeActiveView(pg, vp);
    assertCleanView(`${label}:post-esc`, pg, vp, afterState);
    const closedDetail = await ev<{ hidden: boolean; width: number; scrims: number }>(`
      const sp = document.querySelector(${JSON.stringify(viewSel)});
      const dp = sp.querySelectorAll(':scope > imp-pane')[1];
      return {
        hidden: Boolean(dp.hidden),
        width: Math.round(dp.getBoundingClientRect().width),
        scrims: [...document.querySelectorAll('.imp-drawer-scrim')].filter((e) => e instanceof HTMLElement && !e.hidden && e.getBoundingClientRect().width > 0).length,
      };
    `);
    assert.equal(closedDetail.hidden, true, `${ctx}: detail pane not hidden after Escape`);
    assert.equal(closedDetail.width, 0, `${ctx}: closed detail pane width ${closedDetail.width}px != 0`);
    assert.equal(closedDetail.scrims, 0, `${ctx}: lingering visible drawer scrim after Escape`);
  };

  const auditOpenableOverlays = async (label: string, vp: ViewportSpec, activePg: ManifestPage): Promise<void> => {
    let openedCount = 0;
    const checkOverlayGeometryAndEscape = async (
      name: string,
      openSel: string,
      triggerOpen: () => Promise<boolean>,
    ): Promise<void> => {
      const didOpen = await triggerOpen();
      if (!didOpen) return;
      openedCount++;
      await waitFor(
        `(() => {
          const el = document.querySelector(${JSON.stringify(openSel)});
          if (!(el instanceof HTMLElement)) return false;
          const surf = el.tagName.toLowerCase() === 'imp-dialog' ? el.querySelector('dialog[open]') : el;
          if (!(surf instanceof HTMLElement)) return false;
          const r = surf.getBoundingClientRect();
          return r.width > 0 && r.height > 0;
        })()`,
        `${label} [${vp.name}] overlay "${name}" visible`,
      );
      await waitFrames(2);
      const geom = await ev<{ bleedPx: number; railOverlapPx: number; rawSelects: number; rawDialogs: number }>(`
        const vw = window.innerWidth;
        const vh = window.innerHeight;
        const el = document.querySelector(${JSON.stringify(openSel)});
        const surf = el.tagName.toLowerCase() === 'imp-dialog' ? (el.querySelector('dialog[open]') ?? el) : el;
        const r = surf.getBoundingClientRect();
        const bleedPx = Math.max(0, Math.round(Math.max(-r.left - 1, -r.top - 1, r.right - vw - 1, r.bottom - vh - 1)));
        let railOverlapPx = 0;
        const rail = document.querySelector('#shell [data-slot="rail"][data-nav-mode="rail"]');
        if (rail instanceof HTMLElement && el.hasAttribute('data-imp-aux')) {
          const rr = rail.getBoundingClientRect();
          if (rr.width > 0 && rr.height > 0) {
            const ix = Math.min(r.right, rr.right) - Math.max(r.left, rr.left);
            const iy = Math.min(r.bottom, rr.bottom) - Math.max(r.top, rr.top);
            if (ix > 1 && iy > 1) railOverlapPx = Math.round(ix);
          }
        }
        return {
          bleedPx,
          railOverlapPx,
          rawSelects: [...document.querySelectorAll('select, option, optgroup')].filter((e) => !e.closest('imp-select')).length,
          rawDialogs: [...document.querySelectorAll('dialog')].filter((e) => !e.closest('imp-dialog, imp-confirm-gate')).length,
        };
      `);
      assert.equal(geom.bleedPx, 0, `${label} [${vp.name}] overlay "${name}" viewport bleed ${geom.bleedPx}px`);
      assert.equal(geom.railOverlapPx, 0, `${label} [${vp.name}] overlay "${name}" rail overlap ${geom.railOverlapPx}px`);
      assert.equal(geom.rawSelects, 0, `${label} [${vp.name}] overlay "${name}" contains raw <select>`);
      assert.equal(geom.rawDialogs, 0, `${label} [${vp.name}] overlay "${name}" contains raw <dialog>`);

      await pressEscape();
      const report = await ev<OverlayCheckReport>(`
        const deadline = performance.now() + 3000;
        let closed = false;
        while (performance.now() < deadline) {
          const el = document.querySelector(${JSON.stringify(openSel)});
          const surf = el instanceof HTMLElement
            ? (el.tagName.toLowerCase() === 'imp-dialog' ? el.querySelector('dialog[open]') : el)
            : null;
          const exiting = el instanceof HTMLElement
            && (el.dataset.state === 'exiting' || Boolean(el.dataset.slideState));
          if (
            (!el || el.hidden || !surf || surf.getBoundingClientRect().width === 0)
            && !exiting
            && document.documentElement.style.overflow !== 'hidden'
          ) {
            closed = true;
            break;
          }
          await new Promise((r) => requestAnimationFrame(r));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const stuck = [];
        for (const el of document.querySelectorAll('body, #shell, #pane-topbar, [data-wb-view]:not([hidden]), [data-wb-view]:not([hidden]) > imp-pane:not([hidden])')) {
          if (!(el instanceof HTMLElement)) continue;
          if (el.inert) stuck.push(el.tagName.toLowerCase() + (el.id ? '#' + el.id : '') + ':inert');
          if (getComputedStyle(el).pointerEvents === 'none') {
            stuck.push(el.tagName.toLowerCase() + (el.id ? '#' + el.id : '') + ':pointer-events-none');
          }
        }
        return {
          opened: true,
          bleedPx: 0,
          railOverlapPx: 0,
          closedAfterEsc: closed,
          stuckAfterEsc: stuck,
          scrollLockedAfterEsc: document.documentElement.style.overflow === 'hidden',
        };
      `);
      assert.equal(report.closedAfterEsc, true, `${label} [${vp.name}] overlay "${name}" did not close on Escape`);
      assert.deepEqual(report.stuckAfterEsc, [], `${label} [${vp.name}] overlay "${name}" left stuck inert/pointer-events`);
      assert.equal(report.scrollLockedAfterEsc, false, `${label} [${vp.name}] overlay "${name}" left document scroll-locked`);
      assertZeroErrors(`${label} [${vp.name}] overlay "${name}"`);
    };

    await openAndWaitView(activePg);

    // 1. Dynamically discover any `[data-imp-aux]` nav-widget popovers and open via keyboard aux key.
    if (!vp.mobile) {
      const auxSlotIds = await ev<string[]>(`
        const out = [];
        for (const pop of document.querySelectorAll('#shell imp-popover[data-imp-aux]')) {
          const btn = pop.closest('[data-nav-widget]')?.querySelector('button[data-slot-id]');
          if (btn instanceof HTMLButtonElement && !btn.hidden && !btn.disabled && !btn.inert && btn.dataset.slotId) {
            out.push(btn.dataset.slotId);
          }
        }
        return [...new Set(out)];
      `);
      for (const slotId of auxSlotIds) {
        await checkOverlayGeometryAndEscape(
          `aux-popover:${slotId}`,
          'imp-popover[data-imp-aux][open]',
          async () => {
            const isRail = await ev<boolean>(`
              const btn = document.querySelector('button[data-slot-id=' + JSON.stringify(${JSON.stringify(slotId)}) + ']');
              btn?.focus({ preventScroll: true });
              return Boolean(btn?.closest('[data-orientation="vertical"]'));
            `);
            if (isRail) await dispatchKey('ArrowRight', 'ArrowRight', 39);
            else await dispatchKey('ArrowUp', 'ArrowUp', 38);
            return ev<boolean>(`return Boolean(document.querySelector('imp-popover[data-imp-aux][open]'));`);
          },
        );
      }
    }

    // 2. Sync & Queue topbar popover (if visible at this viewport).
    await checkOverlayGeometryAndEscape(
      'sync-popover',
      'imp-popover.imp-wb-sync-popover[open]',
      () => ev<boolean>(`
        const btn = document.querySelector('#pane-topbar .imp-wb-sync-chip');
        if (!(btn instanceof HTMLButtonElement) || btn.hidden || btn.disabled || btn.getBoundingClientRect().width === 0) {
          return false;
        }
        btn.click();
        return true;
      `),
    );

    // 3. Omnibox `?` view-jump browse popup.
    await checkOverlayGeometryAndEscape(
      'omnibox-browse',
      '.imp-cmp-ac-popup:not([hidden])',
      async () => {
        const opened = await ev<boolean>(`
          const wb = window.__impWorkbench;
          if (!wb?.omnibox?.element?.openBrowse) return false;
          wb.omnibox.element.openBrowse('?');
          return true;
        `);
        await waitFrames(2);
        return opened && await ev<boolean>(`return Boolean(document.querySelector('.imp-cmp-ac-popup:not([hidden])'));`);
      },
    );

    // 4. Feedback modal dialog (if enabled in shell chrome).
    await checkOverlayGeometryAndEscape(
      'feedback-overlay',
      'imp-dialog[data-widget="workbench.feedback"][open]',
      async () => {
        const ok = await ev<boolean>(`
          const btn = document.querySelector('#imp-wb-feedback-btn');
          if (!(btn instanceof HTMLButtonElement) || btn.hidden || btn.disabled || btn.getBoundingClientRect().width === 0) {
            return false;
          }
          btn.click();
          const deadline = performance.now() + 5000;
          while (performance.now() < deadline) {
            if (document.querySelector('imp-dialog[data-widget="workbench.feedback"][open] dialog[open]')) return true;
            await new Promise((r) => requestAnimationFrame(r));
          }
          return false;
        `);
        return ok;
      },
    );

    // 5. Re-verify active view invariants after all openable overlays dismiss.
    assert.ok(openedCount >= 1, `${label} [${vp.name}]: expected >= 1 openable overlay exercised`);
    const viewReport = await probeActiveView(activePg, vp);
    assertCleanView(`${label}:post-overlays`, activePg, vp, viewReport);
  };

  const auditZeroMsLateralPrimarySwitching = async (
    label: string,
    primaryPages: readonly ManifestPage[],
    vp: ViewportSpec,
  ): Promise<void> => {
    if (primaryPages.length < 2) return;
    await openAndWaitView(primaryPages[0]!);
    // Warm every primary page once so module mount & lateral switching are both covered,
    // then verify every lateral transition across the full primary cycle (both programmatic
    // and real nav-slot click) completes in 0 ms on the synchronous dispatch frame.
    for (const pg of primaryPages.slice(1)) {
      await openAndWaitView(pg);
    }
    const sequence = [primaryPages[primaryPages.length - 1]!, ...primaryPages];
    for (let i = 0; i < sequence.length - 1; i++) {
      const from = sequence[i]!;
      const to = sequence[i + 1]!;
      const useClick = i % 2 === 1;
      const rep = await ev<LateralSwitchReport>(`
        const fromId = ${JSON.stringify(from.id)};
        const toId = ${JSON.stringify(to.id)};
        const fromEl = document.querySelector('[data-wb-view=' + JSON.stringify(fromId) + ']');
        const toEl = document.querySelector('[data-wb-view=' + JSON.stringify(toId) + ']');
        const navBtn = ${JSON.stringify(useClick)}
          ? document.querySelector('[data-widget="workbench.nav"] button[data-slot-id=' + JSON.stringify(toId) + ']')
          : null;
        if (navBtn instanceof HTMLButtonElement && !navBtn.hidden && !navBtn.disabled && !navBtn.inert) {
          navBtn.click();
        } else {
          window.__impWorkbench.navigateView(toId);
        }
        const syncViewId = window.__impWorkbench.view.peek();
        const toVisibleSync = Boolean(toEl instanceof HTMLElement && !toEl.hidden);
        const fromHiddenSync = Boolean(fromEl instanceof HTMLElement && fromEl.hidden);
        const fromSlideState = fromEl instanceof HTMLElement ? (fromEl.dataset.slideState ?? '') : '';
        const toSlideState = toEl instanceof HTMLElement ? (toEl.dataset.slideState ?? '') : '';
        const toPrimary = toEl instanceof HTMLElement
          ? (toEl.tagName.toLowerCase() === 'imp-split' ? toEl.querySelector(':scope > imp-pane') : toEl)
          : null;
        const slideAnimations = [];
        for (const el of [fromEl, toEl, toPrimary]) {
          if (!(el instanceof HTMLElement) || typeof el.getAnimations !== 'function') continue;
          for (const anim of el.getAnimations()) {
            if (anim.playState === 'running') {
              slideAnimations.push(el.tagName.toLowerCase() + (el.id ? '#' + el.id : ''));
            }
          }
        }
        return {
          from: fromId,
          to: toId,
          syncViewId,
          toVisibleSync,
          fromHiddenSync,
          fromSlideState,
          toSlideState,
          slideAnimations,
          toInert: toPrimary instanceof HTMLElement ? Boolean(toPrimary.inert) : false,
          toPointerEvents: toPrimary instanceof HTMLElement ? getComputedStyle(toPrimary).pointerEvents : '',
        };
      `);
      const ctx = `${label} [${vp.name}] lateral ${from.id} -> ${to.id} (${useClick ? 'click' : 'navigateView'})`;
      assert.equal(rep.syncViewId, to.id, `${ctx}: view signal did not switch synchronously (0 ms)`);
      assert.equal(rep.toVisibleSync, true, `${ctx}: target view not visible synchronously (0 ms)`);
      assert.equal(rep.fromHiddenSync, true, `${ctx}: previous view not hidden synchronously (0 ms)`);
      assert.equal(rep.fromSlideState, '', `${ctx}: previous view entered slide animation "${rep.fromSlideState}"`);
      assert.equal(rep.toSlideState, '', `${ctx}: target view entered slide animation "${rep.toSlideState}"`);
      assert.deepEqual(rep.slideAnimations, [], `${ctx}: lateral primary switch triggered running pane animation`);
      assert.equal(rep.toInert, false, `${ctx}: target view inert after lateral switch`);
      assert.notEqual(rep.toPointerEvents, 'none', `${ctx}: target view non-interactive after lateral switch`);
    }
    assertZeroErrors(`${label} [${vp.name}] lateral primary switching`);
  };

  const discoverControls = async (
    scopeSelectors: readonly string[],
    opts: { readonly excludeFeedback?: boolean; readonly includeFilter?: boolean } = {},
  ): Promise<DiscoveredViewControls> =>
    ev<DiscoveredViewControls>(`
      for (const old of document.querySelectorAll('[data-imp-rt-id]')) old.removeAttribute('data-imp-rt-id');
      const isVis = (el) => {
        if (!(el instanceof HTMLElement) || el.hidden || el.inert || el.closest('[hidden], [inert]')) return false;
        if (el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true') return false;
        const cs = getComputedStyle(el);
        if (cs.display === 'none' || cs.visibility === 'hidden' || cs.pointerEvents === 'none') return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };
      const isEditable = (el) =>
        el.matches('input, textarea, select, [contenteditable="true"], [role="combobox"], [role="textbox"]');
      const isNavSlot = (el) =>
        Boolean(el.dataset.slotId || el.closest('[data-nav-widget]'));
      const firstVis = (sel) =>
        [...document.querySelectorAll(sel)].find((n) => isVis(n)) ?? null;
      let tagSeq = 0;
      const makeSelector = (scopeSel, el, extraAttr) => {
        const tag = el.tagName.toLowerCase();
        const act = el.dataset.action ? '[data-action=' + JSON.stringify(el.dataset.action) + ']' : '';
        const part = el.dataset.part ? '[data-part=' + JSON.stringify(el.dataset.part) + ']' : '';
        const classes = typeof el.className === 'string'
          ? el.className.trim().split(/\\s+/).filter(Boolean).map((c) => '.' + CSS.escape(c)).join('')
          : '';
        const candidates = [];
        if (act || part || classes) candidates.push(scopeSel + ' ' + tag + classes + act + part + extraAttr);
        if (el.id) candidates.push('#' + CSS.escape(el.id));
        for (const cand of candidates) {
          if (firstVis(cand) === el) return { selector: cand, tagged: false };
        }
        const id = 'rt-' + (++tagSeq);
        el.setAttribute('data-imp-rt-id', id);
        return { selector: '[data-imp-rt-id="' + id + '"]', tagged: true };
      };
      const sigOf = (el, hp) => {
        const cls = typeof el.className === 'string'
          ? el.className.trim().split(/\\s+/).filter(Boolean).sort().join('.')
          : '';
        return [el.tagName.toLowerCase(), el.dataset.action ?? '', el.dataset.part ?? '', cls, hp].join('|');
      };
      const seenPop = new Set();
      const seenDisc = new Set();
      const popups = [];
      const disclosures = [];
      let filterInputSelector = null;
      const excludeFb = ${JSON.stringify(Boolean(opts.excludeFeedback))};
      const includeFilter = ${JSON.stringify(Boolean(opts.includeFilter))};
      for (const scopeSel of ${JSON.stringify(scopeSelectors)}) {
        const scope = document.querySelector(scopeSel);
        if (!(scope instanceof HTMLElement)) continue;
        for (const el of scope.querySelectorAll('[aria-haspopup], [aria-expanded], summary')) {
          if (!isVis(el) || isEditable(el) || isNavSlot(el)) continue;
          if (excludeFb && el.id === 'imp-wb-feedback-btn') continue;
          const hp = (el.getAttribute('aria-haspopup') ?? '').trim();
          if (hp && hp !== 'false') {
            const sig = scopeSel + '::' + sigOf(el, hp);
            if (seenPop.has(sig)) continue;
            seenPop.add(sig);
            const built = makeSelector(scopeSel, el, '[aria-haspopup=' + JSON.stringify(hp) + ']');
            popups.push({ selector: built.selector, key: sigOf(el, hp), hasPopup: hp, tagged: built.tagged });
            continue;
          }
          const exp = el.tagName === 'SUMMARY'
            ? String(Boolean(el.parentElement?.hasAttribute('open')))
            : el.getAttribute('aria-expanded');
          if (exp === 'true' || exp === 'false') {
            const sig = scopeSel + '::' + sigOf(el, '');
            if (seenDisc.has(sig)) continue;
            seenDisc.add(sig);
            const built = makeSelector(scopeSel, el, el.tagName === 'SUMMARY' ? '' : '[aria-expanded]');
            disclosures.push({ selector: built.selector, key: sigOf(el, ''), hasPopup: '', tagged: built.tagged });
          }
        }
        if (includeFilter && !filterInputSelector && scopeSel !== '#pane-topbar') {
          const inpSel = scopeSel + ' imp-filter-box input, '
            + scopeSel + ' imp-input[type="search"] input, '
            + scopeSel + ' input[type="search"], '
            + scopeSel + ' input[data-imp-filter-input]';
          const inp = [...document.querySelectorAll(inpSel)].find((n) => n instanceof HTMLInputElement && isVis(n));
          if (inp) filterInputSelector = inpSel;
        }
      }
      return { popups, disclosures, filterInputSelector };
    `);

  const auditInteractionRoundtrips = async (
    label: string,
    pages: readonly ManifestPage[],
    splitPages: readonly ManifestPage[],
    vp: ViewportSpec,
    seeded: SeededIds,
    anchorPage: ManifestPage,
    opts: { readonly includeShell: boolean; readonly requirePopulated: boolean },
  ): Promise<readonly string[]> => {
    const modality: PointerModality = vp.mobile ? 'touch' : 'mouse';
    const failures: string[] = [];
    let popupCount = 0;
    let disclosureCount = 0;
    let filterCount = 0;
    let detailCount = 0;
    let iconHitCount = 0;
    const record = (rep: RoundtripReport): void => {
      if (rep.hitInnerIcon) iconHitCount++;
      if (!rep.ok) failures.push(formatRoundtripReport(rep));
    };
    // Clear prior :focus-visible tooltips between independent controls so a
    // previous trigger's hint is neither preserved by feedback nor consumes
    // the next control's Escape key.
    const settleBetweenControls = async (): Promise<void> => {
      await ev(`
        if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
        for (const tip of document.querySelectorAll('imp-tooltip[open]')) {
          if (typeof tip.hide === 'function') tip.hide();
          else tip.removeAttribute('open');
        }
        const dl = performance.now() + 350;
        while (document.querySelector('imp-tooltip:popover-open') && performance.now() < dl) {
          await new Promise((r) => requestAnimationFrame(r));
        }
      `);
    };

    if (opts.includeShell) {
      await openAndWaitView(anchorPage);
      const shellCtrls = await discoverControls([
        '#pane-rail',
        '#pane-bottombar',
        '[data-widget="workbench.nav"]',
      ]);
      const seenShellKeys = new Set<string>();
      for (const ctrl of shellCtrls.popups) {
        if (seenShellKeys.has(ctrl.key)) continue;
        seenShellKeys.add(ctrl.key);
        await settleBetweenControls();
        popupCount++;
        record(await auditOverlayRoundtrip(cdp, {
          label: `${label}[${vp.name}] shell:${ctrl.key}`,
          triggerSelector: ctrl.selector,
          modality,
          tabDismiss: ctrl.hasPopup === 'menu',
        }));
      }
      const hasFb = await ev<boolean>(`
        const b = document.querySelector('#imp-wb-feedback-btn');
        return b instanceof HTMLElement && !b.hidden && !b.hasAttribute('disabled') && b.getBoundingClientRect().width > 0;
      `);
      if (hasFb) {
        await settleBetweenControls();
        popupCount++;
        record(await auditOverlayRoundtrip(cdp, {
          label: `${label}[${vp.name}] shell:feedback`,
          triggerSelector: '#imp-wb-feedback-btn',
          modality,
          timeoutMs: 5000,
        }));
      }
      for (const ctrl of shellCtrls.disclosures) {
        if (seenShellKeys.has(ctrl.key)) continue;
        seenShellKeys.add(ctrl.key);
        await settleBetweenControls();
        disclosureCount++;
        record(await auditDisclosureRoundtrip(cdp, {
          label: `${label}[${vp.name}] shell-disc:${ctrl.key}`,
          triggerSelector: ctrl.selector,
          modality,
        }));
      }
      await settleBetweenControls();
      await ev(`for (const old of document.querySelectorAll('[data-imp-rt-id]')) old.removeAttribute('data-imp-rt-id');`);
    }

    for (const pg of pages) {
      await openAndWaitView(pg);
      const viewSel = `[data-wb-view=${JSON.stringify(pg.id)}]`;
      // Give async view widgets a brief settle window so skeletons resolve to real controls.
      await ev(`
        const dl = performance.now() + 500;
        const root = document.querySelector(${JSON.stringify(viewSel)});
        while (root && performance.now() < dl) {
          const skel = [...root.querySelectorAll('imp-skeleton')].some((s) => s instanceof HTMLElement && !s.hidden && s.getBoundingClientRect().width > 0);
          if (!skel) break;
          await new Promise((r) => setTimeout(r, 40));
        }
      `);
      if (pg.mode === 'module') {
        const ctrls = await discoverControls(['#pane-topbar', viewSel], {
          excludeFeedback: true,
          includeFilter: true,
        });
        for (const ctrl of ctrls.popups) {
          await settleBetweenControls();
          popupCount++;
          record(await auditOverlayRoundtrip(cdp, {
            label: `${label}[${vp.name}] ${pg.id}:${ctrl.key}`,
            triggerSelector: ctrl.selector,
            modality,
            tabDismiss: ctrl.hasPopup === 'menu',
            timeoutMs: 2500,
          }));
        }
        for (const ctrl of ctrls.disclosures) {
          await settleBetweenControls();
          disclosureCount++;
          record(await auditDisclosureRoundtrip(cdp, {
            label: `${label}[${vp.name}] ${pg.id}:disc:${ctrl.key}`,
            triggerSelector: ctrl.selector,
            modality,
          }));
        }
        if (ctrls.filterInputSelector) {
          await settleBetweenControls();
          filterCount++;
          record(await auditFilterEscapeRoundtrip(cdp, {
            label: `${label}[${vp.name}] ${pg.id}:filter-input`,
            modality,
            inputSelector: ctrls.filterInputSelector,
            ...(pg.filterParams.includes('q')
              ? { readValueExpr: `window.__impWorkbench.params.peek().q ?? ''` }
              : {}),
          }));
          if (pg.filterParams.includes('q')) {
            await ev(`window.__impWorkbench.setParams({ q: '' }, { history: 'replace' });`);
            await waitFrames(2);
          }
        }
        await ev(`for (const old of document.querySelectorAll('[data-imp-rt-id]')) old.removeAttribute('data-imp-rt-id');`);
      }
      if (pg.filterParams.includes('q')) {
        await settleBetweenControls();
        filterCount++;
        record(await auditFilterEscapeRoundtrip(cdp, {
          label: `${label}[${vp.name}] ${pg.id}:filter-param-q`,
          modality,
          seedExpr: `
            window.__impWorkbench.setParams({ q: 'zzz-roundtrip' }, { history: 'replace' });
            if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          `,
          readValueExpr: `window.__impWorkbench.params.peek().q ?? ''`,
        }));
        await ev(`window.__impWorkbench.setParams({ q: '' }, { history: 'replace' });`);
        await waitFrames(2);
      }
    }

    for (const pg of splitPages) {
      await openAndWaitView(pg);
      await settleBetweenControls();
      const dpKey = JSON.stringify(pg.detailParam!);
      const seedVal = JSON.stringify(detailSeedValue(pg, seeded));
      const pgId = JSON.stringify(pg.id);
      detailCount++;
      record(await auditDetailUnwindRoundtrip(cdp, {
        label: `${label}[${vp.name}] ${pg.id}:detail`,
        modality,
        openExpr: `
          const wb = window.__impWorkbench;
          if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
          wb.openDetail(${seedVal}, { pageId: ${pgId}, focusOmnibox: false });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const ae = document.activeElement;
          if (ae instanceof HTMLElement && ae.matches('input, textarea, [contenteditable="true"]')) ae.blur();
        `,
        isOpenExpr: `Boolean(window.__impWorkbench.params.peek()[${dpKey}])`,
        readViewExpr: `window.__impWorkbench.view.peek()`,
        backSelector: '#pane-topbar [data-action="nav-back"]',
        requireBackButton: true,
        timeoutMs: 2500,
      }));
      await ev(`window.__impWorkbench.closeDetail();`);
    }

    if (opts.requirePopulated) {
      assert.ok(popupCount >= 1, `${label} [${vp.name}]: expected >= 1 popup round-trip`);
      assert.ok(disclosureCount >= 1, `${label} [${vp.name}]: expected >= 1 disclosure round-trip`);
      assert.ok(filterCount >= 1, `${label} [${vp.name}]: expected >= 1 filter Escape round-trip`);
      assert.ok(iconHitCount >= 1, `${label} [${vp.name}]: expected >= 1 inner-icon hit`);
      assert.equal(detailCount, splitPages.length, `${label} [${vp.name}]: expected every split page audited`);
    }
    process.stdout.write(
      `ROUNDTRIP_AUDIT ${label}[${vp.name}] popups=${popupCount} disc=${disclosureCount} filters=${filterCount} details=${detailCount} icons=${iconHitCount} failures=${failures.length}\n`,
    );
    for (const f of failures) process.stdout.write(`  ${f}\n`);
    return failures;
  };

  const runManifestDrivenAudit = async (
    label: string,
    srv: StartedServer,
    opts: {
      readonly expectMinPlugins: number;
      readonly expectCustomPageId?: string;
      readonly fullRoundtrips?: boolean;
      readonly roundtripFailures?: string[];
    },
  ): Promise<readonly ManifestPage[]> => {
    clearErrors();
    const mvpRes = await srv.apiJson('GET', '/api/mvp/plugins');
    assert.equal(mvpRes.status, 200, `${label}: GET /api/mvp/plugins failed`);
    const manifest = mvpRes.data as unknown as WirePluginManifest;
    const pages = extractManifestPages(manifest);
    assert.ok(pages.length >= 2, `${label}: expected >= 2 manifest pages, got ${pages.length}`);

    const distinctPlugins = new Set(pages.map((p) => p.plugin));
    assert.ok(
      distinctPlugins.size >= opts.expectMinPlugins,
      `${label}: expected >= ${opts.expectMinPlugins} page-owning plugins, got ${[...distinctPlugins].join(', ')}`,
    );
    if (opts.expectCustomPageId) {
      assert.ok(
        pages.some((p) => p.id === opts.expectCustomPageId),
        `${label}: expected dynamic plugin page "${opts.expectCustomPageId}" in manifest`,
      );
    }

    const seeded = await seedGenericWorkspaceData(srv);
    await setViewport(VIEWPORTS[0]);
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/` });
    await waitFor(
      `Boolean(window.__impWorkbench && window.__impWorkbench.pluginsSettled.peek())`,
      `${label}: workbench + plugins settled`,
      15_000,
    );
    await waitFrames(2);

    // Verify SSR inline `#imp-mvp-plugins` and runtime `wb.pages` match `/api/mvp/plugins` 1:1.
    const discovered = await ev<{
      inlineIds: string[];
      runtimeIds: string[];
      runtimeNavs: Record<string, string>;
      navSlotIds: string[];
    }>(`
      const inlineEl = document.getElementById('imp-mvp-plugins');
      const inlineParsed = inlineEl?.textContent ? JSON.parse(inlineEl.textContent) : { enabled: [] };
      const inlineIds = (inlineParsed.enabled ?? [])
        .flatMap((e) => (e.pages ?? []).map((p) => p.id))
        .sort();
      const wbPages = window.__impWorkbench.pages.peek();
      const runtimeIds = wbPages.map((p) => p.id).sort();
      const runtimeNavs = Object.fromEntries(wbPages.map((p) => [p.id, p.nav]));
      const navSlotIds = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')]
        .filter((b) => b instanceof HTMLButtonElement && !b.hidden)
        .map((b) => b.dataset.slotId ?? '');
      return { inlineIds, runtimeIds, runtimeNavs, navSlotIds };
    `);
    const manifestIds = pages.map((p) => p.id).sort();
    assert.deepEqual(discovered.inlineIds, manifestIds, `${label}: #imp-mvp-plugins drifted from /api/mvp/plugins`);
    assert.deepEqual(discovered.runtimeIds, manifestIds, `${label}: wb.pages drifted from /api/mvp/plugins`);

    const primaryPages = pages
      .filter((p) => p.nav === 'primary')
      .sort((a, b) => a.navOrder - b.navOrder || a.id.localeCompare(b.id));
    const actionPages = pages.filter((p) => p.nav === 'actions');
    const hiddenNavPages = pages.filter((p) => p.nav === 'none');
    const splitPages = pages.filter((p) => p.layout === 'split' && Boolean(p.detailParam));

    // Must cover `nav = "actions"` (settings) and `nav = "none"` (plugin-owned non-rail views).
    assert.ok(actionPages.length >= 1, `${label}: expected >= 1 nav="actions" page`);
    assert.ok(hiddenNavPages.length >= 1, `${label}: expected >= 1 nav="none" page`);
    for (const pg of primaryPages) {
      assert.ok(discovered.navSlotIds.includes(pg.id), `${label}: primary page "${pg.id}" missing nav slot`);
    }
    for (const pg of hiddenNavPages) {
      assert.ok(!discovered.navSlotIds.includes(pg.id), `${label}: nav="none" page "${pg.id}" leaked into nav rail`);
    }

    // Seed a local omnibox draft so discoverable draft-listing surfaces render populated rows too.
    await ev(`
      const wb = window.__impWorkbench;
      wb.drafts?.set?.('omni:audit-target', {
        text: 'Unsent cross-view consistency draft',
        attachments: [],
        selectionStart: 0,
        selectionEnd: 0,
        updatedMs: Date.now(),
        origin: { view: wb.view.peek(), params: {} },
      });
    `);

    // Audit every discovered page (primary + actions + none) and alias across all 3 viewports.
    const strictSchemaSkippedIds = new Set<string>();
    for (const vp of VIEWPORTS) {
      await setViewport(vp);

      for (const pg of pages) {
        await openAndWaitView(pg);
        const rep = await probeActiveView(pg, vp);
        if (rep.strictSchemaSkipped) {
          assert.equal(pg.nav, 'none', `${label} [${vp.name}] nav="${pg.nav}" view "${pg.id}" rejected host params`);
          strictSchemaSkippedIds.add(pg.id);
        }
        assertCleanView(label, pg, vp, rep);
      }

      // Verify manifest-declared aliases resolve to their owning page with zero errors/overflow.
      if (!vp.mobile) {
        for (const pg of pages) {
          for (const alias of pg.aliases) {
            await ev(`window.__impWorkbench.navigateView(${JSON.stringify(alias.id)});`);
            await waitFor(
              `window.__impWorkbench.view.peek() === ${JSON.stringify(pg.id)}`,
              `${label}: alias "${alias.id}" -> "${pg.id}"`,
            );
            await waitFrames(2);
            const rep = await probeActiveView(pg, vp);
            assertCleanView(`${label}:alias:${alias.id}`, pg, vp, rep);
          }
        }
      }

      // Clean Escape dismiss + zero stuck inert / pointer-events: none on every split-detail page.
      for (const pg of splitPages) {
        await auditSplitDetailEscape(label, pg, vp, seeded);
      }

      // Clean Escape dismiss + zero off-screen bleed on openable shell/aux overlays.
      const anchorPage = primaryPages[0] ?? actionPages[0] ?? pages[0]!;
      await auditOpenableOverlays(label, vp, anchorPage);

      // Trusted-input interaction round-trips across all discovered views.
      if (opts.fullRoundtrips || !vp.mobile) {
        const rtFails = await auditInteractionRoundtrips(label, pages, splitPages, vp, seeded, anchorPage, {
          includeShell: Boolean(opts.fullRoundtrips),
          requirePopulated: Boolean(opts.fullRoundtrips),
        });
        if (opts.roundtripFailures) opts.roundtripFailures.push(...rtFails);
        else assert.deepEqual(rtFails, [], `${label} [${vp.name}] interaction round-trip failures:\n${rtFails.join('\n')}`);
      }

      // 0 ms lateral primary view switching across all enabled primary pages.
      await auditZeroMsLateralPrimarySwitching(label, primaryPages, vp);
    }

    assert.ok(
      strictSchemaSkippedIds.size <= 1,
      `${label}: unexpected views with strict paramsSchema rejecting host "view" key: ${[...strictSchemaSkippedIds].join(', ')}`,
    );
    assertZeroErrors(`${label}:complete`);
    return pages;
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required (set CHROME_BIN or install google-chrome/chromium)');
    assert.ok(IMP_BIN, 'IMP_BIN required (set IMP_BIN or build target/debug/imp)');
    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-uic-chr-'));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        `--remote-debugging-port=${cPort}`,
        `--user-data-dir=${chrTmp}`,
        'about:blank',
      ],
      { stdio: 'ignore' },
    );
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{
          type?: string;
          webSocketDebuggerUrl?: string;
        }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch {
        // Retry until DevTools listens.
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'Chrome DevTools WebSocket URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([
      cdp.send('Page.enable'),
      cdp.send('Runtime.enable'),
      cdp.send('Network.enable'),
    ]);
    cdp.on('Runtime.exceptionThrown', (p) => {
      pageErrors.push(JSON.stringify(p['exceptionDetails']));
    });
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') {
        consoleErrors.push(JSON.stringify(p['args']));
      }
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 500) {
        http5xx.push(`HTTP ${r.status}: ${r.url}`);
      }
    });
  });

  after(async () => {
    cdp?.close();
    await stopProc(chr);
    await rmDirAsync(chrTmp);
  });

  it('audits every manifest-discovered view (primary, actions, and none) across 1440x900, 375x812, and 443x862, and adapts cleanly when optional plugins are disabled or added', async () => {
    // Pass 1: Default full live-server manifest (all enabled built-in plugins & views).
    const fullSrv = await startServer();
    let fullPages: readonly ManifestPage[] = [];
    const disableCatalog = buildDisableKeysByPlugin(readRepoPluginCatalogRows(REPO_ROOT));
    assert.ok(disableCatalog.size > 0, 'expected repo plugin.toml disable catalog entries');
    const roundtripFailures: string[] = [];
    try {
      fullPages = await runManifestDrivenAudit('full-manifest', fullSrv, {
        expectMinPlugins: 2,
        fullRoundtrips: true,
        roundtripFailures,
      });
      const navKinds = new Set(fullPages.map((p) => p.nav));
      assert.equal(navKinds.has('primary'), true, 'expected nav="primary" views in full manifest');
      assert.equal(navKinds.has('actions'), true, 'expected nav="actions" views in full manifest');
      assert.equal(navKinds.has('none'), true, 'expected nav="none" views in full manifest');
    } finally {
      await fullSrv.stop();
    }

    // Pass 2: Dynamic plugin-set resilience — disable discovered optional non-workbench plugins
    // AND register a brand-new sandboxed `mode = "frame"` plugin page, confirming zero hardcoded
    // page assumptions and automatic coverage of newly added plugin pages.
    const optionalPlugins = [...new Set(
      fullPages
        .map((p) => p.plugin)
        .filter((name) => name !== WORKBENCH_PLUGIN && !disableCatalog.get(name)?.pinned),
    )].sort();
    const toDisable = optionalPlugins.filter((_, idx) => idx % 2 === 1);
    const disableKeys = [...new Set(
      toDisable.flatMap((name) => disableCatalog.get(name)?.keys ?? [name]),
    )].sort();
    const disableToml = disableKeys.map((name) => `[plugins.${name}]\nenabled = false\n`).join('\n');

    const extSha16 = 'a1b2c3d4e5f60718';
    const dynamicSrv = await startServer({
      extraToml: disableToml,
      useUiDir: true,
    });
    try {
      stageUiDirAssets(dynamicSrv.uiDir, `plugin-assets/ext_audit_page/${extSha16}`, {
        'ui/dist/board.js': [
          'const bf = window.impFrame;',
          'await bf.ready;',
          'const root = document.createElement("main");',
          'root.textContent = "Dynamic plugin page ready";',
          'document.body.appendChild(root);',
          'bf.notifyReady();',
          '',
        ].join('\n'),
      });
      const baseMvp = await readMvpPlugins(dynamicSrv.baseUrl);
      writeUiDirMvpPlugins(dynamicSrv.uiDir, composeMvpPlugins(baseMvp, {
        extraEntries: [{
          name: 'ext_audit_page',
          sha16: extSha16,
          trust: 'sandboxed',
          ring: 'ring2',
          capabilities: ['widgets'],
          blocks: [],
          pages: [{
            id: 'ext_board',
            title: 'Ext Board',
            description: 'Dynamic sandboxed audit page.',
            icon: 'file',
            ariaLabel: 'Ext Board',
            nav: 'primary',
            navOrder: 850,
            defaultPriority: 850,
            mode: 'frame',
            layout: 'pane',
            frameUrl: `/plugin-assets/ext_audit_page/${extSha16}/ui/dist/board.js`,
            params: ['q'],
            filterParams: ['q'],
            keepInactiveFilters: false,
            slash: 'extboard',
            omnibox: true,
            focus: true,
            search: { enabled: false },
          }],
        }],
      }));
      const reducedPages = await runManifestDrivenAudit('reduced+ext-manifest', dynamicSrv, {
        expectMinPlugins: 2,
        expectCustomPageId: 'ext_board',
        roundtripFailures,
      });
      for (const disabled of toDisable) {
        assert.equal(
          reducedPages.some((p) => p.plugin === disabled),
          false,
          `disabled optional plugin "${disabled}" must be omitted and skipped cleanly`,
        );
      }
    } finally {
      await dynamicSrv.stop();
    }
    assert.deepEqual(
      roundtripFailures,
      [],
      `interaction round-trip failures (${roundtripFailures.length}):\n${roundtripFailures.join('\n')}`,
    );
  });
});
