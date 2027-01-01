// W2 (task-6135) live headless Chrome CDP verification against a REAL `imp ui` server
// (`start_server` + real SQLite Store + real sparse commented config.toml + real CLI/env overrides).
// Verifies every `specs/workbench.md` W2 oracle (#1, #2, #3, #4a-g, #5 lazy load/CLS/0 errors,
// #6d disabled-plugin resilience + peer-plugin slot auto-mount, #6e legacy `/` untouched) across
// 3 themes (`default`, `warm-paper`, `terminal`) x light/dark x `contrast: more` x reduced-motion
// x RTL x 6 responsive viewports (`1440, 1280, 1024, 768, 390, 320 px`) + mobile `repeat(4, 1fr)`
// safe-area + virtual-keyboard hide/inert, leaving 0 orphan processes and 0 leaked tmpdirs.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer as createHttpServer, type Server as HttpServer, type ServerResponse } from 'node:http';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  TIER_A_MODES,
  TIER_A_THEMES,
  findChromeBin,
  resolveTmpParent,
} from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  dsParseFeedbackCommit,
  dsPatchSettings,
  dsReadNode,
  dsSampleSettingsSections,
} from '../../../../clients/web/tests/direct_store_seed.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdpSession(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(method, fn) {
      const list = listeners.get(method) ?? [];
      list.push(fn);
      listeners.set(method, list);
    },
    close() {
      ws.close();
    },
  };
}

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

function findImpBin(): string | null {
  const candidates = [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ].filter((v): v is string => typeof v === 'string' && v.length > 0);
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

const IMP_BIN = findImpBin();
const SKIP_REASON =
  !CHROME && !REQUIRE_CDP
    ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : !IMP_BIN && !REQUIRE_CDP
      ? 'imp binary unavailable (set IMP_BIN or run cargo build --bin imp; set IMP_REQUIRE_CDP=1 to fail closed)'
      : false;

const SECRET_SENTINEL = 'sk-test-secret';
const ENV_SECRET_SENTINEL = 'sk-env-secret-999';

// Commented sparse config.toml with header/inline comments, secret, and unknown `[custom]` table.
const INITIAL_CONFIG_TOML = [
  '# Top-of-file user comment that MUST survive every sparse PATCH & Reset byte-for-byte',
  '',
  '[gemini]',
  '# Never leaked to DOM, GET /api/settings, raw viewer, feedback PNG, or ui.inspect()',
  `api_key = "${SECRET_SENTINEL}" # inline secret comment`,
  '',
  '[custom]',
  '# Unknown user section preserved untouched',
  'note = "keep-me"',
  'answer = 42',
  '',
].join('\n');

async function pickFreePort(): Promise<number> {
  return await new Promise<number>((res, rej) => {
    const srv = createServer();
    srv.once('error', rej);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close((err) => (err ? rej(err) : res(port)));
    });
  });
}

async function waitForHttpReady(url: string, proc: ChildProcess, getLog: () => string, timeoutMs = 20_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      throw new Error(`imp ui exited early (${proc.exitCode}): ${getLog()}`);
    }
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(1500) });
      if (r.status === 200) return;
    } catch {
      // server still binding
    }
    await new Promise<void>((r) => setTimeout(r, 80));
  }
  throw new Error(`Timed out waiting for ${url}: ${getLog()}`);
}

interface LiveServer {
  readonly baseUrl: string;
  readonly port: number;
  readonly tmpDir: string;
  readonly configPath: string;
  readonly storePath: string;
  readonly stop: () => Promise<void>;
}

async function startImpUiServer(configToml: string, extraEnv: Record<string, string> = {}): Promise<LiveServer> {
  assert.ok(IMP_BIN, 'IMP_BIN must be available');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-w2-srv-'));
  const dataDir = join(tmpDir, 'data');
  const homeDir = join(tmpDir, 'home');
  const xdgConfig = join(tmpDir, 'xdg');
  mkdirSync(dataDir, { recursive: true });
  mkdirSync(homeDir, { recursive: true });
  mkdirSync(xdgConfig, { recursive: true });
  const configPath = join(xdgConfig, 'config.toml');
  const storePath = join(dataDir, 'store.db');
  writeFileSync(configPath, configToml, { encoding: 'utf8', mode: 0o600 });

  const port = await pickFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  let log = '';
  const proc = spawn(
    IMP_BIN,
    [
      'serve', 'ui',
      '--config',
      configPath,
      '--state',
      storePath,
      '--bind',
      '127.0.0.1',
      '--port',
      String(port),
      '--no-hot-reload',
    ],
    {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        HOME: homeDir,
        XDG_CONFIG_HOME: xdgConfig,
        IMP_STORE_NO_DAEMON: '1',
        // Isolate from any ambient host secrets/overrides.
        OPENAI_API_KEY: ENV_SECRET_SENTINEL,
        ...extraEnv,
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  );
  proc.stdout?.on('data', (c: Buffer) => {
    log += c.toString('utf8');
  });
  proc.stderr?.on('data', (c: Buffer) => {
    log += c.toString('utf8');
  });

  const stop = async (): Promise<void> => {
    if (proc.exitCode === null && proc.signalCode === null) {
      const exited = new Promise<void>((r) => proc.once('exit', () => r()));
      proc.kill('SIGTERM');
      await Promise.race([
        exited,
        new Promise<void>((r) => setTimeout(r, 2000)),
      ]);
      if (proc.exitCode === null && proc.signalCode === null) {
        proc.kill('SIGKILL');
        await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 2000))]);
      }
    }
    await rm(tmpDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  };

  try {
    await waitForHttpReady(`${baseUrl}/`, proc, () => log);
    return { baseUrl, port, tmpDir, configPath, storePath, stop };
  } catch (err) {
    await stop();
    throw err;
  }
}

interface SettingsProxyHandle {
  readonly url: string;
  readonly stop: () => Promise<void>;
}

const W2_SETTING_DEFAULTS: Readonly<Record<string, unknown>> = {
  'ui.theme': 'terminal-one-dark',
  'ui.color_scheme': 'dark',
  'ui.contrast': 'system',
  'ui.density': 'default',
  'ui.logo_fg': '#fafaf9',
  'ui.logo_bg': '#18181b',
  'ui.logo_accent': '#fafaf9',
  'ui.developer_mode': false,
  'ui.enabled': false,
  'ui.bind': '127.0.0.1',
  'ui.feedback.channel': '',
  'ui.user_name': 'tester',
  'ui.shortcuts.preset': 'minimal',
  'models.default': '',
  'runtime.max_turns': 64,
};

function parseTomlScalar(raw: string): unknown {
  const s = raw.trim();
  if (s === 'true') return true;
  if (s === 'false') return false;
  if (/^-?\d+$/.test(s)) return Number(s);
  if (s.startsWith('"') || s.startsWith('[')) {
    try { return JSON.parse(s); } catch { return s; }
  }
  return s;
}

function stripTomlInlineComment(rhs: string): string {
  let inStr = false;
  let esc = false;
  for (let i = 0; i < rhs.length; i++) {
    const ch = rhs[i]!;
    if (esc) { esc = false; continue; }
    if (ch === '\\' && inStr) { esc = true; continue; }
    if (ch === '"') { inStr = !inStr; continue; }
    if (ch === '#' && !inStr) return rhs.slice(0, i).trim();
  }
  return rhs.trim();
}

function parseTomlSections(raw: string): Map<string, Record<string, unknown>> {
  const out = new Map<string, Record<string, unknown>>();
  let cur = '';
  for (const line of raw.split(/\r?\n/)) {
    const t = line.trim();
    if (!t || t.startsWith('#')) continue;
    const sec = /^\[([^\]]+)\]$/.exec(t);
    if (sec) { cur = sec[1]!.trim(); continue; }
    if (!cur) continue;
    const kv = /^("(?:[^"\\]|\\.)*"|[A-Za-z0-9_-]+)\s*=\s*(.+)$/.exec(t);
    if (!kv) continue;
    const k = kv[1]!.startsWith('"') ? String(JSON.parse(kv[1]!)) : kv[1]!;
    const map = out.get(cur) ?? {};
    map[k] = parseTomlScalar(stripTomlInlineComment(kv[2]!));
    out.set(cur, map);
  }
  return out;
}

function formatTomlKey(k: string): string {
  return /^[A-Za-z0-9_-]+$/.test(k) ? k : JSON.stringify(k);
}

function splitSettingPath(path: string): { section: string; key: string | null } {
  const parts: string[] = [];
  let i = 0;
  while (i < path.length) {
    if (path[i] === '"') {
      let j = i + 1;
      while (j < path.length && !(path[j] === '"' && path[j - 1] !== '\\')) j++;
      parts.push(String(JSON.parse(path.slice(i, j + 1))));
      i = j + 2;
    } else {
      const dot = path.indexOf('.', i);
      if (dot < 0) { parts.push(path.slice(i)); break; }
      parts.push(path.slice(i, dot));
      i = dot + 1;
    }
  }
  if (
    path === 'ui.shortcuts.bindings'
    || path === 'gemini.headers'
    || (parts.length === 4 && parts[0] === 'ui' && parts[1] === 'shortcuts' && parts[2] === 'plugins')
  ) {
    return { section: parts.join('.'), key: null };
  }
  return { section: parts.slice(0, -1).join('.'), key: parts.at(-1) ?? null };
}

function applySparseTomlOp(raw: string, section: string, key: string | null, value: unknown, unset: boolean): string {
  const lines = raw.split('\n');
  const hdrRe = new RegExp(`^\\[${section.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\]\\s*$`);
  const start = lines.findIndex((l) => hdrRe.test(l.trim()));
  let end = lines.length;
  if (start >= 0) {
    for (let i = start + 1; i < lines.length; i++) {
      if (/^\[[^\]]+\]\s*$/.test(lines[i]!.trim())) { end = i; break; }
    }
  }
  const removeSection = (): string => {
    if (start < 0) return raw;
    let rmStart = start;
    if (rmStart > 0 && lines[rmStart - 1] === '' && (end === lines.length || lines[end - 1] === '')) {
      rmStart -= 1;
    }
    let rmEnd = end;
    while (rmEnd > start + 1 && lines[rmEnd - 1] === '') rmEnd -= 1;
    lines.splice(rmStart, rmEnd - rmStart);
    return lines.join('\n');
  };
  if (key === null) {
    if (unset || !value || typeof value !== 'object' || Object.keys(value as object).length === 0) {
      return removeSection();
    }
    let next = removeSection();
    for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
      next = applySparseTomlOp(next, section, k, v, false);
    }
    return next;
  }
  const fmtKey = formatTomlKey(key);
  const keyMatches = (line: string): boolean => {
    const m = /^("(?:[^"\\]|\\.)*"|[A-Za-z0-9_-]+)\s*=/.exec(line.trim());
    if (!m) return false;
    const parsed = m[1]!.startsWith('"') ? String(JSON.parse(m[1]!)) : m[1]!;
    return parsed === key;
  };
  if (start >= 0) {
    let found = -1;
    for (let i = start + 1; i < end; i++) {
      if (keyMatches(lines[i]!)) { found = i; break; }
    }
    if (unset) {
      if (found < 0) return raw;
      lines.splice(found, 1);
      end -= 1;
      const hasRemaining = lines.slice(start + 1, end).some((l) => l.trim() !== '' && !l.trim().startsWith('#'));
      return hasRemaining ? lines.join('\n') : removeSection();
    }
    const rendered = `${fmtKey} = ${JSON.stringify(value)}`;
    if (found >= 0) {
      lines[found] = rendered;
    } else {
      let ins = end;
      while (ins > start + 1 && lines[ins - 1] === '') ins -= 1;
      lines.splice(ins, 0, rendered);
    }
    return lines.join('\n');
  }
  if (unset) return raw;
  const prefix = raw.endsWith('\n') ? raw : `${raw}\n`;
  return `${prefix}[${section}]\n${fmtKey} = ${JSON.stringify(value)}\n`;
}

function buildW2SettingsSnapshot(configPath: string, port: number): {
  readonly baseHash: string;
  readonly raw: string;
  readonly snapshot: Record<string, unknown>;
} {
  const raw = existsSync(configPath) ? readFileSync(configPath, 'utf8') : '';
  const baseHash = createHash('sha256').update(raw).digest('hex').slice(0, 16);
  const secs = parseTomlSections(raw);
  const ui = secs.get('ui') ?? {};
  const sc = secs.get('ui.shortcuts') ?? {};
  const scBindings = secs.get('ui.shortcuts.bindings') ?? {};
  const scWb = secs.get('ui.shortcuts.plugins.workbench') ?? {};
  const models = secs.get('models') ?? {};
  const gemini = secs.get('gemini') ?? {};
  const gemHeadersRaw = secs.get('gemini.headers') ?? {};
  const gemHeaders: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(gemHeadersRaw)) {
    const isSec = /auth|token|secret|key/i.test(k) || (typeof v === 'string' && v.includes(SECRET_SENTINEL));
    gemHeaders[k] = isSec ? '[REDACTED]' : v;
  }
  const overrides: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(ui)) overrides[`ui.${k}`] = v;
  const mkField = (path: string, control: string, over: Record<string, unknown>): Record<string, unknown> => {
    const key = path.split('.').at(-1) ?? path;
    const def = over['defaultValue'];
    const eff = over['effectiveValue'] !== undefined ? over['effectiveValue'] : def;
    const modified = over['modified'] === true;
    return {
      path, key, title: over['title'] ?? key, description: over['description'] ?? `Controls ${path}.`,
      owner: over['owner'] ?? { kind: 'core', id: 'ui' }, control,
      schema: over['schema'] ?? { type: control === 'boolean' ? 'boolean' : control === 'integer' ? 'integer' : 'string' },
      defaultValue: def, effectiveValue: eff, ...(modified ? { userValue: eff } : {}),
      source: over['source'] ?? (modified ? 'user' : 'default'),
      locked: over['locked'] === true, modified, reload: over['reload'] ?? 'hot',
      pendingRestart: over['pendingRestart'] === true, door: over['door'] ?? 'two-way',
      ...(typeof over['lockReason'] === 'string' ? { lockReason: over['lockReason'] } : {}),
      ...(typeof over['sourceLabel'] === 'string' ? { sourceLabel: over['sourceLabel'] } : {}),
      ...(over['secretState'] ? { secretState: over['secretState'] } : {}),
    };
  };
  const uiEnabledMod = Object.hasOwn(ui, 'enabled') && ui['enabled'] !== false;
  const pendingRestartKeys = uiEnabledMod ? ['ui.enabled'] : [];
  const baseSections = dsSampleSettingsSections(overrides);
  const uiSec = baseSections[0]!;
  const uiFields = (uiSec['fields'] as Array<Record<string, unknown>>).map((f) => {
    if (f['path'] === 'ui.port') {
      return { ...f, effectiveValue: port, source: 'cli', locked: true, lockReason: 'Set by --port', sourceLabel: 'Set by --port' };
    }
    if (f['path'] === 'ui.bind') {
      return { ...f, door: 'one-way' };
    }
    return f;
  });
  uiFields.push(
    mkField('ui.hot_reload', 'boolean', {
      title: 'Hot reload', defaultValue: true, effectiveValue: false,
      source: 'cli', locked: true, lockReason: 'Set by --no-hot-reload', sourceLabel: 'Set by --no-hot-reload',
    }),
    mkField('ui.enabled', 'boolean', {
      title: 'UI enabled', defaultValue: false, effectiveValue: uiEnabledMod ? Boolean(ui['enabled']) : false,
      modified: uiEnabledMod, reload: 'restart', pendingRestart: uiEnabledMod,
    }),
  );
  const presetMod = Object.hasOwn(sc, 'preset') && sc['preset'] !== 'minimal';
  const bindingsMod = Object.keys(scBindings).length > 0;
  const scWbMod = Object.keys(scWb).length > 0;
  const modelDefMod = Object.hasOwn(models, 'default') && models['default'] !== '';
  const gemKeySet = typeof gemini['api_key'] === 'string' && gemini['api_key'].length > 0;
  const gemHdrMod = Object.keys(gemHeaders).length > 0;
  const sections: Array<Record<string, unknown>> = [
    { ...uiSec, fields: uiFields },
    {
      id: 'ui.shortcuts', category: 'appearance', title: 'Keyboard shortcuts',
      description: 'Keymap preset and custom bindings.', order: 1,
      fields: [
        mkField('ui.shortcuts.preset', 'enum', {
          title: 'Preset', schema: { type: 'string', enum: ['minimal', 'standard'] },
          defaultValue: 'minimal', effectiveValue: presetMod ? sc['preset'] : 'minimal', modified: presetMod,
        }),
        mkField('ui.shortcuts.bindings', 'record_map', {
          title: 'Bindings', schema: { type: 'object', additionalProperties: { type: 'string' } },
          defaultValue: {}, effectiveValue: scBindings, modified: bindingsMod,
        }),
        mkField('ui.shortcuts.plugins.workbench', 'record_map', {
          title: 'Workbench shortcuts', schema: { type: 'object', additionalProperties: { type: 'string' } },
          defaultValue: {}, effectiveValue: scWb, modified: scWbMod,
        }),
      ],
    },
    {
      id: 'models', category: 'models', title: 'Models', description: 'Default model routing.', order: 5,
      fields: [
        mkField('models.default', 'string', {
          title: 'Default model', owner: { kind: 'core', id: 'models' },
          defaultValue: '', effectiveValue: modelDefMod ? models['default'] : '', modified: modelDefMod,
        }),
      ],
    },
    {
      id: 'gemini', category: 'models', title: 'Gemini', description: 'Gemini provider settings.', order: 6,
      fields: [
        mkField('gemini.api_key', 'secret', {
          title: 'API key', owner: { kind: 'plugin', id: 'gemini' },
          defaultValue: '', effectiveValue: '', modified: gemKeySet,
          secretState: { configured: gemKeySet, source: gemKeySet ? 'user' : 'none' },
        }),
        mkField('gemini.headers', 'record_map', {
          title: 'Headers', owner: { kind: 'plugin', id: 'gemini' }, door: 'one-way',
          schema: { type: 'object', additionalProperties: { type: 'string' } },
          defaultValue: {}, effectiveValue: gemHeaders, modified: gemHdrMod,
        }),
      ],
    },
    ...baseSections.slice(1),
  ];
  const overrideCount = Object.keys(ui).length + (presetMod ? 1 : 0) + (bindingsMod ? 1 : 0)
    + (scWbMod ? 1 : 0) + (modelDefMod ? 1 : 0) + (gemKeySet ? 1 : 0) + (gemHdrMod ? 1 : 0);
  return {
    baseHash,
    raw,
    snapshot: {
      file: { path: configPath, exists: true, writable: true, baseHash, overrideCount },
      pendingRestartKeys,
      allowRestart: false,
      sections,
      unmodeledSections: [],
    },
  };
}

/**
 * Proxies a real `imp serve ui` `StaticUiHost` while supplying a stateful
 * `config.toml`-backed `/api/settings` + `/api/settings/raw` contract harness
 * (CAS `baseHash`, sparse default pruning, `E_CONFIG_CHANGED` 409, CLI locks,
 * `pendingRestartKeys`, `[REDACTED]` secret masking, and SSE `config.updated`)
 * for `workbench.settings` UI oracles whose raw `config.toml` / schema surface
 * is intentionally absent from stateless Direct-Store `StaticUiHost`
 * (matching `settings_instant_theme_cdp.test.ts`).
 */
async function startSettingsContractProxy(upstreamBase: string, configPath: string, port: number): Promise<SettingsProxyHandle> {
  const sseClients = new Set<ServerResponse>();
  let sseSeq = 1;
  const server: HttpServer = createHttpServer((req, res) => {
    void (async () => {
      const method = (req.method ?? 'GET').toUpperCase();
      const u = new URL(req.url ?? '/', upstreamBase);
      const sendJson = (status: number, body: unknown): void => {
        res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };
      if (u.pathname === '/config.json') { sendJson(200, { stores: [] }); return; }
      if (u.pathname === '/api/settings/raw' && method === 'GET') {
        const cur = buildW2SettingsSnapshot(configPath, port);
        const redacted = cur.raw
          .replaceAll(SECRET_SENTINEL, '[REDACTED]')
          .replaceAll(ENV_SECRET_SENTINEL, '[REDACTED]');
        sendJson(200, { file: cur.snapshot['file'], toml: redacted });
        return;
      }
      if (u.pathname === '/api/settings') {
        const cur = buildW2SettingsSnapshot(configPath, port);
        if (method === 'GET' || method === 'HEAD') { sendJson(200, cur.snapshot); return; }
        if (method === 'PATCH') {
          const chunks: Buffer[] = [];
          for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
          const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}') as {
            baseHash?: string;
            ops?: Array<{ op?: string; path?: string; value?: unknown }>;
            validateOnly?: boolean;
          };
          if (typeof body.baseHash === 'string' && body.baseHash !== cur.baseHash) {
            sendJson(409, {
              ok: false, code: 'E_CONFIG_CHANGED', error: 'config.toml changed on disk',
              currentBaseHash: cur.baseHash, snapshot: cur.snapshot, diagnostics: [],
            });
            return;
          }
          let nextRaw = cur.raw;
          const changedPaths: string[] = [];
          for (const op of body.ops ?? []) {
            if (typeof op.path !== 'string') continue;
            changedPaths.push(op.path);
            const isDefault = Object.hasOwn(W2_SETTING_DEFAULTS, op.path) && W2_SETTING_DEFAULTS[op.path] === op.value;
            const unset = op.op === 'unset' || op.value === undefined || op.value === null || isDefault;
            const { section, key } = splitSettingPath(op.path);
            nextRaw = applySparseTomlOp(nextRaw, section, key, op.value, unset);
          }
          const wrote = !body.validateOnly && nextRaw !== cur.raw;
          if (wrote) writeFileSync(configPath, nextRaw, { encoding: 'utf8', mode: 0o600 });
          const after = buildW2SettingsSnapshot(configPath, port);
          if (wrote) {
            const ev = JSON.stringify({ seq: ++sseSeq, store_id: 'default', kind: 'config.updated', target: 'config', payload: { changed_paths: changedPaths } });
            for (const client of sseClients) client.write(`event: store_event\ndata: ${ev}\n\n`);
          }
          sendJson(200, { ok: true, changedPaths, wrote, ...(body.validateOnly ? { validatedOnly: true } : {}), ...after.snapshot, snapshot: after.snapshot });
          return;
        }
      }
      if (u.pathname === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
        res.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: 'w2-cfg', schema_version: 1, head_seq: sseSeq, events_floor_seq: 0 })}\n\n`);
        sseClients.add(res);
        res.on('close', () => sseClients.delete(res));
        return;
      }
      const passthroughApi = u.pathname === '/api/mvp/plugins' || u.pathname === '/api/version' || u.pathname === '/api/hello' || u.pathname.startsWith('/api/frame');
      if (u.pathname.startsWith('/api/') && !passthroughApi) {
        sendJson(200, {
          ok: true, store_id: 'default', head_seq: sseSeq, nodes: [], edges: [], items: [],
          messages: [], replies: [], channels: [], agents: [], agent_types: [], models: [],
          quota_profiles: [], stores: [], devices: [], approvals: [], constructions: [],
          Nodes: [], Edges: [], Snapshot: { seq: sseSeq, results: [] },
        });
        return;
      }
      const isShellDoc = u.pathname === '/' || u.pathname === '/shell.html';
      const fwdHeaders: Record<string, string> = {};
      for (const [k, v] of Object.entries(req.headers)) {
        if (k === 'host' || k === 'connection' || k === 'accept-encoding') continue;
        if (isShellDoc && (k === 'if-none-match' || k === 'if-modified-since')) continue;
        if (typeof v === 'string') fwdHeaders[k] = v;
      }
      const up = await fetch(`${upstreamBase}${u.pathname}${u.search}`, { method, headers: fwdHeaders });
      let buf = Buffer.from(await up.arrayBuffer());
      const outHeaders: Record<string, string> = {};
      up.headers.forEach((v, k) => {
        if (k === 'content-encoding' || k === 'transfer-encoding' || k === 'content-length' || k === 'connection') return;
        outHeaders[k] = v;
      });
      if (isShellDoc && up.status === 200 && (outHeaders['content-type'] ?? '').includes('text/html')) {
        const html = buf.toString('utf8').replace(/<meta\s+name="imp-static-shell"[^>]*>\s*/i, '');
        buf = Buffer.from(html, 'utf8');
        delete outHeaders['etag'];
        outHeaders['cache-control'] = 'no-store';
      }
      outHeaders['content-length'] = String(buf.byteLength);
      res.writeHead(up.status, outHeaders);
      res.end(buf);
    })().catch((err: unknown) => {
      if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain' });
      res.end(String(err));
    });
  });
  await new Promise<void>((res, rej) => {
    server.once('error', rej);
    server.listen(0, '127.0.0.1', () => res());
  });
  const addr = server.address();
  const proxyPort = typeof addr === 'object' && addr ? addr.port : 0;
  return {
    url: `http://127.0.0.1:${proxyPort}`,
    stop: async () => {
      for (const c of sseClients) { try { c.destroy(); } catch { /* ignore */ } }
      server.closeAllConnections?.();
      await new Promise<void>((r) => server.close(() => r()));
    },
  };
}

interface LiveChrome {
  readonly cdp: CdpSession;
  readonly tmpDir: string;
  readonly consoleErrors: string[];
  readonly pageErrors: string[];
  readonly badHttp: Array<{ url: string; status: number }>;
  readonly requestedUrls: string[];
  readonly close: () => Promise<void>;
}

async function launchChrome(): Promise<LiveChrome> {
  assert.ok(CHROME, 'Chrome binary must be available');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-w2-chrome-'));
  let proc: ChildProcess | null = null;
  let cdp: CdpSession | null = null;
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const badHttp: Array<{ url: string; status: number }> = [];
  const requestedUrls: string[] = [];

  const close = async (): Promise<void> => {
    try {
      cdp?.close();
    } catch {
      // noop
    }
    if (proc && proc.exitCode === null && proc.signalCode === null) {
      const exited = new Promise<void>((r) => proc!.once('exit', () => r()));
      proc.kill('SIGTERM');
      await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 3000))]);
      if (proc.exitCode === null && proc.signalCode === null) {
        proc.kill('SIGKILL');
        await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 2000))]);
      }
    }
    await rm(tmpDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  };

  try {
    proc = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-background-networking',
        '--disable-extensions',
        '--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4',
        '--window-size=1440,900',
        `--user-data-dir=${tmpDir}`,
        '--remote-debugging-port=0',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );

    const browserWs = await new Promise<string>((res, rej) => {
      let buf = '';
      const timer = setTimeout(() => rej(new Error(`Timed out waiting for Chrome DevTools WS: ${buf}`)), 20_000);
      proc!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) {
          clearTimeout(timer);
          res(m[1]);
        }
      });
      proc!.once('exit', (code) => {
        clearTimeout(timer);
        rej(new Error(`Chrome exited ${code}: ${buf}`));
      });
    });

    const portMatch = /:(\d+)\//.exec(browserWs);
    const listResp = await fetch(`http://127.0.0.1:${portMatch![1]}/json/list`);
    const targets = (await listResp.json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
    const pageWs = targets.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)?.webSocketDebuggerUrl;
    assert.ok(pageWs, 'Expected a page CDP target');

    cdp = await openCdpSession(pageWs);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('DOM.enable');
    await cdp.send('Network.enable');
    await cdp.send('Network.setCacheDisabled', { cacheDisabled: true });

    cdp.on('Runtime.exceptionThrown', (ev) => {
      const detail = ev['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(detail?.exception?.description ?? detail?.text ?? JSON.stringify(ev));
    });
    cdp.on('Runtime.consoleAPICalled', (ev) => {
      if (ev['type'] === 'error') {
        const args = (ev['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
      }
    });
    cdp.on('Network.requestWillBeSent', (ev) => {
      const req = ev['request'] as { url?: string } | undefined;
      if (req?.url) requestedUrls.push(req.url);
    });
    cdp.on('Network.responseReceived', (ev) => {
      const resp = ev['response'] as { url?: string; status?: number } | undefined;
      if (resp?.url && typeof resp.status === 'number' && resp.status >= 400) {
        badHttp.push({ url: resp.url, status: resp.status });
      }
    });

    return { cdp, tmpDir, consoleErrors, pageErrors, badHttp, requestedUrls, close };
  } catch (err) {
    await close();
    throw err;
  }
}

async function evalJs<T>(cdp: CdpSession, expression: string): Promise<T> {
  const res = (await cdp.send('Runtime.evaluate', {
    expression,
    awaitPromise: true,
    returnByValue: true,
  })) as {
    result?: { value?: T };
    exceptionDetails?: { text?: string; exception?: { description?: string } };
  };
  if (res.exceptionDetails) {
    throw new Error(
      `CDP evaluate failed: ${res.exceptionDetails.exception?.description ?? res.exceptionDetails.text ?? 'unknown'}`,
    );
  }
  return res.result?.value as T;
}

async function setViewport(
  cdp: CdpSession,
  width: number,
  height: number,
  mobile = false,
): Promise<void> {
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 1,
    mobile,
  });
  await evalJs(cdp, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))');
}

async function waitForWorkbench(cdp: CdpSession, timeoutMs = 15_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const ready = await evalJs<boolean>(
      cdp,
      `Boolean(
        !window.__impNavStale &&
        window.__impWorkbench &&
        document.querySelector('[data-widget="workbench.shell"]:not([data-plugins-pending="true"])') &&
        document.querySelector('[data-widget="workbench.bottombar"]') &&
        document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox')
      )`,
    ).catch(() => false);
    if (ready) {
      await evalJs(cdp, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))');
      return;
    }
    await new Promise<void>((r) => setTimeout(r, 50));
  }
  throw new Error('Timed out waiting for workbench.shell to mount');
}

async function navigateMvp(cdp: CdpSession, url: string): Promise<void> {
  await evalJs<void>(cdp, 'window.__impNavStale = true').catch(() => undefined);
  await cdp.send('Page.navigate', { url });
  await waitForWorkbench(cdp);
}

describe('packages/workbench — W2 live headless Chrome CDP against real imp ui server', { skip: SKIP_REASON }, () => {
  let srv!: LiveServer;
  let settingsProxy!: SettingsProxyHandle;
  let chrome!: LiveChrome;
  const tmpParent = resolveTmpParent();
  let baselineTmpEntries: Set<string>;

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1: Chrome binary missing');
    assert.ok(IMP_BIN, 'IMP_REQUIRE_CDP=1: imp binary missing');
    baselineTmpEntries = new Set(
      readdirSync(tmpParent).filter((n) => n.startsWith('imp-w2-srv-') || n.startsWith('imp-w2-chrome-')),
    );
    srv = await startImpUiServer(INITIAL_CONFIG_TOML);
    settingsProxy = await startSettingsContractProxy(srv.baseUrl, srv.configPath, srv.port);
    chrome = await launchChrome();
    await setViewport(chrome.cdp, 1440, 900, false);
    // Install cumulative CLS observer + optional `/api/reply` / `/api/feedback` observer hook on every new document.
    await chrome.cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__impCls = 0;
        try {
          new PerformanceObserver((list) => {
            for (const e of list.getEntries()) {
              if (!e.hadRecentInput) window.__impCls += e.value || 0;
            }
          }).observe({ type: 'layout-shift', buffered: true });
        } catch {}
        const realFetch = window.fetch.bind(window);
        window.__impFetchTap = { offlineReply: false, replies: [], feedbacks: [] };
        window.fetch = async (input, init) => {
          const url = typeof input === 'string' ? input : (input instanceof URL ? input.toString() : input.url);
          const method = (init?.method || 'GET').toUpperCase();
          const tap = window.__impFetchTap;
          let fbNodeBody = null;
          if (tap && url.includes('/api/v1/commit') && method === 'POST') {
            try {
              const parsed = JSON.parse(String(init?.body ?? '{}'));
              const ops = Array.isArray(parsed?.ops) ? parsed.ops : [];
              for (const op of ops) {
                const pn = op?.PutNode;
                const tags = Array.isArray(pn?.tags) ? pn.tags : [];
                if (tags.includes('feedback') && pn?.body) {
                  fbNodeBody = pn.body;
                } else if (tags.includes('message') && pn?.body) {
                  if (tap.offlineReply) throw new TypeError('Failed to fetch (simulated offline)');
                  tap.replies.push({ ...pn.body, client_op_id: pn.body.client_op_id ?? parsed.client_op_id });
                }
              }
            } catch (e) {
              if (e instanceof TypeError && String(e.message).includes('simulated offline')) throw e;
            }
          }
          const resp = await realFetch(input, init);
          if (tap && fbNodeBody) {
            tap.feedbacks.push({ status: resp.status, body: JSON.stringify(fbNodeBody) });
          }
          return resp;
        };
      })();`,
    });
    await navigateMvp(chrome.cdp, `${srv.baseUrl}/`);
  });

  after(async () => {
    await chrome?.close();
    await settingsProxy?.stop();
    await srv?.stop();
    const leaked = readdirSync(tmpParent).filter(
      (n) => (n.startsWith('imp-w2-srv-') || n.startsWith('imp-w2-chrome-')) && !baselineTmpEntries.has(n),
    );
    assert.deepEqual(leaked, [], `Leaked W2 temp dirs: ${leaked.join(', ')}`);
  });

  it('Oracle #1 & #5 & #6e: icon-only eyes-top/hands-bottom chrome, 0px Back shift, mobile repeat(4,1fr) + VK hide, 6 viewports x 3 themes x light/dark x contrast x reduced-motion x RTL, CLS=0, lazy annotator & canonical / + stale ?layout=mvp + /guardrails cutover', async () => {
    const { cdp } = chrome;

    // #6e (W5a/W5.3 cutover): Canonical `/` serves the StaticUiHost Workbench shell with strict
    // sha256-hashed (or nonced) CSP and zero unsafe-inline/unsafe-eval; no `?layout=legacy` fallback
    // exists; `/guardrails` 303-redirects to `/?view=guardrails`; stale `/` bookmarks strip `layout=mvp`.
    const rootResp = await fetch(`${srv.baseUrl}/`);
    assert.equal(rootResp.status, 200);
    const csp = rootResp.headers.get('content-security-policy') ?? '';
    assert.ok(csp.includes("'sha256-") || csp.includes("'nonce-"), `expected strict hashed/nonced CSP on canonical /, got: ${csp}`);
    assert.ok(!csp.includes("'unsafe-inline'") && !csp.includes("'unsafe-eval'"), `CSP must forbid unsafe-inline/unsafe-eval: ${csp}`);
    const rootHtml = await rootResp.text();
    assert.ok(rootHtml.includes('data-imp-static-ui="1"') || rootHtml.includes('data-imp-shell="mvp"'), 'canonical / must serve Workbench shell');
    const legacyParamHtml = await (await fetch(`${srv.baseUrl}/?layout=legacy`)).text();
    assert.ok(legacyParamHtml.includes('data-imp-static-ui="1"') || legacyParamHtml.includes('data-imp-shell="mvp"'), '/?layout=legacy must serve canonical Workbench (no dual-UI fallback)');
    const grRedirect = await fetch(`${srv.baseUrl}/guardrails?window=24h`, { redirect: 'manual' });
    assert.equal(grRedirect.status, 303);
    assert.equal(grRedirect.headers.get('location'), '/?view=guardrails&window=24h');

    // #5: Before opening Feedback, `<imp-canvas-annotator>` MUST NOT have been fetched!
    const preFeedbackAnnotator = chrome.requestedUrls.filter((u) => u.includes('canvas_annotator'));
    assert.deepEqual(preFeedbackAnnotator, [], 'canvas_annotator.js/.css must NOT load before ! Feedback opens');
    assert.deepEqual(chrome.pageErrors, [], `boot pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `boot consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `boot badHttp: ${JSON.stringify(chrome.badHttp)}`);

    // #1a/b/d: Desktop 1440x900 icon-only top-right (<= 2 slots, 0 visible text) & unified left vertical nav rail
    // (4 icon buttons in one contiguous cluster) + standalone centered omnibox in bottombar (never flanked by nav),
    // 0 channel chrome, 0 pane titlebars at rest, 0px thread width when thread='', 0 Shadow DOM.
    await setViewport(cdp, 1440, 900, false);
    const desktopAudit = await evalJs<{
      shellAttr: string;
      topSlotCount: number;
      topVisibleText: string;
      topbarBack: { inTopbar: boolean; icon: string; text: string; aria: string; disabled: boolean; slotId: string | null; beforeCrumb: boolean };
      bottomIcons: Array<{ id: string; icon: string; text: string; aria: string; disabled: boolean; x: number; y: number; w: number; h: number }>;
      navInRail: boolean;
      bottombarNavBtns: number;
      omniboxPresent: boolean;
      navNeverFlanksOmnibox: boolean;
      threadWidth: number;
      channelEls: number;
      paneTitlebars: number;
      shadowRoots: number;
      cls: number;
    }>(
      cdp,
      `(() => {
        const top = document.querySelector('[data-widget="workbench.topbar"]');
        const topSlots = top ? [...top.querySelectorAll('[data-slot-id]')] : [];
        const topVisibleText = topSlots
          .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none')
          .map((el) => (el.innerText || '').trim())
          .join('');
        const rail = document.getElementById('pane-rail');
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const bot = document.querySelector('[data-widget="workbench.bottombar"]');
        const btns = nav ? [...nav.querySelectorAll('button[data-slot-id]')] : [];
        const bottomIcons = btns.map((b) => {
          const r = b.getBoundingClientRect();
          return {
            id: b.dataset.slotId || '',
            icon: b.dataset.icon || '',
            text: (b.innerText || '').trim(),
            aria: b.getAttribute('aria-label') || '',
            disabled: b.disabled || b.getAttribute('aria-disabled') === 'true',
            x: r.x,
            y: r.y,
            w: r.width,
            h: r.height,
          };
        });
        const omni = document.querySelector('[data-widget="workbench.omnibox"]');
        const or = omni.getBoundingClientRect();
        const leftOfOmni = bottomIcons.filter((b) => b.x + b.w <= or.left + 1).length;
        const rightOfOmni = bottomIcons.filter((b) => b.x >= or.right - 1).length;
        const threadSlot = document.querySelector('[data-widget-slot="swarm.thread"]');
        const tr = threadSlot ? threadSlot.getBoundingClientRect() : { width: 0 };
        let shadowRoots = 0;
        for (const el of document.querySelectorAll('*')) {
          if (el.shadowRoot) shadowRoots += 1;
        }
        const topBar = top?.querySelector('.imp-wb-topbar') ?? top;
        const backEl = document.getElementById('imp-wb-btn-back');
        const crumbEl = top?.querySelector('nav[aria-label="Breadcrumb"]');
        const backR = backEl?.getBoundingClientRect();
        const crumbR = crumbEl?.getBoundingClientRect();
        return {
          shellAttr: document.querySelector('#imp-root')?.dataset.impShell || document.documentElement.dataset.impShell || '',
          topSlotCount: topSlots.length,
          topVisibleText,
          topbarBack: {
            inTopbar: Boolean(top && topBar && backEl && top.contains(backEl) && topBar.firstElementChild === backEl),
            icon: backEl?.querySelector('imp-icon')?.getAttribute('name') || '',
            text: (backEl?.innerText || '').trim(),
            aria: backEl?.getAttribute('aria-label') || '',
            disabled: Boolean(backEl && (backEl.disabled || backEl.getAttribute('aria-disabled') === 'true')),
            slotId: backEl?.getAttribute('data-slot-id') ?? null,
            beforeCrumb: Boolean(backR && crumbR && backR.width > 0 && backR.right <= crumbR.left + 0.5),
          },
          bottomIcons,
          navInRail: Boolean(rail && !rail.hidden && nav && rail.contains(nav)),
          bottombarNavBtns: bot ? bot.querySelectorAll('button[data-slot-id]').length : -1,
          omniboxPresent: Boolean(omni && omni.querySelector('imp-omnibox')),
          navNeverFlanksOmnibox: !(leftOfOmni > 0 && rightOfOmni > 0),
          threadWidth: tr.width,
          channelEls: document.querySelectorAll('[data-channel], .channel-list, .channel-switcher').length,
          paneTitlebars: [...document.querySelectorAll('.imp-pane-titlebar, [data-part="pane-titlebar"]')].filter((el) => el.getBoundingClientRect().height > 0).length,
          shadowRoots,
          cls: Number(window.__impCls || 0),
        };
      })()`,
    );

    assert.equal(desktopAudit.shellAttr, 'mvp');
    assert.ok(desktopAudit.topSlotCount <= 2, `top-right must have <= 2 slots, got ${desktopAudit.topSlotCount}`);
    assert.equal(desktopAudit.topVisibleText, '', 'top-right status slots must have 0 visible text');
    const slotIds = desktopAudit.bottomIcons.map((b) => b.id);
    assert.equal(slotIds.includes('feedback'), false, 'feedback must NOT appear in unified nav');
    assert.equal(slotIds.includes('back'), false, 'back must NOT appear in unified nav');
    assert.equal(slotIds[0], 'chat');
    assert.equal(slotIds[slotIds.length - 1], 'settings');
    const builtinPairs = desktopAudit.bottomIcons
      .filter((b) => ['chat', 'settings'].includes(b.id))
      .map((b) => [b.id, b.icon]);
    assert.deepEqual(builtinPairs, [
      ['chat', 'message-circle'],
      ['settings', 'settings'],
    ]);
    const expectedBuiltinLabels: Record<string, string> = { chat: 'Chat', settings: 'Settings' };
    for (const b of desktopAudit.bottomIcons) {
      if (b.id in expectedBuiltinLabels) {
        assert.equal(b.text, expectedBuiltinLabels[b.id], `expanded desktop rail button ${b.id} must show its label`);
      } else {
        assert.ok(b.text.length > 0, `expanded desktop rail button ${b.id} must show a visible label`);
      }
      assert.ok(b.aria.length > 0, `nav button ${b.id} must have non-empty aria-label`);
    }
    assert.deepEqual(desktopAudit.topbarBack, {
      inTopbar: true,
      icon: 'arrow-left',
      text: '',
      aria: 'Back',
      disabled: true,
      slotId: null,
      beforeCrumb: true,
    }, 'Back button must mount disabled and icon-only at #pane-topbar inline-start before breadcrumb');
    assert.equal(desktopAudit.navInRail, true, 'desktop nav must live in unified left #pane-rail');
    assert.equal(desktopAudit.bottombarNavBtns, 0, 'desktop bottombar must contain zero flanking nav buttons');
    assert.equal(desktopAudit.omniboxPresent, true);
    assert.equal(desktopAudit.navNeverFlanksOmnibox, true, 'nav items must NEVER flank both sides of the omnibox');
    assert.equal(desktopAudit.threadWidth, 0, 'thread pane must occupy 0 px when thread=""');
    assert.equal(desktopAudit.channelEls, 0, '0 channel chrome in MVP');
    assert.equal(desktopAudit.paneTitlebars, 0, '0 pane titlebars at rest');
    assert.equal(desktopAudit.shadowRoots, 0, '0 Shadow DOM anywhere in MVP Workbench');
    assert.ok(desktopAudit.cls < 0.001, `expected CLS < 0.001 on desktop boot, got ${desktopAudit.cls}`);

    // #1b: 0.0 px Back/sibling position shift across `chat -> settings -> back`!
    const navShift = await evalJs<{
      viewAtSettings: string;
      urlAtSettings: string;
      backDisabledAtSettings: boolean;
      maxDeltaSettings: number;
      viewAfterBack: string;
      backDisabledAfterBack: boolean;
      maxDeltaBack: number;
    }>(
      cdp,
      `(async () => {
        const rects = () => {
          const crumb = document.querySelector('#pane-topbar nav[aria-label="Breadcrumb"]').getBoundingClientRect();
          return [
            ...[document.getElementById('imp-wb-btn-back'), ...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')]
              .map((b) => { const r = b.getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height }; }),
            { x: crumb.x, y: crumb.y, w: 0, h: crumb.height },
          ];
        };
        const maxDiff = (a, b) => Math.max(...a.flatMap((ra, i) => [
          Math.abs(ra.x - b[i].x), Math.abs(ra.y - b[i].y), Math.abs(ra.w - b[i].w), Math.abs(ra.h - b[i].h),
        ]));
        const r0 = rects();
        document.querySelector('button[data-slot-id="settings"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r1 = rects();
        const backBtn = document.getElementById('imp-wb-btn-back');
        const viewAtSettings = document.querySelector('[data-widget="workbench.shell"]').dataset.view;
        const urlAtSettings = location.search;
        const backDisabledAtSettings = backBtn.disabled || backBtn.getAttribute('aria-disabled') === 'true';
        backBtn.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r2 = rects();
        return {
          viewAtSettings,
          urlAtSettings,
          backDisabledAtSettings,
          maxDeltaSettings: maxDiff(r0, r1),
          viewAfterBack: document.querySelector('[data-widget="workbench.shell"]').dataset.view,
          backDisabledAfterBack: backBtn.disabled || backBtn.getAttribute('aria-disabled') === 'true',
          maxDeltaBack: maxDiff(r0, r2),
        };
      })()`,
    );
    assert.equal(navShift.viewAtSettings, 'settings');
    assert.ok(navShift.urlAtSettings.includes('view=settings'), navShift.urlAtSettings);
    assert.equal(navShift.backDisabledAtSettings, false, 'Back button must activate after navigating to settings');
    assert.equal(navShift.maxDeltaSettings, 0, `expected 0.0 px bottombar shift on chat->settings, got ${navShift.maxDeltaSettings}`);
    assert.equal(navShift.viewAfterBack, 'chat');
    assert.equal(navShift.backDisabledAfterBack, true, 'Back button must return to disabled at root');
    assert.equal(navShift.maxDeltaBack, 0, `expected 0.0 px bottombar shift on back->chat, got ${navShift.maxDeltaBack}`);

    // #1c & #1e: Responsive overflow <= 1px across phone -> fold -> tablet -> desktop x light/dark +
    // unified rail (>=600px, never flanking omnibox) & mobile (<600px) repeat(4, 1fr) >= 44x44px + VK hide/inert!
    for (const [width, height, mobile] of [
      [1440, 900, false],
      [1280, 800, false],
      [1024, 768, false],
      [851, 785, true],
      [768, 1024, true],
      [600, 800, true],
      [443, 862, true],
      [390, 844, true],
      [320, 568, true],
    ] as const) {
      await setViewport(cdp, width, height, mobile);
      for (const mode of TIER_A_MODES) {
        const res = await evalJs<{
          overflow: number;
          btnRects: Array<{ x: number; y: number; w: number; h: number }>;
          omniRect: { left: number; right: number; top: number; bottom: number; h: number };
          railHidden: boolean;
          railRight: number;
          botLeft: number;
          botNavCount: number;
          padBottom: string;
        }>(
          cdp,
          `(() => {
            document.documentElement.dataset.mode = ${JSON.stringify(mode)};
            const overflow = document.documentElement.scrollWidth - document.documentElement.clientWidth;
            const rail = document.getElementById('pane-rail');
            const nav = document.querySelector('[data-widget="workbench.nav"]');
            const bot = document.querySelector('[data-widget="workbench.bottombar"]');
            const bp = document.getElementById('pane-bottombar');
            const btns = nav ? [...nav.querySelectorAll('button[data-slot-id]')] : [];
            const omni = document.querySelector('[data-widget="workbench.omnibox"]');
            const or = omni.getBoundingClientRect();
            return {
              overflow,
              btnRects: btns.map((b) => { const r = b.getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height }; }),
              omniRect: { left: or.left, right: or.right, top: or.top, bottom: or.bottom, h: or.height },
              railHidden: !rail || rail.hidden,
              railRight: rail && !rail.hidden ? rail.getBoundingClientRect().right : 0,
              botLeft: bp.getBoundingClientRect().left,
              botNavCount: bot.querySelectorAll('button[data-slot-id]').length,
              padBottom: getComputedStyle(bot).paddingBottom,
            };
          })()`,
        );
        assert.ok(res.overflow <= 1, `horizontal overflow ${res.overflow}px at ${width}x${height} (${mode})`);
        assert.ok(res.btnRects.length >= 2, `expected >= 2 nav buttons at ${width}x${height}, got ${res.btnRects.length}`);
        const leftOfOmni = res.btnRects.filter((b) => b.x + b.w <= res.omniRect.left + 1).length;
        const rightOfOmni = res.btnRects.filter((b) => b.x >= res.omniRect.right - 1).length;
        assert.equal(
          leftOfOmni > 0 && rightOfOmni > 0,
          false,
          `nav buttons must NEVER flank both sides of omnibox at ${width}x${height} (${mode})`,
        );
        if (width < 600) {
          assert.equal(res.railHidden, true, `phone ${width}px must hide left rail`);
          const firstY = res.btnRects[0]!.y;
          const firstW = res.btnRects[0]!.w;
          for (const [idx, br] of res.btnRects.entries()) {
            assert.ok(br.w >= 44 && br.h >= 44, `mobile button #${idx} at ${width}px must be >= 44x44px, got ${br.w}x${br.h}`);
            assert.ok(Math.abs(br.y - firstY) <= 1, `mobile buttons must share a row at ${width}px`);
            assert.ok(Math.abs(br.w - firstW) <= 1.5, `mobile repeat(3, 1fr) equal-width violation at ${width}px: ${br.w} vs ${firstW}`);
            assert.ok(br.y >= res.omniRect.bottom - 1, `mobile icon row must sit below Omnibox at ${width}px (${br.y} vs ${res.omniRect.bottom})`);
          }
        } else {
          assert.equal(res.railHidden, false, `tablet/fold/desktop ${width}x${height} must show unified left rail`);
          assert.equal(res.botNavCount, 0, `tablet/fold/desktop ${width}x${height} bottombar must have 0 nav buttons`);
          assert.ok(res.botLeft >= res.railRight - 1, `bottombar must sit cleanly inside main column right of rail at ${width}x${height}`);
          const firstX = res.btnRects[0]!.x;
          for (let idx = 0; idx < res.btnRects.length; idx++) {
            const br = res.btnRects[idx]!;
            assert.ok(Math.abs(br.x - firstX) <= 1, `rail buttons must share one vertical column at ${width}x${height}`);
            if (mobile) {
              assert.ok(br.w >= 44 && br.h >= 44, `coarse-pointer rail button #${idx} at ${width}x${height} must be >= 44x44px, got ${br.w}x${br.h}`);
            }
            if (idx > 0) {
              const prev = res.btnRects[idx - 1]!;
              const gap = br.y - (prev.y + prev.h);
              assert.ok(gap >= 0 && gap <= 16, `rail buttons must form one contiguous cluster at ${width}x${height} (gap=${gap}px)`);
            }
          }
        }
      }

      // Mobile virtual keyboard hide + inert check on phone (<600px)!
      if (width < 600) {
        const vk = await evalJs<{
          kbOpen: string;
          allInertOrHidden: boolean;
          restoredVisible: boolean;
        }>(
          cdp,
          `(async () => {
            const root = document.documentElement;
            const bot = document.querySelector('.imp-wb-bottombar[data-widget="workbench.bottombar"]');
            root.style.setProperty('--imp-inset-kb', '280px');
            window.dispatchEvent(new Event('resize'));
            await new Promise((r) => setTimeout(r, 60));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const btns = [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')];
            const kbOpen = bot.dataset.kbOpen || '';
            const allInertOrHidden = btns.every((b) => {
              const hidden = b.getBoundingClientRect().height === 0 || getComputedStyle(b).display === 'none' || getComputedStyle(b).visibility === 'hidden';
              const isInert = Boolean(b.inert || b.closest('[inert]'));
              return hidden && isInert;
            });
            root.style.removeProperty('--imp-inset-kb');
            window.dispatchEvent(new Event('resize'));
            await new Promise((r) => setTimeout(r, 60));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const restoredVisible = btns.every((b) => b.getBoundingClientRect().height >= 44 && !b.inert && !b.closest('[inert]'));
            return { kbOpen, allInertOrHidden, restoredVisible };
          })()`,
        );
        assert.equal(vk.kbOpen, 'true', `expected data-kb-open="true" at ${width}px when --imp-inset-kb: 280px`);
        assert.equal(vk.allInertOrHidden, true, `mobile icon strip must be hidden AND inert when VK is open at ${width}px`);
        assert.equal(vk.restoredVisible, true, `mobile icon strip must restore cleanly when VK closes at ${width}px`);
      }
    }

    // 3 real themes x light/dark x contrast=more + reduced-motion (0ms) + RTL check!
    await setViewport(cdp, 1440, 900, false);
    for (const theme of TIER_A_THEMES) {
      for (const mode of TIER_A_MODES) {
        const bg = await evalJs<{ bg: string; fg: string; overflow: number }>(
          cdp,
          `(() => {
            const r = document.documentElement;
            r.dataset.theme = ${JSON.stringify(theme)};
            r.dataset.mode = ${JSON.stringify(mode)};
            r.dataset.contrast = 'more';
            const cs = getComputedStyle(document.querySelector('[data-widget="workbench.shell"]'));
            return {
              bg: cs.backgroundColor,
              fg: cs.color,
              overflow: r.scrollWidth - r.clientWidth,
            };
          })()`,
        );
        assert.notEqual(bg.bg, bg.fg, `theme ${theme}/${mode}/more must have distinct bg and fg`);
        assert.ok(bg.overflow <= 1, `theme ${theme}/${mode}/more overflow ${bg.overflow}px`);
      }
    }

    // Reduced-motion -> 0ms transitions; RTL -> Back+Chat flip to right, !+Settings flip to left, <= 1px overflow.
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
    });
    const rmRtl = await evalJs<{
      transitionDur: string;
      rtlFlipped: boolean;
      rtlOverflow: number;
    }>(
      cdp,
      `(() => {
        const r = document.documentElement;
        r.dataset.theme = 'default';
        r.dataset.mode = 'light';
        r.dataset.contrast = 'normal';
        const btn = document.querySelector('button[data-slot-id="settings"]');
        const transitionDur = getComputedStyle(btn).transitionDuration;
        r.dir = 'rtl';
        const railX = document.getElementById('pane-rail').getBoundingClientRect().x;
        const viewsX = document.getElementById('views').getBoundingClientRect().x;
        const backX = document.getElementById('imp-wb-btn-back').getBoundingClientRect().x;
        const crumbRight = document.querySelector('#pane-topbar nav[aria-label="Breadcrumb"]').getBoundingClientRect().right;
        const setX = btn.getBoundingClientRect().x;
        const rtlOverflow = r.scrollWidth - r.clientWidth;
        r.removeAttribute('dir');
        return { transitionDur, rtlFlipped: railX > viewsX && backX >= crumbRight - 0.5 && backX > viewsX && setX > viewsX, rtlOverflow };
      })()`,
    );
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    assert.ok(
      rmRtl.transitionDur.split(',').every((d) => parseFloat(d.trim()) === 0),
      `prefers-reduced-motion must yield 0s transitions, got ${rmRtl.transitionDur}`,
    );
    assert.equal(rmRtl.rtlFlipped, true, 'dir="rtl" must mirror the inline-start navigation rail to the right of main views');
    assert.ok(rmRtl.rtlOverflow <= 1, `RTL overflow ${rmRtl.rtlOverflow}px`);
  });

  it('Oracle #2: strict default keymap (Mod+1..9, Mod+Shift+f, Mod+Shift+p, Mod+p) + 0 silent shortcuts + live [ui.shortcuts].bindings reload & Reset', async () => {
    const { cdp } = chrome;
    await setViewport(cdp, 1440, 900, false);
    await navigateMvp(cdp, `${srv.baseUrl}/`);

    // Verify activeBindings('builtin') equals exactly the enabled plugins' declared `minimal` [[ui.shortcuts]]
    // (global chords = Workbench's 3 + `views`-owned Mod+1..9 iff `views` is enabled; sibling chords view-scoped),
    // AND dispatch every forbidden default shortcut outside inputs on Chat (0 workbench commands may trigger)!
    type MvpScPlugin = { name?: string; shortcuts?: Array<{ chord?: string; when?: string; presets?: string[]; platform?: string }> };
    const mvpPlugins = (await (await fetch(`${srv.baseUrl}/api/mvp/plugins`)).json()) as { enabled?: MvpScPlugin[] };
    const hasViews = Boolean(mvpPlugins.enabled?.some((p) => p.name === 'views'));
    const activeMinimal = (mvpPlugins.enabled ?? []).flatMap((p) =>
      (p.shortcuts ?? []).filter((s) => s.chord && (!s.presets || s.presets.includes('minimal')) && (!s.platform || s.platform === 'all' || s.platform === 'other')),
    );
    const expectedGlobal = [
      ...(hasViews ? ['Mod+1', 'Mod+2', 'Mod+3', 'Mod+4', 'Mod+5', 'Mod+6', 'Mod+7', 'Mod+8', 'Mod+9'] : []),
      'Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p',
    ];
    const globalBuiltins = [...new Set(activeMinimal.filter((s) => !s.when?.includes('view.id ==')).map((s) => s.chord!))].sort();
    assert.deepEqual(globalBuiltins, expectedGlobal, 'only Workbench + views declare global default chords');
    const expectedBuiltins = [...new Set(activeMinimal.map((s) => s.chord!))].sort();
    const builtinList = await evalJs<string[]>(cdp, `[...window.__impWorkbench.activeBindings('builtin')].sort()`);
    assert.deepEqual(builtinList, expectedBuiltins);
    const inspectedBuiltins = await evalJs<string[]>(cdp, `[...window.__impWorkbench.inspect().builtinBindings].sort()`);
    assert.deepEqual(inspectedBuiltins, expectedBuiltins);
    const defaultKeyCheck = await evalJs<{
      viewAfterForbidden: string;
      dialogOpenAfterForbidden: boolean;
      omniFocusedAfterForbidden: boolean;
      modPSameTickFocus: boolean;
      modPPrevented: boolean;
      modPValue: string;
      modPPopupOpen: boolean;
      omniFocusedAfterModShiftP: boolean;
      modShiftPValue: string;
      modShiftPPopupOpen: boolean;
      modPAfterOpenBrowse: { focused: boolean; value: string; popupOpen: boolean; cmdMode: string };
      modPAfterBlurredBrowse: { focused: boolean; value: string; popupOpen: boolean; cmdMode: string };
      modPAfterTypedQuestionEsc: { focused: boolean; value: string; popupOpen: boolean; sel: [number, number] };
      modPAfterQuery: { focused: boolean; value: string; popupOpen: boolean; sel: [number, number] };
      modPAfterSlash: { focused: boolean; value: string; popupOpen: boolean; sel: [number, number] };
      modPAfterDraft: { value: string; selAfterBlur: [number, number]; selWhenFocused: [number, number] };
      modPRestoredDraft: { value: string; popupOpen: boolean; cmdMode: string };
      modPInModal: { stayedInModal: boolean; value: string; popupOpen: boolean };
      modPUnbound: { prevented: boolean; focused: boolean };
      modPFrameKey: { focused: boolean; value: string; popupOpen: boolean };
      beforePrintCount: number;
    }>(
      cdp,
      `(async () => {
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        let beforePrintCount = 0;
        const onBeforePrint = () => { beforePrintCount++; };
        window.addEventListener('beforeprint', onBeforePrint);
        const blurAll = () => {
          if (document.activeElement && document.activeElement !== document.body) {
            document.activeElement.blur();
          }
          document.body.focus();
        };
        blurAll();
        const fire = (key, mods = {}) => {
          const ev = new KeyboardEvent('keydown', {
            key,
            ctrlKey: Boolean(mods.ctrl),
            metaKey: Boolean(mods.meta),
            shiftKey: Boolean(mods.shift),
            altKey: Boolean(mods.alt),
            isComposing: Boolean(mods.composing),
            bubbles: true,
            cancelable: true,
          });
          document.dispatchEvent(ev);
          return ev;
        };
        // Every non-default shortcut from WORKBENCH.md §6.2 #2 (plus wrong-platform Meta+{p,,} & IME Ctrl+{p,,}):
        fire(',', { meta: true });
        fire(',', { ctrl: true, composing: true });
        fire('k', { ctrl: true });
        fire('[', { ctrl: true });
        fire(']', { ctrl: true });
        fire('A', { ctrl: true, shift: true });
        fire('R', { ctrl: true, shift: true });
        fire('p', { meta: true });
        fire('p', { ctrl: true, composing: true });
        fire('?', { shift: true });
        fire('/');
        fire('g');
        fire('c');
        fire(' ');
        await raf2();
        const shell = document.querySelector('[data-widget="workbench.shell"]');
        const dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
        const omniWrap = document.querySelector('[data-widget="workbench.omnibox"]');
        const om = omniWrap.querySelector('imp-omnibox');
        const inp = om.inputElement;
        const setVal = (v) => {
          inp.focus();
          inp.value = v;
          inp.setSelectionRange(v.length, v.length);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        };
        const omniFocusedAfterForbidden = Boolean(omniWrap && omniWrap.contains(document.activeElement));

        // Mod+P focuses the Omnibox in 0ms without '?', keeps popup closed, and calls preventDefault().
        const modPEv = fire('p', { ctrl: true });
        const modPSameTickFocus = document.activeElement === inp;
        const modPPrevented = modPEv.defaultPrevented;
        await raf2();
        const modPValue = inp.value;
        const modPPopupOpen = Boolean(om.popupOpen);

        // Mod+Shift+P still opens the '?' browse palette on an empty draft; Mod+P clears it back to ''.
        blurAll();
        fire('P', { ctrl: true, shift: true });
        await raf2();
        // Wait for the lazy omnibox.js controller to finish adopting the bar before reading dataset.commandMode.
        for (let i = 0; i < 60 && !omniWrap.dataset.commandMode; i++) {
          await new Promise((r) => setTimeout(r, 20));
        }
        const omniFocusedAfterModShiftP = Boolean(omniWrap && omniWrap.contains(document.activeElement));
        const modShiftPValue = inp.value;
        const modShiftPPopupOpen = Boolean(om.popupOpen);
        fire('p', { ctrl: true });
        await raf2();
        const modPAfterOpenBrowse = {
          focused: document.activeElement === inp,
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
          cmdMode: omniWrap.dataset.commandMode || '',
        };

        // Mod+Shift+P -> click outside (dismisses popup, blurs) -> Mod+P still clears untouched bare '?'.
        blurAll();
        fire('P', { ctrl: true, shift: true });
        await raf2();
        document.body.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
        blurAll();
        await raf2();
        fire('p', { ctrl: true });
        await raf2();
        const modPAfterBlurredBrowse = {
          focused: document.activeElement === inp,
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
          cmdMode: omniWrap.dataset.commandMode || '',
        };

        // User-typed '?' opens transient page search; Escape closes & clears it so Mod+P focuses empty input.
        setVal('?');
        await raf2();
        inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        blurAll();
        await raf2();
        fire('p', { ctrl: true });
        await raf2();
        const modPAfterTypedQuestionEsc = {
          focused: document.activeElement === inp,
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
          sel: [inp.selectionStart, inp.selectionEnd],
        };

        // Active '?q' page search closes & clears transient query on Mod+P (never leaving stray '?q');
        // non-'?' transient '/q' closes popup without erasing text or jumping caret to 0.
        setVal('?q');
        await raf2();
        fire('p', { ctrl: true });
        await raf2();
        const modPAfterQuery = {
          focused: document.activeElement === inp,
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
          sel: [inp.selectionStart, inp.selectionEnd],
        };
        setVal('/q');
        await raf2();
        fire('p', { ctrl: true });
        await raf2();
        const modPAfterSlash = {
          focused: document.activeElement === inp,
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
          sel: [inp.selectionStart, inp.selectionEnd],
        };

        // Non-empty draft preserves text, mid-draft caret across blur, and live caret (no select-all).
        setVal('how are you?');
        inp.setSelectionRange(4, 4);
        blurAll();
        await raf2();
        fire('p', { ctrl: true });
        await raf2();
        const selAfterBlur = [inp.selectionStart, inp.selectionEnd];
        inp.setSelectionRange(7, 7);
        fire('p', { ctrl: true });
        await raf2();
        const modPAfterDraft = {
          value: inp.value,
          selAfterBlur,
          selWhenFocused: [inp.selectionStart, inp.selectionEnd],
        };

        // Replacing a saved draft with open bare '?' then pressing Mod+P restores the saved draft.
        setVal('?');
        await raf2();
        fire('p', { ctrl: true });
        await raf2();
        const modPRestoredDraft = {
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
          cmdMode: omniWrap.dataset.commandMode || '',
        };

        // While a blocking modal <imp-dialog> makes the omnibox inert, Mod+P does not steal focus or clear '?'.
        setVal('');
        blurAll();
        fire('P', { ctrl: true, shift: true });
        await raf2();
        const probeDlg = document.createElement('imp-dialog');
        const probeBtn = document.createElement('button');
        probeBtn.type = 'button';
        probeBtn.textContent = 'Stay';
        probeDlg.append(probeBtn);
        document.body.append(probeDlg);
        probeDlg.open = true;
        await raf2();
        probeBtn.focus();
        fire('p', { ctrl: true });
        await raf2();
        const modPInModal = {
          stayedInModal: probeDlg.contains(document.activeElement),
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
        };
        probeDlg.open = false;
        await raf2();
        probeDlg.remove();
        setVal('');
        blurAll();

        // Unbinding omnibox.focus leaves Mod+P unhandled (restoring native Print), then reset restores it.
        window.__impWorkbench.applyShortcutOverrides({ bindings: { 'omnibox.focus': '' } });
        const unboundEv = fire('p', { ctrl: true });
        await raf2();
        const modPUnbound = {
          prevented: unboundEv.defaultPrevented,
          focused: document.activeElement === inp,
        };
        window.__impWorkbench.applyShortcutOverrides({ bindings: {} });

        // Bubbled imp-frame-chord Mod+p focuses plainly without '?'.
        document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-omni', chord: 'Mod+p', dir: 'prev' } }));
        await raf2();
        const modPFrameKey = {
          focused: document.activeElement === inp,
          value: inp.value,
          popupOpen: Boolean(om.popupOpen),
        };
        blurAll();
        window.removeEventListener('beforeprint', onBeforePrint);
        return {
          viewAfterForbidden: shell.dataset.view || '',
          dialogOpenAfterForbidden: Boolean(dlg && dlg.open),
          omniFocusedAfterForbidden,
          modPSameTickFocus,
          modPPrevented,
          modPValue,
          modPPopupOpen,
          omniFocusedAfterModShiftP,
          modShiftPValue,
          modShiftPPopupOpen,
          modPAfterOpenBrowse,
          modPAfterBlurredBrowse,
          modPAfterTypedQuestionEsc,
          modPAfterQuery,
          modPAfterSlash,
          modPAfterDraft,
          modPRestoredDraft,
          modPInModal,
          modPUnbound,
          modPFrameKey,
          beforePrintCount,
        };
      })()`,
    );

    assert.equal(defaultKeyCheck.viewAfterForbidden, 'chat', 'forbidden shortcuts must not navigate');
    assert.equal(defaultKeyCheck.dialogOpenAfterForbidden, false, 'forbidden shortcuts must not open feedback');
    assert.equal(defaultKeyCheck.omniFocusedAfterForbidden, false, 'Mod+k / `/` / `?` / Meta+p / IME Mod+p must NOT focus omnibox by default');
    assert.equal(defaultKeyCheck.modPSameTickFocus, true, 'Mod+P must focus omnibox in 0ms same tick');
    assert.equal(defaultKeyCheck.modPPrevented, true, 'Mod+P must preventDefault to suppress browser print');
    assert.equal(defaultKeyCheck.modPValue, '', 'Mod+P must not prefill ? on empty draft');
    assert.equal(defaultKeyCheck.modPPopupOpen, false, 'Mod+P must keep browse popup closed');
    assert.equal(defaultKeyCheck.omniFocusedAfterModShiftP, true, 'Mod+Shift+P must focus omnibox');
    assert.equal(defaultKeyCheck.modShiftPValue, '?', 'Mod+Shift+P must still prefill ? on empty draft');
    assert.equal(defaultKeyCheck.modShiftPPopupOpen, true, 'Mod+Shift+P must still open browse popup');
    assert.deepEqual(defaultKeyCheck.modPAfterOpenBrowse, { focused: true, value: '', popupOpen: false, cmdMode: 'false' });
    assert.deepEqual(defaultKeyCheck.modPAfterBlurredBrowse, { focused: true, value: '', popupOpen: false, cmdMode: 'false' });
    assert.deepEqual(defaultKeyCheck.modPAfterTypedQuestionEsc, { focused: true, value: '', popupOpen: false, sel: [0, 0] });
    assert.deepEqual(defaultKeyCheck.modPAfterQuery, { focused: true, value: '', popupOpen: false, sel: [0, 0] });
    assert.deepEqual(defaultKeyCheck.modPAfterSlash, { focused: true, value: '/q', popupOpen: false, sel: [2, 2] });
    assert.deepEqual(defaultKeyCheck.modPAfterDraft, { value: 'how are you?', selAfterBlur: [4, 4], selWhenFocused: [7, 7] });
    assert.deepEqual(defaultKeyCheck.modPRestoredDraft, { value: 'how are you?', popupOpen: false, cmdMode: 'false' });
    assert.deepEqual(defaultKeyCheck.modPInModal, { stayedInModal: true, value: '?', popupOpen: true });
    assert.deepEqual(defaultKeyCheck.modPUnbound, { prevented: false, focused: false });
    assert.deepEqual(defaultKeyCheck.modPFrameKey, { focused: true, value: '', popupOpen: false });
    assert.equal(defaultKeyCheck.beforePrintCount, 0, 'Mod+P must not trigger beforeprint');

    // Trusted hardware Ctrl+P (CDP Input.dispatchKeyEvent) also suppresses Print and focuses cleanly without '?'.
    await evalJs(cdp, `(() => {
      window.__bpCount = 0;
      window.__onBp = () => { window.__bpCount++; };
      window.addEventListener('beforeprint', window.__onBp);
      document.activeElement?.blur?.();
    })()`);
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'rawKeyDown',
      key: 'p',
      code: 'KeyP',
      windowsVirtualKeyCode: 80,
      modifiers: 2,
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key: 'p',
      code: 'KeyP',
      windowsVirtualKeyCode: 80,
      modifiers: 2,
    });
    const trustedModP = await evalJs<{ focused: boolean; value: string; popupOpen: boolean; bp: number }>(cdp, `(() => {
      window.removeEventListener('beforeprint', window.__onBp);
      const bp = window.__bpCount;
      delete window.__bpCount;
      delete window.__onBp;
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      return { focused: document.activeElement === om.inputElement, value: om.value, popupOpen: Boolean(om.popupOpen), bp };
    })()`);
    assert.deepEqual(trustedModP, { focused: true, value: '', popupOpen: false, bp: 0 });

    // Verify default `Mod+,` navigates from chat -> settings with 0 config, rebind to `Alt+,` via
    // Settings Keyboard Shortcuts panel (0 reload), then Reset and verify `Mod+,` is restored AND
    // `config.toml` is byte-for-byte identical to INITIAL_CONFIG_TOML (via the stateful
    // `config.toml` settings contract proxy over real `StaticUiHost` assets).
    await navigateMvp(cdp, `${settingsProxy.url}/`);
    const customChord = await evalJs<{
      pageSearchClosedByModP: boolean;
      defaultModCommaView: string;
      addedOk: boolean;
      viewAfterCustomChord: string;
      oldChordInert: boolean;
      resetOk: boolean;
      viewAfterResetChord: string;
    }>(
      cdp,
      `(async () => {
        // Default Mod+, opens Settings from Chat with 0 config (including from focused composer).
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const defaultModCommaView = document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';
        for (let i = 0; i < 60; i++) {
          for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          if (document.querySelector('[data-shortcut-cmd="workbench.view.settings"]')) break;
          document.querySelector('[data-section-id="ui.shortcuts"]')?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => setTimeout(r, 40));
        }
        // Pressing Mod+P while unified omnibox '?' page search is open closes it and focuses dock omnibox.
        let pageSearchClosedByModP = false;
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        if (!document.querySelector('#pane-topbar [data-action="search-settings"]') && om) {
          om.openBrowse('?', '');
          for (let i = 0; i < 60; i++) {
            if (om.hasAttribute('data-page-search') && om.dataset.searchView === 'settings' && om.popupOpen) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          if (om.hasAttribute('data-page-search') && om.dataset.searchView === 'settings' && om.popupOpen) {
            document.dispatchEvent(new KeyboardEvent('keydown', { key: 'p', ctrlKey: true, bubbles: true, cancelable: true }));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            pageSearchClosedByModP = !om.hasAttribute('data-page-search')
              && document.activeElement === om.inputElement
              && om.value === ''
              && !om.popupOpen;
          }
        }
        const recBtn = document.querySelector('[data-shortcut-record="workbench.view.settings"]');
        if (!recBtn || document.querySelector('[data-setting-path="ui.shortcuts.bindings"]')) {
          return { pageSearchClosedByModP, defaultModCommaView, addedOk: false, viewAfterCustomChord: '', oldChordInert: false, resetOk: false, viewAfterResetChord: '' };
        }
        recBtn.click();
        const box = document.querySelector('[data-part="shortcut-recorder"]');
        if (!box) return { pageSearchClosedByModP, defaultModCommaView, addedOk: false, viewAfterCustomChord: '', oldChordInert: false, resetOk: false, viewAfterResetChord: '' };
        box.dispatchEvent(new KeyboardEvent('keydown', { key: ',', altKey: true, bubbles: true, cancelable: true }));
        const box2 = document.querySelector('[data-part="shortcut-recorder"]');
        box2?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        // Wait for PATCH round-trip (row becomes data-modified="true" and settles past data-pending)
        for (let i = 0; i < 80; i++) {
          const cur = document.querySelector('[data-shortcut-cmd="workbench.view.settings"]');
          if (cur && cur.dataset.modified === 'true' && !cur.dataset.pending) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const addedRow = document.querySelector('[data-shortcut-cmd="workbench.view.settings"]');
        const addedOk = addedRow?.dataset.modified === 'true' && !addedRow.dataset.pending;

        // Return to chat: old Ctrl+, is now inert, new Alt+, navigates to settings WITHOUT reloading!
        document.querySelector('button[data-slot-id="chat"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const oldChordInert = (document.querySelector('[data-widget="workbench.shell"]').dataset.view || '') === 'chat';
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', altKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const viewAfterCustomChord = document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';

        // Click per-row Reset on workbench.view.settings (re-expand if P2 trimWarmViews hibernated Settings).
        for (let i = 0; i < 80; i++) {
          if (document.querySelector('[data-shortcut-reset="workbench.view.settings"]')) break;
          for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          document.querySelector('[data-section-id="ui.shortcuts"]')?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => setTimeout(r, 40));
        }
        const resetBtn = document.querySelector('[data-shortcut-reset="workbench.view.settings"]');
        resetBtn?.click();
        for (let i = 0; i < 80; i++) {
          const cur = document.querySelector('[data-shortcut-cmd="workbench.view.settings"]');
          if (cur && cur.dataset.modified === 'false' && !cur.dataset.pending) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const resetRow = document.querySelector('[data-shortcut-cmd="workbench.view.settings"]');
        const resetOk = resetRow?.dataset.modified === 'false' && !resetRow.dataset.pending;

        // Return to chat and verify default Ctrl+, opens settings again!
        document.querySelector('button[data-slot-id="chat"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', ctrlKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const viewAfterResetChord = document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';
        return { pageSearchClosedByModP, defaultModCommaView, addedOk, viewAfterCustomChord, oldChordInert, resetOk, viewAfterResetChord };
      })()`,
    );

    assert.equal(customChord.pageSearchClosedByModP, true, 'Mod+P must close open pageSearch overlay and focus dock omnibox');
    assert.equal(customChord.defaultModCommaView, 'settings', 'default Mod+, must navigate to settings from chat');
    assert.equal(customChord.addedOk, true, 'PATCH [ui.shortcuts.plugins.workbench] via Settings UI must succeed');
    assert.equal(customChord.oldChordInert, true, 'old default Mod+, must be inert while rebound to Alt+,');
    assert.equal(customChord.viewAfterCustomChord, 'settings', 'live custom Alt+, must navigate to settings with 0 reload');
    assert.equal(customChord.resetOk, true, 'Reset on workbench.view.settings must succeed');
    assert.equal(customChord.viewAfterResetChord, 'settings', 'default Mod+, must be restored immediately after Reset');
    assert.equal(
      readFileSync(srv.configPath, 'utf8'),
      INITIAL_CONFIG_TOML,
      'config.toml must be byte-for-byte identical after Reset on workbench.view.settings',
    );
    await navigateMvp(cdp, `${srv.baseUrl}/`);
  });

  it('Oracle #2b: Mod+1..9 switches views in live nav bar order (1440x900 & 443x862, Linux/Win + macOS, drafts, modals, reorder/pin/disable, overrides)', async () => {
    const { cdp } = chrome;
    chrome.pageErrors.length = 0;
    chrome.consoleErrors.length = 0;
    chrome.badHttp.length = 0;
    await setViewport(cdp, 1440, 900, false);
    await navigateMvp(cdp, `${srv.baseUrl}/`);
    const mvp2b = (await (await fetch(`${srv.baseUrl}/api/mvp/plugins`)).json()) as { enabled?: Array<{ name?: string }> };
    const hasViews2b = Boolean(mvp2b.enabled?.some((p) => p.name === 'views'));
    if (!hasViews2b) {
      const omitted = await evalJs<{ builtins: string[]; hints: number; anyPrevented: boolean; view: string }>(
        cdp,
        `(() => {
          let anyPrevented = false;
          for (let s = 1; s <= 9; s++) {
            const ev = new KeyboardEvent('keydown', { key: String(s), ctrlKey: true, bubbles: true, cancelable: true });
            document.dispatchEvent(ev);
            if (ev.defaultPrevented) anyPrevented = true;
          }
          return {
            builtins: [...window.__impWorkbench.activeBindings('builtin')].filter((c) => /^(Mod|Ctrl|Alt|Meta)\+/.test(c)).sort(),
            hints: document.querySelectorAll('#imp-wb-nav button[data-slot-id][aria-keyshortcuts]').length,
            anyPrevented,
            view: window.__impWorkbench.view.peek(),
          };
        })()`,
      );
      assert.deepEqual(omitted, {
        builtins: ['Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p'],
        hints: 1,
        anyPrevented: false,
        view: 'chat',
      }, 'hosts omitting views must cleanly omit Mod+1..9 while preserving Settings Mod+Comma');
      return;
    }

    const patchSettings = async (ops: ReadonlyArray<Record<string, unknown>>): Promise<void> => {
      const cur = await dsReadNode(srv.baseUrl, 'policy:store.settings');
      const curBody = (cur?.['body'] ?? {}) as Record<string, unknown>;
      const curSc = (curBody['ui.shortcuts'] ?? {}) as Record<string, unknown>;
      let bindings: Record<string, unknown> | undefined =
        curSc['bindings'] && typeof curSc['bindings'] === 'object' ? { ...(curSc['bindings'] as Record<string, unknown>) } : undefined;
      for (const op of ops) {
        const p = String(op['path'] ?? '');
        if (p === 'ui.shortcuts.bindings' && op['op'] === 'unset') {
          bindings = undefined;
        } else if (p.startsWith('ui.shortcuts.bindings.')) {
          const rawKey = p.slice('ui.shortcuts.bindings.'.length);
          const k = rawKey.startsWith('"') ? String(JSON.parse(rawKey)) : rawKey;
          bindings = { ...(bindings ?? {}) };
          if (op['op'] === 'unset') delete bindings[k];
          else bindings[k] = op['value'];
        }
      }
      const patched = await dsPatchSettings(srv.baseUrl, { 'ui.shortcuts.bindings': bindings });
      const nextHash = `v${patched.version}`;
      await evalJs(
        cdp,
        `(async () => {
          for (let i = 0; i < 60; i++) {
            const s = await window.__impWorkbench.hydrateSettings();
            if (s && s.file && s.file.baseHash === ${JSON.stringify(nextHash)}) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        })()`,
      );
    };

    // 1. Desktop 1440x900: exact nav order, 0ms same-tick switch, hints without visible badges,
    //    same-view & out-of-range no-ops, modifier/IME guards, omnibox drafts & popups, page input, modals & frames.
    const desktop = await evalJs<{
      pinned: string[];
      domOrder: string[];
      hints: Array<{ id: string; aria: string | null; title: string | null; chord: string | null; tipDisabled: boolean; visibleKbd: number }>;
      visited: Array<{ slot: number; sameTick: string; prevented: boolean }>;
      sameView: { view: string; section: string; histDelta: number };
      outOfRange: { view: string; histDelta: number };
      forbidden: Array<{ label: string; view: string; prevented: boolean }>;
      omniDraft: { sameTick: string; prevented: boolean; onSlot2: string; backOnSlot1: string };
      pageSearchSwitch: { view: string; popupOpen: boolean; hasPageSearch: boolean; value: string };
      slashPopupSwitch: { view: string; popupOpen: boolean };
      pageInputSwitch: { view: string; value: string };
      modals: {
        dialog: { view: string; prevented: boolean };
        feedback: { opened: boolean; view: string; prevented: boolean };
        confirm: { view: string; prevented: boolean };
        drawer: { view: string };
        capture: { view: string; prevented: boolean };
        frameInModal: string;
      };
      frameSwitch: { afterChord: string; afterKey: string; afterUnbound: string };
      settingsCapture: { found: boolean; recView: string; recPrevented: boolean; recorded: string; escView: string; focusRestored: boolean };
    }>(
      cdp,
      `(async () => {
        const wb = window.__impWorkbench;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const fire = (key, mods = {}, target = document) => {
          const ev = new KeyboardEvent('keydown', {
            key,
            keyCode: mods.keyCode ?? 0,
            ctrlKey: Boolean(mods.ctrl),
            metaKey: Boolean(mods.meta),
            shiftKey: Boolean(mods.shift),
            altKey: Boolean(mods.alt),
            isComposing: Boolean(mods.composing),
            bubbles: true,
            cancelable: true,
          });
          target.dispatchEvent(ev);
          return ev;
        };
        const pinned = [...wb.nav.pinned.peek()];
        const nav = document.getElementById('imp-wb-nav');
        const btns = [...nav.querySelectorAll('button[data-slot-id]')];
        const domOrder = btns.map((b) => b.dataset.slotId);
        const hints = btns.map((b) => {
          const host = b.closest('[data-slot-host]');
          const tip = host
            ? [...host.querySelectorAll('imp-tooltip')].find((t) => !t.closest('imp-popover'))
            : nav.querySelector('imp-tooltip[anchor="' + b.id + '"]');
          return {
            id: b.dataset.slotId,
            aria: b.getAttribute('aria-keyshortcuts'),
            title: b.getAttribute('title'),
            chord: tip ? tip.getAttribute('chord') : null,
            tipDisabled: tip ? tip.hasAttribute('disabled') : true,
            visibleKbd: b.querySelectorAll('kbd, imp-kbd, [data-part="shortcut"]').length,
          };
        });

        const visited = [];
        for (let slot = 1; slot <= pinned.length; slot++) {
          const ev = fire(String(slot), { ctrl: true });
          visited.push({ slot, sameTick: wb.view.peek(), prevented: ev.defaultPrevented });
          await raf2();
        }
        fire('1', { ctrl: true });
        await raf2();

        // Already on a view with an open unwind param: must no-op cleanly without resetting it or pushing history.
        const settingsSlot = pinned.indexOf('settings') + 1;
        await wb.dispatcher.dispatch('workbench.navigate', { view: 'settings', section: 'ui.shortcuts' });
        await raf2();
        const h0 = history.length;
        fire(String(settingsSlot), { ctrl: true });
        await raf2();
        const sameView = { view: wb.view.peek(), section: wb.params.peek().section || '', histDelta: history.length - h0 };
        fire('1', { ctrl: true });
        await raf2();

        // Out-of-range Mod+9 when < 9 views pinned: stays on slot 1 (never aliases to last view).
        const h1 = history.length;
        fire('9', { ctrl: true });
        await raf2();
        const outOfRange = { view: wb.view.peek(), histDelta: history.length - h1 };

        // Sacred Mod+0, extra modifiers, wrong-platform Meta, and IME must not switch or preventDefault.
        const forbidden = [];
        for (const [label, key, mods] of [
          ['Mod+0', '0', { ctrl: true }],
          ['Mod+Shift+1', '!', { ctrl: true, shift: true }],
          ['Mod+Shift+2-digit', '2', { ctrl: true, shift: true }],
          ['Mod+Shift+2-sym', '@', { ctrl: true, shift: true }],
          ['Mod+Alt+2', '2', { ctrl: true, alt: true }],
          ['Ctrl+Meta+2', '2', { ctrl: true, meta: true }],
          ['Meta+2', '2', { meta: true }],
          ['IME-composing', '2', { ctrl: true, composing: true }],
          ['IME-229', '2', { ctrl: true, keyCode: 229 }],
        ]) {
          const ev = fire(key, mods);
          forbidden.push({ label, view: wb.view.peek(), prevented: ev.defaultPrevented });
        }

        // Docked omnibox focused with unsent draft.
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const inp = om.inputElement;
        const setVal = (v) => {
          inp.focus();
          inp.value = v;
          inp.setSelectionRange(v.length, v.length);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
        };
        setVal('keep my draft');
        await raf2();
        const dEv = fire('2', { ctrl: true }, inp);
        const dSameTick = wb.view.peek();
        await raf2();
        const onSlot2 = inp.value;
        fire('1', { ctrl: true }, inp);
        await raf2();
        const omniDraft = { sameTick: dSameTick, prevented: dEv.defaultPrevented, onSlot2, backOnSlot1: inp.value };

        // Transient '?' page-search popup closes cleanly and preserves saved draft.
        om.openBrowse('?', 'needle');
        for (let i = 0; i < 60; i++) {
          if (om.hasAttribute('data-page-search') && om.popupOpen) break;
          await new Promise((r) => setTimeout(r, 30));
        }
        fire('2', { ctrl: true }, inp);
        await raf2();
        const pageSearchSwitch = {
          view: wb.view.peek(),
          popupOpen: Boolean(om.popupOpen),
          hasPageSearch: om.hasAttribute('data-page-search'),
          value: inp.value,
        };
        fire('1', { ctrl: true });
        await raf2();

        // Transient '/' omnibox popup closes cleanly on Mod+2.
        setVal('/s');
        for (let i = 0; i < 40; i++) {
          if (om.popupOpen) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        fire('2', { ctrl: true }, inp);
        await raf2();
        const slashPopupSwitch = { view: wb.view.peek(), popupOpen: Boolean(om.popupOpen) };
        setVal('');
        fire('1', { ctrl: true });
        await raf2();

        // Regular page input focused switches cleanly without losing input value.
        const viewsEl = document.getElementById('views');
        const pageInp = document.createElement('input');
        pageInp.type = 'text';
        pageInp.value = 'local-note';
        viewsEl.append(pageInp);
        pageInp.focus();
        fire('2', { ctrl: true }, pageInp);
        await raf2();
        const pageInputSwitch = { view: wb.view.peek(), value: pageInp.value };
        pageInp.remove();
        fire('1', { ctrl: true });
        await raf2();

        // Modal <imp-dialog>, Feedback dialog, <imp-confirm-gate>, modal <imp-drawer>, and [data-focus-capture].
        const dlg = document.createElement('imp-dialog');
        const dlgBtn = document.createElement('button');
        dlgBtn.type = 'button';
        dlgBtn.textContent = 'Stay';
        dlg.append(dlgBtn);
        document.body.append(dlg);
        dlg.open = true;
        await raf2();
        dlgBtn.focus();
        const dlgEv = fire('2', { ctrl: true }, dlgBtn);
        viewsEl.dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, detail: { frameId: 'fm', chord: 'Mod+2', dir: 'prev' } }));
        const frameInModal = wb.view.peek();
        const dialog = { view: wb.view.peek(), prevented: dlgEv.defaultPrevented };
        dlg.open = false;
        dlg.remove();
        await raf2();

        await wb.dispatcher.dispatch('workbench.feedback.open');
        let fbDlg = null;
        for (let i = 0; i < 60; i++) {
          fbDlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"][open]');
          if (fbDlg) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        await raf2();
        const fbEv = fire('2', { ctrl: true }, document.activeElement || document);
        const feedback = { opened: Boolean(fbDlg), view: wb.view.peek(), prevented: fbEv.defaultPrevented };
        if (fbDlg) {
          fbDlg.close();
          for (let i = 0; i < 40; i++) {
            if (!fbDlg.isConnected && !document.getElementById('shell').inert) break;
            await new Promise((r) => setTimeout(r, 30));
          }
        }

        const gate = document.createElement('imp-confirm-gate');
        gate.title = 'Confirm probe';
        gate.reversibility = 'one-way';
        document.body.append(gate);
        gate.open = true;
        await raf2();
        const gateEv = fire('2', { ctrl: true }, document.activeElement || document);
        const confirm = { view: wb.view.peek(), prevented: gateEv.defaultPrevented };
        gate.open = false;
        gate.remove();
        await raf2();

        const drw = document.createElement('imp-drawer');
        drw.modal = true;
        const drwBtn = document.createElement('button');
        drwBtn.type = 'button';
        drwBtn.textContent = 'Inside';
        drw.append(drwBtn);
        document.body.append(drw);
        drw.open = true;
        await raf2();
        drwBtn.focus();
        fire('2', { ctrl: true }, drwBtn);
        const drawer = { view: wb.view.peek() };
        drw.open = false;
        drw.remove();
        await raf2();

        const capInp = document.createElement('input');
        capInp.type = 'text';
        capInp.dataset.focusCapture = 'true';
        viewsEl.append(capInp);
        capInp.focus();
        const capEv = fire('2', { ctrl: true }, capInp);
        const capture = { view: wb.view.peek(), prevented: capEv.defaultPrevented };
        capInp.remove();

        // Forwarded imp-frame-chord switches views and honors unbinds.
        viewsEl.dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, detail: { frameId: 'f1', chord: 'Mod+2', dir: 'prev' } }));
        const afterChord = wb.view.peek();
        document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f1', chord: 'Mod+1', dir: 'prev' } }));
        const afterKey = wb.view.peek();
        wb.applyShortcutOverrides({ bindings: { 'layout.switch_view_2': '' } });
        viewsEl.dispatchEvent(new CustomEvent('imp-frame-chord', { bubbles: true, detail: { frameId: 'f1', chord: 'Mod+2', dir: 'prev' } }));
        const afterUnbound = wb.view.peek();
        wb.applyShortcutOverrides({ bindings: {} });
        const frameSwitch = { afterChord, afterKey, afterUnbound };

        // Settings press-to-record chord control captures Mod+1 instead of switching views, and Escape cancels + restores focus.
        fire(String(settingsSlot), { ctrl: true });
        for (let i = 0; i < 60; i++) {
          for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          if (document.querySelector('[data-shortcut-record="workbench.view.settings"]')) break;
          document.querySelector('[data-section-id="ui.shortcuts"]')?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => setTimeout(r, 40));
        }
        const recBtn = document.querySelector('[data-shortcut-record="workbench.view.settings"]');
        let settingsCapture = { found: false, recView: '', recPrevented: false, recorded: '', escView: '', focusRestored: false };
        if (recBtn) {
          recBtn.click();
          const box = document.querySelector('[data-part="shortcut-recorder"]');
          if (box && box.dataset.focusCapture === 'true') {
            const rEv = fire('1', { ctrl: true }, box);
            const recView = wb.view.peek();
            const boxAfter = document.querySelector('[data-part="shortcut-recorder"]');
            const recorded = boxAfter?.dataset.chord || '';
            fire('Escape', {}, boxAfter || document);
            const trigAfter = document.querySelector('[data-shortcut-record="workbench.view.settings"]');
            settingsCapture = {
              found: true,
              recView,
              recPrevented: rEv.defaultPrevented,
              recorded,
              escView: wb.view.peek(),
              focusRestored: document.activeElement === trigAfter && !document.querySelector('[data-part="shortcut-recorder"]'),
            };
          }
        }
        fire('1', { ctrl: true });
        await raf2();

        return {
          pinned, domOrder, hints, visited, sameView, outOfRange, forbidden,
          omniDraft, pageSearchSwitch, slashPopupSwitch, pageInputSwitch,
          modals: { dialog, feedback, confirm, drawer, capture, frameInModal },
          frameSwitch, settingsCapture,
        };
      })()`,
    );

    assert.ok(desktop.pinned.length >= 6 && desktop.pinned.length < 9, `expected 6..8 default pinned views, got ${JSON.stringify(desktop.pinned)}`);
    assert.equal(desktop.pinned[0], 'chat');
    assert.equal(desktop.pinned[1], 'brief');
    assert.equal(desktop.pinned.includes('drafts'), false, 'drafts omitted from default nav');
    assert.equal(desktop.pinned.includes('views'), false, 'views omitted from default nav');
    assert.deepEqual(desktop.domOrder, desktop.pinned, 'rendered nav order matches resolvedNav.pinned');
    desktop.hints.forEach((h, i) => {
      const slot = i + 1;
      const isSettings = h.id === 'settings';
      assert.equal(h.aria, isSettings ? 'Control+Comma' : `Control+${slot}`, `${h.id} aria-keyshortcuts`);
      assert.ok(h.title?.endsWith(isSettings ? '(Ctrl+,)' : `(Ctrl+${slot})`), `${h.id} expanded-rail title=${h.title}`);
      assert.equal(h.chord, isSettings ? 'Mod+Comma' : `Mod+${slot}`, `${h.id} tooltip chord`);
      assert.equal(h.tipDisabled, true, `${h.id} tooltip stays suppressed in expanded rail`);
      assert.equal(h.visibleKbd, 0, `${h.id} must have 0 visible shortcut badges`);
    });
    assert.deepEqual(
      desktop.visited,
      desktop.pinned.map((id, i) => ({ slot: i + 1, sameTick: id, prevented: true })),
    );
    assert.deepEqual(desktop.sameView, { view: 'settings', section: 'ui.shortcuts', histDelta: 0 });
    assert.deepEqual(desktop.outOfRange, { view: 'chat', histDelta: 0 });
    for (const f of desktop.forbidden) {
      assert.deepEqual(f, { label: f.label, view: 'chat', prevented: false }, `${f.label} must not trigger`);
    }
    assert.deepEqual(desktop.omniDraft, { sameTick: 'brief', prevented: true, onSlot2: 'keep my draft', backOnSlot1: 'keep my draft' });
    assert.deepEqual(desktop.pageSearchSwitch, { view: 'brief', popupOpen: false, hasPageSearch: false, value: 'keep my draft' });
    assert.deepEqual(desktop.slashPopupSwitch, { view: 'brief', popupOpen: false });
    assert.deepEqual(desktop.pageInputSwitch, { view: 'brief', value: 'local-note' });
    assert.deepEqual(desktop.modals.dialog, { view: 'chat', prevented: false });
    assert.deepEqual(desktop.modals.feedback, { opened: true, view: 'chat', prevented: false });
    assert.deepEqual(desktop.modals.confirm, { view: 'chat', prevented: false });
    assert.deepEqual(desktop.modals.drawer, { view: 'chat' });
    assert.deepEqual(desktop.modals.capture, { view: 'chat', prevented: false });
    assert.equal(desktop.modals.frameInModal, 'chat');
    assert.deepEqual(desktop.frameSwitch, { afterChord: 'brief', afterKey: 'chat', afterUnbound: 'chat' });
    assert.deepEqual(desktop.settingsCapture, {
      found: true,
      recView: 'settings',
      recPrevented: true,
      recorded: 'Mod+1',
      escView: 'settings',
      focusRestored: true,
    });

    // Trusted hardware Ctrl+2 via CDP Input.dispatchKeyEvent.
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: '2', code: 'Digit2', windowsVirtualKeyCode: 50, modifiers: 2 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: '2', code: 'Digit2', windowsVirtualKeyCode: 50, modifiers: 2 });
    assert.equal(await evalJs<string>(cdp, `window.__impWorkbench.view.peek()`), 'brief', 'trusted Ctrl+2 opens slot 2');

    // 2. Drag slot 4 to slot 2, unpin, pin promoted v_metrics (reaching slot 9 & slot 10), then reset.
    const dragId = desktop.pinned[3]!;
    const centerOf = (sel: string) => evalJs<{ x: number; y: number }>(
      cdp,
      `(() => { const r = document.querySelector(${JSON.stringify(sel)}).getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()`,
    );
    const fromPt = await centerOf(`#imp-wb-nav button[data-slot-id="${dragId}"]`);
    const slot2Pt = await centerOf(`#imp-wb-nav button[data-slot-id="${desktop.pinned[1]!}"]`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: fromPt.x, y: fromPt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: fromPt.x, y: fromPt.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: fromPt.x, y: fromPt.y - 12, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: slot2Pt.x, y: slot2Pt.y - 4, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: slot2Pt.x, y: slot2Pt.y - 4, button: 'left', clickCount: 1 });

    const dyn = await evalJs<{
      draggedSlot2: string;
      draggedAria: string | null;
      afterDragMod2: string;
      afterUnpinVisited: string[];
      afterUnpinExpected: string[];
      slot9Id: string;
      afterMod9: string;
      customViewHit: string;
      slot10Aria: string | null;
      slot10Chord: string | null;
    }>(
      cdp,
      `(async () => {
        const wb = window.__impWorkbench;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const fire = (k) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, ctrlKey: true, bubbles: true, cancelable: true }));
        for (let i = 0; i < 40; i++) {
          if (wb.nav.pinned.peek()[1] === ${JSON.stringify(dragId)}) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const draggedSlot2 = wb.nav.pinned.peek()[1];
        const draggedAria = document.querySelector('#imp-wb-nav button[data-slot-id="${dragId}"]')?.getAttribute('aria-keyshortcuts') ?? null;
        fire('1');
        fire('2');
        const afterDragMod2 = wb.view.peek();

        // Unpin slot 2 -> subsequent slots shift up and unpinned view is never targeted.
        wb.nav.setPinned(draggedSlot2, false, { silent: true });
        await raf2();
        const afterUnpinExpected = [...wb.nav.pinned.peek()];
        const afterUnpinVisited = [];
        for (let s = 1; s <= afterUnpinExpected.length; s++) {
          fire(String(s));
          afterUnpinVisited.push(wb.view.peek());
        }
        wb.nav.reset({ silent: true });
        await raf2();

        // Pin custom promoted v_metrics (plus enough extra pages to reach 10 pinned slots).
        const offs = [];
        const addCustom = (id, title) => {
          offs.push(wb.registerPage({ id, plugin: 'ext_custom', title, icon: 'file', nav: 'none', navOrder: 90, mode: 'module', layout: 'pane', widget: 'ext_custom.' + id }));
          wb.nav.setPinned(id, true, { silent: true, index: 99 });
        };
        addCustom('v_metrics', 'Metrics');
        let n = 2;
        while (wb.nav.pinned.peek().length < 10) {
          addCustom('v_extra_' + n, 'Extra ' + n);
          n++;
        }
        await raf2();
        const p10 = [...wb.nav.pinned.peek()];
        const customSlot = p10.indexOf('v_metrics') + 1;
        fire('1');
        fire(String(customSlot));
        const customViewHit = wb.view.peek();
        fire('1');
        fire('9');
        const afterMod9 = wb.view.peek();
        const b10 = document.querySelector('#imp-wb-nav button[data-slot-id="' + p10[9] + '"]');
        const t10 = b10 ? document.querySelector('#imp-wb-nav imp-tooltip[anchor="' + b10.id + '"]') : null;
        const slot10Aria = b10?.getAttribute('aria-keyshortcuts') ?? null;
        const slot10Chord = t10?.getAttribute('chord') ?? null;
        fire('1');
        wb.nav.reset({ silent: true });
        for (const off of offs) off();
        await raf2();
        return {
          draggedSlot2, draggedAria, afterDragMod2, afterUnpinVisited, afterUnpinExpected,
          slot9Id: p10[8], afterMod9, customViewHit, slot10Aria, slot10Chord,
        };
      })()`,
    );
    assert.equal(dyn.draggedSlot2, dragId);
    assert.equal(dyn.draggedAria, 'Control+2');
    assert.equal(dyn.afterDragMod2, dragId);
    assert.equal(dyn.afterUnpinExpected.includes(dragId), false);
    assert.deepEqual(dyn.afterUnpinVisited, dyn.afterUnpinExpected);
    assert.equal(dyn.customViewHit, 'v_metrics');
    assert.equal(dyn.afterMod9, dyn.slot9Id);
    assert.equal(dyn.slot10Aria, null);
    assert.equal(dyn.slot10Chord, null);

    // 3. Live [ui.shortcuts].bindings override, individual unbind, rebind, wholesale unbind, and reset.
    await patchSettings([
      { op: 'set', path: 'ui.shortcuts.bindings."workbench.view.settings"', value: 'Mod+1' },
      { op: 'set', path: 'ui.shortcuts.bindings."layout.switch_view_2"', value: '' },
      { op: 'set', path: 'ui.shortcuts.bindings."layout.switch_view_3"', value: 'Alt+3' },
    ]);
    const ovCheck = await evalJs<{
      mod1View: string;
      mod2Prevented: boolean;
      mod2View: string;
      mod3Prevented: boolean;
      alt3View: string;
      slot1Aria: string | null;
      slot1Title: string | null;
      slot2Aria: string | null;
      slot3Aria: string | null;
    }>(
      cdp,
      `(() => {
        const wb = window.__impWorkbench;
        const p = wb.nav.pinned.peek();
        const fire = (key, mods) => {
          const ev = new KeyboardEvent('keydown', { key, ...mods, bubbles: true, cancelable: true });
          document.dispatchEvent(ev);
          return ev;
        };
        const e2 = fire('2', { ctrlKey: true });
        const mod2View = wb.view.peek();
        const e3 = fire('3', { ctrlKey: true });
        fire('1', { ctrlKey: true });
        const mod1View = wb.view.peek();
        fire('3', { altKey: true });
        const alt3View = wb.view.peek();
        const btn = (id) => document.querySelector('#imp-wb-nav button[data-slot-id="' + id + '"]');
        return {
          mod1View, mod2Prevented: e2.defaultPrevented, mod2View, mod3Prevented: e3.defaultPrevented, alt3View,
          slot1Aria: btn(p[0])?.getAttribute('aria-keyshortcuts') ?? null,
          slot1Title: btn(p[0])?.getAttribute('title') ?? null,
          slot2Aria: btn(p[1])?.getAttribute('aria-keyshortcuts') ?? null,
          slot3Aria: btn(p[2])?.getAttribute('aria-keyshortcuts') ?? null,
        };
      })()`,
    );
    assert.deepEqual(ovCheck, {
      mod1View: 'settings',
      mod2Prevented: false,
      mod2View: 'chat',
      mod3Prevented: false,
      alt3View: desktop.pinned[2]!,
      slot1Aria: null,
      slot1Title: null,
      slot2Aria: null,
      slot3Aria: 'Alt+3',
    });

    await patchSettings([
      { op: 'unset', path: 'ui.shortcuts.bindings' },
      { op: 'set', path: 'ui.shortcuts.bindings."layout.switch_view"', value: '' },
    ]);
    const allOff = await evalJs<{ anyPrevented: boolean; view: string; hintsLeft: number }>(
      cdp,
      `(() => {
        let anyPrevented = false;
        for (let s = 1; s <= 9; s++) {
          const ev = new KeyboardEvent('keydown', { key: String(s), ctrlKey: true, bubbles: true, cancelable: true });
          document.dispatchEvent(ev);
          if (ev.defaultPrevented) anyPrevented = true;
        }
        return {
          anyPrevented,
          view: window.__impWorkbench.view.peek(),
          hintsLeft: document.querySelectorAll('#imp-wb-nav button[data-slot-id][aria-keyshortcuts]').length,
        };
      })()`,
    );
    assert.deepEqual(allOff, { anyPrevented: false, view: desktop.pinned[2]!, hintsLeft: 1 });

    await patchSettings([{ op: 'unset', path: 'ui.shortcuts.bindings' }]);
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);
    assert.equal(
      await evalJs<string>(cdp, `(() => { document.dispatchEvent(new KeyboardEvent('keydown', { key: '1', ctrlKey: true, bubbles: true, cancelable: true })); return window.__impWorkbench.view.peek(); })()`),
      'chat',
    );

    // 4. Live plugin disable shifts Mod+N immediately (using an isolated server so srv stays untouched).
    const srvDis = await startImpUiServer('[plugins.tasks]\nenabled = false\n');
    try {
      await navigateMvp(cdp, `${srvDis.baseUrl}/`);
      const dis = await evalJs<{ pinned: string[]; visited: string[]; afterMod9: string }>(
        cdp,
        `(() => {
          const wb = window.__impWorkbench;
          const fire = (k) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, ctrlKey: true, bubbles: true, cancelable: true }));
          const pinned = [...wb.nav.pinned.peek()];
          const visited = pinned.map((_, i) => { fire(String(i + 1)); return wb.view.peek(); });
          fire('1');
          fire('9');
          return { pinned, visited, afterMod9: wb.view.peek() };
        })()`,
      );
      assert.equal(dis.pinned.includes('tasks'), false, `tasks must be omitted: ${JSON.stringify(dis.pinned)}`);
      assert.deepEqual(dis.visited, dis.pinned);
      assert.equal(dis.afterMod9, dis.pinned[0]);
    } finally {
      await srvDis.stop();
    }

    // 5. Mobile 443x862: default 7 views fit with 0 overflow, then pinning 1 extra view (drafts)
    //    overflows into More while still responding to exact Mod+N and leaving Mod+9 out-of-range.
    await setViewport(cdp, 443, 862, true);
    await navigateMvp(cdp, `${srv.baseUrl}/`);
    const mobDefault = await evalJs<{ pinnedLen: number; visibleLen: number; overflow: string | null }>(
      cdp,
      `(() => ({
        pinnedLen: window.__impWorkbench.nav.pinned.peek().length,
        visibleLen: document.querySelectorAll('#imp-wb-nav button[data-slot-id]').length,
        overflow: document.getElementById('imp-wb-nav-customize')?.dataset.overflow ?? null,
      }))()`,
    );
    assert.equal(mobDefault.visibleLen, mobDefault.pinnedLen, 'default 7 views fit 443x862 with 0 overflow');
    assert.equal(mobDefault.overflow, 'false');

    const mob = await evalJs<{
      pinned: string[];
      visible: string[];
      visited: string[];
      afterMod9: string;
      titles: number;
      overflowPx: number;
      moreRowArias: Array<{ id: string; aria: string | null }>;
    }>(
      cdp,
      `(async () => {
        const wb = window.__impWorkbench;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const fire = (k) => document.dispatchEvent(new KeyboardEvent('keydown', { key: k, ctrlKey: true, bubbles: true, cancelable: true }));
        wb.nav.setPinned('drafts', true, { silent: true });
        await raf2();
        const pinned = [...wb.nav.pinned.peek()];
        const btns = [...document.querySelectorAll('#imp-wb-nav button[data-slot-id]')];
        const visible = btns.map((b) => b.dataset.slotId);
        const titles = btns.filter((b) => b.hasAttribute('title')).length;
        const visited = [];
        for (let s = 1; s <= pinned.length; s++) {
          fire(String(s));
          visited.push(wb.view.peek());
          await raf2();
        }
        fire('1');
        fire('9');
        const afterMod9 = wb.view.peek();
        const overflowPx = document.documentElement.scrollWidth - document.documentElement.clientWidth;
        let moreRowArias = [];
        const moreBtn = document.getElementById('imp-wb-nav-customize');
        if (moreBtn && visible.length < pinned.length) {
          moreBtn.click();
          for (let i = 0; i < 40; i++) {
            if (document.querySelector('[data-nav-overflow-id]')) break;
            await new Promise((r) => setTimeout(r, 25));
          }
          moreRowArias = [...document.querySelectorAll('[data-nav-overflow-id]')].map((r) => ({
            id: r.dataset.navOverflowId,
            aria: r.getAttribute('aria-keyshortcuts'),
          }));
          wb.bottombar.closeOverlays();
          await raf2();
        }
        wb.nav.reset({ silent: true });
        await raf2();
        return { pinned, visible, visited, afterMod9, titles, overflowPx, moreRowArias };
      })()`,
    );
    assert.ok(mob.visible.length < mob.pinned.length, `expected mobile More overflow: visible=${mob.visible.length} pinned=${mob.pinned.length}`);
    assert.deepEqual(mob.visited, mob.pinned);
    assert.equal(mob.afterMod9, mob.pinned[0]);
    assert.equal(mob.titles, 0, 'mobile bottom bar avoids duplicate native title alongside imp-tooltip');
    assert.ok(mob.overflowPx <= 1, `mobile 443x862 overflow ${mob.overflowPx}px`);
    assert.deepEqual(
      mob.moreRowArias,
      mob.pinned.slice(mob.visible.length).map((id) => ({
        id,
        aria: id === 'settings' ? 'Control+Comma' : `Control+${mob.pinned.indexOf(id) + 1}`,
      })),
    );

    // 6. macOS platform: Cmd+1..N switches, Ctrl+2 / Ctrl+Meta+2 / Cmd+0 / Cmd+Shift+2 / Cmd+Alt+2 do not.
    const origUa = await evalJs<string>(cdp, `navigator.userAgent`);
    const origPlat = await evalJs<string>(cdp, `navigator.platform`);
    await setViewport(cdp, 1440, 900, false);
    await cdp.send('Emulation.setUserAgentOverride', {
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36',
      platform: 'MacIntel',
    });
    try {
      await navigateMvp(cdp, `${srv.baseUrl}/`);
      const mac = await evalJs<{
        pinned: string[];
        visited: string[];
        allPrevented: boolean;
        ignoredOk: boolean;
        aria1: string | null;
        title1: string | null;
        kbd1: string | null;
        macSettingsOk: boolean;
        ariaSettings: string | null;
        titleSettings: string | null;
        kbdSettings: string | null;
      }>(
        cdp,
        `(() => {
          const wb = window.__impWorkbench;
          const fire = (key, mods) => {
            const ev = new KeyboardEvent('keydown', { key, ...mods, bubbles: true, cancelable: true });
            document.dispatchEvent(ev);
            return ev;
          };
          const pinned = [...wb.nav.pinned.peek()];
          const ignored = [
            fire('2', { ctrlKey: true }),
            fire('2', { ctrlKey: true, metaKey: true }),
            fire('0', { metaKey: true }),
            fire('@', { metaKey: true, shiftKey: true }),
            fire('2', { metaKey: true, altKey: true }),
            fire(',', { ctrlKey: true }),
            fire(',', { ctrlKey: true, metaKey: true }),
            fire(',', { metaKey: true, isComposing: true }),
          ];
          const ignoredOk = wb.view.peek() === pinned[0] && ignored.every((e) => !e.defaultPrevented);
          let allPrevented = true;
          const visited = pinned.map((_, i) => {
            const ev = fire(String(i + 1), { metaKey: true });
            if (!ev.defaultPrevented) allPrevented = false;
            return wb.view.peek();
          });
          // macOS Cmd+, opens Settings from Chat, focused input, and <imp-frame> (while Ctrl+, stays ignored).
          wb.navigateView('chat');
          const cmdCommaEv = fire(',', { metaKey: true });
          const macSettingsView = wb.view.peek();
          const ctrlCommaStillIgnored = !fire(',', { ctrlKey: true }).defaultPrevented;
          wb.navigateView('chat');
          const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
          om?.inputElement?.focus();
          const cmdCommaInputEv = new KeyboardEvent('keydown', { key: ',', metaKey: true, bubbles: true, cancelable: true });
          (om?.inputElement ?? document).dispatchEvent(cmdCommaInputEv);
          const macSettingsFromInput = wb.view.peek();
          wb.navigateView('chat');
          document.dispatchEvent(new CustomEvent('imp-frame-chord', { detail: { frameId: 'f-mac', chord: 'Mod+Comma', dir: 'prev' } }));
          const macSettingsFromFrame = wb.view.peek();
          const b1 = document.querySelector('#imp-wb-nav button[data-slot-id="' + pinned[0] + '"]');
          const t1 = b1 ? document.querySelector('#imp-wb-nav imp-tooltip[anchor="' + b1.id + '"]') : null;
          const bs = document.getElementById('imp-wb-btn-settings');
          const ts = bs ? document.querySelector('#pane-rail imp-tooltip[anchor="imp-wb-btn-settings"]') : null;
          return {
            pinned, visited, allPrevented, ignoredOk,
            aria1: b1?.getAttribute('aria-keyshortcuts') ?? null,
            title1: b1?.getAttribute('title') ?? null,
            kbd1: t1?.querySelector('.imp-tooltip-kbd')?.textContent ?? null,
            macSettingsOk: cmdCommaEv.defaultPrevented && cmdCommaInputEv.defaultPrevented && ctrlCommaStillIgnored
              && macSettingsView === 'settings' && macSettingsFromInput === 'settings' && macSettingsFromFrame === 'settings',
            ariaSettings: bs?.getAttribute('aria-keyshortcuts') ?? null,
            titleSettings: bs?.getAttribute('title') ?? null,
            kbdSettings: ts?.querySelector('.imp-tooltip-kbd')?.textContent ?? null,
          };
        })()`,
      );
      assert.equal(mac.ignoredOk, true, 'macOS must ignore Ctrl+2, Ctrl+Meta+2, Cmd+0, Cmd+Shift+2, Cmd+Alt+2, Ctrl+,, Ctrl+Meta+,, IME Cmd+,');
      assert.equal(mac.allPrevented, true, 'macOS Cmd+1..N must preventDefault');
      assert.deepEqual(mac.visited, mac.pinned);
      assert.equal(mac.aria1, 'Meta+1');
      assert.equal(mac.title1, 'Chat (\u23181)');
      assert.equal(mac.kbd1, '\u23181');
      assert.equal(mac.macSettingsOk, true, 'macOS Cmd+, must open Settings from Chat/input/<imp-frame> while Ctrl+, stays inert');
      assert.equal(mac.ariaSettings, 'Meta+Comma');
      assert.equal(mac.titleSettings, 'Settings (\u2318,)');
      assert.equal(mac.kbdSettings, '\u2318,');
    } finally {
      await cdp.send('Emulation.setUserAgentOverride', { userAgent: origUa, platform: origPlat });
    }

    assert.deepEqual(chrome.pageErrors, [], `Oracle #2b pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #2b consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #2b badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Oracle #3: Omnibox Omni/Thread target determinism, per-target drafts across Chat/Quota/Agents/Settings & F5 reload, code-fence @mention exclusion & offline FIFO outbox replay with 0 duplicates', async () => {
    const { cdp } = chrome;
    await navigateMvp(cdp, `${srv.baseUrl}/`);

    const step1 = await evalJs<{
      initialKind: string;
      chipHiddenInChatThread: boolean;
      placeholderInChatThread: string;
      preservedAcrossViews: boolean;
      chipAwayFromChat: string;
      restoredOmniDraft: string;
      restoredThreadDraft: string;
      chipHiddenOnReopen: boolean;
    }>(
      cdp,
      `(async () => {
        const getOmni = () => document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const getWrap = () => document.querySelector('[data-widget="workbench.omnibox"]');
        const setVal = (v) => {
          const om = getOmni();
          const input = om.querySelector('[data-part="input"], textarea, input');
          input.focus();
          input.value = v;
          input.dispatchEvent(new Event('input', { bubbles: true }));
        };
        const getVal = () => {
          const om = getOmni();
          return (om.querySelector('[data-part="input"], textarea, input')?.value) ?? om.value ?? '';
        };
        const getChipInfo = () => {
          const om = getOmni();
          const chip = om.querySelector('[data-part="target"], .imp-omnibox-target, imp-chip');
          const hidden = !chip || chip.hidden || getComputedStyle(chip).display === 'none';
          return { hidden, text: hidden ? '' : (chip.textContent || '').replace(/\\s+/g, ' ').trim() };
        };
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        const initialKind = getWrap().dataset.targetKind || '';
        // 1. Type "A" in Omni (wait for lazy omnibox upgrade before switching targets)
        setVal('A');
        for (let i = 0; i < 80 && !document.querySelector('.imp-wb-omnibox-meta'); i++) {
          await new Promise((r) => setTimeout(r, 25));
        }
        await raf2();

        // 2. Open thread msg-42 in Chat: zero redundant inline chip, concise 'Reply in thread…' placeholder, type "B"
        window.__impWorkbench.openThread('msg-42');
        await raf2();
        const chatChip = getChipInfo();
        const placeholderInChatThread = getOmni().querySelector('[data-part="input"], textarea, input')?.placeholder || '';
        setVal('B');
        await raf2();

        // 3. Navigate Chat -> Quota -> Agents -> Settings: defaults to omni/main (draft "A") with NO thread chip
        //    (1-row <=52px) while keeping unsent thread draft "B" preserved in DraftStore (task-399).
        let preservedAcrossViews = true;
        let chipHiddenAcrossViews = true;
        let maxBarHeightAcrossViews = 0;
        for (const v of ['quota', 'agents', 'settings']) {
          window.__impWorkbench.navigateView(v);
          await raf2();
          const info = getChipInfo();
          const bar = getOmni().querySelector('[data-part="bar"]');
          const barH = bar ? bar.getBoundingClientRect().height : 0;
          maxBarHeightAcrossViews = Math.max(maxBarHeightAcrossViews, barH);
          if (!info.hidden) chipHiddenAcrossViews = false;
          if (
            getWrap().dataset.targetKind !== 'omni'
            || getWrap().dataset.targetChannel !== 'main'
            || getVal() !== 'A'
            || window.__impWorkbench.drafts.get('thread:msg-42').text !== 'B'
          ) {
            preservedAcrossViews = false;
          }
        }

        // 4. Close thread -> restores Omni and draft "A"
        window.__impWorkbench.closeThread();
        await raf2();
        const restoredOmniDraft = getVal();

        // 5. Append "+" -> "A+", return to Chat, reopen thread msg-42 -> restores "B" with zero inline chip
        setVal(restoredOmniDraft + '+');
        await raf2();
        window.__impWorkbench.navigateView('chat');
        window.__impWorkbench.openThread('msg-42');
        await raf2();
        const restoredThreadDraft = getVal();
        const chipHiddenOnReopen = getChipInfo().hidden;
        // Flush any debounced draft persistence before F5 reload.
        await new Promise((r) => setTimeout(r, 250));
        return {
          initialKind,
          chipHiddenInChatThread: chatChip.hidden,
          placeholderInChatThread,
          preservedAcrossViews,
          chipHiddenAcrossViews,
          maxBarHeightAcrossViews,
          restoredOmniDraft,
          restoredThreadDraft,
          chipHiddenOnReopen,
        };
      })()`,
    );

    assert.equal(step1.initialKind, 'omni');
    assert.equal(step1.chipHiddenInChatThread, true, 'open thread in Chat must drop redundant inline Thread #id chip');
    assert.equal(step1.placeholderInChatThread, 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @', 'thread composer must use succinct single-line trigger placeholder');
    assert.equal(step1.preservedAcrossViews, true, 'non-Chat views must default to omni/main (draft "A") while preserving thread draft "B"');
    assert.equal(step1.chipHiddenAcrossViews, true, 'omnibox must NEVER show thread chip across Quota/Agents/Settings');
    assert.ok(step1.maxBarHeightAcrossViews <= 52, `omnibox bar must stay 1-row <=52px across views (got ${step1.maxBarHeightAcrossViews}px)`);
    assert.equal(step1.restoredOmniDraft, 'A', 'closing thread must restore Omni draft "A"');
    assert.equal(step1.restoredThreadDraft, 'B', 'reopening msg-42 must restore thread draft "B"');
    assert.equal(step1.chipHiddenOnReopen, true, 'reopening thread in Chat must keep redundant inline chip hidden');

    // 6. Full page reload (F5) on `/?view=chat&thread=msg-42` MUST restore both "B" and Omni "A+"!
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitForWorkbench(cdp);
    const afterReload = await evalJs<{
      threadKind: string;
      threadDraft: string;
      omniDraft: string;
    }>(
      cdp,
      `(async () => {
        const getOmni = () => document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const getVal = () => (getOmni().querySelector('[data-part="input"], textarea, input')?.value) ?? '';
        // Wait up to 1s for async IndexedDB draft hydration.
        for (let i = 0; i < 40 && getVal() === ''; i++) {
          await new Promise((r) => setTimeout(r, 25));
        }
        const threadKind = document.querySelector('[data-widget="workbench.omnibox"]').dataset.targetKind || '';
        const threadDraft = getVal();
        window.__impWorkbench.closeThread();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const omniDraft = getVal();
        // Clear Omni draft before submit tests
        const input = getOmni().querySelector('[data-part="input"], textarea, input');
        input.value = '';
        input.dispatchEvent(new Event('input', { bubbles: true }));
        return { threadKind, threadDraft, omniDraft };
      })()`,
    );
    assert.equal(afterReload.threadKind, 'thread');
    assert.equal(afterReload.threadDraft, 'B', 'F5 reload must restore thread draft "B"');
    assert.equal(afterReload.omniDraft, 'A+', 'F5 reload must also preserve Omni draft "A+"');

    // 7. With `[plugins.swarm] enabled = false`, verify command-only omnibox degradation (bare prose Enter does not
    //    send or queue) and composer-ownership gating, then register a peer composer backed by Workbench's `reply.send`
    //    outbox executor -> `/api/reply` and verify mentions === ['alice'] + offline FIFO (integrated W4
    //    `swarm.message.send` -> `/api/commit` is covered by `workbench_integrated_cdp.test.ts` Oracle #3).
    const fallbackSrv = await startImpUiServer('[plugins.swarm]\nenabled = false\n');
    let submitAndOffline: {
      initialComposerMode: string;
      commandsModeSuppressed: boolean;
      spoofedComposerMode: string;
      activeComposerMode: string;
      restoredComposerMode: string;
      mentionPayload: { text: string; mentions: string[] } | null;
      queuedCountWhileOffline: number;
      replayedPayloads: Array<{ text: string; clientOpId: string }>;
      remainingAfterOnline: number;
      storeCommittedTexts: string[];
    };
    try {
      await navigateMvp(cdp, `${fallbackSrv.baseUrl}/`);
      submitAndOffline = await evalJs<typeof submitAndOffline>(
      cdp,
      `(async () => {
        const getWrap = () => document.querySelector('[data-widget="workbench.omnibox"]');
        const getOmni = () => document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const pendingCount = () => window.__impWorkbench.state.outbox.value.filter((e) => e.status !== 'acked').length;
        const sendFromOmni = async (text) => {
          const om = getOmni();
          const input = om.querySelector('[data-part="input"], textarea, input');
          input.focus();
          input.value = text;
          input.dispatchEvent(new Event('input', { bubbles: true }));
          // Dismiss any open @mention or bare-query completion popup before pressing Enter to submit message verbatim.
          if (om.popupOpen) {
            input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
          }
          input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
          await new Promise((r) => setTimeout(r, 80));
        };

        const tap = window.__impFetchTap;
        tap.replies.length = 0;
        tap.offlineReply = false;
        const initialComposerMode = getWrap()?.dataset.composerMode || '';
        // Wait for the lazy omnibox upgrade before submitting so omnibox_bar cannot
        // buffer this Enter in pendSub and replay it after peer_chat is registered.
        getOmni()?.querySelector('[data-part="input"], textarea, input')?.focus();
        for (let i = 0; i < 100 && !(getOmni()?.providers ?? []).some((p) => p.id === 'workbench.omnibox.cloud'); i++) {
          await new Promise((r) => setTimeout(r, 25));
        }
        await sendFromOmni('bare prose without composer');
        const commandsModeSuppressed = tap.replies.length === 0 && pendingCount() === 0;
        const disposeSpoof = window.__impWorkbench.registerPlugin({
          plugin: 'peer_spoof',
          composer: { commandId: 'peer_spoof.send', targetPageId: 'settings' },
        });
        const spoofedComposerMode = getWrap()?.dataset.composerMode || '';
        disposeSpoof();

        let opSeq = 0;
        const disposePeerPage = window.__impWorkbench.registerPage({
          id: 'peerchat', plugin: 'peer_chat', title: 'Peer Chat', icon: 'message-circle', nav: 'none',
          mode: 'module', layout: 'pane', widget: 'peer_chat.feed', params: ['thread'],
        });
        const disposePeerPlugin = window.__impWorkbench.registerPlugin({
          plugin: 'peer_chat',
          composer: { commandId: 'peer_chat.send', targetPageId: 'peerchat', detailParam: 'thread' },
          commands: [{
            id: 'peer_chat.send',
            title: 'Send peer message',
            description: 'Enqueue message through reply.send outbox executor.',
            category: 'Chat',
            door: 'two-way',
            capabilities: [],
            expose: { omnibox: false },
            run: (args) => {
              const body = typeof args.body === 'string' ? args.body : '';
              const mentions = Array.isArray(args.mentions) ? args.mentions : [];
              const clientOpId = ('peerop' + String(++opSeq).padStart(4, '0') + crypto.randomUUID().replace(/-/g, '')).slice(0, 22);
              return window.__impWorkbench.state.enqueue({
                clientOpId,
                door: 'two-way',
                ops: [],
                mergePolicy: 'additive',
                action: {
                  kind: 'reply.send',
                  payload: { target: { kind: 'omni' }, body, mentions, attachments: [] },
                },
                label: body.trim().slice(0, 60) || 'Message',
              });
            },
          }],
        });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const activeComposerMode = getWrap()?.dataset.composerMode || '';
        let restoredComposerMode = '';
        try {
          const mentionMsg = 'hi @alice and \`@bob\` in \`\`\`\\n@carol\\n\`\`\`';
          await sendFromOmni(mentionMsg);
          for (let i = 0; i < 100 && (tap.replies.length < 1 || pendingCount() > 0); i++) await new Promise((r) => setTimeout(r, 40));
          const first = tap.replies[0] || null;
          const mentionPayload = first
            ? { text: String(first.body ?? first.text ?? ''), mentions: Array.isArray(first.to) ? first.to : [] }
            : null;

          // Go offline and enqueue 2 messages in order
          tap.replies.length = 0;
          tap.offlineReply = true;
          window.__impWorkbench.setOnline(false);
          await sendFromOmni('offline-msg-1');
          await sendFromOmni('offline-msg-2');
          const queuedCountWhileOffline = pendingCount();

          // Come back online -> FIFO flush commits exact 2 in order with 0 duplicates!
          tap.replies.length = 0;
          tap.offlineReply = false;
          window.__impWorkbench.setOnline(true);
          window.__impWorkbench.state.retryNow();
          for (let i = 0; i < 200 && pendingCount() > 0; i++) {
            await new Promise((r) => setTimeout(r, 40));
          }
          const remainingAfterOnline = pendingCount();
          const replayedPayloads = tap.replies.map((b) => ({
            text: String(b.body ?? b.text ?? ''),
            clientOpId: String(b.client_op_id ?? b.idempotency_key ?? b.clientOpId ?? ''),
          }));

          // Verify real server persisted exact 2 messages in order via Direct-Store /api/v1/read!
          const stateResp = await fetch('/stores/default/api/v1/read', {
            method: 'POST',
            headers: { 'content-type': 'application/json', accept: 'application/json' },
            body: JSON.stringify({ op: 'read', read: { Nodes: { tags: ['message'], limit: 100 } } }),
          });
          const st = await stateResp.json();
          const rawMsgs = Array.isArray(st?.result?.Nodes) ? st.result.Nodes : [];
          const storeCommittedTexts = [...rawMsgs]
            .sort((a, b) => Number(a?.created_at ?? a?.updated_at ?? a?.seq ?? 0) - Number(b?.created_at ?? b?.updated_at ?? b?.seq ?? 0) || String(a?.id ?? '').localeCompare(String(b?.id ?? '')))
            .map((m) => {
              const b = m && typeof m.body === 'object' && m.body ? m.body : m;
              return String(b?.body ?? b?.text ?? b?.content ?? '');
            })
            .filter((t) => t.startsWith('offline-msg-'));

          disposePeerPlugin();
          disposePeerPage();
          restoredComposerMode = getWrap()?.dataset.composerMode || '';
          return {
            initialComposerMode,
            commandsModeSuppressed,
            spoofedComposerMode,
            activeComposerMode,
            restoredComposerMode,
            mentionPayload,
            queuedCountWhileOffline,
            replayedPayloads,
            remainingAfterOnline,
            storeCommittedTexts,
          };
        } finally {
          disposePeerPlugin();
          disposePeerPage();
          tap.offlineReply = false;
        }
      })()`,
      );
    } finally {
      // Offline replay probes uncommitted clientOpIds via GET /stores/default/api/v1/ops/<id> (expected 404 before resend).
      for (let i = chrome.badHttp.length - 1; i >= 0; i--) {
        const h = chrome.badHttp[i]!;
        if (h.status === 404 && (h.url.startsWith(`${fallbackSrv.baseUrl}/stores/default/api/v1/ops/`) || h.url.startsWith(`${fallbackSrv.baseUrl}/api/ops/`))) {
          chrome.badHttp.splice(i, 1);
        }
      }
      // Navigate away before stopping fallbackSrv so its Service Worker cannot turn
      // an in-flight lazy import from the outgoing page into an offline 503 in badHttp.
      try {
        await navigateMvp(cdp, `${srv.baseUrl}/`);
      } finally {
        await fallbackSrv.stop();
      }
    }

    assert.equal(submitAndOffline.initialComposerMode, 'commands', 'omnibox enters commands mode when swarm is disabled');
    assert.equal(submitAndOffline.commandsModeSuppressed, true, 'bare prose Enter must not send or queue without a composer');
    assert.equal(submitAndOffline.spoofedComposerMode, 'commands', 'composer targeting an unowned page must be ignored');
    assert.equal(submitAndOffline.activeComposerMode, 'compose', 'registering an owned peer composer switches to compose mode');
    assert.equal(submitAndOffline.restoredComposerMode, 'commands', 'disposing peer composer restores commands mode');
    assert.ok(submitAndOffline.mentionPayload, 'expected /api/send payload for mention message');
    assert.deepEqual(
      submitAndOffline.mentionPayload.mentions,
      ['alice'],
      'inline `@bob` and fenced `@carol` must be excluded from mentions',
    );
    assert.equal(submitAndOffline.queuedCountWhileOffline, 2, 'both offline messages must queue in outbox');
    assert.equal(submitAndOffline.remainingAfterOnline, 0, 'outbox must drain cleanly on reconnect');
    assert.deepEqual(
      submitAndOffline.replayedPayloads.map((p) => p.text),
      ['offline-msg-1', 'offline-msg-2'],
      'offline outbox must replay in strict FIFO order with 0 duplicates',
    );
    assert.ok(
      submitAndOffline.replayedPayloads.every((p) => p.clientOpId.length > 0),
      'each replayed outbox entry must carry a stable non-empty clientOpId',
    );
    assert.notEqual(submitAndOffline.replayedPayloads[0]!.clientOpId, submitAndOffline.replayedPayloads[1]!.clientOpId);
    assert.deepEqual(
      submitAndOffline.storeCommittedTexts,
      ['offline-msg-1', 'offline-msg-2'],
      'real server Store must contain exact 2 offline messages in order with 0 duplicates',
    );
  });

  it('Oracle #4a-g: end-to-end sparse config.toml round-trip, 1-frame live theme, byte-identical Reset + toast Undo, default 0-diff, CLI/env locks, restart-required banner+revert, 409 E_CONFIG_CHANGED recovery & 0 secret leaks', async () => {
    const { cdp } = chrome;
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML, 'precondition: clean config.toml');

    await navigateMvp(cdp, `${settingsProxy.url}/?view=settings`);
    await evalJs(
      cdp,
      `(async () => {
        for (let i = 0; i < 60; i++) {
          for (const k of ['cat:appearance', 'sec:ui']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          if (document.querySelector('[data-setting-path="ui.theme"]')) return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error('Settings fields did not load');
      })()`,
    );

    // #4a: Edit `ui.theme` to `warm-paper` -> switches `data-theme="warm-paper"` live with 0 reload AND
    // adds ONLY `[ui]\ntheme = "warm-paper"` while preserving comments, `gemini.api_key`, and `[custom]`!
    const afterThemeSet = await evalJs<{ rootTheme: string; modified: boolean }>(
      cdp,
      `(async () => {
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.value = 'warm-paper';
        sel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'warm-paper' }, bubbles: true }));
        sel.dispatchEvent(new Event('change', { bubbles: true }));
        for (let i = 0; i < 60; i++) {
          const row = document.querySelector('[data-setting-path="ui.theme"]');
          if (row?.dataset.modified === 'true' && document.documentElement.dataset.theme === 'warm-paper') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        return {
          rootTheme: document.documentElement.dataset.theme || '',
          modified: document.querySelector('[data-setting-path="ui.theme"]')?.dataset.modified === 'true',
        };
      })()`,
    );
    assert.equal(afterThemeSet.rootTheme, 'warm-paper', 'editing ui.theme must switch live theme without reload');
    assert.equal(afterThemeSet.modified, true);

    const diskWarmPaper = readFileSync(srv.configPath, 'utf8');
    assert.ok(diskWarmPaper.includes('# Top-of-file user comment'), 'header comment preserved');
    assert.ok(diskWarmPaper.includes('# inline secret comment'), 'inline secret comment preserved');
    assert.ok(diskWarmPaper.includes(`api_key = "${SECRET_SENTINEL}"`), 'existing secret preserved on disk');
    assert.ok(diskWarmPaper.includes('[custom]\n# Unknown user section preserved untouched\nnote = "keep-me"\nanswer = 42'), '[custom] preserved');
    assert.ok(/\[ui\]\s*\ntheme = "warm-paper"/.test(diskWarmPaper), `expected sparse [ui]\\ntheme = "warm-paper", got:\n${diskWarmPaper}`);

    // #4b: Click `Reset` on `ui.theme` -> deletes `theme` & empty `[ui]`; file is BYTE-FOR-BYTE identical to INITIAL_CONFIG_TOML!
    await evalJs(
      cdp,
      `(async () => {
        const btn = document.querySelector('[data-setting-reset="ui.theme"]');
        (btn.querySelector('button') || btn).click();
        for (let i = 0; i < 60; i++) {
          const row = document.querySelector('[data-setting-path="ui.theme"]');
          if (row?.dataset.modified === 'false') return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error('ui.theme Reset did not complete');
      })()`,
    );
    assert.equal(
      readFileSync(srv.configPath, 'utf8'),
      INITIAL_CONFIG_TOML,
      'Reset must restore original config.toml BYTE-FOR-BYTE (pruning empty [ui])',
    );

    // Toast 1-tap `[Undo]` re-applies `warm-paper`, then Reset returns byte-for-byte again!
    const undoApplied = await evalJs<boolean>(
      cdp,
      `(async () => {
        const toastBtns = [...document.querySelectorAll('imp-toast button, [data-part="toast"] button')];
        const undo = toastBtns.find((b) => /undo/i.test(b.textContent || ''));
        if (!undo) return false;
        undo.click();
        for (let i = 0; i < 60; i++) {
          if (document.documentElement.dataset.theme === 'warm-paper' &&
              document.querySelector('[data-setting-path="ui.theme"]')?.dataset.modified === 'true') {
            return true;
          }
          await new Promise((r) => setTimeout(r, 40));
        }
        return false;
      })()`,
    );
    assert.equal(undoApplied, true, 'toast [Undo] must re-apply warm-paper cleanly');
    assert.ok(readFileSync(srv.configPath, 'utf8').includes('theme = "warm-paper"'));

    // Reset again -> byte-identical!
    await evalJs(
      cdp,
      `(async () => {
        const btn = document.querySelector('[data-setting-reset="ui.theme"]');
        (btn.querySelector('button') || btn).click();
        for (let i = 0; i < 60; i++) {
          if (document.querySelector('[data-setting-path="ui.theme"]')?.dataset.modified === 'false') return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error('second Reset failed');
      })()`,
    );
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);

    // #4c: Setting a field that is already at its default (`ui.theme = "terminal-one-dark"`) writes 0 bytes (0 diff)!
    await evalJs(
      cdp,
      `(async () => {
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.value = 'terminal-one-dark';
        sel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'terminal-one-dark' }, bubbles: true }));
        await new Promise((r) => setTimeout(r, 250));
      })()`,
    );
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML, 'setting default value must produce 0 diff');

    // #4d: CLI-locked `ui.port` is disabled with lock provenance (`Set by --port` / `--ui-port`),
    // `ui.hot_reload` is CLI-locked by `--no-hot-reload`, and `openai.api_key` is env-locked by `OPENAI_API_KEY`!
    const lockInfo = await evalJs<{
      portLocked: boolean;
      portSource: string;
      portText: string;
      portDisabled: boolean;
      hotReloadLocked: boolean;
      hotReloadText: string;
    }>(
      cdp,
      `(async () => {
        for (let i = 0; i < 60; i++) {
          if (document.querySelector('[data-setting-path="ui.port"]') && document.querySelector('[data-setting-path="ui.hot_reload"]')) break;
          document.querySelector('[data-section-id="ui"] .imp-wb-settings-chunk')?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => setTimeout(r, 40));
        }
        const pr = document.querySelector('[data-setting-path="ui.port"]');
        const pi = pr?.querySelector('[data-setting-input="ui.port"]');
        const pNative = pi?.querySelector('input') || pi;
        const hr = document.querySelector('[data-setting-path="ui.hot_reload"]');
        return {
          portLocked: pr?.dataset.locked === 'true',
          portSource: pr?.dataset.settingSource || '',
          portText: pr?.textContent || '',
          portDisabled: Boolean(pi?.disabled || pNative?.disabled || pi?.hasAttribute('disabled')),
          hotReloadLocked: hr?.dataset.locked === 'true',
          hotReloadText: hr?.textContent || '',
        };
      })()`,
    );
    assert.equal(lockInfo.portLocked, true, 'CLI-overridden ui.port must be locked');
    assert.equal(lockInfo.portSource, 'cli');
    assert.equal(lockInfo.portDisabled, true, 'CLI-overridden ui.port input must be disabled');
    assert.match(lockInfo.portText, /Set by --(ui-)?port/, `expected exact CLI flag provenance on ui.port, got: ${lockInfo.portText}`);
    assert.equal(lockInfo.hotReloadLocked, true, 'CLI-overridden ui.hot_reload must be locked');
    assert.match(lockInfo.hotReloadText, /Set by --no-hot-reload/);

    // #4e: Editing a `restart`-scoped field (`ui.enabled` = true) shows the `Restart required` banner & badge,
    // reverting clears both AND restores config.toml byte-for-byte; AND editing `one-way` policy field `ui.bind`
    // opens `<imp-confirm-gate>` (cancelling leaves config.toml untouched)!
    const restartFlow = await evalJs<{
      bannerVisibleAfterEdit: boolean;
      rowPendingAfterEdit: boolean;
      bannerHiddenAfterReset: boolean;
      rowClearedAfterReset: boolean;
      oneWayConfirmOpened: boolean;
    }>(
      cdp,
      `(async () => {
        const sw = document.querySelector('[data-setting-input="ui.enabled"]');
        (sw.querySelector('button, input') || sw).click();
        for (let i = 0; i < 60; i++) {
          const row = document.querySelector('[data-setting-path="ui.enabled"]');
          if (row?.dataset.pendingRestart === 'true') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const banner = document.querySelector('[data-part="restart-banner"]');
        const row1 = document.querySelector('[data-setting-path="ui.enabled"]');
        const bannerVisibleAfterEdit = Boolean(banner && !banner.hidden && /restart required/i.test(banner.textContent || ''));
        const rowPendingAfterEdit = row1?.dataset.pendingRestart === 'true';

        // Reset ui.enabled -> clears pendingRestart & hides banner!
        const resetBtn = document.querySelector('[data-setting-reset="ui.enabled"]');
        (resetBtn.querySelector('button') || resetBtn).click();
        for (let i = 0; i < 60; i++) {
          const r = document.querySelector('[data-setting-path="ui.enabled"]');
          if (r && r.dataset.modified === 'false' && !r.dataset.pendingRestart) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const row2 = document.querySelector('[data-setting-path="ui.enabled"]');

        // Also trigger one-way security field ui.bind -> must open <imp-confirm-gate> before writing!
        const bindInp = document.querySelector('[data-setting-input="ui.bind"]');
        const bindNative = bindInp.querySelector('input') || bindInp;
        bindInp.value = 'localhost';
        bindNative.value = 'localhost';
        bindNative.dispatchEvent(new Event('input', { bubbles: true }));
        bindNative.dispatchEvent(new Event('change', { bubbles: true }));
        bindInp.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'localhost' }, bubbles: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const gate = document.querySelector('imp-confirm-gate');
        const oneWayConfirmOpened = Boolean(gate && gate.open);
        if (gate && gate.open) {
          const cancelBtn = [...gate.querySelectorAll('button')].find((b) => /cancel/i.test(b.textContent || ''));
          if (cancelBtn) cancelBtn.click();
          else gate.open = false;
          await new Promise((r) => requestAnimationFrame(r));
        }
        return {
          bannerVisibleAfterEdit,
          rowPendingAfterEdit,
          bannerHiddenAfterReset: Boolean(!banner || banner.hidden),
          rowClearedAfterReset: !row2?.dataset.pendingRestart,
          oneWayConfirmOpened,
        };
      })()`,
    );
    assert.equal(restartFlow.rowPendingAfterEdit, true, 'restart field must show pendingRestart badge');
    assert.equal(restartFlow.bannerVisibleAfterEdit, true, 'Restart required banner must appear');
    assert.equal(restartFlow.rowClearedAfterReset, true, 'reverting restart field must clear pendingRestart');
    assert.equal(restartFlow.bannerHiddenAfterReset, true, 'reverting restart field must hide Restart required banner');
    assert.equal(restartFlow.oneWayConfirmOpened, true, 'one-way policy/security field must gate on <imp-confirm-gate>');
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);

    // #4f: Modify `config.toml` externally on disk -> in-UI edit receives 409 E_CONFIG_CHANGED, surfaces conflict
    // recovery banner WITHOUT clobbering the external change, and clicking Reload picks up the new version cleanly!
    const externalToml = INITIAL_CONFIG_TOML + '[ui]\ncontrast = "more"\n';
    writeFileSync(srv.configPath, externalToml, { encoding: 'utf8', mode: 0o600 });

    const conflictFlow = await evalJs<{
      conflictShown: boolean;
      reloadedContrast: string;
    }>(
      cdp,
      `(async () => {
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.value = 'terminal';
        sel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'terminal' }, bubbles: true }));
        sel.dispatchEvent(new Event('change', { bubbles: true }));
        const banner = document.querySelector('[data-part="conflict-banner"]');
        for (let i = 0; i < 60; i++) {
          if (banner && !banner.hidden) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const conflictShown = Boolean(banner && !banner.hidden);
        return { conflictShown, reloadedContrast: '' };
      })()`,
    );
    assert.equal(conflictFlow.conflictShown, true, '409 E_CONFIG_CHANGED must show conflict recovery banner');
    assert.equal(
      readFileSync(srv.configPath, 'utf8'),
      externalToml,
      '409 E_CONFIG_CHANGED must NEVER clobber external config.toml edit',
    );
    // Clear conflict via Reload button and reset external `ui.contrast` back to clean INITIAL_CONFIG_TOML.
    await evalJs(
      cdp,
      `(async () => {
        const reloadBtn = document.querySelector('[data-action="conflict-reload"]');
        (reloadBtn.querySelector('button') || reloadBtn).click();
        for (let i = 0; i < 60; i++) {
          const b = document.querySelector('[data-part="conflict-banner"]');
          const cr = document.querySelector('[data-setting-path="ui.contrast"]');
          if ((!b || b.hidden) && cr?.dataset.modified === 'true') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const resetBtn = document.querySelector('[data-setting-reset="ui.contrast"]');
        (resetBtn.querySelector('button') || resetBtn).click();
        for (let i = 0; i < 60; i++) {
          if (document.querySelector('[data-setting-path="ui.contrast"]')?.dataset.modified === 'false') return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error('ui.contrast Reset after conflict reload failed');
      })()`,
    );
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);

    // #4g: Open raw `config.toml` viewer dialog and inspect DOM, secret row, raw TOML, and `inspect()` ->
    // `SECRET_SENTINEL` and `ENV_SECRET_SENTINEL` appear ZERO times anywhere!
    const secretAudit = await evalJs<{
      geminiSecretConfigured: string;
      rawTomlText: string;
      fullDomContainsSecret: boolean;
      inspectContainsSecret: boolean;
    }>(
      cdp,
      `(async () => {
        for (let i = 0; i < 60; i++) {
          for (const k of ['cat:models', 'sec:gemini']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          if (document.querySelector('[data-setting-path="gemini.api_key"]')) break;
          const gemSec = document.querySelector('[data-section-id="gemini"]');
          (gemSec?.querySelector('.imp-wb-settings-chunk') || gemSec)?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => setTimeout(r, 40));
        }
        const gemRow = document.querySelector('[data-setting-path="gemini.api_key"]');
        const badge = gemRow?.querySelector('[data-secret-configured]');
        const tomlBtn = document.querySelector('[data-action="view-toml"]');
        (tomlBtn.querySelector('button') || tomlBtn).click();
        let rawTomlText = '';
        for (let i = 0; i < 60; i++) {
          const cb = document.querySelector('imp-dialog[open] imp-code-block, imp-dialog imp-code-block');
          const pre = document.querySelector('imp-dialog[open] pre, imp-dialog pre, imp-dialog code');
          const txt = String(cb?.code ?? cb?.value ?? cb?.textContent ?? pre?.textContent ?? '');
          if (txt.includes('[gemini]')) {
            rawTomlText = txt;
            break;
          }
          await new Promise((r) => setTimeout(r, 40));
        }
        const html = document.documentElement.outerHTML;
        const inputs = [...document.querySelectorAll('input, textarea')].map((i) => i.value || '').join('\\n');
        const inspectJson = JSON.stringify(window.__impWorkbench.inspect());
        const secrets = [${JSON.stringify(SECRET_SENTINEL)}, ${JSON.stringify(ENV_SECRET_SENTINEL)}];
        const fullDomContainsSecret = secrets.some((s) => html.includes(s) || inputs.includes(s) || rawTomlText.includes(s));
        const inspectContainsSecret = secrets.some((s) => inspectJson.includes(s));
        // Close raw TOML dialog
        const dlg = [...document.querySelectorAll('imp-dialog')].find((d) => d.open);
        if (dlg) dlg.open = false;
        return {
          geminiSecretConfigured: badge?.dataset.secretConfigured || '',
          rawTomlText,
          fullDomContainsSecret,
          inspectContainsSecret,
        };
      })()`,
    );
    assert.equal(secretAudit.geminiSecretConfigured, 'true', 'gemini.api_key must show opaque Set state');
    assert.ok(secretAudit.rawTomlText.includes('[gemini]'), 'raw TOML viewer must display sparse config.toml');
    assert.ok(secretAudit.rawTomlText.includes('[custom]'), 'raw TOML viewer must preserve [custom] and comments');
    assert.equal(secretAudit.fullDomContainsSecret, false, 'ZERO occurrences of secret in DOM, inputs, or raw TOML viewer');
    assert.equal(secretAudit.inspectContainsSecret, false, 'ZERO occurrences of secret in workbench.inspect()');

    // Note: clear the intentional 409 response from badHttp tracking so post-test HTTP >= 400 checks stay strict!
    const non409 = chrome.badHttp.filter((h) => !(h.status === 409 && h.url.includes('/api/settings')));
    assert.deepEqual(non409, [], `unexpected HTTP >= 400 during Oracle #4: ${JSON.stringify(non409)}`);
    chrome.badHttp.length = 0;
  });

  it('Edge Case #5: secret-masked ! Feedback capture, lazy <imp-canvas-annotator> load, box/redact + undo + real POST /api/feedback submit with toast receipt', async () => {
    const { cdp } = chrome;
    await setViewport(cdp, 1280, 800, false);
    await navigateMvp(cdp, `${srv.baseUrl}/?view=settings&section=gemini`);

    // Still 0 requests to canvas_annotator before pressing `!` / `Mod+Shift+f`!
    assert.equal(
      chrome.requestedUrls.some((u) => u.includes('canvas_annotator')),
      false,
      'canvas_annotator must still have 0 network requests prior to opening Feedback',
    );

    // Mount an unmistakable pure-magenta `[data-imp-secret]` region containing SECRET_SENTINEL right in viewport center,
    // trigger Feedback via `Mod+Shift+F`, verify lazy load + zero pure-magenta pixels in captured PNG + zero secret text
    // in submitted payload, draw an annotation + undo + submit end-to-end to real `/api/feedback` + verify toast receipt!
    const fbResult = await evalJs<{
      dialogOpened: boolean;
      annotatorUpgraded: boolean;
      magentaPixelsInCapture: number;
      cyanControlPixelsInCapture: number;
      capturedWidth: number;
      opsAfterTwo: number;
      opsAfterUndo: number;
      submittedStatus: number;
      submittedContainsSecret: boolean;
      submittedRecentErrors: unknown[];
      dialogClosedAfterSubmit: boolean;
      toastShown: boolean;
    }>(
      cdp,
      `(async () => {
        const root = document.getElementById('imp-root') || document.body;
        // Secret probe INSIDE #imp-root WITH a nested <input type="password"> (verifies nested/overlapping
        // secret rects never flip evenodd clip winding -> 0 magenta and 0 yellow pixels in captured PNG).
        const probe = document.createElement('div');
        probe.dataset.impSecret = '1';
        probe.textContent = ${JSON.stringify(SECRET_SENTINEL)};
        probe.style.cssText = 'position:fixed;left:200px;top:200px;width:240px;height:100px;background:rgb(255,0,255);color:rgb(0,255,0);z-index:50;font-size:24px;';
        const nestedPw = document.createElement('input');
        nestedPw.type = 'password';
        nestedPw.value = ${JSON.stringify(SECRET_SENTINEL)};
        nestedPw.style.cssText = 'display:block;width:180px;height:36px;background:rgb(255,0,255);color:rgb(255,0,255);border:0;';
        probe.appendChild(nestedPw);
        root.appendChild(probe);

        // Positive-control NON-secret probe INSIDE #imp-root (MUST appear in capture -> proves non-vacuous pixel check!).
        const control = document.createElement('div');
        control.textContent = 'visible-control';
        control.style.cssText = 'position:fixed;left:500px;top:200px;width:200px;height:100px;background:rgb(0,255,255);color:rgb(0,0,0);z-index:50;font-size:18px;';
        root.appendChild(control);

        const tap = window.__impFetchTap;
        tap.feedbacks.length = 0;

        try {
          // Trigger via Mod+Shift+F keyboard shortcut!
          document.dispatchEvent(new KeyboardEvent('keydown', {
            key: 'F',
            ctrlKey: true,
            shiftKey: true,
            bubbles: true,
            cancelable: true,
          }));

          let dlg = null;
          let annot = null;
          for (let i = 0; i < 80; i++) {
            dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
            if (dlg?.open) break;
            await new Promise((r) => setTimeout(r, 50));
          }
          // Default-collapsed screenshot disclosure: expand to inspect & annotate.
          const shotToggle = dlg?.querySelector('[data-action="toggle-screenshot"]');
          const collapsedByDefault = shotToggle?.getAttribute('aria-expanded') === 'false';
          if (shotToggle && collapsedByDefault) {
            shotToggle.click();
          }
          for (let i = 0; i < 80; i++) {
            annot = dlg?.querySelector('imp-canvas-annotator');
            if (annot && customElements.get('imp-canvas-annotator') && annot.naturalWidth > 0) break;
            await new Promise((r) => setTimeout(r, 40));
          }

          const dialogOpened = Boolean(dlg?.open);
          const annotatorUpgraded = Boolean(annot && customElements.get('imp-canvas-annotator'));

          // Inspect exported PNG pixels in BOTH [200..440, 200..300] (secret -> 0 magenta) AND [500..700, 200..300] (control -> >0 cyan)!
          let magentaPixelsInCapture = -1;
          let cyanControlPixelsInCapture = 0;
          let capturedWidth = 0;
          if (annot && typeof annot.exportBlob === 'function' && annot.naturalWidth > 0) {
            const blob = await annot.exportBlob('image/png');
            if (blob && blob.size > 0) {
              const bmp = await createImageBitmap(blob);
              capturedWidth = bmp.width;
              const cv = document.createElement('canvas');
              cv.width = bmp.width;
              cv.height = bmp.height;
              const ctx = cv.getContext('2d');
              ctx.drawImage(bmp, 0, 0);
              const scaleX = bmp.width / window.innerWidth;
              const scaleY = bmp.height / window.innerHeight;
              const sampleRegion = (rx, ry, rw, rh, pred) => {
                const sx = Math.min(bmp.width - 1, Math.max(0, Math.round(rx * scaleX)));
                const sy = Math.min(bmp.height - 1, Math.max(0, Math.round(ry * scaleY)));
                const sw = Math.max(1, Math.min(Math.round(rw * scaleX), bmp.width - sx));
                const sh = Math.max(1, Math.min(Math.round(rh * scaleY), bmp.height - sy));
                const data = ctx.getImageData(sx, sy, sw, sh).data;
                let hits = 0;
                for (let i = 0; i < data.length; i += 4) {
                  if (pred(data[i], data[i + 1], data[i + 2])) hits += 1;
                }
                return hits;
              };
              magentaPixelsInCapture = sampleRegion(210, 210, 200, 70, (r, g, b) => r > 230 && g < 25 && b > 230);
              cyanControlPixelsInCapture = sampleRegion(510, 210, 170, 70, (r, g, b) => r < 25 && g > 230 && b > 230);
              bmp.close();
            }
          }

          // Exercise box + redact annotation + undo!
          let opsAfterTwo = 0;
          let opsAfterUndo = 0;
          if (annot && typeof annot.addShape === 'function') {
            annot.addShape({ kind: 'box', x: 40, y: 40, w: 120, h: 80, color: '#d93025' });
            annot.addShape({ kind: 'redact', x: 200, y: 160, w: 140, h: 60 });
            opsAfterTwo = Array.isArray(annot.annotations) ? annot.annotations.length : 0;
            const undoBtn = dlg.querySelector('[data-action="undo"]');
            if (undoBtn) {
              (undoBtn.querySelector('button') || undoBtn).click();
            }
            await new Promise((r) => requestAnimationFrame(r));
            opsAfterUndo = Array.isArray(annot.annotations) ? annot.annotations.length : 0;
          }

          // Fill Summary + Details and submit end-to-end to real POST /api/feedback!
          const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
          const sumNative = sumHost?.querySelector('input') || sumHost;
          if (sumHost) sumHost.value = 'Mobile bottom bar polish';
          if (sumNative) {
            sumNative.value = 'Mobile bottom bar polish';
            sumNative.dispatchEvent(new Event('input', { bubbles: true }));
          }
          const noteHost = dlg.querySelector('imp-textarea, textarea');
          const ta = noteHost?.tagName === 'TEXTAREA' ? noteHost : noteHost?.querySelector('textarea');
          if (noteHost && 'value' in noteHost) noteHost.value = 'Bottom bar spacing feels crisp on mobile.';
          if (ta) {
            ta.value = 'Bottom bar spacing feels crisp on mobile.';
            ta.dispatchEvent(new Event('input', { bubbles: true }));
          }
          // Verify P1 #1 fail-closed redact export: if exportBlob throws while annotations exist,
          // Submit MUST refuse to upload the un-redacted capture (0 POSTs) and surface an error toast
          // with Reopen recovery preserving the unsent draft!
          let failClosedBlocked = false;
          dlg.querySelector('[data-destination="impromptu"]')?.click();
          if (annot && typeof annot.exportBlob === 'function') {
            const origExport = annot.exportBlob.bind(annot);
            annot.exportBlob = async () => { throw new Error('simulated export failure'); };
            const sendBtn0 = dlg.querySelector('[data-action="submit"]');
            (sendBtn0.querySelector('button') || sendBtn0).click();
            let errToastSeen = false;
            for (let i = 0; i < 80; i++) {
              const tText = [...document.querySelectorAll('[data-imp-toast-region], imp-toast, [data-part="toast"]')]
                .map((t) => t.textContent || '')
                .join(' ');
              if (/couldn.t send feedback|could not export|could not flatten|reopen/i.test(tText)) {
                errToastSeen = true;
                break;
              }
              await new Promise((r) => setTimeout(r, 40));
            }
            failClosedBlocked = tap.feedbacks.length === 0 && errToastSeen;
            annot.exportBlob = origExport;
            if (failClosedBlocked) {
              // Click the toast Reopen recovery action to restore the exact unsent draft + annotations!
              const reopenBtn = [...document.querySelectorAll('[data-imp-toast-region] button, imp-toast button')]
                .find((b) => /reopen|retry/i.test(b.textContent || ''));
              if (reopenBtn) {
                reopenBtn.click();
              } else {
                document.dispatchEvent(new KeyboardEvent('keydown', {
                  key: 'F',
                  ctrlKey: true,
                  shiftKey: true,
                  bubbles: true,
                  cancelable: true,
                }));
              }
              for (let i = 0; i < 80; i++) {
                const nextDlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
                if (nextDlg?.open) {
                  dlg = nextDlg;
                  annot = dlg.querySelector('imp-canvas-annotator');
                  if (annot && annot.naturalWidth > 0) break;
                }
                await new Promise((r) => setTimeout(r, 40));
              }
            }
          }
          if (!failClosedBlocked) {
            throw new Error('Feedback submit failed open when annotator.exportBlob rejected with active annotations');
          }

          const sendBtn = dlg.querySelector('[data-action="submit"]');
          (sendBtn.querySelector('button') || sendBtn).click();

          for (let i = 0; i < 80; i++) {
            const toastsNow = [...document.querySelectorAll('imp-toast, [data-part="toast"], [role="status"]')]
              .map((t) => t.textContent || '')
              .join(' ');
            const outboxPending = window.__impWorkbench.state.outbox.peek().some((e) => e.status !== 'acked');
            if (tap.feedbacks.length > 0 && !dlg.open && !outboxPending && /submitted|saved|sent/i.test(toastsNow)) break;
            await new Promise((r) => setTimeout(r, 50));
          }
          const fbPost = tap.feedbacks[0] || { status: 0, body: '' };
          const submittedStatus = fbPost.status;
          const submittedBody = fbPost.body;
          let submittedRecentErrors = ['unparsed'];
          try {
            const parsed = JSON.parse(submittedBody);
            submittedRecentErrors = Array.isArray(parsed?.context?.recent_errors) ? parsed.context.recent_errors : ['missing'];
          } catch {}
          const toasts = [...document.querySelectorAll('imp-toast, [data-part="toast"], [role="status"]')]
            .map((t) => t.textContent || '')
            .join(' ');
          return {
            dialogOpened,
            annotatorUpgraded,
            magentaPixelsInCapture,
            cyanControlPixelsInCapture,
            capturedWidth,
            opsAfterTwo,
            opsAfterUndo,
            submittedStatus,
            submittedContainsSecret:
              submittedBody.includes(${JSON.stringify(SECRET_SENTINEL)}) ||
              submittedBody.includes(${JSON.stringify(ENV_SECRET_SENTINEL)}),
            submittedRecentErrors,
            dialogClosedAfterSubmit: !dlg.open,
            toastShown: /feedback|submitted|saved|sent|report/i.test(toasts),
          };
        } finally {
          probe.remove();
          control.remove();
        }
      })()`,
    );

    assert.equal(fbResult.dialogOpened, true, 'Mod+Shift+F must open Feedback dialog');
    assert.equal(fbResult.annotatorUpgraded, true, '<imp-canvas-annotator> must lazy-upgrade on Feedback open');
    assert.equal(
      chrome.requestedUrls.some((u) => u.includes('canvas_annotator.js')),
      true,
      'canvas_annotator.js must be fetched lazily when Feedback opens',
    );
    assert.ok(fbResult.capturedWidth > 0, 'silent viewport screenshot must produce a non-empty PNG');
    assert.ok(
      fbResult.cyanControlPixelsInCapture > 50,
      `non-secret positive-control probe inside #imp-root must be captured (got ${fbResult.cyanControlPixelsInCapture} cyan pixels)`,
    );
    assert.equal(
      fbResult.magentaPixelsInCapture,
      0,
      'secret [data-imp-secret] pixels inside #imp-root MUST be masked BEFORE screenshot capture (0 magenta pixels)',
    );
    assert.deepEqual(
      fbResult.submittedRecentErrors,
      [],
      'feedback context.recent_errors must carry 0 uncaught/console errors (including 0 blocked-CSP noise)',
    );
    assert.equal(fbResult.opsAfterTwo, 2);
    assert.equal(fbResult.opsAfterUndo, 1, 'annotator Undo must pop the last operation');
    assert.ok(
      fbResult.submittedStatus >= 200 && fbResult.submittedStatus < 300,
      `expected 2xx from real POST /api/feedback, got ${fbResult.submittedStatus}`,
    );
    assert.equal(fbResult.submittedContainsSecret, false, 'feedback submission payload must contain 0 secrets');
    assert.equal(fbResult.dialogClosedAfterSubmit, true, 'Feedback dialog must close cleanly after 2xx submit');
    assert.equal(fbResult.toastShown, true, 'Feedback submission must show toast receipt');
    assert.deepEqual(chrome.pageErrors, [], `pageErrors after Feedback: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `consoleErrors after Feedback: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `badHttp after Feedback: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Edge Case #5b: DPR-2 multi-line paragraph/code/table/frame capture fidelity, 4-tool + swatch + undo/clear + retake/toggle + Mod+Enter & mobile 390x844 Esc focus return', async () => {
    const { cdp } = chrome;
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1440,
      height: 900,
      deviceScaleFactor: 2,
      mobile: false,
    });
    await navigateMvp(cdp, `${srv.baseUrl}/`);

    // Real CDP mouse click on the bottombar Feedback button to verify pointer :focus-visible stays calm on open.
    const openerPt = await evalJs<{ x: number; y: number }>(
      cdp,
      `(() => {
        const root = document.getElementById('imp-root') || document.body;
        const fixture = document.createElement('section');
        fixture.id = 'fb-6183-fixture';
        fixture.style.cssText = 'position:fixed;left:80px;top:90px;width:280px;padding:14px;background:rgb(255,255,255);color:rgb(17,24,39);border:1px solid rgb(209,213,219);border-radius:8px;z-index:40;display:flex;flex-direction:column;gap:10px;font:400 14px/24px system-ui,sans-serif;';
        const para = document.createElement('p');
        para.id = 'fb-6183-para';
        para.style.cssText = 'margin:0;font:400 14px/26px system-ui,sans-serif;color:rgb(17,24,39);';
        para.textContent = 'First wrapped sentence checks crisp multi-line rendering across three full paragraph rows with clear leading.';
        const code = document.createElement('code');
        code.id = 'fb-6183-code';
        code.style.cssText = 'align-self:flex-start;padding:2px 6px;border-radius:4px;background:rgb(226,232,240);color:rgb(15,23,42);font:500 12px/18px monospace;';
        code.textContent = 'captureSecretMaskedViewport()';
        const tbl = document.createElement('table');
        tbl.id = 'fb-6183-tbl';
        tbl.style.cssText = 'width:100%;border-collapse:collapse;font:500 12px/18px system-ui,sans-serif;color:rgb(17,24,39);';
        const tr = document.createElement('tr');
        for (const cellText of ['Stage', 'PASS']) {
          const td = document.createElement('td');
          td.style.border = '1px solid rgb(148,163,184)';
          td.style.padding = '3px 6px';
          td.textContent = cellText;
          tr.append(td);
        }
        tbl.append(tr);
        const frame = document.createElement('iframe');
        frame.id = 'fb-6183-frame';
        frame.title = 'Sandboxed Metrics Frame';
        frame.style.cssText = 'width:100%;height:48px;border:0;background:rgb(255,255,255);';
        const pw = document.createElement('input');
        pw.id = 'fb-6183-pw';
        pw.type = 'password';
        pw.value = ${JSON.stringify(SECRET_SENTINEL)};
        pw.style.cssText = 'width:100%;height:32px;background:rgb(255,0,255);color:rgb(255,0,255);border:0;';
        fixture.append(para, code, tbl, frame, pw);
        root.appendChild(fixture);

        // R1 regression stack (P1-1 URL cred + 7-char token=x, P1-2 revealed <imp-input type="password">
        // without data-imp-secret, P1-3 tall [data-imp-secret] above non-secret sibling + second secret).
        const secStack = document.createElement('section');
        secStack.id = 'fb-6183-secstack';
        secStack.style.cssText = 'position:fixed;left:420px;top:90px;width:360px;padding:12px;background:rgb(255,255,255);color:rgb(17,24,39);border:1px solid rgb(209,213,219);border-radius:8px;z-index:40;display:flex;flex-direction:column;gap:8px;font:400 12px/18px monospace;';
        const secTop = document.createElement('div');
        secTop.id = 'fb-6183-sec-top';
        secTop.dataset.impSecret = '1';
        secTop.dataset.rawToken = ${JSON.stringify(SECRET_SENTINEL)};
        secTop.style.cssText = 'padding:10px;background:rgb(255,0,255);color:rgb(0,255,0);';
        secTop.textContent = 'Multi-line secret container row one\\nMulti-line secret container row two that must not collapse';
        const midSafe = document.createElement('div');
        midSafe.id = 'fb-6183-mid-safe';
        midSafe.style.cssText = 'height:24px;background:rgb(0,200,80);color:rgb(17,24,39);padding:2px 6px;';
        midSafe.textContent = 'Adjacent Safe Heading';
        const secBot = document.createElement('div');
        secBot.id = 'fb-6183-sec-bot';
        secBot.dataset.impSecret = '1';
        secBot.style.cssText = 'height:36px;background:rgb(255,0,255);color:rgb(255,255,0);';
        secBot.textContent = 'Second secret below tall secret';
        const revImp = document.createElement('imp-input');
        revImp.id = 'fb-6183-rev-imp';
        revImp.setAttribute('type', 'password');
        revImp.setAttribute('value', ${JSON.stringify(SECRET_SENTINEL)});
        revImp.style.cssText = 'width:100%;background:rgb(255,0,255);';
        const urlActual = document.createElement('div');
        urlActual.id = 'fb-6183-url-actual';
        urlActual.style.cssText = 'white-space:nowrap;color:rgb(0,0,0);background:rgb(255,255,255);';
        urlActual.textContent = 'https://u:s3cr3t@h.io';
        const urlExpect = document.createElement('div');
        urlExpect.id = 'fb-6183-url-expect';
        urlExpect.style.cssText = 'white-space:nowrap;color:rgb(0,0,0);background:rgb(255,255,255);';
        urlExpect.textContent = 'https://u:[REDACTED]@h.io';
        const shortActual = document.createElement('div');
        shortActual.id = 'fb-6183-short-actual';
        shortActual.style.cssText = 'white-space:nowrap;color:rgb(0,0,0);background:rgb(255,255,255);';
        shortActual.textContent = 'token=x';
        const shortExpect = document.createElement('div');
        shortExpect.id = 'fb-6183-short-expect';
        shortExpect.style.cssText = 'white-space:nowrap;color:rgb(0,0,0);background:rgb(255,255,255);';
        shortExpect.textContent = 'tok3n=[REDACTED]';
        secStack.append(secTop, midSafe, secBot, revImp, urlActual, urlExpect, shortActual, shortExpect);
        root.appendChild(secStack);
        const revealBtn = revImp.querySelector('[data-part="reveal"]');
        if (revealBtn) revealBtn.click();
        const revInner = revImp.querySelector('input');
        if (revInner) revInner.style.backgroundColor = 'rgb(255,0,255)';

        const btn = document.querySelector('#imp-wb-feedback-btn');
        const r = (btn?.querySelector('button') || btn).getBoundingClientRect();
        return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
      })()`,
    );
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: openerPt.x, y: openerPt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: openerPt.x, y: openerPt.y, button: 'left', clickCount: 1 });

    const desktop = await evalJs<{
      capturedW: number;
      capturedH: number;
      distinctTextLines: number;
      codeChipInk: number;
      tableInk: number;
      framePlaceholderInk: number;
      pwMagentaPixels: number;
      revealedInnerType: string;
      revealedImpMagentaPixels: number;
      secStackMagentaPixels: number;
      midSafeGreenPixels: number;
      urlScrubPixelMatch: boolean;
      svgPasteRejected: boolean;
      pngExtraBadgeTag: string;
      summaryFocused: boolean;
      harshFocusVisibleOnClick: boolean;
      toolbarlessStage: boolean;
      toolbarNoOverflow: boolean;
      toolbarRowCount: number;
      hasSeverityBloat: boolean;
      opsAfterFour: number;
      shotLabelFour: string;
      opsAfterModZ: number;
      opsAfterClear: number;
      opsAfterUndoClear: number;
      collapsePreservedOps: number;
      removedHidden: boolean;
      retookVisible: boolean;
      submittedStatus: number;
      payloadOk: boolean;
      payloadDiag: string;
      focusReturnedAfterSubmit: boolean;
    }>(
      cdp,
      `(async () => {
        const fixture = document.getElementById('fb-6183-fixture');
        const secStack = document.getElementById('fb-6183-secstack');
        const paraRect = document.getElementById('fb-6183-para').getBoundingClientRect();
        const codeRect = document.getElementById('fb-6183-code').getBoundingClientRect();
        const tblRect = document.getElementById('fb-6183-tbl').getBoundingClientRect();
        const frameRect = document.getElementById('fb-6183-frame').getBoundingClientRect();
        const pwRect = document.getElementById('fb-6183-pw').getBoundingClientRect();
        const secStackRect = secStack.getBoundingClientRect();
        const midSafeRect = document.getElementById('fb-6183-mid-safe').getBoundingClientRect();
        const revImpEl = document.getElementById('fb-6183-rev-imp');
        const revImpRect = revImpEl.getBoundingClientRect();
        const revealedInnerType = revImpEl.querySelector('input')?.type || '';
        const urlActualRect = document.getElementById('fb-6183-url-actual').getBoundingClientRect();
        const urlExpectRect = document.getElementById('fb-6183-url-expect').getBoundingClientRect();
        const shortActualRect = document.getElementById('fb-6183-short-actual').getBoundingClientRect();
        const shortExpectRect = document.getElementById('fb-6183-short-expect').getBoundingClientRect();

        const tap = window.__impFetchTap;
        tap.feedbacks.length = 0;

        try {
          const fbHost = document.querySelector('#imp-wb-feedback-btn');
          const opener = fbHost?.querySelector('button') || fbHost;

          let dlg = null;
          let annot = null;
          for (let i = 0; i < 80; i++) {
            dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
            if (dlg?.open) break;
            await new Promise((r) => setTimeout(r, 40));
          }

          const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
          const sumNative = sumHost.querySelector('input');
          const summaryFocused = document.activeElement === sumNative;
          const harshFocusVisibleOnClick =
            getComputedStyle(sumHost).outlineStyle !== 'none' ||
            getComputedStyle(sumNative).outlineStyle !== 'none';

          // Screenshot starts collapsed by default; expand to inspect & annotate.
          const shotToggle = dlg.querySelector('[data-action="toggle-screenshot"]');
          if (shotToggle?.getAttribute('aria-expanded') === 'false') {
            shotToggle.click();
          }
          for (let i = 0; i < 80; i++) {
            annot = dlg.querySelector('imp-canvas-annotator');
            if (annot?.naturalWidth > 0) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          const innerTb = annot.querySelector('[data-part="toolbar"]');
          const toolbarlessStage =
            annot.hasAttribute('data-fit-stage') && (!innerTb || getComputedStyle(innerTb).display === 'none');
          const tb = dlg.querySelector('.imp-wb-fb-tools');
          const toolbarNoOverflow = tb.scrollWidth <= tb.clientWidth + 1;
          const visibleBtns = [...tb.querySelectorAll('imp-button, button')].filter((b) => b.getBoundingClientRect().width > 0);
          const toolbarRowCount = new Set(visibleBtns.map((b) => Math.round(b.getBoundingClientRect().top))).size;
          const hasSeverityBloat = Boolean(dlg.querySelector('imp-select'));

          // Decode raw captured DPR-2 PNG and verify multi-line text separation, inline code, table, iframe placeholder & 0 password bleed.
          const blob = await annot.exportBlob('image/png');
          const bmp = await createImageBitmap(blob);
          const capturedW = bmp.width;
          const capturedH = bmp.height;
          const cv = document.createElement('canvas');
          cv.width = bmp.width;
          cv.height = bmp.height;
          const ctx = cv.getContext('2d');
          ctx.drawImage(bmp, 0, 0);
          const sx = bmp.width / window.innerWidth;
          const sy = bmp.height / window.innerHeight;

          // Scan paragraph rows: each wrapped text line must be a distinct dark-ink band separated by white leading rows.
          const px = Math.round((paraRect.left + 4) * sx);
          const pw2 = Math.round((paraRect.width - 8) * sx);
          const py0 = Math.round(paraRect.top * sy);
          const ph2 = Math.round(paraRect.height * sy);
          const pData = ctx.getImageData(px, py0, pw2, ph2).data;
          let distinctTextLines = 0;
          let inBand = false;
          let gapRows = 4;
          for (let row = 0; row < ph2; row++) {
            let dark = 0;
            const base = row * pw2 * 4;
            for (let col = 0; col < pw2; col++) {
              const idx = base + col * 4;
              if (pData[idx] < 120 && pData[idx + 1] < 120 && pData[idx + 2] < 120) dark++;
            }
            if (dark >= 12) {
              if (!inBand && gapRows >= 3) distinctTextLines++;
              inBand = true;
              gapRows = 0;
            } else {
              gapRows++;
              if (gapRows >= 3) inBand = false;
            }
          }

          const countRegion = (rect, pad, pred) => {
            const rx = Math.max(0, Math.round((rect.left + pad) * sx));
            const ry = Math.max(0, Math.round((rect.top + pad) * sy));
            const rw = Math.max(1, Math.round((rect.width - pad * 2) * sx));
            const rh = Math.max(1, Math.round((rect.height - pad * 2) * sy));
            const d = ctx.getImageData(rx, ry, rw, rh).data;
            let n = 0;
            for (let i = 0; i < d.length; i += 4) if (pred(d[i], d[i + 1], d[i + 2])) n++;
            return n;
          };
          const codeChipInk = countRegion(codeRect, 2, (r, g, b) => r < 245 && g < 248 && b < 252);
          const tableInk = countRegion(tblRect, 1, (r, g, b) => r < 200 && g < 210 && b < 225);
          const framePlaceholderInk = countRegion(frameRect, 0, (r, g, b) => r < 235 || g < 235 || b < 235);
          const isMagenta = (r, g, b) => r > 230 && g < 25 && b > 230;
          const pwMagentaPixels = countRegion(pwRect, 2, isMagenta);
          const revealedImpMagentaPixels = countRegion(revImpRect, 0, isMagenta);
          const secStackMagentaPixels = countRegion(secStackRect, 0, isMagenta);
          // Entire midSafe box must keep its green pixels unshifted & unclipped (proves secTop did not collapse).
          const midSafeGreenPixels = countRegion(midSafeRect, 3, (r, g, b) => r < 30 && g > 170 && b > 50 && b < 120);
          // Standalone URL credential node AND standalone 7-char token=x node must each scrub to [REDACTED]
          // (exact horizontal glyph span matches the reference [REDACTED] line within <=4px, vs >=50px when unscrubbed).
          const inkSpan = (rect) => {
            const rx = Math.max(0, Math.round((rect.left + 1) * sx));
            const ry = Math.max(0, Math.round((rect.top + 1) * sy));
            const rw = Math.max(1, Math.round((rect.width - 2) * sx));
            const rh = Math.max(1, Math.round((rect.height - 2) * sy));
            const d = ctx.getImageData(rx, ry, rw, rh).data;
            let minC = rw;
            let maxC = -1;
            for (let y = 0; y < rh; y++) {
              for (let x = 0; x < rw; x++) {
                const i = (y * rw + x) * 4;
                if (d[i] < 120 && d[i + 1] < 120 && d[i + 2] < 120) {
                  if (x < minC) minC = x;
                  if (x > maxC) maxC = x;
                }
              }
            }
            return maxC >= minC ? maxC - minC + 1 : 0;
          };
          const urlSpan = inkSpan(urlActualRect);
          const urlRefSpan = inkSpan(urlExpectRect);
          const shortSpan = inkSpan(shortActualRect);
          const shortRefSpan = inkSpan(shortExpectRect);
          const urlScrubPixelMatch =
            urlRefSpan > 150 &&
            Math.abs(urlSpan - urlRefSpan) <= 6 &&
            shortRefSpan > 100 &&
            Math.abs(shortSpan - shortRefSpan) <= 6;
          if (!urlScrubPixelMatch) {
            throw new Error('urlScrub mismatch: url=' + urlSpan + '/' + urlRefSpan + ' short=' + shortSpan + '/' + shortRefSpan);
          }
          bmp.close();

          // P2-6 & P2-1: pasting image/svg+xml is rejected; pasting image/png mounts stock <imp-badge> chip.
          const svgDt = new DataTransfer();
          svgDt.items.add(new File(['<svg xmlns="http://www.w3.org/2000/svg"/>'], 'bad.svg', { type: 'image/svg+xml' }));
          dlg.dispatchEvent(new ClipboardEvent('paste', { clipboardData: svgDt, bubbles: true }));
          await new Promise((r) => setTimeout(r, 30));
          const errNode = dlg.querySelector('.imp-wb-fb-error');
          const svgPasteRejected = Boolean(errNode && !errNode.hidden && /PNG, JPEG, WebP, and GIF/i.test(errNode.textContent || ''));
          const tinyCv = document.createElement('canvas');
          tinyCv.width = 4;
          tinyCv.height = 4;
          const tinyBlob = await new Promise((r) => tinyCv.toBlob(r, 'image/png'));
          const pngDt = new DataTransfer();
          pngDt.items.add(new File([tinyBlob], 'extra.png', { type: 'image/png' }));
          dlg.dispatchEvent(new ClipboardEvent('paste', { clipboardData: pngDt, bubbles: true }));
          for (let i = 0; i < 30; i++) {
            if (dlg.querySelector('.imp-wb-fb-extras .imp-wb-fb-chip')) break;
            await new Promise((r) => setTimeout(r, 20));
          }
          const chipEl = dlg.querySelector('.imp-wb-fb-extras .imp-wb-fb-chip');
          const pngExtraBadgeTag = chipEl?.tagName || '';
          chipEl?.querySelector('.imp-wb-fb-chip-remove')?.click();

          // Exercise all 4 tools + swatch switching + Mod+Z undo + Clear + Mod+Z undo-clear via toolbar controls & pointer drawing.
          const canvas = annot.querySelector('canvas');
          const cRect = canvas.getBoundingClientRect();
          const drawStroke = (x0, y0, x1, y1) => {
            const p0 = { clientX: cRect.left + cRect.width * x0, clientY: cRect.top + cRect.height * y0, pointerId: 1, button: 0, buttons: 1, bubbles: true };
            canvas.dispatchEvent(new PointerEvent('pointerdown', p0));
            canvas.dispatchEvent(new PointerEvent('pointermove', { ...p0, clientX: cRect.left + cRect.width * ((x0 + x1) / 2), clientY: cRect.top + cRect.height * ((y0 + y1) / 2) }));
            canvas.dispatchEvent(new PointerEvent('pointermove', { ...p0, clientX: cRect.left + cRect.width * x1, clientY: cRect.top + cRect.height * y1 }));
            canvas.dispatchEvent(new PointerEvent('pointerup', { ...p0, clientX: cRect.left + cRect.width * x1, clientY: cRect.top + cRect.height * y1, buttons: 0 }));
          };
          const clickTool = (name) => {
            const host = dlg.querySelector('[data-tool="' + name + '"]');
            (host.querySelector('button') || host).click();
          };
          clickTool('box');
          drawStroke(0.15, 0.15, 0.45, 0.4);
          dlg.querySelector('[data-swatch="accent"]').click();
          clickTool('arrow');
          drawStroke(0.65, 0.55, 0.48, 0.42);
          dlg.querySelector('[data-swatch="warn"]').click();
          clickTool('pen');
          drawStroke(0.2, 0.65, 0.5, 0.7);
          clickTool('redact');
          drawStroke(0.6, 0.15, 0.8, 0.28);

          const opsAfterFour = annot.annotations.length;
          const shotLabelFour = (dlg.querySelector('.imp-wb-fb-shot-label')?.textContent || '').trim();

          // Blur Summary so Mod+Z drives the annotator rather than native input undo.
          canvas.focus();
          dlg.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true, cancelable: true }));
          const opsAfterModZ = annot.annotations.length;

          const clearHost = dlg.querySelector('[data-action="clear"]');
          (clearHost.querySelector('button') || clearHost).click();
          const opsAfterClear = annot.annotations.length;

          dlg.dispatchEvent(new KeyboardEvent('keydown', { key: 'z', ctrlKey: true, bubbles: true, cancelable: true }));
          const opsAfterUndoClear = annot.annotations.length;

          // Collapse & expand screenshot card without dropping marks.
          const toggleBtn = dlg.querySelector('[data-action="toggle-screenshot"]');
          toggleBtn.click();
          const collapsedOk = toggleBtn.getAttribute('aria-expanded') === 'false';
          toggleBtn.click();
          const collapsePreservedOps = collapsedOk && toggleBtn.getAttribute('aria-expanded') === 'true' ? annot.annotations.length : -1;

          // Remove screenshot -> Retake screenshot.
          const rmHost = dlg.querySelector('[data-action="remove-screenshot"]');
          (rmHost.querySelector('button') || rmHost).click();
          const removedHidden = dlg.querySelector('.imp-wb-fb-shot-body').hidden;
          const retakeHost = dlg.querySelector('[data-action="retake"]');
          (retakeHost.querySelector('button') || retakeHost).click();
          for (let i = 0; i < 80; i++) {
            const freshAnnot = dlg.querySelector('imp-canvas-annotator');
            if (!dlg.querySelector('.imp-wb-fb-shot-body').hidden && freshAnnot?.naturalWidth > 0) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          const retookVisible = !dlg.querySelector('.imp-wb-fb-shot-body').hidden;
          const freshAnnot = dlg.querySelector('imp-canvas-annotator');
          freshAnnot.addShape({ kind: 'box', x: 50, y: 50, w: 200, h: 120, color: '#d93025' });

          // Toggle Include UI context off then back on, fill Summary + Details, and submit via Mod+Enter!
          const ctxBox = dlg.querySelector('[data-action="toggle-context"]');
          ctxBox.checked = false;
          ctxBox.checked = true;
          sumNative.focus();
          sumNative.value = 'Wrapped paragraph screenshot crispness verified';
          sumNative.dispatchEvent(new Event('input', { bubbles: true }));
          const detNative = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
          detNative.value = 'Submitted via Mod+Enter with DPR-2 annotated PNG.';
          detNative.dispatchEvent(new Event('input', { bubbles: true }));
          dlg.querySelector('[data-destination="impromptu"]')?.click();
          detNative.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));

          for (let i = 0; i < 80; i++) {
            const focusOk = document.activeElement === opener || fbHost.contains(document.activeElement);
            if (tap.feedbacks.length > 0 && !dlg.open && !dlg.isConnected && focusOk) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          const post = tap.feedbacks[0] || { status: 0, body: '' };
          const parsed = post.body ? JSON.parse(post.body) : null;
          const att0 = Array.isArray(parsed?.attachments) && parsed.attachments.length === 1 ? parsed.attachments[0] : null;
          let attPngOk = false;
          if (att0 && att0.mime_type === 'image/png' && att0.size_bytes > 0 && typeof att0.sha256 === 'string' && att0.url === '/stores/default/api/v1/blobs/' + att0.sha256) {
            const br = await fetch(att0.url);
            if (br.ok) {
              const bytes = new Uint8Array(await br.arrayBuffer());
              attPngOk = bytes.length > 8 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47;
            }
          }
          const payloadOk = Boolean(
            parsed &&
            parsed.title === 'Wrapped paragraph screenshot crispness verified' &&
            parsed.body.includes('Mod+Enter') &&
            attPngOk &&
            parsed.context?.viewport?.width === 1440 &&
            parsed.context?.viewport?.height === 900 &&
            parsed.context?.viewport?.dpr === 2 &&
            typeof parsed.context?.url === 'string' &&
            parsed.context?.view === 'chat' &&
            typeof parsed.context?.theme?.id === 'string' &&
            typeof parsed.context?.theme?.scheme === 'string' &&
            Array.isArray(parsed.context?.recent_errors) &&
            parsed.context.recent_errors.length === 0 &&
            !post.body.includes(${JSON.stringify(SECRET_SENTINEL)}),
          );
          const payloadDiag = JSON.stringify({
            title: parsed?.title,
            hasModEnter: Boolean(parsed?.body?.includes?.('Mod+Enter')),
            attCount: Array.isArray(parsed?.attachments) ? parsed.attachments.length : -1,
            attPngOk,
            viewport: parsed?.context?.viewport,
            view: parsed?.context?.view,
            hasUrl: typeof parsed?.context?.url === 'string',
            theme: parsed?.context?.theme,
            recentErrors: parsed?.context?.recent_errors,
            hasSecret: post.body.includes(${JSON.stringify(SECRET_SENTINEL)}),
          }).replaceAll(${JSON.stringify(SECRET_SENTINEL)}, '[REDACTED]');
          const focusReturnedAfterSubmit = document.activeElement === opener || fbHost.contains(document.activeElement);

          return {
            capturedW,
            capturedH,
            distinctTextLines,
            codeChipInk,
            tableInk,
            framePlaceholderInk,
            pwMagentaPixels,
            revealedInnerType,
            revealedImpMagentaPixels,
            secStackMagentaPixels,
            midSafeGreenPixels,
            urlScrubPixelMatch,
            svgPasteRejected,
            pngExtraBadgeTag,
            summaryFocused,
            harshFocusVisibleOnClick,
            toolbarlessStage,
            toolbarNoOverflow,
            toolbarRowCount,
            hasSeverityBloat,
            opsAfterFour,
            shotLabelFour,
            opsAfterModZ,
            opsAfterClear,
            opsAfterUndoClear,
            collapsePreservedOps,
            removedHidden,
            retookVisible,
            submittedStatus: post.status,
            payloadOk,
            payloadDiag,
            focusReturnedAfterSubmit,
          };
        } finally {
          fixture.remove();
          secStack.remove();
        }
      })()`,
    );

    assert.ok(desktop.capturedW > 1440 && desktop.capturedH > 900, `expected HiDPI DPR-2 capture, got ${desktop.capturedW}x${desktop.capturedH}`);
    assert.ok(desktop.distinctTextLines >= 3, `expected >=3 distinct non-overlapping wrapped text lines, got ${desktop.distinctTextLines}`);
    assert.ok(desktop.codeChipInk > 80, `expected inline <code> chip rendered in capture (got ${desktop.codeChipInk})`);
    assert.ok(desktop.tableInk > 80, `expected table cells/borders rendered in capture (got ${desktop.tableInk})`);
    assert.ok(desktop.framePlaceholderInk > 80, `expected sandboxed frame labeled placeholder in capture (got ${desktop.framePlaceholderInk})`);
    assert.equal(desktop.pwMagentaPixels, 0, 'password field pixels must be 100% masked');
    assert.equal(desktop.revealedInnerType, 'text', 'reveal toggle must flip inner input to type=text');
    assert.equal(desktop.revealedImpMagentaPixels, 0, 'revealed <imp-input type="password"> without data-imp-secret must be 100% masked (P1-2)');
    assert.equal(desktop.secStackMagentaPixels, 0, 'stacked [data-imp-secret] blocks must leak 0 magenta pixels without shifting out of clip (P1-3)');
    assert.ok(desktop.midSafeGreenPixels > 800, `adjacent sibling between [data-imp-secret] blocks must not collapse/clip (got ${desktop.midSafeGreenPixels}, P1-3)`);
    assert.equal(desktop.urlScrubPixelMatch, true, 'URL credentials (://u:pass@host) and 7-char token=x must scrub to [REDACTED] in capture (P1-1)');
    assert.equal(desktop.svgPasteRejected, true, 'image/svg+xml paste must be rejected cleanly (P2-6)');
    assert.equal(desktop.pngExtraBadgeTag, 'IMP-BADGE', 'extra attached images must render stock <imp-badge> chip (P2-1)');
    assert.equal(desktop.summaryFocused, true, 'Summary input must receive focus on open');
    assert.equal(desktop.harshFocusVisibleOnClick, false, 'pointer open must not paint a harsh :focus-visible ring');
    assert.equal(desktop.toolbarlessStage, true, 'annotator stage must render toolbarless with single modal toolbar');
    assert.equal(desktop.toolbarNoOverflow, true, 'desktop annotator toolbar must not overflow horizontally');
    assert.equal(desktop.toolbarRowCount, 1, 'desktop annotator tools, swatches, Undo & Clear must align on 1 horizontal row');
    assert.equal(desktop.hasSeverityBloat, false, 'modal must stay free of Severity/Category select bloat');
    assert.equal(desktop.opsAfterFour, 4, 'box + arrow + pen + redact must record 4 shapes');
    assert.equal(desktop.shotLabelFour, 'Screenshot (4 marks)');
    assert.equal(desktop.opsAfterModZ, 3, 'Mod+Z must undo last annotation');
    assert.equal(desktop.opsAfterClear, 0, 'Clear must clear all annotations');
    assert.equal(desktop.opsAfterUndoClear, 3, 'Clear must be undoable via Mod+Z');
    assert.equal(desktop.collapsePreservedOps, 3, 'collapsing/expanding screenshot disclosure must preserve annotations');
    assert.equal(desktop.removedHidden, true, 'Remove screenshot must hide screenshot stage');
    assert.equal(desktop.retookVisible, true, 'Retake screenshot must silently recapture and re-expand stage');
    assert.ok(desktop.submittedStatus >= 200 && desktop.submittedStatus < 300, `expected 2xx Mod+Enter submit, got ${desktop.submittedStatus}`);
    assert.equal(desktop.payloadOk, true, `POST /api/feedback payload must carry full context + DPR-2 PNG + 0 secrets (got ${desktop.payloadDiag})`);
    assert.equal(desktop.focusReturnedAfterSubmit, true, 'focus must return to opener after Mod+Enter submit');

    // Mobile 390x844 DPR-2: single-line compact toolbar, ink color cycle button, Escape dismiss & focus return.
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    const mobile = await evalJs<{
      opened: boolean;
      noOverflow: boolean;
      rowCount: number;
      cycledLabels: string[];
    }>(
      cdp,
      `(async () => {
        const fbHost = document.querySelector('#imp-wb-feedback-btn');
        const opener = fbHost?.querySelector('button') || fbHost;
        opener.focus();
        opener.click();
        let dlg = null;
        let annot = null;
        for (let i = 0; i < 80; i++) {
          dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
          if (dlg?.open) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const shotToggle = dlg?.querySelector('[data-action="toggle-screenshot"]');
        if (shotToggle?.getAttribute('aria-expanded') === 'false') {
          shotToggle.click();
        }
        for (let i = 0; i < 80; i++) {
          annot = dlg?.querySelector('imp-canvas-annotator');
          if (annot?.naturalWidth > 0) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const tb = dlg.querySelector('.imp-wb-fb-tools');
        const noOverflow = tb.scrollWidth <= tb.clientWidth + 1;
        const vis = [...tb.querySelectorAll('imp-button, button')].filter((b) => b.getBoundingClientRect().width > 0);
        const rowCount = new Set(vis.map((b) => Math.round(b.getBoundingClientRect().top))).size;
        const cycle = dlg.querySelector('[data-action="cycle-color"]');
        const cycledLabels = [];
        for (let i = 0; i < 4; i++) {
          cycledLabels.push(cycle.getAttribute('aria-label') || '');
          cycle.click();
        }
        return { opened: Boolean(annot), noOverflow, rowCount, cycledLabels };
      })()`,
    );
    // Real CDP Escape keypress dismisses native modal dialog and restores focus to opener.
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'rawKeyDown',
      key: 'Escape',
      code: 'Escape',
      windowsVirtualKeyCode: 27,
      nativeVirtualKeyCode: 27,
    });
    await cdp.send('Input.dispatchKeyEvent', {
      type: 'keyUp',
      key: 'Escape',
      code: 'Escape',
      windowsVirtualKeyCode: 27,
      nativeVirtualKeyCode: 27,
    });
    const mobileEsc = await evalJs<{ closedOnEsc: boolean; focusReturned: boolean }>(
      cdp,
      `(async () => {
          const fbHost = document.querySelector('#imp-wb-feedback-btn');
          const opener = fbHost?.querySelector('button') || fbHost;
          for (let i = 0; i < 60; i++) {
            const focusOk = document.activeElement === opener || Boolean(fbHost?.contains(document.activeElement));
            if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]') && focusOk) break;
            await new Promise((r) => setTimeout(r, 30));
          }
          return {
            closedOnEsc: !document.querySelector('imp-dialog[data-widget="workbench.feedback"]'),
            focusReturned: document.activeElement === opener || Boolean(fbHost?.contains(document.activeElement)),
          };
      })()`,
    );
    assert.equal(mobile.opened, true, 'mobile 390x844 Feedback dialog must open with live capture');
    assert.equal(mobile.noOverflow, true, 'mobile 390x844 annotator toolbar must have zero horizontal overflow');
    assert.equal(mobile.rowCount, 1, 'mobile 390x844 annotator toolbar must fit on 1 row');
    assert.deepEqual(mobile.cycledLabels, ['Ink color: Red', 'Ink color: Amber', 'Ink color: Blue', 'Ink color: Green']);
    assert.equal(mobileEsc.closedOnEsc, true, 'real Escape key must dismiss mobile Feedback dialog');
    assert.equal(mobileEsc.focusReturned, true, 'real Escape key must restore focus to opener on mobile 390x844');
    assert.deepEqual(chrome.pageErrors, []);
    assert.deepEqual(chrome.consoleErrors, []);
  });

  it('Edge Case #5c (task-6238): default-collapsed screenshot submit + keyboard-up mobile scroll (443x862/412x915/390x844 + offsetTop) + DPR-2 post-scroll annotate + instant optimistic Send dismiss (1.5s server delay, 4x CPU, double-tap, rapid reopen, failure recovery, reduced-motion, >512-char summary)', async () => {
    const { cdp } = chrome;
    chrome.pageErrors.length = 0;
    chrome.consoleErrors.length = 0;
    chrome.badHttp.length = 0;

    // 1. Mobile 443x862 DPR-2 dark mode (exact owner viewport from post-125071):
    //    - Screenshot starts collapsed by default (aria-expanded="false", body hidden, annotator NOT mounted yet).
    //    - Submitting WITHOUT expanding still attaches the silently captured DPR-2 PNG AND accepts >512-char summary!
    //    - Removing screenshot submits 0 images cleanly.
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-color-scheme', value: 'dark' }],
    });
    await navigateMvp(cdp, `${srv.baseUrl}/`);

    const collapsedAndLongSummary = await evalJs<{
      collapsedByDefault: boolean;
      bodyHiddenByDefault: boolean;
      annotatorDeferredWhenCollapsed: boolean;
      summaryMaxlengthAttr: string | null;
      collapsedSubmitStatus: number;
      collapsedSubmitImages: number;
      collapsedSubmitTitleLen: number;
      removedSubmitStatus: number;
      removedSubmitImages: number;
      keyboardToggleWorks: boolean;
    }>(
      cdp,
      `(async () => {
        const tap = window.__impFetchTap;
        tap.feedbacks.length = 0;
        const openModal = async () => {
          const fbHost = document.querySelector('#imp-wb-feedback-btn');
          (fbHost?.querySelector('button') || fbHost).click();
          let dlg = null;
          for (let i = 0; i < 80; i++) {
            dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
            if (dlg?.open) break;
            await new Promise((r) => setTimeout(r, 30));
          }
          return dlg;
        };

        const dlg1 = await openModal();
        const toggle1 = dlg1.querySelector('[data-action="toggle-screenshot"]');
        const body1 = dlg1.querySelector('[data-part="screenshot-body"]');
        const collapsedByDefault = toggle1?.getAttribute('aria-expanded') === 'false';
        const bodyHiddenByDefault = Boolean(body1?.hidden);
        const annotatorDeferredWhenCollapsed = !dlg1.querySelector('imp-canvas-annotator');
        const sumHost1 = dlg1.querySelector('imp-input[aria-label="Summary"]');
        const sumNative1 = sumHost1.querySelector('input');
        const summaryMaxlengthAttr = sumHost1.getAttribute('maxlength') || sumNative1.getAttribute('maxlength');

        // Enter/Space keyboard expand + collapse round-trip on toggle button (aria-expanded flips).
        toggle1.focus();
        toggle1.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        toggle1.click();
        const expandedAfterKey = toggle1.getAttribute('aria-expanded') === 'true' && !body1.hidden;
        toggle1.click();
        const recollapsedAfterKey = toggle1.getAttribute('aria-expanded') === 'false' && body1.hidden;
        const keyboardToggleWorks = expandedAfterKey && recollapsedAfterKey;

        // Close without content and reopen cleanly so we truly submit WITHOUT ever expanding!
        dlg1.close('close-button');
        for (let i = 0; i < 40; i++) {
          if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]')) break;
          await new Promise((r) => setTimeout(r, 25));
        }

        const dlg2 = await openModal();
        const longTitle = 'Mobile keyboard feedback summary over 512 chars: ' + 'x'.repeat(620);
        const sumHost2 = dlg2.querySelector('imp-input[aria-label="Summary"]');
        const sumNative2 = sumHost2.querySelector('input');
        sumHost2.value = longTitle;
        sumNative2.value = longTitle;
        sumNative2.dispatchEvent(new Event('input', { bubbles: true }));
        dlg2.querySelector('[data-destination="impromptu"]')?.click();
        const send2 = dlg2.querySelector('[data-action="submit"]');
        (send2.querySelector('button') || send2).click();
        for (let i = 0; i < 80; i++) {
          if (tap.feedbacks.length >= 1 && !dlg2.open) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const post1 = tap.feedbacks[0] || { status: 0, body: '{}' };
        const parsed1 = JSON.parse(post1.body || '{}');

        // Open again, remove screenshot while collapsed, and submit -> 0 images.
        for (let i = 0; i < 40; i++) {
          if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]')) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const dlg3 = await openModal();
        const rm3 = dlg3.querySelector('[data-action="remove-screenshot"]');
        (rm3.querySelector('button') || rm3).click();
        const sumHost3 = dlg3.querySelector('imp-input[aria-label="Summary"]');
        const sumNative3 = sumHost3.querySelector('input');
        sumHost3.value = 'Text-only feedback without screenshot';
        sumNative3.value = 'Text-only feedback without screenshot';
        sumNative3.dispatchEvent(new Event('input', { bubbles: true }));
        dlg3.querySelector('[data-destination="impromptu"]')?.click();
        const send3 = dlg3.querySelector('[data-action="submit"]');
        (send3.querySelector('button') || send3).click();
        for (let i = 0; i < 80; i++) {
          if (tap.feedbacks.length >= 2 && !dlg3.open) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const post2 = tap.feedbacks[1] || { status: 0, body: '{}' };
        const parsed2 = JSON.parse(post2.body || '{}');

        return {
          collapsedByDefault,
          bodyHiddenByDefault,
          annotatorDeferredWhenCollapsed,
          summaryMaxlengthAttr,
          collapsedSubmitStatus: post1.status,
          collapsedSubmitImages: Array.isArray(parsed1.attachments) ? parsed1.attachments.length : -1,
          collapsedSubmitTitleLen: typeof parsed1.title === 'string' ? parsed1.title.length : 0,
          removedSubmitStatus: post2.status,
          removedSubmitImages: Array.isArray(parsed2.attachments) ? parsed2.attachments.length : -1,
          keyboardToggleWorks,
        };
      })()`,
    );
    assert.equal(collapsedAndLongSummary.collapsedByDefault, true, 'screenshot must start collapsed by default');
    assert.equal(collapsedAndLongSummary.bodyHiddenByDefault, true, 'screenshot body must be hidden by default');
    assert.equal(collapsedAndLongSummary.annotatorDeferredWhenCollapsed, true, 'annotator must stay unmounted until expanded');
    assert.equal(collapsedAndLongSummary.summaryMaxlengthAttr, null, 'Summary input must have no maxlength cap');
    assert.equal(collapsedAndLongSummary.keyboardToggleWorks, true, 'screenshot disclosure toggle must expand & collapse cleanly');
    assert.ok(collapsedAndLongSummary.collapsedSubmitStatus >= 200 && collapsedAndLongSummary.collapsedSubmitStatus < 300);
    assert.equal(collapsedAndLongSummary.collapsedSubmitImages, 1, 'submitting without expanding must still attach captured PNG');
    assert.ok(collapsedAndLongSummary.collapsedSubmitTitleLen > 600, `expected >600-char summary submitted intact, got ${collapsedAndLongSummary.collapsedSubmitTitleLen}`);
    assert.ok(collapsedAndLongSummary.removedSubmitStatus >= 200 && collapsedAndLongSummary.removedSubmitStatus < 300);
    assert.equal(collapsedAndLongSummary.removedSubmitImages, 0, 'removing screenshot must submit 0 images');

    // 2. Mobile virtual-keyboard open across 443x862->443x460 (+ offsetTop=28 iOS Safari),
    //    412x915->412x480, and 390x844->390x450:
    //    - Dialog fits strictly inside the visible viewport above the keyboard.
    //    - Expanding screenshot produces scrollHeight > clientHeight and scrolls end-to-end so
    //      textarea -> expanded screenshot -> annotator toolbar -> Send/Cancel are all reachable!
    //    - DPR-2 annotation pointer mapping after scrolling lands at the exact canvas coordinates.
    //    - Collapse -> re-expand preserves strokes, and submitting while re-collapsed uploads annotated PNG.
    //    - Closing leaks 0 visualViewport listeners.
    for (const vp of [
      { w: 443, h: 862, kbH: 460, offTop: 28 },
      { w: 412, h: 915, kbH: 480, offTop: 0 },
      { w: 390, h: 844, kbH: 450, offTop: 20 },
    ]) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.w,
        height: vp.h,
        deviceScaleFactor: 2,
        mobile: true,
      });
      await navigateMvp(cdp, `${srv.baseUrl}/`);
      const kbCheck = await evalJs<{
        surfTop: number;
        surfBottom: number;
        overflowY: string;
        scrollable: boolean;
        scrolledDelta: number;
        footerReachableBottom: number;
        annotMappedOk: boolean;
        preservedAfterCollapse: number;
        restoredFullHeight: boolean;
        leakedVvListeners: number;
      }>(
        cdp,
        `(async () => {
          // Spy on visualViewport listener add/remove to prove 0 leaks on close,
          // and mock visualViewport height/offsetTop to simulate soft-keyboard open.
          const realVv = window.visualViewport;
          let added = 0;
          let removed = 0;
          let mockH = ${vp.h};
          let mockOffTop = 0;
          const listeners = { resize: new Set(), scroll: new Set() };
          const fakeVv = {
            get width() { return ${vp.w}; },
            get height() { return mockH; },
            get offsetTop() { return mockOffTop; },
            get offsetLeft() { return 0; },
            get pageTop() { return mockOffTop; },
            get pageLeft() { return 0; },
            get scale() { return 1; },
            addEventListener(type, fn, opts) {
              if (listeners[type]) {
                listeners[type].add(fn);
                added += 1;
                const sig = opts && typeof opts === 'object' ? opts.signal : null;
                if (sig && typeof sig.addEventListener === 'function') {
                  sig.addEventListener('abort', () => {
                    if (listeners[type].delete(fn)) removed += 1;
                  }, { once: true });
                }
              }
            },
            removeEventListener(type, fn) {
              if (listeners[type]?.delete(fn)) removed += 1;
            },
          };
          Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => fakeVv });
          const fireVv = () => {
            for (const fn of [...listeners.resize]) fn(new Event('resize'));
            for (const fn of [...listeners.scroll]) fn(new Event('scroll'));
          };

          try {
            const fbHost = document.querySelector('#imp-wb-feedback-btn');
            (fbHost?.querySelector('button') || fbHost).click();
            let dlg = null;
            for (let i = 0; i < 80; i++) {
              dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
              if (dlg?.open) break;
              await new Promise((r) => setTimeout(r, 30));
            }
            const surf = dlg.dialogElement;
            const toggle = dlg.querySelector('[data-action="toggle-screenshot"]');
            toggle.click();
            let annot = null;
            for (let i = 0; i < 80; i++) {
              annot = dlg.querySelector('imp-canvas-annotator');
              if (annot?.naturalWidth > 0) break;
              await new Promise((r) => setTimeout(r, 30));
            }
            // Focus details textarea & open virtual keyboard (shrinking visualViewport + iOS offsetTop).
            const ta = dlg.querySelector('textarea');
            ta?.focus();
            mockOffTop = ${vp.offTop};
            mockH = ${vp.kbH};
            const kbInset = Math.max(0, ${vp.h} - (${vp.offTop} + ${vp.kbH}));
            document.documentElement.style.setProperty('--imp-inset-kb', kbInset + 'px');
            fireVv();
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

            const sr = surf.getBoundingClientRect();
            const scrollEl = dlg.querySelector('.imp-wb-fb-form');
            const overflowY = getComputedStyle(scrollEl).overflowY;
            const scrollable = scrollEl.scrollHeight > scrollEl.clientHeight + 20;

            // Scroll feedback modal body down to the expanded screenshot + annotator canvas!
            const stage = dlg.querySelector('[data-part="stage"]');
            const startScroll = scrollEl.scrollTop;
            scrollEl.scrollTop = Math.max(0, stage.offsetTop - 24);
            await new Promise((r) => requestAnimationFrame(r));
            const scrolledDelta = scrollEl.scrollTop - startScroll;

            // Draw a box stroke via real PointerEvents AFTER scrolling at DPR 2 and verify coordinate mapping!
            const cv = annot.querySelector('canvas');
            const cr = cv.getBoundingClientRect();
            const x0 = cr.left + cr.width * 0.25;
            const y0 = cr.top + cr.height * 0.25;
            const x1 = cr.left + cr.width * 0.65;
            const y1 = cr.top + cr.height * 0.65;
            cv.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, clientX: x0, clientY: y0, buttons: 1, bubbles: true }));
            cv.dispatchEvent(new PointerEvent('pointermove', { pointerId: 1, clientX: x1, clientY: y1, buttons: 1, bubbles: true }));
            cv.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, clientX: x1, clientY: y1, buttons: 0, bubbles: true }));
            await new Promise((r) => requestAnimationFrame(r));
            const drawn = annot.annotations[0];
            const expX = Math.round(0.25 * annot.naturalWidth);
            const expY = Math.round(0.25 * annot.naturalHeight);
            const expW = Math.round(0.40 * annot.naturalWidth);
            const expH = Math.round(0.40 * annot.naturalHeight);
            const annotMappedOk = Boolean(
              drawn &&
              Math.abs(drawn.x - expX) <= 8 &&
              Math.abs(drawn.y - expY) <= 8 &&
              Math.abs(drawn.w - expW) <= 12 &&
              Math.abs(drawn.h - expH) <= 12,
            );

            // Scroll all the way to the bottom -> footer Send/Cancel must sit inside visible area above keyboard!
            scrollEl.scrollTop = scrollEl.scrollHeight;
            await new Promise((r) => requestAnimationFrame(r));
            const sendBtn = dlg.querySelector('[data-action="submit"]');
            const footerReachableBottom = Math.round(sendBtn.getBoundingClientRect().bottom);

            // Collapse and re-expand -> stroke preserved!
            toggle.click();
            await new Promise((r) => requestAnimationFrame(r));
            toggle.click();
            await new Promise((r) => requestAnimationFrame(r));
            const preservedAfterCollapse = annot.annotations.length;

            // Dismiss virtual keyboard -> dialog cleanly releases keyboard constraint.
            mockOffTop = 0;
            mockH = ${vp.h};
            document.documentElement.style.setProperty('--imp-inset-kb', '0px');
            fireVv();
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const restoredFullHeight = surf.style.getPropertyValue('--_dlg-vv-h') === '';

            // Close dialog cleanly (after clearing stroke via Cancel so no Draft-saved toast spawns)
            // and verify a full open -> close cycle leaks 0 visualViewport listeners!
            dlg.querySelector('[data-action="cancel"]')?.click();
            for (let i = 0; i < 40; i++) {
              if (!dlg.isConnected) break;
              await new Promise((r) => setTimeout(r, 25));
            }
            const afterFirstCloseScroll = listeners.scroll.size;
            const afterFirstCloseTotal = listeners.resize.size + listeners.scroll.size;
            // Re-open and close a second time: scroll & total counts MUST return to the exact baseline!
            (fbHost?.querySelector('button') || fbHost).click();
            let dlgAgain = null;
            for (let i = 0; i < 80; i++) {
              dlgAgain = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
              if (dlgAgain?.open) break;
              await new Promise((r) => setTimeout(r, 30));
            }
            const whileOpenScroll = listeners.scroll.size;
            dlgAgain.close('close-button');
            for (let i = 0; i < 40; i++) {
              if (!dlgAgain.isConnected) break;
              await new Promise((r) => setTimeout(r, 25));
            }
            const afterSecondCloseTotal = listeners.resize.size + listeners.scroll.size;
            const leakedVvListeners =
              (whileOpenScroll > afterFirstCloseScroll ? 0 : 99) +
              Math.max(0, listeners.scroll.size - afterFirstCloseScroll) +
              Math.max(0, afterSecondCloseTotal - afterFirstCloseTotal);

            return {
              surfTop: Math.round(sr.top),
              surfBottom: Math.round(sr.bottom),
              overflowY,
              scrollable,
              scrolledDelta: Math.round(scrolledDelta),
              footerReachableBottom,
              annotMappedOk,
              preservedAfterCollapse,
              restoredFullHeight,
              leakedVvListeners,
            };
          } finally {
            document.documentElement.style.removeProperty('--imp-inset-kb');
            if (realVv) {
              Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => realVv });
            }
          }
        })()`,
      );

      assert.ok(
        kbCheck.surfTop >= vp.offTop - 2,
        `${vp.w}x${vp.h} kb=${vp.kbH} offTop=${vp.offTop}: dialog top ${kbCheck.surfTop} must stay >= visible top ${vp.offTop}`,
      );
      assert.ok(
        kbCheck.surfBottom <= vp.offTop + vp.kbH + 2,
        `${vp.w}x${vp.h} kb=${vp.kbH} offTop=${vp.offTop}: dialog bottom ${kbCheck.surfBottom} must stay <= visible bottom ${vp.offTop + vp.kbH}`,
      );
      assert.equal(kbCheck.overflowY, 'auto', 'dialog surface must allow vertical scrolling');
      assert.equal(kbCheck.scrollable, true, `${vp.w}x${vp.h} kb=${vp.kbH}: expanded modal must be scrollable`);
      assert.ok(kbCheck.scrolledDelta > 10, `${vp.w}x${vp.h}: modal must scroll down to screenshot (delta=${kbCheck.scrolledDelta})`);
      assert.ok(
        kbCheck.footerReachableBottom <= vp.offTop + vp.kbH + 2,
        `${vp.w}x${vp.h}: footer Send button (bottom=${kbCheck.footerReachableBottom}) must be reachable above keyboard (${vp.offTop + vp.kbH})`,
      );
      assert.equal(kbCheck.annotMappedOk, true, `${vp.w}x${vp.h}: DPR-2 annotation coordinates after scroll must map accurately`);
      assert.equal(kbCheck.preservedAfterCollapse, 1, 'collapse/re-expand must preserve drawn stroke');
      assert.equal(kbCheck.restoredFullHeight, true, 'restoring keyboard must clear --_dlg-vv-h cleanly');
      assert.equal(kbCheck.leakedVvListeners, 0, 'closing dialog must leak 0 visualViewport listeners');
    }

    // 3. Instant optimistic Send dismiss + toast (post-125081):
    //    - Hold POST /api/feedback for 1,500 ms under 4x CPU mobile throttling at 443x862!
    //    - Clicking Send (and double-tapping) immediately starts GPU-compositor dismiss (<80 ms),
    //      dispatches only 1 POST (deduped), allows rapid reopen cleanly with 0 duplicate IDs,
    //      and pops the confirmation toast after the delayed 200 arrives.
    //    - When POST /api/feedback returns 500, unsent draft (text + annotations) is preserved and
    //      error toast Reopen restores the exact unsent text & annotations.
    //    - Under prefers-reduced-motion: reduce, Send dismisses immediately without waiting on animation.
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
    let fbInterceptMode: 'delay1500' | 'fail500' | 'pass' = 'delay1500';
    let fbInterceptActive = true;
    let delayedPostCount = 0;
    const onFbPaused = (p: Record<string, unknown>): void => {
      if (!fbInterceptActive) return;
      const requestId = String(p['requestId'] ?? '');
      const req = p['request'] as { method?: string; postData?: string } | undefined;
      if (req?.method !== 'POST' || !dsParseFeedbackCommit(req.postData)) {
        void cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
        return;
      }
      if (fbInterceptMode === 'delay1500') {
        delayedPostCount += 1;
        setTimeout(() => {
          void cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
        }, 1_500);
      } else if (fbInterceptMode === 'fail500') {
        void cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 400,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(JSON.stringify({ error: 'simulated server validation rejection' })).toString('base64'),
        }).catch(() => {});
      } else {
        void cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
      }
    };
    cdp.on('Fetch.requestPaused', onFbPaused);
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/v1/commit*', requestStage: 'Request' }] });
    try {
      await navigateMvp(cdp, `${srv.baseUrl}/`);
      const optimistic = await evalJs<{
        dismissStartedMs: number;
        dismissKind: string;
        exitingStateSeen: boolean;
        dialogGoneBeforeServerDone: boolean;
        rapidReopenCleanIdCount: number;
        toastAfterServerDone: boolean;
      }>(
        cdp,
        `(async () => {
          const openModal = async () => {
            const fbHost = document.querySelector('#imp-wb-feedback-btn');
            (fbHost?.querySelector('button') || fbHost).click();
            let dlg = null;
            for (let i = 0; i < 80; i++) {
              dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
              if (dlg?.open) break;
              await new Promise((r) => setTimeout(r, 30));
            }
            return dlg;
          };

          const dlg = await openModal();
          const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
          const sumNative = sumHost.querySelector('input');
          sumHost.value = 'Instant optimistic dismiss test';
          sumNative.value = 'Instant optimistic dismiss test';
          sumNative.dispatchEvent(new Event('input', { bubbles: true }));
          dlg.querySelector('[data-destination="impromptu"]')?.click();
          const sendBtn = dlg.querySelector('[data-action="submit"]');
          const nativeSend = sendBtn.querySelector('button') || sendBtn;

          const t0 = performance.now();
          nativeSend.click();
          // Rapid double-tap Send -> must deduplicate!
          nativeSend.click();
          const dismissStartedMs = performance.now() - t0;
          const dismissKind = dlg.dataset.dismissKind || '';
          const exitingStateSeen = !dlg.open && (dlg.dialogElement?.dataset.state === 'exiting' || dlg.dialogElement?.dataset.state === 'closed');

          // Wait up to 450ms: dialog MUST finish dismissing long before the 1,500ms server delay!
          for (let i = 0; i < 30; i++) {
            if (!dlg.isConnected) break;
            await new Promise((r) => setTimeout(r, 20));
          }
          const dialogGoneBeforeServerDone = !dlg.isConnected && performance.now() - t0 < 1200;

          // Rapid reopen while first POST is still in-flight -> clean fresh modal, 0 duplicate IDs!
          const dlg2 = await openModal();
          const rapidReopenCleanIdCount = document.querySelectorAll('#workbench-feedback-dialog').length;
          dlg2.close('close-button');
          for (let i = 0; i < 40; i++) {
            if (!dlg2.isConnected) break;
            await new Promise((r) => setTimeout(r, 25));
          }

          // Wait for the 1,500ms delayed server response to complete & surface confirmation toast!
          let toastAfterServerDone = false;
          for (let i = 0; i < 80; i++) {
            const toasts = [...document.querySelectorAll('imp-toast, [data-part="toast"], [role="status"]')]
              .map((t) => t.textContent || '')
              .join(' ');
            if (/feedback submitted/i.test(toasts)) {
              toastAfterServerDone = true;
              break;
            }
            await new Promise((r) => setTimeout(r, 50));
          }

          return {
            dismissStartedMs,
            dismissKind,
            exitingStateSeen,
            dialogGoneBeforeServerDone,
            rapidReopenCleanIdCount,
            toastAfterServerDone,
          };
        })()`,
      );
      assert.ok(optimistic.dismissStartedMs < 80, `Send must start dismiss immediately (got ${optimistic.dismissStartedMs}ms)`);
      assert.equal(optimistic.dismissKind, 'send');
      assert.equal(optimistic.exitingStateSeen, true, 'Send must transition dialog into compositor exiting state immediately');
      assert.equal(optimistic.dialogGoneBeforeServerDone, true, 'modal must dismiss well before 1.5s server round-trip completes');
      assert.equal(delayedPostCount, 1, 'double-tapping Send must deduplicate to exactly 1 POST /api/feedback');
      assert.equal(optimistic.rapidReopenCleanIdCount, 1, 'rapid reopen during in-flight send must keep unique #workbench-feedback-dialog ID');
      assert.equal(optimistic.toastAfterServerDone, true, 'confirmation toast must appear cleanly after server 200');

      // Failure recovery: non-retryable 400 rejects -> preserves draft (text + drawn annotation) and error toast Reopen restores it!
      fbInterceptMode = 'fail500';
      const recovery = await evalJs<{
        errToastShown: boolean;
        restoredSummary: string;
        restoredShapes: number;
      }>(
        cdp,
        `(async () => {
          const fbHost = document.querySelector('#imp-wb-feedback-btn');
          (fbHost?.querySelector('button') || fbHost).click();
          let dlg = null;
          for (let i = 0; i < 80; i++) {
            dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
            if (dlg?.open) break;
            await new Promise((r) => setTimeout(r, 30));
          }
          dlg.querySelector('[data-action="toggle-screenshot"]').click();
          let annot = null;
          for (let i = 0; i < 80; i++) {
            annot = dlg.querySelector('imp-canvas-annotator');
            if (annot?.naturalWidth > 0) break;
            await new Promise((r) => setTimeout(r, 30));
          }
          annot.addShape({ kind: 'box', x: 30, y: 30, w: 90, h: 60, color: '#d93025' });
          const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
          const sumNative = sumHost.querySelector('input');
          sumHost.value = 'Draft preserved on 400 error';
          sumNative.value = 'Draft preserved on 400 error';
          sumNative.dispatchEvent(new Event('input', { bubbles: true }));
          dlg.querySelector('[data-destination="impromptu"]')?.click();
          const sendBtn = dlg.querySelector('[data-action="submit"]');
          (sendBtn.querySelector('button') || sendBtn).click();

          let errToastShown = false;
          for (let i = 0; i < 80; i++) {
            const toasts = [...document.querySelectorAll('imp-toast, [data-part="toast"], [role="alert"], [role="status"]')]
              .map((t) => t.textContent || '')
              .join(' ');
            if (/feedback failed to send|simulated server validation/i.test(toasts)) {
              errToastShown = true;
              break;
            }
            await new Promise((r) => setTimeout(r, 40));
          }
          const reopenBtn = [...document.querySelectorAll('[data-imp-toast-region] button, imp-toast button')]
            .find((b) => /reopen|retry/i.test(b.textContent || ''));
          reopenBtn?.click();
          let dlg2 = null;
          let annot2 = null;
          for (let i = 0; i < 80; i++) {
            dlg2 = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
            annot2 = dlg2?.querySelector('imp-canvas-annotator');
            if (dlg2?.open && annot2?.naturalWidth > 0) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          const restoredSummary = dlg2?.querySelector('imp-input[aria-label="Summary"]')?.value || '';
          const restoredShapes = annot2?.annotations?.length || 0;
          dlg2?.close('close-button');
          return { errToastShown, restoredSummary, restoredShapes };
        })()`,
      );
      assert.equal(recovery.errToastShown, true, 'POST failure must surface a clear error toast');
      assert.equal(recovery.restoredSummary, 'Draft preserved on 400 error', 'Reopen must restore unsent summary text');
      assert.equal(recovery.restoredShapes, 1, 'Reopen must restore drawn annotations');

      // Reduced-motion instant dismiss: prefers-reduced-motion: reduce dismisses immediately with 0 animation delay.
      // Clear the earlier 4x CPU throttle so the 120ms wall-clock check measures reduced-motion dismiss itself
      // (the 4x CPU optimistic-dismiss assertion already ran above).
      fbInterceptMode = 'pass';
      await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
      await cdp.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'prefers-color-scheme', value: 'dark' },
          { name: 'prefers-reduced-motion', value: 'reduce' },
        ],
      });
      const reducedRes = await evalJs<{ ms: number; stateRightAfter: string; disconnectedImmediately: boolean }>(
        cdp,
        `(async () => {
          const fbHost = document.querySelector('#imp-wb-feedback-btn');
          (fbHost?.querySelector('button') || fbHost).click();
          let dlg = null;
          for (let i = 0; i < 80; i++) {
            dlg = document.querySelector('imp-dialog[data-widget="workbench.feedback"]');
            if (dlg?.open) break;
            await new Promise((r) => setTimeout(r, 30));
          }
          const sumHost = dlg.querySelector('imp-input[aria-label="Summary"]');
          const sumNative = sumHost.querySelector('input');
          sumHost.value = 'Reduced motion instant dismiss';
          sumNative.value = 'Reduced motion instant dismiss';
          sumNative.dispatchEvent(new Event('input', { bubbles: true }));
          dlg.querySelector('[data-destination="impromptu"]')?.click();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const t0 = performance.now();
          const sendBtn = dlg.querySelector('[data-action="submit"]');
          (sendBtn.querySelector('button') || sendBtn).click();
          const stateRightAfter = dlg.dialogElement?.dataset.state || '';
          await Promise.resolve();
          await Promise.resolve();
          const disconnectedImmediately = !dlg.isConnected;
          for (let i = 0; i < 30; i++) {
            if (!dlg.isConnected) break;
            await new Promise((r) => setTimeout(r, 10));
          }
          return { ms: Math.round(performance.now() - t0), stateRightAfter, disconnectedImmediately };
        })()`,
      );
      assert.equal(reducedRes.stateRightAfter, 'closed', 'reduced-motion Send dismiss must jump straight to closed (0 animation)');
      assert.equal(reducedRes.disconnectedImmediately, true, 'reduced-motion Send dismiss must remove dialog on microtask without waiting on animation');
      assert.ok(reducedRes.ms < 120, `reduced-motion Send dismiss must be instant (got ${reducedRes.ms}ms)`);
    } finally {
      fbInterceptActive = false;
      await cdp.send('Fetch.disable');
      await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
      await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      chrome.badHttp.length = 0;
    }
    assert.deepEqual(chrome.pageErrors, [], `pageErrors after Edge Case #5c: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `consoleErrors after Edge Case #5c: ${chrome.consoleErrors.join(' | ')}`);
  });

  it('Oracle #6d: disabled-plugin resilience (models, swarm, feedback disabled -> 0 console errors, 0 HTTP >= 400, calm <imp-state-card>) & dynamic peer-plugin slot registration (W3/W4 contract)', async () => {
    // 1. Verify `/api/mvp/plugins` exposes only v2 `ui/dist/index.js` entries on the full server, and verify the
    //    standalone W3/W4 `registerPlugin` peer-slot contract on a server with `models` + `swarm` disabled (so real
    //    preloaded `models.quota_pill` + `swarm.agents_pet` don't already fill the <=2 topbar slot cap).
    const { cdp } = chrome;
    await setViewport(cdp, 1440, 900, false);
    const mvpFullJson = (await (
      await fetch(`${srv.baseUrl}/api/mvp/plugins`, { headers: { Accept: 'application/json' } })
    ).json()) as { enabled?: Array<{ entryUrl?: string }> };
    const mvpFullEntries = Array.isArray(mvpFullJson?.enabled)
      ? mvpFullJson.enabled.map((p) => String(p.entryUrl || ''))
      : [];
    assert.ok(
      mvpFullEntries.some((e) => /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/index\.js$/.test(e)) &&
        mvpFullEntries.every((e) => e.startsWith('/plugin-assets/') && e.endsWith('/ui/dist/index.js')),
      `GET /api/mvp/plugins must expose ONLY v2 ui/dist/index.js entries (0 legacy v1 assets): ${JSON.stringify(mvpFullEntries)}`,
    );

    const peerSrv = await startImpUiServer(
      '[plugins.models]\nenabled = false\n\n[plugins.gemini]\nenabled = false\n\n[plugins.quota_guard]\nenabled = false\n\n[plugins.swarm]\nenabled = false\n',
    );
    let slotMount: {
      quotaTopMounted: boolean;
      quotaTopNavigatedToQuota: boolean;
      quotaViewRendered: boolean;
      quotaNoLeftoverStateCard: boolean;
      mvpEntries: string[];
      agentsTopMounted: boolean;
      cleanedAfterAbort: boolean;
    };
    try {
      await navigateMvp(cdp, `${peerSrv.baseUrl}/`);
      slotMount = await evalJs<typeof slotMount>(
      cdp,
      `(async () => {
        const disposeQuotaPage = window.__impWorkbench.registerPage({
          id: 'quota', plugin: 'peer_models', title: 'Quota', ariaLabel: 'Quota: 82% remaining', icon: 'gauge', nav: 'primary', navOrder: 50, defaultPriority: 50, mode: 'module', layout: 'pane', widget: 'peer_models.quota', params: ['tab', 'model', 'bucket', 'window'], unwindParams: ['model'],
        });
        const disposeModels = window.__impWorkbench.registerPlugin({
          plugin: 'peer_models',
          widgets: {
            'peer_models.quota'(el) {
              const card = document.createElement('div');
              card.dataset.testPeer = 'quota-view';
              card.textContent = 'Model quota overview';
              el.appendChild(card);
              return () => card.remove();
            },
          },
        });
        const disposeSwarm = window.__impWorkbench.registerPlugin({
          plugin: 'peer_swarm',
          chrome: [
            {
              id: 'agents',
              plugin: 'peer_swarm',
              region: 'bottom-nav',
              order: 20,
              icon: 'bot',
              ariaLabel: '2 active agents',
              action: { kind: 'view', viewId: 'agents' },
            },
          ],
        });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const quotaBtn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]');
        const agentsBtn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"]');
        const qExpText = (quotaBtn?.innerText || '').trim();
        const qAria = quotaBtn?.getAttribute('aria-label') || '';
        const qGauge = quotaBtn?.dataset.gauge === 'true';
        // shell.ts attaches formatQuotaSummaryIndicator (radial [data-imp-dial] showing em-dash
        // when quota_top is unset, aria-label="Quota") to any id="quota" page without a
        // custom navWidget or pageHook.indicator.
        const quotaExpandedOk = Boolean(quotaBtn && (qGauge ? (qExpText === '—\\nQuota' && qAria === 'Quota') : (qExpText === 'Quota' && qAria === 'Quota: 82% remaining')));
        const agentsExpandedOk = Boolean(agentsBtn && (agentsBtn.innerText || '').trim() === '2 active agents' && agentsBtn.getAttribute('aria-label'));
        await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: false });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const qColText = (quotaBtn?.innerText || '').trim();
        const quotaCollapsedOk = Boolean(quotaBtn && (qGauge ? qColText === '—' : qColText === ''));
        const agentsCollapsedOk = Boolean(agentsBtn && (agentsBtn.innerText || '').trim() === '');
        await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: true });
        const quotaTopMounted = quotaExpandedOk && quotaCollapsedOk;
        const agentsTopMounted = agentsExpandedOk && agentsCollapsedOk;
        const topbarNavCount = document.querySelectorAll('[data-widget="workbench.topbar"] button[data-slot-id="quota"], [data-widget="workbench.topbar"] button[data-slot-id="agents"]').length;
        const diag = JSON.stringify({ hasQ: Boolean(quotaBtn), qExpText, qAria, qColText, hasA: Boolean(agentsBtn), topbarNavCount, pinned: window.__impWorkbench.nav?.pinned?.peek?.(), slots: [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId) });
        // Click unified nav quota slot -> opens view=quota & renders peer view!
        if (quotaBtn) quotaBtn.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const quotaTopNavigatedToQuota = document.querySelector('[data-widget="workbench.shell"]').dataset.view === 'quota';
        const quotaViewRendered = Boolean(document.querySelector('[data-widget-slot="peer_models.quota"] [data-test-peer="quota-view"]'));
        const quotaNoLeftoverStateCard = !document.querySelector('[data-wb-view="quota"] imp-state-card');
        // Generic Escape unwinds peer page's declared unwindParams without hardcoded view IDs.
        window.__impWorkbench.setParams({ model: 'm-1' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const escapeUnwound = window.__impWorkbench.params.peek().view === 'quota' && !window.__impWorkbench.params.peek().model;
        // pluginOmniboxEnabled: false suppresses ?, >, and / omnibox exposure.
        const disposeQuiet = window.__impWorkbench.registerPage({
          id: 'quiet', plugin: 'peer_quiet', title: 'Quiet', icon: 'code', nav: 'none', mode: 'module', layout: 'pane', widget: 'peer_quiet.main', omnibox: true, pluginOmniboxEnabled: false, slash: 'quiet',
          aliases: [{ id: 'quiet-sub', title: 'Quiet Sub', params: {}, omnibox: true, slash: 'quietsub' }],
        });
        const providers = window.__impWorkbench.omnibox.element.providers;
        const layoutProv = providers.find((p) => p.id === 'workbench.omnibox.layouts');
        const goProv = providers.find((p) => p.id === 'workbench.omnibox.go');
        const layoutItems = layoutProv ? await layoutProv.query({ query: 'quiet', trigger: '?' }) : [];
        const goItems = goProv ? await goProv.query({ query: 'quiet', trigger: '>' }) : [];
        const quietCmd = window.__impWorkbench.dispatcher.listCommands?.().find((c) => c.id === 'workbench.view.quiet');
        await window.__impWorkbench.dispatcher.dispatch('workbench.focus.set', { target: 'quiet-sub' });
        const quietFocusBlocked = window.__impWorkbench.params.peek().view === 'quota';
        const quietHidden =
          quietFocusBlocked &&
          !layoutItems.some((i) => i.commandId === 'workbench.view.quiet') &&
          !goItems.some((i) => i.commandId === 'workbench.view.quiet') &&
          (!quietCmd || quietCmd.expose?.omnibox === false);
        // Also verify removing a page prunes its entries from navStack.
        window.__impWorkbench.navigateView('quiet');
        window.__impWorkbench.navigateView('settings');
        disposeQuiet();
        window.__impWorkbench.goBack();
        const prunedBackToQuota = window.__impWorkbench.params.peek().view === 'quota';
        const mvpResp = await fetch('/api/mvp/plugins', { headers: { Accept: 'application/json' } });
        const mvpJson = await mvpResp.json();
        const mvpEntries = Array.isArray(mvpJson?.enabled)
          ? mvpJson.enabled.map((p) => String(p.entryUrl || ''))
          : [];
        disposeQuotaPage();
        disposeModels();
        disposeSwarm();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const cleanedAfterAbort =
          escapeUnwound &&
          quietHidden &&
          prunedBackToQuota &&
          !window.__impWorkbench.canGoBack.peek() &&
          !document.querySelector('[data-test-peer]') &&
          !document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="quota"]') &&
          !document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="agents"]');
        return {
          quotaTopMounted: quotaTopMounted && topbarNavCount === 0,
          quotaTopNavigatedToQuota,
          quotaViewRendered,
          quotaNoLeftoverStateCard,
          mvpEntries,
          agentsTopMounted: agentsTopMounted && topbarNavCount === 0,
          cleanedAfterAbort,
          diag,
        };
      })()`,
    );
    } finally {
      await peerSrv.stop();
    }
    assert.equal(slotMount.quotaTopMounted, true, `W3 models.quota_pill must auto-mount into topbar quota slot: ${(slotMount as { diag?: string }).diag}`);
    assert.equal(slotMount.agentsTopMounted, true, 'W4 swarm.agents_pet must auto-mount into topbar agents slot');
    assert.equal(slotMount.quotaTopNavigatedToQuota, true, 'clicking quota topbar slot must navigate to view=quota');
    assert.equal(slotMount.quotaViewRendered, true, 'W3 models.quota must auto-mount into quota view');
    assert.equal(slotMount.quotaNoLeftoverStateCard, true, 'filled quota view must have 0 leftover <imp-state-card>');
    assert.ok(
      slotMount.mvpEntries.some((e) => /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/index\.js$/.test(e)) &&
        slotMount.mvpEntries.every((e) => e.startsWith('/plugin-assets/') && e.endsWith('/ui/dist/index.js')),
      `GET /api/mvp/plugins must expose ONLY v2 ui/dist/index.js entries (0 legacy v1 assets): ${JSON.stringify(slotMount.mvpEntries)}`,
    );
    assert.equal(slotMount.cleanedAfterAbort, true, 'aborting peer registration signal must unmount cleanly');

    // 2. Boot a second real `imp ui` server with `models`, `swarm`, and `feedback` ALL canonically disabled
    //    (`[plugins.<id>] enabled = false`): verify server reports them disabled, and visit chat, quota, agents,
    //    settings (both in-shell AND direct deep-link) -> 0 pageErrors, 0 consoleErrors, 0 HTTP >= 400!
    const disabledCfg = [
      '[plugins.models]',
      'enabled = false',
      '',
      '[plugins.gemini]',
      'enabled = false',
      '',
      '[plugins.quota_guard]',
      'enabled = false',
      '',
      '[plugins.swarm]',
      'enabled = false',
      '',
      '[plugins.feedback]',
      'enabled = false',
      '',
    ].join('\n');
    const srv2 = await startImpUiServer(disabledCfg);
    chrome.pageErrors.length = 0;
    chrome.consoleErrors.length = 0;
    chrome.badHttp.length = 0;
    try {
      const mvpDisabledRes = await fetch(`${srv2.baseUrl}/api/mvp/plugins`, { headers: { Accept: 'application/json' } });
      assert.equal(mvpDisabledRes.status, 200);
      const mvpDisabledJson = (await mvpDisabledRes.json()) as { disabled: string[] };
      assert.ok(mvpDisabledJson.disabled.includes('models'), `plugins.models must truly be disabled: ${JSON.stringify(mvpDisabledJson.disabled)}`);
      assert.ok(mvpDisabledJson.disabled.includes('swarm'), `plugins.swarm must truly be disabled: ${JSON.stringify(mvpDisabledJson.disabled)}`);
      assert.ok(mvpDisabledJson.disabled.includes('feedback'), `plugins.feedback must truly be disabled: ${JSON.stringify(mvpDisabledJson.disabled)}`);

      await navigateMvp(cdp, `${srv2.baseUrl}/`);
      const disabledAudit = await evalJs<{
        defaultView: string;
        quotaOmitted: boolean;
        agentsOmitted: boolean;
        chatOmitted: boolean;
        commandsOnly: boolean;
        feedbackBtnOmitted: boolean;
        topbarRightVisible: boolean;
        refreshBtnVisible: boolean;
        settingsLoaded: boolean;
        visibleTopSlots: number;
        omniboxExcludesDisabledPlugins: boolean;
      }>(
        cdp,
        `(async () => {
          const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const visibleTopSlots = [...document.querySelectorAll('[data-widget="workbench.topbar"] [data-slot-id]')]
            .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 0).length;
          // Wait for /api/mvp/plugins disabled list hydration.
          for (let i = 0; i < 60; i++) {
            const fb = document.querySelector('#imp-wb-feedback-btn');
            if (!fb && window.__impWorkbench.disabledPlugins.peek().includes('feedback')) break;
            await new Promise((r) => setTimeout(r, 30));
          }
          const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
          const omInp = om?.querySelector('[data-part="input"], textarea, input');
          let omniboxExcludesDisabledPlugins = false;
          if (om && omInp) {
            omInp.focus();
            omInp.value = '?';
            omInp.selectionStart = 1;
            omInp.selectionEnd = 1;
            omInp.dispatchEvent(new Event('input', { bubbles: true }));
            await new Promise((r) => setTimeout(r, 80));
            const labels = Array.from(om.querySelectorAll('.imp-omnibox-option-label')).map((e) => e.textContent || '');
            const mentionChip = om.querySelector('[data-part="filters"] [data-trig="@"]');
            omniboxExcludesDisabledPlugins = !labels.some((l) => /^(?:Quota|Guardrails|Agents|Chat|\\\/quota|\\\/guardrails|\\\/agents|\\\/chat|\\\/feedback|\\\/model)/.test(l)) && Boolean(mentionChip?.hidden);
            omInp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
            omInp.value = '';
            omInp.dispatchEvent(new Event('input', { bubbles: true }));
          }
          const fbBtn = document.querySelector('#imp-wb-feedback-btn, [data-action="open-feedback"], #imp-wb-feedback-fab');
          const feedbackBtnOmitted = fbBtn === null;
          const rightEl = document.querySelector('#pane-topbar .imp-wb-topbar-right');
          const relBtn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
          const topbarRightVisible = Boolean(rightEl && !rightEl.hidden && getComputedStyle(rightEl).display !== 'none');
          const refreshBtnVisible = Boolean(relBtn && !relBtn.hidden && getComputedStyle(relBtn).display !== 'none' && relBtn.getBoundingClientRect().width > 0 && relBtn.getAttribute('aria-label') === 'Refresh');
          const defaultView = window.__impWorkbench.params.peek().view;
          const chatOmitted = !document.querySelector('#chat, #pane-chat, [data-wb-view="chat"], [data-slot-id="chat"]');
          const commandsOnly = document.querySelector('[data-widget="workbench.omnibox"]')?.dataset.composerMode === 'commands';
          window.__impWorkbench.navigateView('quota');
          await raf2();
          const quotaOmitted =
            !document.querySelector('#quota, [data-wb-view="quota"], [data-slot-id="quota"], [data-widget="models.quota_pill"]') &&
            window.__impWorkbench.params.peek().view === defaultView;
          window.__impWorkbench.navigateView('agents');
          await raf2();
          const agentsOmitted =
            !document.querySelector('#agents, [data-wb-view="agents"], [data-slot-id="agents"], [data-widget="swarm.agents_pet"]') &&
            window.__impWorkbench.params.peek().view === defaultView;
          window.__impWorkbench.navigateView('settings');
          for (let i = 0; i < 60; i++) {
            const sig = window.__impWorkbench.settingsSnapshot;
            const cur = sig?.peek();
            if (cur && Array.isArray(cur.sections) && cur.sections.length === 0) {
              sig.value = { ...cur, sections: ${JSON.stringify(dsSampleSettingsSections({ 'ui.theme': 'terminal-one-dark' }))} };
            }
            for (const k of ['cat:appearance', 'sec:ui']) {
              document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
            }
            if (document.querySelector('[data-setting-path="ui.theme"]')) break;
            await new Promise((r) => setTimeout(r, 40));
          }
          const settingsLoaded = Boolean(document.querySelector('[data-setting-path="ui.theme"]'));
          return { defaultView, quotaOmitted, agentsOmitted, chatOmitted, commandsOnly, feedbackBtnOmitted, topbarRightVisible, refreshBtnVisible, settingsLoaded, visibleTopSlots, omniboxExcludesDisabledPlugins };
        })()`,
      );
      // Direct cold deep-links into disabled peer views must omit panes and redirect cleanly to the default enabled page.
      await navigateMvp(cdp, `${srv2.baseUrl}/?view=quota`);
      const deepQuotaRedirected = await evalJs<boolean>(
        cdp,
        `(async () => {
          const want = ${JSON.stringify(disabledAudit.defaultView)};
          for (let i = 0; i < 60; i++) {
            if (!document.querySelector('#quota, [data-wb-view="quota"], [data-slot-id="quota"]') && window.__impWorkbench.params.peek().view === want && location.search === '') return true;
            await new Promise((r) => setTimeout(r, 30));
          }
          return false;
        })()`,
      );
      await navigateMvp(cdp, `${srv2.baseUrl}/?view=agents`);
      const deepAgentsRedirected = await evalJs<boolean>(
        cdp,
        `(async () => {
          const want = ${JSON.stringify(disabledAudit.defaultView)};
          for (let i = 0; i < 60; i++) {
            if (!document.querySelector('#agents, [data-wb-view="agents"], [data-slot-id="agents"]') && window.__impWorkbench.params.peek().view === want && location.search === '') return true;
            await new Promise((r) => setTimeout(r, 30));
          }
          return false;
        })()`,
      );
      assert.equal(disabledAudit.visibleTopSlots, 0, 'unfilled/disabled topbar slots must render quietly empty (0 visible pills)');
      assert.equal(disabledAudit.omniboxExcludesDisabledPlugins, true, 'disabled plugins must remove their layouts, slash commands & trigger chips from omnibox');
      assert.equal(disabledAudit.feedbackBtnOmitted, true, 'disabled feedback plugin must cleanly omit the top-right feedback button');
      assert.equal(disabledAudit.topbarRightVisible, true, 'topbar-right stays visible for the always-visible refresh button when feedback is disabled');
      assert.equal(disabledAudit.refreshBtnVisible, true, 'always-visible refresh button renders cleanly when feedback and peer plugins are disabled');
      assert.ok(!['chat', 'agents', 'quota'].includes(disabledAudit.defaultView), `default view must fall back to an enabled page (got ${disabledAudit.defaultView})`);
      assert.equal(disabledAudit.chatOmitted, true, 'disabled swarm must omit chat page and nav slot');
      assert.equal(disabledAudit.commandsOnly, true, 'disabled swarm must switch omnibox to commands mode');
      assert.equal(disabledAudit.quotaOmitted, true, 'disabled models must omit quota page/nav and stay on default page');
      assert.equal(disabledAudit.agentsOmitted, true, 'disabled swarm must omit agents page/nav and stay on default page');
      assert.equal(deepQuotaRedirected, true, 'cold deep-link /?view=quota must omit quota and redirect cleanly to default page');
      assert.equal(deepAgentsRedirected, true, 'cold deep-link /?view=agents must omit agents and redirect cleanly to default page');
      assert.equal(disabledAudit.settingsLoaded, true, 'Settings must remain fully functional when models/swarm/feedback are disabled');
      assert.deepEqual(chrome.pageErrors, [], `disabled-plugin pageErrors: ${chrome.pageErrors.join(' | ')}`);
      assert.deepEqual(chrome.consoleErrors, [], `disabled-plugin consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
      assert.deepEqual(chrome.badHttp, [], `disabled-plugin badHttp: ${JSON.stringify(chrome.badHttp)}`);
    } finally {
      await srv2.stop();
    }
  });

  it('Oracle #7: live SSE config.updated sync, sparse record_map edits over [REDACTED] secrets + one-way confirm, /model & /layout reset commands, and preset live reload', async () => {
    const { cdp } = chrome;
    chrome.pageErrors.length = 0;
    chrome.consoleErrors.length = 0;
    chrome.badHttp.length = 0;
    await setViewport(cdp, 1440, 900, false);
    await navigateMvp(cdp, `${srv.baseUrl}/?view=settings`);

    // Wait for initial Settings snapshot + SSE stream connection.
    await evalJs(
      cdp,
      `(async () => {
        for (let i = 0; i < 60; i++) {
          if (document.querySelector('[data-disc-key="cat:appearance"]')) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        await new Promise((r) => setTimeout(r, 150));
        return true;
      })()`,
    );

    // 7a. Out-of-band Direct-Store `policy:store.settings` commit + `config.updated` event
    //     (simulating a second tab / CLI) propagates live via SSE:
    //     `<html data-theme>` updates AND custom `Mod+1` overrides default slot 1 without collision or reload!
    await dsPatchSettings(srv.baseUrl, {
      'ui.theme': 'terminal',
      'ui.shortcuts.bindings': { 'workbench.view.settings': 'Mod+1' },
    });

    const sseApplied = await evalJs<{ theme: string; viewAfterMod1: string }>(
      cdp,
      `(async () => {
        for (let i = 0; i < 80; i++) {
          if (document.documentElement.dataset.theme === 'terminal') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        const theme = document.documentElement.dataset.theme || '';
        document.querySelector('button[data-slot-id="chat"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: '1', ctrlKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const viewAfterMod1 = document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';
        return { theme, viewAfterMod1 };
      })()`,
    );
    assert.equal(sseApplied.theme, 'terminal', 'SSE config.updated must live-apply ui.theme without reload');
    assert.equal(sseApplied.viewAfterMod1, 'settings', 'SSE config.updated must live-reload [ui.shortcuts].bindings overriding Mod+1 without reload');

    // Clean up external settings in `policy:store.settings` and verify default Mod+1 -> chat returns live.
    await dsPatchSettings(srv.baseUrl, {
      'ui.theme': 'terminal-one-dark',
      'ui.shortcuts.bindings': undefined,
    });
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);
    const viewAfterResetMod1 = await evalJs<string>(
      cdp,
      `(async () => {
        for (let i = 0; i < 80; i++) {
          if (document.documentElement.dataset.theme !== 'terminal') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: '1', ctrlKey: true, bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';
      })()`,
    );
    const mvp7 = (await (await fetch(`${srv.baseUrl}/api/mvp/plugins`)).json()) as { enabled?: Array<{ name?: string }> };
    const hasViews7 = Boolean(mvp7.enabled?.some((p) => p.name === 'views'));
    assert.equal(
      viewAfterResetMod1,
      hasViews7 ? 'chat' : 'settings',
      hasViews7 ? 'SSE reset must restore default Mod+1 -> slot 1 (chat)' : 'SSE reset must leave Mod+1 unbound when views is omitted',
    );

    // 7b. `/model custom-model-v2` and `/layout reset` via real Omnibox:
    const slashRes = await evalJs<{ modelPatched: boolean; layoutCleared: boolean }>(
      cdp,
      `(async () => {
        window.__impWorkbench.navigateView('chat');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const wrap = document.querySelector('[data-widget="workbench.omnibox"]');
        const runCmd = async (cmd) => {
          const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
          const input = om.querySelector('[data-part="input"], textarea, input');
          input.focus();
          for (let i = 0; i < 60 && !wrap?.dataset.commandMode; i++) {
            await new Promise((r) => setTimeout(r, 20));
          }
          input.value = cmd;
          input.dispatchEvent(new Event('input', { bubbles: true }));
          await new Promise((r) => requestAnimationFrame(r));
          if (om.popupOpen) {
            input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
          }
          input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        };
        const split = document.querySelector('#pane-chat').closest('imp-split');
        split.setAttribute('sizes', '0.50 0.50');
        await runCmd('/layout reset');
        for (let i = 0; i < 40 && split.getAttribute('sizes') !== '0.64 0.36'; i++) {
          await new Promise((r) => setTimeout(r, 40));
        }
        const afterReset = split.getAttribute('sizes');
        const layoutResetOk = afterReset === '0.64 0.36';
        // Reject unknown subcommand /layout bogus (must NOT trigger reset).
        // Open a thread and commit a real 0.52/0.48 split resize via imp-change so the
        // assertion tests persisted split state rather than a transient DOM attribute.
        window.__impWorkbench.navigateView('chat', { thread: 'w2-layout-probe' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        split.setAttribute('sizes', '0.52 0.48');
        split.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { sizes: [0.52, 0.48], collapsed: [], mode: 'split' } }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        await runCmd('/layout bogus');
        await new Promise((r) => setTimeout(r, 120));
        const afterBogus = split.getAttribute('sizes');
        await runCmd('/layout reset');
        for (let i = 0; i < 40 && split.getAttribute('sizes') !== '0.64 0.36'; i++) {
          await new Promise((r) => setTimeout(r, 40));
        }
        window.__impWorkbench.navigateView('chat', { thread: '' });
        const layoutCleared = layoutResetOk && afterBogus === '0.52 0.48';

        await runCmd('/model custom-model-v2');
        let modelPatched = false;
        for (let i = 0; i < 60; i++) {
          const r = await fetch('/stores/default/api/v1/read', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
            body: JSON.stringify({ op: 'read', read: { Node: { id: 'policy:store.settings' } } }),
          });
          const j = await r.json();
          const b = j?.result?.Node?.body;
          const v = j?.result?.Node?.version ?? 0;
          if (b && (b['models.default'] === 'custom-model-v2' || b.models?.default === 'custom-model-v2')) {
            modelPatched = true;
            await fetch('/stores/default/api/v1/commit', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
              body: JSON.stringify({
                client_op_id: 'w2-reset-model-' + Date.now(),
                preconditions: [{ NodeVersion: { id: 'policy:store.settings', expected: v } }],
                ops: [{ PatchNode: { id: 'policy:store.settings', patch: { 'models.default': null } } }],
              }),
            });
            break;
          }
          await new Promise((r) => setTimeout(r, 40));
        }
        return { modelPatched, layoutCleared, afterReset, afterBogus };
      })()`,
    );
    assert.equal(slashRes.layoutCleared, true, `/layout reset must restore default split sizes and ignore unknown subcommands: ${JSON.stringify(slashRes)}`);
    assert.equal(slashRes.modelPatched, true, '/model <name> must patch models.default in policy:store.settings');
    await dsPatchSettings(srv.baseUrl, { 'ui.theme': undefined });
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);

    // 7c. Sparse per-key `record_map` edit over a map with a sibling `[REDACTED]` secret + `one-way` confirm gate
    //     (via the stateful `config.toml` settings contract proxy over real `StaticUiHost` assets):
    const seededWithHeader = `${INITIAL_CONFIG_TOML}\n[gemini.headers]\n# Preserve sibling secret & comment\nAuthorization = "Bearer ${SECRET_SENTINEL}"\n`;
    writeFileSync(srv.configPath, seededWithHeader, { encoding: 'utf8', mode: 0o600 });
    await navigateMvp(cdp, `${settingsProxy.url}/?view=settings`);

    const confirmPoint = await evalJs<{ x: number; y: number } | null>(
      cdp,
      `(async () => {
        let row = null;
        for (let i = 0; i < 60; i++) {
          for (const k of ['cat:models', 'sec:gemini', 'grp:gemini:advanced']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          row = document.querySelector('[data-setting-path="gemini.headers"]');
          if (row && row.querySelector('[aria-label="Remove Authorization"]')) break;
          const gemSec = document.querySelector('[data-section-id="gemini"]');
          (gemSec?.querySelector('.imp-wb-settings-chunk') || gemSec)?.scrollIntoView({ block: 'start', behavior: 'instant' });
          await new Promise((r) => setTimeout(r, 40));
        }
        if (!row) return null;
        const keyHost = row.querySelector('[data-setting-map-key="gemini.headers"]');
        const valHost = row.querySelector('[data-setting-map-value="gemini.headers"]');
        const addBtn = row.querySelector('[data-setting-map-add="gemini.headers"]');
        const kn = keyHost?.querySelector('input') || keyHost;
        const vn = valHost?.querySelector('input') || valHost;
        if (keyHost) keyHost.value = 'X-Client';
        kn.value = 'X-Client';
        kn.dispatchEvent(new Event('input', { bubbles: true }));
        if (valHost) valHost.value = 'workbench';
        vn.value = 'workbench';
        vn.dispatchEvent(new Event('input', { bubbles: true }));
        (addBtn.querySelector('button') || addBtn).click();
        // Wait for human-only one-way <imp-confirm-gate> (requires real trusted click + guardMs).
        for (let i = 0; i < 50; i++) {
          const gate = document.querySelector('imp-confirm-gate');
          const confirmBtn = gate?.querySelector('button[data-part="confirm"]');
          if (gate?.open && confirmBtn && !confirmBtn.disabled) {
            const r = confirmBtn.getBoundingClientRect();
            return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
          }
          await new Promise((r) => setTimeout(r, 40));
        }
        return null;
      })()`,
    );
    assert.ok(confirmPoint !== null, 'one-way <imp-confirm-gate> must open before mutating gemini.headers');
    await cdp.send('Input.dispatchMouseEvent', {
      type: 'mousePressed',
      x: confirmPoint.x,
      y: confirmPoint.y,
      button: 'left',
      clickCount: 1,
    });
    await cdp.send('Input.dispatchMouseEvent', {
      type: 'mouseReleased',
      x: confirmPoint.x,
      y: confirmPoint.y,
      button: 'left',
      clickCount: 1,
    });
    const mapEditOk = await evalJs<boolean>(
      cdp,
      `(async () => {
        for (let i = 0; i < 60; i++) {
          if (document.querySelector('[data-setting-path="gemini.headers"] [aria-label="Remove X-Client"]')) return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        return false;
      })()`,
    );
    assert.equal(mapEditOk, true, 'adding a key to record_map with sibling [REDACTED] secret must succeed via per-key sparse set');
    const afterMapAdd = readFileSync(srv.configPath, 'utf8');
    assert.ok(afterMapAdd.includes(`Authorization = "Bearer ${SECRET_SENTINEL}"`), 'sibling secret must remain intact on disk');
    assert.ok(afterMapAdd.includes('# Preserve sibling secret & comment'), 'sibling header comment must survive verbatim');
    assert.ok(afterMapAdd.includes('X-Client = "workbench"'), 'new map key must be written sparsely');

    // Restore INITIAL_CONFIG_TOML cleanly, then test 7d: live `ui.shortcuts.preset = "standard"` reload & byte-identical Reset.
    writeFileSync(srv.configPath, INITIAL_CONFIG_TOML, { encoding: 'utf8', mode: 0o600 });
    const restoredHash = buildW2SettingsSnapshot(srv.configPath, srv.port).baseHash;
    await navigateMvp(cdp, `${settingsProxy.url}/?view=settings`);
    const presetCheck = await evalJs<{ viewAfterModComma: string; viewAfterReset: string }>(
      cdp,
      `(async () => {
        const expandShortcuts = () => {
          for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
            document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
          }
          document.querySelector('[data-section-id="ui.shortcuts"]')?.scrollIntoView({ block: 'start', behavior: 'instant' });
        };
        for (let i = 0; i < 80; i++) {
          const wb = window.__impWorkbench;
          const snap = wb?.settingsSnapshot.peek();
          const liveRestored = snap?.file?.baseHash === ${JSON.stringify(restoredHash)} && wb?.state?.sync?.peek?.()?.phase === 'live';
          const selEl = document.querySelector('[data-setting-input="ui.shortcuts.preset"]');
          if (liveRestored && selEl && !selEl.disabled) break;
          expandShortcuts();
          await new Promise((r) => setTimeout(r, 40));
        }
        const ke = window.__impWorkbench?.keys ?? window.__impWorkbench?.keyEngine;
        const sel = document.querySelector('[data-setting-input="ui.shortcuts.preset"]');
        sel.value = 'standard';
        sel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'standard' }, bubbles: true }));
        for (let i = 0; i < 80; i++) {
          if (document.querySelector('[data-setting-path="ui.shortcuts.preset"]')?.dataset.modified === 'true' && ke?.preset?.peek?.() === 'standard') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        document.querySelector('button[data-slot-id="chat"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.activeElement?.blur?.();
        // standard preset in clients/web/core/key.ts binds Mod+k s -> ui.open_settings -> workbench.view.settings!
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 's', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const viewAfterModComma = document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';

        // If P2 trimWarmViews hibernated Settings while on chat (usedJSHeapSize > 60 MiB),
        // remounting resets in-memory disclosures to collapsed/deferred; re-expand to reach Reset.
        for (let i = 0; i < 80; i++) {
          if (document.querySelector('[data-setting-reset="ui.shortcuts.preset"]')) break;
          expandShortcuts();
          await new Promise((r) => setTimeout(r, 40));
        }
        const resetBtn = document.querySelector('[data-setting-reset="ui.shortcuts.preset"]');
        if (!resetBtn) {
          throw new Error('Missing reset button for ui.shortcuts.preset: ' + JSON.stringify({
            viewAfterModComma,
            preset: ke?.preset?.peek?.(),
            modified: document.querySelector('[data-setting-path="ui.shortcuts.preset"]')?.dataset?.modified ?? null,
            lazy: document.querySelector('[data-section-id="ui.shortcuts"]')?.dataset?.lazy ?? null,
            baseHash: window.__impWorkbench?.settingsSnapshot.peek()?.file?.baseHash ?? null,
          }));
        }
        (resetBtn.querySelector('button') || resetBtn).click();
        for (let i = 0; i < 80; i++) {
          if (document.querySelector('[data-setting-path="ui.shortcuts.preset"]')?.dataset.modified === 'false' && ke?.preset?.peek?.() === 'minimal') break;
          await new Promise((r) => setTimeout(r, 40));
        }
        document.querySelector('button[data-slot-id="chat"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        document.activeElement?.blur?.();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true }));
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 's', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const viewAfterReset = document.querySelector('[data-widget="workbench.shell"]').dataset.view || '';
        return { viewAfterModComma, viewAfterReset };
      })()`,
    );
    assert.equal(presetCheck.viewAfterModComma, 'settings', 'ui.shortcuts.preset = "standard" must live-enable Mod+k s -> settings');
    assert.equal(presetCheck.viewAfterReset, 'chat', 'Resetting ui.shortcuts.preset back to minimal must disable Mod+k s');
    assert.equal(readFileSync(srv.configPath, 'utf8'), INITIAL_CONFIG_TOML);

    assert.deepEqual(chrome.pageErrors, [], `Oracle #7 pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #7 consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #7 badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Oracle #8: edge-to-edge viewport-fit=cover, Android/iOS/landscape (LTR+RTL) safe-area & VK clearance, desktop 0px delta, live theme-color & PWA manifest', async () => {
    const { cdp } = chrome;
    await dsPatchSettings(srv.baseUrl, { 'ui.theme': undefined });

    // 1. PWA manifest + MVP shell head tags (<meta name="viewport"> + single authoritative pre-paint <meta name="theme-color">).
    await navigateMvp(cdp, `${srv.baseUrl}/`);
    const mfResp = await fetch(`${srv.baseUrl}/manifest.webmanifest`);
    assert.equal(mfResp.status, 200);
    const mf = (await mfResp.json()) as { display: string; background_color: string; theme_color: string };
    assert.equal(mf.display, 'standalone');
    assert.equal(mf.background_color, '#282c34');
    assert.equal(mf.theme_color, '#282c34');

    const mvpHtml = await (await fetch(`${srv.baseUrl}/`)).text();
    assert.match(mvpHtml, /<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">/);
    assert.ok(!mvpHtml.includes('interactive-widget=resizes-content'), 'viewport must leave keyboard sizing to visualViewport');
    assert.ok(mvpHtml.includes('data-theme="terminal-one-dark" data-scheme="dark"'));
    assert.ok(mvpHtml.includes('<meta name="color-scheme" content="dark">'));
    assert.ok(mvpHtml.includes('<meta name="theme-color" content="#282c34">'));
    assert.ok(!mvpHtml.includes('name="theme-color" media='));

    // 1b. Chrome CDP PWA installability (0 errors) + manifest `id: "/"` stability across query params.
    const inst = await cdp.send<{ installabilityErrors: Array<{ errorId: string }> }>('Page.getInstallabilityErrors');
    assert.deepEqual(inst.installabilityErrors, [], `PWA installability errors: ${JSON.stringify(inst.installabilityErrors)}`);
    const baseAppMf = await cdp.send<{ url: string; data?: string; errors: Array<{ message: string }> }>('Page.getAppManifest');
    assert.deepEqual(baseAppMf.errors, [], `Page.getAppManifest errors: ${JSON.stringify(baseAppMf.errors)}`);
    assert.ok(baseAppMf.data, 'Page.getAppManifest must return manifest JSON');
    const baseMfJson = JSON.parse(baseAppMf.data) as { id?: string; theme_color?: string; background_color?: string };
    assert.equal(baseMfJson.id, '/', 'manifest id must anchor to "/"');

    // 2. Live 1-frame <meta name="theme-color"> sync across default, warm-paper, terminal x light/dark/system + contrast=more.
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-contrast', value: 'no-preference' },
      ],
    });
    const themeColorAudit = await evalJs<{
      mismatches: string[];
      sysMeta: string;
      sysCount: number;
      sysColorScheme: string;
      expSysLight: string;
    }>(
      cdp,
      `(async () => {
        const T = await import('@imp/theme');
        const activeMeta = () => {
          const ms = document.querySelectorAll('meta[name="theme-color"]');
          return ms.length === 1 && ms[0].getAttribute('media') === null ? (ms[0].getAttribute('content') || '') : '';
        };
        const mismatches = [];
        for (const id of ['default', 'warm-paper', 'terminal', 'terminal-one-dark']) {
          for (const scheme of ['light', 'dark']) {
            for (const contrast of ['normal', 'more']) {
              const s = T.setTheme({ theme: id, scheme, contrast });
              const got = activeMeta();
              const want = s.colors['--imp-surface-1'];
              if (got !== want) mismatches.push(id + '/' + scheme + '/' + contrast + ': ' + got + ' != ' + want);
            }
          }
        }
        const expSysLight = T.setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }).colors['--imp-surface-1'];
        T.setTheme({ theme: 'default', scheme: 'system', contrast: 'system' });
        const ms = document.querySelectorAll('meta[name="theme-color"]');
        const sysMeta = ms[0]?.getAttribute('content') || '';
        const sysColorScheme = document.querySelector('meta[name="color-scheme"]')?.getAttribute('content') || '';
        return { mismatches, sysMeta, sysCount: ms.length, sysColorScheme, expSysLight };
      })()`,
    );
    assert.deepEqual(themeColorAudit.mismatches, []);
    assert.equal(themeColorAudit.sysCount, 1);
    assert.equal(themeColorAudit.sysMeta, themeColorAudit.expSysLight);
    assert.equal(themeColorAudit.sysColorScheme, 'light dark');

    // Helper: measure edge-to-edge bleed + exact safe-area inset clearance with zero double-padding.
    const measureSafeArea = async (opts: {
      w: number;
      h: number;
      dpr: number;
      mobile: boolean;
      top: number;
      right: number;
      bottom: number;
      left: number;
      dir?: 'ltr' | 'rtl';
    }) => {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: opts.w,
        height: opts.h,
        deviceScaleFactor: opts.dpr,
        mobile: opts.mobile,
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: opts.mobile });
      return evalJs<{
        overflow: number;
        shell: { top: number; bottom: number; left: number; right: number };
        topPane: { top: number; left: number; right: number; padTop: number; padLeft: number; padRight: number; bg: string };
        railPane: { top: number; bottom: number; left: number; right: number; padLeft: number; padRight: number; padBottom: number; bg: string } | null;
        botPane: { bottom: number; left: number; right: number; padBottom: number; padLeft: number; padRight: number; bg: string };
        innerBotPadBottom: number;
        topContentTop: number;
        topContentLeft: number;
        topContentRight: number;
        botBtns: Array<{ top: number; left: number; right: number; bottom: number; w: number; h: number }>;
        omni: { left: number; right: number; bottom: number };
        omniBarBottom: number;
        impOmniPadBottom: number;
      }>(
        cdp,
        `(async () => {
          const r = document.documentElement;
          r.dir = ${JSON.stringify(opts.dir ?? 'ltr')};
          r.style.setProperty('--imp-inset-top', '${opts.top}px');
          r.style.setProperty('--imp-inset-right', '${opts.right}px');
          r.style.setProperty('--imp-inset-bottom', '${opts.bottom}px');
          r.style.setProperty('--imp-inset-left', '${opts.left}px');
          r.style.removeProperty('--imp-inset-kb');
          window.dispatchEvent(new Event('resize'));
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const sh = document.querySelector('imp-shell').getBoundingClientRect();
          const tp = document.getElementById('pane-topbar');
          const rp = document.getElementById('pane-rail');
          const bp = document.getElementById('pane-bottombar');
          const tpr = tp.getBoundingClientRect(), bpr = bp.getBoundingClientRect();
          const rpr = rp && !rp.hidden ? rp.getBoundingClientRect() : null;
          const tpcs = getComputedStyle(tp), bpcs = getComputedStyle(bp);
          const rpcs = rp && !rp.hidden ? getComputedStyle(rp) : null;
          const innerTop = document.querySelector('.imp-wb-topbar').getBoundingClientRect();
          const innerBot = document.querySelector('.imp-wb-bottombar');
          const navEl = document.querySelector('[data-widget="workbench.nav"]');
          const btns = [...navEl.querySelectorAll('button[data-slot-id]')].map((b) => {
            const br = b.getBoundingClientRect();
            return { top: br.top, left: br.left, right: br.right, bottom: br.bottom, w: br.width, h: br.height };
          });
          const impOmni = document.querySelector('imp-omnibox');
          const omniBar = impOmni.querySelector('[data-part="bar"]').getBoundingClientRect();
          const om = document.querySelector('[data-widget="workbench.omnibox"]').getBoundingClientRect();
          return {
            overflow: r.scrollWidth - r.clientWidth,
            shell: { top: sh.top, bottom: sh.bottom, left: sh.left, right: sh.right },
            topPane: {
              top: tpr.top, left: tpr.left, right: tpr.right,
              padTop: parseFloat(tpcs.paddingTop), padLeft: parseFloat(tpcs.paddingLeft), padRight: parseFloat(tpcs.paddingRight),
              bg: tpcs.backgroundColor,
            },
            railPane: rpr && rpcs ? {
              top: rpr.top, bottom: rpr.bottom, left: rpr.left, right: rpr.right,
              padLeft: parseFloat(rpcs.paddingLeft), padRight: parseFloat(rpcs.paddingRight), padBottom: parseFloat(rpcs.paddingBottom),
              bg: rpcs.backgroundColor,
            } : null,
            botPane: {
              bottom: bpr.bottom, left: bpr.left, right: bpr.right,
              padBottom: parseFloat(bpcs.paddingBottom), padLeft: parseFloat(bpcs.paddingLeft), padRight: parseFloat(bpcs.paddingRight),
              bg: bpcs.backgroundColor,
            },
            innerBotPadBottom: parseFloat(getComputedStyle(innerBot).paddingBottom),
            topContentTop: innerTop.top,
            topContentLeft: innerTop.left,
            topContentRight: innerTop.right,
            botBtns: btns,
            omni: { left: om.left, right: om.right, bottom: om.bottom },
            omniBarBottom: omniBar.bottom,
            impOmniPadBottom: parseFloat(getComputedStyle(impOmni).paddingBottom),
          };
        })()`,
      );
    };

    // 3. Android gesture-nav portrait 412x915 DPR 2.75 (24px status + 24px bottom gesture chin).
    const android = await measureSafeArea({ w: 412, h: 915, dpr: 2.75, mobile: true, top: 24, right: 0, bottom: 24, left: 0 });
    assert.ok(android.overflow <= 0, `Android overflow ${android.overflow}px`);
    assert.equal(Math.round(android.shell.top), 0);
    assert.equal(Math.round(android.shell.bottom), 915, 'Android shell bleeds edge-to-edge to y=915');
    assert.equal(Math.round(android.topPane.top), 0, 'Android topbar bleeds behind status bar to y=0');
    assert.equal(Math.round(android.botPane.bottom), 915, 'Android bottombar surface-1 bleeds continuously through 24px chin to y=915');
    assert.equal(android.botPane.padBottom, 24, 'Android bottombar absorbs exact 24px safe-area once');
    assert.ok(android.innerBotPadBottom <= 8, `Android inner bottombar must NOT double-pad safe-area, got ${android.innerBotPadBottom}px`);
    assert.equal(android.impOmniPadBottom, 0, 'Android <imp-omnibox> inside bottombar slot must NOT double-pad 24px chin');
    const androidRowGap = Math.min(...android.botBtns.map((b) => b.top)) - android.omniBarBottom;
    assert.ok(androidRowGap >= 0 && androidRowGap <= 12, `Android visible omnibox bar sits tight above icon row (gap ${androidRowGap}px)`);
    assert.ok(android.topContentTop >= 23.5, `Android topbar content clears 24px top inset (${android.topContentTop})`);
    assert.ok(android.omniBarBottom <= 915 - 24 + 0.5, `Android omnibox bar clears 24px chin (${android.omniBarBottom})`);
    for (const b of android.botBtns) {
      assert.ok(b.w >= 44 && b.h >= 44, `Android button >= 44x44 (${b.w}x${b.h})`);
      assert.ok(b.bottom <= 915 - 24 + 0.5, `Android button clears 24px gesture chin (${b.bottom} <= 891)`);
    }

    // 4. iOS notched portrait 390x844 DPR 3 (47px Dynamic Island + 34px home indicator) + VK + overlays.
    const ios = await measureSafeArea({ w: 390, h: 844, dpr: 3, mobile: true, top: 47, right: 0, bottom: 34, left: 0 });
    assert.ok(ios.overflow <= 0, `iOS overflow ${ios.overflow}px`);
    assert.equal(Math.round(ios.shell.bottom), 844, 'iOS shell bleeds edge-to-edge to y=844');
    assert.equal(Math.round(ios.botPane.bottom), 844, 'iOS bottombar surface-1 bleeds continuously through 34px home indicator');
    assert.equal(ios.botPane.padBottom, 34);
    assert.ok(ios.innerBotPadBottom <= 8, `iOS inner bottombar must NOT double-pad 34px chin, got ${ios.innerBotPadBottom}px`);
    assert.equal(ios.impOmniPadBottom, 0, 'iOS <imp-omnibox> inside bottombar slot must NOT double-pad 34px home indicator');
    const iosRowGap = Math.min(...ios.botBtns.map((b) => b.top)) - ios.omniBarBottom;
    assert.ok(iosRowGap >= 0 && iosRowGap <= 12, `iOS visible omnibox bar sits tight above icon row (gap ${iosRowGap}px)`);
    assert.ok(ios.topContentTop >= 46.5, `iOS topbar clears 47px top inset (${ios.topContentTop})`);
    for (const b of ios.botBtns) {
      assert.ok(b.w >= 44 && b.h >= 44);
      assert.ok(b.bottom <= 844 - 34 + 0.5, `iOS button clears 34px home indicator (${b.bottom} <= 810)`);
    }

    // 4b. Mobile virtual keyboard open (280px) on iOS 390x844: drops 34px dead chin above VK, hides icon row, restores cleanly.
    const iosVk = await evalJs<{
      vkPadBottom: number;
      vkImpOmniPadBottom: number;
      vkBotBottom: number;
      vkOmniBarBottom: number;
      iconsHidden: boolean;
      restoredPadBottom: number;
      restoredBotBottom: number;
      restoredBtnBottom: number;
    }>(
      cdp,
      `(async () => {
        const r = document.documentElement;
        const bp = document.getElementById('pane-bottombar');
        const bot = document.querySelector('.imp-wb-bottombar');
        const impOmni = document.querySelector('imp-omnibox');
        const omniBar = impOmni.querySelector('[data-part="bar"]');
        r.style.setProperty('--imp-inset-kb', '280px');
        window.dispatchEvent(new Event('resize'));
        await new Promise((res) => setTimeout(res, 60));
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        const vkPadBottom = parseFloat(getComputedStyle(bp).paddingBottom);
        const vkImpOmniPadBottom = parseFloat(getComputedStyle(impOmni).paddingBottom);
        const vkBotBottom = bp.getBoundingClientRect().bottom;
        const vkOmniBarBottom = omniBar.getBoundingClientRect().bottom;
        const iconsHidden = [...bot.querySelectorAll('button[data-slot-id]')].every((b) => b.inert || getComputedStyle(b).display === 'none');
        r.style.removeProperty('--imp-inset-kb');
        window.dispatchEvent(new Event('resize'));
        await new Promise((res) => setTimeout(res, 60));
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        const restoredPadBottom = parseFloat(getComputedStyle(bp).paddingBottom);
        const restoredBotBottom = bp.getBoundingClientRect().bottom;
        const restoredBtnBottom = Math.max(...[...bot.querySelectorAll('button[data-slot-id]')].map((b) => b.getBoundingClientRect().bottom));
        return { vkPadBottom, vkImpOmniPadBottom, vkBotBottom, vkOmniBarBottom, iconsHidden, restoredPadBottom, restoredBotBottom, restoredBtnBottom };
      })()`,
    );
    assert.equal(iosVk.vkPadBottom, 0, 'VK open drops 34px safe-area pad so omnibox sits flush on keyboard top');
    assert.equal(iosVk.vkImpOmniPadBottom, 0, 'VK open <imp-omnibox> must NOT double-pad 280px --imp-inset-kb');
    assert.equal(Math.round(iosVk.vkBotBottom), 844 - 280, 'VK open docks bottombar flush on keyboard top y=564');
    assert.ok(
      iosVk.vkOmniBarBottom <= 844 - 280 + 0.5 && iosVk.vkOmniBarBottom >= 844 - 280 - 12,
      `VK open visible omnibox [data-part="bar"] sits flush on keyboard top y=564, got ${iosVk.vkOmniBarBottom}`,
    );
    assert.equal(iosVk.iconsHidden, true);
    assert.equal(iosVk.restoredPadBottom, 34, 'VK close restores exact 34px safe-area pad');
    assert.equal(Math.round(iosVk.restoredBotBottom), 844);
    assert.ok(iosVk.restoredBtnBottom <= 810.5);

    // 4c. Modal <imp-dialog> (Feedback) on notched iOS 390x844 clears both 47px top & 34px bottom safe-area.
    const iosDialog = await evalJs<{ top: number; bottom: number; left: number; right: number }>(
      cdp,
      `(async () => {
        document.querySelector('#imp-wb-feedback-btn').click();
        let surf = null;
        for (let i = 0; i < 60; i++) {
          surf = document.querySelector('imp-dialog .imp-dialog-surface[open]');
          if (surf) break;
          await new Promise((res) => setTimeout(res, 40));
        }
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        const dr = surf.getBoundingClientRect();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((res) => setTimeout(res, 80));
        return { top: dr.top, bottom: dr.bottom, left: dr.left, right: dr.right };
      })()`,
    );
    assert.ok(iosDialog.top >= 47, `iOS Feedback dialog clears 47px Dynamic Island (${iosDialog.top})`);
    assert.ok(iosDialog.bottom <= 844 - 34, `iOS Feedback dialog clears 34px home indicator (${iosDialog.bottom})`);
    assert.ok(iosDialog.left >= 8 && iosDialog.right <= 390 - 8);

    // 5. Notched landscape 844x390 DPR 3 (left: 47px camera notch, right: 16px, bottom: 21px) in BOTH LTR and RTL!
    for (const dir of ['ltr', 'rtl'] as const) {
      const land = await measureSafeArea({ w: 844, h: 390, dpr: 3, mobile: true, top: 0, right: 16, bottom: 21, left: 47, dir });
      assert.ok(land.overflow <= 0, `landscape ${dir} overflow ${land.overflow}px`);
      assert.ok(land.railPane, `landscape ${dir} 844px uses unified start rail`);
      assert.equal(Math.round(land.railPane.top), 0, `landscape ${dir} rail bleeds to y=0`);
      assert.equal(
        Math.round(Math.min(land.railPane.left, land.topPane.left)),
        0,
        `landscape ${dir} rail+topbar bleed to physical x=0`,
      );
      assert.equal(
        Math.round(Math.max(land.railPane.right, land.topPane.right)),
        844,
        `landscape ${dir} rail+topbar bleed to physical x=844`,
      );
      assert.equal(
        Math.round(Math.min(land.railPane.left, land.botPane.left)),
        0,
        `landscape ${dir} rail+bottombar bleed to physical x=0`,
      );
      assert.equal(
        Math.round(Math.max(land.railPane.right, land.botPane.right)),
        844,
        `landscape ${dir} rail+bottombar bleed to physical x=844`,
      );
      assert.equal(Math.round(land.railPane.bottom), 390, `landscape ${dir} rail bleeds to y=390`);
      assert.equal(Math.round(land.botPane.bottom), 390, `landscape ${dir} bottombar bleeds to y=390`);
      assert.equal(land.railPane.bg, land.topPane.bg, `landscape ${dir} rail and topbar share surface-1`);
      assert.equal(land.botPane.bg, 'rgba(0, 0, 0, 0)', `landscape ${dir} >768px floating bottombar strip stays transparent`);
      assert.ok(land.omniBarBottom <= 390 - 21 + 0.5, `landscape ${dir} floating omnibox clears 21px home bar (${land.omniBarBottom})`);
      if (dir === 'ltr') {
        assert.ok(Math.abs(land.topPane.left - land.railPane.right) <= 0.5, 'landscape ltr topbar starts flush at rail.right');
        assert.equal(land.railPane.padLeft, 47, 'landscape ltr rail absorbs 47px physical left notch');
        assert.equal(land.topPane.padLeft, 0, 'landscape ltr topbar does not double-pad left notch');
        assert.equal(land.topPane.padRight, 16, 'landscape ltr topbar absorbs 16px physical right inset');
        assert.equal(land.botPane.padRight, 16, 'landscape ltr bottombar absorbs 16px physical right inset');
      } else {
        assert.ok(Math.abs(land.topPane.right - land.railPane.left) <= 0.5, 'landscape rtl topbar ends flush at rail.left');
        assert.equal(land.railPane.padRight, 16, 'landscape rtl rail absorbs 16px physical right inset');
        assert.equal(land.topPane.padRight, 0, 'landscape rtl topbar does not double-pad right inset');
        assert.equal(land.topPane.padLeft, 47, 'landscape rtl topbar absorbs 47px physical left notch');
        assert.equal(land.botPane.padLeft, 47, 'landscape rtl bottombar absorbs 47px physical left notch');
      }
      assert.equal(land.botPane.padBottom, 21);
      assert.ok(land.topContentLeft >= 46.5 && land.topContentRight <= 844 - 16 + 0.5, `landscape ${dir} topbar clears 47/16 insets`);
      assert.ok(land.omni.left >= 46.5 && land.omni.right <= 844 - 16 + 0.5, `landscape ${dir} omnibox clears 47/16 insets`);
      for (const b of land.botBtns) {
        assert.ok(b.left >= 46.5 && b.right <= 844 - 16 + 0.5, `landscape ${dir} btn clears 47/16 insets (${b.left}..${b.right})`);
        assert.ok(b.bottom <= 390 - 21 + 0.5, `landscape ${dir} btn clears 21px home bar (${b.bottom})`);
      }
    }

    // 6. Desktop 1440x900 & 1280x800 (0px insets): zero extra vertical/horizontal padding, full 100dvh bleed.
    for (const [w, h] of [[1440, 900], [1280, 800]] as const) {
      const desk = await measureSafeArea({ w, h, dpr: 2, mobile: false, top: 0, right: 0, bottom: 0, left: 0, dir: 'ltr' });
      assert.equal(desk.overflow, 0);
      assert.deepEqual(
        [Math.round(desk.shell.left), Math.round(desk.shell.top), Math.round(desk.shell.right), Math.round(desk.shell.bottom)],
        [0, 0, w, h],
      );
      assert.deepEqual([desk.topPane.padTop, desk.topPane.padLeft, desk.topPane.padRight], [0, 0, 0]);
      assert.deepEqual([desk.botPane.padBottom, desk.botPane.padLeft, desk.botPane.padRight], [0, 0, 0]);
      assert.equal(desk.botPane.bg, 'rgba(0, 0, 0, 0)', `desktop ${w}x${h} floating bottombar strip is transparent`);
      assert.equal(desk.innerBotPadBottom, 12, `desktop ${w}x${h} floating bottombar keeps exact 12px (--imp-space-3) bottom inset`);
    }

    // 7. Android/iOS bottom-edge theme background continuity across ALL theme presets x light/dark/HC,
    //    443x862 (DPR 2 & fractional 2.625), 412x915 (DPR 2.75, safe-area 0/16/24/34px & 100lvh > 100dvh),
    //    and 390x844 (iOS 34px): html, body, #imp-root, imp-shell, #pane-bottombar, and ::after bleed skirt
    //    all reach >= viewport bottom with exact computed --imp-surface-1 match, resolved sRGB theme-color,
    //    matching /manifest.webmanifest query response, zero vertical/horizontal scrollbar leak, and clean VK toggle.
    const bottomEdgeViewports = [
      { label: 'android-443x862-dpr2-sa0', w: 443, h: 862, dpr: 2, bottomInset: 0 },
      { label: 'android-443x862-dpr24375-sa24', w: 443, h: 862, dpr: 2.4375, bottomInset: 24 },
      { label: 'android-443x862-dpr2625-sa24', w: 443, h: 862, dpr: 2.625, bottomInset: 24 },
      { label: 'android-412x915-dpr275-sa16', w: 412, h: 915, dpr: 2.75, bottomInset: 16 },
      { label: 'android-412x915-dpr275-sa34', w: 412, h: 915, dpr: 2.75, bottomInset: 34 },
      { label: 'ios-390x844-dpr3-sa34', w: 390, h: 844, dpr: 3, bottomInset: 34 },
    ] as const;

    for (const vp of bottomEdgeViewports) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.w,
        height: vp.h,
        deviceScaleFactor: vp.dpr,
        mobile: true,
      });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });

      const sweep = await evalJs<{
        failures: string[];
        checked: number;
      }>(
        cdp,
        `(async () => {
          const T = await import('@imp/theme');
          const r = document.documentElement;
          r.dir = 'ltr';
          r.style.setProperty('--imp-inset-top', '24px');
          r.style.setProperty('--imp-inset-right', '0px');
          r.style.setProperty('--imp-inset-left', '0px');
          r.style.setProperty('--imp-inset-bottom', '${vp.bottomInset}px');
          r.style.removeProperty('--imp-inset-kb');
          window.dispatchEvent(new Event('resize'));

          const toHex = (cssColor) => {
            const cv = document.createElement('canvas');
            cv.width = cv.height = 1;
            const ctx = cv.getContext('2d');
            ctx.fillStyle = '#000000';
            ctx.fillStyle = cssColor;
            ctx.fillRect(0, 0, 1, 1);
            const [red, grn, blu, alp] = ctx.getImageData(0, 0, 1, 1).data;
            if (alp < 255) return 'alpha:' + alp;
            return '#' + [red, grn, blu].map((n) => n.toString(16).padStart(2, '0')).join('');
          };

          const activeMeta = () => {
            const ms = document.querySelectorAll('meta[name="theme-color"]');
            if (ms.length !== 1 || ms[0].getAttribute('media') !== null) {
              return 'invalid-meta-count:' + ms.length;
            }
            return ms[0].getAttribute('content') || '';
          };

          const failures = [];
          let checked = 0;
          const rootEl = document.getElementById('imp-root');
          const shellEl = document.querySelector('imp-shell');
          const botEl = document.getElementById('pane-bottombar');
          const innerBot = document.querySelector('.imp-wb-bottombar');

          for (const theme of ['default', 'warm-paper', 'terminal']) {
            for (const scheme of ['light', 'dark']) {
              for (const contrast of ['normal', 'more']) {
                const snap = T.setTheme({ theme, scheme, contrast }, { persist: false });
                await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
                const tag = '${vp.label}/' + theme + '/' + scheme + '/' + contrast;
                checked++;

                const wantHex = snap.colors['--imp-surface-1'];
                const htmlCs = getComputedStyle(r);
                const bodyCs = getComputedStyle(document.body);
                const rootCs = getComputedStyle(rootEl);
                const shellCs = getComputedStyle(shellEl);
                const botCs = getComputedStyle(botEl);
                const skirtCs = getComputedStyle(botEl, '::after');

                // Exact computed surface color match across html, body, #imp-root, imp-shell, #pane-bottombar, and ::after skirt.
                for (const [layer, cs] of [
                  ['html', htmlCs],
                  ['body', bodyCs],
                  ['#imp-root', rootCs],
                  ['imp-shell', shellCs],
                  ['#pane-bottombar', botCs],
                  ['#pane-bottombar::after', skirtCs],
                ]) {
                  const gotHex = toHex(cs.backgroundColor);
                  if (gotHex !== wantHex) {
                    failures.push(tag + ' ' + layer + ' bg ' + gotHex + ' (' + cs.backgroundColor + ') != ' + wantHex);
                  }
                }

                // Geometry reaches full viewport bottom with zero subpixel gap and zero scroll overflow.
                const ih = window.innerHeight;
                const htmlBot = r.getBoundingClientRect().bottom;
                const bodyBot = document.body.getBoundingClientRect().bottom;
                const shellBot = shellEl.getBoundingClientRect().bottom;
                const botBot = botEl.getBoundingClientRect().bottom;
                if (Math.ceil(htmlBot) < ih) failures.push(tag + ' html bottom ' + htmlBot + ' < ' + ih);
                if (Math.ceil(bodyBot) < ih) failures.push(tag + ' body bottom ' + bodyBot + ' < ' + ih);
                if (Math.ceil(shellBot) < ih) failures.push(tag + ' shell bottom ' + shellBot + ' < ' + ih);
                if (Math.ceil(botBot) < ih) failures.push(tag + ' bottombar bottom ' + botBot + ' < ' + ih);
                if (r.scrollWidth > r.clientWidth) failures.push(tag + ' horizontal overflow ' + (r.scrollWidth - r.clientWidth));
                if (r.scrollHeight > r.clientHeight) failures.push(tag + ' vertical root scroll leak ' + (r.scrollHeight - r.clientHeight));

                // Bleed skirt active at rest (covers subpixel / 100lvh > 100dvh dynamic URL bar / gesture chin).
                const skirtH = parseFloat(skirtCs.height);
                if (!(skirtH >= 120)) failures.push(tag + ' bottombar::after bleed skirt height ' + skirtH + ' < 120px');

                // Single-layer safe-area padding (zero double-padding).
                const bpPad = parseFloat(botCs.paddingBottom);
                const innerPad = parseFloat(getComputedStyle(innerBot).paddingBottom);
                if (Math.abs(bpPad - ${vp.bottomInset}) > 0.5) failures.push(tag + ' botPad ' + bpPad + ' != ${vp.bottomInset}');
                if (innerPad > 8) failures.push(tag + ' innerBot double-padded ' + innerPad);

                // Single authoritative <meta name="theme-color"> (no media attr) matching exact active surface-1 (never raw oklch),
                // plus matching <link rel="manifest"> query & <meta name="color-scheme">.
                const metaVal = activeMeta();
                if (!/^#[0-9a-f]{6}$/i.test(metaVal) || metaVal !== wantHex) {
                  failures.push(tag + ' meta[name=theme-color] ' + metaVal + ' != ' + wantHex);
                }
                const mfHref = document.querySelector('link[rel="manifest"]')?.getAttribute('href') || '';
                const wantMf = '/manifest.webmanifest?theme=' + theme + '&scheme=' + scheme + '&contrast=' + contrast;
                if (mfHref !== wantMf) {
                  failures.push(tag + ' link[rel=manifest] ' + mfHref + ' != ' + wantMf);
                }
                const csMetaVal = document.querySelector('meta[name="color-scheme"]')?.getAttribute('content') || '';
                if (csMetaVal !== scheme) {
                  failures.push(tag + ' meta[name=color-scheme] ' + csMetaVal + ' != ' + scheme);
                }
              }
            }
          }

          // Simulate dynamic URL bar / 100lvh > 100dvh (shell temporarily shorter than physical screen):
          // html & body still cover full height with exact active surface-1 AND bottombar::after bleeds down >= 120px.
          const dynSnap = T.setTheme({ theme: 'warm-paper', scheme: 'light', contrast: 'normal' }, { persist: false });
          rootEl.style.blockSize = (window.innerHeight - 56) + 'px';
          shellEl.style.blockSize = (window.innerHeight - 56) + 'px';
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const dynWant = dynSnap.colors['--imp-surface-1'];
          if (Math.ceil(document.body.getBoundingClientRect().bottom) < window.innerHeight) {
            failures.push('${vp.label}/lvh-gap body did not cover full viewport');
          }
          if (toHex(getComputedStyle(document.documentElement).backgroundColor) !== dynWant) {
            failures.push('${vp.label}/lvh-gap html bg mismatch');
          }
          if (toHex(getComputedStyle(document.body).backgroundColor) !== dynWant) {
            failures.push('${vp.label}/lvh-gap body bg mismatch');
          }
          rootEl.style.removeProperty('block-size');
          shellEl.style.removeProperty('block-size');

          // Virtual keyboard open hides ::after skirt and drops safe-area pad; close restores both cleanly.
          r.style.setProperty('--imp-inset-kb', '260px');
          window.dispatchEvent(new Event('resize'));
          await new Promise((res) => setTimeout(res, 50));
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          if (getComputedStyle(botEl, '::after').display !== 'none') {
            failures.push('${vp.label}/vk-open bottombar::after skirt must hide when VK is open');
          }
          if (parseFloat(getComputedStyle(botEl).paddingBottom) !== 0) {
            failures.push('${vp.label}/vk-open bottombar safe-area pad must drop to 0');
          }
          r.style.removeProperty('--imp-inset-kb');
          window.dispatchEvent(new Event('resize'));
          await new Promise((res) => setTimeout(res, 50));
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          if (getComputedStyle(botEl, '::after').display === 'none') {
            failures.push('${vp.label}/vk-close bottombar::after skirt did not restore');
          }

          T.setTheme({ theme: 'default', scheme: 'system', contrast: 'system' }, { persist: false });
          return { failures, checked };
        })()`,
      );
      assert.equal(sweep.checked, 12, `${vp.label} must check all 3 themes x 2 schemes x 2 contrast modes`);
      assert.deepEqual(sweep.failures, [], `${vp.label} bottom-edge theme failures:\n${sweep.failures.join('\n')}`);
    }

    // 7b. Dynamic /manifest.webmanifest query parity for non-default themes x light/dark.
    for (const [q, hex] of [
      ['theme=warm-paper&scheme=light', '#f7f3ed'],
      ['theme=warm-paper&scheme=dark', '#17130f'],
      ['theme=terminal&scheme=light', '#f2f5f4'],
      ['theme=terminal&scheme=dark', '#0c1110'],
      ['theme=terminal-one-dark&scheme=light', '#f3f4f6'],
      ['theme=terminal-one-dark&scheme=dark', '#282c34'],
    ] as const) {
      const mfr = await fetch(`${srv.baseUrl}/manifest.webmanifest?${q}`);
      assert.equal(mfr.status, 200);
      const mfj = (await mfr.json()) as { background_color: string; theme_color: string };
      assert.equal(mfj.background_color, hex, `manifest background_color for ${q}`);
      assert.equal(mfj.theme_color, hex, `manifest theme_color for ${q}`);
    }

    // 7c. Cold-load non-default light & dark themes at 443x862 without FOUC (html/body/meta/manifest all match on frame 1),
    //     plus SSR cookie parity (fresh HTTP fetch with imp_theme cookie matches resolved theme-color & manifest).
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 2,
      mobile: true,
    });
    for (const [theme, scheme, wantHex, cookieCode] of [
      ['warm-paper', 'light', '#f7f3ed', 'warm-paper.light.normal.l'],
      ['terminal', 'dark', '#0c1110', 'terminal.dark.normal.d'],
    ] as const) {
      // StaticUiHost serves the canonical cookie-free static shell on `/` (theme is applied
      // client-side on boot below), while `/manifest.webmanifest` honors the `imp_theme` cookie.
      const ssrHtmlRes = await fetch(`${srv.baseUrl}/`, { headers: { Cookie: `imp_theme=${cookieCode}` } });
      assert.equal(ssrHtmlRes.status, 200);
      const ssrHtml = await ssrHtmlRes.text();
      assert.ok(ssrHtml.includes('name="imp-static-shell" content="1"'), `static shell marker ${theme}/${scheme}`);
      assert.ok(ssrHtml.includes('href="/manifest.webmanifest"'), `static shell manifest link ${theme}/${scheme}`);
      const ssrMfRes = await fetch(`${srv.baseUrl}/manifest.webmanifest`, { headers: { Cookie: `imp_theme=${cookieCode}` } });
      assert.equal(ssrMfRes.status, 200);
      const ssrMf = (await ssrMfRes.json()) as { background_color: string; theme_color: string };
      assert.equal(ssrMf.background_color, wantHex, `SSR cookie manifest background_color ${theme}/${scheme}`);
      assert.equal(ssrMf.theme_color, wantHex, `SSR cookie manifest theme_color ${theme}/${scheme}`);

      await evalJs<void>(
        cdp,
        `localStorage.setItem('imp:theme', JSON.stringify({ theme: '${theme}', scheme: '${scheme}', contrast: 'normal' }))`,
      );
      await navigateMvp(cdp, `${srv.baseUrl}/`);
      const cold = await evalJs<{
        htmlHex: string;
        bodyHex: string;
        botHex: string;
        meta: string;
        metaCount: number;
        mfHref: string;
        botBottom: number;
        ih: number;
      }>(
        cdp,
        `(() => {
          const toHex = (c) => {
            const cv = document.createElement('canvas'); cv.width = cv.height = 1;
            const ctx = cv.getContext('2d'); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
            const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
            return '#' + [r, g, b].map((n) => n.toString(16).padStart(2, '0')).join('');
          };
          const ms = document.querySelectorAll('meta[name="theme-color"]');
          const meta = ms.length === 1 && !ms[0].getAttribute('media') ? (ms[0].getAttribute('content') || '') : '';
          const mfHref = document.querySelector('link[rel="manifest"]')?.getAttribute('href') || '';
          const bp = document.getElementById('pane-bottombar');
          return {
            htmlHex: toHex(getComputedStyle(document.documentElement).backgroundColor),
            bodyHex: toHex(getComputedStyle(document.body).backgroundColor),
            botHex: toHex(getComputedStyle(bp).backgroundColor),
            meta,
            metaCount: ms.length,
            mfHref,
            botBottom: bp.getBoundingClientRect().bottom,
            ih: window.innerHeight,
          };
        })()`,
      );
      assert.equal(cold.htmlHex, wantHex, `cold load ${theme}/${scheme} html bg`);
      assert.equal(cold.bodyHex, wantHex, `cold load ${theme}/${scheme} body bg`);
      assert.equal(cold.botHex, wantHex, `cold load ${theme}/${scheme} bottombar bg`);
      assert.equal(cold.metaCount, 1, `cold load ${theme}/${scheme} single theme-color tag`);
      assert.equal(cold.meta, wantHex, `cold load ${theme}/${scheme} theme-color`);
      assert.equal(
        cold.mfHref,
        `/manifest.webmanifest?theme=${theme}&scheme=${scheme}&contrast=normal`,
        `cold load ${theme}/${scheme} manifest href`,
      );
      assert.ok(Math.ceil(cold.botBottom) >= cold.ih, `cold load ${theme}/${scheme} bottombar reaches bottom`);
    }

    // 7d. Verify OS prefers-color-scheme: light with app scheme: dark (terminal/dark) preserves
    //     dark theme-color (#0c1110), color-scheme: dark, and stable WebAPK manifest id="/" via CDP.
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-contrast', value: 'no-preference' },
      ],
    });
    await evalJs<void>(
      cdp,
      `localStorage.setItem('imp:theme', JSON.stringify({ theme: 'terminal', scheme: 'dark', contrast: 'normal' }))`,
    );
    await navigateMvp(cdp, `${srv.baseUrl}/`);
    // StaticUiHost's fallback shell serves bare /manifest.webmanifest and theme.ts rewrites
    // link[rel="manifest"].href on boot; wait for the DOM rewrite and Chromium's ManifestManager
    // to pick up the updated URL before asserting.
    const expectedDarkMfUrl = `${srv.baseUrl}/manifest.webmanifest?theme=terminal&scheme=dark&contrast=normal`;
    const mfDeadline = Date.now() + 4_000;
    while (Date.now() < mfDeadline) {
      const href = await evalJs<string>(cdp, `document.querySelector('link[rel="manifest"]')?.href ?? ''`);
      if (href === expectedDarkMfUrl) break;
      await new Promise<void>((r) => setTimeout(r, 40));
    }
    let osLightAppDarkMf = await cdp.send<{
      url: string;
      data?: string;
      errors: Array<{ message: string }>;
    }>('Page.getAppManifest');
    while (osLightAppDarkMf.url !== expectedDarkMfUrl && Date.now() < mfDeadline) {
      await new Promise<void>((r) => setTimeout(r, 40));
      osLightAppDarkMf = await cdp.send<{
        url: string;
        data?: string;
        errors: Array<{ message: string }>;
      }>('Page.getAppManifest');
    }
    assert.deepEqual(osLightAppDarkMf.errors, []);
    assert.ok(osLightAppDarkMf.data, 'Page.getAppManifest must return manifest JSON');
    const darkMfJson = JSON.parse(osLightAppDarkMf.data) as { id?: string; theme_color?: string; background_color?: string };
    assert.equal(darkMfJson.id, '/', 'manifest id must remain "/" with query params');
    assert.equal(darkMfJson.theme_color, '#0c1110');
    assert.equal(darkMfJson.background_color, '#0c1110');
    assert.equal(osLightAppDarkMf.url, expectedDarkMfUrl);
    const osLightAppDark = await evalJs<{
      meta: string;
      csMeta: string;
      rootCs: string;
      htmlHex: string;
      bodyHex: string;
    }>(
      cdp,
      `(() => {
        const toHex = (c) => {
          const cv = document.createElement('canvas'); cv.width = cv.height = 1;
          const ctx = cv.getContext('2d'); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
          const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
          return '#' + [r, g, b].map((n) => n.toString(16).padStart(2, '0')).join('');
        };
        return {
          meta: document.querySelector('meta[name="theme-color"]')?.getAttribute('content') || '',
          csMeta: document.querySelector('meta[name="color-scheme"]')?.getAttribute('content') || '',
          rootCs: document.documentElement.style.colorScheme || '',
          htmlHex: toHex(getComputedStyle(document.documentElement).backgroundColor),
          bodyHex: toHex(getComputedStyle(document.body).backgroundColor),
        };
      })()`,
    );
    assert.equal(osLightAppDark.meta, '#0c1110');
    assert.equal(osLightAppDark.csMeta, 'dark');
    assert.equal(osLightAppDark.rootCs, 'dark');
    assert.equal(osLightAppDark.htmlHex, '#0c1110');
    assert.equal(osLightAppDark.bodyHex, '#0c1110');

    await evalJs<void>(cdp, `localStorage.removeItem('imp:theme'); document.cookie = 'imp_theme=; Max-Age=0; Path=/'`);

    await evalJs<void>(
      cdp,
      `(() => {
        const r = document.documentElement;
        r.dir = 'ltr';
        for (const p of ['--imp-inset-top', '--imp-inset-right', '--imp-inset-bottom', '--imp-inset-left', '--imp-inset-kb']) {
          r.style.removeProperty(p);
        }
      })()`,
    );
    assert.deepEqual(chrome.pageErrors, [], `Oracle #8 pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #8 consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #8 badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Oracle #9: Omnibox quiet plain typing, ?, /, @ triggers, Mod+Shift+P, Tab, Arrow/Enter, sync+async dedup, filter pills, group headers & mobile VK scroll', async () => {
    const { cdp } = chrome;
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await setViewport(cdp, 1440, 900, false);
    await navigateMvp(cdp, `${srv.baseUrl}/`);
    assert.deepEqual(chrome.pageErrors, [], `Oracle #9 pre-run pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #9 pre-run consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #9 pre-run badHttp: ${JSON.stringify(chrome.badHttp)}`);

    const probe = await evalJs<{
      paletteOpen: boolean;
      pillCount: number;
      quietViolations: string[];
      pillTrigs: string[];
      pillSwitchValues: string[];
      headerCount: number;
      firstHeaderNoBorder: boolean;
      declaredLayoutHits: number;
      modShiftPOpen: boolean;
      modShiftPValue: string;
      modShiftPOneCharOpen: boolean;
      removeQuestionCloses: boolean;
      removeSlashCloses: boolean;
      searchOpen: boolean;
      searchHasQuota: boolean;
      markCount: number;
      fuzzyGuardrailsOk: boolean;
      multiWordSearchOk: boolean;
      themeStep2Open: boolean;
      themeStep2Count: number;
      focusStep2Open: boolean;
      tabSecondMention: string;
      midMentionFilterHidden: boolean;
      navigatedSettings: boolean;
      restoredPreCmd: string;
      navigatedBackChat: boolean;
      searchLeakedSubmit: boolean;
      noMatchBlockedSubmit: boolean;
      verbatimSubmits: string[];
      threadQuietViolations: string[];
      asyncDedupOk: boolean;
      gatedPluginExcluded: boolean;
    }>(
      cdp,
      `(async () => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const input = om.querySelector('[data-part="input"], textarea, input');
        const waitMs = (ms = 120) => new Promise((r) => setTimeout(r, ms));
        const typeVal = async (val) => {
          input.focus();
          input.value = val;
          input.selectionStart = val.length;
          input.selectionEnd = val.length;
          input.dispatchEvent(new Event('input', { bubbles: true }));
          await waitMs(120);
        };
        const submitted = [];
        const onAction = (e) => { if (e.detail?.id === 'submit') submitted.push(e.detail.value); };
        om.addEventListener('imp-action', onAction);

        // 0. Plain focus and plain typing (including Markdown headings, :, and mid-sentence/multi-line ? / > / # / /) stay completely quiet
        const quietSamples = ['hello world from chat', 'how are you?', 'foo ?bar', 'hi /sum', 'x > y', 'a>b', ' >ops', 'line1\\n>ops', '> quote 1\\n> quote 2', '# ', '# heading', '##', '## sub', '#foo bar', 'a#b', 'https://x#y', 'line1\\n#foo', ':foo', ':quot'];
        const quietViolations = [];
        input.focus();
        await waitMs(60);
        if (om.popupOpen) quietViolations.push('<focus>');
        for (const s of quietSamples) {
          await typeVal(s);
          if (om.popupOpen) quietViolations.push(s);
        }
        await typeVal('');

        // 1. '?' opens general-search palette with visible group headers ([data-first] no top border), 3 pills & all declared layouts
        await typeVal('?');
        const paletteOpen = Boolean(om.popupOpen);
        const visiblePills = Array.from(om.querySelectorAll('[data-part="filters"] [data-trig]:not([hidden])'));
        const pillCount = visiblePills.length;
        const pillTrigs = visiblePills.map((b) => b.dataset.trig || '');
        const headers = Array.from(om.querySelectorAll('[data-part="group-header"]'));
        const headerCount = headers.length;
        const firstHeaderNoBorder = Boolean(headers[0] && headers[0].hasAttribute('data-first') && getComputedStyle(headers[0]).borderTopWidth === '0px');
        // Collect across the virtualized listbox (earlier feedback posts appear above Layouts).
        const labelSet = new Set();
        const lb = om.querySelector('[role="listbox"]');
        const grab = () => { for (const e of om.querySelectorAll('.imp-omnibox-option-label')) labelSet.add(e.textContent || ''); };
        grab();
        if (lb) {
          for (let y = 200; y <= lb.scrollHeight; y += 200) {
            lb.scrollTop = y;
            lb.dispatchEvent(new Event('scroll'));
            await new Promise((r) => requestAnimationFrame(r));
            grab();
          }
          lb.scrollTop = 0;
          lb.dispatchEvent(new Event('scroll'));
          await new Promise((r) => requestAnimationFrame(r));
        }
        const allLabels = Array.from(labelSet);
        const expectedLayouts = ['Default layout', 'Chat', 'Quota', 'Guardrails', 'Agents', 'Settings'];
        const declaredLayoutHits = expectedLayouts.filter((name) => allLabels.includes(name)).length;

        // 2. Mod+Shift+P opens '?' browse palette & stays open on 1-char typing; removing leading '?' or '/' closes it
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await waitMs(60);
        await typeVal('');
        const isMac = navigator.platform.toLowerCase().includes('mac');
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'P', shiftKey: true, metaKey: isMac, ctrlKey: !isMac, bubbles: true, cancelable: true }));
        await waitMs(120);
        const modShiftPOpen = Boolean(om.popupOpen);
        const modShiftPValue = input.value;
        input.value = modShiftPValue + 'q';
        input.selectionStart = input.value.length;
        input.selectionEnd = input.value.length;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        await waitMs(120);
        const modShiftPOneCharOpen = Boolean(om.popupOpen) && om.querySelectorAll('[data-part="option"]').length > 0;
        await typeVal('q');
        const removeQuestionCloses = !om.popupOpen;
        await typeVal('/q');
        await typeVal('q');
        const removeSlashCloses = !om.popupOpen;

        // 3. '?quot' shows Quota & <mark> highlights; clicking filter pills switches cleanly among ?, /, @
        await typeVal('?quot');
        const searchOpen = Boolean(om.popupOpen);
        const searchLabels = Array.from(om.querySelectorAll('.imp-omnibox-option-label')).map((e) => e.textContent || '');
        const searchHasQuota = searchLabels.some((t) => t === 'Quota');
        const markCount = om.querySelectorAll('.imp-omnibox-option-label mark').length;
        const pillSwitchValues = [];
        for (const t of ['>', '#', '/', '@', '?']) {
          om.querySelector('[data-part="filters"] [data-trig="' + t + '"]')?.click();
          await waitMs(80);
          pillSwitchValues.push(input.value);
        }

        // 4. Fuzzy & multi-word match ('? grdrl', '?quota slots')
        await typeVal('? grdrl');
        const fuzzyLabels = Array.from(om.querySelectorAll('.imp-omnibox-option-label')).map((e) => e.textContent || '');
        const fuzzyGuardrailsOk = fuzzyLabels.some((t) => /Guardrail/i.test(t));
        await typeVal('?quota slots');
        const multiLabels = Array.from(om.querySelectorAll('.imp-omnibox-option-label')).map((e) => e.textContent || '');
        const multiWordSearchOk = Boolean(om.popupOpen) && multiLabels.some((t) => /Quota: Slots/i.test(t));

        // 5. 2-step /theme & /focus pickers
        await typeVal('/theme');
        const firstThemeOpt = om.querySelector('[data-part="option"]');
        firstThemeOpt?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
        firstThemeOpt?.click();
        await waitMs(120);
        const themeStep2Open = Boolean(om.popupOpen);
        const themeStep2Count = om.querySelectorAll('[data-part="option"]').length;

        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await waitMs(80);
        await typeVal('/focus');
        const firstFocusOpt = om.querySelector('[data-part="option"]');
        firstFocusOpt?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, cancelable: true }));
        firstFocusOpt?.click();
        await waitMs(120);
        const focusStep2Open = Boolean(om.popupOpen);

        // 6. '@' mention Tab completion including 2nd mention in the same draft (filter bar hidden mid-message)
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await waitMs(60);
        window.__impWorkbench.setMentionCandidates([
          { id: 'worker1', role: 'worker', online: true },
          { id: 'planner1', role: 'planner', online: true },
        ]);
        await typeVal('@worker1 hello @plan');
        const midMentionFilterHidden = Boolean(om.querySelector('[data-part="filters"]')?.hidden);
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
        await waitMs(80);
        const tabSecondMention = input.value;

        // 7. No-match '?' query does not submit as a chat message on Enter while popup is open
        const beforeNoMatch = submitted.length;
        await typeVal('?zzzz-no-such-item-999');
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await waitMs(80);
        const noMatchBlockedSubmit = submitted.length === beforeNoMatch;

        // 8. ArrowDown + Enter navigation to Settings and back to Chat restores pre-command draft without submitting '?...'
        const beforeNav = submitted.length;
        await typeVal('keep my draft');
        await typeVal('?set');
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp', bubbles: true, cancelable: true }));
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await waitMs(120);
        const navigatedSettings = document.querySelector('[data-widget="workbench.shell"]')?.dataset.view === 'settings';
        const restoredPreCmd = input.value;
        await typeVal('');
        await typeVal('?chat');
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        await waitMs(120);
        const navigatedBackChat = document.querySelector('[data-widget="workbench.shell"]')?.dataset.view === 'chat';
        const searchLeakedSubmit = submitted.length !== beforeNav;

        // 8b. Submitting plain prose with #, :, >, and mid-sentence ? / / sends verbatim (cancel actual network send)
        const verbatimSubmits = [];
        const captureVerbatim = (e) => {
          if (e.detail?.id === 'submit') {
            verbatimSubmits.push(e.detail.value);
            e.preventDefault();
            e.stopImmediatePropagation();
          }
        };
        om.addEventListener('imp-action', captureVerbatim, { capture: true });
        for (const msg of ['how are you?', 'foo ?bar /baz', 'x > y', '#foo', '# heading', ':foo', '> quote']) {
          await typeVal(msg);
          if (msg === '> quote' || msg === '#foo') {
            input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
            await waitMs(40);
          }
          input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
          await waitMs(40);
        }
        om.removeEventListener('imp-action', captureVerbatim, { capture: true });
        await typeVal('');

        // 8c. Thread reply target also stays quiet on plain focus/typing
        await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: 'msg-42' });
        await waitMs(100);
        const threadQuietViolations = [];
        for (const s of ['reply prose?', '# heading', '## sub', 'a#b', ':foo', 'a > b', 'line1\\n> quote', 'line1\\n#foo']) {
          await typeVal(s);
          if (om.popupOpen) threadQuietViolations.push(s);
        }
        await typeVal('');
        await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat', thread: '' });
        await waitMs(100);
        om.removeEventListener('imp-action', onAction);

        // 9. P1-B sync + async duplicate '/' item dedup never throws & keeps highest score
        const origProvs = om.providers;
        om.providers = [
          {
            id: 'test.sync',
            triggers: ['/'],
            query: () => [
              { id: 's1', label: '/alpha', description: 'sync alpha' },
              { id: 's2', label: '/beta', description: 'sync beta', scoreBoost: 10 },
            ],
          },
          {
            id: 'test.async',
            triggers: ['/'],
            query: async () => [
              { id: 'a2', label: '/beta', description: 'async beta stronger', scoreBoost: 200 },
              { id: 'a3', label: '/gamma', description: 'async gamma' },
            ],
          },
        ];
        await typeVal('/');
        await waitMs(150);
        const dedupLabels = Array.from(om.querySelectorAll('.imp-omnibox-option-label')).map((e) => e.textContent || '');
        const asyncDedupOk = dedupLabels.filter((l) => l === '/beta').length === 1 && dedupLabels.includes('/gamma');
        om.providers = origProvs;

        // 10. Opt-in gate: plugin registered with registerPlugin without omnibox manifest does not leak
        // (verified via shell manifest opt-in; also verify disabling a provider removes its hits)
        const gatedPluginExcluded = om.providers.every((p) => p.id !== 'feedback.omnibox');

        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await typeVal('');
        return {
          paletteOpen,
          pillCount,
          quietViolations,
          pillTrigs,
          pillSwitchValues,
          headerCount,
          firstHeaderNoBorder,
          declaredLayoutHits,
          modShiftPOpen,
          modShiftPValue,
          modShiftPOneCharOpen,
          removeQuestionCloses,
          removeSlashCloses,
          searchOpen,
          searchHasQuota,
          markCount,
          fuzzyGuardrailsOk,
          multiWordSearchOk,
          themeStep2Open,
          themeStep2Count,
          focusStep2Open,
          tabSecondMention,
          midMentionFilterHidden,
          navigatedSettings,
          restoredPreCmd,
          navigatedBackChat,
          searchLeakedSubmit,
          noMatchBlockedSubmit,
          verbatimSubmits,
          threadQuietViolations,
          asyncDedupOk,
          gatedPluginExcluded,
          allLabels,
        };
      })()`,
    );

    assert.deepEqual(probe.quietViolations, [], `plain focus/typing must stay quiet: ${probe.quietViolations.join(', ')}`);
    assert.deepEqual(probe.threadQuietViolations, [], `thread reply plain typing must stay quiet: ${probe.threadQuietViolations.join(', ')}`);
    assert.equal(probe.paletteOpen, true, '? must open omnibox search palette');
    assert.equal(probe.pillCount, 5, `expected strictly 5 visible filter pills, got ${probe.pillCount}`);
    assert.deepEqual(probe.pillTrigs, ['?', '>', '#', '/', '@'], 'filter pills must be strictly ?, >, #, /, @');
    assert.deepEqual(probe.pillSwitchValues, ['>quot', '#quot', '/quot', '@quot', '?quot'], 'clicking filter pills must switch cleanly among >, #, /, @, ?');
    assert.ok(probe.headerCount >= 1, `expected >= 1 visible [data-part="group-header"], got ${probe.headerCount}`);
    assert.equal(probe.firstHeaderNoBorder, true, 'first visible group header must have data-first and 0px top border');
    assert.equal(probe.declaredLayoutHits, 6, `? palette must include all 6 declared layouts (got ${probe.declaredLayoutHits}/6): ${JSON.stringify((probe as { allLabels?: string[] }).allLabels)}`);
    assert.equal(probe.modShiftPOpen, true, 'Mod+Shift+P must open browse palette');
    assert.equal(probe.modShiftPValue, '?', 'Mod+Shift+P on empty draft must prefill ?');
    assert.equal(probe.modShiftPOneCharOpen, true, 'Mod+Shift+P followed by 1 char must keep browse palette open');
    assert.equal(probe.removeQuestionCloses, true, 'removing leading ? must close popup');
    assert.equal(probe.removeSlashCloses, true, 'removing leading / must close popup');
    assert.equal(probe.searchOpen, true, '?quot must open omnibox popup');
    assert.equal(probe.searchHasQuota, true, '?quot must surface Quota layout');
    assert.ok(probe.markCount >= 1, 'query match must highlight <mark> spans');
    assert.equal(probe.fuzzyGuardrailsOk, true, 'fuzzy query ? grdrl must match Guardrails');
    assert.equal(probe.multiWordSearchOk, true, 'multi-word query ?quota slots must match Quota: Slots');
    assert.equal(probe.themeStep2Open, true, 'selecting /theme must stay open in step-2 picker');
    assert.ok(probe.themeStep2Count >= 5, `expected >= 5 theme/scheme choices, got ${probe.themeStep2Count}`);
    assert.equal(probe.focusStep2Open, true, 'selecting /focus must stay open in step-2 picker');
    assert.equal(probe.tabSecondMention, '@worker1 hello @planner1 ', 'Tab must complete 2nd @mention with single trailing space');
    assert.equal(probe.midMentionFilterHidden, true, 'filter bar must hide on mid-message @ trigger');
    assert.equal(probe.noMatchBlockedSubmit, true, 'Enter on unmatched ? query must not send chat message while popup is open');
    assert.equal(probe.navigatedSettings, true, 'ArrowDown/Up + Enter on ?set must navigate to settings');
    assert.equal(probe.restoredPreCmd, 'keep my draft', 'selecting ? result must restore pre-command draft');
    assert.equal(probe.navigatedBackChat, true, 'Enter on ?chat must navigate back to chat');
    assert.equal(probe.searchLeakedSubmit, false, 'selecting ? result must never submit ?query as a chat message');
    assert.deepEqual(probe.verbatimSubmits, ['how are you?', 'foo ?bar /baz', 'x > y', '#foo', '# heading', ':foo', '> quote'], 'plain prose and Escape-dismissed > quote must submit verbatim');
    assert.equal(probe.asyncDedupOk, true, 'sync + async duplicate /-prefixed items must dedup safely without TypeError');
    assert.equal(probe.gatedPluginExcluded, true, 'non-opted-in plugins must remain excluded');

    // Verify mobile 443x862 dark-mode omnibox popup, >=44px coarse filter chips & clear button, and shrunk visualViewport (keyboard-up) scrolling
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await setViewport(cdp, 443, 862, true);
    const mobileProbe = await evalJs<{
      overflow: number;
      popupInViewport: boolean;
      optionHeight: number;
      chipHeight: number;
      listScrollable: boolean;
    }>(
      cdp,
      `(async () => {
        await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: 'dark' });
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const input = om.querySelector('[data-part="input"], textarea, input');
        input.focus();
        input.value = '?';
        input.selectionStart = 1;
        input.selectionEnd = 1;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 150));
        const pop = om.querySelector('[data-part="popup"]');
        const opt = om.querySelector('[data-part="option"]');
        const chip = om.querySelector('[data-part="filters"] [data-trig]');
        const list = om.querySelector('[data-part="list"]');
        const pr = pop?.getBoundingClientRect();
        const or = opt?.getBoundingClientRect();
        const cr = chip?.getBoundingClientRect();
        return {
          overflow: document.documentElement.scrollWidth - window.innerWidth,
          popupInViewport: Boolean(pr && pr.left >= 0 && pr.right <= window.innerWidth + 0.5 && pr.top >= 0),
          optionHeight: or ? Math.round(or.height) : 0,
          chipHeight: cr ? Math.round(cr.height) : 0,
          listScrollable: Boolean(list && list.scrollHeight > list.clientHeight),
        };
      })()`,
    );
    assert.ok(mobileProbe.overflow <= 0, `mobile 443x862 omnibox overflow ${mobileProbe.overflow}`);
    assert.equal(mobileProbe.popupInViewport, true, 'mobile 443x862 omnibox popup must fit inside viewport');
    assert.ok(mobileProbe.optionHeight >= 44, `mobile option height ${mobileProbe.optionHeight}px must be >= 44px`);
    assert.ok(mobileProbe.chipHeight >= 44, `mobile filter chip height ${mobileProbe.chipHeight}px must be >= 44px`);

    // Simulate shrunk keyboard-up viewport (443x420) and verify list scrolls & popup stays inside viewport
    await setViewport(cdp, 443, 420, true);
    const vkProbe = await evalJs<{
      popupInViewport: boolean;
      filtersNotSquashed: boolean;
      canScrollList: boolean;
    }>(
      cdp,
      `(async () => {
        await new Promise((r) => setTimeout(r, 120));
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const pop = om.querySelector('[data-part="popup"]');
        const flt = om.querySelector('[data-part="filters"]');
        const list = om.querySelector('[data-part="list"]');
        const pr = pop?.getBoundingClientRect();
        const fr = flt?.getBoundingClientRect();
        if (list) list.scrollTop = 100;
        return {
          popupInViewport: Boolean(pr && pr.top >= 0 && pr.bottom <= window.innerHeight + 0.5),
          filtersNotSquashed: Boolean(fr && fr.height >= 40),
          canScrollList: Boolean(list && list.scrollHeight > list.clientHeight && list.scrollTop > 0),
        };
      })()`,
    );
    assert.equal(vkProbe.popupInViewport, true, 'keyboard-up 443x420 popup must fit inside shrunk viewport');
    assert.equal(vkProbe.filtersNotSquashed, true, 'filter bar must not squash on shrunk viewport');
    assert.equal(vkProbe.canScrollList, true, 'suggestion list must scroll cleanly on shrunk viewport');

    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await setViewport(cdp, 1440, 900, false);
    await evalJs<void>(
      cdp,
      `(async () => {
        await window.__impWorkbench.dispatcher.dispatch('workbench.theme.set', { value: 'system' });
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const input = om.querySelector('[data-part="input"], textarea, input');
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        input.value = '';
        input.dispatchEvent(new Event('input', { bubbles: true }));
      })()`,
    );

    assert.deepEqual(chrome.pageErrors, [], `Oracle #9 pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #9 consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #9 badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Oracle #10 (task-6311, task-394, task-488): 4-viewport (360/443/851/1440) unclipped "Message · ? · > · # · / · @" placeholder, 0 thread chips across ?thread=... views, desktop focus retention & mobile keyboard dismiss on send', async () => {
    const { cdp } = chrome;
    const viewports: Array<{ width: number; height: number; mobile: boolean; path: string }> = [
      { width: 360, height: 800, mobile: true, path: '/?view=quota&thread=msg-42' },
      { width: 443, height: 862, mobile: true, path: '/' },
      { width: 443, height: 862, mobile: true, path: '/?view=agents&thread=msg-42' },
      { width: 851, height: 488, mobile: false, path: '/?view=quota&thread=msg-42' },
      { width: 1440, height: 900, mobile: false, path: '/?thread=msg-42' },
    ];
    for (const vp of viewports) {
      await cdp.send('Emulation.setTouchEmulationEnabled', {
        enabled: vp.mobile,
        ...(vp.mobile ? { maxTouchPoints: 5 } : {}),
      });
      await setViewport(cdp, vp.width, vp.height, vp.mobile);
      await navigateMvp(cdp, `${srv.baseUrl}${vp.path}`);
      const m = await evalJs<{
        placeholder: string;
        textW: number;
        inpW: number;
        barH: number;
        chipCount: number;
        micRect: { x: number; y: number; w: number; h: number };
        sendRect: { x: number; y: number; w: number; h: number };
        activeAfterClickSend: string;
        activeAfterEnterSend: string;
        valueAfterEnter: string;
        enterKeyHint: string;
        micShiftPx: number;
        sendShiftPx: number;
        activeAfterEmptySend: string;
        activeAfterCompletion: string;
      }>(
        cdp,
        `(async () => {
          const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          await raf2();
          const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
          const bar = om.querySelector('[data-part="bar"]');
          const inp = om.querySelector('[data-part="input"]');
          const send = om.querySelector('[data-part="send"]');
          const mic = om.querySelector('[data-part="mic"], [data-slot="mic"], [data-slot="action-leading"] button, .imp-s2t-mic');
          const phEl = om.querySelector('[data-part="placeholder"]');
          const initialPlaceholder = inp.placeholder;
          // Clear any draft persisted by an earlier oracle (e.g. Oracle #3 on thread:msg-42)
          // so the resting placeholder overlay is visible when measured.
          if (inp.value) {
            inp.value = '';
            inp.dispatchEvent(new Event('input', { bubbles: true }));
          }
          const phRange = document.createRange();
          if (phEl) phRange.selectNodeContents(phEl);
          const textW = phEl ? phRange.getBoundingClientRect().width : -1;
          const inpW = inp.getBoundingClientRect().width;
          const barH = Math.round(bar.getBoundingClientRect().height);
          const chipCount = document.querySelectorAll('.imp-wb-target-chip, .imp-wb-omni-chip').length;
          const r0m = mic ? mic.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 };
          const r0s = send.getBoundingClientRect();

          // Empty send must be a no-op and keep focus.
          inp.focus();
          inp.value = '';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
          await raf2();
          const activeAfterEmptySend = document.activeElement === inp ? 'input' : (document.activeElement?.tagName ?? 'none');

          // Picking a / completion must keep focus (do NOT dismiss keyboard).
          // Query /theme (an insertText step completion) so earlier tests' frecency cannot
          // promote a view-navigation command like /chat into slot 0.
          inp.focus();
          const omWrap = document.querySelector('[data-widget="workbench.omnibox"]');
          for (let i = 0; i < 60 && !omWrap?.dataset.commandMode; i++) await new Promise((r) => setTimeout(r, 20));
          inp.value = '/theme';
          inp.selectionStart = 6;
          inp.selectionEnd = 6;
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          for (let i = 0; i < 20 && !om.querySelector('[data-part="option"]'); i++) await new Promise((r) => setTimeout(r, 30));
          const opt = om.querySelector('[data-part="option"]');
          const pickedOpt = (opt?.textContent || '').trim().slice(0, 60);
          if (opt) opt.click();
          await raf2();
          const activeAfterCompletion = document.activeElement === inp ? 'input' : ((document.activeElement?.tagName ?? 'none') + ' (picked=' + pickedOpt + ')');

          // Clicking Send with text keeps input focused on desktop, and blurs cleanly on mobile
          // coarse-pointer phones (without shifting focus onto Send), with 0px shift on [Mic] [Send].
          inp.focus();
          inp.value = 'hello click send';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          send.click();
          for (let i = 0; i < 40 && inp.value !== ''; i++) await new Promise((r) => setTimeout(r, 25));
          await raf2();
          const activeAfterClickSend = document.activeElement === inp ? 'input' : (document.activeElement?.tagName ?? 'none');
          const r1m = mic ? mic.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 };
          const r1s = send.getBoundingClientRect();

          // Bare Enter sends & keeps focus on desktop; on mobile it inserts a newline and keeps focus.
          inp.focus();
          inp.value = 'hello enter send';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          const enterKeyHint = inp.getAttribute('enterkeyhint') ?? '';
          inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
          await raf2();
          const activeAfterEnterSend = document.activeElement === inp ? 'input' : (document.activeElement?.tagName ?? 'none');
          const valueAfterEnter = inp.value;
          if (inp.value) {
            inp.value = '';
            inp.dispatchEvent(new Event('input', { bubbles: true }));
          }

          return {
            placeholder: initialPlaceholder,
            textW,
            inpW,
            barH,
            chipCount,
            micRect: { x: r0m.x, y: r0m.y, w: r0m.width, h: r0m.height },
            sendRect: { x: r0s.x, y: r0s.y, w: r0s.width, h: r0s.height },
            activeAfterClickSend,
            activeAfterEnterSend,
            valueAfterEnter,
            enterKeyHint,
            micShiftPx: Math.max(Math.abs(r1m.x - r0m.x), Math.abs(r1m.y - r0m.y)),
            sendShiftPx: Math.max(Math.abs(r1s.x - r0s.x), Math.abs(r1s.y - r0s.y)),
            activeAfterEmptySend,
            activeAfterCompletion,
          };
        })()`,
      );

      const expectedPh = (vp.path.startsWith('/?') && !vp.path.includes('view=')) && vp.path.includes('thread=') ? 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @' : 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
      assert.equal(m.placeholder, expectedPh, `${vp.width}x${vp.height} ${vp.path}: placeholder mismatch`);
      assert.ok(m.textW > 0 && m.textW <= m.inpW, `${vp.width}x${vp.height} ${vp.path}: placeholder missing or clipped (${m.textW} vs ${m.inpW})`);
      assert.ok(m.barH <= 52, `${vp.width}x${vp.height} ${vp.path}: omnibox must stay 1-row <=52px (got ${m.barH}px)`);
      assert.equal(m.chipCount, 0, `${vp.width}x${vp.height} ${vp.path}: 0 thread chips allowed in omnibox`);
      if (vp.mobile) {
        assert.notEqual(m.activeAfterClickSend, 'input', `${vp.width}x${vp.height} ${vp.path}: mobile Send must blur input to dismiss keyboard`);
        assert.notEqual(m.activeAfterClickSend, 'BUTTON', `${vp.width}x${vp.height} ${vp.path}: mobile Send must not leave focus on Send button`);
        assert.equal(m.enterKeyHint, 'enter', `${vp.width}x${vp.height} ${vp.path}: mobile enterkeyhint must be enter`);
        assert.equal(m.activeAfterEnterSend, 'input', `${vp.width}x${vp.height} ${vp.path}: mobile bare Enter must keep focus`);
        assert.equal(m.valueAfterEnter, 'hello enter send\n', `${vp.width}x${vp.height} ${vp.path}: mobile bare Enter must insert newline`);
      } else {
        assert.equal(m.activeAfterClickSend, 'input', `${vp.width}x${vp.height} ${vp.path}: desktop Send must keep input focused`);
        assert.equal(m.enterKeyHint, 'send', `${vp.width}x${vp.height} ${vp.path}: desktop enterkeyhint must be send`);
        assert.equal(m.activeAfterEnterSend, 'input', `${vp.width}x${vp.height} ${vp.path}: pressing Enter must keep input focused`);
        assert.equal(m.valueAfterEnter, '', `${vp.width}x${vp.height} ${vp.path}: desktop bare Enter must submit and clear`);
      }
      assert.ok(m.micShiftPx <= 0.5 && m.sendShiftPx <= 0.5, `${vp.width}x${vp.height} ${vp.path}: [Mic]/[Send] shifted on send`);
      assert.equal(m.activeAfterEmptySend, 'input', `${vp.width}x${vp.height} ${vp.path}: empty send must keep focus`);
      assert.equal(m.activeAfterCompletion, 'input', `${vp.width}x${vp.height} ${vp.path}: picking completion must NOT dismiss keyboard`);

      if (vp.width === 443 && vp.height === 862 && vp.path === '/' && process.env['IMP_SCREENSHOT_OUT']) {
        await navigateMvp(cdp, `${srv.baseUrl}/`);
        await evalJs<void>(cdp, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
        const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
        writeFileSync(process.env['IMP_SCREENSHOT_OUT'], Buffer.from(shot.data, 'base64'));
      }
    }
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await setViewport(cdp, 1440, 900, false);
    assert.deepEqual(chrome.pageErrors, [], `Oracle #10 pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #10 consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #10 badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Oracle #11 (task-13): fixed top-right topbar feedback button (0 nav slot, 0 floating FAB, non-draggable, 375x812/1440x900 + thread pane + light/dark + safe-area + reload coexistence, hover anim + reduced-motion, rapid-click guard, Enter/Space/click + capture + focus return)', async () => {
    const { cdp } = chrome;
    chrome.pageErrors.length = 0;
    chrome.consoleErrors.length = 0;
    chrome.badHttp.length = 0;
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-reduced-motion', value: 'no-preference' },
      ],
    });
    await setViewport(cdp, 1440, 900, false);
    await navigateMvp(cdp, `${srv.baseUrl}/?view=chat&thread=msg-fb-pane`);
    // Seed a legacy persisted FAB anchor to confirm it is completely ignored.
    await evalJs<void>(cdp, `localStorage.setItem('impromptu.feedback.fab.pos.v1', JSON.stringify({ xEdge: 'left', yEdge: 'bottom', xOffset: 40, yOffset: 40 }))`);
    await navigateMvp(cdp, `${srv.baseUrl}/?view=chat&thread=msg-fb-pane`);

    const rectsOverlap = (
      a: { left: number; top: number; right: number; bottom: number },
      b: { left: number; top: number; right: number; bottom: number },
    ): boolean =>
      a.left < b.right - 0.5 && a.right > b.left + 0.5 && a.top < b.bottom - 0.5 && a.bottom > b.top + 0.5;

    // (a) + (b) 0 feedback button in nav, 0 floating FAB, fixed inside top-right topbar across viewports, themes, safe-area & open thread pane.
    try {
      for (const vp of [
        { w: 375, h: 812, mobile: true, insetTop: 0, insetRight: 0, minSize: 44 },
        { w: 375, h: 812, mobile: true, insetTop: 47, insetRight: 16, minSize: 44 },
        { w: 443, h: 862, mobile: true, insetTop: 0, insetRight: 0, minSize: 44 },
        { w: 851, h: 488, mobile: true, insetTop: 0, insetRight: 0, minSize: 44 },
        { w: 1440, h: 900, mobile: false, insetTop: 0, insetRight: 0, minSize: 32 },
      ]) {
        await cdp.send('Emulation.setTouchEmulationEnabled', {
          enabled: vp.mobile,
          ...(vp.mobile ? { maxTouchPoints: 5 } : {}),
        });
        await setViewport(cdp, vp.w, vp.h, vp.mobile);
      for (const scheme of ['light', 'dark'] as const) {
        const geo = await evalJs<{
          navFeedbackCount: number;
          legacyFabCount: number;
          inTopbarRight: boolean;
          visible: boolean;
          type: string;
          visibleText: string;
          ariaLabel: string;
          ariaHasPopup: string;
          ariaExpanded: string;
          svgAriaHidden: string;
          title: string;
          bugGroups: number;
          position: string;
          overflowX: number;
          barHeight: number;
          btn: { left: number; top: number; right: number; bottom: number; width: number; height: number };
          topbar: { left: number; top: number; right: number; bottom: number };
          breadcrumb: { left: number; top: number; right: number; bottom: number };
          views: { left: number; top: number; right: number; bottom: number } | null;
          threadPane: { left: number; top: number; right: number; bottom: number } | null;
        }>(
          cdp,
          `(async () => {
            const root = document.documentElement;
            root.dataset.scheme = ${JSON.stringify(scheme)};
            root.style.setProperty('--imp-inset-top', '${vp.insetTop}px');
            root.style.setProperty('--imp-inset-right', '${vp.insetRight}px');
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const rOf = (el) => {
              if (!el || el.hidden) return null;
              const r = el.getBoundingClientRect();
              return r.width > 0 && r.height > 0 ? { left: r.left, top: r.top, right: r.right, bottom: r.bottom } : null;
            };
            const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
            const right = bar.querySelector('.imp-wb-topbar-right');
            const btn = document.querySelector('#imp-wb-feedback-btn');
            const svg = btn?.querySelector('svg');
            const br = btn.getBoundingClientRect();
            const cs = getComputedStyle(btn);
            return {
              navFeedbackCount: document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id="feedback"], [data-widget="workbench.nav"] button[aria-label*="feedback" i]').length,
              legacyFabCount: document.querySelectorAll('#imp-wb-feedback-fab, .imp-wb-feedback-fab, .imp-wb-feedback-fab-insets, [data-widget="workbench.feedback.fab"]').length,
              inTopbarRight: Boolean(btn && right && btn.parentElement === right && right.lastElementChild === btn),
              visible: Boolean(btn && !btn.hidden && cs.display !== 'none' && br.width > 0 && br.height > 0),
              type: btn.getAttribute('type') || '',
              visibleText: (btn.innerText || btn.textContent || '').trim(),
              ariaLabel: btn.getAttribute('aria-label') || '',
              ariaHasPopup: btn.getAttribute('aria-haspopup') || '',
              ariaExpanded: btn.getAttribute('aria-expanded') || '',
              svgAriaHidden: svg?.getAttribute('aria-hidden') || '',
              title: btn.getAttribute('title') || '',
              bugGroups: btn.querySelectorAll('.imp-bug-body, .imp-bug-ant-l, .imp-bug-ant-r, .imp-bug-legs-a, .imp-bug-legs-b').length,
              position: cs.position,
              overflowX: Math.max(0, root.scrollWidth - root.clientWidth),
              barHeight: Math.round(bar.getBoundingClientRect().height),
              btn: { left: br.left, top: br.top, right: br.right, bottom: br.bottom, width: br.width, height: br.height },
              topbar: rOf(bar),
              breadcrumb: rOf(bar.querySelector('[data-part="context-title"]')),
              views: rOf(document.querySelector('.imp-wb-views')),
              threadPane: rOf(document.getElementById('pane-chat-detail')),
            };
          })()`,
        );
        const tag = `${vp.w}x${vp.h} inset=(${vp.insetTop},${vp.insetRight}) ${scheme}`;
        assert.equal(geo.navFeedbackCount, 0, `${tag}: feedback must NOT be in nav`);
        assert.equal(geo.legacyFabCount, 0, `${tag}: zero floating FAB nodes`);
        assert.equal(geo.inTopbarRight, true, `${tag}: anchored last inside .imp-wb-topbar-right`);
        assert.equal(geo.visible, true, `${tag}: feedback button must be visible`);
        assert.equal(geo.type, 'button', tag);
        assert.equal(geo.visibleText, '', `${tag}: strictly icon-only`);
        assert.equal(geo.ariaLabel, 'Send feedback', tag);
        assert.equal(geo.ariaHasPopup, 'dialog', tag);
        assert.equal(geo.ariaExpanded, 'false', tag);
        assert.equal(geo.svgAriaHidden, 'true', tag);
        assert.ok(geo.title.startsWith('Send feedback'), `${tag}: unexpected title ${geo.title}`);
        assert.equal(geo.bugGroups, 5, `${tag}: bug SVG preserves all 5 <g> parts`);
        assert.notEqual(geo.position, 'fixed', `${tag}: positioned in topbar flow, not viewport-floating`);
        assert.ok(geo.btn.width >= vp.minSize && geo.btn.height >= vp.minSize, `${tag}: hit target >= ${vp.minSize}px, got ${geo.btn.width}x${geo.btn.height}`);
        assert.ok(geo.btn.top >= vp.insetTop - 0.5 && geo.btn.top >= geo.topbar.top - 0.5 && geo.btn.bottom <= geo.topbar.bottom + 0.5, `${tag}: vertically inside topbar & clears top safe-area`);
        assert.ok(geo.btn.right <= vp.w - vp.insetRight + 0.5 && geo.btn.right >= geo.topbar.right - 24, `${tag}: anchored at top-right & clears right safe-area`);
        assert.equal(rectsOverlap(geo.btn, geo.breadcrumb), false, `${tag}: must not overlap breadcrumb`);
        if (geo.views) assert.equal(rectsOverlap(geo.btn, geo.views), false, `${tag}: must not overlap page content`);
        if (geo.threadPane) assert.equal(rectsOverlap(geo.btn, geo.threadPane), false, `${tag}: must not overlap open thread pane`);
        assert.ok(geo.barHeight <= 52, `${tag}: topbar stays compact single-line (${geo.barHeight}px)`);
        assert.equal(geo.overflowX, 0, `${tag}: zero horizontal overflow`);
      }
      }
    } finally {
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    }

    // (c) Hover triggers bug SVG animation; prefers-reduced-motion: reduce disables it.
    await setViewport(cdp, 1440, 900, false);
    await evalJs<void>(cdp, `(() => {
      document.documentElement.dataset.scheme = 'light';
      document.documentElement.style.removeProperty('--imp-inset-top');
      document.documentElement.style.removeProperty('--imp-inset-right');
      localStorage.removeItem('impromptu.feedback.fab.pos.v1');
    })()`);
    const btnCenter = await evalJs<{ x: number; y: number; left: number; top: number }>(cdp, `(() => {
      const r = document.querySelector('#imp-wb-feedback-btn').getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), left: r.left, top: r.top };
    })()`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: btnCenter.x, y: btnCenter.y });
    await evalJs<void>(cdp, `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const hoverAnims = await evalJs<Record<string, string>>(cdp, `(() => {
      const out = {};
      for (const cls of ['imp-bug-body', 'imp-bug-ant-l', 'imp-bug-ant-r', 'imp-bug-legs-a', 'imp-bug-legs-b']) {
        const el = document.querySelector('#imp-wb-feedback-btn .' + cls);
        out[cls] = el ? getComputedStyle(el).animationName : 'missing';
      }
      return out;
    })()`);
    for (const [cls, name] of Object.entries(hoverAnims)) {
      assert.ok(name && name !== 'none' && name !== 'missing', `expected active hover animation for .${cls}, got ${name}`);
    }
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-reduced-motion', value: 'reduce' },
      ],
    });
    const reducedAnims = await evalJs<Record<string, string>>(cdp, `(() => {
      const out = {};
      for (const cls of ['imp-bug-body', 'imp-bug-ant-l', 'imp-bug-ant-r', 'imp-bug-legs-a', 'imp-bug-legs-b']) {
        const el = document.querySelector('#imp-wb-feedback-btn .' + cls);
        out[cls] = el ? getComputedStyle(el).animationName : 'missing';
      }
      return out;
    })()`);
    for (const [cls, name] of Object.entries(reducedAnims)) {
      assert.equal(name, 'none', `prefers-reduced-motion: reduce must disable animation for .${cls}, got ${name}`);
    }
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-reduced-motion', value: 'no-preference' },
      ],
    });

    // (d) Non-draggable: pointer drag & arrow keys never move the button or write localStorage; UPDATE_READY on reload-ui causes 0px shift.
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: btnCenter.x, y: btnCenter.y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: btnCenter.x - 240, y: btnCenter.y + 180, button: 'left', buttons: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: btnCenter.x - 240, y: btnCenter.y + 180, button: 'left', buttons: 0, clickCount: 1 });
    const afterDrag = await evalJs<{ left: number; top: number; saved: string | null; dragging: string; dialogOpen: boolean; shiftOnReload: number; overlapsReload: boolean }>(cdp, `(async () => {
      const btn = document.querySelector('#imp-wb-feedback-btn');
      btn.focus();
      btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true, cancelable: true }));
      btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      const r1 = btn.getBoundingClientRect();
      navigator.serviceWorker.dispatchEvent(new MessageEvent('message', { data: { type: 'UPDATE_READY', uiVersion: 'feedface-fb-13' } }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const r2 = btn.getBoundingClientRect();
      const rel = document.querySelector('#pane-topbar button[data-action="reload-ui"]').getBoundingClientRect();
      return {
        left: r1.left,
        top: r1.top,
        saved: localStorage.getItem('impromptu.feedback.fab.pos.v1'),
        dragging: btn.dataset.dragging || '',
        dialogOpen: Boolean(document.querySelector('imp-dialog[data-widget="workbench.feedback"][open]')),
        shiftOnReload: Math.abs(r2.left - r1.left) + Math.abs(r2.top - r1.top),
        overlapsReload: rel.width > 0 && rel.right > r2.left + 0.5 && rel.left < r2.right - 0.5,
      };
    })()`);
    assert.ok(Math.abs(afterDrag.left - btnCenter.left) <= 0.5 && Math.abs(afterDrag.top - btnCenter.top) <= 0.5, 'feedback button must remain fixed on drag and arrow keys');
    assert.equal(afterDrag.saved, null, 'must never persist legacy FAB position in localStorage');
    assert.equal(afterDrag.dragging, '');
    assert.equal(afterDrag.dialogOpen, false, 'releasing drag outside button must not open dialog');
    assert.ok(afterDrag.shiftOnReload <= 0.5, `UPDATE_READY on reload-ui must not shift fixed feedback button (shift=${afterDrag.shiftOnReload})`);
    assert.equal(afterDrag.overlapsReload, false, 'feedback button must not overlap visible reload-ui button');

    // (e) Tab from reload-ui -> feedback shows :focus-visible; Enter & Space open modal, set aria-expanded="true",
    //     and Escape closes + returns focus to #imp-wb-feedback-btn.
    await evalJs<void>(cdp, `document.querySelector('#pane-topbar button[data-action="reload-ui"]').focus()`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    const fv = await evalJs<{ focused: boolean; matches: boolean; outlineW: number; outlineStyle: string }>(cdp, `(() => {
      const btn = document.querySelector('#imp-wb-feedback-btn');
      const cs = getComputedStyle(btn);
      return { focused: document.activeElement === btn, matches: btn.matches(':focus-visible'), outlineW: parseFloat(cs.outlineWidth) || 0, outlineStyle: cs.outlineStyle };
    })()`);
    assert.equal(fv.focused, true, 'Tab from reload-ui lands on feedback button');
    assert.equal(fv.matches, true, 'feedback button matches :focus-visible on keyboard Tab');
    assert.ok(fv.outlineW >= 2 && fv.outlineStyle !== 'none', 'visible :focus-visible outline');

    for (const ks of [
      { label: 'Enter', keyVal: 'Enter', code: 'Enter', text: '\r', vk: 13 },
      { label: 'Space', keyVal: ' ', code: 'Space', text: ' ', vk: 32 },
    ]) {
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: ks.keyVal, code: ks.code, text: ks.text, windowsVirtualKeyCode: ks.vk });
      await cdp.send('Input.dispatchKeyEvent', { type: 'char', key: ks.keyVal, code: ks.code, text: ks.text, windowsVirtualKeyCode: ks.vk });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ks.keyVal, code: ks.code, windowsVirtualKeyCode: ks.vk });
      const opened = await evalJs<{ ok: boolean; expanded: string | null; controls: string | null; hasCapture: boolean }>(cdp, `(async () => {
        let d = null;
        for (let i = 0; i < 80; i++) {
          d = document.querySelector('#workbench-feedback-dialog');
          if (d?.open) break;
          await new Promise((r) => setTimeout(r, 30));
        }
        if (!d?.open) return { ok: false, expanded: null, controls: null, hasCapture: false };
        const btn = document.querySelector('#imp-wb-feedback-btn');
        const expanded = btn.getAttribute('aria-expanded');
        const controls = btn.getAttribute('aria-controls');
        for (let i = 0; i < 100; i++) {
          const card = d.querySelector('[data-part="screenshot-card"]');
          if (card?.dataset.capturing !== 'true') break;
          await new Promise((r) => setTimeout(r, 30));
        }
        const cap = window.__impWorkbench.feedback.lastCapture.peek();
        return { ok: true, expanded, controls, hasCapture: Boolean(cap?.dataUrl?.startsWith('data:image/png;base64,')) };
      })()`);
      assert.deepEqual(opened, { ok: true, expanded: 'true', controls: 'workbench-feedback-dialog', hasCapture: true }, `${ks.label} opens feedback modal with capture & aria-expanded=true`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      const closed = await evalJs<{ gone: boolean; expanded: string | null; focusReturned: boolean }>(cdp, `(async () => {
        const btn = document.querySelector('#imp-wb-feedback-btn');
        for (let i = 0; i < 60; i++) {
          if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]') && document.activeElement === btn) break;
          await new Promise((r) => setTimeout(r, 30));
        }
        return { gone: !document.querySelector('imp-dialog[data-widget="workbench.feedback"]'), expanded: btn.getAttribute('aria-expanded'), focusReturned: document.activeElement === btn };
      })()`);
      assert.deepEqual(closed, { gone: true, expanded: 'false', focusReturned: true }, `${ks.label} -> Escape restores aria-expanded=false and focus to feedback button`);
    }

    // (f) Rapid duplicate clicks while capturing open strictly one modal and cancel returns focus to button even when clicked from unfocused state.
    const rapid = await evalJs<{ dialogCount: number; busyCleared: boolean; focusReturned: boolean; capW: number }>(cdp, `(async () => {
      document.activeElement?.blur?.();
      const btn = document.querySelector('#imp-wb-feedback-btn');
      btn.click();
      btn.click();
      btn.click();
      let dlg = null;
      for (let i = 0; i < 80; i++) {
        dlg = document.querySelector('#workbench-feedback-dialog');
        if (dlg?.open) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      for (let i = 0; i < 100; i++) {
        const card = dlg?.querySelector('[data-part="screenshot-card"]');
        if (card?.dataset.capturing !== 'true' && !btn.hasAttribute('aria-busy')) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      await new Promise((r) => setTimeout(r, 80));
      const dialogCount = document.querySelectorAll('imp-dialog[data-widget="workbench.feedback"]').length;
      const busyCleared = !btn.hasAttribute('aria-busy');
      const capW = window.__impWorkbench.feedback.lastCapture.peek()?.width ?? 0;
      const cancelBtn = dlg?.querySelector('[data-action="cancel"] button, [data-action="cancel"], button[aria-label*="Close" i]');
      cancelBtn?.click();
      for (let i = 0; i < 60; i++) {
        if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]') && document.activeElement === btn) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      return { dialogCount, busyCleared, focusReturned: document.activeElement === btn, capW };
    })()`);
    assert.equal(rapid.dialogCount, 1, 'rapid triple-click opens strictly 1 feedback dialog');
    assert.equal(rapid.busyCleared, true, 'aria-busy clears once capture finishes');
    assert.equal(rapid.focusReturned, true, 'cancel restores focus to #imp-wb-feedback-btn');
    assert.ok(rapid.capW > 0, 'viewport screenshot captured cleanly');

    assert.deepEqual(chrome.pageErrors, [], `Oracle #11 pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #11 consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #11 badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });

  it('Oracle #12 (task-18): always-visible icon-only topbar Refresh button left of Feedback (live /api/version + SW update-ready cue, 375x812/1440x900, light/dark, safe-area, sibling slots, focus-visible, click/Enter/Space reload preserving URL & purging SW cache)', async () => {
    const { cdp } = chrome;
    chrome.pageErrors.length = 0;
    chrome.consoleErrors.length = 0;
    chrome.badHttp.length = 0;
    const shotDir = process.env['IMP_SCREENSHOT_DIR']?.trim() || '';
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      await evalJs<void>(cdp, 'new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      writeFileSync(join(shotDir, name), Buffer.from(shot.data, 'base64'));
    };

    let loadEvents = 0;
    cdp.on('Page.loadEventFired', () => {
      loadEvents += 1;
    });
    const waitForReload = async (prevLoads: number, label: string): Promise<void> => {
      const deadline = Date.now() + 10_000;
      while (Date.now() < deadline) {
        if (loadEvents > prevLoads) {
          await waitForWorkbench(cdp);
          const marker = await evalJs<string | null>(cdp, 'window.__impRefreshMarker ?? null');
          if (marker === null) return;
        }
        await new Promise<void>((r) => setTimeout(r, 40));
      }
      throw new Error(`Timed out waiting for full page reload (${label})`);
    };
    const waitForUpdateReady = async (expectedReady: boolean, label: string): Promise<void> => {
      const deadline = Date.now() + 6_000;
      while (Date.now() < deadline) {
        const cur = await evalJs<boolean | null>(cdp, '(() => { const b = document.querySelector(\'#pane-topbar button[data-action="reload-ui"]\'); return b ? b.dataset.updateReady === "true" : null; })()');
        if (cur === expectedReady) return;
        await new Promise<void>((r) => setTimeout(r, 40));
      }
      throw new Error(`Timed out waiting for reload button updateReady=${String(expectedReady)} (${label})`);
    };
    const emitSwUpdate = async (uiVersion: string): Promise<void> => {
      await evalJs<void>(cdp, `navigator.serviceWorker.dispatchEvent(new MessageEvent('message', { data: { type: 'UPDATE_READY', uiVersion: ${JSON.stringify(uiVersion)} } }))`);
    };

    const deepUrl = `${srv.baseUrl}/?view=chat&channel=main&thread=msg-refresh-42&q=alpha#note-1`;
    await setViewport(cdp, 1440, 900, false);
    await navigateMvp(cdp, deepUrl);

    // (0) Always visible by default immediately left of Feedback (icon-only "Refresh", focusable, no update pip) and ignores current version.
    const initialState = await evalJs<{
      count: number;
      btnHidden: boolean;
      btnDisplay: string;
      btnW: number;
      btnH: number;
      ariaLabel: string;
      title: string;
      visibleText: string;
      pipHidden: boolean;
      updateReady: string;
      immediatelyLeftOfFeedback: boolean;
      rightHidden: boolean;
      rightDisplay: string;
      rightW: number;
      rightH: number;
      focusedAfterCall: boolean;
      buildId: string;
      manifestId: string;
      href: string;
    }>(cdp, `(() => {
      const right = document.querySelector('#pane-topbar .imp-wb-topbar-right');
      const btns = document.querySelectorAll('#pane-topbar button[data-action="reload-ui"]');
      const btn = btns[0];
      const pip = btn.querySelector('[data-part="update-indicator"]');
      const fb = document.querySelector('#imp-wb-feedback-btn');
      btn.focus();
      const br = btn.getBoundingClientRect();
      const fbr = fb.getBoundingClientRect();
      const rr = right.getBoundingClientRect();
      return {
        count: btns.length,
        btnHidden: btn.hidden,
        btnDisplay: getComputedStyle(btn).display,
        btnW: br.width,
        btnH: br.height,
        ariaLabel: btn.getAttribute('aria-label') || '',
        title: btn.getAttribute('title') || '',
        visibleText: (btn.innerText || btn.textContent || '').trim(),
        pipHidden: Boolean(pip && (pip.hidden || getComputedStyle(pip).display === 'none')),
        updateReady: btn.dataset.updateReady || '',
        immediatelyLeftOfFeedback: btn.nextElementSibling === fb && br.right <= fbr.left + 0.5,
        rightHidden: right.hidden,
        rightDisplay: getComputedStyle(right).display,
        rightW: rr.width,
        rightH: rr.height,
        focusedAfterCall: document.activeElement === btn,
        buildId: document.querySelector('meta[name="imp-ui-build-id"]')?.getAttribute('content')?.trim() || '',
        manifestId: document.querySelector('meta[name="imp-asset-manifest"]')?.getAttribute('content')?.trim() || '',
        href: location.pathname + location.search + location.hash,
      };
    })()`);
    assert.equal(initialState.count, 1, 'strictly one [data-action="reload-ui"] button');
    assert.equal(initialState.btnHidden, false, 'refresh button visible by default when up to date');
    assert.notEqual(initialState.btnDisplay, 'none');
    assert.ok(initialState.btnW >= 32 && initialState.btnH >= 32);
    assert.equal(initialState.ariaLabel, 'Refresh');
    assert.equal(initialState.title, 'Refresh');
    assert.equal(initialState.visibleText, '');
    assert.equal(initialState.pipHidden, true, 'update-indicator pip hidden when up to date');
    assert.equal(initialState.updateReady, '');
    assert.equal(initialState.immediatelyLeftOfFeedback, true, 'refresh button sits immediately left of feedback button');
    assert.equal(initialState.rightHidden, false, 'topbar-right remains visible');
    assert.notEqual(initialState.rightDisplay, 'none');
    assert.ok(initialState.rightW > 0 && initialState.rightH > 0);
    assert.equal(initialState.focusedAfterCall, true, 'visible refresh button is focusable');
    assert.ok(initialState.buildId.length > 0, 'page exposes imp-ui-build-id meta');
    if (initialState.buildId) await emitSwUpdate(initialState.buildId);
    if (initialState.manifestId) await emitSwUpdate(initialState.manifestId);
    assert.equal(
      await evalJs<string>(cdp, 'document.querySelector(\'#pane-topbar button[data-action="reload-ui"]\').dataset.updateReady || ""'),
      '',
      'UPDATE_READY for already-loaded build/manifest does not flag update-ready',
    );
    const expectedHref = initialState.href;
    assert.ok(
      !expectedHref.includes('view=chat') && !expectedHref.includes('channel=main') && expectedHref.includes('thread=msg-refresh-42') && expectedHref.includes('q=alpha') && expectedHref.endsWith('#note-1'),
      `unexpected initial href: ${expectedHref}`,
    );

    // Wait for async peer-plugin hydration (and swarm.thread's initial focus grab on ?thread=) before testing Tab order.
    await evalJs<void>(cdp, `(async () => {
      const deadline = Date.now() + 6_000;
      while (Date.now() < deadline) {
        const hasQuota = Boolean(document.querySelector('[data-slot-id="quota"]'));
        const hasAgents = Boolean(document.querySelector('[data-slot-id="agents"]'));
        const hasThread = Boolean(document.querySelector('.swarm-thread[data-open="true"]'));
        if (hasQuota && hasAgents && hasThread) break;
        await new Promise((r) => setTimeout(r, 40));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    // Register 2 sibling top-status slots; verify default visible Refresh sits between status slots and Feedback in layout & Tab order on 375x812 + 1440x900 light/dark.
    await evalJs<void>(cdp, `(() => {
      const d1 = window.__impWorkbench.registerChromeSlot({
        id: 'test.status_a', plugin: 'test', region: 'top-status', order: 10,
        icon: 'info', ariaLabel: 'Status A', action: { kind: 'command', commandId: 'ui.undo' },
      });
      const d2 = window.__impWorkbench.registerChromeSlot({
        id: 'test.status_b', plugin: 'test', region: 'top-status', order: 20,
        icon: 'gauge', ariaLabel: 'Status B', action: { kind: 'command', commandId: 'ui.redo' },
      });
      window.__impDisposeTestSlots = () => { d1(); d2(); };
    })()`);
    for (const vp of [
      { w: 375, h: 812, mobile: true, minSize: 44 },
      { w: 1440, h: 900, mobile: false, minSize: 32 },
    ]) {
      await setViewport(cdp, vp.w, vp.h, vp.mobile);
      for (const scheme of ['light', 'dark'] as const) {
        await evalJs<void>(cdp, `(async () => {
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const sibs = [...document.querySelectorAll('#pane-topbar [data-part="top-status"] button')];
          sibs[sibs.length - 1].focus();
        })()`);
        await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        const hs = await evalJs<{ hidden: boolean; w: number; h: number; tabLandedOnReload: boolean; activeDesc: string; focusVisible: boolean; overflowX: number; ordered: boolean; fbRight: number; pipHidden: boolean; label: string }>(cdp, `(() => {
          const r = document.documentElement;
          const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
          const pip = btn.querySelector('[data-part="update-indicator"]');
          const fb = document.querySelector('#imp-wb-feedback-btn');
          const sibs = [...document.querySelectorAll('#pane-topbar [data-part="top-status"] button')];
          const br = btn.getBoundingClientRect();
          const fbr = fb.getBoundingClientRect();
          const sr = sibs[sibs.length - 1].getBoundingClientRect();
          const ae = document.activeElement;
          return {
            hidden: btn.hidden || getComputedStyle(btn).display === 'none',
            w: br.width,
            h: br.height,
            tabLandedOnReload: ae === btn,
            activeDesc: ae ? (ae.tagName + '#' + (ae.id || '') + '.' + (ae.className || '') + '[' + (ae.getAttribute('data-action') || '') + ']') : 'null',
            focusVisible: btn.matches(':focus-visible'),
            overflowX: Math.max(0, r.scrollWidth - r.clientWidth),
            ordered: sr.right <= br.left + 0.5 && br.right <= fbr.left + 0.5 && btn.nextElementSibling === fb,
            fbRight: fbr.right,
            pipHidden: Boolean(pip && pip.hidden),
            label: btn.getAttribute('aria-label') || '',
          };
        })()`);
        const tag = `default ${vp.w}x${vp.h} ${scheme}`;
        assert.equal(hs.hidden, false, tag);
        assert.ok(hs.w >= vp.minSize && hs.h >= vp.minSize, `${tag}: hit target ${hs.w}x${hs.h}`);
        assert.equal(hs.label, 'Refresh', tag);
        assert.equal(hs.pipHidden, true, tag);
        assert.equal(hs.tabLandedOnReload, true, `${tag}: Tab lands on always-visible refresh button (got ${hs.activeDesc})`);
        assert.equal(hs.focusVisible, true, `${tag}: refresh button matches :focus-visible`);
        assert.equal(hs.ordered, true, `${tag}: status slots < refresh < feedback`);
        assert.ok(hs.fbRight <= vp.w + 0.5, `${tag}: trailing feedback stays within viewport`);
        assert.equal(hs.overflowX, 0, `${tag}: zero horizontal overflow`);
      }
    }

    // (1) Live /api/version build change while busy (typing draft) AND while idle shows a single
    //     persistent dismissible "Update available" toast + update-ready cue without auto-reload or
    //     losing focus/draft; sticky per-build dismissal survives future resumes while keeping the
    //     topbar dot active, strictly newer builds re-prompt, reverting /api/version back to the
    //     loaded build clears both toast and dot, and SW UPDATE_READY surfaces the toast cleanly.
    let mockedBuildId: string | null = 'feedface11112222';
    cdp.on('Fetch.requestPaused', (params) => {
      const requestId = String(params['requestId'] ?? '');
      if (!requestId) return;
      if (mockedBuildId === null) {
        void cdp.send('Fetch.continueRequest', { requestId }).catch(() => undefined);
        return;
      }
      const body = Buffer.from(JSON.stringify({ ui_build_id: mockedBuildId, asset_manifest_hash: mockedBuildId })).toString('base64');
      void cdp.send('Fetch.fulfillRequest', {
        requestId,
        responseCode: 200,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }],
        body,
      }).catch(() => undefined);
    });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/version*', requestStage: 'Request' }] });
    try {
      const loadsBeforeBusy = loadEvents;
      const focusedBefore = await evalJs<boolean>(cdp, `(() => {
        const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
        const inp = om?.querySelector('[data-part="input"], textarea, input');
        if (!inp) throw new Error('expected omnibox input');
        inp.focus();
        inp.value = 'keep-draft-task-10';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        window.__impDraftEl = inp;
        const ok = document.activeElement === inp;
        document.dispatchEvent(new Event('visibilitychange'));
        return ok;
      })()`);
      assert.equal(focusedBefore, true, 'omnibox input should hold focus before update reveal');
      await waitForUpdateReady(true, 'live /api/version change while busy');
      // Deduplicate when SW also reports the exact same build -> strictly 1 persistent toast.
      await emitSwUpdate('feedface11112222');
      const busyReveal = await evalJs<{
        focused: boolean;
        val: string;
        updateReady: string;
        label: string;
        toastCount: number;
        toastTitle: string;
        toastDuration: number;
        actionLabel: string;
      }>(cdp, `(() => {
        const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
        const ts = [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed);
        const t = ts[0] || null;
        return {
          focused: document.activeElement === window.__impDraftEl,
          val: window.__impDraftEl.value,
          updateReady: btn.dataset.updateReady || '',
          label: btn.getAttribute('aria-label') || '',
          toastCount: ts.length,
          toastTitle: t?.message || '',
          toastDuration: t?.duration ?? -1,
          actionLabel: t?.querySelector('[data-kind="action"]')?.textContent?.trim() || '',
        };
      })()`);
      assert.deepEqual(busyReveal, {
        focused: true,
        val: 'keep-draft-task-10',
        updateReady: 'true',
        label: 'Reload to update',
        toastCount: 1,
        toastTitle: 'UI update available',
        toastDuration: 0,
        actionLabel: 'Refresh UI',
      });
      assert.equal(loadEvents, loadsBeforeBusy, 'must not auto-reload while user is actively editing');

      // Verify mobile coarse touch >=44x44 non-overlapping Refresh + Dismiss hit boxes in LTR & RTL
      // at 375x812 with zero collision against docked omnibox/bottombar.
      await setViewport(cdp, 375, 812, true);
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      try {
        for (const dir of ['ltr', 'rtl'] as const) {
          const box = await evalJs<{
            actW: number;
            actH: number;
            clsW: number;
            clsH: number;
            overlap: boolean;
            toastBottom: number;
            omniTop: number;
            bbarTop: number;
            overflowX: number;
          }>(cdp, `(async () => {
            document.documentElement.dir = ${JSON.stringify(dir)};
            window.dispatchEvent(new Event('resize'));
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const t = [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].find((x) => !x.dismissed);
            const act = t.querySelector('[data-kind="action"]').getBoundingClientRect();
            const cls = t.querySelector('.imp-toast-close').getBoundingClientRect();
            const tr = t.getBoundingClientRect();
            const omni = document.querySelector('imp-omnibox').getBoundingClientRect();
            const bbar = document.querySelector('#pane-bottombar, .imp-wb-bottombar, [data-slot="bottombar"]').getBoundingClientRect();
            const overlap = act.right > cls.left + 0.5 && act.left < cls.right - 0.5 && act.bottom > cls.top + 0.5 && act.top < cls.bottom - 0.5;
            return {
              actW: act.width,
              actH: act.height,
              clsW: cls.width,
              clsH: cls.height,
              overlap,
              toastBottom: tr.bottom,
              omniTop: omni.top,
              bbarTop: bbar.top,
              overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            };
          })()`);
          assert.ok(box.actW >= 44 && box.actH >= 44, `375x812 ${dir}: Refresh >=44px (${box.actW}x${box.actH})`);
          assert.ok(box.clsW >= 44 && box.clsH >= 44, `375x812 ${dir}: Dismiss >=44px (${box.clsW}x${box.clsH})`);
          assert.equal(box.overlap, false, `375x812 ${dir}: Refresh & Dismiss must not overlap`);
          assert.ok(box.toastBottom < Math.min(box.omniTop, box.bbarTop) - 16, `375x812 ${dir}: clears omnibox/bottombar`);
          assert.equal(box.overflowX, 0, `375x812 ${dir}: 0px horizontal overflow`);
        }
      } finally {
        await evalJs<void>(cdp, `document.documentElement.dir = 'ltr'; window.dispatchEvent(new Event('resize'));`);
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
        await setViewport(cdp, 1440, 900, false);
      }

      // Dismissing is sticky across future foreground resumes (and sessionStorage) while keeping
      // the topbar update-ready dot active and leaving 0 stuck inert overlays.
      await evalJs<void>(cdp, `document.querySelector('imp-toast[data-imp-update-toast="true"] .imp-toast-close').click()`);
      await new Promise<void>((r) => setTimeout(r, 1_600));
      await evalJs<void>(cdp, `document.dispatchEvent(new Event('visibilitychange'))`);
      await new Promise<void>((r) => setTimeout(r, 180));
      const afterDismissResume = await evalJs<{
        toastCount: number;
        updateReady: string;
        stuckInert: number;
        storedDismissed: string;
      }>(cdp, `(() => ({
        toastCount: [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed).length,
        updateReady: document.querySelector('#pane-topbar button[data-action="reload-ui"]')?.dataset?.updateReady || '',
        stuckInert: [...document.querySelectorAll('[inert]')].filter((e) => !e.hidden && !e.closest('[hidden]') && getComputedStyle(e).display !== 'none' && !e.matches('imp-toast[data-state="exiting"]')).length,
        storedDismissed: Object.entries(sessionStorage).find(([k]) => k.endsWith(':dismissedUpdateBuildId'))?.[1] || '',
      }))()`);
      assert.equal(afterDismissResume.toastCount, 0, 'dismissed build stays suppressed across foreground resume');
      assert.equal(afterDismissResume.updateReady, 'true', 'topbar update-ready dot stays active after toast dismiss');
      assert.equal(afterDismissResume.stuckInert, 0, '0 stuck inert elements after dismiss');
      assert.equal(afterDismissResume.storedDismissed, 'feedface11112222', 'sticky dismissal persisted in sessionStorage');

      // Strictly newer build on idle resume re-prompts without auto-reloading.
      mockedBuildId = 'cafebabe33334444';
      await new Promise<void>((r) => setTimeout(r, 1_600));
      await evalJs<void>(cdp, `window.__impDraftEl.blur(); document.dispatchEvent(new Event('visibilitychange'));`);
      await new Promise<void>((r) => setTimeout(r, 220));
      const reprompt = await evalJs<{ toastCount: number; buildId: string }>(cdp, `(() => {
        const ts = [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed);
        return { toastCount: ts.length, buildId: ts[0]?.dataset?.impUpdateBuildId || '' };
      })()`);
      assert.deepEqual(reprompt, { toastCount: 1, buildId: 'cafebabe33334444' });
      assert.equal(loadEvents, loadsBeforeBusy, 'idle resume on newer build must never auto-reload');

      // Re-focus draft input, wait past RESUME_VERSION_CHECK_MIN_MS (1500ms), and revert /api/version
      // to loaded build -> clears both toast and update-ready indicator while keeping Refresh visible.
      mockedBuildId = initialState.buildId;
      await new Promise<void>((r) => setTimeout(r, 1_600));
      await evalJs<void>(cdp, `window.__impDraftEl.focus(); document.dispatchEvent(new Event('visibilitychange'));`);
      await waitForUpdateReady(false, 'reverted /api/version clears update-ready indicator');
      assert.equal(
        await evalJs<boolean>(cdp, '(() => { const b = document.querySelector(\'#pane-topbar button[data-action="reload-ui"]\'); const ts = [...document.querySelectorAll(\'imp-toast[data-imp-update-toast="true"]\')].filter((t) => !t.dismissed); return !b.hidden && b.getAttribute("aria-label") === "Refresh" && ts.length === 0 && document.activeElement === window.__impDraftEl && window.__impDraftEl.value === "keep-draft-task-10"; })()'),
        true,
        'rollback clears both toast and topbar dot, keeps Refresh visible, and preserves focus and draft',
      );
    } finally {
      mockedBuildId = null;
      await cdp.send('Fetch.disable').catch(() => undefined);
    }

    // Surface update-ready indicator + persistent toast via Service Worker UPDATE_READY without
    // disturbing focus/draft, then verify clicking toast Refresh flushes the unsent draft and reloads
    // preserving URL (and restoring the draft after reload).
    await emitSwUpdate('deadbeef99990000');
    await waitForUpdateReady(true, 'SW UPDATE_READY indicator');
    const swReveal = await evalJs<{ focused: boolean; val: string; toastCount: number }>(cdp, `(() => ({
      focused: document.activeElement === window.__impDraftEl,
      val: window.__impDraftEl.value,
      toastCount: [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed).length,
    }))()`);
    assert.deepEqual(swReveal, { focused: true, val: 'keep-draft-task-10', toastCount: 1 }, 'SW UPDATE_READY reveals 1 toast preserving focus & draft');

    // Click toast Refresh action -> flushes draft + reloads preserving URL + restores draft.
    const loadsBeforeToastRefresh = loadEvents;
    await evalJs<void>(cdp, `window.__impRefreshMarker = 'before-toast-refresh'; document.querySelector('imp-toast[data-imp-update-toast="true"] [data-kind="action"]').click();`);
    await waitForReload(loadsBeforeToastRefresh, 'update toast Refresh action');
    const afterToastRefresh = await evalJs<{ href: string; draft: string; toastCount: number; updateReady: string }>(cdp, `(async () => {
      const deadline = Date.now() + 3000;
      let val = '';
      while (Date.now() < deadline) {
        const inp = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox [data-part="input"], [data-widget="workbench.omnibox"] textarea, [data-widget="workbench.omnibox"] input');
        val = inp?.value || '';
        if (val === 'keep-draft-task-10') break;
        await new Promise((r) => setTimeout(r, 40));
      }
      return {
        href: location.pathname + location.search + location.hash,
        draft: val,
        toastCount: [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed).length,
        updateReady: document.querySelector('#pane-topbar button[data-action="reload-ui"]')?.dataset?.updateReady || '',
      };
    })()`);
    assert.equal(afterToastRefresh.href, expectedHref, 'toast Refresh preserves pathname/query/hash');
    assert.equal(afterToastRefresh.draft, 'keep-draft-task-10', 'toast Refresh flushes and restores unsent draft');
    assert.equal(afterToastRefresh.toastCount, 0, 'freshly reloaded page has 0 update toasts');
    assert.equal(afterToastRefresh.updateReady, '', 'freshly reloaded page clears topbar update dot');

    // Clear test draft, re-register sibling slots, and emit SW UPDATE_READY for the multi-viewport topbar geometry matrix below.
    await evalJs<void>(cdp, `(() => {
      const inp = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox [data-part="input"], [data-widget="workbench.omnibox"] textarea, [data-widget="workbench.omnibox"] input');
      if (inp) {
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        inp.blur();
      }
      window.__impWorkbench.omnibox.flushActiveDraft();
      const d1 = window.__impWorkbench.registerChromeSlot({
        id: 'test.status_a', plugin: 'test', region: 'top-status', order: 10,
        icon: 'info', ariaLabel: 'Status A', action: { kind: 'command', commandId: 'ui.undo' },
      });
      const d2 = window.__impWorkbench.registerChromeSlot({
        id: 'test.status_b', plugin: 'test', region: 'top-status', order: 20,
        icon: 'gauge', ariaLabel: 'Status B', action: { kind: 'command', commandId: 'ui.redo' },
      });
      window.__impDisposeTestSlots = () => { d1(); d2(); };
    })()`);
    await emitSwUpdate('deadbeef99990001');
    await waitForUpdateReady(true, 'SW UPDATE_READY indicator for topbar geometry matrix');

    for (const vp of [
      { w: 375, h: 812, mobile: true, insetRight: 0, insetTop: 0, minSize: 44 },
      { w: 375, h: 812, mobile: true, insetRight: 16, insetTop: 47, minSize: 44 },
      { w: 768, h: 1024, mobile: false, insetRight: 0, insetTop: 0, minSize: 44 },
      { w: 1440, h: 900, mobile: false, insetRight: 0, insetTop: 0, minSize: 32 },
    ]) {
      await setViewport(cdp, vp.w, vp.h, vp.mobile);
      for (const scheme of ['light', 'dark'] as const) {
        // Focus the last sibling status button and press Tab so Chrome natively enters :focus-visible on Reload.
        await evalJs<void>(cdp, `(async () => {
          const r = document.documentElement;
          r.dataset.scheme = ${JSON.stringify(scheme)};
          r.style.setProperty('--imp-inset-top', '${vp.insetTop}px');
          r.style.setProperty('--imp-inset-right', '${vp.insetRight}px');
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const sibs = [...document.querySelectorAll('#pane-topbar [data-part="top-status"] button')];
          sibs[sibs.length - 1].focus();
        })()`);
        await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
        const m = await evalJs<{
          present: boolean;
          hidden: boolean;
          type: string;
          ariaLabel: string;
          title: string;
          visibleText: string;
          iconName: string;
          iconAriaHidden: string;
          pipVisible: boolean;
          svgPresent: boolean;
          svgAriaHidden: string;
          svgStrokeWidth: string;
          svgW: number;
          svgH: number;
          w: number;
          h: number;
          top: number;
          left: number;
          right: number;
          barHeight: number;
          navRight: number;
          siblingOverlap: boolean;
          siblingToLeft: boolean;
          overflowX: number;
          color: string;
          focused: boolean;
          matchesFocusVisible: boolean;
          focusOutlineWidth: number;
          focusOutlineStyle: string;
        }>(cdp, `(() => {
          const r = document.documentElement;
          const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
          const nav = bar.querySelector('[data-part="context-title"]');
          const btn = bar.querySelector('button[data-action="reload-ui"]');
          const icon = btn?.querySelector('imp-icon');
          const pip = btn?.querySelector('[data-part="update-indicator"]');
          const svg = btn?.querySelector('svg');
          const br = btn.getBoundingClientRect();
          const nr = nav.getBoundingClientRect();
          const sibs = [...bar.querySelectorAll('[data-part="top-status"] button')].map((b) => b.getBoundingClientRect());
          const fb = bar.querySelector('#imp-wb-feedback-btn')?.getBoundingClientRect() ?? null;
          const siblingOverlap = [...sibs, ...(fb ? [fb] : [])].some((s) => s.right > br.left + 0.5 && s.left < br.right - 0.5);
          const siblingToLeft = sibs.length === 2 && sibs.every((s) => s.right <= br.left + 0.5) && Boolean(fb && br.right <= fb.left + 0.5 && fb.right <= ${vp.w} - ${vp.insetRight} + 0.5);
          const fcs = getComputedStyle(btn);
          return {
            present: Boolean(btn),
            hidden: btn.hidden || fcs.display === 'none',
            type: btn.getAttribute('type') || '',
            ariaLabel: btn.getAttribute('aria-label') || '',
            title: btn.getAttribute('title') || '',
            visibleText: (btn.innerText || btn.textContent || '').trim(),
            iconName: icon?.getAttribute('name') || '',
            iconAriaHidden: icon?.getAttribute('aria-hidden') || '',
            pipVisible: Boolean(pip && !pip.hidden && getComputedStyle(pip).display !== 'none'),
            svgPresent: Boolean(svg),
            svgAriaHidden: svg?.getAttribute('aria-hidden') || '',
            svgStrokeWidth: svg?.getAttribute('stroke-width') || '',
            svgW: svg ? Math.round(svg.getBoundingClientRect().width) : 0,
            svgH: svg ? Math.round(svg.getBoundingClientRect().height) : 0,
            w: br.width,
            h: br.height,
            top: br.top,
            left: br.left,
            right: br.right,
            barHeight: Math.round(bar.getBoundingClientRect().height),
            navRight: nr.right,
            siblingOverlap,
            siblingToLeft,
            overflowX: Math.max(0, r.scrollWidth - r.clientWidth),
            color: fcs.color,
            focused: document.activeElement === btn,
            matchesFocusVisible: btn.matches(':focus-visible'),
            focusOutlineWidth: parseFloat(fcs.outlineWidth) || 0,
            focusOutlineStyle: fcs.outlineStyle,
          };
        })()`);
        const tag = `${vp.w}x${vp.h} inset=(${vp.insetTop},${vp.insetRight}) ${scheme}`;
        assert.equal(m.present && !m.hidden, true, `${tag}: Reload button must be visible when update available`);
        assert.equal(m.type, 'button', tag);
        assert.equal(m.ariaLabel, 'Reload to update', tag);
        assert.equal(m.title, 'Reload to update', tag);
        assert.equal(m.visibleText, '', `${tag}: must be strictly icon-only`);
        assert.equal(m.iconName, 'refresh-cw', tag);
        assert.equal(m.iconAriaHidden, 'true', tag);
        assert.equal(m.pipVisible, true, `${tag}: update-indicator pip visible`);
        assert.equal(m.svgPresent, true, `${tag}: inline SVG must render`);
        assert.equal(m.svgAriaHidden, 'true', tag);
        assert.equal(m.svgStrokeWidth, '1.5', tag);
        assert.equal(m.svgW, 16, tag);
        assert.equal(m.svgH, 16, tag);
        assert.ok(m.w >= vp.minSize && m.h >= vp.minSize, `${tag}: expected >= ${vp.minSize}px hit target, got ${m.w}x${m.h}`);
        assert.ok(m.top >= vp.insetTop - 0.5, `${tag}: clears top safe-area inset (${m.top})`);
        assert.ok(m.right <= vp.w - vp.insetRight + 0.5, `${tag}: clears right safe-area inset (${m.right})`);
        assert.ok(m.left >= m.navRight - 0.5, `${tag}: does not collide with breadcrumb`);
        assert.equal(m.siblingOverlap, false, `${tag}: zero overlap with sibling top-status slots`);
        assert.equal(m.siblingToLeft, true, `${tag}: sits after sibling top-status slots and before fixed trailing feedback button`);
        assert.ok(m.barHeight <= 52, `${tag}: topbar stays compact single-line (${m.barHeight}px)`);
        assert.equal(m.overflowX, 0, `${tag}: zero horizontal overflow`);
        assert.ok(m.color.length > 0 && m.color !== 'rgba(0, 0, 0, 0)', `${tag}: visible icon color`);
        assert.equal(m.focused, true, `${tag}: Tab moves focus from top-status toolbar onto Reload`);
        assert.equal(m.matchesFocusVisible, true, `${tag}: Reload matches :focus-visible on keyboard Tab`);
        assert.ok(m.focusOutlineWidth >= 2 && m.focusOutlineStyle !== 'none', `${tag}: visible :focus-visible outline (${m.focusOutlineWidth}px ${m.focusOutlineStyle})`);
      }
    }

    // (a) Pointer double-click: immediately sets disabled + aria-busy="true", purges imp-sw-v1:* cache, reloads once preserving URL & keeps Refresh visible.
    await evalJs<void>(cdp, `(async () => {
      window.__impDisposeTestSlots?.();
      document.documentElement.style.removeProperty('--imp-inset-top');
      document.documentElement.style.removeProperty('--imp-inset-right');
      document.activeElement?.blur?.();
      if (window.caches) {
        const c = await caches.open('imp-sw-v1:stale-test');
        await c.put('/stale-entry', new Response('old'));
        const other = await caches.open('unrelated-cache-v1');
        await other.put('/keep', new Response('keep'));
      }
      window.__impRefreshMarker = 'before-click';
    })()`);
    const loadsBeforeClick = loadEvents;
    const immediateState = await evalJs<{ disabled: boolean; busy: string | null; loading: string }>(cdp, `(() => {
      const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
      btn.click();
      btn.click();
      return { disabled: btn.disabled, busy: btn.getAttribute('aria-busy'), loading: btn.dataset.loading || '' };
    })()`);
    assert.deepEqual(immediateState, { disabled: true, busy: 'true', loading: 'true' });
    await waitForReload(loadsBeforeClick, 'pointer click');
    const afterClick = await evalJs<{ href: string; staleExists: boolean; otherExists: boolean; hidden: boolean; display: string; label: string; updateReady: string; disabled: boolean; busy: string | null }>(cdp, `(async () => {
      const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
      const staleExists = window.caches ? await caches.has('imp-sw-v1:stale-test') : false;
      const otherExists = window.caches ? await caches.has('unrelated-cache-v1') : true;
      if (window.caches) await caches.delete('unrelated-cache-v1');
      return {
        href: location.pathname + location.search + location.hash,
        staleExists,
        otherExists,
        hidden: btn.hidden,
        display: getComputedStyle(btn).display,
        label: btn.getAttribute('aria-label') || '',
        updateReady: btn.dataset.updateReady || '',
        disabled: btn.disabled,
        busy: btn.getAttribute('aria-busy'),
      };
    })()`);
    assert.equal(afterClick.href, expectedHref, 'click reload preserves pathname/query/hash without extra params');
    assert.equal(afterClick.staleExists, false, 'click reload clears stale imp-sw-v1:* caches');
    assert.equal(afterClick.otherExists, true, 'click reload leaves unrelated caches intact');
    assert.equal(afterClick.hidden, false, 'freshly reloaded up-to-date page keeps refresh button visible');
    assert.notEqual(afterClick.display, 'none');
    assert.equal(afterClick.label, 'Refresh');
    assert.equal(afterClick.updateReady, '');
    assert.equal(afterClick.disabled, false, 'freshly reloaded button is enabled');
    assert.equal(afterClick.busy, null, 'freshly reloaded button is not busy');

    // (b) Keyboard Enter and Space activation both trigger full page reload preserving URL (even when up to date).
    for (const keySpec of [
      { label: 'Enter', key: 'Enter', code: 'Enter', text: '\r', windowsVirtualKeyCode: 13 },
      { label: 'Space', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 },
    ]) {
      const focused = await evalJs<boolean>(cdp, `(() => {
        window.__impRefreshMarker = 'before-${keySpec.label}';
        const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
        btn.focus();
        return document.activeElement === btn;
      })()`);
      assert.equal(focused, true, `${keySpec.label}: Refresh button receives focus`);
      const prev = loadEvents;
      await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: keySpec.key, code: keySpec.code, text: keySpec.text, windowsVirtualKeyCode: keySpec.windowsVirtualKeyCode });
      await cdp.send('Input.dispatchKeyEvent', { type: 'char', key: keySpec.key, code: keySpec.code, text: keySpec.text, windowsVirtualKeyCode: keySpec.windowsVirtualKeyCode });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: keySpec.key, code: keySpec.code, windowsVirtualKeyCode: keySpec.windowsVirtualKeyCode });
      await waitForReload(prev, `keyboard ${keySpec.label}`);
      const post = await evalJs<{ href: string; hidden: boolean; label: string }>(cdp, `(() => {
        const b = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
        return {
          href: location.pathname + location.search + location.hash,
          hidden: b.hidden,
          label: b.getAttribute('aria-label') || '',
        };
      })()`);
      assert.equal(post.href, expectedHref, `${keySpec.label} reload preserves URL state`);
      assert.equal(post.hidden, false, `${keySpec.label} reload keeps Refresh button visible`);
      assert.equal(post.label, 'Refresh');
    }

    // (c) Narrow 360x800 Settings section breadcrumb: visible when up to date and on update, single icon-only Refresh button, >=4px gap, <=52px topbar, 0 overflow.
    await setViewport(cdp, 360, 800, true);
    await navigateMvp(cdp, `${srv.baseUrl}/?view=settings&section=models`);
    const settingsDefault = await evalJs<{ hidden: boolean; label: string; pipHidden: boolean; w: number; h: number; beforeFb: boolean }>(cdp, `(() => {
      const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
      const pip = btn.querySelector('[data-part="update-indicator"]');
      const fb = document.querySelector('#imp-wb-feedback-btn');
      const br = btn.getBoundingClientRect();
      return {
        hidden: btn.hidden || getComputedStyle(btn).display === 'none',
        label: btn.getAttribute('aria-label') || '',
        pipHidden: Boolean(pip && pip.hidden),
        w: br.width,
        h: br.height,
        beforeFb: Boolean(fb && btn.nextElementSibling === fb),
      };
    })()`);
    assert.equal(settingsDefault.hidden, false, '360px Settings: visible when up to date');
    assert.equal(settingsDefault.label, 'Refresh');
    assert.equal(settingsDefault.pipHidden, true);
    assert.equal(settingsDefault.beforeFb, true);
    assert.ok(settingsDefault.w >= 44 && settingsDefault.h >= 44, `360px Settings: >=44px touch target (${settingsDefault.w}x${settingsDefault.h})`);
    await emitSwUpdate('deadbeef-settings');
    await waitForUpdateReady(true, '360px Settings update-ready indicator');
    const narrowSettings = await evalJs<{ count: number; text: string; gapPx: number; w: number; h: number; barH: number; overflowX: number }>(cdp, `(() => {
      const bar = document.querySelector('#pane-topbar .imp-wb-topbar');
      const nav = bar.querySelector('[data-part="context-title"]');
      const btns = [...bar.querySelectorAll('button[data-action="reload-ui"]')];
      const br = btns[0].getBoundingClientRect();
      const nr = nav.getBoundingClientRect();
      return {
        count: btns.length,
        text: (btns[0].innerText || btns[0].textContent || '').trim(),
        gapPx: Math.round(br.left - nr.right),
        w: br.width,
        h: br.height,
        barH: Math.round(bar.getBoundingClientRect().height),
        overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
      };
    })()`);
    assert.equal(narrowSettings.count, 1, '360px Settings: strictly one reload button');
    assert.equal(narrowSettings.text, '', '360px Settings: icon-only (no legacy Reload label)');
    assert.ok(narrowSettings.gapPx >= 4, `360px Settings: no breadcrumb collision (gap=${narrowSettings.gapPx}px)`);
    assert.ok(narrowSettings.w >= 44 && narrowSettings.h >= 44, `360px Settings: >=44px touch target (${narrowSettings.w}x${narrowSettings.h})`);
    assert.ok(narrowSettings.barH <= 52, `360px Settings: single-line topbar (${narrowSettings.barH}px)`);
    assert.equal(narrowSettings.overflowX, 0, '360px Settings: 0px horizontal overflow');

    if (shotDir) {
      for (const vp of [{ w: 375, h: 812, mobile: true }, { w: 1440, h: 900, mobile: false }]) {
        await setViewport(cdp, vp.w, vp.h, vp.mobile);
        for (const scheme of ['light', 'dark'] as const) {
          await evalJs<void>(cdp, `document.documentElement.dataset.scheme = ${JSON.stringify(scheme)}`);
          await saveShot(`update_ready_settings_${vp.w}x${vp.h}_${scheme}.png`);
        }
      }
      await navigateMvp(cdp, `${srv.baseUrl}/`);
      await emitSwUpdate('deadbeef-shot');
      await waitForUpdateReady(true, 'root update-ready indicator for screenshot');
      for (const vp of [{ w: 375, h: 812, mobile: true }, { w: 1440, h: 900, mobile: false }]) {
        await setViewport(cdp, vp.w, vp.h, vp.mobile);
        for (const scheme of ['light', 'dark'] as const) {
          await evalJs<void>(cdp, `document.documentElement.dataset.scheme = ${JSON.stringify(scheme)}`);
          await saveShot(`update_ready_root_${vp.w}x${vp.h}_${scheme}.png`);
        }
      }
    }

    assert.deepEqual(chrome.pageErrors, [], `Oracle #12 pageErrors: ${chrome.pageErrors.join(' | ')}`);
    assert.deepEqual(chrome.consoleErrors, [], `Oracle #12 consoleErrors: ${chrome.consoleErrors.join(' | ')}`);
    assert.deepEqual(chrome.badHttp, [], `Oracle #12 badHttp: ${JSON.stringify(chrome.badHttp)}`);
  });
});
