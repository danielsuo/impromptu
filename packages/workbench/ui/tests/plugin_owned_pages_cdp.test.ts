// Real-server headless Chrome CDP E2E suite for plugin-owned Workbench [[ui.pages]] (task-313):
// - Individual first-party plugin omission/disablement (swarm, tasks, flywheel, models) and
//   full workbench-only boot (settings + empty-workbench notice, back/settings + feedback iff enabled).
// - Command-mode omnibox degradation when swarm is absent (zero swarm.message.send errors/outbox).
// - Stale deep-link fallback, GET /guardrails 303 redirect, and unowned managed param stripping.
// - Live Settings plugin disable/enable reconciliation (UI switch + active-page PATCH/SSE) without reload.
// - Cold SSR #imp-mvp-plugins hydration (0 extra /api/mvp/plugins RTT, CLS = 0) and cold offline
//   /sw.js + /shell.html + snap:mvp_plugins boot preserving enabled pages.
// - Full-plugin parity (6 views, aliases, responsive split unwind/swipe-back, layout.switch_view slots).
// - Custom OOP Ring 2 [[ui.pages]] mode = "frame" (.js + .mjs) with allow = ["widgets"], offline
//   <imp-state-card kind="offline">, clean disable removal, G1 fail-closed omission (ungranted,
//   non-1P mode = "module", tainted Ring 3b, forged client manifest), and registerPage mount/teardown.
// - 375x812, 443x862, and 1440x900 viewport audits/captures (0 errors, 0px overflow, >= 44px mobile targets).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  dsCommit,
  dsPatchSettings,
  dsRead,
  dsSampleSettingsSections,
  dsSeedReply,
  dsSeedTask,
} from '../../../../clients/web/tests/direct_store_seed.ts';
import {
  composeMvpPlugins,
  type MvpManifestDoc,
  readMvpPlugins,
  rmDirAsync,
  stageUiDirAssets,
  stopProcAndWait,
  writeUiDirMvpPlugins,
} from '../../../../clients/web/tests/static_plugin_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_PAGES_SHOT_DIR']?.trim() || '';
const TMP_PREFIX_SRV = 'imp-pop-srv-';
const TMP_PREFIX_CHR = 'imp-pop-chr-';
const COMMANDS_PLACEHOLDER = 'Type / for commands or ? to jump\u2026';

const VIEWPORTS = [
  { width: 375, height: 812, mobile: true },
  { width: 443, height: 862, mobile: true },
  { width: 1440, height: 900, mobile: false },
] as const;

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

function computeAssetTreeSha16(files: ReadonlyArray<readonly [string, string]>): string {
  const sorted = [...files].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  const tree = createHash('sha256');
  for (const [rel, content] of sorted) {
    const buf = Buffer.from(content, 'utf8');
    const fileSha = createHash('sha256').update(buf).digest('hex');
    tree.update(`${rel}\0${fileSha}\0${buf.byteLength}\n`, 'utf8');
  }
  return tree.digest('hex').slice(0, 16);
}

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') {
      s.close();
      rej(new Error('failed to allocate loopback port'));
      return;
    }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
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
      const p = pending.get(m.id);
      if (!p) return;
      pending.delete(m.id);
      clearTimeout(p.timer);
      if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
      else p.res(m.result ?? {});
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

async function stopProc(proc: ChildProcess | null): Promise<void> {
  await stopProcAndWait(proc);
}

interface RecordedRequest {
  readonly method: string;
  readonly url: string;
  readonly pathname: string;
}

interface StartedServer {
  readonly baseUrl: string;
  readonly tmpDir: string;
  readonly uiDir: string;
  readonly baseMvp: MvpManifestDoc;
  readonly setExtraPlugins: (entries: ReadonlyArray<Record<string, unknown>>) => void;
  readonly applyPluginToggles: (entries: ReadonlyArray<readonly [string, unknown]>) => void;
  readonly apiJson: (method: string, path: string, body?: unknown) => Promise<Record<string, unknown>>;
  readonly stop: () => Promise<void>;
}

interface StartServerOptions {
  readonly extraToml?: string;
  readonly hotReload?: boolean;
  readonly seedNavRail?: boolean;
  readonly setup?: (tmpDir: string) => string;
}

async function startServer(opts: StartServerOptions = {}): Promise<StartedServer> {
  assert.ok(IMP_BIN, 'IMP_BIN required');
  const port = await allocPort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const tmpDir = mkdtempSync(join(resolveTmpParent(), TMP_PREFIX_SRV));
  for (const sub of ['data', 'home', 'xdg', 'state', 'ui-dir']) {
    mkdirSync(join(tmpDir, sub), { recursive: true });
  }
  const uiDir = join(tmpDir, 'ui-dir');
  const setupToml = opts.setup ? opts.setup(tmpDir) : '';
  const extraToml = opts.extraToml ?? '';
  const flywheelToml = extraToml.includes('[plugins.flywheel]') ? '' : '[plugins.flywheel]\nenabled = true\n';
  const cfg = join(tmpDir, 'xdg', 'config.toml');
  writeFileSync(
    cfg,
    [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      'theme = "terminal-one-dark"',
      'color_scheme = "dark"',
      `frontend_dir = ${JSON.stringify(uiDir)}`,
      '',
      flywheelToml,
      extraToml,
      setupToml,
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
    IMP_STORE_NO_DAEMON: '1',
  });
  const args = [
    'serve', 'ui',
    '--config', cfg,
    '--state', join(tmpDir, 'data', 'store.db'),
    '--bind', '127.0.0.1',
    '--port', String(port),
    '--no-auth',
    '--no-hot-reload',
  ];
  let log = '';
  const proc = spawn(IMP_BIN, args, { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] });
  proc.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
  let ready = false;
  try {
    for (let i = 0; i < 150 && !ready; i++) {
      if (proc.exitCode !== null) throw new Error(`imp ui exited ${proc.exitCode}: ${log}`);
      try {
        ready = (await fetch(`${baseUrl}/readyz`)).ok;
      } catch {
        // Retry until server binds.
      }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `imp ui did not become ready: ${log}`);
    if (opts.seedNavRail !== false) {
      await fetch(`${baseUrl}/stores/default/api/v1/commit`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', Origin: baseUrl },
        body: JSON.stringify({
          client_op_id: 'plugin-owned-pages-cdp-seed-prefs',
          preconditions: [{ NodeVersion: { id: 'state:human:owner:ui.prefs', expected: 0 } }],
          ops: [{ PutNode: { id: 'state:human:owner:ui.prefs', tags: ['state', 'visibility:self'], owner: 'human:owner', body: { nav_rail: { order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] } } } }],
        }),
      }).catch(() => undefined);
    }
  } catch (err) {
    await stopProc(proc);
    await rmDirAsync(tmpDir);
    throw err;
  }
  const baseMvp = await readMvpPlugins(baseUrl);
  const disabledSet = new Set<string>(baseMvp.disabled);
  let extraEntries: Array<Record<string, unknown>> = [];
  const flushMvp = (): void => {
    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, { extraEntries, disabled: disabledSet }));
  };
  const setExtraPlugins = (entries: ReadonlyArray<Record<string, unknown>>): void => {
    extraEntries = [...entries];
    flushMvp();
  };
  const applyPluginToggles = (entries: ReadonlyArray<readonly [string, unknown]>): void => {
    let touched = false;
    for (const [path, value] of entries) {
      const m = /^plugins\.([^.]+)\.enabled$/.exec(path);
      if (!m || typeof value !== 'boolean') continue;
      touched = true;
      if (value) disabledSet.delete(m[1]!);
      else disabledSet.add(m[1]!);
    }
    if (touched) flushMvp();
  };
  const apiJson = async (method: string, path: string, body?: unknown): Promise<Record<string, unknown>> => {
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
    assert.ok(res.ok, `${method} ${path} failed (${res.status}): ${text}`);
    return JSON.parse(text) as Record<string, unknown>;
  };
  return {
    baseUrl,
    tmpDir,
    uiDir,
    baseMvp,
    setExtraPlugins,
    applyPluginToggles,
    apiJson,
    stop: async () => {
      await stopProc(proc);
      await rmDirAsync(tmpDir);
    },
  };
}

const MODELS_DISABLE_GROUPS = ['models', 'quota_guard'] as const;
const AUTOMATIONS_DISABLE_GROUPS = ['automations', 'cron'] as const;

function disableToml(plugins: readonly string[]): string {
  return plugins.map((name) => `[plugins.${name}]\nenabled = false\n`).join('\n');
}

interface OmniEntry {
  readonly id: string;
  readonly label: string;
  readonly commandId: string;
  readonly provider: string;
}

interface SurfaceSnapshot {
  readonly pathname: string;
  readonly search: string;
  readonly view: string;
  readonly shellView: string;
  readonly pages: readonly string[];
  readonly aliases: readonly string[];
  readonly disabledPlugins: readonly string[];
  readonly domViews: readonly string[];
  readonly domPlugins: readonly string[];
  readonly domPaneIds: readonly string[];
  readonly navSlots: readonly string[];
  readonly navIcons: Readonly<Record<string, string>>;
  readonly navWidgets: readonly string[];
  readonly mountedWidgets: readonly string[];
  readonly registeredWidgets: readonly string[];
  readonly commandIds: readonly string[];
  readonly viewCommands: readonly string[];
  readonly providerIds: readonly string[];
  readonly hasMentionProvider: boolean;
  readonly slashItems: readonly OmniEntry[];
  readonly focusTargets: readonly string[];
  readonly layoutItems: readonly OmniEntry[];
  readonly goItems: readonly OmniEntry[];
  readonly searchItems: readonly OmniEntry[];
  readonly searchView: string;
  readonly searchAriaLabel: string;
  readonly searchPlaceholder: string;
  readonly composerMode: string;
  readonly bareQuery: boolean;
  readonly omniboxPlaceholder: string;
  readonly breadcrumb: string;
  readonly feedbackVisible: boolean;
  readonly emptyNoticeVisible: boolean;
  readonly emptyNoticeText: string;
  readonly inlinePages: readonly string[] | null;
  readonly inlineDisabled: readonly string[] | null;
  readonly isStaticShell: boolean;
  readonly cls: number;
  readonly clsShifts: readonly { readonly value: number; readonly sources: readonly string[] }[];
}

interface TouchTargetRect {
  readonly label: string;
  readonly w: number;
  readonly h: number;
}

interface ViewportAudit {
  readonly docOverflow: number;
  readonly bodyOverflow: number;
  readonly topbarOverflow: number;
  readonly navOverflow: number;
  readonly scrollerOverflow: number;
  readonly railHidden: boolean;
  readonly coarseMatch: boolean;
  readonly navSlots: readonly string[];
  readonly navOverflowCount: number;
  readonly targets: readonly TouchTargetRect[];
}

interface AbsenceExpectation {
  readonly plugin: string;
  readonly pages: readonly string[];
  readonly aliases?: readonly string[];
  readonly slashes: readonly string[];
  readonly navWidgets?: readonly string[];
  readonly commandPrefix?: string;
}

function assertPluginAbsent(
  snap: SurfaceSnapshot,
  exp: AbsenceExpectation,
  ctx: string,
  opts: { readonly checkInline?: boolean } = {},
): void {
  const checkInline = opts.checkInline ?? true;
  const aliases = exp.aliases ?? [];
  const allSlugs = [...exp.pages, ...aliases];
  assert.ok(!snap.domPlugins.includes(exp.plugin), `${ctx}: phantom DOM plugin ${exp.plugin}`);
  for (const pid of exp.pages) {
    assert.ok(!snap.pages.includes(pid), `${ctx}: page ${pid} still in wb.pages (${JSON.stringify(snap.pages)})`);
    if (checkInline && snap.inlinePages) {
      assert.ok(!snap.inlinePages.includes(pid), `${ctx}: page ${pid} still in #imp-mvp-plugins`);
    }
    assert.ok(!snap.domViews.includes(pid), `${ctx}: phantom [data-wb-view="${pid}"]`);
    assert.ok(!snap.domPaneIds.includes(pid), `${ctx}: phantom pane #${pid}`);
    assert.ok(!snap.domPaneIds.includes(`pane-${pid}`), `${ctx}: phantom pane #pane-${pid}`);
    assert.ok(!snap.domPaneIds.includes(`pane-${pid}-detail`), `${ctx}: phantom pane #pane-${pid}-detail`);
    assert.ok(!snap.navSlots.includes(pid), `${ctx}: phantom nav slot ${pid} (${JSON.stringify(snap.navSlots)})`);
    const cmd = `workbench.view.${pid}`;
    assert.ok(!snap.commandIds.includes(cmd), `${ctx}: phantom command ${cmd}`);
    assert.ok(!snap.slashItems.some((i) => i.commandId === cmd), `${ctx}: phantom slash for ${cmd}`);
    assert.ok(!snap.layoutItems.some((i) => i.commandId === cmd), `${ctx}: phantom layout item for ${cmd}`);
    assert.ok(!snap.goItems.some((i) => i.commandId === cmd || i.id === `go:view:${pid}`), `${ctx}: phantom go item for ${pid}`);
    assert.ok(!snap.searchItems.some((i) => i.commandId === cmd), `${ctx}: phantom search item for ${cmd}`);
    assert.notEqual(snap.searchView, pid, `${ctx}: page search still scoped to ${pid}`);
  }
  for (const slug of allSlugs) {
    assert.ok(!snap.aliases.includes(slug), `${ctx}: phantom alias ${slug}`);
    assert.ok(!snap.focusTargets.includes(slug), `${ctx}: phantom /focus target ${slug} (${JSON.stringify(snap.focusTargets)})`);
    assert.ok(
      !snap.layoutItems.some((i) => i.id === `layout:${exp.plugin}:${slug}`),
      `${ctx}: phantom layout:${exp.plugin}:${slug}`,
    );
    assert.ok(
      !snap.goItems.some((i) => i.id === `go:layout:${exp.plugin}:${slug}`),
      `${ctx}: phantom go:layout:${exp.plugin}:${slug}`,
    );
  }
  for (const sl of exp.slashes) {
    assert.ok(
      !snap.slashItems.some((i) => i.id === `slash:${sl}` || i.label === `/${sl}`),
      `${ctx}: phantom /${sl} slash entry (${JSON.stringify(snap.slashItems.map((i) => i.label))})`,
    );
  }
  for (const nw of exp.navWidgets ?? []) {
    assert.ok(!snap.navWidgets.includes(nw), `${ctx}: phantom nav widget ${nw}`);
    assert.ok(!snap.mountedWidgets.includes(nw), `${ctx}: phantom mounted widget ${nw}`);
    assert.ok(!snap.registeredWidgets.includes(nw), `${ctx}: phantom registered widget ${nw}`);
  }
  if (exp.commandPrefix) {
    const leaked = snap.commandIds.filter((c) => c.startsWith(exp.commandPrefix!));
    assert.deepEqual(leaked, [], `${ctx}: leaked commands with prefix ${exp.commandPrefix}`);
  }
  assert.ok(
    !snap.layoutItems.some((i) => i.id.startsWith(`layout:${exp.plugin}:`)),
    `${ctx}: leaked layout item for ${exp.plugin}`,
  );
  assert.ok(
    !snap.providerIds.some((id) => id.startsWith(`${exp.plugin}.`)),
    `${ctx}: leaked omnibox provider for ${exp.plugin} (${JSON.stringify(snap.providerIds)})`,
  );
}

interface MvpManifestJson {
  readonly enabled: readonly {
    readonly name: string;
    readonly sha16?: string;
    readonly trust?: string;
    readonly ring?: string;
    readonly entryUrl?: string;
    readonly bootUrl?: string;
    readonly pages?: readonly { readonly id: string; readonly mode: string; readonly frameUrl?: string }[];
  }[];
  readonly disabled: readonly string[];
  readonly ui_version?: string;
  readonly asset_manifest_hash?: string;
}

describe('Plugin-owned Workbench [[ui.pages]] live-server CDP suite (task-313)', { skip: SKIP }, () => {
  let chrTmp = '';
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  let tmpParent = '';
  let baselineTmp = new Set<string>();
  const activeServers = new Set<StartedServer>();
  const requests: RecordedRequest[] = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const httpErrors: string[] = [];

  const clearTelemetry = (): void => {
    requests.length = 0;
    pageErrors.length = 0;
    consoleErrors.length = 0;
    httpErrors.length = 0;
  };

  const assertNoErrors = (ctx: string): void => {
    assert.deepEqual(pageErrors, [], `${ctx}: unexpected page errors`);
    assert.deepEqual(consoleErrors, [], `${ctx}: unexpected console.error`);
    assert.deepEqual(httpErrors, [], `${ctx}: unexpected HTTP >= 400 responses`);
  };

  const withServer = async <T>(opts: StartServerOptions, fn: (srv: StartedServer) => Promise<T>): Promise<T> => {
    const srv = await startServer(opts);
    activeServers.add(srv);
    try {
      return await fn(srv);
    } finally {
      activeServers.delete(srv);
      try {
        await cdp.send('Page.navigate', { url: 'about:blank' });
      } catch {
        // Ignore teardown navigation error.
      }
      await srv.stop();
    }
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

  const waitFor = async (expr: string, label: string, ms = 12_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${ms};
      while (Date.now() < end) {
        if (${expr}) return true;
        await new Promise((r) => setTimeout(r, 30));
      }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await cdp.send('Emulation.setEmulatedMedia', {
      media: 'screen',
      features: mobile ? [{ name: 'any-pointer', value: 'coarse' }, { name: 'pointer', value: 'coarse' }] : [],
    });
    await ev(`
      document.querySelector('#shell')?.measure?.();
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  const setOffline = async (offline: boolean): Promise<void> => {
    await cdp.send('Network.emulateNetworkConditions', {
      offline,
      latency: 0,
      downloadThroughput: offline ? 0 : -1,
      uploadThroughput: offline ? 0 : -1,
    });
  };

  const navigateAndSettle = async (
    targetUrl: string,
    opts: { readonly expectLive?: boolean; readonly waitSettings?: boolean; readonly extraReady?: string } = {},
  ): Promise<void> => {
    const expectLive = opts.expectLive ?? true;
    const waitSettings = opts.waitSettings ?? false;
    try {
      await ev('window.__popPrevDoc = true;');
    } catch {
      // Previous document may be transitioning.
    }
    const navDone = new Promise<void>((res) => {
      const off = cdp.on('Page.frameNavigated', (p) => {
        const frame = p['frame'] as { parentId?: string } | undefined;
        if (!frame?.parentId) {
          off();
          res();
        }
      });
    });
    const navRes = await cdp.send('Page.navigate', { url: targetUrl });
    const errText = navRes['errorText'];
    assert.ok(!errText, `Page.navigate(${targetUrl}) failed: ${String(errText)}`);
    await Promise.race([navDone, new Promise<void>((r) => setTimeout(r, 5_000))]);
    const extra = opts.extraReady ? `&& (${opts.extraReady})` : '';
    const liveCond = expectLive ? `&& wb.state.sync.peek().phase === 'live'` : '';
    const settingsCond = waitSettings ? `&& Boolean(wb.settingsSnapshot.peek())` : '';
    const deadline = Date.now() + 15_000;
    let settled = false;
    let lastDiag = '';
    while (Date.now() < deadline && !settled) {
      try {
        const check = await ev<{ readonly ok: boolean; readonly diag: string }>(`
          const wb = window.__impWorkbench;
          const shell = document.querySelector('[data-widget="workbench.shell"]');
          const ok = Boolean(
            !window.__popPrevDoc
            && wb
            && shell
            && !shell.dataset.pluginsPending
            && !shell.dataset.stylesPending
            ${liveCond}
            ${settingsCond}
            ${extra}
          );
          const diag = JSON.stringify({
            href: location.href,
            prev: Boolean(window.__popPrevDoc),
            hasWb: Boolean(wb),
            pending: shell?.dataset.pluginsPending ?? null,
            stylesPending: shell?.dataset.stylesPending ?? null,
            phase: wb?.state.sync.peek().phase ?? null,
            hasSettings: Boolean(wb?.settingsSnapshot.peek()),
            view: wb?.view.peek() ?? null,
            pages: wb?.inspect().pages ?? null,
            widgets: wb?.widgets.list().map((r) => r.manifest.kind) ?? null,
            offlineReason: document.querySelector('[data-imp-offline-reason]')?.getAttribute('data-imp-offline-reason') ?? null,
          });
          return { ok, diag };
        `);
        settled = check.ok;
        lastDiag = check.diag;
      } catch (err) {
        lastDiag = String(err);
      }
      if (!settled) await new Promise((r) => setTimeout(r, 40));
    }
    assert.equal(settled, true, `workbench did not settle at ${targetUrl}: ${lastDiag}`);
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  /** The page registry updates before the nav repaints, so give a live toggle time to reach the nav; callers then assert the slots. */
  const settleNavSlots = async (expected: readonly string[]): Promise<void> => {
    await ev(`
      const want = ${JSON.stringify(JSON.stringify(expected))};
      const slots = () => JSON.stringify([...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')]
        .filter((b) => !b.hidden && getComputedStyle(b).display !== 'none').map((b) => b.dataset.slotId || ''));
      const end = Date.now() + 5000;
      while (slots() !== want && Date.now() < end) await new Promise((r) => requestAnimationFrame(r));
    `);
  };

  const inspectSurface = async (searchQuery = ''): Promise<SurfaceSnapshot> => ev<SurfaceSnapshot>(`
    const wb = window.__impWorkbench;
    const shell = document.querySelector('[data-widget="workbench.shell"]');
    const nav = document.querySelector('[data-widget="workbench.nav"]');
    const views = document.getElementById('views');
    const navBtns = nav ? [...nav.querySelectorAll('button[data-slot-id]')].filter((b) => !b.hidden && getComputedStyle(b).display !== 'none') : [];
    const navIcons = {};
    for (const b of navBtns) {
      const sid = b.dataset.slotId || '';
      const ic = b.dataset.icon || b.querySelector('imp-icon')?.getAttribute('name') || '';
      if (sid) navIcons[sid] = ic;
    }
    const omniWrap = document.querySelector('[data-widget="workbench.omnibox"]');
    const box = wb.omnibox.element;
    const providers = [...box.providers];
    const mapItems = (provId, list) => (Array.isArray(list) ? list : []).map((it) => ({
      id: String(it.id ?? ''),
      label: String(it.label ?? ''),
      commandId: String(it.commandId ?? ''),
      provider: provId,
    }));
    const clsBefore = Number(window.__popCls || 0);
    const clsShiftsBefore = Array.isArray(window.__popClsShifts) ? [...window.__popClsShifts] : [];
    const qac = new AbortController();
    const mkCtx = (trigger, query) => ({ trigger, query, target: null, signal: qac.signal });
    const slashProv = providers.find((p) => p.id === 'workbench.omnibox.slash');
    const layoutProv = providers.find((p) => p.id === 'workbench.omnibox.layouts');
    const goProv = providers.find((p) => p.id === 'workbench.omnibox.go');
    const slashItems = slashProv ? mapItems(slashProv.id, await slashProv.query(mkCtx('/', ''))) : [];
    const focusRaw = slashProv ? await slashProv.query(mkCtx('/', 'focus ')) : [];
    const focusTargets = (Array.isArray(focusRaw) ? focusRaw : []).map((it) => String(it.args?.target ?? ''));
    const layoutItems = layoutProv ? mapItems(layoutProv.id, await layoutProv.query(mkCtx('?', ${JSON.stringify(searchQuery)}))) : [];
    const goItems = goProv ? mapItems(goProv.id, await goProv.query(mkCtx('>', ${JSON.stringify(searchQuery)}))) : [];
    const searchItems = [];
    for (const p of providers) {
      if (p.id === 'workbench.page-search') continue;
      if (!p.triggers || p.triggers.includes('?')) {
        searchItems.push(...mapItems(p.id, await p.query(mkCtx('?', ${JSON.stringify(searchQuery)}))));
      }
    }
    const savedPlaceholder = box.placeholder || '';
    const pageSearchProv = providers.find((p) => p.id === 'workbench.page-search');
    let searchView = '';
    let searchAriaLabel = '';
    let searchPlaceholder = '';
    if (pageSearchProv) {
      const inp = box.querySelector('[data-part="input"], textarea, input');
      const prevVal = inp?.value ?? '';
      if (inp) {
        inp.focus();
        inp.value = '?';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 40));
        searchView = box.dataset.searchView || '';
        searchAriaLabel = box.getAttribute('aria-label') || '';
        searchPlaceholder = box.placeholder || '';
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        inp.value = prevVal;
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.blur();
        await new Promise((r) => setTimeout(r, 20));
      }
    }
    const fbBtn = document.getElementById('imp-wb-feedback-btn');
    const fbVisible = Boolean(fbBtn && !fbBtn.hidden && getComputedStyle(fbBtn).display !== 'none' && fbBtn.getBoundingClientRect().width > 0);
    const notice = document.querySelector('[data-part="empty-workbench-notice"]');
    const noticeVisible = Boolean(notice && !notice.hidden && getComputedStyle(notice).display !== 'none' && notice.getBoundingClientRect().height > 0);
    const inlineEl = document.getElementById('imp-mvp-plugins');
    let inlinePages = null;
    let inlineDisabled = null;
    if (inlineEl?.textContent) {
      const parsed = JSON.parse(inlineEl.textContent);
      inlinePages = (parsed.enabled || []).flatMap((e) => (e.pages || []).map((pg) => String(pg.id)));
      inlineDisabled = (parsed.disabled || []).map(String);
    }
    const cmds = wb.dispatcher.listCommands().map((c) => c.id);
    const pageDescs = wb.pages.peek();
    return {
      pathname: location.pathname,
      search: location.search,
      view: wb.view.peek(),
      shellView: shell?.dataset.view || '',
      pages: wb.inspect().pages,
      aliases: pageDescs.flatMap((pg) => pg.aliases.map((a) => a.id)),
      disabledPlugins: [...wb.disabledPlugins.peek()],
      domViews: views ? [...views.querySelectorAll('[data-wb-view]')].map((el) => el.dataset.wbView || '') : [],
      domPlugins: views ? [...new Set([...views.querySelectorAll('[data-wb-plugin]')].map((el) => el.dataset.wbPlugin || ''))] : [],
      domPaneIds: views ? [...views.querySelectorAll('imp-pane, imp-split')].map((el) => el.id).filter(Boolean) : [],
      navSlots: navBtns.map((b) => b.dataset.slotId || ''),
      navIcons,
      navWidgets: [...new Set([...document.querySelectorAll('[data-nav-widget]')].map((el) => el.dataset.navWidget || ''))],
      mountedWidgets: [...new Set([...document.querySelectorAll('[data-widget]')].map((el) => el.dataset.widget || ''))],
      registeredWidgets: wb.widgets.list().map((r) => r.manifest.kind),
      commandIds: cmds,
      viewCommands: cmds.filter((c) => c.startsWith('workbench.view.')).sort(),
      providerIds: providers.map((p) => p.id),
      hasMentionProvider: providers.some((p) => Array.isArray(p.triggers) && p.triggers.includes('@')),
      slashItems,
      focusTargets,
      layoutItems,
      goItems,
      searchItems,
      searchView,
      searchAriaLabel,
      searchPlaceholder,
      composerMode: omniWrap?.dataset.composerMode || '',
      bareQuery: box.dataset.bareQuery === 'true',
      omniboxPlaceholder: savedPlaceholder,
      breadcrumb: (document.querySelector('[data-widget="workbench.topbar"] nav[aria-label="Breadcrumb"]')?.textContent || '').replace(/\\s+/g, ' ').trim(),
      feedbackVisible: fbVisible,
      emptyNoticeVisible: noticeVisible,
      emptyNoticeText: (notice?.textContent || '').replace(/\\s+/g, ' ').trim(),
      inlinePages,
      inlineDisabled,
      isStaticShell: document.querySelector('meta[name="imp-static-shell"]')?.getAttribute('content') === '1',
      cls: clsBefore,
      clsShifts: clsShiftsBefore,
    };
  `);

  const auditViewports = async (
    label: string,
    expectedNavSlots: readonly string[],
    opts: { readonly capture?: boolean; readonly checkEmptyNotice?: boolean } = {},
  ): Promise<void> => {
    for (const vp of VIEWPORTS) {
      await setVp(vp.width, vp.height, vp.mobile);
      await ev('await new Promise((r) => setTimeout(r, 80)); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
      const audit = await ev<ViewportAudit>(`
        const isVis = (el) => {
          if (!el || el.hidden || el.closest('[hidden]')) return false;
          const cs = getComputedStyle(el);
          if (cs.display === 'none' || cs.visibility === 'hidden') return false;
          const r = el.getBoundingClientRect();
          return r.width > 0 && r.height > 0;
        };
        const hitBox = (el) => {
          const r = el.getBoundingClientRect();
          let w = r.width;
          let h = r.height;
          for (const pseudo of ['::before', '::after']) {
            const ps = getComputedStyle(el, pseudo);
            if (ps.content && ps.content !== 'none' && ps.position === 'absolute') {
              const pw = parseFloat(ps.width);
              const ph = parseFloat(ps.height);
              if (Number.isFinite(pw) && pw > w) w = pw;
              if (Number.isFinite(ph) && ph > h) h = ph;
            }
          }
          return { w: Math.round(w * 10) / 10, h: Math.round(h * 10) / 10 };
        };
        const topbar = document.getElementById('pane-topbar');
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const rail = document.getElementById('pane-rail');
        const activeView = document.querySelector('#views > [data-wb-view]:not([hidden])');
        let scrollerOverflow = 0;
        if (activeView) {
          for (const el of [activeView, ...activeView.querySelectorAll('.imp-wb-slot, .imp-wb-settings-body, imp-scroll, [data-part="viewport"]')]) {
            if (!isVis(el)) continue;
            const cs = getComputedStyle(el);
            if (cs.overflowX === 'auto' || cs.overflowX === 'scroll') continue;
            const ov = el.scrollWidth - el.clientWidth;
            if (ov > scrollerOverflow) scrollerOverflow = ov;
          }
        }
        const navBtns = nav ? [...nav.querySelectorAll('button[data-slot-id]')].filter(isVis) : [];
        const moreBtn = nav ? nav.querySelector('#imp-wb-nav-customize') : null;
        const targets = [];
        for (const b of navBtns) {
          const hb = hitBox(b);
          targets.push({ label: 'nav:' + (b.dataset.slotId || b.id), w: hb.w, h: hb.h });
        }
        if (isVis(moreBtn)) {
          const hb = hitBox(moreBtn);
          targets.push({ label: 'nav:customize', w: hb.w, h: hb.h });
        }
        if (topbar) {
          for (const b of [...topbar.querySelectorAll('button')].filter(isVis)) {
            const hb = hitBox(b);
            targets.push({ label: 'topbar:' + (b.id || b.dataset.action || b.getAttribute('aria-label') || b.className), w: hb.w, h: hb.h });
          }
        }
        const noticeBtn = document.querySelector('[data-part="empty-workbench-notice"] [data-action="open-plugins-section"]');
        if (isVis(noticeBtn)) {
          const hb = hitBox(noticeBtn);
          targets.push({ label: 'empty-notice:manage-plugins', w: hb.w, h: hb.h });
        }
        return {
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          bodyOverflow: document.body.scrollWidth - document.body.clientWidth,
          topbarOverflow: topbar ? topbar.scrollWidth - topbar.clientWidth : 0,
          navOverflow: nav ? nav.scrollWidth - nav.clientWidth : 0,
          scrollerOverflow,
          railHidden: !rail || rail.hidden || getComputedStyle(rail).display === 'none',
          coarseMatch: matchMedia('(any-pointer: coarse)').matches,
          navSlots: navBtns.map((b) => b.dataset.slotId || ''),
          navOverflowCount: Number(moreBtn?.dataset.overflowCount || '0'),
          targets,
        };
      `);
      const tag = `${label}@${vp.width}x${vp.height}`;
      assert.equal(audit.docOverflow, 0, `${tag}: document horizontal overflow ${audit.docOverflow}px`);
      assert.ok(audit.bodyOverflow <= 0, `${tag}: body horizontal overflow ${audit.bodyOverflow}px`);
      assert.ok(audit.topbarOverflow <= 0, `${tag}: topbar horizontal overflow ${audit.topbarOverflow}px`);
      assert.ok(audit.navOverflow <= 0, `${tag}: nav horizontal overflow ${audit.navOverflow}px`);
      assert.ok(audit.scrollerOverflow <= 0, `${tag}: active view horizontal overflow ${audit.scrollerOverflow}px`);
      const expectedVisible = vp.width < 600 ? expectedNavSlots.slice(0, 7) : expectedNavSlots;
      assert.deepEqual(audit.navSlots, expectedVisible, `${tag}: unexpected nav slots`);
      assert.equal(audit.navOverflowCount, expectedNavSlots.length - expectedVisible.length, `${tag}: unexpected More overflow count`);
      assert.equal(audit.railHidden, vp.width < 600, `${tag}: unexpected rail visibility`);
      if (opts.checkEmptyNotice) {
        assert.ok(
          audit.targets.some((t) => t.label === 'empty-notice:manage-plugins'),
          `${tag}: empty-workbench Manage plugins button must be visible`,
        );
      }
      if (vp.mobile) {
        const undersized = audit.targets.filter((t) => t.w < 44 || t.h < 44);
        assert.deepEqual(
          undersized,
          [],
          `${tag}: mobile touch targets < 44px (coarse=${audit.coarseMatch}): ${JSON.stringify(audit.targets)}`,
        );
      }
      if (opts.capture && SHOT_DIR) {
        mkdirSync(SHOT_DIR, { recursive: true });
        const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
        const data = shot['data'];
        assert.equal(typeof data, 'string', `${tag}: screenshot payload missing`);
        writeFileSync(join(SHOT_DIR, `${label}_${vp.width}x${vp.height}.png`), Buffer.from(data as string, 'base64'));
      }
      assertNoErrors(tag);
    }
  };

  const probeSwitchViewSlots = async (expectedOrder: readonly string[], ctx: string): Promise<void> => {
    const chordOrder = expectedOrder.slice(0, 9);
    const res = await ev<{ readonly visited: string[]; readonly pinned: string[] }>(`
      const wb = window.__impWorkbench;
      wb.applyShortcutOverrides({ preset: 'standard' });
      try {
        const press = (key) => {
          document.body.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
          document.body.dispatchEvent(new KeyboardEvent('keyup', { key, bubbles: true, cancelable: true }));
        };
        const out = [];
        const total = ${chordOrder.length};
        for (let slot = 1; slot <= total + 1; slot++) {
          if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
          press('g');
          press(String(slot));
          await new Promise((r) => setTimeout(r, 40));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          out.push(wb.view.peek());
        }
        return { visited: out, pinned: [...wb.nav.pinned.peek()] };
      } finally {
        wb.applyShortcutOverrides();
      }
    `);
    assert.deepEqual(res.pinned, expectedOrder, `${ctx}: ordered pinned nav mismatch`);
    const last = chordOrder[chordOrder.length - 1]!;
    assert.deepEqual(res.visited, [...chordOrder, last], `${ctx}: layout.switch_view slot order mismatch`);
  };

  const patchSettings = async (srv: StartedServer, entries: ReadonlyArray<readonly [string, unknown]>): Promise<void> => {
    srv.applyPluginToggles(entries);
    await dsPatchSettings(srv.baseUrl, Object.fromEntries(entries));
    const changed = entries.map(([p]) => p);
    if (changed.some((p) => p.startsWith('plugins.'))) {
      // Wait briefly for the `policy:store.settings` ACL-epoch resync to settle, then emit
      // `plugins.updated` targeting a readable non-policy node so `read_policy` delivers it live.
      await new Promise((r) => setTimeout(r, 120));
      await dsCommit(srv.baseUrl, [
        { PutNode: { id: 'plugin_manifest:state', tags: ['plugin_manifest'], body: { changed_paths: changed, ts: Date.now() } } },
        { EmitEvent: { kind: 'plugins.updated', target: 'plugin_manifest:state', payload: { changed_paths: changed } } },
      ]);
    }
  };

  const patchSetting = (srv: StartedServer, path: string, value: unknown): Promise<void> =>
    patchSettings(srv, [[path, value]]);

  // `packages/views` is `distribution = "external-only"`: standalone `imp` omits it, while
  // host binaries that bundle it mount its `nav = "primary"` (`nav_order = 45`) tab.
  const optionalViewsSlot = async (srv: StartedServer): Promise<readonly string[]> => {
    const mvp = await srv.apiJson('GET', '/api/mvp/plugins') as unknown as MvpManifestJson;
    return mvp.enabled.some((e) => e.name === 'views') ? ['views'] : [];
  };

  const submitOmniboxSlash = async (text: string): Promise<void> => {
    await ev(`
      const box = window.__impWorkbench.omnibox.element;
      const inp = box.querySelector('[data-part="input"], textarea, input');
      inp.focus();
      inp.value = ${JSON.stringify(text)};
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 60));
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 80));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
  };

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1 requires headless Chrome');
    assert.ok(IMP_BIN, 'IMP_REQUIRE_CDP=1 requires built imp binary');
    tmpParent = resolveTmpParent();
    baselineTmp = new Set(
      readdirSync(tmpParent).filter((n) => n.startsWith(TMP_PREFIX_SRV) || n.startsWith(TMP_PREFIX_CHR)),
    );
    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(tmpParent, TMP_PREFIX_CHR));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--window-size=1440,900',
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
        // Retry until DevTools responds.
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__popCls = 0;
        window.__popClsShifts = [];
        try {
          new PerformanceObserver((list) => {
            for (const e of list.getEntries()) {
              if (!e.hadRecentInput && e.value) {
                window.__popCls += e.value;
                const sources = (e.sources || []).map((s) => {
                  const n = s.node;
                  if (!n || !n.tagName) return 'node';
                  return n.tagName.toLowerCase() + (n.id ? '#' + n.id : '') + (n.className ? '.' + String(n.className).trim().replace(/\\s+/g, '.') : '');
                });
                window.__popClsShifts.push({ value: e.value, sources });
              }
            }
          }).observe({ type: 'layout-shift', buffered: true });
        } catch {}
        window.__popMvpFetchBeforeSettle = 0;
        const origFetch = window.fetch.bind(window);
        window.fetch = (input, init) => {
          try {
            const raw = typeof input === 'string' ? input : (input instanceof URL ? input.href : input.url);
            const u = new URL(raw, location.href);
            if (u.pathname === '/api/mvp/plugins') {
              const shell = document.querySelector('[data-widget="workbench.shell"]');
              if (!window.__impWorkbench || !shell || shell.dataset.pluginsPending === 'true') {
                window.__popMvpFetchBeforeSettle += 1;
              }
            }
          } catch {}
          return origFetch(input, init);
        };
      })();`,
    });
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(JSON.stringify(p['exceptionDetails'])));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') consoleErrors.push(JSON.stringify(p['args']));
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { method?: string; url?: string } | undefined;
      if (!req?.url || !req.url.startsWith('http')) return;
      requests.push({ method: req.method ?? 'GET', url: req.url, pathname: new URL(req.url).pathname });
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (r && (r.status ?? 0) >= 400) httpErrors.push(`http ${r.status}: ${r.url}`);
    });
  });

  after(async () => {
    try {
      await setOffline(false);
    } catch {
      // Ignore if already closed.
    }
    cdp?.close();
    await stopProc(chr);
    for (const srv of [...activeServers]) {
      await srv.stop();
    }
    activeServers.clear();
    await rmDirAsync(chrTmp);
    if (tmpParent) {
      const leaked = readdirSync(tmpParent).filter(
        (n) => (n.startsWith(TMP_PREFIX_SRV) || n.startsWith(TMP_PREFIX_CHR)) && !baselineTmp.has(n),
      );
      assert.deepEqual(leaked, [], `leaked temp dirs: ${leaked.join(', ')}`);
    }
  });

  it('1. full-plugin parity, cold SSR #imp-mvp-plugins (0 RTT, CLS = 0), split unwind/swipe-back, layout.switch_view, and 3-viewport audit', async () => {
    await withServer({ hotReload: true, seedNavRail: false }, async (srv) => {
      const rootMsg = await dsSeedReply(srv.baseUrl, { body: 'Seed chat root message', channel: 'main' });
      const msgId = rootMsg.id;
      assert.ok(msgId, 'expected seeded message id');
      await dsSeedReply(srv.baseUrl, { body: 'Seed thread reply', channel: 'main', thread_id: msgId });
      const taskRes = await dsSeedTask(srv.baseUrl, { title: 'Seed parity task', status: 'in_progress' });
      const taskId = taskRes.id;
      assert.ok(taskId, 'expected seeded task id');

      await setVp(1440, 900, false);
      clearTelemetry();
      await navigateAndSettle(`${srv.baseUrl}/`, {
        extraReady: `wb.widgets.has('swarm.feed') && ['tasks', 'flywheel', 'quota'].every((p) => wb.inspect().pages.includes(p))`,
      });
      await ev('await new Promise((r) => setTimeout(r, 150));');

      const mvpRtts = requests.filter((r) => r.pathname === '/api/mvp/plugins');
      assert.equal(mvpRtts.length, 0, `cold SSR / must issue 0 extra /api/mvp/plugins RTTs: ${JSON.stringify(mvpRtts)}`);

      const coldSnap = await inspectSurface();
      assert.equal(coldSnap.isStaticShell, true, 'StaticUiHost serves imp-static-shell=1 with inline #imp-mvp-plugins');
      assert.equal(coldSnap.view, 'chat');
      assert.equal(coldSnap.search, '');
      assert.equal(coldSnap.cls, 0, `expected CLS = 0 on cold SSR boot, got ${coldSnap.cls}: ${JSON.stringify(coldSnap.clsShifts)}`);
      // Seed the 6-slot ui.nav_rail preference (task-7492 defaults to chat/brief/settings) after verifying
      // zero-CLS cold boot so async Store preference hydration does not shift the initial default rail.
      await dsCommit(srv.baseUrl, [{
        PutNode: {
          id: 'state:human:owner:ui.prefs',
          tags: ['state', 'visibility:self'],
          owner: 'human:owner',
          body: { nav_rail: { order: ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'] } },
        },
      }], { clientOpId: 'plugin-owned-pages-cdp-seed-prefs-1' });
      await navigateAndSettle(`${srv.baseUrl}/`, {
        extraReady: `wb.widgets.has('swarm.feed') && document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]').length === 6 && Boolean(document.querySelector('[data-nav-widget="models.quota_pill"]'))`,
      });
      const snap = await inspectSurface();
      const serverMvp = await srv.apiJson('GET', '/api/mvp/plugins') as unknown as MvpManifestJson;
      const serverPages = serverMvp.enabled.flatMap((e) => (e.pages ?? []).map((p) => p.id)).sort();
      const hasViews = serverMvp.enabled.some((e) => e.name === 'views');
      const viewsSlot = hasViews ? ['views'] : [];
      assert.deepEqual([...(snap.inlinePages ?? [])].sort(), serverPages, '#imp-mvp-plugins pages match /api/mvp/plugins');
      for (const pid of ['chat', 'brief', 'drafts', 'tasks', 'flywheel', 'agents', 'automations', ...viewsSlot, 'quota', 'settings']) {
        assert.ok(snap.pages.includes(pid), `full stack missing page ${pid}`);
        assert.ok(snap.domViews.includes(pid), `full stack missing DOM view ${pid}`);
        assert.ok(snap.viewCommands.includes(`workbench.view.${pid}`), `full stack missing workbench.view.${pid}`);
        assert.ok(snap.focusTargets.includes(pid), `full stack missing /focus ${pid}`);
        assert.ok(snap.slashItems.some((i) => i.id === `slash:${pid}`), `full stack missing /${pid}`);
        assert.ok(snap.goItems.some((i) => i.id === `go:view:${pid}`), `full stack missing go:view:${pid}`);
      }
      for (const alias of ['guardrails', 'slots', 'models']) {
        assert.ok(snap.aliases.includes(alias), `full stack missing alias ${alias}`);
        if (alias === 'models') {
          // `packages/models/plugin.toml` marks the legacy `models` alias `omnibox = false`.
          assert.ok(!snap.focusTargets.includes(alias), `legacy omnibox=false alias ${alias} must stay out of /focus`);
          assert.ok(!snap.slashItems.some((i) => i.id === `slash:${alias}`), `legacy omnibox=false alias ${alias} must stay out of /`);
          assert.ok(!snap.layoutItems.some((i) => i.id === `layout:models:${alias}`), `legacy omnibox=false alias ${alias} must stay out of layouts`);
        } else {
          assert.ok(snap.focusTargets.includes(alias), `full stack missing /focus ${alias}`);
          assert.ok(snap.slashItems.some((i) => i.id === `slash:${alias}`), `full stack missing /${alias}`);
          assert.ok(snap.layoutItems.some((i) => i.id === `layout:models:${alias}`), `full stack missing layout:models:${alias}`);
        }
      }
      const fullNav = ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'];
      assert.deepEqual(snap.navSlots, fullNav);
      assert.ok(snap.navWidgets.includes('swarm.agents_pet'), 'swarm.agents_pet mounted in nav');
      assert.ok(snap.navWidgets.includes('models.quota_pill'), 'models.quota_pill mounted in nav');
      assert.equal(snap.composerMode, 'compose');
      assert.equal(snap.bareQuery, false);
      assert.equal(snap.hasMentionProvider, true);
      assert.equal(snap.emptyNoticeVisible, false);

      // 3-viewport audit + captures on full-plugin config.
      await auditViewports('full', fullNav, { capture: true });

      // Dynamic layout.switch_view slot ordering (g 1..N + out-of-range g N+1).
      await setVp(1440, 900, false);
      await probeSwitchViewSlots(fullNav, 'full');

      // Visit every view and confirm active container + breadcrumb + non-empty slot.
      for (const [vid, slotId] of [
        ['chat', 'swarm.feed'],
        ['brief', 'swarm.brief'],
        ['drafts', 'workbench.drafts'],
        ['tasks', 'tasks.board'],
        ['flywheel', 'flywheel.dashboard'],
        ['agents', 'swarm.agents'],
        ...(hasViews ? [['views', 'views.catalog'] as const] : []),
        ['quota', 'models.quota'],
        ['settings', 'workbench.settings'],
      ] as const) {
        await ev(`window.__impWorkbench.navigateView(${JSON.stringify(vid)});`);
        await waitFor(
          `document.querySelector('[data-wb-view="${vid}"]:not([hidden]) [data-widget-slot="${slotId}"]')?.children.length > 0`,
          `view ${vid} slot ${slotId} mounted`,
        );
      }

      // Quota aliases resolve cleanly when models is enabled (legacy guardrails/models aliases normalize to slots).
      for (const [alias, expectedTab] of [
        ['guardrails', 'slots'],
        ['slots', 'slots'],
        ['models', 'slots'],
      ] as const) {
        await navigateAndSettle(`${srv.baseUrl}/?view=${alias}`, {
          extraReady: `wb.view.peek() === 'quota' && wb.params.peek().tab === ${JSON.stringify(expectedTab)}`,
        });
        const resolved = await ev<{ readonly view: string; readonly tab: string; readonly search: string }>(`
          const p = window.__impWorkbench.params.peek();
          return { view: p.view, tab: p.tab || '', search: location.search };
        `);
        assert.equal(resolved.view, 'quota');
        assert.equal(resolved.tab, expectedTab);
        assert.ok(resolved.search.includes('view=quota') && resolved.search.includes(`tab=${expectedTab}`), resolved.search);
      }

      // Responsive split unwind: desktop (1440 split), tablet (900 drawer), mobile (375 stack + edge swipe-back).
      await setVp(1440, 900, false);
      await ev(`
        window.__impWorkbench.navigateView('chat');
        window.__impWorkbench.openDetail(${JSON.stringify(msgId)});
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const desktopSplit = await ev<{ readonly hidden: string; readonly mobile: string; readonly drawer: string; readonly unwound: boolean }>(`
        const sp = document.querySelector('#views > [data-wb-view="chat"]');
        const out = { hidden: sp.dataset.detailHidden, mobile: sp.dataset.mobileDetail, drawer: sp.dataset.drawerDetail };
        if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { ...out, unwound: !window.__impWorkbench.params.peek().thread && sp.dataset.detailHidden === 'true' };
      `);
      assert.deepEqual(desktopSplit, { hidden: 'false', mobile: 'false', drawer: 'false', unwound: true });

      await setVp(900, 800, false);
      const drawerSplit = await ev<{ readonly mobile: string; readonly drawer: string; readonly unwound: boolean }>(`
        window.__impWorkbench.openDetail(${JSON.stringify(msgId)});
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const sp = document.querySelector('#views > [data-wb-view="chat"]');
        const out = { mobile: sp.dataset.mobileDetail, drawer: sp.dataset.drawerDetail };
        if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { ...out, unwound: !window.__impWorkbench.params.peek().thread };
      `);
      assert.deepEqual(drawerSplit, { mobile: 'false', drawer: 'true', unwound: true });

      await setVp(375, 812, true);
      for (const [vid, param, val] of [
        ['chat', 'thread', msgId],
        ['tasks', 'task', taskId],
      ] as const) {
        const swipe = await ev<{ readonly mobile: string; readonly stayedOnMidSwipe: boolean; readonly unwoundOnEdge: boolean }>(`
          const wb = window.__impWorkbench;
          wb.navigateView(${JSON.stringify(vid)});
          wb.openDetail(${JSON.stringify(val)}, { pageId: ${JSON.stringify(vid)} });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const sp = document.querySelector('#views > [data-wb-view="${vid}"]');
          const pane = document.getElementById('pane-${vid}-detail');
          const mobile = sp.dataset.mobileDetail;
          const fireSwipe = (startOffset, endOffset, id) => {
            const curRect = pane.getBoundingClientRect();
            pane.dispatchEvent(new PointerEvent('pointerdown', {
              pointerId: id, pointerType: 'touch', isPrimary: true,
              clientX: curRect.left + startOffset, clientY: curRect.top + 120, bubbles: true,
            }));
            pane.dispatchEvent(new PointerEvent('pointerup', {
              pointerId: id, pointerType: 'touch', isPrimary: true,
              clientX: curRect.left + endOffset, clientY: curRect.top + 124, bubbles: true,
            }));
          };
          fireSwipe(100, 220, 11);
          await new Promise((r) => requestAnimationFrame(r));
          const stayedOnMidSwipe = wb.params.peek()[${JSON.stringify(param)}] === ${JSON.stringify(val)};
          fireSwipe(10, 120, 12);
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const unwoundOnEdge = wb.view.peek() === ${JSON.stringify(vid)} && !wb.params.peek()[${JSON.stringify(param)}];
          return { mobile, stayedOnMidSwipe, unwoundOnEdge };
        `);
        assert.deepEqual(swipe, { mobile: 'true', stayedOnMidSwipe: true, unwoundOnEdge: true }, `${vid} mobile swipe-back`);
      }

      assertNoErrors('full-plugin');
    });
  });

  it('2. swarm omission boots into tasks with command-mode omnibox, stale deep-link fallback, dynamic slots, and 3-viewport audit', async () => {
    await withServer({ hotReload: true, extraToml: disableToml(['swarm']) }, async (srv) => {
      await dsSeedTask(srv.baseUrl, { title: 'No-swarm anchor task', status: 'in_progress' });
      await setVp(1440, 900, false);
      clearTelemetry();
      await navigateAndSettle(`${srv.baseUrl}/`, {
        extraReady: `wb.widgets.has('tasks.board') && ['flywheel', 'quota'].every((p) => wb.inspect().pages.includes(p))`,
      });

      const snap = await inspectSurface();
      assert.equal(snap.view, 'tasks');
      assert.equal(snap.search, '');
      assert.deepEqual(snap.navSlots, ['tasks', 'quota', 'settings']);
      assertPluginAbsent(snap, {
        plugin: 'swarm',
        pages: ['chat', 'brief', 'agents'],
        slashes: ['chat', 'brief', 'agents', 'find'],
        navWidgets: ['swarm.agents_pet'],
        commandPrefix: 'swarm.',
      }, 'swarm-disabled');
      assert.equal(
        requests.filter((r) => r.pathname.startsWith('/plugin-assets/swarm/')).length,
        0,
        'zero /plugin-assets/swarm/ fetches when swarm is disabled',
      );
      assert.equal(snap.composerMode, 'commands');
      assert.equal(snap.bareQuery, true);
      assert.equal(snap.omniboxPlaceholder, COMMANDS_PLACEHOLDER);
      assert.equal(snap.hasMentionProvider, false, `unexpected @ provider in ${JSON.stringify(snap.providerIds)}`);

      // 3-viewport audit + captures on swarm-disabled config.
      await auditViewports('swarm_disabled', ['tasks', 'quota', 'settings'], { capture: true });

      // Command-mode omnibox: attach/send hidden, bare prose queries instead of sending swarm.message.send,
      // /commands, /focus, and ? search all operate cleanly with 0 errors/toasts/outbox entries.
      await setVp(1440, 900, false);
      const beforeReplyIdx = requests.length;
      const cmdMode = await ev<{
        readonly attachHidden: boolean;
        readonly sendHidden: boolean;
        readonly barePopupOpened: boolean;
        readonly pendingOutbox: number;
        readonly toastText: string;
        readonly searchView: string;
      }>(`
        const wb = window.__impWorkbench;
        const wrap = document.querySelector('[data-widget="workbench.omnibox"]');
        const isHidden = (sel) => {
          const el = wrap.querySelector(sel);
          return !el || el.hidden || getComputedStyle(el).display === 'none' || el.getBoundingClientRect().width === 0;
        };
        const attachHidden = isHidden('.imp-wb-attach-btn');
        const sendHidden = isHidden('.imp-omnibox-send');
        const box = wb.omnibox.element;
        const inp = box.querySelector('[data-part="input"], textarea, input');
        inp.focus();
        inp.value = 'settings';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 60));
        const barePopupOpened = Boolean(box.popupOpen);
        if (box.popupOpen) {
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        }
        inp.value = 'hello without swarm composer';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 30));
        if (box.popupOpen) {
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        }
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 80));
        inp.value = '?';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 40));
        const searchView = box.dataset.searchView || '';
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.blur();
        const toastText = [...document.querySelectorAll('imp-toast, [data-part="toast"]')].map((e) => e.textContent || '').join(' ');
        return {
          attachHidden,
          sendHidden,
          barePopupOpened,
          pendingOutbox: wb.inspect().pendingOutbox,
          toastText,
          searchView,
        };
      `);
      assert.equal(cmdMode.attachHidden, true, 'attach button hidden in command mode');
      assert.equal(cmdMode.sendHidden, true, 'send button hidden in command mode');
      assert.equal(cmdMode.barePopupOpened, true, 'bare prose opens query popup in command mode');
      assert.equal(cmdMode.pendingOutbox, 0, 'zero queued outbox items in command mode');
      assert.ok(!/swarm\.message\.send|failed/i.test(cmdMode.toastText), `unexpected toast: ${cmdMode.toastText}`);
      assert.equal(cmdMode.searchView, 'tasks');
      assert.equal(
        requests.slice(beforeReplyIdx).filter((r) => r.method === 'POST' && r.pathname === '/api/reply').length,
        0,
        'zero POST /api/reply in command mode',
      );

      await submitOmniboxSlash('/flywheel');
      assert.equal(await ev<string>('return window.__impWorkbench.view.peek();'), 'flywheel');
      await submitOmniboxSlash('/focus quota');
      assert.equal(await ev<string>('return window.__impWorkbench.view.peek();'), 'quota');
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.focus.set', { target: 'chat' });`);
      assert.equal(await ev<string>('return window.__impWorkbench.view.peek();'), 'quota');

      // Dynamic layout.switch_view shifts cleanly without chat/agents.
      await probeSwitchViewSlots(['tasks', 'quota', 'settings'], 'swarm-disabled');

      // Stale deep links resolve to tasks with unowned managed params stripped.
      for (const stale of ['/?view=chat&thread=m1', '/?view=chat&thread=m1&channel=ops', '/?view=agents&agent=a1&focus=a1']) {
        await navigateAndSettle(`${srv.baseUrl}${stale}`);
        const loc = await ev<{ readonly view: string; readonly search: string; readonly thread: string; readonly agent: string }>(`
          const p = window.__impWorkbench.params.peek();
          return { view: p.view, search: location.search, thread: p.thread || '', agent: p.agent || '' };
        `);
        assert.deepEqual(loc, { view: 'tasks', search: '', thread: '', agent: '' }, `stale ${stale}`);
        const slug = new URL(stale, srv.baseUrl).searchParams.get('view');
        const notices = await ev<readonly string[]>(`return [...document.querySelectorAll('imp-toast')].map((t) => t.message + ' ' + t.description);`);
        assert.deepEqual(notices, [`\u201c${slug}\u201d isn\u2019t available Showing Tasks instead.`], `notice for ${stale}`);
      }

      // Also verify popstate on a stale URL falls back cleanly without rendering a phantom pane.
      const popRes = await ev<{ readonly view: string; readonly search: string }>(`
        history.pushState(null, '', '/?view=chat&thread=m9');
        window.dispatchEvent(new PopStateEvent('popstate'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return { view: window.__impWorkbench.view.peek(), search: location.search };
      `);
      assert.deepEqual(popRes, { view: 'tasks', search: '' });

      assertNoErrors('swarm-disabled');
    });
  });

  it('3. individual omission of tasks, flywheel, views, and models (incl. aliases & GET /guardrails 303)', async () => {
    const cases: readonly {
      readonly disableGroups?: readonly string[];
      readonly exp: AbsenceExpectation;
      readonly expectedNav: (viewsSlot: readonly string[]) => readonly string[];
      readonly staleUrls: readonly string[];
      readonly checkGuardrails?: boolean;
    }[] = [
      {
        exp: { plugin: 'tasks', pages: ['tasks'], slashes: ['tasks'], commandPrefix: 'tasks.' },
        expectedNav: () => ['chat', 'brief', 'agents', 'quota', 'settings'],
        staleUrls: ['/?view=tasks&task=t1', '/?view=tasks&task=t1&tab=global&filter=needs_you'],
      },
      {
        exp: { plugin: 'flywheel', pages: ['flywheel'], slashes: ['flywheel'], commandPrefix: 'flywheel.' },
        expectedNav: () => ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'],
        staleUrls: ['/?view=flywheel', '/?view=flywheel&window=24h&scope=core&executor=local'],
      },
      {
        exp: { plugin: 'views', pages: ['views'], slashes: ['views'], commandPrefix: 'views.' },
        expectedNav: () => ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'],
        staleUrls: ['/?view=views', '/?view=views&tab=dashboard&section=inspect&status=trashed'],
      },
      {
        disableGroups: MODELS_DISABLE_GROUPS,
        exp: {
          plugin: 'models',
          pages: ['quota'],
          aliases: ['guardrails', 'slots', 'models'],
          slashes: ['quota', 'guardrails', 'slots', 'models', 'model'],
          navWidgets: ['models.quota_pill'],
          commandPrefix: 'models.',
        },
        expectedNav: () => ['chat', 'brief', 'tasks', 'agents', 'settings'],
        staleUrls: [
          '/?view=quota&tab=slots&window=7d',
          '/?view=guardrails&focus=slot-a&window=24h',
          '/?view=slots&pool=p1',
          '/?view=models&model=m1',
        ],
        checkGuardrails: true,
      },
    ];

    for (const tc of cases) {
      await withServer({ hotReload: true, extraToml: disableToml(tc.disableGroups ?? [tc.exp.plugin]) }, async (srv) => {
        await setVp(1440, 900, false);
        clearTelemetry();
        await navigateAndSettle(`${srv.baseUrl}/`, { extraReady: `wb.widgets.has('swarm.feed')` });

        const viewsSlot = await optionalViewsSlot(srv);
        const snap = await inspectSurface();
        assert.equal(snap.view, 'chat', `${tc.exp.plugin}-disabled boots into chat`);
        assert.equal(snap.search, '');
        assert.deepEqual(snap.navSlots, tc.expectedNav(viewsSlot), `${tc.exp.plugin}-disabled nav`);
        assertPluginAbsent(snap, tc.exp, `${tc.exp.plugin}-disabled`);
        assert.equal(
          requests.filter((r) => r.pathname.startsWith(`/plugin-assets/${tc.exp.plugin}/`)).length,
          0,
          `zero /plugin-assets/${tc.exp.plugin}/ fetches`,
        );

        for (const stale of tc.staleUrls) {
          await navigateAndSettle(`${srv.baseUrl}${stale}`);
          const loc = await ev<{ readonly view: string; readonly pathname: string; readonly search: string }>(`
            return { view: window.__impWorkbench.view.peek(), pathname: location.pathname, search: location.search };
          `);
          assert.deepEqual(loc, { view: 'chat', pathname: '/', search: '' }, `${tc.exp.plugin}-disabled stale ${stale}`);
        }

        if (tc.checkGuardrails) {
          for (const [reqPath, expectedLoc] of [
            ['/guardrails', '/?view=guardrails'],
            ['/guardrails?window=24h&focus=slot-a', '/?view=guardrails&window=24h&focus=slot-a'],
          ] as const) {
            const redir = await fetch(`${srv.baseUrl}${reqPath}`, { redirect: 'manual' });
            assert.equal(redir.status, 303, `GET ${reqPath} status`);
            assert.equal(redir.headers.get('location'), expectedLoc, `GET ${reqPath} Location`);
            await navigateAndSettle(`${srv.baseUrl}${reqPath}`);
            const loc = await ev<{ readonly view: string; readonly pathname: string; readonly search: string }>(`
              return { view: window.__impWorkbench.view.peek(), pathname: location.pathname, search: location.search };
            `);
            assert.deepEqual(loc, { view: 'chat', pathname: '/', search: '' }, `browser GET ${reqPath}`);
          }
        }

        assertNoErrors(`${tc.exp.plugin}-disabled`);
      });
    }
  });

  it('4. workbench-only boot (settings + empty-workbench notice, feedback iff enabled, stale links, 3-viewport audit)', async () => {
    const disabledAll = ['swarm', 'tasks', 'flywheel', ...MODELS_DISABLE_GROUPS, ...AUTOMATIONS_DISABLE_GROUPS, 'gemini', 'agents', 'diff', 'views', 'permissions', 'speech2text', 'feedback'];
    await withServer({ hotReload: true, extraToml: disableToml(disabledAll) }, async (srv) => {
      await setVp(1440, 900, false);
      clearTelemetry();
      await navigateAndSettle(`${srv.baseUrl}/`, {
        waitSettings: true,
        extraReady: `Boolean(document.querySelector('[data-part="empty-workbench-notice"]:not([hidden])'))`,
      });

      const snap = await inspectSurface();
      assert.equal(snap.view, 'settings');
      assert.equal(snap.search, '');
      assert.deepEqual(snap.pages, ['settings', 'drafts']);
      assert.deepEqual(snap.domViews, ['drafts', 'settings']);
      assert.deepEqual(snap.domPaneIds, ['drafts', 'settings']);
      assert.deepEqual(snap.navSlots, ['settings']);
      assert.deepEqual(snap.navWidgets, []);
      assert.deepEqual(snap.viewCommands, ['workbench.view.drafts', 'workbench.view.settings']);
      assert.deepEqual(snap.focusTargets, ['settings', 'drafts', 'omnibox']);
      assert.equal(snap.composerMode, 'commands');
      assert.equal(snap.bareQuery, true);
      assert.equal(snap.hasMentionProvider, false, `unexpected @ provider in ${JSON.stringify(snap.providerIds)}`);
      assert.equal(snap.feedbackVisible, false, 'feedback button hidden when feedback plugin is disabled');
      assert.equal(snap.emptyNoticeVisible, true, 'empty-workbench notice visible in workbench-only mode');
      assert.match(snap.emptyNoticeText, /No workbench pages are enabled\./);
      assert.equal(snap.searchView, 'settings');

      for (const exp of [
        { plugin: 'swarm', pages: ['chat', 'brief', 'agents'], slashes: ['chat', 'brief', 'agents', 'find'], navWidgets: ['swarm.agents_pet'], commandPrefix: 'swarm.' },
        { plugin: 'tasks', pages: ['tasks'], slashes: ['tasks'], commandPrefix: 'tasks.' },
        { plugin: 'flywheel', pages: ['flywheel'], slashes: ['flywheel'], commandPrefix: 'flywheel.' },
        { plugin: 'models', pages: ['quota'], aliases: ['guardrails', 'slots', 'models'], slashes: ['quota', 'guardrails', 'slots', 'models', 'model'], navWidgets: ['models.quota_pill'], commandPrefix: 'models.' },
        { plugin: 'diff', pages: ['diff'], slashes: ['diff'], commandPrefix: 'diff.' },
        { plugin: 'views', pages: ['views'], slashes: ['views'], commandPrefix: 'views.' },
        { plugin: 'automations', pages: ['automations'], slashes: ['automations'], commandPrefix: 'automations.' },
      ] as const) {
        assertPluginAbsent(snap, exp, 'workbench-only');
      }
      assert.ok(
        snap.layoutItems.every((i) => i.id.startsWith('layout:workbench:')),
        `only workbench layouts expected: ${JSON.stringify(snap.layoutItems)}`,
      );

      // 3-viewport audit + captures on workbench-only config.
      await auditViewports('workbench_only', ['settings'], { capture: true, checkEmptyNotice: true });

      // Clicking "Manage plugins" in the empty-workbench notice jumps to section=plugins.
      await setVp(1440, 900, false);
      await ev(`document.querySelector('[data-part="empty-workbench-notice"] [data-action="open-plugins-section"]').click();`);
      await waitFor(`window.__impWorkbench.params.peek().section === 'plugins'`, 'Manage plugins opens section=plugins');

      // Stale deep links + /guardrails all fall back to settings with unowned params stripped.
      for (const stale of ['/?view=tasks&task=t1', '/?view=flywheel', '/?view=chat&thread=m1', '/guardrails', '/?view=diff&change=c1']) {
        await navigateAndSettle(`${srv.baseUrl}${stale}`, { waitSettings: true });
        const loc = await ev<{ readonly view: string; readonly pathname: string; readonly search: string }>(`
          return { view: window.__impWorkbench.view.peek(), pathname: location.pathname, search: location.search };
        `);
        assert.deepEqual(loc, { view: 'settings', pathname: '/', search: '' }, `workbench-only stale ${stale}`);
      }

      // Enabling feedback surfaces #imp-wb-feedback-btn while keeping nav strictly settings.
      await patchSetting(srv, 'plugins.feedback.enabled', true);
      await ev(`
        await window.__impWorkbench.hydrateSettings();
        await window.__impWorkbench.refreshPluginManifest();
      `);
      await waitFor(
        `(() => { const b = document.getElementById('imp-wb-feedback-btn'); return Boolean(b && !b.hidden && b.getBoundingClientRect().width > 0); })()`,
        'feedback button visible once plugins.feedback.enabled = true',
      );
      const withFb = await inspectSurface();
      assert.equal(withFb.feedbackVisible, true);
      assert.deepEqual(withFb.navSlots, ['settings']);
      assert.equal(withFb.emptyNoticeVisible, true);

      assertNoErrors('workbench-only');
    });
  });

  it('5. live Settings plugin disable/enable reconciles pages, nav order, navStack, active route, and snap:mvp_plugins without reload', async () => {
    await withServer({ hotReload: true }, async (srv) => {
      let tasksEnabled = true;
      let stopAgent = false;
      const handledCmds = new Set<string>();
      const agentLoop = (async () => {
        while (!stopAgent) {
          try {
            const res = await dsRead<{ Nodes?: Array<Record<string, unknown>> }>(srv.baseUrl, {
              Nodes: { tags: ['agent_command', 'status:queued'], limit: 20 },
            });
            for (const node of res.Nodes ?? []) {
              const id = typeof node['id'] === 'string' ? node['id'] : '';
              if (!id || handledCmds.has(id)) continue;
              const body = node['body'] as Record<string, unknown> | undefined;
              if (body?.['op'] !== 'settings.patch') continue;
              handledCmds.add(id);
              const params = (body['params'] ?? {}) as { ops?: Array<{ op?: string; path?: string; value?: unknown }> };
              const entries: Array<readonly [string, unknown]> = [];
              for (const op of params.ops ?? []) {
                if (typeof op.path === 'string') {
                  entries.push([op.path, op.value]);
                  if (op.path === 'plugins.tasks.enabled' && typeof op.value === 'boolean') tasksEnabled = op.value;
                }
              }
              await patchSettings(srv, entries);
              await dsCommit(srv.baseUrl, [{
                PutNode: {
                  id,
                  tags: ['agent_command', 'status:succeeded'],
                  body: { ...body, status: 'succeeded', result: { ok: true, changedPaths: entries.map(([p]) => p), wrote: true } },
                },
              }]);
            }
          } catch {
            // Server shutting down or transient read.
          }
          await new Promise((r) => setTimeout(r, 40));
        }
      })();
      try {
      await setVp(1440, 900, false);
      clearTelemetry();
      await navigateAndSettle(`${srv.baseUrl}/`, {
        waitSettings: true,
        extraReady: `wb.widgets.has('swarm.feed') && wb.inspect().pages.includes('tasks') && wb.inspect().pages.includes('quota')`,
      });
      await ev('window.__popDocToken = "same-doc-live-toggle";');
      const pinTasksSetting = async (): Promise<void> => {
        const secs = [
          ...dsSampleSettingsSections(),
          {
            id: 'plugin:tasks',
            category: 'plugins',
            title: 'Tasks',
            description: 'Tasks plugin toggle.',
            order: 50,
            fields: [{
              path: 'plugins.tasks.enabled',
              key: 'enabled',
              title: 'Enabled',
              description: 'Enable the tasks plugin.',
              owner: { kind: 'plugin', id: 'tasks' },
              control: 'boolean',
              schema: { type: 'boolean' },
              defaultValue: true,
              effectiveValue: tasksEnabled,
              ...(tasksEnabled ? {} : { userValue: false }),
              source: tasksEnabled ? 'default' : 'user',
              locked: false,
              modified: !tasksEnabled,
              reload: 'hot',
              pendingRestart: false,
              door: 'two-way',
            }],
          },
        ];
        await ev(`
          const sig = window.__impWorkbench.settingsSnapshot;
          sig.__dsSecs = ${JSON.stringify(secs)};
          const norm = (s) => (s && (!Array.isArray(s.sections) || s.sections.length === 0 || (s.sections.length === 1 && s.sections[0]?.id === '__values__')))
            ? { ...s, sections: sig.__dsSecs }
            : s;
          if (!sig.__dsPinned) {
            const d = Object.getOwnPropertyDescriptor(sig, 'value');
            Object.defineProperty(sig, 'value', { get: d.get, set: (x) => d.set.call(sig, norm(x)), configurable: true });
            sig.__dsPinned = true;
          }
          const cur = sig.peek();
          if (cur) sig.value = { ...cur, sections: sig.__dsSecs };
        `);
      };
      await pinTasksSetting();

      // Build navStack: chat -> tasks -> settings (filtered to plugins.tasks.enabled so lazy section materializes).
      await ev(`
        const wb = window.__impWorkbench;
        wb.navigateView('tasks');
        await new Promise((r) => requestAnimationFrame(r));
        wb.navigateView('settings', { q: 'plugins.tasks.enabled' });
      `);
      await waitFor(
        `Boolean(document.querySelector('[data-setting-input="plugins.tasks.enabled"]'))`,
        'plugins.tasks.enabled switch rendered',
      );

      assertNoErrors('live-settings-before-tasks-off');

      // Disable tasks via real Settings UI switch -> stays on settings, removes tasks everywhere, prunes navStack.
      await ev(`
        const sw = document.querySelector('[data-setting-input="plugins.tasks.enabled"]');
        (sw.querySelector('button, input') || sw).click();
      `);
      await waitFor(
        `!window.__impWorkbench.inspect().pages.includes('tasks') && !window.__impWorkbench.dispatcher.listCommands().some((c) => c.id.startsWith('tasks.')) && !window.__impWorkbench.omnibox.element.providers.some((p) => p.id.startsWith('tasks.'))`,
        'tasks removed after Settings toggle off',
        20_000,
      );
      // While PATCH /api/settings is still in flight, config.toml is written before the response or
      // config.updated SSE unmounts the hidden tasks.board, so only transient /api/tasks 404s may occur.
      const unexpectedDuringOff = httpErrors.filter(
        (e) => !/^http 404: http:\/\/127\.0\.0\.1:\d+\/api\/tasks(?:\?|$)/.test(e),
      );
      assert.deepEqual(unexpectedDuringOff, [], 'live-tasks-off: unexpected HTTP errors during toggle');
      assert.deepEqual(pageErrors, [], 'live-tasks-off: unexpected page errors');
      assert.deepEqual(consoleErrors, [], 'live-tasks-off: unexpected console.error');
      httpErrors.length = 0;
      const afterOffReqIdx = requests.length;

      await settleNavSlots(['chat', 'brief', 'agents', 'quota', 'settings']);
      const afterOff = await inspectSurface();
      assert.equal(afterOff.view, 'settings');
      assert.deepEqual(afterOff.navSlots, ['chat', 'brief', 'agents', 'quota', 'settings'], 'afterOff nav slots');
      assertPluginAbsent(afterOff, {
        plugin: 'tasks',
        pages: ['tasks'],
        slashes: ['tasks'],
        commandPrefix: 'tasks.',
      }, 'live-tasks-off', { checkInline: false });
      assert.equal(await ev<string>('return window.__popDocToken;'), 'same-doc-live-toggle');

      // Wait for refreshed snap:mvp_plugins to drop tasks.
      const cachedAfterOff = await ev<boolean>(`
        const oc = window.__impWorkbench.offlineCache;
        if (!oc) return false;
        for (let i = 0; i < 80; i++) {
          const rec = await oc.getPage('snap:mvp_plugins');
          const ids = (rec?.payload?.enabled || []).flatMap((e) => (e.pages || []).map((p) => p.id));
          if (rec && !ids.includes('tasks') && (rec.payload.disabled || []).includes('tasks')) return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        return false;
      `);
      assert.equal(cachedAfterOff, true, 'snap:mvp_plugins updated to exclude disabled tasks');

      // Back from settings skips pruned tasks entry and lands directly on chat, with zero /api/tasks fetches.
      const backView = await ev<string>(`
        window.__impWorkbench.goBack();
        await new Promise((r) => setTimeout(r, 300));
        await new Promise((r) => requestAnimationFrame(r));
        return window.__impWorkbench.view.peek();
      `);
      assert.equal(backView, 'chat');
      assert.equal(
        requests.slice(afterOffReqIdx).filter((r) => r.pathname.startsWith('/api/tasks')).length,
        0,
        'zero /api/tasks requests after tasks disable settles',
      );
      assertNoErrors('live-tasks-off-settled');

      // Re-enable tasks via real Settings UI switch -> restored in exact nav_order without reload.
      await pinTasksSetting();
      await ev(`window.__impWorkbench.navigateView('settings', { q: 'plugins.tasks.enabled' });`);
      await waitFor(
        `Boolean(document.querySelector('[data-setting-input="plugins.tasks.enabled"]'))`,
        'plugins.tasks.enabled switch rendered for re-enable',
      );
      await ev(`
        const sw = document.querySelector('[data-setting-input="plugins.tasks.enabled"]');
        (sw.querySelector('button, input') || sw).click();
      `);
      await waitFor(
        `window.__impWorkbench.inspect().pages.includes('tasks')`,
        'tasks restored after Settings toggle on',
        20_000,
      );
      await settleNavSlots(['chat', 'brief', 'tasks', 'agents', 'quota', 'settings']);
      const afterOn = await inspectSurface();
      assert.deepEqual(afterOn.navSlots, ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'], 'afterOn nav slots');
      assert.ok(afterOn.viewCommands.includes('workbench.view.tasks'));
      assert.ok(afterOn.slashItems.some((i) => i.id === 'slash:tasks'));
      await ev(`window.__impWorkbench.navigateView('tasks');`);
      await waitFor(`window.__impWorkbench.widgets.has('tasks.board')`, 'tasks.board loaded on route after re-enable');
      assert.ok(afterOn.focusTargets.includes('tasks'));
      await ev(`window.__impWorkbench.navigateView('tasks');`);
      await waitFor(
        `document.querySelector('[data-wb-view="tasks"]:not([hidden]) [data-widget-slot="tasks.board"]')?.children.length > 0`,
        're-enabled tasks.board mounts cleanly',
      );

      // Disable models (both manifest groups) while actively viewing quota -> redirects to chat with unowned params stripped.
      await ev(`window.__impWorkbench.navigateView('quota', { tab: 'guardrails', pool: 'p1' });`);
      await waitFor(
        `window.__impWorkbench.view.peek() === 'quota' && document.querySelector('[data-wb-view="quota"]:not([hidden]) [data-widget-slot="models.quota"]')?.children.length > 0`,
        'on quota view',
      );
      await ev('await new Promise((r) => setTimeout(r, 150));');
      await patchSettings(srv, MODELS_DISABLE_GROUPS.map((g) => [`plugins.${g}.enabled`, false] as const));
      await waitFor(
        `!window.__impWorkbench.inspect().pages.includes('quota') && window.__impWorkbench.view.peek() === 'chat' && !window.__impWorkbench.omnibox.element.providers.some((p) => p.id.startsWith('models.'))`,
        'active quota view redirected to chat on live models disable',
        20_000,
      );
      const modelsOff = await inspectSurface();
      assert.equal(modelsOff.view, 'chat');
      assert.equal(modelsOff.search, '');
      assert.ok(!modelsOff.navWidgets.includes('models.quota_pill'));
      assert.ok(!modelsOff.mountedWidgets.includes('models.quota_pill'));
      assert.ok(!modelsOff.aliases.includes('guardrails'));
      assert.ok(!modelsOff.aliases.includes('slots'));
      assert.ok(!modelsOff.aliases.includes('models'));
      assert.ok(!modelsOff.providerIds.some((id) => id.startsWith('models.')));

      // Re-enable models -> restores quota + models.quota_pill + aliases in place.
      await patchSettings(srv, MODELS_DISABLE_GROUPS.map((g) => [`plugins.${g}.enabled`, true] as const));
      await waitFor(
        `window.__impWorkbench.inspect().pages.includes('quota') && Boolean(document.querySelector('[data-nav-widget="models.quota_pill"]'))`,
        'quota and models.quota_pill restored on live models enable',
        20_000,
      );
      assert.equal(await ev<string>('return window.__popDocToken;'), 'same-doc-live-toggle');
      assertNoErrors('live-settings-toggle');
      } finally {
        stopAgent = true;
        await agentLoop;
      }
    });
  });

  it('6. cold offline /sw.js + /shell.html + snap:mvp_plugins boot preserves enabled pages and omits disabled ones', async () => {
    await withServer({ hotReload: false, extraToml: disableToml([...MODELS_DISABLE_GROUPS, 'agents', 'diff', 'views']) }, async (srv) => {
      await setVp(1440, 900, false);
      clearTelemetry();
      await navigateAndSettle(`${srv.baseUrl}/`, {
        extraReady: `wb.widgets.has('swarm.feed') && ['tasks', 'flywheel'].every((p) => wb.inspect().pages.includes(p))`,
      });
      const beforeSettleRtts = await ev<number>('return Number(window.__popMvpFetchBeforeSettle || 0);');
      assert.equal(beforeSettleRtts, 0, 'cold SSR (--no-hot-reload) must not fetch /api/mvp/plugins before boot settle');

      // Wait for SW precache (including /shell.html) and persisted snap:mvp_plugins.
      const warm = await ev<{ readonly ok: boolean; readonly uiVersion: string; readonly cachedPages: readonly string[]; readonly diag: string }>(`
        const wb = window.__impWorkbench;
        const buildId = document.querySelector('meta[name="imp-ui-build-id"]')?.getAttribute('content') || '';
        for (let i = 0; i < 250; i++) {
          const reg = await navigator.serviceWorker?.getRegistration();
          const keys = await caches.keys();
          const verKey = keys.find((k) => k.endsWith('ver:' + buildId));
          let hasShell = false;
          if (verKey) {
            const c = await caches.open(verKey);
            hasShell = Boolean(await c.match(new URL('/shell.html', location.origin).href));
          }
          const snap = await wb.offlineCache?.getPage('snap:mvp_plugins');
          const verSnap = buildId ? await wb.offlineCache?.getPage('snap:mvp_plugins:' + buildId) : null;
          if (reg?.active && hasShell && snap?.payload && verSnap?.payload && Array.isArray(snap.payload.ui_assets)) {
            const cachedPages = (snap.payload.enabled || []).flatMap((e) => (e.pages || []).map((p) => String(p.id))).sort();
            return { ok: true, uiVersion: buildId, cachedPages, diag: JSON.stringify({ verKey, keys }) };
          }
          await new Promise((r) => setTimeout(r, 60));
        }
        return {
          ok: false,
          uiVersion: buildId,
          cachedPages: [],
          diag: JSON.stringify({
            keys: await caches.keys(),
            hasCtrl: Boolean(navigator.serviceWorker?.controller),
            hasSnap: Boolean(await wb.offlineCache?.getPage('snap:mvp_plugins')),
          }),
        };
      `);
      assert.equal(warm.ok, true, `SW + snap:mvp_plugins did not finish warming: ${warm.diag}`);
      assert.deepEqual(warm.cachedPages, ['agents', 'automations', 'brief', 'chat', 'drafts', 'flywheel', 'settings', 'tasks']);

      // Go fully offline and cold-boot /?view=tasks from cached /shell.html + snap:mvp_plugins:<ver>.
      await setOffline(true);
      try {
        clearTelemetry();
        await navigateAndSettle(`${srv.baseUrl}/?view=tasks`, {
          expectLive: false,
          extraReady: `wb.inspect().pages.includes('tasks') && wb.view.peek() === 'tasks'`,
        });
        const offSnap = await inspectSurface();
        assert.equal(offSnap.isStaticShell, true, 'offline boot must serve cached static /shell.html');
        assert.deepEqual(
          [...(offSnap.inlinePages ?? [])].sort(),
          ['agents', 'automations', 'brief', 'chat', 'drafts', 'flywheel', 'settings', 'tasks'],
          'StaticUiHost /shell.html inlines only enabled pages in #imp-mvp-plugins',
        );
        assert.deepEqual([...offSnap.pages].sort(), ['agents', 'automations', 'brief', 'chat', 'drafts', 'flywheel', 'settings', 'tasks']);
        assert.deepEqual(offSnap.navSlots, ['chat', 'brief', 'tasks', 'agents', 'settings']);
        assert.equal(offSnap.view, 'tasks');
        assertPluginAbsent(offSnap, {
          plugin: 'models',
          pages: ['quota'],
          aliases: ['guardrails', 'slots', 'models'],
          slashes: ['quota', 'guardrails', 'slots', 'models', 'model'],
          navWidgets: ['models.quota_pill'],
        }, 'cold-offline-versioned');

        // Delete versioned key so cold offline boot exercises unversioned snap:mvp_plugins fallback
        // and stale /?view=guardrails&focus=slot-a resolves to chat with params stripped.
        await ev(`await window.__impWorkbench.offlineCache.deletePage(${JSON.stringify(`snap:mvp_plugins:${warm.uiVersion}`)});`);
        await navigateAndSettle(`${srv.baseUrl}/?view=guardrails&focus=slot-a`, {
          expectLive: false,
          extraReady: `wb.inspect().pages.includes('chat') && wb.inspect().pages.includes('flywheel')`,
        });
        const fallbackSnap = await inspectSurface();
        assert.equal(fallbackSnap.isStaticShell, true);
        assert.equal(fallbackSnap.view, 'chat');
        assert.equal(fallbackSnap.search, '');
        assert.deepEqual([...fallbackSnap.pages].sort(), ['agents', 'automations', 'brief', 'chat', 'drafts', 'flywheel', 'settings', 'tasks']);
        assertNoErrors('cold-offline');
      } finally {
        await setOffline(false);
      }
    });
  });

  it('7. custom OOP Ring 2 [[ui.pages]] (.js + .mjs frame, offline card, G1 omission, disable cleanup) and registerPage mount/teardown', async () => {
    let ungrantedSha16 = '';
    const setupOop = (tmpDir: string): string => {
      const extDir = join(tmpDir, 'ext');
      const r3bRoot = join(tmpDir, 'workspace', '.impromptu', 'plugins');

      // 1. Granted Ring 2 OOP plugin with .js frame page, .mjs frame page, and a disallowed module page.
      const notesDir = join(extDir, 'oop_notes');
      mkdirSync(join(notesDir, 'ui/dist'), { recursive: true });
      writeFileSync(join(notesDir, 'plugin.toml'), [
        'name = "oop_notes"',
        'version = "0.1.0"',
        '',
        '[ui]',
        '',
        '[[ui.pages]]',
        'id = "notes"',
        'title = "Notes"',
        'description = "Open sandboxed OOP Notes page."',
        'icon = "file"',
        'aria_label = "Notes"',
        'nav = "primary"',
        'nav_order = 25',
        'mode = "frame"',
        'frame_entry = "ui/dist/notes.js"',
        'params = ["tab", "focus", "q"]',
        'unwind_params = ["focus"]',
        'slash = "notes"',
        'slash_arg_param = "tab"',
        'omnibox = true',
        'focus = true',
        '',
        '[ui.pages.search]',
        'enabled = true',
        'label = "Notes"',
        'placeholder = "Search notes\u2026"',
        'icon = "file"',
        '',
        '[[ui.pages]]',
        'id = "atlas"',
        'title = "Atlas"',
        'description = "Open sandboxed OOP Atlas ESM page."',
        'icon = "target"',
        'aria_label = "Atlas"',
        'nav = "primary"',
        'nav_order = 45',
        'mode = "frame"',
        'frame_entry = "ui/dist/atlas.mjs"',
        'params = ["scope", "q"]',
        'unwind_params = ["scope"]',
        'slash = "atlas"',
        'slash_arg_param = "scope"',
        'omnibox = true',
        'focus = true',
        '',
        '[ui.pages.search]',
        'enabled = true',
        'label = "Atlas"',
        'placeholder = "Search atlas\u2026"',
        'icon = "target"',
        '',
        '[[ui.pages]]',
        'id = "notes_mod"',
        'title = "Notes Module"',
        'icon = "code"',
        'nav = "primary"',
        'nav_order = 26',
        'mode = "module"',
        'widget = "oop_notes.mod"',
        'slash = "notesmod"',
        '',
      ].join('\n'));
      writeFileSync(join(notesDir, 'ui/dist/index.js'), 'window.__oopNotesMainFrame = true;\n');
      writeFileSync(join(notesDir, 'ui/dist/dep.js'), 'export const DEP_TAG = "notes-js-dep-ok";\n');
      writeFileSync(join(notesDir, 'ui/dist/atlas_dep.mjs'), 'export const DEP_TAG = "atlas-mjs-dep-ok";\n');
      const makeGuest = (depPath: string, heading: string): string => [
        `import { DEP_TAG } from ${JSON.stringify(depPath)};`,
        'const bf = window.impFrame;',
        'await bf.ready;',
        'const paramsLog = [];',
        'bf.onParams((p) => paramsLog.push(p));',
        'const h = document.createElement("h1");',
        `h.textContent = ${JSON.stringify(heading)};`,
        'document.body.appendChild(h);',
        'await bf.registerTools([{',
        '  name: "inspect_page",',
        '  description: "Reports sandboxed page origin, module path, dependency, and params",',
        '  door: "read",',
        '  capabilities: ["ui.read"],',
        '  run: () => ({',
        '    origin: window.origin,',
        '    impHostType: typeof window.ImpHost,',
        '    modulePath: new URL(import.meta.url).pathname,',
        '    resourcePaths: performance.getEntriesByType("resource").map((e) => new URL(e.name).pathname),',
        '    depTag: DEP_TAG,',
        '    paramsLog,',
        '  }),',
        '}]);',
        'bf.notifyReady();',
        '',
      ].join('\n');
      writeFileSync(join(notesDir, 'ui/dist/notes.js'), makeGuest('./dep.js', 'OOP Notes'));
      writeFileSync(join(notesDir, 'ui/dist/atlas.mjs'), makeGuest('./atlas_dep.mjs', 'OOP Atlas'));

      // 2. Granted Ring 2 module-only plugin self-asserting first-party trust -> omitted per G1.
      const modOnlyDir = join(extDir, 'oop_mod_only');
      mkdirSync(join(modOnlyDir, 'ui/dist'), { recursive: true });
      writeFileSync(join(modOnlyDir, 'plugin.toml'), [
        'name = "oop_mod_only"',
        'version = "0.1.0"',
        '',
        '[ui]',
        'trust = "first-party"',
        'ring = "ring1a"',
        '',
        '[[ui.pages]]',
        'id = "rogue_mod"',
        'title = "Rogue Module"',
        'icon = "code"',
        'mode = "module"',
        'widget = "oop_mod_only.main"',
        'slash = "roguemod"',
        '',
      ].join('\n'));
      writeFileSync(join(modOnlyDir, 'ui/dist/index.js'), 'window.__oopRogueMod = true;\n');

      // 3. Ungranted Ring 2 plugin (self-declares allow = ["widgets"], omitted in config.toml) -> omitted per G1.
      const ungrantedDir = join(extDir, 'oop_ungranted');
      mkdirSync(join(ungrantedDir, 'ui/dist'), { recursive: true });
      writeFileSync(join(ungrantedDir, 'plugin.toml'), [
        'name = "oop_ungranted"',
        'version = "0.1.0"',
        '',
        '[capabilities]',
        'allow = ["widgets"]',
        '',
        '[ui]',
        '',
        '[[ui.pages]]',
        'id = "secret_frame"',
        'title = "Secret Frame"',
        'icon = "lock"',
        'mode = "frame"',
        'frame_entry = "ui/dist/secret.mjs"',
        'slash = "secretframe"',
        '',
        '[[ui.pages]]',
        'id = "secret_mod"',
        'title = "Secret Mod"',
        'icon = "lock"',
        'mode = "module"',
        'widget = "oop_ungranted.main"',
        'slash = "secretmod"',
        '',
      ].join('\n'));
      const secretIdx = 'window.__oopUngranted = true;\n';
      const secretMjs = 'window.__oopUngranted = true;\n';
      writeFileSync(join(ungrantedDir, 'ui/dist/index.js'), secretIdx);
      writeFileSync(join(ungrantedDir, 'ui/dist/secret.mjs'), secretMjs);
      ungrantedSha16 = computeAssetTreeSha16([
        ['ui/dist/index.js', secretIdx],
        ['ui/dist/secret.mjs', secretMjs],
      ]);

      // 4. Tainted Ring 3b plugin under .impromptu/plugins with allow = ["widgets"] -> frame page omitted per G1.
      const r3bDir = join(r3bRoot, 'repo_tainted');
      mkdirSync(join(r3bDir, 'ui/dist'), { recursive: true });
      writeFileSync(join(r3bDir, 'plugin.toml'), [
        'name = "repo_tainted"',
        'version = "0.1.0"',
        '',
        '[ui]',
        '',
        '[[ui.pages]]',
        'id = "tainted_frame"',
        'title = "Tainted Frame"',
        'icon = "eye"',
        'mode = "frame"',
        'frame_entry = "ui/dist/page.mjs"',
        'slash = "taintedframe"',
        '',
      ].join('\n'));
      writeFileSync(join(r3bDir, 'ui/dist/page.mjs'), 'window.__oopTainted = true;\n');

      return [
        '[plugins]',
        `paths = [${[notesDir, modOnlyDir, ungrantedDir, r3bDir].map((p) => JSON.stringify(p)).join(', ')}]`,
        '',
        '[plugins.oop_notes]',
        'enabled = true',
        'allow = ["widgets"]',
        '',
        '[plugins.oop_mod_only]',
        'enabled = true',
        'allow = ["widgets"]',
        '',
        '[plugins.oop_ungranted]',
        'enabled = true',
        '',
        '[plugins.repo_tainted]',
        'enabled = true',
        'allow = ["widgets"]',
        '',
      ].join('\n');
    };

    await withServer({ hotReload: true, setup: setupOop }, async (srv) => {
      // Stage OOP assets into StaticUiHost ui_dir and verify server-side G1 rejection (403)
      // for mode='module', self-asserted ring1a/first-party, and Ring 3b mode='frame' pages.
      const notesDir = join(srv.tmpDir, 'ext', 'oop_notes');
      const notesFiles: Record<string, string> = {
        'ui/dist/index.js': readFileSync(join(notesDir, 'ui/dist/index.js'), 'utf8'),
        'ui/dist/dep.js': readFileSync(join(notesDir, 'ui/dist/dep.js'), 'utf8'),
        'ui/dist/atlas_dep.mjs': readFileSync(join(notesDir, 'ui/dist/atlas_dep.mjs'), 'utf8'),
        'ui/dist/notes.js': readFileSync(join(notesDir, 'ui/dist/notes.js'), 'utf8'),
        'ui/dist/atlas.mjs': readFileSync(join(notesDir, 'ui/dist/atlas.mjs'), 'utf8'),
      };
      const notesSha16 = computeAssetTreeSha16(Object.entries(notesFiles));
      stageUiDirAssets(srv.uiDir, `plugin-assets/oop_notes/${notesSha16}`, notesFiles);
      const ungrantedDir = join(srv.tmpDir, 'ext', 'oop_ungranted');
      stageUiDirAssets(srv.uiDir, `plugin-assets/oop_ungranted/${ungrantedSha16}`, {
        'ui/dist/index.js': readFileSync(join(ungrantedDir, 'ui/dist/index.js'), 'utf8'),
        'ui/dist/secret.mjs': readFileSync(join(ungrantedDir, 'ui/dist/secret.mjs'), 'utf8'),
      });
      const r3bSha16 = '3b3b3b3b3b3b3b3b';
      stageUiDirAssets(srv.uiDir, `plugin-assets/repo_tainted/${r3bSha16}`, {
        'ui/dist/page.mjs': readFileSync(join(srv.tmpDir, 'workspace', '.impromptu', 'plugins', 'repo_tainted', 'ui/dist/page.mjs'), 'utf8'),
      });
      for (const bad of [
        { name: 'oop_notes', sha16: notesSha16, trust: 'sandboxed', ring: 'ring2', pages: [{ id: 'notes_mod', mode: 'module', widget: 'oop_notes.mod' }] },
        { name: 'oop_mod_only', sha16: '1a1a1a1a1a1a1a1a', trust: 'first-party', ring: 'ring1a', pages: [{ id: 'rogue_mod', mode: 'module', widget: 'oop_mod_only.main' }] },
        { name: 'repo_tainted', sha16: r3bSha16, trust: 'sandboxed', ring: 'ring3b', tainted: true, pages: [{ id: 'tainted_frame', mode: 'frame', frameUrl: `/plugin-assets/repo_tainted/${r3bSha16}/ui/dist/page.mjs` }] },
      ]) {
        srv.setExtraPlugins([bad]);
        const rej = await fetch(`${srv.baseUrl}/api/mvp/plugins`);
        assert.equal(rej.status, 403, `StaticUiHost must reject invalid G1 entry ${bad.name}`);
      }
      srv.setExtraPlugins([
        {
          name: 'oop_notes',
          sha16: notesSha16,
          trust: 'sandboxed',
          ring: 'ring2',
          capabilities: ['widgets'],
          blocks: [],
          pages: [
            {
              id: 'notes',
              title: 'Notes',
              description: 'Open sandboxed OOP Notes page.',
              icon: 'file',
              ariaLabel: 'Notes',
              nav: 'primary',
              navOrder: 25,
              defaultPriority: 500,
              mode: 'frame',
              layout: 'pane',
              frameUrl: `/plugin-assets/oop_notes/${notesSha16}/ui/dist/notes.js`,
              params: ['tab', 'focus', 'q'],
              filterParams: [],
              keepInactiveFilters: false,
              unwindParams: ['focus'],
              slash: 'notes',
              slashArgParam: 'tab',
              omnibox: true,
              focus: true,
              search: { enabled: true, label: 'Notes', placeholder: 'Search notes\u2026', icon: 'file' },
            },
            {
              id: 'atlas',
              title: 'Atlas',
              description: 'Open sandboxed OOP Atlas ESM page.',
              icon: 'target',
              ariaLabel: 'Atlas',
              nav: 'primary',
              navOrder: 45,
              defaultPriority: 500,
              mode: 'frame',
              layout: 'pane',
              frameUrl: `/plugin-assets/oop_notes/${notesSha16}/ui/dist/atlas.mjs`,
              params: ['scope', 'q'],
              filterParams: [],
              keepInactiveFilters: false,
              unwindParams: ['scope'],
              slash: 'atlas',
              slashArgParam: 'scope',
              omnibox: true,
              focus: true,
              search: { enabled: true, label: 'Atlas', placeholder: 'Search atlas\u2026', icon: 'target' },
            },
          ],
        },
        {
          name: 'repo_tainted',
          sha16: r3bSha16,
          trust: 'sandboxed',
          ring: 'ring3b',
          tainted: true,
          blocks: [],
          pages: [],
        },
      ]);

      // Server-side G1 check on /api/mvp/plugins and POST /api/frame for ungranted plugin.
      const mvp = await srv.apiJson('GET', '/api/mvp/plugins') as unknown as MvpManifestJson;
      const oopEntry = mvp.enabled.find((e) => e.name === 'oop_notes');
      assert.ok(oopEntry, 'oop_notes present in /api/mvp/plugins');
      assert.equal(oopEntry.trust, 'sandboxed');
      assert.equal(oopEntry.ring, 'ring2');
      assert.equal(oopEntry.entryUrl, undefined, 'oop_notes must not expose main-frame entryUrl');
      assert.deepEqual((oopEntry.pages ?? []).map((p) => p.id), ['notes', 'atlas']);
      for (const denied of ['oop_mod_only', 'oop_ungranted', 'repo_tainted']) {
        const hit = mvp.enabled.find((e) => e.name === denied);
        assert.equal(hit?.pages?.length ?? 0, 0, `${denied} must expose 0 pages`);
      }
      const deniedMint = await fetch(`${srv.baseUrl}/api/frame`, {
        method: 'POST',
        headers: {
          Origin: srv.baseUrl,
          'Content-Type': 'application/json',
          'Sec-Fetch-Site': 'same-origin',
        },
        body: JSON.stringify({ srcUrl: `/plugin-assets/oop_ungranted/${ungrantedSha16}/ui/dist/secret.mjs` }),
      });
      assert.ok(deniedMint.status === 403 || deniedMint.status === 404, `ungranted frame mint status ${deniedMint.status}`);

      await setVp(1440, 900, false);
      clearTelemetry();
      await navigateAndSettle(`${srv.baseUrl}/`, {
        extraReady: `wb.widgets.has('swarm.feed') && wb.inspect().pages.includes('notes') && wb.inspect().pages.includes('atlas')`,
      });

      const snap = await inspectSurface();
      // New nav="primary" defaults (notes=25, atlas=45) insert in nav_order after
      // the preceding default-pinned page (brief=21), ahead of user-pinned nav="none" pages.
      const expectedNav = ['chat', 'brief', 'notes', 'atlas', 'tasks', 'agents', 'quota', 'settings'];
      assert.deepEqual(snap.navSlots, expectedNav, 'OOP pages inserted at declared nav_order (25 and 45, lexical tie-break)');
      assert.equal(snap.navIcons['notes'], 'file');
      assert.equal(snap.navIcons['atlas'], 'target');
      for (const pid of ['notes', 'atlas']) {
        assert.ok(snap.viewCommands.includes(`workbench.view.${pid}`));
        assert.ok(snap.slashItems.some((i) => i.id === `slash:${pid}`));
        assert.ok(snap.focusTargets.includes(pid));
        assert.ok(snap.layoutItems.some((i) => i.id === `layout:oop_notes:${pid}`));
        assert.ok(snap.goItems.some((i) => i.id === `go:view:${pid}`));
      }
      // G1 omitted pages: notes_mod (inside granted plugin), rogue_mod, secret_frame, secret_mod, tainted_frame.
      assert.ok(!snap.pages.includes('notes_mod'));
      assert.ok(!snap.navSlots.includes('notes_mod'));
      assert.ok(!snap.commandIds.includes('workbench.view.notes_mod'));
      assert.ok(!snap.slashItems.some((i) => i.id === 'slash:notesmod'));
      assertPluginAbsent(snap, { plugin: 'oop_mod_only', pages: ['rogue_mod'], slashes: ['roguemod'] }, 'g1-mod-only');
      assertPluginAbsent(snap, { plugin: 'oop_ungranted', pages: ['secret_frame', 'secret_mod'], slashes: ['secretframe', 'secretmod'] }, 'g1-ungranted');
      assertPluginAbsent(snap, { plugin: 'repo_tainted', pages: ['tainted_frame'], slashes: ['taintedframe'] }, 'g1-ring3b');
      assert.equal(
        requests.filter((r) => /^\/plugin-assets\/(?:oop_|repo_tainted)/.test(r.pathname)).length,
        0,
        'zero OOP asset fetches before activating a frame page',
      );

      // Offline cold mount of atlas (.mjs) -> <imp-state-card kind="offline"> with 0 POST /api/frame.
      const beforeOffIdx = requests.length;
      await setOffline(true);
      try {
        await ev(`
          window.dispatchEvent(new Event('offline'));
          window.__impWorkbench.navigateView('atlas');
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const offCard = await ev<{ readonly kind: string; readonly hasFrame: boolean; readonly text: string }>(`
          const host = document.querySelector('[data-wb-view="atlas"]');
          const card = host?.querySelector('imp-state-card');
          return {
            kind: card?.getAttribute('kind') || '',
            hasFrame: Boolean(host?.querySelector('imp-frame')),
            text: (card?.textContent || '').replace(/\\s+/g, ' ').trim(),
          };
        `);
        assert.equal(offCard.kind, 'offline');
        assert.equal(offCard.hasFrame, false);
        assert.match(offCard.text, /Atlas unavailable offline/i);
        assert.equal(
          requests.slice(beforeOffIdx).filter((r) => r.method === 'POST' && r.pathname === '/api/frame').length,
          0,
          'offline OOP frame page must issue 0 POST /api/frame requests',
        );
      } finally {
        await setOffline(false);
        await ev(`window.dispatchEvent(new Event('online'));`);
      }

      // Reconnecting online mounts atlas.mjs cleanly via <imp-frame>.
      await waitFor(
        `document.querySelector('[data-wb-view="atlas"] imp-frame')?.dataset.state === 'ready'`,
        'atlas.mjs <imp-frame> ready after reconnect',
      );
      const readFrameInfo = async (pageId: string, expectedParamKey?: string, expectedParamVal?: string) => ev<{
        readonly sandbox: string;
        readonly origin: string;
        readonly impHostType: string;
        readonly modulePath: string;
        readonly resourcePaths: readonly string[];
        readonly depTag: string;
        readonly paramsLog: readonly Record<string, unknown>[];
      }>(`
        const frame = document.querySelector('[data-wb-view="${pageId}"] imp-frame');
        const iframe = frame.querySelector('iframe');
        let val = null;
        for (let i = 0; i < 60; i++) {
          const r = await frame.callTool('inspect_page', {});
          if (!r.ok) throw new Error('inspect_page failed: ' + JSON.stringify(r));
          val = r.value;
          const wantKey = ${JSON.stringify(expectedParamKey ?? '')};
          const wantVal = ${JSON.stringify(expectedParamVal ?? '')};
          const matched = wantKey
            ? val.paramsLog.some((p) => p[wantKey] === wantVal)
            : val.paramsLog.length >= 1;
          if (matched) break;
          await new Promise((res) => setTimeout(res, 25));
        }
        return { sandbox: iframe?.getAttribute('sandbox') || '', ...val };
      `);
      const atlasInfo = await readFrameInfo('atlas', 'view', 'atlas');
      assert.equal(atlasInfo.sandbox, 'allow-scripts');
      assert.equal(atlasInfo.origin, 'null');
      assert.equal(atlasInfo.impHostType, 'undefined');
      assert.equal(atlasInfo.depTag, 'atlas-mjs-dep-ok');
      assert.match(atlasInfo.modulePath, /^\/plugin-assets\/oop_notes\/[0-9a-f]{16}\/[0-9a-f]{32}\/ui\/dist\/atlas\.mjs$/);
      const atlasCapBase = atlasInfo.modulePath.replace(/atlas\.mjs$/, '');
      assert.ok(
        atlasInfo.resourcePaths.includes(`${atlasCapBase}atlas_dep.mjs`),
        `expected atlas_dep.mjs under ${atlasCapBase}: ${JSON.stringify(atlasInfo.resourcePaths)}`,
      );
      const atlasSnap = await inspectSurface();
      assert.equal(atlasSnap.search, '?view=atlas');
      assert.match(atlasSnap.breadcrumb, /Atlas/);
      assert.equal(atlasSnap.searchView, 'atlas');
      assert.equal(atlasSnap.searchAriaLabel, 'Search Atlas');
      assert.equal(atlasSnap.searchPlaceholder, 'Search atlas\u2026');

      // Navigate to notes (.js) via /notes pinned slash command, verify <imp-frame>, params, breadcrumb, search, and Back unwind.
      await submitOmniboxSlash('/notes pinned');
      await waitFor(
        `window.__impWorkbench.view.peek() === 'notes' && document.querySelector('[data-wb-view="notes"] imp-frame')?.dataset.state === 'ready'`,
        'notes.js <imp-frame> ready via /notes pinned',
      );
      const notesInfo = await readFrameInfo('notes', 'tab', 'pinned');
      assert.equal(notesInfo.sandbox, 'allow-scripts');
      assert.equal(notesInfo.origin, 'null');
      assert.equal(notesInfo.impHostType, 'undefined');
      assert.equal(notesInfo.depTag, 'notes-js-dep-ok');
      assert.match(notesInfo.modulePath, /^\/plugin-assets\/oop_notes\/[0-9a-f]{16}\/[0-9a-f]{32}\/ui\/dist\/notes\.js$/);
      const notesCapBase = notesInfo.modulePath.replace(/notes\.js$/, '');
      assert.ok(
        notesInfo.resourcePaths.includes(`${notesCapBase}dep.js`),
        `expected dep.js under ${notesCapBase}: ${JSON.stringify(notesInfo.resourcePaths)}`,
      );
      assert.ok(notesInfo.paramsLog.some((p) => p['tab'] === 'pinned'), `expected tab=pinned in ${JSON.stringify(notesInfo.paramsLog)}`);

      const notesSnap = await inspectSurface();
      assert.match(notesSnap.breadcrumb, /Notes/);
      assert.equal(notesSnap.searchView, 'notes');
      assert.equal(notesSnap.searchAriaLabel, 'Search Notes');
      assert.equal(notesSnap.searchPlaceholder, 'Search notes\u2026');

      // Back button unwinds focus param, then returns to atlas.
      const backTrace = await ev<{ readonly canBack: boolean; readonly afterFirst: { readonly view: string; readonly focus: string }; readonly afterSecond: string }>(`
        const wb = window.__impWorkbench;
        wb.setParams({ focus: 'n1' }, { history: 'push' });
        await new Promise((r) => requestAnimationFrame(r));
        const canBack = wb.canGoBack.peek();
        document.getElementById('imp-wb-btn-back').click();
        await new Promise((r) => requestAnimationFrame(r));
        const afterFirst = { view: wb.view.peek(), focus: wb.params.peek().focus || '' };
        document.getElementById('imp-wb-btn-back').click();
        await new Promise((r) => requestAnimationFrame(r));
        return { canBack, afterFirst, afterSecond: wb.view.peek() };
      `);
      assert.deepEqual(backTrace, { canBack: true, afterFirst: { view: 'notes', focus: '' }, afterSecond: 'atlas' });

      // /focus and layout.switch_view include OOP pages in declared order.
      await ev(`await window.__impWorkbench.dispatcher.dispatch('workbench.focus.set', { target: 'notes' });`);
      assert.equal(await ev<string>('return window.__impWorkbench.view.peek();'), 'notes');
      await probeSwitchViewSlots(expectedNav, 'oop');

      // Cold deep-link to /?view=notes&tab=pinned mounts cleanly, and zero main-frame OOP JS executed.
      await navigateAndSettle(`${srv.baseUrl}/?view=notes&tab=pinned`, {
        extraReady: `document.querySelector('[data-wb-view="notes"] imp-frame')?.dataset.state === 'ready'`,
      });
      const mainFrameCheck = await ev<{ readonly leakedGlobals: boolean; readonly leakedTags: number; readonly leakedResources: readonly string[] }>(`
        const leakedGlobals = Boolean(
          window.__oopNotesMainFrame || window.__oopRogueMod || window.__oopUngranted || window.__oopTainted,
        );
        const leakedTags = document.querySelectorAll(
          'script[src*="/plugin-assets/oop_"], script[src*="/plugin-assets/repo_tainted/"], link[href*="/plugin-assets/oop_"], link[href*="/plugin-assets/repo_tainted/"]',
        ).length;
        const leakedResources = performance.getEntriesByType('resource')
          .map((e) => new URL(e.name, location.href).pathname)
          .filter((p) => /^\\/plugin-assets\\/(?:oop_|repo_tainted)/.test(p));
        return { leakedGlobals, leakedTags, leakedResources };
      `);
      assert.deepEqual(mainFrameCheck, { leakedGlobals: false, leakedTags: 0, leakedResources: [] });
      const frameMints = requests.filter((r) => r.method === 'POST' && r.pathname === '/api/frame');
      assert.ok(frameMints.length >= 3, `expected >= 3 POST /api/frame mints (atlas, notes, deep-link), got ${frameMints.length}`);
      // Opaque-origin sandboxed iframes load inside an isolated OOPIF target; any OOP asset
      // visible on the page session must remain strictly cap-scoped (zero uncapped fetches).
      const oopReqs = requests.filter((r) => /^\/plugin-assets\/(?:oop_|repo_tainted)/.test(r.pathname));
      assert.ok(
        oopReqs.every((r) => /^\/plugin-assets\/oop_notes\/[0-9a-f]{16}\/[0-9a-f]{32}\/ui\/dist\/(?:notes\.js|dep\.js|atlas\.mjs|atlas_dep\.mjs)$/.test(r.pathname)),
        `unexpected OOP asset fetch: ${JSON.stringify(oopReqs)}`,
      );

      // Client-side G1 defense: forged non-1P mode = "module" page in /api/mvp/plugins is dropped with 0 fetches.
      const beforeForgeIdx = requests.length;
      const forgedPresent = await ev<boolean>(`
        const wb = window.__impWorkbench;
        const origFetch = window.fetch.bind(window);
        const sha = '0123456789abcdef';
        window.fetch = async (input, init) => {
          const u = typeof input === 'string' ? input : (input instanceof URL ? input.href : input.url);
          if (u.endsWith('/api/mvp/plugins')) {
            const real = await origFetch(input, init);
            const json = await real.json();
            json.enabled = [...json.enabled, {
              name: 'forged_oop',
              sha16: sha,
              trust: 'sandboxed',
              ring: 'ring2',
              entryUrl: '/plugin-assets/forged_oop/' + sha + '/ui/dist/index.js',
              pages: [{ id: 'forged_pg', title: 'Forged', icon: 'code', mode: 'module', widget: 'forged_oop.main', slash: 'forgedpg' }],
            }];
            return new Response(JSON.stringify(json), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return origFetch(input, init);
        };
        try {
          await wb.refreshPluginManifest();
          return wb.inspect().pages.includes('forged_pg');
        } finally {
          window.fetch = origFetch;
        }
      `);
      assert.equal(forgedPresent, false, 'forged non-1P mode=module page must be dropped');
      assert.equal(
        requests.slice(beforeForgeIdx).filter((r) => r.pathname.startsWith('/plugin-assets/forged_oop/')).length,
        0,
      );

      // Disable oop_notes while on /?view=notes&tab=pinned -> clean removal + redirect to chat.
      await patchSetting(srv, 'plugins.oop_notes.enabled', false);
      await ev('await window.__impWorkbench.refreshPluginManifest();');
      await waitFor(
        `!window.__impWorkbench.inspect().pages.includes('notes') && !window.__impWorkbench.inspect().pages.includes('atlas')`,
        'oop_notes pages removed on disable',
      );
      await settleNavSlots(['chat', 'brief', 'tasks', 'agents', 'quota', 'settings']);
      const afterDisable = await inspectSurface();
      assert.equal(afterDisable.view, 'chat');
      assert.equal(afterDisable.search, '');
      assert.deepEqual(afterDisable.navSlots, ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings'], 'afterDisable nav slots');
      assertPluginAbsent(afterDisable, {
        plugin: 'oop_notes',
        pages: ['notes', 'atlas', 'notes_mod'],
        slashes: ['notes', 'atlas', 'notesmod'],
      }, 'oop-notes-disabled', { checkInline: false });
      const leftoverFrames = await ev<{ readonly frames: number; readonly tools: number }>(`
        return {
          frames: document.querySelectorAll('#views imp-frame').length,
          tools: window.__impWorkbench.webmcp.refresh().filter((t) => t.annotations.source === 'frame').length,
        };
      `);
      assert.deepEqual(leftoverFrames, { frames: 0, tools: 0 });

      // First-party/custom registerPage module page mount, params, search, Escape unwind, and AbortSignal + disposer teardown.
      const customRes = await ev<{
        readonly navOrder: readonly string[];
        readonly icon: string;
        readonly hasCmd: boolean;
        readonly mountedText: string;
        readonly updatedTab: string;
        readonly searchView: string;
        readonly searchPlaceholder: string;
        readonly escapeUnwound: boolean;
        readonly mountCount: number;
        readonly cleanupCount: number;
        readonly signalAborted: boolean;
        readonly afterView: string;
        readonly afterSearch: string;
        readonly canGoBackAfter: boolean;
        readonly disposerRemoved: boolean;
      }>(`
        const wb = window.__impWorkbench;
        const { effect } = await import('@imp/core/reactive.js');
        const ac = new AbortController();
        let mountCount = 0;
        let cleanupCount = 0;
        let signalAborted = false;
        let lastTab = '';
        wb.registerPage({
          id: 'scratch',
          plugin: 'custom_mod',
          title: 'Scratch',
          description: 'Custom runtime module page.',
          icon: 'code',
          nav: 'primary',
          navOrder: 32,
          mode: 'module',
          layout: 'pane',
          widget: 'custom_mod.pad',
          params: ['tab', 'focus', 'q'],
          unwindParams: ['focus'],
          slash: 'scratch',
          slashArgParam: 'tab',
          omnibox: true,
          focus: true,
          search: { enabled: true, label: 'Scratch', placeholder: 'Search scratch\u2026', icon: 'code' },
        }, ac.signal);
        const disposePlugin = wb.registerPlugin({
          plugin: 'custom_mod',
          widgets: {
            'custom_mod.pad'(host, ctx) {
              mountCount += 1;
              const el = document.createElement('div');
              el.dataset.testScratch = '1';
              el.textContent = 'Scratch pad ready';
              host.appendChild(el);
              const stopParams = effect(() => { lastTab = ctx.params.value.tab || ''; });
              ctx.signal.addEventListener('abort', () => { signalAborted = true; }, { once: true });
              return () => {
                cleanupCount += 1;
                stopParams();
                el.remove();
              };
            },
          },
        });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const navBtns = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')];
        const navOrder = navBtns.map((b) => b.dataset.slotId || '');
        const icon = navBtns.find((b) => b.dataset.slotId === 'scratch')?.dataset.icon || '';
        const hasCmd = Boolean(wb.dispatcher.resolveCommand('workbench.view.scratch'));
        await wb.dispatcher.dispatch('workbench.view.scratch', { tab: 'alpha' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const mountedText = document.querySelector('[data-wb-view="scratch"] [data-test-scratch="1"]')?.textContent || '';
        wb.setParams({ tab: 'beta' }, { history: 'replace' });
        await new Promise((r) => requestAnimationFrame(r));
        const updatedTab = lastTab;
        wb.setParams({ focus: 'item-1' }, { history: 'push' });
        await new Promise((r) => requestAnimationFrame(r));
        const box = wb.omnibox.element;
        const inp = box.querySelector('[data-part="input"], textarea, input');
        inp.focus();
        inp.value = '?';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 40));
        const searchView = box.dataset.searchView || '';
        const searchPlaceholder = box.placeholder || '';
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.blur();
        await new Promise((r) => setTimeout(r, 20));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const escapeUnwound = wb.view.peek() === 'scratch' && !wb.params.peek().focus;
        ac.abort();
        disposePlugin();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const afterView = wb.view.peek();
        const afterSearch = location.search;
        const canGoBackAfter = wb.canGoBack.peek();
        const disposeSecond = wb.registerPage({
          id: 'scratch2',
          plugin: 'custom_mod',
          title: 'Scratch 2',
          icon: 'eye',
          nav: 'none',
          mode: 'module',
          layout: 'pane',
          widget: 'custom_mod.two',
        });
        const hadSecond = wb.inspect().pages.includes('scratch2');
        disposeSecond();
        disposeSecond();
        return {
          navOrder,
          icon,
          hasCmd,
          mountedText,
          updatedTab,
          searchView,
          searchPlaceholder,
          escapeUnwound,
          mountCount,
          cleanupCount,
          signalAborted,
          afterView,
          afterSearch,
          canGoBackAfter,
          disposerRemoved: hadSecond && !wb.inspect().pages.includes('scratch2'),
        };
      `);
      // Under task-7492, defaults (nav !== 'none') are [chat, brief, settings], so findDefaultInsertIndex
      // inserts a newly registered nav:'primary' page (navOrder 32) right after its preceding default (brief).
      assert.deepEqual(customRes.navOrder, ['chat', 'brief', 'scratch', 'tasks', 'agents', 'quota', 'settings']);
      assert.equal(customRes.icon, 'code');
      assert.equal(customRes.hasCmd, true);
      assert.equal(customRes.mountedText, 'Scratch pad ready');
      assert.equal(customRes.updatedTab, 'beta');
      assert.equal(customRes.searchView, 'scratch');
      assert.equal(customRes.searchPlaceholder, 'Search scratch\u2026');
      assert.equal(customRes.escapeUnwound, true);
      assert.equal(customRes.mountCount, 1);
      assert.equal(customRes.cleanupCount, 1);
      assert.equal(customRes.signalAborted, true);
      assert.equal(customRes.afterView, 'chat');
      assert.equal(customRes.afterSearch, '');
      assert.equal(customRes.canGoBackAfter, false);
      assert.equal(customRes.disposerRemoved, true);
      const afterCustom = await inspectSurface();
      assertPluginAbsent(afterCustom, { plugin: 'custom_mod', pages: ['scratch', 'scratch2'], slashes: ['scratch'] }, 'custom-mod-teardown');

      assertNoErrors('oop-and-registerPage');
    });
  });
});
