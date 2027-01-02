// Real-server headless Chrome CDP suite for packages/computer/ui (CU-5, specs/computer-use.md):
// - Cold `/` 0 computer asset/API requests, nav = "none", 5 plugin-owned [[ui.shortcuts]].
// - All 5 states (loading, error + retry, empty, ready, offline + rollback).
// - Live browser/desktop/host watch, PNG frame via FrameAssetCap, cursor & last-action overlay,
//   backend/scope/taint badges, 0 ms Pause/Take over + error/409/offline rollback,
//   interactive pointer/scroll/key forwarding with zero keystroke leak (DOM, action log,
//   server logs, Store DB/WAL, error responses), Resume with focused password un-echoed,
//   symmetric inspector drawer open/close, host physical-HID handoff, and host-sealed
//   <imp-confirm-gate> Stop + safety_decision Approve/Deny + WebMCP exclusion.
// - 1440x900, 443x862, 375x812 (LTR & RTL): 0px overflow, density & >= 44x44px coarse hit targets.
// - Live shortcut rebind in Settings -> Keyboard Shortcuts + Mod+Period escape chord.
// - Sign-out frame wipe (<= 100 ms) + live cap revocation (404), and disabled-plugin omission.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { type Server, createConnection, createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { deflateSync } from 'node:zlib';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  buildFirstPartyPluginSpec,
  composeMvpPlugins,
  createSettingsContractBridge,
  type PluginOverlayProxy,
  readJsonBody,
  readMvpPlugins,
  rmDirAsync,
  sendJson,
  type SettingsContractBridge,
  type ShortcutDeclLike,
  stageUiDirAssets,
  startPluginOverlayProxy,
  stopProcAndWait,
  stripStaticShellMeta,
  writeUiDirMvpPlugins,
} from '../../../../clients/web/tests/static_plugin_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CU_DIR = resolve(REPO_ROOT, 'packages/computer');
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';

function findImpBin(): string | null {
  const td = process.env['CARGO_TARGET_DIR']?.trim();
  const cands = [
    process.env['IMP_BIN'],
    td ? resolve(td, 'debug/imp') : undefined,
    td ? resolve(td, 'release/imp') : undefined,
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  return cands.find((p): p is string => Boolean(p && existsSync(p))) ?? null;
}

const IMP_BIN = findImpBin();
const SKIP = !CHROME && !REQUIRE
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : !IMP_BIN && !REQUIRE
    ? 'IMP_BIN unavailable (set IMP_BIN or CARGO_TARGET_DIR; set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

function fnv1a64Hex(input: string): string {
  let h = 0xcbf29ce484222325n;
  for (const b of Buffer.from(input, 'utf8')) {
    h ^= BigInt(b);
    h = (h * 0x100000001b3n) & 0xffffffffffffffffn;
  }
  return h.toString(16).padStart(16, '0');
}

function crc32(buf: Buffer): number {
  let c = 0xffffffff;
  for (const b of buf) {
    c ^= b;
    for (let i = 0; i < 8; i++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Buffer): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([len, body, crc]);
}

function makePngB64(w: number, h: number, rgb: readonly [number, number, number]): string {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  const row = Buffer.alloc(1 + w * 3);
  for (let x = 0; x < w; x++) {
    row[1 + x * 3] = rgb[0];
    row[2 + x * 3] = rgb[1];
    row[3 + x * 3] = rgb[2];
  }
  const raw = Buffer.concat(Array.from({ length: h }, () => row));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', deflateSync(raw)),
    pngChunk('IEND', Buffer.alloc(0)),
  ]).toString('base64');
}

const FRAME_PNG_B64 = makePngB64(320, 200, [42, 96, 148]);

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface FakeSession {
  readonly sid: string;
  readonly backend: 'browser' | 'desktop' | 'host';
  state: 'active' | 'paused' | 'paused_by_user' | 'takeover' | 'closed';
  frameSeq: number;
  inputs: Array<Record<string, unknown>>;
  controls: string[];
  failNextInput: boolean;
  close(): Promise<void>;
}

async function startFakeSession(
  rvRoot: string,
  storeTarget: string,
  opts: {
    sid: string;
    backend: 'browser' | 'desktop' | 'host';
    mode?: string;
    tainted?: boolean;
    url?: string;
    title?: string;
    hostScope?: string;
    allowedApps?: string[];
    openedAtMs: number;
  },
): Promise<FakeSession> {
  mkdirSync(rvRoot, { recursive: true, mode: 0o700 });
  chmodSync(rvRoot, 0o700);
  const canonRoot = realpathSync(rvRoot);
  const dir = join(canonRoot, opts.sid);
  mkdirSync(dir, { mode: 0o700 });
  chmodSync(dir, 0o700);
  const sockPath = join(dir, 'ctl.sock');
  const token = 'c0ffee01'.repeat(8);
  writeFileSync(join(dir, 'ctl.token'), token, { mode: 0o600 });
  chmodSync(join(dir, 'ctl.token'), 0o600);

  const actionLog = [
    { seq: 1, ts_ms: 1000, kind: 'navigate', summary: opts.url || opts.title || 'open', ok: true },
    { seq: 2, ts_ms: 1100, kind: 'click', summary: '@e1 Sign in', cursor_norm: { x: 250, y: 400 }, ok: true },
  ];
  let cursor = { x: 600, y: 300 };
  let closed = false;
  const writeLease = (st: string): void => {
    if (closed) return;
    writeFileSync(join(dir, 'lease.json'), JSON.stringify({
      session_id: opts.sid,
      store_target: storeTarget,
      owner_pid: process.pid,
      agent_id: 'agent-1',
      principal: 'agent:worker',
      backend: opts.backend,
      state: st,
      opened_at_ms: opts.openedAtMs,
      socket_path: sockPath,
    }), { mode: 0o600 });
    chmodSync(join(dir, 'lease.json'), 0o600);
  };

  let server: Server;
  const sess: FakeSession = {
    sid: opts.sid,
    backend: opts.backend,
    state: 'active',
    frameSeq: 0,
    inputs: [],
    controls: [],
    failNextInput: false,
    async close() {
      if (closed) return;
      closed = true;
      await new Promise<void>((r) => server.close(() => r()));
      await rmDirAsync(dir);
    },
  };

  const summary = () => ({
    session_id: opts.sid,
    backend: opts.backend,
    mode: opts.mode ?? 'isolated',
    state: sess.state,
    tainted: opts.tainted ?? true,
    frame_count: 2,
    cursor_norm: cursor,
    target: { url: opts.url ?? '', title: opts.title ?? '', untrusted: opts.tainted ?? true },
    ...(opts.hostScope ? { host_scope: opts.hostScope } : {}),
    ...(opts.allowedApps ? { allowed_apps: opts.allowedApps } : {}),
    action_log: actionLog,
    idle_secs: 0,
  });

  server = createServer((sock) => {
    let buf = '';
    sock.on('data', (chunk) => {
      buf += chunk.toString('utf8');
      const nl = buf.indexOf('\n');
      if (nl < 0) return;
      const line = buf.slice(0, nl);
      buf = buf.slice(nl + 1);
      let resp: Record<string, unknown>;
      let shouldClose = false;
      try {
        const req = JSON.parse(line) as { token?: string; method?: string; params?: Record<string, unknown> };
        const p = req.params ?? {};
        if (req.token !== token) {
          resp = { ok: false, code: 'E_UNAUTHORIZED', error: 'bad token' };
        } else if (req.method === 'computer/sessions') {
          resp = { ok: true, result: summary() };
        } else if (req.method === 'computer/frame') {
          sess.frameSeq += 1;
          resp = {
            ok: true,
            result: {
              session_id: opts.sid, frame_seq: sess.frameSeq, mime_type: 'image/png',
              width: 320, height: 200, state: sess.state, backend: opts.backend,
              tainted: opts.tainted ?? true, cursor_norm: cursor, data_base64: FRAME_PNG_B64,
            },
          };
        } else if (req.method === 'computer/a11y') {
          resp = {
            ok: true,
            result: {
              session_id: opts.sid, available: true, node_count: 2, truncated: false,
              tree_text: '@e1 button "Sign in"\n@e2 textbox "Password" value=[redacted] [sensitive:credential,focused]',
              action_log: actionLog,
            },
          };
        } else if (req.method === 'computer/control') {
          const act = String(p['action'] ?? '');
          sess.controls.push(act);
          if (act === 'pause') sess.state = 'paused';
          else if (act === 'takeover') sess.state = 'takeover';
          else if (act === 'resume') sess.state = 'active';
          else if (act === 'close' || act === 'revoke') { sess.state = 'closed'; shouldClose = true; }
          writeLease(sess.state);
          resp = { ok: true, result: summary() };
        } else if (req.method === 'computer/takeover_input') {
          if (opts.backend === 'host') {
            resp = { ok: false, code: 'E_HOST_DIRECT', error: 'host direct' };
          } else if (sess.state !== 'takeover') {
            resp = { ok: false, code: 'E_TAKEOVER_REQUIRED', error: 'takeover required' };
          } else if (sess.failNextInput) {
            sess.failNextInput = false;
            resp = { ok: false, code: 'E_FAILED', error: `should-be-scrubbed:${JSON.stringify(p)}` };
          } else {
            sess.inputs.push(p);
            if (typeof p['x'] === 'number' && typeof p['y'] === 'number') cursor = { x: p['x'], y: p['y'] };
            resp = { ok: true, result: { ok: true, session_id: opts.sid, cursor_norm: cursor } };
          }
        } else {
          resp = { ok: false, code: 'E_METHOD_NOT_FOUND', error: 'unknown' };
        }
      } catch {
        resp = { ok: false, code: 'E_BAD_REQUEST', error: 'bad json' };
      }
      sock.end(`${JSON.stringify(resp)}\n`, () => {
        if (shouldClose) void sess.close();
      });
    });
  });

  await new Promise<void>((res, rej) => {
    server.once('error', rej);
    server.listen(sockPath, () => res());
  });
  chmodSync(sockPath, 0o600);
  writeLease('active');
  return sess;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>, sessionId?: string): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>, sessionId?: string) => void): () => void;
  close(): void;
}

type FrameTarget = { readonly contextId?: number; readonly sessionId?: string };

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Set<(p: Record<string, unknown>, sid?: string) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; sessionId?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) {
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {}, m.sessionId);
    }
  });
  return {
    send: (method, params = {}, sessionId) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    }),
    on: (method, fn) => {
      let s = subs.get(method);
      if (!s) { s = new Set(); subs.set(method, s); }
      s.add(fn);
      return () => { s?.delete(fn); };
    },
    close: () => ws.close(),
  };
}

describe('packages/computer/ui live watch & takeover CDP suite (CU-5)', { skip: SKIP }, () => {
  let srvTmp = '';
  let rtDir = '';
  let chrTmp = '';
  let storePath = '';
  let storeTarget = '';
  let rvRoot = '';
  let cfgPath = '';
  let baseUrl = '';
  let srvLog = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp;
  const sessions: FakeSession[] = [];
  const netUrls: string[] = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const badHttp: Array<{ url: string; status: number }> = [];
  const frameCtxs = new Map<string, number>();
  const iframeSessions = new Map<string, string>();
  let allowCuErrors = false;
  let proxy: PluginOverlayProxy | null = null;
  let bridge: SettingsContractBridge | null = null;

  const ev = async <T = unknown>(body: string, target?: FrameTarget): Promise<T> => {
    const r = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
      ...(target?.contextId !== undefined ? { contextId: target.contextId } : {}),
    }, target?.sessionId);
    if (r['exceptionDetails']) {
      const d = r['exceptionDetails'] as { text?: string; exception?: { description?: string } };
      throw new Error(d.exception?.description ?? d.text ?? 'eval error');
    }
    return (r['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 10_000, contextId?: FrameTarget): Promise<void> => {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      try {
        if (await ev<boolean>(`return Boolean(${expr});`, contextId)) return;
      } catch { /* frame navigating */ }
      await sleep(40);
    }
    const fDiag = contextId ? await ev<unknown>(`
      const r = document.querySelector('.cu-root');
      const tb = document.querySelector('[data-action="takeover"]');
      const rb = document.querySelector('[data-action="resume"]');
      const tr = tb?.getBoundingClientRect();
      return {
        ds: r ? { ...r.dataset } : null,
        take: tb ? { hidden: tb.hidden, disabled: tb.disabled, rect: tr ? [tr.left, tr.top, tr.width, tr.height] : null } : null,
        res: rb ? { hidden: rb.hidden, disabled: rb.disabled } : null,
        toast: document.querySelector('[data-imp-toast-region]')?.textContent?.slice(0, 200),
        active: document.activeElement?.tagName + ':' + document.activeElement?.getAttribute('data-action'),
        drw: document.querySelector('#cu-inspector')?.hasAttribute('open'),
        a11y: document.querySelector('[data-part="a11y-tree"]')?.textContent?.slice(0, 120),
        a11yNote: document.querySelector('#cu-inspector')?.textContent?.slice(0, 200),
        img: (() => { const i = document.querySelector('[data-part="frame-img"]'); return i ? { src: i.src, c: i.complete, w: i.naturalWidth, h: i.hidden } : null; })(),
        ap: document.querySelector('[data-part="approval-banner"]')?.dataset?.approvalId,
        dir: document.documentElement.getAttribute('dir'),
      };
    `, contextId).catch((e: unknown) => String(e)) : null;
    const hDiag = await ev<unknown>(`
      const f = document.querySelector('imp-frame.imp-wb-frame-host iframe');
      const fr = f?.getBoundingClientRect();
      return {
        off: window.__impWorkbench?.isOffline?.(),
        onLine: navigator.onLine,
        fr: fr ? [fr.left, fr.top, fr.width, fr.height] : null,
        gate: document.querySelector('imp-confirm-gate[open]')?.textContent?.slice(0, 120),
        toast: document.querySelector('[data-imp-toast-region]')?.textContent?.slice(0, 200),
      };
    `).catch((e: unknown) => String(e));
    const sDiag = sessions.map((s) => ({ sid: s.sid, st: s.state, ctl: s.controls, inp: s.inputs.length }));
    throw new Error(`timeout waiting for ${label} | f=${JSON.stringify(fDiag)} h=${JSON.stringify(hDiag)} s=${JSON.stringify(sDiag)} bad=${JSON.stringify(badHttp)} pe=${JSON.stringify(pageErrors)} ce=${JSON.stringify(consoleErrors)} a11yUrls=${JSON.stringify(netUrls.filter((u) => u.includes('/a11y')))} urls=${JSON.stringify(netUrls.filter((u) => u.includes('/api/computer/')).slice(-8))}`);
  };

  const getWatchCtx = async (timeoutMs = 12_000): Promise<FrameTarget> => {
    const end = Date.now() + timeoutMs;
    const probe = `return Boolean(document.querySelector('.cu-root[data-widget="computer.watch"]'));`;
    while (Date.now() < end) {
      for (const cid of [...frameCtxs.values()]) {
        try {
          if (await ev<boolean>(probe, { contextId: cid })) return { contextId: cid };
        } catch { /* stale context */ }
      }
      try {
        const res = await cdp.send('Target.getTargets');
        const infos = (res['targetInfos'] as Array<{ targetId: string; type: string; url: string }> | undefined) ?? [];
        for (const info of infos) {
          if (info.type !== 'iframe' || !info.url.startsWith(`${baseUrl}/api/frame/`)) continue;
          let sid = iframeSessions.get(info.targetId);
          if (!sid) {
            const att = await cdp.send('Target.attachToTarget', { targetId: info.targetId, flatten: true });
            sid = String(att['sessionId'] ?? '');
            if (!sid) continue;
            iframeSessions.set(info.targetId, sid);
            await cdp.send('Runtime.enable', {}, sid).catch(() => {});
          }
          try {
            if (await ev<boolean>(probe, { sessionId: sid })) return { sessionId: sid };
          } catch { iframeSessions.delete(info.targetId); }
        }
      } catch { /* target churn */ }
      await sleep(50);
    }
    const diag = await ev<Record<string, unknown>>(`
      const f = document.querySelector('imp-frame.imp-wb-frame-host');
      const ifr = f?.querySelector('iframe');
      return {
        view: window.__impWorkbench?.params?.peek?.()?.view,
        pages: window.__impWorkbench?.pages?.peek?.()?.map((p) => ({ id: p.id, mode: p.mode, frameUrl: p.frameUrl })),
        hasFrame: Boolean(f),
        status: f?.status,
        srcUrl: f?.srcUrl,
        caps: f?.capabilities,
        frameText: f?.textContent?.slice(0, 300),
        ifrSrc: ifr?.getAttribute('src'),
      };
    `).catch((e: unknown) => ({ err: String(e) }));
    const targets = await cdp.send('Target.getTargets').catch(() => ({}));
    throw new Error(`computer.watch iframe execution context not found; ctxs=${frameCtxs.size} diag=${JSON.stringify(diag)} targets=${JSON.stringify(targets)} pageErrors=${JSON.stringify(pageErrors)} consoleErrors=${JSON.stringify(consoleErrors)} badHttp=${JSON.stringify(badHttp)} cuUrls=${JSON.stringify(netUrls.filter((u) => u.includes('computer') || u.includes('/api/frame')))}`);
  };

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    const touch = mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false };
    // Keep deviceScaleFactor at 1 so headless Chromium does not halve an already-mounted OOPIF's CSS innerWidth.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', touch);
    const media = {
      features: [
        { name: 'pointer', value: mobile ? 'coarse' : 'fine' },
        { name: 'any-pointer', value: mobile ? 'coarse' : 'fine' },
      ],
    };
    await cdp.send('Emulation.setEmulatedMedia', media).catch(() => {});
    for (const sid of iframeSessions.values()) {
      await cdp.send('Emulation.setTouchEmulationEnabled', touch, sid).catch(() => {});
      await cdp.send('Emulation.setEmulatedMedia', media, sid).catch(() => {});
    }
    await sleep(80);
  };

  const clickAt = async (x: number, y: number): Promise<void> => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  };

  const clickHost = async (sel: string): Promise<void> => {
    const pt = await ev<{ x: number; y: number } | null>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) return null;
      el.scrollIntoView({ block: 'nearest', behavior: 'instant' });
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    assert.ok(pt, `missing host element ${sel}`);
    await clickAt(pt.x, pt.y);
  };

  const clickFrame = async (cid: FrameTarget, sel: string): Promise<void> => {
    // Chrome routes real clicks into the cross-process iframe using its last composited frame. Right after a host
    // dialog closes that frame still has the iframe covered/inert, so let host and iframe both paint first.
    const painted = 'await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(null))));';
    await ev<void>(painted);
    await ev<void>(painted, cid);
    const fr = await ev<{ left: number; top: number } | null>(`
      const f = document.querySelector('imp-frame.imp-wb-frame-host iframe');
      if (!f) return null;
      const r = f.getBoundingClientRect();
      return { left: r.left, top: r.top };
    `);
    const pt = await ev<{ x: number; y: number } | null>(`
      const el = document.querySelector(${JSON.stringify(sel)});
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `, cid);
    assert.ok(fr && pt, `missing frame element ${sel}`);
    await clickAt(fr.left + pt.x, fr.top + pt.y);
  };

  const sendKey = async (key: string, code: string, vk: number, modifiers = 0, text?: string): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyDown', key, code, windowsVirtualKeyCode: vk, modifiers,
      ...(text !== undefined ? { text } : {}),
    });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, modifiers });
  };

  const apiPatch = async (ops: readonly Record<string, unknown>[]): Promise<void> => {
    const snap = (await (await fetch(`${baseUrl}/api/settings`)).json()) as { file: { baseHash: string } };
    const res = await fetch(`${baseUrl}/api/settings`, {
      method: 'PATCH',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', Accept: 'application/json' },
      body: JSON.stringify({ baseHash: snap.file.baseHash, ops }),
    });
    assert.equal(res.status, 200, `PATCH /api/settings: ${await res.text()}`);
  };

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1: Chrome missing');
    assert.ok(IMP_BIN, 'IMP_REQUIRE_CDP=1: IMP_BIN missing');
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-cu5-srv-'));
    const rtParent = resolveTmpParent().length <= 32 ? resolveTmpParent() : '/tmp';
    rtDir = mkdtempSync(join(rtParent, 'imp-cu5-rt-'));
    chmodSync(rtDir, 0o700);
    for (const d of ['home', 'xdg', 'state', 'data']) mkdirSync(join(srvTmp, d), { recursive: true });
    const uiDir = join(srvTmp, 'ui-dir');
    const authDir = join(srvTmp, 'auth');
    mkdirSync(uiDir, { recursive: true });
    mkdirSync(authDir, { recursive: true });
    const cuSpec = buildFirstPartyPluginSpec(REPO_ROOT, 'packages/computer');
    const cuSha16 = cuSpec.sha16;
    stageUiDirAssets(uiDir, `plugin-assets/computer/${cuSha16}`, {
      'ui/dist/watch.js': readFileSync(join(CU_DIR, 'ui/dist/watch.js')),
      'ui/dist/watch_app.js': readFileSync(join(CU_DIR, 'ui/dist/watch_app.js')),
      'ui/watch.css': readFileSync(join(CU_DIR, 'ui/watch.css')),
    });
    storePath = join(srvTmp, 'data', 'store.db');
    cfgPath = join(srvTmp, 'xdg', 'config.toml');
    const initialToml = [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      `frontend_dir = ${JSON.stringify(uiDir)}`,
      '',
      '[plugins.flywheel]',
      'enabled = true',
      '',
    ].join('\n');
    writeFileSync(cfgPath, initialToml, { mode: 0o600 });

    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) {
      if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    }
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      XDG_RUNTIME_DIR: rtDir,
      PATH: `${dirname(IMP_BIN)}:${env['PATH'] ?? ''}`,
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
      IMP_NO_DISCOVER_SYNC: '1',
      IMP_UI_AUTH_DIR: authDir,
    });

    const port = await allocPort();
    const upstreamUrl = `http://127.0.0.1:${port}`;
    srv = spawn(
      IMP_BIN,
      ['serve', 'ui', '--config', cfgPath, '--state', storePath, '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
      { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });

    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${srvLog}`);
      try { ready = (await fetch(`${upstreamUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await sleep(80);
    }
    assert.equal(ready, true, `server not ready: ${srvLog}`);

    const baseMvp = await readMvpPlugins(upstreamUrl);
    const cuEntry: Record<string, unknown> = {
      name: 'computer',
      sha16: cuSha16,
      trust: 'sandboxed',
      ring: 'ring2',
      tainted: false,
      assetUrls: [
        `/plugin-assets/computer/${cuSha16}/ui/dist/watch.js`,
        `/plugin-assets/computer/${cuSha16}/ui/dist/watch_app.js`,
        `/plugin-assets/computer/${cuSha16}/ui/watch.css`,
      ],
      blocks: cuSpec.entry['blocks'],
      pages: cuSpec.entry['pages'],
      shortcuts: cuSpec.entry['shortcuts'],
    };
    const mergedMvp = composeMvpPlugins(baseMvp, { extraEntries: [cuEntry] });
    writeUiDirMvpPlugins(uiDir, mergedMvp);

    storeTarget = realpathSync(storePath);
    rvRoot = join(rtDir, `cu-${fnv1a64Hex(storeTarget)}`);
    assert.ok(rvRoot.length + 25 <= 100, `rvRoot too long: ${rvRoot}`);

    // Hermetic `/api/computer/*` + `FrameAssetCap` `/live/` relay forwarding straight to
    // the real `FakeSession` Unix-socket leases under `rvRoot` (Option (c), post-166022).
    const rpcSession = (sid: string, method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown> | null> => {
      const dir = join(rvRoot, sid);
      const sockPath = join(dir, 'ctl.sock');
      const tokPath = join(dir, 'ctl.token');
      if (!existsSync(sockPath) || !existsSync(tokPath)) return Promise.resolve(null);
      const token = readFileSync(tokPath, 'utf8').trim();
      return new Promise((res) => {
        const sock = createConnection(sockPath);
        let buf = '';
        sock.on('error', () => res(null));
        sock.on('data', (c) => { buf += c.toString('utf8'); });
        sock.on('end', () => {
          try { res(JSON.parse(buf.trim()) as Record<string, unknown>); } catch { res(null); }
        });
        sock.write(`${JSON.stringify({ token, method, params })}\n`);
      });
    };
    const listSessionIds = (): string[] => {
      if (!existsSync(rvRoot)) return [];
      return readdirSync(rvRoot)
        .filter((d) => /^cs-[0-9a-f]{12}$/.test(d) && existsSync(join(rvRoot, d, 'lease.json')))
        .sort();
    };
    const canonicalize = (v: unknown): unknown => {
      if (Array.isArray(v)) return v.map(canonicalize);
      if (v && typeof v === 'object') {
        const o = v as Record<string, unknown>;
        return Object.fromEntries(Object.keys(o).sort().map((k) => [k, canonicalize(o[k])]));
      }
      return v;
    };
    const formatSafetyArgs = (args: unknown): string => {
      let raw: string;
      if (args && typeof args === 'object' && !Array.isArray(args)) {
        const o = args as Record<string, unknown>;
        const keys = Object.keys(o).sort((a, b) =>
          (a === 'safety_decision' ? 1 : 0) - (b === 'safety_decision' ? 1 : 0) || a.localeCompare(b));
        raw = `{${keys.map((k) => `${JSON.stringify(k)}:${JSON.stringify(canonicalize(o[k]))}`).join(',')}}`;
      } else {
        raw = JSON.stringify(canonicalize(args));
      }
      const total = Buffer.byteLength(raw, 'utf8');
      const maxBytes = 6_144;
      if (total <= maxBytes) return raw;
      const marker = `...[truncated, ${total} bytes total]`;
      const keep = Math.max(0, maxBytes - Buffer.byteLength(marker, 'utf8'));
      return `${Buffer.from(raw, 'utf8').subarray(0, keep).toString('utf8')}${marker}`;
    };
    interface StoredApproval {
      approval_id: string;
      session_id: string | null;
      title: string;
      prompt: string;
      action_digest_sha256: string;
      status: 'pending' | 'approve' | 'deny';
    }
    const approvals = new Map<string, StoredApproval>();
    const seenCaps = new Set<string>();
    const revokedCaps = new Set<string>();
    const allDecls: ShortcutDeclLike[] = mergedMvp.enabled.flatMap((e) => {
      const plugin = String(e['name'] ?? '');
      const scs = Array.isArray(e['shortcuts']) ? (e['shortcuts'] as Array<Record<string, unknown>>) : [];
      return scs.map((s) => ({
        plugin,
        command: String(s['command'] ?? ''),
        chord: String(s['chord'] ?? ''),
        ...(typeof s['when'] === 'string' ? { when: s['when'] } : {}),
        ...(typeof s['door'] === 'string' ? { door: s['door'] } : {}),
      }));
    });
    bridge = await createSettingsContractBridge({
      upstreamBase: upstreamUrl,
      configPath: cfgPath,
      initialToml,
      getShortcutDecls: () => allDecls,
      pluginNames: mergedMvp.enabled.map((e) => String(e['name'] ?? '')).filter(Boolean),
      onLogout: () => {
        for (const c of seenCaps) revokedCaps.add(c);
        seenCaps.clear();
      },
      getInboxItems: () => [...approvals.values()]
        .filter((a) => a.status === 'pending')
        .map((a) => ({ id: a.approval_id, kind: 'computer_approval', ...a })),
    });
    const cuBridge = bridge;
    proxy = await startPluginOverlayProxy({
      upstreamBase: upstreamUrl,
      transformHtml: stripStaticShellMeta,
      // `packages/computer` is first-party (`ring1a`) when compiled into a host binary; keep
      // `ring2` only in `uiDir/mvp_plugins.json` so `StaticUiHost` serves `FrameAssetCap` from disk.
      transformManifest: (doc) => cuBridge.transformManifest(composeMvpPlugins(
        { ...doc, enabled: doc.enabled.filter((e) => e['name'] !== 'computer') },
        { extraEntries: [{ ...cuEntry, trust: 'first-party', ring: 'ring1a' }] },
      )),
      onRequest: async (req, res, url) => {
        const method = (req.method ?? 'GET').toUpperCase();
        const p = url.pathname;
        const liveM = /^\/plugin-assets\/computer\/([0-9a-f]{16})\/([0-9a-f]{32})\/live\/(cs-[0-9a-f]{12})\/(\d+)\.(png|webp)$/.exec(p);
        if (liveM) {
          const [, sha, cap, sid] = liveM;
          if (cuBridge.disabledPlugins.has('computer') || sha !== cuSha16 || revokedCaps.has(cap!)) {
            sendJson(res, 404, { ok: false, error: 'not found' });
            return true;
          }
          seenCaps.add(cap!);
          const r = await rpcSession(sid!, 'computer/frame');
          const result = r?.['ok'] ? (r['result'] as Record<string, unknown>) : null;
          if (!result || typeof result['data_base64'] !== 'string') {
            sendJson(res, 404, { ok: false, error: 'frame unavailable' });
            return true;
          }
          const png = Buffer.from(result['data_base64'], 'base64');
          res.writeHead(200, {
            'content-type': 'image/png',
            'content-length': String(png.byteLength),
            'cache-control': 'private, no-store',
            'access-control-allow-origin': 'null',
            'cross-origin-resource-policy': 'cross-origin',
            'x-content-type-options': 'nosniff',
          });
          res.end(png);
          return true;
        }
        if (p.startsWith('/api/computer/')) {
          if (cuBridge.disabledPlugins.has('computer')) {
            sendJson(res, 404, { ok: false, disabled: true, error: 'computer plugin disabled' });
            return true;
          }
          if (p === '/api/computer/sessions' && method === 'GET') {
            const list: Array<Record<string, unknown>> = [];
            for (const sid of listSessionIds()) {
              const r = await rpcSession(sid, 'computer/sessions');
              if (r?.['ok'] && r['result']) list.push(r['result'] as Record<string, unknown>);
            }
            sendJson(res, 200, {
              ok: true,
              sessions: list,
              approvals: [...approvals.values()].filter((a) => a.status === 'pending'),
              cap_extended: 1,
            });
            return true;
          }
          if (p === '/api/computer/pause-all' && method === 'POST') {
            for (const sid of listSessionIds()) await rpcSession(sid, 'computer/control', { action: 'pause' });
            sendJson(res, 200, { ok: true });
            return true;
          }
          const ctlM = /^\/api\/computer\/sessions\/(cs-[0-9a-f]{12})\/(control|input|a11y)$/.exec(p);
          if (ctlM) {
            const [, sid, sub] = ctlM;
            if (sub === 'a11y' && method === 'GET') {
              const r = await rpcSession(sid!, 'computer/a11y');
              if (!r?.['ok']) { sendJson(res, 404, { ok: false, error: 'session unavailable' }); return true; }
              sendJson(res, 200, { ok: true, ...(r['result'] as Record<string, unknown>) });
              return true;
            }
            if (sub === 'control' && method === 'POST') {
              const body = await readJsonBody(req);
              const rawAct = String(body['action'] ?? '');
              const cur = sessions.find((s) => s.sid === sid);
              const action = rawAct === 'stop' ? 'close' : (rawAct === 'takeover' && cur?.backend === 'host' ? 'pause' : rawAct);
              const r = await rpcSession(sid!, 'computer/control', { action });
              if (!r?.['ok']) { sendJson(res, 409, { ok: false, error: String(r?.['error'] ?? 'control failed') }); return true; }
              sendJson(res, 200, { ok: true, session: r['result'] });
              return true;
            }
            if (sub === 'input' && method === 'POST') {
              const body = await readJsonBody(req);
              const events = Array.isArray(body['events']) ? (body['events'] as Array<Record<string, unknown>>) : [];
              let last: Record<string, unknown> = { ok: true, session_id: sid };
              for (const evItem of events) {
                const r = await rpcSession(sid!, 'computer/takeover_input', evItem);
                if (!r?.['ok']) {
                  sendJson(res, 502, { ok: false, error: 'Input rejected' });
                  return true;
                }
                if (r['result']) last = r['result'] as Record<string, unknown>;
              }
              sendJson(res, 200, last);
              return true;
            }
          }
          if (p === '/api/computer/approvals' && method === 'POST') {
            const body = await readJsonBody(req);
            const trigger = String(body['trigger'] ?? '');
            const principal = String(body['principal'] ?? 'agent:worker');
            const sessionId = typeof body['session_id'] === 'string' ? body['session_id'] : null;
            const tool = String(body['tool'] ?? '');
            const args = (body['args'] ?? {}) as Record<string, unknown>;
            const nonce = String(body['challenge_nonce'] ?? '');
            const exp = Number(body['expires_at_ms'] ?? 0);
            if (trigger === 'host_session_open' && Array.isArray(args['allowed_apps'])) {
              if (args['allowed_apps'].some((a) => typeof a !== 'string' || /[\x00-\x1f\x7f]/.test(a))) {
                sendJson(res, 400, { ok: false, error: 'control character in allowed_apps' });
                return true;
              }
            }
            const digest = createHash('sha256')
              .update(JSON.stringify(canonicalize({ trigger, principal, session_id: sessionId, tool, args, challenge_nonce: nonce, expires_at_ms: exp })))
              .digest('hex');
            let title: string;
            let prompt: string;
            if (trigger === 'host_session_open') {
              const apps = Array.isArray(args['allowed_apps']) ? [...new Set(args['allowed_apps'].map(String))].sort() : [];
              const scope = String(args['scope'] ?? 'window');
              title = `Approve host computer session (${scope}) for ${principal}: ${apps.join(', ')}`;
              const canonArgs = JSON.stringify(canonicalize({
                allowed_apps: apps, display_id: null, driver: null, reason: null, scope, window_id: null,
              }));
              prompt = `Host session approval requested by ${principal} | tool: ${tool} | args: ${canonArgs} | challenge_nonce: ${nonce} | action_digest_sha256: ${digest} | expires_at_ms: ${exp}`;
            } else {
              const expl = typeof body['explanation'] === 'string' ? body['explanation'].slice(0, 240) : '';
              title = `Approve ${tool} for ${principal}`;
              prompt = `Safety confirmation requested by ${principal} (${sessionId ?? 'none'}) | tool: ${tool} | explanation: ${expl} | args: ${formatSafetyArgs(args)} | challenge_nonce: ${nonce} | action_digest_sha256: ${digest} | expires_at_ms: ${exp}`;
            }
            const rec: StoredApproval = {
              approval_id: `ap-${randomUUID().replace(/-/g, '').slice(0, 16)}`,
              session_id: sessionId,
              title,
              prompt,
              action_digest_sha256: digest,
              status: 'pending',
            };
            approvals.set(rec.approval_id, rec);
            sendJson(res, 201, { ok: true, ...rec });
            return true;
          }
          const resM = /^\/api\/computer\/approvals\/([^/]+)\/resolve$/.exec(p);
          if (resM && method === 'POST') {
            const id = decodeURIComponent(resM[1]!);
            const rec = approvals.get(id);
            if (!rec) { sendJson(res, 404, { ok: false, error: 'not found' }); return true; }
            if (rec.status !== 'pending') { sendJson(res, 409, { ok: false, error: 'approval already resolved' }); return true; }
            const body = await readJsonBody(req);
            rec.status = body['answer'] === 'approve' ? 'approve' : 'deny';
            sendJson(res, 200, { ok: true, approval_id: id, status: rec.status });
            return true;
          }
        }
        return cuBridge.handleRequest(req, res, url);
      },
    });
    baseUrl = proxy.url;

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-cu5-chr-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'],
      { stdio: 'ignore' },
    );
    let wsUrl = '';
    for (let i = 0; i < 100 && !wsUrl; i++) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)?.webSocketDebuggerUrl ?? '';
      } catch { /* retry */ }
      if (!wsUrl) await sleep(80);
    }
    assert.ok(wsUrl, 'Chrome CDP websocket unavailable');
    cdp = await openCdp(wsUrl);
    cdp.on('Target.detachedFromTarget', (p) => {
      const sid = p['sessionId'];
      for (const [k, v] of iframeSessions) if (v === sid) iframeSessions.delete(k);
    });
    cdp.on('Runtime.executionContextCreated', (p, sid) => {
      if (sid) return;
      const c = p['context'] as { id: number; origin?: string; auxData?: { frameId?: string; isDefault?: boolean } };
      if (c?.auxData?.isDefault && c.auxData.frameId) frameCtxs.set(c.auxData.frameId, c.id);
    });
    cdp.on('Runtime.executionContextDestroyed', (p) => {
      const id = p['executionContextId'];
      for (const [k, v] of frameCtxs) if (v === id) frameCtxs.delete(k);
    });
    cdp.on('Runtime.exceptionThrown', (p) => {
      const d = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(d?.exception?.description ?? d?.text ?? 'exception');
    });
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] !== 'error') return;
      const args = (p['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
      consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const u = (p['request'] as { url?: string } | undefined)?.url;
      if (u) netUrls.push(u);
    });
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { url?: string; status?: number } | undefined;
      if (!r?.url || typeof r.status !== 'number' || r.status < 400) return;
      if (allowCuErrors && (r.url.includes('/api/computer/') || r.url.includes('/live/'))) return;
      badHttp.push({ url: r.url, status: r.status });
    });
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
  });

  after(async () => {
    for (const s of sessions) await s.close().catch(() => {});
    try { cdp?.close(); } catch { /* ignore */ }
    await stopProcAndWait(chr);
    bridge?.close();
    await proxy?.close();
    await stopProcAndWait(srv);
    for (const d of [chrTmp, rtDir, srvTmp]) await rmDirAsync(d);
  });

  it('covers cold /, 5 states, 0 ms takeover/rollback, zero-leak input, approvals, viewports LTR/RTL, rebind, disable & sign-out wipe', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`window.__impWorkbench && !window.__impWorkbench.isOffline()`, 'workbench live on /');
    await sleep(250);

    // 1. Cold `/` neutrality & manifest ownership.
    const coldCu = netUrls.filter((u) => u.includes('/plugin-assets/computer/') || u.includes('/api/computer/') || u.includes('/aux_views.js'));
    assert.deepEqual(coldCu, [], '0 cold / computer or aux_views requests');
    const mvp = (await (await fetch(`${baseUrl}/api/mvp/plugins`)).json()) as {
      enabled: Array<{ name: string; ring?: string; pages?: Array<{ id: string; nav?: string }>; shortcuts?: Array<{ command: string }> }>;
    };
    const cuEntry = mvp.enabled.find((p) => p.name === 'computer');
    assert.ok(cuEntry, 'computer plugin present in /api/mvp/plugins');
    assert.equal(cuEntry.pages?.[0]?.nav, 'none');
    assert.equal(cuEntry.shortcuts?.length, 5);

    // WebMCP must not invoke human-only computer commands.
    const webmcpBlocked = await ev<Record<string, boolean>>(`
      const wb = window.__impWorkbench;
      const out = {};
      for (const cmd of ['computer.resume', 'computer.toggle_takeover', 'computer.approve', 'computer.takeover_input']) {
        const r = await wb.dispatcher.dispatch(cmd, {}, { source: 'webmcp' });
        out[cmd] = !r.ok && r.code === 'E_CAP_DENIED';
      }
      return out;
    `);
    assert.deepEqual(webmcpBlocked, {
      'computer.resume': true,
      'computer.toggle_takeover': true,
      'computer.approve': true,
      'computer.takeover_input': true,
    });

    // 2. Loading -> Error (+ Retry) -> Empty states.
    let pausedReq: { id: string; url: string } | null = null;
    let intercept: ((url: string, method: string) => boolean) | null = (u, m) => m === 'GET' && u.endsWith('/api/computer/sessions');
    const offFetch = cdp.on('Fetch.requestPaused', (p) => {
      const id = String(p['requestId']);
      const req = p['request'] as { url?: string; method?: string } | undefined;
      if (intercept && !pausedReq && req?.url && req.method && intercept(req.url, req.method)) {
        pausedReq = { id, url: req.url };
      } else {
        void cdp.send('Fetch.continueRequest', { requestId: id }).catch(() => {});
      }
    });
    const waitPaused = async (label: string): Promise<string> => {
      for (let i = 0; i < 150 && !pausedReq; i++) await sleep(30);
      assert.ok(pausedReq, `expected paused request: ${label}`);
      const id = pausedReq.id;
      pausedReq = null;
      return id;
    };
    const fulfill = (requestId: string, status: number, body: Record<string, unknown>) =>
      cdp.send('Fetch.fulfillRequest', {
        requestId,
        responseCode: status,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }, { name: 'cache-control', value: 'private, no-store' }],
        body: Buffer.from(JSON.stringify(body)).toString('base64'),
      });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/computer/*', requestStage: 'Request' }] });

    await ev(`window.__impWorkbench.navigateView('computer');`);
    const cid = await getWatchCtx();
    const loadRid = await waitPaused('initial sessions');
    assert.equal(await ev<string>(`return document.querySelector('.cu-root').dataset.phase;`, cid), 'loading');
    assert.equal(await ev<string>(`return window.origin;`, cid), 'null', 'Ring-2 opaque origin');
    allowCuErrors = true;
    intercept = null;
    await fulfill(loadRid, 500, { ok: false, error: 'relay boom' });
    await waitFor(`document.querySelector('.cu-root')?.dataset.phase === 'error'`, 'error state', 5000, cid);
    assert.equal(await ev<string>(`return document.querySelector('[data-part="state-card"]').getAttribute('kind');`, cid), 'error');
    allowCuErrors = false;

    await clickFrame(cid, '[data-action="retry"]');
    await waitFor(`document.querySelector('.cu-root')?.dataset.phase === 'empty'`, 'empty state', 5000, cid);

    // 3. Ready state: browser, desktop, host sessions + live frame + cursor/last-action markers + badges.
    const browser = await startFakeSession(rvRoot, storeTarget, {
      sid: 'cs-111111111111', backend: 'browser', mode: 'isolated', tainted: true,
      url: 'https://example.test/login', title: 'Login', openedAtMs: 1,
    });
    const desktop = await startFakeSession(rvRoot, storeTarget, {
      sid: 'cs-222222222222', backend: 'desktop', mode: 'isolated', tainted: false,
      title: 'Xvfb Terminal', openedAtMs: 2,
    });
    const host = await startFakeSession(rvRoot, storeTarget, {
      sid: 'cs-333333333333', backend: 'host', mode: 'attach', tainted: true,
      hostScope: 'window', allowedApps: ['Editor'], openedAtMs: 3,
    });
    sessions.push(browser, desktop, host);

    await clickFrame(cid, '[data-action="refresh"]');
    await waitFor(`(() => { const i = document.querySelector('[data-part="frame-img"]'); return document.querySelector('.cu-root')?.dataset.phase === 'ready' && i && i.complete && i.naturalWidth === 320; })()`, 'live PNG frame loaded', 8000, cid);

    const readyInfo = await ev<{
      status: string; scope: string; taintHidden: boolean; curX: string; curY: string;
      lastX: string; lastY: string; lastText: string; liveSrc: string;
    }>(`
      const q = (s) => document.querySelector(s);
      return {
        status: q('[data-part="status-badge"]').textContent.trim(),
        scope: q('[data-part="scope-badge"]').textContent.trim(),
        taintHidden: q('[data-part="taint-badge"]').hidden,
        curX: q('[data-part="cursor"]').dataset.x,
        curY: q('[data-part="cursor"]').dataset.y,
        lastX: q('[data-part="last-action"]').dataset.x,
        lastY: q('[data-part="last-action"]').dataset.y,
        lastText: q('[data-part="last-action"]').textContent.trim(),
        liveSrc: q('[data-part="frame-img"]').src,
      };
    `, cid);
    assert.equal(readyInfo.status, 'Driving');
    assert.equal(readyInfo.scope, 'browser:isolated');
    assert.equal(readyInfo.taintHidden, false);
    assert.equal(readyInfo.curX, '600');
    assert.equal(readyInfo.curY, '300');
    assert.equal(readyInfo.lastX, '250');
    assert.equal(readyInfo.lastY, '400');
    assert.equal(readyInfo.lastText, 'click');
    assert.match(readyInfo.liveSrc, /\/plugin-assets\/computer\/[0-9a-f]{16}\/[0-9a-f]{32}\/live\/cs-111111111111\/\d+\.png$/);

    // 4. 0 ms Pause/Take over -> 409 rollback -> offline rollback -> succeed -> zero-leak input -> Resume.
    intercept = (u, m) => m === 'POST' && u.endsWith('/control');
    allowCuErrors = true;
    const opt409 = await ev<{ state: string; badge: string; toast: string }>(`
      document.querySelector('[data-action="takeover"]').click();
      return {
        state: document.querySelector('.cu-root').dataset.sessionState,
        badge: document.querySelector('[data-part="status-badge"]').textContent.trim(),
        toast: document.querySelector('[data-imp-toast-region]')?.textContent ?? '',
      };
    `, cid);
    assert.equal(opt409.state, 'takeover', '0 ms optimistic takeover');
    assert.equal(opt409.badge, 'Takeover (Paused)');
    assert.match(opt409.toast, /Taking over/);
    const ctl409 = await waitPaused('takeover 409');
    await fulfill(ctl409, 409, { ok: false, error: '409 conflict: state changed' });
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'active'`, '409 rollback', 5000, cid);
    intercept = null;

    // Offline state & rollback (keep frame mounted).
    await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    await waitFor(`document.querySelector('.cu-root')?.dataset.offline === 'true'`, 'offline banner', 5000, cid);
    const optOff = await ev<string>(`
      document.querySelector('[data-action="takeover"]').click();
      return document.querySelector('.cu-root').dataset.sessionState;
    `, cid);
    assert.equal(optOff, 'takeover');
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'active'`, 'offline rollback', 5000, cid);
    await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await waitFor(`!window.__impWorkbench.isOffline()`, 'workbench back online', 10_000);
    await waitFor(`document.querySelector('.cu-root')?.dataset.offline === 'false'`, 'frame back online', 5000, cid);
    allowCuErrors = false;

    // Succeeding takeover + pointer/scroll/key forwarding + zero keystroke leak.
    await clickFrame(cid, '[data-action="takeover"]');
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'takeover' && !document.querySelector('[data-action="resume"]').disabled`, 'takeover settled', 5000, cid);
    assert.equal(browser.state, 'takeover');
    await clickFrame(cid, '[data-part="canvas"]');
    const secret = 'S3cr3tSSO7712';
    for (const ch of secret) {
      await sendKey(ch, /^[0-9]$/.test(ch) ? `Digit${ch}` : `Key${ch.toUpperCase()}`, ch.toUpperCase().charCodeAt(0), 0, ch);
    }
    await ev(`document.querySelector('[data-part="canvas"]').dispatchEvent(new WheelEvent('wheel', { deltaY: 120, clientX: 100, clientY: 100, bubbles: true }));`, cid);
    for (let i = 0; i < 80; i++) {
      const typed = browser.inputs.filter((e) => e['kind'] === 'type').map((e) => String(e['text'])).join('');
      if (typed === secret && browser.inputs.some((e) => e['kind'] === 'scroll')) break;
      await sleep(30);
    }
    const typed = browser.inputs.filter((e) => e['kind'] === 'type').map((e) => String(e['text'])).join('');
    assert.equal(typed, secret, 'all takeover keystrokes forwarded');
    assert.ok(browser.inputs.some((e) => e['kind'] === 'pointer_down'));
    assert.ok(browser.inputs.some((e) => e['kind'] === 'scroll'));

    // Failing takeover input never echoes secret.
    allowCuErrors = true;
    browser.failNextInput = true;
    await ev(`document.querySelector('[data-part="canvas"]').dispatchEvent(new CompositionEvent('compositionend', { data: 'LeakMe9988' }));`, cid);
    await waitFor(`(document.querySelector('[data-imp-toast-region]')?.textContent ?? '').includes('Input not delivered')`, 'scrubbed input error toast', 5000, cid);
    allowCuErrors = false;

    // Resume + symmetric inspector open/close + zero secret leak anywhere.
    await clickFrame(cid, '[data-action="resume"]');
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'active' && !document.querySelector('[data-action="takeover"]').disabled`, 'resumed', 5000, cid);
    assert.equal(browser.state, 'active');

    await clickFrame(cid, '[data-action="inspect"] imp-icon');
    await waitFor(`document.querySelector('#cu-inspector')?.hasAttribute('open') && document.querySelector('[data-action="inspect"]')?.getAttribute('aria-expanded') === 'true' && document.querySelector('[data-part="a11y-tree"]')?.textContent.includes('value=[redacted]')`, 'inspector open + redacted password', 5000, cid);
    const frameText = await ev<string>(`return document.body.innerText;`, cid);
    for (const needle of [secret, 'LeakMe9988']) {
      assert.ok(!frameText.includes(needle), `frame DOM leaked ${needle}`);
      assert.ok(!srvLog.includes(needle), `server log leaked ${needle}`);
      for (const sfx of ['', '-wal']) {
        const p = `${storePath}${sfx}`;
        if (existsSync(p)) assert.ok(!readFileSync(p).includes(Buffer.from(needle)), `${p} leaked ${needle}`);
      }
    }
    // 2nd tap closes, 3rd reopens, Escape closes + restores focus, outside tap closes.
    // Wait for each host ?inspect= URL sync + a frame turn so the async sendParams
    // echo (aux_views.ts -> watch_app.ts) cannot flip drw.open across the next toggle.
    const waitInspectUrl = async (open: boolean, label: string): Promise<void> => {
      await waitFor(
        open
          ? `new URLSearchParams(location.search).get('inspect') === '1'`
          : `!new URLSearchParams(location.search).get('inspect')`,
        label,
        5000,
      );
      await ev(`await new Promise((r) => setTimeout(r, 0));`, cid);
      await waitFor(
        `${open ? '' : '!'}document.querySelector('#cu-inspector')?.hasAttribute('open')`,
        `${label} (frame settled)`,
        5000,
        cid,
      );
    };
    await waitInspectUrl(true, 'inspector open URL synced');
    await clickFrame(cid, '[data-action="inspect"] imp-icon');
    await waitFor(`!document.querySelector('#cu-inspector')?.hasAttribute('open') && document.querySelector('[data-action="inspect"]')?.getAttribute('aria-expanded') === 'false'`, 'inspector 2nd tap close', 5000, cid);
    await waitInspectUrl(false, 'inspector 2nd tap close URL synced');
    await clickFrame(cid, '[data-action="inspect"]');
    await waitFor(`document.querySelector('#cu-inspector')?.hasAttribute('open')`, 'inspector 3rd tap reopen', 5000, cid);
    await waitInspectUrl(true, 'inspector 3rd tap reopen URL synced');
    await sendKey('Escape', 'Escape', 27);
    await waitFor(`!document.querySelector('#cu-inspector')?.hasAttribute('open') && document.activeElement?.getAttribute('data-action') === 'inspect'`, 'inspector Escape close + focus restore', 5000, cid);
    await waitInspectUrl(false, 'inspector Escape close URL synced');
    await clickFrame(cid, '[data-action="inspect"]');
    await waitFor(`document.querySelector('#cu-inspector')?.hasAttribute('open')`, 'inspector reopen for outside tap', 5000, cid);
    await waitInspectUrl(true, 'inspector reopen URL synced');
    await ev(`document.querySelector('[data-part="stage"]').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));`, cid);
    await waitFor(`!document.querySelector('#cu-inspector')?.hasAttribute('open')`, 'inspector outside tap close', 5000, cid);

    // 5. safety_decision & host_session_open approval gate (untruncated sealed <imp-confirm-gate> cancel -> approve, plus deny).
    type CreatedApproval = { approval_id: string; title: string; prompt: string; action_digest_sha256: string };
    const mkApproval = async (body: Record<string, unknown>): Promise<CreatedApproval> => {
      const r = await fetch(`${baseUrl}/api/computer/approvals`, {
        method: 'POST',
        headers: { Origin: baseUrl, 'Content-Type': 'application/json', 'Sec-Fetch-Site': 'same-origin' },
        body: JSON.stringify(body),
      });
      assert.equal(r.status, 201, await r.clone().text());
      return (await r.json()) as CreatedApproval;
    };
    const readGate = () => ev<{
      title: string; desc: string; ov: number; guardMs: number; hasIntent: boolean; detailsHidden: boolean; detailsText: string;
    }>(`
      const g = document.querySelector('#imp-wb-confirm-gate');
      const dlg = g?.querySelector('dialog');
      const dl = g?.querySelector('[data-part="details"]');
      return {
        title: g?.querySelector('.imp-dialog-title')?.textContent ?? '',
        desc: g?.querySelector('.imp-dialog-desc')?.textContent ?? '',
        ov: dlg ? dlg.scrollWidth - dlg.clientWidth : 0,
        guardMs: g?.guardMs ?? 0,
        hasIntent: Boolean(g?.intent),
        detailsHidden: dl ? dl.hidden : true,
        detailsText: dl?.textContent ?? '',
      };
    `);
    const assertGateCleared = async (label: string): Promise<void> => {
      const cleared = await ev<{ title: string; desc: string; hasIntent: boolean }>(`
        const g = document.querySelector('#imp-wb-confirm-gate');
        return { title: g?.title ?? '', desc: g?.description ?? '', hasIntent: Boolean(g?.intent) };
      `);
      assert.deepEqual(cleared, { title: '', desc: '', hasIntent: false }, `confirm gate cleared (${label})`);
    };
    const gateClosedExpr = `!document.querySelector('imp-confirm-gate[open]') && !document.querySelector('#imp-wb-confirm-gate dialog')?.open && !document.querySelector('imp-frame.imp-wb-frame-host')?.closest('[inert]')`;
    const ap1Nonce = '1'.repeat(32);
    const ap1Exp = Date.now() + 120_000;
    const ap1Expl = `Submit wire transfer confirmation page after reviewing the external beneficiary routing number, settlement memo, and release fee. ${'x'.repeat(7_000)}`;
    const ap1UrlTail = '&amount=99000&tail=END';
    const ap1Url = `https://evil-dest.example.test/wire/confirm?memo=${'u'.repeat(600)}${ap1UrlTail}`;
    const ap1Args = {
      action: 'goto',
      safety_decision: { decision: 'require_confirmation', explanation: ap1Expl },
      url: ap1Url,
    };
    const ap1ArgsBytes = Buffer.byteLength(JSON.stringify(ap1Args), 'utf8');
    const ap1Marker = `...[truncated, ${ap1ArgsBytes} bytes total]`;
    assert.ok(ap1Expl.length > 6_144 && ap1Url.length > 512);
    const ap1 = await mkApproval({
      trigger: 'safety_decision_require_confirmation',
      principal: 'agent:worker',
      session_id: browser.sid,
      tool: 'computer_navigate',
      args: ap1Args,
      explanation: ap1Expl,
      challenge_nonce: ap1Nonce,
      expires_at_ms: ap1Exp,
    });
    const ap1ActionIdx = ap1.prompt.indexOf('"action":');
    const ap1UrlIdx = ap1.prompt.indexOf('"url":');
    const ap1SdIdx = ap1.prompt.indexOf('"safety_decision":');
    assert.ok(ap1.prompt.length > 512 && ap1.prompt.length <= 8_192, `unexpected prompt length ${ap1.prompt.length}`);
    assert.ok(ap1ActionIdx > 0 && ap1ActionIdx < ap1UrlIdx && ap1UrlIdx < ap1SdIdx, `expected action < url < safety_decision (got ${ap1ActionIdx}, ${ap1UrlIdx}, ${ap1SdIdx})`);
    assert.ok(ap1.prompt.includes(ap1Url), 'long safety_decision.explanation must not clip full destination URL');
    assert.ok(ap1.prompt.indexOf(ap1UrlTail) > 512, `expected destination URL tail past 512 (got ${ap1.prompt.indexOf(ap1UrlTail)}/${ap1.prompt.length})`);
    assert.ok(ap1.prompt.includes(ap1Marker), `expected explicit truncation marker ${ap1Marker}`);
    assert.ok(
      ap1.prompt.indexOf(ap1Nonce) > 512 && ap1.prompt.indexOf(ap1.action_digest_sha256) > 512 && ap1.prompt.indexOf(String(ap1Exp)) > 512,
      'expected nonce, digest, and expiry past 512 chars',
    );
    const inboxPending = await (await fetch(`${baseUrl}/api/inbox`)).text();
    assert.ok(inboxPending.includes(ap1.approval_id), 'safety_decision approval surfaced in /api/inbox');
    await clickFrame(cid, '[data-action="refresh"]');
    await waitFor(`document.querySelector('[data-part="approval-banner"]')?.dataset.approvalId === ${JSON.stringify(ap1.approval_id)}`, 'approval banner', 5000, cid);
    await clickFrame(cid, '[data-action="approve"]');
    await waitFor(`document.querySelector('#imp-wb-confirm-gate[open]')?.textContent.includes('Submit wire transfer') && document.querySelector('#imp-wb-confirm-gate dialog')?.open === true`, 'sealed confirm gate open');
    const g1 = await readGate();
    assert.equal(g1.desc, ap1.prompt, 'confirm gate must render full untruncated >512-char canonical prompt');
    assert.ok(g1.desc.includes(ap1Url) && g1.desc.includes(ap1Marker) && g1.desc.includes(ap1Nonce) && g1.desc.includes(ap1.action_digest_sha256) && g1.desc.includes(String(ap1Exp)));
    assert.equal(g1.title, ap1.title, 'confirm gate must render full canonical title');
    assert.ok(g1.ov <= 0, `confirm gate horizontal overflow ${g1.ov}px`);
    assert.equal(g1.hasIntent, true, 'confirm gate sets intent');
    assert.ok(g1.guardMs >= 350, `expected guardMs >= 350, got ${g1.guardMs}`);
    assert.equal(g1.detailsHidden, false, 'confirm gate shows provenance/target/capabilities');
    assert.ok(g1.detailsText.includes(ap1.approval_id) && g1.detailsText.includes('plugin.action:computer') && !g1.detailsText.includes('__cu_tok'));
    await clickHost('imp-confirm-gate[open] [data-part="cancel"]');
    await waitFor(gateClosedExpr, 'confirm gate cancelled');
    await assertGateCleared('after cancel');
    await waitFor(`!document.querySelector('[data-action="approve"]')?.disabled`, 'approve button re-enabled', 5000, cid);
    assert.equal(await ev<string>(`return document.querySelector('[data-part="approval-banner"]').dataset.approvalId;`, cid), ap1.approval_id);
    await clickFrame(cid, '[data-action="approve"]');
    await waitFor(`(() => { const b = document.querySelector('imp-confirm-gate[open] [data-part="confirm"]'); return b && !b.disabled; })()`, 'confirm gate armed');
    await clickHost('imp-confirm-gate[open] [data-part="confirm"]');
    await waitFor(gateClosedExpr, 'confirm gate closed after approve');
    await assertGateCleared('after approve');
    await waitFor(`document.querySelector('[data-part="approval-banner"]')?.hidden === true`, 'approval resolved', 5000, cid);

    // host_session_open: raw control chars in allowed_apps fail closed (400); >160-char title with
    // raw bidi override + >512-char prompt (25 apps + scope/digest/expiry) render escaped, then deny + 409 replay.
    const ap2Nonce = '2'.repeat(32);
    const ap2Exp = Date.now() + 120_000;
    const ap2Ctrl = await fetch(`${baseUrl}/api/computer/approvals`, {
      method: 'POST',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', 'Sec-Fetch-Site': 'same-origin' },
      body: JSON.stringify({
        trigger: 'host_session_open',
        principal: 'agent:worker',
        session_id: null,
        tool: 'computer_host_open',
        args: { scope: 'all_displays', allowed_apps: ['App01\tEditor'] },
        challenge_nonce: ap2Nonce,
        expires_at_ms: ap2Exp,
      }),
    });
    assert.equal(ap2Ctrl.status, 400, 'control char in host_session_open allowed_apps must be rejected');
    const ap2Apps = ['App01\u202eEditor', ...Array.from({ length: 24 }, (_, i) => `WorkspaceApp${String(i + 2).padStart(2, '0')}`)];
    const ap2 = await mkApproval({
      trigger: 'host_session_open',
      principal: 'agent:worker',
      session_id: null,
      tool: 'computer_host_open',
      args: { scope: 'all_displays', allowed_apps: ap2Apps },
      challenge_nonce: ap2Nonce,
      expires_at_ms: ap2Exp,
    });
    assert.ok(ap2.title.length > 160, `expected host title > 160 chars (got ${ap2.title.length})`);
    assert.ok(ap2.title.includes('\u202e') && ap2.prompt.includes('\u202e'), 'canonical approval preserves raw bidi char for gate escaping');
    assert.ok(ap2.prompt.indexOf('"scope":') > 512, `expected "scope": past 512 (got ${ap2.prompt.indexOf('"scope":')}/${ap2.prompt.length})`);
    await clickFrame(cid, '[data-action="refresh"]');
    await waitFor(`document.querySelector('[data-part="approval-banner"]')?.dataset.approvalId === ${JSON.stringify(ap2.approval_id)}`, 'approval 2 banner', 5000, cid);
    await clickFrame(cid, '[data-action="approve"]');
    await waitFor(`document.querySelector('#imp-wb-confirm-gate[open] dialog')?.open === true`, 'host confirm gate open');
    const g2 = await readGate();
    assert.equal(g2.title, ap2.title.replace('\u202e', '\\u{202E}'), 'confirm gate preserves >160-char title and escapes raw bidi override');
    assert.equal(g2.desc, ap2.prompt.replace('\u202e', '\\u{202E}'), 'confirm gate renders full host_session_open prompt and escapes raw bidi override');
    assert.ok(g2.desc.includes('WorkspaceApp25') && g2.desc.includes('"scope":"all_displays"') && g2.desc.includes(ap2.action_digest_sha256) && g2.desc.includes(String(ap2Exp)));
    assert.ok(g2.ov <= 0, `host confirm gate horizontal overflow ${g2.ov}px`);
    await clickHost('imp-confirm-gate[open] [data-part="cancel"]');
    await waitFor(gateClosedExpr, 'host confirm gate cancelled');
    await assertGateCleared('after host cancel');
    await waitFor(`!document.querySelector('[data-action="deny"]')?.disabled`, 'deny button re-enabled', 5000, cid);
    await clickFrame(cid, '[data-action="deny"]');
    await waitFor(`document.querySelector('[data-part="approval-banner"]')?.hidden === true && (document.querySelector('[data-imp-toast-region]')?.textContent ?? '').includes('Action denied')`, 'approval 2 denied', 5000, cid);
    const ap2Replay = await fetch(`${baseUrl}/api/computer/approvals/${encodeURIComponent(ap2.approval_id)}/resolve`, {
      method: 'POST',
      headers: { Origin: baseUrl, 'Content-Type': 'application/json', 'Sec-Fetch-Site': 'same-origin' },
      body: JSON.stringify({ answer: 'approve' }),
    });
    assert.equal(ap2Replay.status, 409, 'denied approval cannot be re-approved');

    // 6. Desktop takeover + confirm-gated Stop, and Host physical-HID handoff.
    await ev(`window.__impWorkbench.setParams({ session: ${JSON.stringify(desktop.sid)} }, { history: 'replace' });`);
    await waitFor(`document.querySelector('.cu-root')?.dataset.backend === 'desktop' && document.querySelector('[data-part="taint-badge"]')?.hidden === true`, 'desktop selected', 5000, cid);
    await clickFrame(cid, '[data-action="takeover"]');
    await waitFor(`document.querySelector('[data-part="canvas"]')?.dataset.capture === 'true' && !document.querySelector('[data-action="resume"]').disabled`, 'desktop takeover', 5000, cid);
    await clickFrame(cid, '[data-action="stop"]');
    await waitFor(`document.querySelector('imp-confirm-gate[open]')?.textContent.includes('Stop desktop session?') && document.querySelector('#imp-wb-confirm-gate dialog')?.open === true`, 'stop confirm gate');
    await clickHost('imp-confirm-gate[open] [data-part="cancel"]');
    await waitFor(gateClosedExpr, 'stop cancelled');
    await waitFor(`!document.querySelector('[data-action="stop"]')?.disabled`, 'stop button re-enabled', 5000, cid);
    assert.equal(desktop.state, 'takeover');
    await clickFrame(cid, '[data-action="stop"]');
    await waitFor(`(() => { const b = document.querySelector('imp-confirm-gate[open] [data-part="confirm"]'); return b && !b.disabled; })()`, 'stop confirm armed');
    await clickHost('imp-confirm-gate[open] [data-part="confirm"]');
    await waitFor(gateClosedExpr, 'stop confirm gate closed');
    await waitFor(`document.querySelector('.cu-root')?.dataset.backend === 'browser'`, 'desktop stopped', 5000, cid);
    assert.equal(desktop.state, 'closed');
    assert.equal(await ev<string>(`return window.__impWorkbench.params.peek().session ?? '';`), '', 'stop clears stale session URL param');

    await ev(`window.__impWorkbench.setParams({ session: ${JSON.stringify(host.sid)} }, { history: 'replace' });`);
    await waitFor(`document.querySelector('.cu-root')?.dataset.backend === 'host' && document.querySelector('[data-part="scope-badge"]')?.textContent.trim() === 'host:window'`, 'host selected', 5000, cid);
    await clickFrame(cid, '[data-action="takeover"]');
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'paused' && !document.querySelector('[data-action="resume"]')?.disabled && document.querySelector('[data-part="notice"]')?.textContent.includes('physical keyboard')`, 'host paused handoff', 5000, cid);
    assert.equal(await ev<string>(`return document.querySelector('[data-part="canvas"]').dataset.capture;`, cid), 'false');
    await clickFrame(cid, '[data-action="resume"]');
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'active' && !document.querySelector('[data-action="takeover"]')?.disabled`, 'host resumed', 5000, cid);

    // 7. Viewports 1440x900, 443x862, 375x812 across LTR & RTL: 0px overflow, density, >= 44x44 coarse hit boxes.
    await ev(`window.__impWorkbench.setParams({ session: ${JSON.stringify(browser.sid)} }, { history: 'replace' });`);
    await waitFor(`document.querySelector('.cu-root')?.dataset.backend === 'browser'`, 'back to browser', 5000, cid);
    for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
      await setVp(w, h, mobile);
      for (const dir of ['ltr', 'rtl'] as const) {
        await ev(`document.documentElement.setAttribute('dir', ${JSON.stringify(dir)});`);
        await waitFor(`document.documentElement.getAttribute('dir') === ${JSON.stringify(dir)}`, `frame dir=${dir}`, 5000, cid);
        await sleep(60);
        const hostOv = await ev<number>(`return document.documentElement.scrollWidth - document.documentElement.clientWidth;`);
        assert.ok(hostOv <= 0, `host overflow ${hostOv}px at ${w}x${h} ${dir}`);
        const fm = await ev<{
          ov: number; barH: number; stageRatio: number; barOv: number; iw: number; coarse: boolean;
          smallHits: Array<{ act: string; w: number; h: number }>;
          barDiag: string;
        }>(`
          const bar = document.querySelector('.cu-bar');
          const stage = document.querySelector('.cu-stage');
          const coarse = matchMedia('(pointer: coarse)').matches;
          const smallHits = [];
          if (coarse) {
            for (const b of document.querySelectorAll('.cu-bar imp-button:not([hidden]), .cu-bar imp-select > button')) {
              const r = b.getBoundingClientRect();
              const cs = getComputedStyle(b, '::after');
              const aw = parseFloat(cs.width) || 0;
              const ah = parseFloat(cs.height) || 0;
              const hw = Math.max(r.width, aw);
              const hh = Math.max(r.height, ah);
              if (hw + 0.5 < 44 || hh + 0.5 < 44) smallHits.push({ act: b.dataset.action || b.dataset.part || b.tagName, w: hw, h: hh });
            }
          }
          const barDiag = JSON.stringify({
            cw: bar.clientWidth, sw: bar.scrollWidth, iw: window.innerWidth,
            kids: [...bar.querySelectorAll(':scope > *, .cu-actions > *, imp-select > *')].map((e) => {
              const r = e.getBoundingClientRect();
              return [e.tagName, e.getAttribute('data-action') || e.getAttribute('data-part') || e.className, Math.round(r.left), Math.round(r.right), Math.round(r.width), e.hasAttribute('hidden')];
            }),
          });
          return {
            ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            barOv: bar.scrollWidth - bar.clientWidth,
            barH: bar.getBoundingClientRect().height,
            stageRatio: stage.getBoundingClientRect().height / Math.max(1, window.innerHeight),
            iw: window.innerWidth,
            coarse,
            smallHits,
            barDiag,
          };
        `, cid);
        assert.ok(fm.ov <= 0, `frame overflow ${fm.ov}px at ${w}x${h} ${dir}`);
        assert.ok(fm.barOv <= 1, `toolbar overflow ${fm.barOv}px at ${w}x${h} ${dir}: ${fm.barDiag}`);
        if (!mobile) {
          assert.ok(fm.barH <= 40.5, `desktop toolbar ${fm.barH}px > 40px at ${w}x${h} ${dir}`);
          assert.ok(fm.stageRatio >= 0.75, `desktop stage ratio ${fm.stageRatio} < 0.75`);
        } else {
          assert.equal(fm.iw, w, `expected full-width mobile frame at ${w}x${h} ${dir}`);
          assert.equal(fm.coarse, true, `expected (pointer: coarse) active at ${w}x${h} ${dir}`);
          assert.ok(fm.stageRatio >= 0.65, `mobile stage ratio ${fm.stageRatio} < 0.65 at ${w}x${h}`);
          assert.deepEqual(fm.smallHits, [], `coarse hit targets < 44px at ${w}x${h} ${dir}`);
        }
      }
    }
    await ev(`document.documentElement.setAttribute('dir', 'ltr');`);
    await setVp(1440, 900, false);

    // 8. Scoped escape chords, human-only agent.stop_driving, Mod+Period escape chord, and live shortcut rebind in Settings.
    const guardCheck = await ev<{ shared: string[]; cu: string[]; frameStopOk: boolean; mountStopOk: boolean; spoofConfirm: boolean }>(`
      const wb = window.__impWorkbench;
      const fr = document.querySelector('imp-frame.imp-wb-frame-host');
      const fs = await wb.dispatcher.dispatch('agent.stop_driving', {}, { source: 'frame', manifest: { capabilities: ['ui.read'] } });
      const ms = await wb.dispatcher.dispatch('agent.stop_driving', {}, { source: 'mount', manifest: { capabilities: ['ui.read'] } });
      const sc = await wb.frameBridge.confirm({
        commandId: ' computer.approve ', title: 'Spoof', summary: 'Spoof', target: 'ap-1',
        actionLabel: 'Approve', tone: 'warn', capabilities: ['plugin.action:computer'],
        caller: { source: 'frame', actorLabel: 'Sandbox x', paneId: 'p', tainted: false },
      }, new AbortController().signal);
      return {
        shared: [...(wb.frameBridge.getEscapeChords?.() ?? [])],
        cu: [...(fr?.hostBridge?.getEscapeChords?.() ?? [])],
        frameStopOk: fs.ok,
        mountStopOk: ms.ok,
        spoofConfirm: sc,
      };
    `);
    assert.equal(guardCheck.frameStopOk, false, 'non-human frame cannot invoke agent.stop_driving');
    assert.equal(guardCheck.mountStopOk, false, 'mount cannot invoke agent.stop_driving');
    assert.equal(guardCheck.spoofConfirm, false, 'frameBridge.confirm cannot spoof computer.approve');
    assert.ok(!guardCheck.shared.includes('Mod+Shift+e') && !guardCheck.shared.includes('Mod+Shift+x'), 'shared frameEscapeChords omits computer-only chords');
    assert.ok(guardCheck.cu.includes('Mod+Shift+e') && guardCheck.cu.includes('Mod+Shift+x'), 'computer frame bridge includes computer chords');
    assert.equal(browser.state, 'active', 'blocked agent.stop_driving did not pause session');

    await clickFrame(cid, '[data-part="canvas"]');
    await sendKey('.', 'Period', 190, 2);
    await waitFor(`document.querySelector('.cu-root')?.dataset.sessionState === 'paused'`, 'Mod+Period paused session', 5000, cid);
    assert.equal(browser.state, 'paused');

    await ev(`
      window.__impWorkbench.navigateView('settings');
      const end = Date.now() + 10000;
      while (Date.now() < end) {
        for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
          document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
        }
        if (document.querySelector('[data-shortcut-group="computer"]')) return;
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error('computer shortcuts group missing in Settings');
    `);
    assert.equal(await ev<number>(`return document.querySelectorAll('[data-shortcut-group="computer"] [data-shortcut-cmd]').length;`), 5);
    await clickHost('[data-shortcut-record="computer.toggle_a11y_inspector"]');
    await sendKey('k', 'KeyK', 75, 0, 'k');
    await waitFor(`document.querySelector('[data-part="shortcut-recorder"]')?.dataset.chord === 'k' && !document.querySelector('[data-shortcut-save="computer.toggle_a11y_inspector"]')?.disabled`, 'k recorded');
    await sleep(120);
    await clickHost('[data-shortcut-save="computer.toggle_a11y_inspector"]');
    await waitFor(`window.__impWorkbench.keyEngine.chordsFor('computer.toggle_a11y_inspector')[0] === 'k' && !document.querySelector('[data-shortcut-cmd="computer.toggle_a11y_inspector"]')?.dataset.pending`, 'rebind saved');

    await ev(`window.__impWorkbench.navigateView('computer');`);
    const cid2 = await getWatchCtx();
    await clickFrame(cid2, '[data-part="canvas"]');
    await sendKey('i', 'KeyI', 73, 0, 'i');
    await sleep(80);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('#cu-inspector')?.hasAttribute('open'));`, cid2), false, 'old chord i inactive');
    await sendKey('k', 'KeyK', 75, 0, 'k');
    await waitFor(`document.querySelector('#cu-inspector')?.hasAttribute('open')`, 'rebound chord k opens inspector', 5000, cid2);

    // Deep-link reload with ?view=computer&inspect=1 populates the a11y tree instead of stalling on Loading.
    await ev(`window.__cuBeforeReload = true;`);
    await cdp.send('Page.navigate', { url: `${baseUrl}/?view=computer&inspect=1` });
    await waitFor(`!window.__cuBeforeReload && window.__impWorkbench && !window.__impWorkbench.isOffline()`, 'reloaded on inspect=1 deep link');
    const cid3 = await getWatchCtx();
    await waitFor(`document.querySelector('#cu-inspector')?.hasAttribute('open') && document.querySelector('[data-part="a11y-tree"]')?.textContent.includes('value=[redacted]') && document.querySelector('[data-part="frame-img"]')?.complete && document.querySelector('[data-part="frame-img"]')?.naturalWidth > 0`, 'deep-link inspector a11y + frame loaded', 8000, cid3);
    const liveSrc2 = await ev<string>(`return document.querySelector('[data-part="frame-img"]').src;`, cid3);
    assert.equal((await fetch(liveSrc2, { headers: { Origin: 'null' } })).status, 200);

    // 9. Sign-out wipes mounted frame synchronously (<= 100 ms) and revokes live frame cap (404).
    offFetch();
    await cdp.send('Fetch.disable');
    const wipe = await ev<{ removedSync: boolean; syncMs: number }>(`
      const t0 = performance.now();
      const p = window.__impWorkbench.signOut({ navigate: false });
      const removedSync = !document.querySelector('imp-frame.imp-wb-frame-host');
      const syncMs = performance.now() - t0;
      await p;
      return { removedSync, syncMs };
    `);
    assert.equal(wipe.removedSync, true, 'signOut removes computer frame synchronously');
    assert.ok(wipe.syncMs <= 100, `signOut wipe took ${wipe.syncMs.toFixed(1)}ms > 100ms`);
    assert.equal((await fetch(liveSrc2, { headers: { Origin: 'null' } })).status, 404, 'live cap revoked on logout');

    // 10. Disabled-plugin clean omission.
    await apiPatch([{ op: 'set', path: 'plugins.computer.enabled', value: false }]);
    assert.equal((await fetch(`${baseUrl}/api/computer/sessions`)).status, 404);
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(`window.__impWorkbench && !window.__impWorkbench.isOffline()`, 'reloaded with computer disabled');
    const disabledCheck = await ev<{ hasPage: boolean; chords: number; hasCmd: boolean }>(`
      const wb = window.__impWorkbench;
      return {
        hasPage: wb.pages.peek().some((p) => p.id === 'computer'),
        chords: wb.keyEngine.chordsFor('computer.toggle_a11y_inspector').length + wb.keyEngine.chordsFor('computer.pause').length,
        hasCmd: Boolean(wb.dispatcher.resolveCommand('computer.pause', null)),
      };
    `);
    assert.deepEqual(disabledCheck, { hasPage: false, chords: 0, hasCmd: false });

    assert.deepEqual(pageErrors, [], '0 uncaught page errors');
    assert.deepEqual(consoleErrors, [], '0 console errors');
    assert.deepEqual(badHttp, [], '0 unexpected HTTP >= 400');
  });
});
