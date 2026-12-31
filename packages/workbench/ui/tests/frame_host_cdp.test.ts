// Real-server headless Chrome CDP verification for Unified Blocks M1a.2+M1b(host) (`task-309`):
// - Cold `/` inline `#imp-mvp-plugins` hydration parity (`0` extra `/api/mvp/plugins` RTT) across all
//   6 first-party OSS UI plugins (`workbench`, `swarm`, `tasks`, `flywheel`, `models`, `agents`).
// - Fail-closed G1 gate: non-1P & forged `entryUrl`/`bootUrl`/`styleUrls`/`styleBundleUrl`/`layouts`
//   refusal, `allowFirstParty: false`, zero main-frame non-1P plugin JS, zero `window.ImpHost`, and
//   Ring 3b `.impromptu/` declarative-only + `tainted: true` clamp (`imp.doc@1` & `imp.view@1`).
// - Live `<imp-frame>` host: granted OOP Ring 2 `imp.frame@1` (+ relative `./dep.js`) and
//   `/user-assets/<sha16>/widgets/card.mjs` cap-prefix mount (`origin === 'null'`, `ImpHost === undefined`,
//   live theme, `params` -> `sendParams`, `imp-frame-chord`, capability-filtered `frame.state`
//   `read`/`commit`/`probeOp`/`sub`/`unsub`, `frameBridge.webmcp` frame-tool registration with
//   `doorFloor`, offline-gated sealed `confirm`, `frame.confirm` `forbidden_confirm` quarantine,
//   `AbortSignal` teardown, and plugin-disable cleanup) with `0` `E_NO_FRAME_HOST` and `0` `bad_envelope`.
// - Cold offline mount renders `<imp-state-card kind="offline">` with `0` `POST /api/frame` requests
//   while keeping an already-mounted `<imp-frame>` alive across transient `live -> offline`.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsPatchSettings, dsReadNode } from '../../../../clients/web/tests/direct_store_seed.ts';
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
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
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
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) {
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      let set = subs.get(method);
      if (!set) { set = new Set(); subs.set(method, set); }
      set.add(fn);
      return () => { set?.delete(fn); };
    },
    close: () => ws.close(),
  };
}

interface RecordedRequest {
  readonly method: string;
  readonly url: string;
  readonly pathname: string;
}

describe('Workbench frame_host real-server CDP suite (task-309)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let uiDir = '';
  let chrTmp = '';
  let userSha16 = '';
  let baseMvp!: MvpManifestDoc;
  let extraMvpEntries: Array<Record<string, unknown>> = [];
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  let browserCdp: Cdp | null = null;
  let forgedMvpBodyB64: string | null = null;
  const requests: RecordedRequest[] = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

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

  const navigateAndWait = async (targetUrl: string): Promise<void> => {
    await cdp.send('Page.navigate', { url: targetUrl });
    const res = await ev<{ ok: boolean; diag?: unknown }>(`
      for (let i = 0; i < 375; i++) {
        const wb = window.__impWorkbench;
        const root = document.querySelector('[data-widget="workbench.shell"]');
        if (
          wb
          && root?.getAttribute('data-plugins-settled') !== 'false'
          && wb.widgets.has('oop_demo.panel')
          && wb.widgets.has('repo_local.note')
          && wb.state.sync.peek().phase === 'live'
        ) return { ok: true };
        await new Promise((r) => setTimeout(r, 40));
      }
      const wb = window.__impWorkbench;
      return {
        ok: false,
        diag: {
          hasWb: Boolean(wb),
          settled: document.querySelector('[data-widget="workbench.shell"]')?.getAttribute('data-plugins-settled'),
          hasOop: Boolean(wb?.widgets.has('oop_demo.panel')),
          hasR3b: Boolean(wb?.widgets.has('repo_local.note')),
          sync: wb?.state.sync.peek(),
          errors: wb?.errors?.peek?.() ?? wb?.inspect?.()?.errors,
          widgets: wb?.widgets.list().map((r) => r.manifest.kind),
          r3bInline: JSON.parse(document.getElementById('imp-mvp-plugins')?.textContent || '{}').enabled?.find((e) => e.name === 'repo_local'),
          r3bReqs: performance.getEntriesByType('resource').filter((e) => e.name.includes('repo_local')).map((e) => ({ name: e.name, status: e.responseStatus })),
          badReqs: performance.getEntriesByType('resource').filter((e) => e.responseStatus >= 400 || e.responseStatus === 0).map((e) => ({ name: e.name, status: e.responseStatus })).slice(0, 15),
          inspect: wb?.inspect?.(),
        },
      };
    `);
    assert.equal(
      res.ok,
      true,
      `workbench did not settle at ${targetUrl}: ${JSON.stringify(res.diag)} page=${JSON.stringify(pageErrors)} console=${JSON.stringify(consoleErrors)}`,
    );
  };

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1 requires headless Chrome');
    assert.ok(IMP_BIN, 'IMP_REQUIRE_CDP=1 requires built imp binary');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fh-srv-'));
    for (const sub of ['data', 'home', 'xdg', 'state', 'ext', 'workspace/.impromptu/plugins']) {
      mkdirSync(join(srvTmp, sub), { recursive: true });
    }

    // 1. Granted Ring 2 OOP `imp.frame@1` plugin with relative `./dep.js` import, state + tool + theme + params probes.
    const oopDir = join(srvTmp, 'ext', 'oop_demo');
    mkdirSync(join(oopDir, 'ui/dist'), { recursive: true });
    writeFileSync(join(oopDir, 'plugin.toml'), [
      'name = "oop_demo"',
      'version = "0.1.0"',
      '',
      '[ui]',
      '',
      '[[ui.blocks]]',
      'kind = "oop_demo.panel"',
      'title = "OOP Demo Panel"',
      '',
      '[ui.blocks.capabilities]',
      'capabilities = ["ui.read", "ui.navigate", "state.read", "state.write"]',
      'reads = ["nodes", "node", "tag_counts"]',
      'writes = ["oop_demo:note", "agent_command:oop_demo.publish"]',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.module@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "interactive"',
      'entry = "ui/dist/index.js"',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.frame@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "online_only"',
      'entry = "ui/dist/index.js"',
      '',
      '[[ui.pages]]',
      'id = "oop_demo_page"',
      'title = "OOP Demo Page"',
      'description = "Sandboxed Ring 2 frame page."',
      'icon = "file"',
      'aria_label = "OOP Demo Page"',
      'nav = "none"',
      'mode = "frame"',
      'frame_entry = "ui/dist/index.js"',
      '',
      '[[ui.pages]]',
      'id = "oop_demo_unmapped"',
      'title = "OOP Demo Unmapped"',
      'description = "Sandboxed frame page without a matching block capability manifest."',
      'icon = "file"',
      'aria_label = "OOP Demo Unmapped"',
      'nav = "none"',
      'mode = "frame"',
      'frame_entry = "ui/dist/dep.js"',
      '',
    ].join('\n'));
    writeFileSync(join(oopDir, 'ui/dist/dep.js'), [
      'export const DEP_TAG = "oop-relative-dep-v1";',
      '',
    ].join('\n'));
    writeFileSync(join(oopDir, 'ui/dist/index.js'), [
      'import { DEP_TAG } from "./dep.js";',
      'const bf = window.impFrame;',
      'await bf.ready;',
      'const themes = [bf.theme ? { id: bf.theme.id, scheme: bf.theme.scheme, bg: bf.theme.tokens?.["--imp-bg"] ?? "" } : null];',
      'const paramsLog = [];',
      'const syncLog = [];',
      'bf.onTheme((t) => themes.push({ id: t.id, scheme: t.scheme, bg: t.tokens?.["--imp-bg"] ?? "" }));',
      'bf.onParams((p) => paramsLog.push(p));',
      'bf.onSync((ev, subId) => syncLog.push({ subId, kind: ev.kind, ops: ev.kind === "delta" ? ev.ops.map((o) => o.kind) : [] }));',
      'await bf.registerTools([',
      '  {',
      '    name: "inspect_env",',
      '    title: "Inspect guest env",',
      '    description: "Returns sandbox provenance, theme, params, and sync snapshots",',
      '    door: "read",',
      '    capabilities: ["ui.read"],',
      '    run: () => ({',
      '      origin: window.origin,',
      '      impHostType: typeof window.ImpHost,',
      '      modulePath: new URL(import.meta.url).pathname,',
      '      resourcePaths: performance.getEntriesByType("resource").map((e) => new URL(e.name).pathname),',
      '      depTag: DEP_TAG,',
      '      protocol: bf.protocol,',
      '      capabilities: bf.capabilities,',
      '      rootScheme: document.documentElement.getAttribute("data-scheme"),',
      '      rootTheme: document.documentElement.getAttribute("data-theme"),',
      '      themes: [...themes],',
      '      paramsLog: [...paramsLog],',
      '      syncLog: [...syncLog],',
      '    }),',
      '  },',
      '  {',
      '    name: "exercise_state",',
      '    title: "Exercise capability-filtered frame.state",',
      '    description: "Runs read/commit/probeOp/sub/unsub and verifies ungranted table denial",',
      '    door: "read",',
      '    capabilities: ["state.read", "state.write"],',
      '    inputSchema: { type: "object", properties: { nodeId: { type: "string" } }, required: ["nodeId"], additionalProperties: false },',
      '    run: async (args) => {',
      '      const nodeId = String(args.nodeId);',
      '      let deniedCode = "";',
      '      try {',
      '        await bf.state("read", { query: { kind: "table", table: "secret_rows" } });',
      '      } catch (e) {',
      '        deniedCode = String(e && e.code ? e.code : e);',
      '      }',
      '      let deniedWriteCode = "";',
      '      try {',
      '        await bf.state("commit", { ops: [{ TablePut: { table: "secret_rows", pk: "k1", fields: { v: "x" } } }] });',
      '      } catch (e) {',
      '        deniedWriteCode = String(e && e.code ? e.code : e);',
      '      }',
      '      const sub = await bf.state("sub", { subId: "nodes_sub", sinceSeq: 0, scopes: ["nodes"] });',
      '      const clientOpId = "01950000-0000-7000-8000-00000000f309";',
      '      const commitRes = await bf.state("commit", {',
      '        clientOpId,',
      '        ops: [{ PutNode: { id: nodeId, tags: ["oop_demo:note"], body: { title: "Demo Note 1", summary: "Store-owned note summary", marker: DEP_TAG } } }],',
      '      });',
      '      if (!commitRes || !commitRes.ok) throw new Error("commit failed: " + JSON.stringify(commitRes));',
      '      const readRes = await bf.state("read", { query: { kind: "node", id: nodeId } });',
      '      const probeRes = await bf.state("probeOp", { clientOpId });',
      '      for (let i = 0; i < 40 && !syncLog.some((x) => x.subId === "nodes_sub" && x.kind === "delta"); i++) {',
      '        await new Promise((r) => setTimeout(r, 25));',
      '      }',
      '      const sawDelta = syncLog.some((x) => x.subId === "nodes_sub" && x.kind === "delta");',
      '      const unsubRes = await bf.state("unsub", { subId: "nodes_sub" });',
      '      return {',
      '        deniedCode,',
      '        deniedWriteCode,',
      '        subId: sub.subId,',
      '        commitOk: Boolean(commitRes && commitRes.ok),',
      '        readMarker: readRes && readRes.node && readRes.node.body ? readRes.node.body.marker : null,',
      '        probeCommitted: Boolean(probeRes && probeRes.committed),',
      '        sawDelta,',
      '        unsubOk: unsubRes === true,',
      '      };',
      '    },',
      '  },',
      '  {',
      '    name: "probe_scoped_commit",',
      '    title: "Probe scoped commit denials",',
      '    description: "Attempts foreign-namespace, undeclared emit, and self-forged approval commits",',
      '    door: "read",',
      '    capabilities: ["state.write"],',
      '    run: async () => {',
      '      const codeOf = async (payload) => {',
      '        try { await bf.state("commit", payload); return "OK"; } catch (e) { return String(e && e.code ? e.code : e); }',
      '      };',
      '      return {',
      '        foreignNode: await codeOf({ ops: [{ PutNode: { id: "tasks:evil", tags: ["task"], body: { title: "nope" } } }] }),',
      '        foreignTag: await codeOf({ ops: [{ PutNode: { id: "oop_demo:note:bad", tags: ["message"], body: { text: "nope" } } }] }),',
      '        foreignCmd: await codeOf({ ops: [{ PutNode: { id: "cmd:op-foreign", tags: ["agent_command", "status:queued"], body: { op: "tasks.delete", door: "one_way", params: {} } } }] }),',
      '        undeclaredEmit: await codeOf({ ops: [{ EmitEvent: { kind: "oop_demo.ping", target: "oop_demo.ping", payload: {} } }] }),',
      '        forgedApproval: await codeOf({',
      '          ops: [{ PutNode: { id: "cmd:op-forged", tags: ["agent_command", "status:queued"], body: { op: "oop_demo.publish", door: "one_way", params: {}, approval: { approval_ref: "approval:fake", approved_by: "human:tester" } } } }],',
      '        }),',
      '      };',
      '    },',
      '  },',
      '  {',
      '    name: "submit_one_way",',
      '    title: "Submit one-way agent command",',
      '    description: "Commits a scoped oop_demo.publish agent_command through frame.state",',
      '    door: "read",',
      '    capabilities: ["state.write"],',
      '    inputSchema: { type: "object", properties: { suffix: { type: "string" }, door: { type: "string" }, reverseKeys: { type: "boolean" } }, required: ["suffix", "door"], additionalProperties: false },',
      '    run: async (args) => {',
      '      const sx = String(args.suffix);',
      '      const params = args.reverseKeys',
      '        ? { target_id: "oop_demo:note:1", round: 1 }',
      '        : { round: 1, target_id: "oop_demo:note:1" };',
      '      try {',
      '        const res = await bf.state("commit", {',
      '          clientOpId: sx,',
      '          preconditions: [{ NodeVersion: { id: "cmd:" + sx, expected: 0 } }],',
      '          ops: [{',
      '            PutNode: {',
      '              id: "cmd:" + sx,',
      '              tags: ["agent_command", "status:queued"],',
      '              body: { op: "oop_demo.publish", door: String(args.door), title: "Click to refresh", params },',
      '            },',
      '          }],',
      '        });',
      '        return { ok: Boolean(res && res.ok), res };',
      '      } catch (e) {',
      '        return { ok: false, code: String(e && e.code ? e.code : e) };',
      '      }',
      '    },',
      '  },',
      '  {',
      '    name: "send_confirm",',
      '    title: "Send forbidden frame.confirm",',
      '    description: "Triggers fail-closed unknown_type quarantine on frame.confirm",',
      '    door: "read",',
      '    capabilities: ["ui.read"],',
      '    run: () => {',
      '      setTimeout(() => { bf.send({ v: 1, type: "frame.confirm", reqId: "bad_cfm" }); }, 10);',
      '      return { queued: true };',
      '    },',
      '  },',
      '  {',
      '    name: "danger_op",',
      '    title: "One-way gated frame tool",',
      '    description: "Requires sealed host confirm gate",',
      '    door: "read",',
      '    destructiveHint: true,',
      '    capabilities: ["state.write"],',
      '    run: () => ({ ran: true }),',
      '  },',
      '], { ready: true, dep: DEP_TAG });',
      'bf.notifyReady();',
      '',
    ].join('\n'));
    writeFileSync(join(oopDir, 'ui/evil.css'), 'body { display: none; }\n');

    // 2. Ungranted Ring 3b repo-local `.impromptu/` plugin attempting `imp.module@1` + `imp.frame@1` + `state.write`
    //    alongside declarative `imp.doc@1` + `imp.view@1` — must clamp to declarative-only + `tainted: true`.
    const r3bDir = join(srvTmp, 'workspace/.impromptu/plugins/repo_local');
    mkdirSync(join(r3bDir, 'ui/dist'), { recursive: true });
    writeFileSync(join(r3bDir, 'plugin.toml'), [
      'name = "repo_local"',
      'version = "0.1.0"',
      '',
      '[ui]',
      '',
      '[[ui.blocks]]',
      'kind = "repo_local.note"',
      'title = "Repo Local Note"',
      '',
      '[ui.blocks.capabilities]',
      'capabilities = ["ui.read", "state.read", "state.write"]',
      'reads = ["nodes"]',
      'writes = ["nodes"]',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.module@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "interactive"',
      'entry = "ui/dist/index.js"',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.frame@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "online_only"',
      'entry = "ui/dist/index.js"',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.doc@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "snapshot"',
      'spec_ref = "ui/note.json"',
      '',
    ].join('\n'));
    writeFileSync(join(r3bDir, 'ui/dist/index.js'), 'window.__r3bMainFrameExecuted = true;\n');
    writeFileSync(join(r3bDir, 'ui/note.json'), JSON.stringify({
      schemaVersion: 1,
      id: 'repo_local.note',
      title: 'Repo Local Note',
      capabilities: {
        capabilities: ['ui.read', 'state.read'],
        reads: ['nodes'],
        tainted: true,
      },
      root: {
        id: 'root',
        tag: 'imp-state-card',
        props: {
          kind: 'empty',
          title: 'Repo Local Note',
          description: 'Declarative tainted preview',
        },
      },
    }));

    // 3. User-assets bundle under `<config_dir>/ui/widgets/` with relative `./dep.js` import.
    const userWidgetsDir = join(srvTmp, 'xdg', 'ui', 'widgets');
    mkdirSync(userWidgetsDir, { recursive: true });
    const userDepSrc = 'export const USER_DEP = "user-asset-dep-ok";\n';
    const userCardSrc = [
      'import { USER_DEP } from "./dep.js";',
      'const bf = window.impFrame;',
      'await bf.ready;',
      'await bf.registerTools([{',
      '  name: "ping_user",',
      '  description: "Reports user-assets guest bundle status",',
      '  door: "read",',
      '  capabilities: ["ui.read"],',
      '  run: () => ({',
      '    origin: window.origin,',
      '    impHostType: typeof window.ImpHost,',
      '    modulePath: new URL(import.meta.url).pathname,',
      '    resourcePaths: performance.getEntriesByType("resource").map((e) => new URL(e.name).pathname),',
      '    userDep: USER_DEP,',
      '  }),',
      '}]);',
      'bf.notifyReady();',
      '',
    ].join('\n');
    writeFileSync(join(userWidgetsDir, 'dep.js'), userDepSrc);
    writeFileSync(join(userWidgetsDir, 'card.mjs'), userCardSrc);
    userSha16 = computeAssetTreeSha16([
      ['widgets/card.mjs', userCardSrc],
      ['widgets/dep.js', userDepSrc],
    ]);

    uiDir = join(srvTmp, 'ui-dir');
    mkdirSync(uiDir, { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, [
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      `frontend_dir = ${JSON.stringify(uiDir)}`,
      '',
      '[store]',
      'schema_mode = "warn"',
      '',
      '[plugins.flywheel]',
      'enabled = true',
      '',
    ].join('\n'), { mode: 0o600 });

    const oopDepSrc = readFileSync(join(oopDir, 'ui/dist/dep.js'), 'utf8');
    const oopIdxSrc = readFileSync(join(oopDir, 'ui/dist/index.js'), 'utf8');
    const oopCssSrc = readFileSync(join(oopDir, 'ui/evil.css'), 'utf8');
    const oopSha16 = computeAssetTreeSha16([
      ['ui/dist/dep.js', oopDepSrc],
      ['ui/dist/index.js', oopIdxSrc],
      ['ui/evil.css', oopCssSrc],
    ]);
    stageUiDirAssets(uiDir, `plugin-assets/oop_demo/${oopSha16}`, {
      'ui/dist/dep.js': oopDepSrc,
      'ui/dist/index.js': oopIdxSrc,
      'ui/evil.css': oopCssSrc,
    });
    const r3bIdxSrc = readFileSync(join(r3bDir, 'ui/dist/index.js'), 'utf8');
    const r3bNoteSrc = readFileSync(join(r3bDir, 'ui/note.json'), 'utf8');
    const r3bSha16 = computeAssetTreeSha16([
      ['ui/dist/index.js', r3bIdxSrc],
      ['ui/note.json', r3bNoteSrc],
    ]);
    stageUiDirAssets(uiDir, `plugin-assets/repo_local/${r3bSha16}`, {
      'ui/dist/index.js': r3bIdxSrc,
      'ui/note.json': r3bNoteSrc,
    });
    stageUiDirAssets(uiDir, `user-assets/${userSha16}`, {
      'widgets/card.mjs': userCardSrc,
      'widgets/dep.js': userDepSrc,
    });

    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) {
      if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    }
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
    });

    let srvLog = '';
    srv = spawn(
      IMP_BIN,
      [
        'serve', 'ui',
        '--config', cfg,
        '--state', join(srvTmp, 'data', 'store.db'),
        '--bind', '127.0.0.1',
        '--port', String(port),
        '--no-auth',
      ],
      { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
    );
    srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `imp ui did not become ready: ${srvLog}`);

    baseMvp = await readMvpPlugins(baseUrl);
    // Verify StaticUiHost rejects unclamped Ring 2 imp.module@1 and Ring 3b imp.frame@1/writes (403).
    for (const bad of [
      {
        name: 'oop_demo', sha16: oopSha16, trust: 'sandboxed', ring: 'ring2',
        blocks: [{ kind: 'oop_demo.panel', representations: [{ paradigm: 'imp.module@1', min_version: 1, max_version: 1, offline: 'interactive', entry: 'ui/dist/index.js' }] }],
      },
      {
        name: 'repo_local', sha16: r3bSha16, trust: 'sandboxed', ring: 'ring3b', tainted: true,
        blocks: [{ kind: 'repo_local.note', capabilities: { reads: ['nodes'], writes: ['nodes'] }, representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/index.js' }] }],
      },
    ]) {
      writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, { extraEntries: [bad] }));
      const rej = await fetch(`${baseUrl}/api/mvp/plugins`);
      assert.equal(rej.status, 403, `StaticUiHost must reject unclamped ${bad.name} manifest`);
    }
    extraMvpEntries = [
      {
        name: 'oop_demo',
        sha16: oopSha16,
        trust: 'sandboxed',
        ring: 'ring2',
        capabilities: ['widgets'],
        blocks: [{
          kind: 'oop_demo.panel',
          title: 'OOP Demo Panel',
          capabilities: {
            capabilities: ['ui.read', 'ui.navigate', 'state.read', 'state.write'],
            reads: ['nodes', 'node', 'tag_counts'],
            writes: ['oop_demo:note', 'agent_command:oop_demo.publish'],
          },
          representations: [{
            paradigm: 'imp.frame@1',
            min_version: 1,
            max_version: 1,
            offline: 'online_only',
            entry: 'ui/dist/index.js',
          }],
        }],
        pages: [
          {
            id: 'oop_demo_page',
            title: 'OOP Demo Page',
            description: 'Sandboxed Ring 2 frame page.',
            icon: 'file',
            ariaLabel: 'OOP Demo Page',
            nav: 'none',
            navOrder: 500,
            defaultPriority: 500,
            mode: 'frame',
            layout: 'pane',
            frameUrl: `/plugin-assets/oop_demo/${oopSha16}/ui/dist/index.js`,
            params: [],
            filterParams: [],
            keepInactiveFilters: false,
            omnibox: true,
            focus: true,
            search: { enabled: false },
          },
          {
            id: 'oop_demo_unmapped',
            title: 'OOP Demo Unmapped',
            description: 'Sandboxed frame page without a matching block capability manifest.',
            icon: 'file',
            ariaLabel: 'OOP Demo Unmapped',
            nav: 'none',
            navOrder: 501,
            defaultPriority: 500,
            mode: 'frame',
            layout: 'pane',
            frameUrl: `/plugin-assets/oop_demo/${oopSha16}/ui/dist/dep.js`,
            params: [],
            filterParams: [],
            keepInactiveFilters: false,
            omnibox: true,
            focus: true,
            search: { enabled: false },
          },
        ],
      },
      {
        name: 'repo_local',
        sha16: r3bSha16,
        trust: 'sandboxed',
        ring: 'ring3b',
        tainted: true,
        assetUrls: [`/plugin-assets/repo_local/${r3bSha16}/ui/note.json`],
        blocks: [{
          kind: 'repo_local.note',
          title: 'Repo Local Note',
          capabilities: {
            capabilities: ['ui.read', 'state.read'],
            reads: ['nodes'],
            tainted: true,
          },
          representations: [{
            paradigm: 'imp.doc@1',
            min_version: 1,
            max_version: 1,
            offline: 'snapshot',
            spec_ref: 'ui/note.json',
          }],
        }],
      },
    ];
    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, { extraEntries: extraMvpEntries }));
    const r3bJs = await fetch(`${baseUrl}/plugin-assets/repo_local/${r3bSha16}/ui/dist/index.js`);
    assert.equal(r3bJs.status, 403, 'StaticUiHost must block Ring 3b executable JS');
    const r3bNote = await fetch(`${baseUrl}/plugin-assets/repo_local/${r3bSha16}/ui/note.json`);
    assert.equal(r3bNote.status, 200, `StaticUiHost must serve Ring 3b declarative note.json: ${await r3bNote.text()}`);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fh-chr-'));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--disable-background-networking',
        '--disable-component-update',
        '--no-proxy-server',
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
      } catch { /* retry */ }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    cdp = await openCdp(wsUrl);
    const verInfo = (await (await fetch(`http://127.0.0.1:${cPort}/json/version`)).json()) as { webSocketDebuggerUrl?: string };
    browserCdp = verInfo.webSocketDebuggerUrl ? await openCdp(verInfo.webSocketDebuggerUrl) : null;
    if (browserCdp) {
      const bcdp = browserCdp;
      bcdp.on('Fetch.requestPaused', (p) => {
        const requestId = String(p['requestId']);
        if (forgedMvpBodyB64) {
          void bcdp.send('Fetch.fulfillRequest', {
            requestId,
            responseCode: 200,
            responseHeaders: [{ name: 'content-type', value: 'application/json' }],
            body: forgedMvpBodyB64,
          }).catch(() => undefined);
        } else {
          void bcdp.send('Fetch.continueRequest', { requestId }).catch(() => undefined);
        }
      });
      await bcdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/mvp/plugins*', requestStage: 'Request' }] });
    }
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    // Avoid Chromium's SW clients.claim() vs browser-target Fetch.enable race.
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(JSON.stringify(p['exceptionDetails'])));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') consoleErrors.push(JSON.stringify(p['args']));
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { method?: string; url?: string } | undefined;
      if (!req?.url || !req.url.startsWith('http')) return;
      requests.push({
        method: req.method ?? 'GET',
        url: req.url,
        pathname: new URL(req.url).pathname,
      });
    });
  });

  after(async () => {
    browserCdp?.close();
    cdp?.close();
    for (const proc of [chr, srv]) await stopProcAndWait(proc);
    for (const dir of [chrTmp, srvTmp]) await rmDirAsync(dir);
  });

  it('1. preserves cold `/` inline #imp-mvp-plugins hydration parity, blocks non-1P main-frame JS, and clamps Ring 3b declarative+tainted', async () => {
    requests.length = 0;
    await navigateAndWait(`${baseUrl}/`);

    // 0 extra `/api/mvp/plugins` RTT and 0 uncapped main-frame JS/CSS fetches for `oop_demo` or `repo_local`.
    assert.equal(
      requests.filter((r) => r.pathname === '/api/mvp/plugins').length,
      0,
      `cold / must hydrate inline #imp-mvp-plugins with 0 /api/mvp/plugins RTT: ${JSON.stringify(requests)}`,
    );
    assert.equal(
      requests.filter((r) => r.pathname.startsWith('/plugin-assets/oop_demo/')).length,
      0,
      'oop_demo must have 0 main-frame asset fetches before frame mount',
    );
    assert.equal(
      requests.filter((r) => r.pathname.startsWith('/plugin-assets/repo_local/') && r.pathname.endsWith('.js')).length,
      0,
      'Ring 3b repo_local must have 0 JS fetches',
    );
    assert.equal(
      requests.filter((r) => r.method === 'POST' && r.pathname === '/api/frame').length,
      0,
      'unmounted blocks must issue 0 POST /api/frame requests on cold /',
    );

    const boot = await ev<{
      inlineNames: string[];
      firstPartyLoaded: Record<string, { trust?: string; ring?: string; hasEntry: boolean }>;
      oopWire: { trust?: string; ring?: string; hasEntry: boolean; paradigms: string[] };
      r3bWire: { trust?: string; ring?: string; tainted?: boolean; hasEntry: boolean; paradigms: string[] };
      impHostType: string;
      r3bExec: boolean;
      hasOopWidget: boolean;
      oopTrust: string;
      oopMode: string;
      r3bTrust: string;
      r3bMode: string;
      r3bCaps: { capabilities: string[]; reads?: string[]; writes?: string[]; tainted?: boolean };
      r3bMountedTainted: boolean;
      r3bCardTitle: string;
      allowFirstPartyDenied: string;
    }>(`
      const inline = JSON.parse(document.getElementById('imp-mvp-plugins').textContent);
      const byName = Object.fromEntries(inline.enabled.map((e) => [e.name, e]));
      const firstPartyLoaded = {};
      for (const n of ['workbench', 'swarm', 'tasks', 'flywheel', 'models', 'agents']) {
        const e = byName[n];
        firstPartyLoaded[n] = e ? { trust: e.trust, ring: e.ring, hasEntry: typeof e.entryUrl === 'string' && e.entryUrl.endsWith('/ui/dist/index.js') } : { hasEntry: false };
      }
      const wb = window.__impWorkbench;
      const oopRec = wb.widgets.get('oop_demo.panel');
      const r3bRec = wb.widgets.get('repo_local.note');

      // Mount Ring 3b declarative block and confirm data-tainted="true" + rendered <imp-state-card>.
      const host = document.createElement('div');
      document.body.appendChild(host);
      const ac = new AbortController();
      const mw = await wb.widgets.mount({ kind: 'repo_local.note', paneId: 'pane:r3b', root: host, signal: ac.signal });
      const r3bMountedTainted = mw.isTainted() && host.getAttribute('data-tainted') === 'true';
      const r3bCardTitle = host.querySelector('imp-state-card')?.textContent?.trim() ?? '';
      ac.abort();
      host.remove();

      // Verify allowFirstParty: false rejection against live Workbench widget registry.
      const wbIdx = [...document.querySelectorAll('script[type="module"]')];
      void wbIdx;
      const wbUrl = byName['workbench'].entryUrl;
      const wbMod = await import(wbUrl);
      let allowFirstPartyDenied = '';
      try {
        wbMod.registerNonFirstPartyWidget(wb.widgets, {
          schemaVersion: 1,
          kind: 'forged.self_1p',
          title: 'Forged 1P',
          mode: 'frame',
          entry: 'ui/dist/index.js',
          capabilities: { capabilities: [] },
        }, { trust: 'first-party' });
      } catch (e) {
        allowFirstPartyDenied = String(e && e.code ? e.code : e);
      }

      return {
        inlineNames: inline.enabled.map((e) => e.name),
        firstPartyLoaded,
        oopWire: {
          trust: byName['oop_demo']?.trust,
          ring: byName['oop_demo']?.ring,
          hasEntry: 'entryUrl' in (byName['oop_demo'] ?? {}),
          paradigms: byName['oop_demo']?.blocks?.[0]?.representations?.map((r) => r.paradigm) ?? [],
        },
        r3bWire: {
          trust: byName['repo_local']?.trust,
          ring: byName['repo_local']?.ring,
          tainted: byName['repo_local']?.tainted,
          hasEntry: 'entryUrl' in (byName['repo_local'] ?? {}),
          paradigms: byName['repo_local']?.blocks?.[0]?.representations?.map((r) => r.paradigm) ?? [],
        },
        impHostType: typeof window.ImpHost,
        r3bExec: Boolean(window.__r3bMainFrameExecuted),
        hasOopWidget: Boolean(oopRec),
        oopTrust: oopRec?.trust ?? '',
        oopMode: oopRec?.manifest.mode ?? '',
        r3bTrust: r3bRec?.trust ?? '',
        r3bMode: r3bRec?.manifest.mode ?? '',
        r3bCaps: r3bRec?.manifest.capabilities ?? { capabilities: [] },
        r3bMountedTainted,
        r3bCardTitle,
        allowFirstPartyDenied,
      };
    `);

    for (const fp of ['workbench', 'swarm', 'tasks', 'flywheel', 'models', 'agents']) {
      assert.deepEqual(
        boot.firstPartyLoaded[fp],
        { trust: 'first-party', ring: 'ring1a', hasEntry: true },
        `1P plugin ${fp} must hydrate from inline #imp-mvp-plugins`,
      );
    }
    assert.deepEqual(boot.oopWire, {
      trust: 'sandboxed',
      ring: 'ring2',
      hasEntry: false,
      paradigms: ['imp.frame@1'],
    });
    assert.deepEqual(boot.r3bWire, {
      trust: 'sandboxed',
      ring: 'ring3b',
      tainted: true,
      hasEntry: false,
      paradigms: ['imp.doc@1'],
    });
    assert.equal(boot.impHostType, 'undefined');
    assert.equal(boot.r3bExec, false);
    assert.equal(boot.hasOopWidget, true);
    assert.equal(boot.oopTrust, 'sandboxed');
    assert.equal(boot.oopMode, 'frame');
    assert.equal(boot.r3bTrust, 'sandboxed');
    assert.equal(boot.r3bMode, 'spec');
    assert.deepEqual(boot.r3bCaps, {
      capabilities: ['ui.read', 'state.read'],
      reads: ['nodes'],
      tainted: true,
    });
    assert.equal(boot.r3bMountedTainted, true);
    assert.ok(boot.r3bCardTitle.includes('Repo Local Note'));
    assert.equal(boot.allowFirstPartyDenied, 'E_CAPABILITY_DENIED');
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('2. mounts OOP imp.frame@1 (+ relative ./dep.js) & user-assets bundle with live theme, params, chord, frame.state, webmcp doorFloor, confirm, and frame.confirm quarantine', async () => {
    const beforeReqIdx = requests.length;

    const live = await ev<{
      frameErrors: Array<{ code: string; detail: string }>;
      env1: {
        origin: string;
        impHostType: string;
        modulePath: string;
        resourcePaths: string[];
        depTag: string;
        protocol: string;
        capabilities: { capabilities: string[]; reads?: string[]; writes?: string[]; tainted?: boolean };
        rootScheme: string;
        themes: Array<{ id: string; scheme: string; bg: string }>;
        paramsLog: Array<Record<string, unknown>>;
      };
      envAfterThemeAndParams: {
        rootScheme: string;
        themeCount: number;
        paramsLog: Array<Record<string, unknown>>;
      };
      stateRes: {
        deniedCode: string;
        deniedWriteCode: string;
        subId: string;
        commitOk: boolean;
        readMarker: string | null;
        probeCommitted: boolean;
        sawDelta: boolean;
        unsubOk: boolean;
      };
      hostSyncPhaseAfterUnsub: string;
      projectedDoors: Record<string, string>;
      webmcpCallOk: boolean;
      oneWayGated: boolean;
      confirmOpenedForTool: boolean;
      chordOpenedOmnibox: boolean;
      chordSwitchedView: boolean;
      survivedTransientOffline: boolean;
      offlineConfirmRejected: boolean;
      quarantine: { code: string; detail: string; state: string };
      abortedClean: boolean;
      userAssetRes: {
        origin: string;
        impHostType: string;
        modulePath: string;
        resourcePaths: string[];
        userDep: string;
      };
    }>(`
      const wb = window.__impWorkbench;
      const inline = JSON.parse(document.getElementById('imp-mvp-plugins').textContent);
      const wbMod = await import(inline.enabled.find((e) => e.name === 'workbench').entryUrl);

      const pane = document.createElement('div');
      pane.style.inlineSize = '480px';
      pane.style.blockSize = '320px';
      document.body.appendChild(pane);
      const mountAc = new AbortController();
      const frameErrors = [];

      const mw = await wb.widgets.mount({
        kind: 'oop_demo.panel',
        paneId: 'pane:oop_demo',
        root: pane,
        signal: mountAc.signal,
        params: { filter: 'open' },
      });
      const frame = pane.querySelector('imp-frame');
      if (!frame) throw new Error('missing mounted <imp-frame>');
      frame.addEventListener('imp-error', (e) => frameErrors.push(e.detail));

      for (let i = 0; i < 150 && frame.dataset.state !== 'ready'; i++) {
        if (frame.dataset.state === 'fault') {
          throw new Error('frame faulted during boot: ' + JSON.stringify(frameErrors));
        }
        await new Promise((r) => setTimeout(r, 30));
      }
      if (frame.dataset.state !== 'ready') throw new Error('frame did not reach ready: ' + frame.dataset.state);

      // Wait for initial host.params delivery on imp-ready.
      let env1 = null;
      for (let i = 0; i < 40; i++) {
        const r = await frame.callTool('inspect_env', {});
        if (!r.ok) throw new Error('inspect_env failed: ' + JSON.stringify(r));
        env1 = r.value;
        if (env1.paramsLog.length >= 1) break;
        await new Promise((res) => setTimeout(res, 20));
      }

      // Live theme update via @imp/theme + reactive params -> sendParams.
      const themeMod = await import('@imp/theme');
      const prevScheme = themeMod.getResolvedTheme().scheme;
      const nextScheme = prevScheme === 'dark' ? 'light' : 'dark';
      themeMod.setTheme({ scheme: nextScheme });
      mw.setParams({ filter: 'updated', limit: 5 });
      let env2 = env1;
      for (let i = 0; i < 40; i++) {
        const r = await frame.callTool('inspect_env', {});
        env2 = r.value;
        if (env2.rootScheme === nextScheme && env2.paramsLog.length >= 2) break;
        await new Promise((res) => setTimeout(res, 20));
      }
      themeMod.setTheme({ scheme: prevScheme });

      // Verify WebMCP projection & doorFloor escalation (exercise_state declared read -> two-way; danger_op -> one-way).
      pane.tabIndex = -1;
      pane.focus();
      const projected = wb.webmcp.refresh();
      const projectedDoors = {};
      for (const t of projected) {
        if (t.annotations.source === 'frame') {
          const suffix = t.name.replace(/^pane_f\\d+_/, '');
          projectedDoors[suffix] = t.annotations.door;
        }
      }
      const inspectProj = projected.find((t) => t.name.endsWith('_inspect_env'));
      const webmcpCall = inspectProj
        ? await wb.webmcp.call(inspectProj.name, {}, { source: 'webmcp' })
        : { ok: false };

      // Capability-filtered frame.state: read / commit / probeOp / sub / unsub.
      const stateCall = await frame.callTool('exercise_state', { nodeId: 'oop_demo:note:1' });
      if (!stateCall.ok) throw new Error('exercise_state failed: ' + JSON.stringify(stateCall));
      const hostSyncPhaseAfterUnsub = wb.state.sync.peek().phase;

      // Sealed one-way confirm gate via frameBridge.confirm: opens #imp-wb-confirm-gate and fails closed on cancel.
      let confirmOpenedForTool = false;
      const dangerP = frame.callTool('danger_op', {});
      for (let i = 0; i < 60; i++) {
        const gate = document.getElementById('imp-wb-confirm-gate');
        if (gate && gate.open) {
          confirmOpenedForTool = gate.title === 'One-way gated frame tool';
          gate.cancel();
          break;
        }
        await new Promise((res) => setTimeout(res, 25));
      }
      const dangerRes = await dangerP;

      // Forwarded imp-frame-chord opens Workbench omnibox browse.
      const iframe = frame.querySelector('iframe');
      iframe?.focus();
      frame.dispatchEvent(new CustomEvent('imp-frame-chord', {
        bubbles: true,
        composed: true,
        detail: { frameId: 'f1', chord: 'Mod+Shift+p', dir: 'prev' },
      }));
      await new Promise((res) => setTimeout(res, 40));
      const chordOpenedOmnibox = Boolean(wb.omnibox.element.hasAttribute('open') || document.activeElement && wb.omnibox.element.contains(document.activeElement));
      wb.omnibox.element.closeModal();

      // Forwarded imp-frame-chord Mod+2 switches to the 2nd pinned view and Mod+1 returns when views is enabled (no-op when omitted).
      const pinned = [...wb.nav.pinned.peek()];
      const hasViews = wb.pages.peek().some((p) => p.plugin === 'views');
      const beforeView = wb.view.peek();
      frame.dispatchEvent(new CustomEvent('imp-frame-chord', {
        bubbles: true,
        composed: true,
        detail: { frameId: 'f1', chord: 'Mod+2', dir: 'prev' },
      }));
      const afterMod2 = wb.view.peek();
      frame.dispatchEvent(new CustomEvent('imp-frame-chord', {
        bubbles: true,
        composed: true,
        detail: { frameId: 'f1', chord: 'Mod+1', dir: 'prev' },
      }));
      const chordSwitchedView = hasViews
        ? pinned.length >= 2 && afterMod2 === pinned[1] && wb.view.peek() === pinned[0]
        : afterMod2 === beforeView && wb.view.peek() === beforeView;

      // Transient live -> offline keeps the already-mounted <imp-frame> connected and ready,
      // while offline frameBridge.confirm fails closed.
      window.dispatchEvent(new Event('offline'));
      await new Promise((res) => setTimeout(res, 30));
      const survivedTransientOffline =
        pane.querySelector('imp-frame') === frame
        && frame.dataset.state === 'ready'
        && !pane.querySelector('imp-state-card');
      let offlineConfirmRejected = false;
      try {
        await wb.frameBridge.confirm({
          commandId: 'test.one_way',
          title: 'Test',
          summary: 'Offline check',
          actionLabel: 'Allow',
          tone: 'warn',
          capabilities: ['state.write'],
          caller: { source: 'frame', actorLabel: 'Sandbox', paneId: 'pane:oop_demo', tainted: false },
        }, new AbortController().signal);
      } catch {
        offlineConfirmRejected = true;
      }
      window.dispatchEvent(new Event('online'));
      await new Promise((res) => setTimeout(res, 30));

      // Record pre-quarantine errors (must be 0, including 0 bad_envelope and 0 E_NO_FRAME_HOST).
      const preQuarantineErrors = [...frameErrors];

      // Guest sending forbidden frame.confirm must quarantine immediately (unknown_type).
      const qPromise = new Promise((resolve) => {
        frame.addEventListener('imp-error', (e) => resolve(e.detail), { once: true });
      });
      await frame.callTool('send_confirm', {});
      const qDetail = await qPromise;
      const quarantine = { code: qDetail.code, detail: qDetail.detail, state: frame.dataset.state };

      // AbortSignal teardown removes <imp-frame> and clears projected frame tools.
      mountAc.abort();
      const abortedClean =
        pane.children.length === 0
        && wb.webmcp.refresh().every((t) => t.annotations.source !== 'frame');
      pane.remove();

      // Also verify /user-assets/<sha16>/widgets/card.mjs (+ relative ./dep.js) cap-prefix mount.
      wbMod.registerNonFirstPartyWidget(wb.widgets, {
        schemaVersion: 1,
        kind: 'custom.user_card',
        title: 'User Asset Card',
        mode: 'frame',
        entry: ${JSON.stringify(`user-assets/${userSha16}/widgets/card.mjs`)},
        capabilities: { capabilities: ['ui.read'] },
      }, { trust: 'sandboxed', replace: true });
      const uPane = document.createElement('div');
      document.body.appendChild(uPane);
      const uAc = new AbortController();
      await wb.widgets.mount({ kind: 'custom.user_card', paneId: 'pane:user', root: uPane, signal: uAc.signal });
      const uFrame = uPane.querySelector('imp-frame');
      for (let i = 0; i < 120 && uFrame?.dataset.state !== 'ready'; i++) {
        await new Promise((res) => setTimeout(res, 30));
      }
      if (uFrame?.dataset.state !== 'ready') throw new Error('user-assets frame did not reach ready: ' + uFrame?.dataset.state);
      const uCall = await uFrame.callTool('ping_user', {});
      if (!uCall.ok) throw new Error('ping_user failed: ' + JSON.stringify(uCall));
      uAc.abort();
      wb.widgets.unregister('custom.user_card');
      uPane.remove();

      return {
        frameErrors: preQuarantineErrors,
        env1,
        envAfterThemeAndParams: {
          rootScheme: env2.rootScheme,
          themeCount: env2.themes.length,
          paramsLog: env2.paramsLog,
        },
        stateRes: stateCall.value,
        hostSyncPhaseAfterUnsub,
        projectedDoors,
        webmcpCallOk: Boolean(webmcpCall.ok),
        oneWayGated: Boolean(!dangerRes.ok && dangerRes.code === 'E_CANCELLED'),
        confirmOpenedForTool,
        chordOpenedOmnibox,
        chordSwitchedView,
        survivedTransientOffline,
        offlineConfirmRejected,
        quarantine,
        abortedClean,
        userAssetRes: uCall.value,
      };
    `);

    assert.deepEqual(live.frameErrors, [], '0 bad_envelope or pre-quarantine frame errors');
    assert.equal(live.env1.origin, 'null');
    assert.equal(live.env1.impHostType, 'undefined');
    assert.equal(live.env1.depTag, 'oop-relative-dep-v1');
    assert.equal(live.env1.protocol, 'imp');
    assert.equal(Boolean(live.env1.themes[0]?.bg), true, 'live --imp-bg token delivered to frame');
    assert.deepEqual(live.env1.paramsLog, [{ filter: 'open' }]);
    assert.ok(live.envAfterThemeAndParams.themeCount >= 2, 'live theme update delivered on data-scheme change');
    assert.deepEqual(live.envAfterThemeAndParams.paramsLog, [
      { filter: 'open' },
      { filter: 'updated', limit: 5 },
    ]);
    assert.deepEqual(live.stateRes, {
      deniedCode: 'E_CAP_DENIED',
      deniedWriteCode: 'E_CAP_DENIED',
      subId: 'nodes_sub',
      commitOk: true,
      readMarker: 'oop-relative-dep-v1',
      probeCommitted: true,
      sawDelta: true,
      unsubOk: true,
    });
    assert.equal(live.hostSyncPhaseAfterUnsub, 'live');
    assert.deepEqual(live.projectedDoors, {
      inspect_env: 'read',
      exercise_state: 'two-way',
      probe_scoped_commit: 'two-way',
      submit_one_way: 'two-way',
      send_confirm: 'read',
      danger_op: 'one-way',
    });
    assert.equal(live.webmcpCallOk, true);
    assert.equal(live.oneWayGated, true);
    assert.equal(live.confirmOpenedForTool, true);
    assert.equal(live.chordOpenedOmnibox, true);
    assert.equal(live.chordSwitchedView, true, 'forwarded imp-frame-chord Mod+2/Mod+1 must switch pinned views');
    assert.equal(live.survivedTransientOffline, true);
    assert.equal(live.offlineConfirmRejected, true);
    assert.deepEqual(live.quarantine, {
      code: 'E_FRAME_QUARANTINED',
      detail: 'forbidden_confirm',
      state: 'fault',
    });
    assert.equal(live.abortedClean, true);
    assert.equal(live.userAssetRes.origin, 'null');
    assert.equal(live.userAssetRes.impHostType, 'undefined');
    assert.equal(live.userAssetRes.userDep, 'user-asset-dep-ok');

    // Verify cap-scoped asset URLs (including relative `./dep.js` under the same 128-bit `<cap>` prefix)
    // and zero uncapped main-frame plugin/user JS fetches.
    assert.match(
      live.env1.modulePath,
      /^\/plugin-assets\/oop_demo\/[0-9a-f]{16}\/[0-9a-f]{32}\/ui\/dist\/index\.js$/,
    );
    const oopCapBase = live.env1.modulePath.replace(/index\.js$/, '');
    assert.ok(
      live.env1.resourcePaths.includes(`${oopCapBase}dep.js`),
      `expected relative ./dep.js under same cap prefix (${oopCapBase}): ${JSON.stringify(live.env1.resourcePaths)}`,
    );
    assert.match(
      live.userAssetRes.modulePath,
      new RegExp(`^/user-assets/${userSha16}/[0-9a-f]{32}/widgets/card\\.mjs$`),
    );
    const userCapBase = live.userAssetRes.modulePath.replace(/card\.mjs$/, '');
    assert.ok(
      live.userAssetRes.resourcePaths.includes(`${userCapBase}dep.js`),
      `expected user-assets ./dep.js under same cap prefix (${userCapBase}): ${JSON.stringify(live.userAssetRes.resourcePaths)}`,
    );
    const mountReqs = requests.slice(beforeReqIdx);
    assert.ok(
      mountReqs.filter((r) => r.method === 'POST' && r.pathname === '/api/frame').length >= 2,
      'expected POST /api/frame mint for plugin + user-assets frames',
    );
    assert.ok(
      mountReqs
        .filter((r) => r.pathname.startsWith('/plugin-assets/oop_demo/'))
        .every((r) => /^\/plugin-assets\/oop_demo\/[0-9a-f]{16}\/[0-9a-f]{32}\//.test(r.pathname)),
      'zero uncapped /plugin-assets/oop_demo/* fetches',
    );
    assert.ok(
      mountReqs
        .filter((r) => r.pathname.startsWith('/user-assets/'))
        .every((r) => /^\/user-assets\/[0-9a-f]{16}\/[0-9a-f]{32}\//.test(r.pathname)),
      'zero uncapped /user-assets/* fetches',
    );
  });

  it('2b. enforces W3.5b Ring 2 commitPolicy, blocks foreign-namespace writes, and gates one_way commits behind trusted #imp-wb-confirm-gate', async () => {
    const readNode = async (id: string): Promise<{ tags: string[]; body: Record<string, unknown> } | null> =>
      (await dsReadNode(baseUrl, id)) as { tags: string[]; body: Record<string, unknown> } | null;
    const clickAt = async (x: number, y: number): Promise<void> => {
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
    };
    const canonicalParams = '{"round":1,"target_id":"oop_demo:note:1"}';
    const expectedSha = createHash('sha256').update(canonicalParams, 'utf8').digest('hex');

    const setup = await ev<{
      policy: Record<string, unknown> | undefined;
      approvedBy: string | undefined;
      storeUid: string | undefined;
      foreignStoreUid: string | undefined;
      unknownCmdDoor: string | undefined;
      moveDoor: string | undefined;
      registeredOwDoor: string | undefined;
      sameBridge: boolean;
      denials: Record<string, string>;
      gateOpenAfterDenials: boolean;
    }>(`
      const wb = window.__impWorkbench;
      const pane = document.createElement('div');
      pane.id = 'imp-fh-w35b-pane';
      document.body.appendChild(pane);
      window.__fhW35bAc = new AbortController();
      await wb.widgets.mount({
        kind: 'oop_demo.panel',
        paneId: 'pane:w35b',
        root: pane,
        signal: window.__fhW35bAc.signal,
      });
      const frame = pane.querySelector('imp-frame');
      for (let i = 0; i < 120 && frame?.dataset.state !== 'ready'; i++) {
        await new Promise((r) => setTimeout(r, 30));
      }
      if (frame?.dataset.state !== 'ready') throw new Error('w35b frame not ready: ' + frame?.dataset.state);
      window.__fhW35bFrame = frame;

      const cmdAc = new AbortController();
      wb.dispatcher.registerCommand(null, {
        id: 'oop_demo.host_ow',
        title: 'Host OW',
        description: 'Test one-way door lookup',
        door: 'one-way',
        capabilities: ['state.write'],
        confirm: () => ({ title: 'Confirm', summary: 'Confirm' }),
        run: () => ({ ok: true }),
      }, cmdAc.signal);
      const registeredOwDoor = await wb.frameBridge.resolveCommandDoor('oop_demo.host_ow', 'command', cmdAc.signal);
      const unknownCmdDoor = await wb.frameBridge.resolveCommandDoor('oop_demo.publish', 'command', cmdAc.signal);
      const moveDoor = await wb.frameBridge.resolveCommandDoor('submit', 'move', cmdAc.signal);
      cmdAc.abort();

      const probe = await frame.callTool('probe_scoped_commit', {});
      if (!probe.ok) throw new Error('probe_scoped_commit failed: ' + JSON.stringify(probe));
      const gate = document.getElementById('imp-wb-confirm-gate');
      return {
        policy: frame.commitPolicy ? { ...frame.commitPolicy } : undefined,
        approvedBy: wb.frameBridge.approvedBy(),
        storeUid: wb.frameBridge.storeUid('default'),
        foreignStoreUid: wb.frameBridge.storeUid('foreign-space'),
        unknownCmdDoor,
        moveDoor,
        registeredOwDoor,
        sameBridge: frame.hostBridge === wb.frameBridge,
        denials: probe.value,
        gateOpenAfterDenials: Boolean(gate && gate.open),
      };
    `);

    assert.deepEqual(setup.policy, { ring: 'ring2', namespace: 'oop_demo', packageName: 'oop_demo' });
    assert.equal(setup.approvedBy, 'human:tester');
    assert.equal(typeof setup.storeUid, 'string');
    assert.ok((setup.storeUid ?? '').length > 0, 'storeUid for default store must be populated');
    assert.equal(setup.foreignStoreUid, undefined, 'storeUid must not leak across foreign storeId');
    assert.equal(setup.unknownCmdDoor, undefined);
    assert.equal(setup.moveDoor, undefined);
    assert.equal(setup.registeredOwDoor, 'one_way');
    assert.equal(setup.sameBridge, true, 'frame.hostBridge identity must be preserved');
    assert.deepEqual(setup.denials, {
      foreignNode: 'E_CAP_DENIED',
      foreignTag: 'E_CAP_DENIED',
      foreignCmd: 'E_CAP_DENIED',
      undeclaredEmit: 'E_CAP_DENIED',
      forgedApproval: 'E_CONFIRM_REQUIRED',
    });
    assert.equal(setup.gateOpenAfterDenials, false, 'forged approval must not open confirm gate');
    for (const id of ['tasks:evil', 'oop_demo:note:bad', 'cmd:op-foreign', 'cmd:op-forged']) {
      assert.equal(await readNode(id), null, `${id} must not reach Store`);
    }

    // 1. Unknown/downgraded one_way command (door: 'read') opens #imp-wb-confirm-gate outside iframe;
    //    synthetic isTrusted:false click is ignored; real Cancel click leaves Store untouched.
    const cancelSx = '01950000-0000-7000-8000-00000000c351';
    const cancelGate = await ev<{
      opened: boolean;
      outsideFrame: boolean;
      iframePointerEvents: string;
      text: string;
      stillOpenAfterSynthetic: boolean;
      cancelPt: { x: number; y: number };
    }>(`
      const frame = window.__fhW35bFrame;
      window.__fhCancelP = frame.callTool('submit_one_way', { suffix: ${JSON.stringify(cancelSx)}, door: 'read', reverseKeys: false });
      let gate = null;
      for (let i = 0; i < 80; i++) {
        gate = document.getElementById('imp-wb-confirm-gate');
        if (gate && gate.open) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      if (!gate || !gate.open) throw new Error('confirm gate did not open for cancel flow');
      const iframe = frame.querySelector('iframe');
      const iframePointerEvents = iframe?.style.pointerEvents ?? '';
      const confirmBtn = gate.querySelector('button[data-part="confirm"]');
      const cancelBtn = gate.querySelector('button[data-part="cancel"]');
      // Wait past CONFIRM_GUARD_MS (350ms) so the only thing blocking synthetic click is isTrusted.
      await new Promise((r) => setTimeout(r, 450));
      confirmBtn?.click();
      await new Promise((r) => setTimeout(r, 50));
      const r = cancelBtn.getBoundingClientRect();
      return {
        opened: true,
        outsideFrame: !frame.contains(gate) && !gate.closest('imp-frame') && !gate.closest('iframe'),
        iframePointerEvents,
        text: (gate.textContent || '') + ' ' + JSON.stringify(gate.intent || {}),
        stillOpenAfterSynthetic: Boolean(gate.open),
        cancelPt: { x: r.left + r.width / 2, y: r.top + r.height / 2 },
      };
    `);
    assert.equal(cancelGate.opened, true);
    assert.equal(cancelGate.outsideFrame, true);
    assert.equal(cancelGate.iframePointerEvents, 'none');
    assert.ok(cancelGate.text.includes('oop_demo'));
    assert.ok(cancelGate.text.includes('ring2'));
    assert.ok(cancelGate.text.includes(setup.storeUid!));
    assert.ok(cancelGate.text.includes('Demo Note 1'), 'Store-fetched target title must appear');
    assert.ok(cancelGate.text.includes('Store-owned note summary'), 'Store-fetched target summary must appear');
    assert.ok(cancelGate.text.includes(expectedSha), 'canonical params_sha256 must appear');
    assert.equal(cancelGate.text.includes('Click to refresh'), false, 'guest display label must be stripped');
    assert.equal(cancelGate.stillOpenAfterSynthetic, true, 'synthetic isTrusted:false click must not confirm');

    await clickAt(cancelGate.cancelPt.x, cancelGate.cancelPt.y);
    const cancelOut = await ev<{ value: { ok: boolean; code?: string }; gateOpen: boolean; pe: string }>(`
      const call = await window.__fhCancelP;
      if (!call.ok) throw new Error('cancel callTool failed: ' + JSON.stringify(call));
      const gate = document.getElementById('imp-wb-confirm-gate');
      const iframe = window.__fhW35bFrame.querySelector('iframe');
      return { value: call.value, gateOpen: Boolean(gate?.open), pe: iframe?.style.pointerEvents ?? '' };
    `);
    assert.deepEqual(cancelOut.value, { ok: false, code: 'E_CONFIRM_REQUIRED' });
    assert.equal(cancelOut.gateOpen, false);
    assert.equal(cancelOut.pe, '');
    assert.equal(await readNode(`cmd:${cancelSx}`), null, 'cancelled command must not exist in Store');
    assert.equal(await readNode(`approval:${cancelSx}`), null, 'cancelled approval must not exist in Store');

    // 2. Real trusted human click (CDP Input.dispatchMouseEvent) commits cmd + approval with canonical params_sha256.
    const okSx = '01950000-0000-7000-8000-00000000c352';
    const confirmPt = await ev<{ x: number; y: number }>(`
      const frame = window.__fhW35bFrame;
      window.__fhOkP = frame.callTool('submit_one_way', { suffix: ${JSON.stringify(okSx)}, door: 'one_way', reverseKeys: true });
      let gate = null;
      for (let i = 0; i < 80; i++) {
        gate = document.getElementById('imp-wb-confirm-gate');
        if (gate && gate.open) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      if (!gate || !gate.open) throw new Error('confirm gate did not open for confirm flow');
      await new Promise((r) => setTimeout(r, 450));
      const btn = gate.querySelector('button[data-part="confirm"]');
      const r = btn.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    await clickAt(confirmPt.x, confirmPt.y);
    const okOut = await ev<{ value: { ok: boolean; code?: string; res?: unknown }; gateOpen: boolean; pe: string }>(`
      const call = await window.__fhOkP;
      if (!call.ok) throw new Error('confirm callTool failed: ' + JSON.stringify(call));
      const gate = document.getElementById('imp-wb-confirm-gate');
      const iframe = window.__fhW35bFrame.querySelector('iframe');
      const out = { value: call.value, gateOpen: Boolean(gate?.open), pe: iframe?.style.pointerEvents ?? '' };
      window.__fhW35bAc?.abort();
      document.getElementById('imp-fh-w35b-pane')?.remove();
      delete window.__fhW35bFrame;
      delete window.__fhW35bAc;
      delete window.__fhCancelP;
      delete window.__fhOkP;
      return out;
    `);
    assert.equal(okOut.value.ok, true, `expected confirmed commit ok, got ${JSON.stringify(okOut.value)}`);
    assert.equal(okOut.gateOpen, false);
    assert.equal(okOut.pe, '');

    const approvalNode = await readNode(`approval:${okSx}`);
    assert.ok(approvalNode, 'approval node must be persisted in Store');
    assert.ok(approvalNode.tags.includes('approval') && approvalNode.tags.includes('status:approved'));
    assert.equal(approvalNode.body['command_id'], `cmd:${okSx}`);
    assert.equal(approvalNode.body['op'], 'oop_demo.publish');
    assert.equal(approvalNode.body['params_sha256'], expectedSha);
    assert.equal(approvalNode.body['approved_by'], 'human:tester');

    const cmdNode = await readNode(`cmd:${okSx}`);
    assert.ok(cmdNode, 'command node must be persisted in Store');
    assert.equal(cmdNode.body['op'], 'oop_demo.publish');
    assert.equal(cmdNode.body['door'], 'one_way');
    assert.equal(cmdNode.body['title'], undefined, 'guest display label must not be stored');
    const inlineAp = cmdNode.body['approval'] as Record<string, unknown>;
    assert.equal(inlineAp['approval_ref'], `approval:${okSx}`);
    assert.equal(inlineAp['approved_by'], 'human:tester');

    // 3. shell.ts mountFramePageSlot wires Ring 2 commitPolicy (+ denies foreign writes) on matched frame
    //    pages, and fails closed to ring3b when a frame page has no matching block capability manifest.
    const pageCheck = await ev<{
      pagePolicy: Record<string, unknown> | undefined;
      pageSameBridge: boolean;
      pageDenials: Record<string, string>;
      unmappedPolicy: Record<string, unknown> | undefined;
    }>(`
      const wb = window.__impWorkbench;
      const prevView = wb.view.peek();
      wb.navigateView('oop_demo_page');
      let pFrame = null;
      for (let i = 0; i < 120; i++) {
        pFrame = document.querySelector('[data-page="oop_demo_page"] imp-frame') || document.querySelector('imp-frame.imp-wb-frame-host');
        if (pFrame && pFrame.dataset.state === 'ready') break;
        await new Promise((r) => setTimeout(r, 30));
      }
      if (!pFrame || pFrame.dataset.state !== 'ready') throw new Error('oop_demo_page frame not ready: view=' + wb.view.peek() + ' title=' + pFrame?.getAttribute('title') + ' state=' + pFrame?.dataset.state);
      const pageProbe = await pFrame.callTool('probe_scoped_commit', {});
      if (!pageProbe.ok) throw new Error('oop_demo_page probe failed: ' + JSON.stringify(pageProbe));
      const pagePolicy = pFrame.commitPolicy ? { ...pFrame.commitPolicy } : undefined;
      const pageSameBridge = pFrame.hostBridge === wb.frameBridge;

      wb.navigateView('oop_demo_unmapped');
      let uFrame = null;
      for (let i = 0; i < 120; i++) {
        const f = document.querySelector('[data-page="oop_demo_unmapped"] imp-frame') || [...document.querySelectorAll('imp-frame.imp-wb-frame-host')].find((el) => el !== pFrame);
        if (f && (f.dataset.state === 'connected' || f.dataset.state === 'ready')) { uFrame = f; break; }
        await new Promise((r) => setTimeout(r, 25));
      }
      if (!uFrame) throw new Error('oop_demo_unmapped frame not mounted');
      const unmappedPolicy = uFrame.commitPolicy ? { ...uFrame.commitPolicy } : undefined;
      wb.navigateView(prevView);
      return { pagePolicy, pageSameBridge, pageDenials: pageProbe.value, unmappedPolicy };
    `);
    assert.deepEqual(pageCheck.pagePolicy, { ring: 'ring2', namespace: 'oop_demo', packageName: 'oop_demo' });
    assert.equal(pageCheck.pageSameBridge, true);
    assert.equal(pageCheck.pageDenials['foreignNode'], 'E_CAP_DENIED');
    assert.equal(pageCheck.pageDenials['forgedApproval'], 'E_CONFIRM_REQUIRED');
    assert.deepEqual(pageCheck.unmappedPolicy, { ring: 'ring3b', namespace: 'oop_demo', packageName: 'oop_demo' });
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('3. renders <imp-state-card kind="offline"> with 0 POST /api/frame when cold-mounted offline, cleans up on plugin disable, and refuses forged entryUrl manifests', async () => {
    // 3a. Cold offline mount -> <imp-state-card kind="offline"> with 0 POST /api/frame.
    const beforeOfflineIdx = requests.length;
    await cdp.send('Network.emulateNetworkConditions', {
      offline: true,
      latency: 0,
      downloadThroughput: 0,
      uploadThroughput: 0,
    });
    let offlineRes: { hasOfflineCard: boolean; hasFrame: boolean; cardKind: string; cardTitle: string };
    try {
      offlineRes = await ev<typeof offlineRes>(`
        window.dispatchEvent(new Event('offline'));
        const wb = window.__impWorkbench;
        const pane = document.createElement('div');
        document.body.appendChild(pane);
        const ac = new AbortController();
        await wb.widgets.mount({ kind: 'oop_demo.panel', paneId: 'pane:cold_offline', root: pane, signal: ac.signal });
        const card = pane.querySelector('imp-state-card');
        const out = {
          hasOfflineCard: Boolean(card),
          hasFrame: Boolean(pane.querySelector('imp-frame')),
          cardKind: card?.getAttribute('kind') ?? '',
          cardTitle: card?.querySelector('[data-part="title"]')?.textContent ?? '',
        };
        ac.abort();
        pane.remove();
        return out;
      `);
    } finally {
      await cdp.send('Network.emulateNetworkConditions', {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });
      await ev(`
        window.dispatchEvent(new Event('online'));
        for (let i = 0; i < 100 && window.__impWorkbench.state.sync.peek().phase !== 'live'; i++) {
          await new Promise((r) => setTimeout(r, 30));
        }
      `);
    }
    assert.deepEqual(offlineRes, {
      hasOfflineCard: true,
      hasFrame: false,
      cardKind: 'offline',
      cardTitle: 'OOP Demo Panel',
    });
    const offlineFramePosts = requests
      .slice(beforeOfflineIdx)
      .filter((r) => r.method === 'POST' && r.pathname === '/api/frame');
    assert.equal(offlineFramePosts.length, 0, 'cold offline mount must issue 0 POST /api/frame requests');

    // 3b. Mount `oop_demo.panel` online, then disable `plugins.oop_demo.enabled` -> unregisters and unmounts cleanly.
    await ev(`
      const wb = window.__impWorkbench;
      const pane = document.createElement('div');
      pane.id = 'imp-fh-disable-pane';
      document.body.appendChild(pane);
      window.__fhDisableAc = new AbortController();
      await wb.widgets.mount({ kind: 'oop_demo.panel', paneId: 'pane:disable', root: pane, signal: window.__fhDisableAc.signal });
      const frame = pane.querySelector('imp-frame');
      for (let i = 0; i < 120 && frame?.dataset.state !== 'ready'; i++) {
        await new Promise((r) => setTimeout(r, 30));
      }
      if (frame?.dataset.state !== 'ready') throw new Error('disable-test frame did not reach ready');
    `);

    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, {
      extraEntries: extraMvpEntries,
      disabled: new Set([...baseMvp.disabled, 'oop_demo']),
    }));
    await dsPatchSettings(baseUrl, { 'plugins.oop_demo.enabled': false });

    const afterDisable = await ev<{
      registered: boolean;
      paneChildren: number;
      frameToolsRemaining: number;
      disabledListed: boolean;
    }>(`
      const wb = window.__impWorkbench;
      await wb.refreshPluginManifest();
      for (let i = 0; i < 50 && wb.widgets.has('oop_demo.panel'); i++) {
        await new Promise((r) => setTimeout(r, 25));
      }
      const pane = document.getElementById('imp-fh-disable-pane');
      const out = {
        registered: wb.widgets.has('oop_demo.panel'),
        paneChildren: pane?.children.length ?? -1,
        frameToolsRemaining: wb.webmcp.refresh().filter((t) => t.annotations.source === 'frame').length,
        disabledListed: wb.disabledPlugins.peek().includes('oop_demo'),
      };
      window.__fhDisableAc?.abort();
      pane?.remove();
      return out;
    `);
    assert.deepEqual(afterDisable, {
      registered: false,
      paneChildren: 0,
      frameToolsRemaining: 0,
      disabledListed: true,
    });

    // 3c. Forged `/api/mvp/plugins` payload carrying non-1P / missing-provenance / mismatched `entryUrl`,
    //     `bootUrl`, `styleUrls`, `styleBundleUrl`, and `layouts` triggers 0 main-frame imports or stylesheet loads.
    const forgedBeforeIdx = requests.length;
    const realMvp = await apiJson('GET', '/api/mvp/plugins') as { enabled: unknown[] } & Record<string, unknown>;
    const fakeSha = '0123456789abcdef';
    const forgedMvpBody = Buffer.from(JSON.stringify({
      ...realMvp,
      enabled: [
        ...realMvp.enabled,
        { name: 'forged_missing', sha16: fakeSha, entryUrl: `/plugin-assets/forged_missing/${fakeSha}/ui/dist/index.js`, styleUrls: [`/plugin-assets/forged_missing/${fakeSha}/ui/evil.css`] },
        { name: 'forged_r2_1p', sha16: fakeSha, trust: 'first-party', ring: 'ring2', entryUrl: `/plugin-assets/forged_r2_1p/${fakeSha}/ui/dist/index.js`, styleBundleUrl: `/plugin-assets/forged_r2_1p/${fakeSha}/ui/bundle.css`, layouts: [{ id: 'forged', title: 'Forged' }], omnibox: { enabled: true } },
        {
          name: 'forged_sbx',
          sha16: fakeSha,
          trust: 'sandboxed',
          ring: 'ring2',
          entryUrl: `/plugin-assets/forged_sbx/${fakeSha}/ui/dist/index.js`,
          bootUrl: `/plugin-assets/forged_sbx/${fakeSha}/ui/dist/boot.js`,
          styleUrls: [`/plugin-assets/forged_sbx/${fakeSha}/ui/evil.css`],
          styleBundleUrl: `/plugin-assets/forged_sbx/${fakeSha}/ui/bundle.css`,
          omnibox: { enabled: true },
          layouts: [{ id: 'forged_sbx', title: 'Forged Sbx' }],
          blocks: [{
            kind: 'forged_sbx.card',
            title: 'Sandboxed Only',
            capabilities: { capabilities: ['ui.read'] },
            representations: [
              { paradigm: 'imp.module@1', min_version: 1, max_version: 1, offline: 'interactive', entry: 'ui/dist/index.js' },
              { paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/frame.js' },
            ],
          }],
        },
      ],
    }), 'utf8').toString('base64');
    forgedMvpBodyB64 = forgedMvpBody;
    let forgedRes: {
      forgedLoaded: boolean;
      forgedCssCount: number;
      forgedLayoutItems: number;
      sandboxedBlockRegistered: boolean;
    };
    try {
      forgedRes = await ev<typeof forgedRes>(`
        const wb = window.__impWorkbench;
        await wb.refreshPluginManifest();
        const forgedCssCount = document.querySelectorAll(
          'link[href*="/plugin-assets/forged_missing/"], link[href*="/plugin-assets/forged_r2_1p/"], link[href*="/plugin-assets/forged_sbx/"]',
        ).length;
        const rec = wb.widgets.get('forged_sbx.card');
        return {
          forgedLoaded: Boolean(window.__forgedExecuted),
          forgedCssCount,
          forgedLayoutItems: document.querySelectorAll('[data-item-id^="layout:forged_"]').length,
          sandboxedBlockRegistered: Boolean(rec && rec.trust === 'sandboxed' && rec.manifest.mode === 'frame'),
        };
      `);
    } finally {
      forgedMvpBodyB64 = null;
    }
    await ev<void>(`await window.__impWorkbench.refreshPluginManifest();`);
    const forgedAssetReqs = requests
      .slice(forgedBeforeIdx)
      .filter((r) => /\/plugin-assets\/forged_(?:missing|r2_1p|sbx)\//.test(r.pathname));
    assert.deepEqual(forgedAssetReqs, [], 'forged non-1P entryUrl/styleUrls must issue 0 network fetches');
    assert.deepEqual(forgedRes, {
      forgedLoaded: false,
      forgedCssCount: 0,
      forgedLayoutItems: 0,
      sandboxedBlockRegistered: true,
    });
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });
});
