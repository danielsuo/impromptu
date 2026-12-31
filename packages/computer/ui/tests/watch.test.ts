// Unit & budget tests for packages/computer/ui (OSS-pure, <= 960 B gz lazy entry, zero cross-plugin imports).
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const CU_UI = resolve(HERE, '..');
const CU_DIR = resolve(CU_UI, '..');
const REPO_ROOT = resolve(CU_DIR, '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const cand = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [app, frameTx, frameHost, auxViews, hostClient, dispatchMod, doorsMod, formatMod] = await Promise.all([
  import('../watch_app.ts'),
  import('@imp/core/transports/frame'),
  import('../../../workbench/ui/frame_host.ts'),
  import('../../../workbench/ui/aux_views.ts'),
  import('@imp/core/host/client'),
  import('@imp/core/dispatch'),
  import('@imp/core/doors'),
  import('@imp/core/format'),
]);

describe('packages/computer/ui watch contract & budgets', () => {
  it('keeps lazy watch.js <= 960 B gz, logical CSS, plugin-owned shortcuts, and Mod+Period parity', () => {
    const entry = readFileSync(resolve(CU_UI, 'dist/watch.js'));
    const gz = gzipSync(entry, { level: 9 }).byteLength;
    assert.ok(gz <= 960, `watch.js gz ${gz} > 960 B`);
    assert.ok(frameTx.FRAME_CHORDS.has('Mod+Period'), 'FRAME_CHORDS must include Mod+Period');
    const frameRs = readFileSync(resolve(REPO_ROOT, 'clients/web/src/frame.rs'), 'utf8');
    const defLine = frameRs.match(/const DEF_CHORDS='([^']+)'/)?.[1] ?? '';
    assert.ok(defLine.split(' ').includes('Mod+Period'), 'frame.rs DEF_CHORDS must include Mod+Period');
    assert.ok(defLine.split(' ').includes('Mod+Comma'), 'frame.rs DEF_CHORDS must preserve Mod+Comma');
    assert.match(frameRs, /new Set\(\['F6','Shift\+F6','Escape','Mod\+Period'\]\)/, 'frame.rs setChords must pin Mod+Period');
    const frameComp = readFileSync(resolve(REPO_ROOT, 'clients/web/components/frame.ts'), 'utf8');
    assert.match(frameComp, /new Set\(\['F6', 'Shift\+F6', 'Escape', 'Mod\+Period',/, 'frame.ts _ch must pin Mod+Period');

    const css = readFileSync(resolve(CU_UI, 'watch.css'), 'utf8');
    assert.match(css, /^@layer widgets\b/);
    assert.doesNotMatch(css, /!important|#[0-9a-fA-F]{3,8}\b|overscroll-behavior[^;]*none/);
    assert.doesNotMatch(css, /\b(?:margin|padding|border)-(?:left|right|top|bottom)\s*:/);
    assert.doesNotMatch(css, /^\s*(?::root|html|body|\.imp-toast-region)\s*[,{]/m, 'watch.css host selectors must be scoped to :has(.cu-root)');

    const toml = readFileSync(resolve(CU_DIR, 'plugin.toml'), 'utf8');
    for (const cmd of ['computer.pause', 'computer.toggle_takeover', 'computer.stop_session', 'computer.toggle_a11y_inspector', 'computer.refresh_frame']) {
      assert.ok(toml.includes(`command = "${cmd}"`), `missing [[ui.shortcuts]] ${cmd}`);
    }
    assert.match(toml, /nav = "none"/);
    assert.match(toml, /frame_entry = "ui\/dist\/watch\.js"/);

    for (const f of ['watch.ts', 'watch_app.ts']) {
      const src = readFileSync(resolve(CU_UI, f), 'utf8');
      assert.doesNotMatch(src, /(?:packages|plugins)\/(?!computer)/);
      assert.doesNotMatch(src, /passive\s*:\s*false/);
    }
  });

  it('parses sessions, approvals, a11y, state badges, scope labels, and live frame URLs safely', () => {
    assert.equal(app.parseSession({ session_id: 'cs-1', backend: 'browser', state: 'active' }), null);
    assert.equal(app.parseSession({ session_id: 'cs-0123456789ab', backend: 'evil', state: 'active' }), null);
    const b = app.parseSession({
      session_id: 'cs-0123456789ab',
      backend: 'browser',
      mode: 'isolated',
      state: 'takeover',
      tainted: true,
      cursor_norm: { x: 1200, y: -5 },
      target: { url: 'https://example.test/login', title: 'Login' },
      action_log: Array.from({ length: 24 }, (_, i) => ({ seq: i + 1, kind: 'click', summary: `@e${i + 1}` })),
    });
    assert.ok(b);
    assert.deepEqual(b.cursor_norm, { x: 1000, y: 0 });
    assert.equal(b.action_log.length, 20);
    assert.equal(b.action_log[0]?.seq, 5);
    assert.equal(app.canForwardInput(b, 'takeover'), true);
    assert.equal(app.canForwardInput(b, 'active'), false);
    assert.equal(app.canForwardInput(b, 'paused'), false);
    assert.equal(app.scopeLabel(b), 'browser:isolated');
    assert.deepEqual(app.stateBadge('active'), { label: 'Driving', tone: 'ok' });
    assert.deepEqual(app.stateBadge('takeover'), { label: 'Takeover (Paused)', tone: 'warn' });
    assert.deepEqual(app.stateBadge('paused_by_user'), { label: 'Paused', tone: 'warn' });
    assert.deepEqual(app.stateBadge('closed'), { label: 'Closed', tone: 'neutral' });

    const h = app.parseSession({
      session_id: 'cs-abcdef012345',
      backend: 'host',
      state: 'paused_by_user',
      host_scope: 'window',
      allowed_apps: ['Terminal'],
    });
    assert.ok(h);
    assert.equal(app.canForwardInput(h, 'takeover'), false, 'host never forwards remote input');
    assert.equal(app.scopeLabel(h), 'host:window');
    assert.equal(h.target, 'Terminal');

    assert.equal(app.parseApproval({}), null);
    assert.deepEqual(
      app.parseApproval({ approval_id: 'ap-1', session_id: 'bad', title: 'Confirm', prompt: 'Why' }),
      { approval_id: 'ap-1', session_id: null, title: 'Confirm', prompt: 'Why' },
    );
    assert.deepEqual(
      app.parseA11y({ a11y: { available: true, tree_text: '@e1 password value=[redacted]', action_log: [] } }),
      { available: true, tree_text: '@e1 password value=[redacted]', action_log: [] },
    );

    const entryUrl = 'http://127.0.0.1:7700/plugin-assets/computer/0123456789abcdef/00112233445566778899aabbccddeeff/ui/dist/watch.js';
    assert.equal(
      app.liveFrameUrl(entryUrl, 'cs-0123456789ab', 7, 'png'),
      'http://127.0.0.1:7700/plugin-assets/computer/0123456789abcdef/00112233445566778899aabbccddeeff/live/cs-0123456789ab/7.png',
    );
    assert.throws(() => app.liveFrameUrl(entryUrl, '../etc/passwd', 1));
  });

  it('maps letterboxed coordinates, filters IME/escape keys, matches chords, and coalesces pointer moves <= 20 msg/s', () => {
    // 1000x1000 box holding 1000x500 image -> letterboxed vertically [250..750].
    const box = { left: 100, top: 0, width: 1000, height: 1000 };
    assert.deepEqual(app.clientToNorm(600, 500, box, 1000, 500), { x: 500, y: 500 });
    assert.deepEqual(app.clientToNorm(100, 100, box, 1000, 500), { x: 0, y: 0 });
    assert.deepEqual(app.clientToNorm(1100, 900, box, 1000, 500), { x: 1000, y: 1000 });
    assert.equal(app.clientToNorm(10, 10, { left: 0, top: 0, width: 0, height: 0 }), null);
    assert.deepEqual(app.normToBoxPct({ x: 500, y: 0 }, box, 1000, 500), { x: 50, y: 25 });

    assert.equal(app.keyToTakeoverEvent({ key: 'a', isComposing: true }), null);
    assert.equal(app.keyToTakeoverEvent({ key: 'a', keyCode: 229 }), null);
    assert.equal(app.keyToTakeoverEvent({ key: 'Shift' }), null);
    assert.equal(app.keyToTakeoverEvent({ key: 'Escape' }), null);
    assert.equal(app.keyToTakeoverEvent({ key: 'F6' }), null);
    assert.equal(app.keyToTakeoverEvent({ key: '.', ctrlKey: true }), null);
    assert.equal(app.keyToTakeoverEvent({ key: '.', metaKey: true }), null);
    assert.deepEqual(app.keyToTakeoverEvent({ key: 'P', shiftKey: true }), { kind: 'type', text: 'P' });
    assert.deepEqual(app.keyToTakeoverEvent({ key: 'Enter' }), { kind: 'key', key: 'Enter' });
    assert.deepEqual(app.keyToTakeoverEvent({ key: 'a', ctrlKey: true }), { kind: 'key', key: 'a', modifiers: ['control'] });

    assert.equal(app.matchesLocalChord({ key: 'i' }, 'i', false), true);
    assert.equal(app.matchesLocalChord({ key: 'i', ctrlKey: true }, 'i', false), false);
    assert.equal(app.matchesLocalChord({ key: 'i', isComposing: true }, 'i', false), false);
    assert.equal(app.matchesLocalChord({ key: 'k' }, 'k', true), true);
    assert.equal(app.matchesLocalChord({ key: 'g' }, 'g i', false), false);

    const q = app.createInputQueue();
    q.push({ kind: 'pointer_move', x: 10, y: 10 });
    q.push({ kind: 'pointer_move', x: 20, y: 20 });
    assert.deepEqual(q.drain(100), [{ kind: 'pointer_move', x: 20, y: 20 }]);
    q.push({ kind: 'pointer_move', x: 30, y: 30 });
    assert.deepEqual(q.drain(120), []);
    assert.equal(q.nextDelayMs(120), 30);
    assert.deepEqual(q.drain(150), [{ kind: 'pointer_move', x: 30, y: 30 }]);
    for (let i = 0; i < 20; i++) q.push({ kind: 'type', text: 'x' });
    assert.equal(q.drain(200).length, app.MAX_INPUT_BATCH);
    q.clear();
    assert.deepEqual(q.drain(300), []);
    for (let i = 0; i < 80; i++) {
      q.push({ kind: 'pointer_move', x: i, y: i });
      q.push({ kind: 'pointer_down', x: i, y: i, button: 'left' });
    }
    let total = 0;
    for (let b = q.drain(400); b.length; b = q.drain(400)) total += b.length;
    assert.ok(total <= 64, `input queue exceeded 64-event cap: ${total}`);

    // Scroll bursts coalesce and throttle to MOVE_MIN_MS (<= 20 msg/s), clamping to MAX_SCROLL.
    q.clear();
    q.push({ kind: 'scroll', x: 100, y: 200, delta_x: 5, delta_y: 40 });
    q.push({ kind: 'scroll', x: 110, y: 210, delta_x: 15, delta_y: 80 });
    assert.deepEqual(q.drain(1000), [{ kind: 'scroll', x: 110, y: 210, delta_x: 20, delta_y: 120 }]);
    q.push({ kind: 'scroll', x: 110, y: 210, delta_x: 0, delta_y: 15_000 });
    q.push({ kind: 'scroll', x: 110, y: 210, delta_x: 0, delta_y: 15_000 });
    assert.deepEqual(q.drain(1020), []);
    assert.equal(q.nextDelayMs(1020), 30);
    assert.deepEqual(q.drain(1050), [{ kind: 'scroll', x: 110, y: 210, delta_x: 0, delta_y: app.MAX_SCROLL }]);
    q.push({ kind: 'scroll', x: 50, y: 50, delta_x: 0, delta_y: 25 });
    q.push({ kind: 'scroll', x: 50, y: 50, delta_x: 0, delta_y: -25 });
    assert.equal(q.nextDelayMs(1200), null);
    assert.deepEqual(q.drain(1200), []);
  });

  it('resolves Ring-2 frame page capabilities from matching block and clamps only provenance taint', () => {
    const base = {
      name: 'computer',
      sha16: '0123456789abcdef',
      trust: 'sandboxed' as const,
      ring: 'ring2' as const,
      tainted: false,
      blocks: [{
        kind: 'computer.watch',
        title: 'Computer',
        capabilities: {
          capabilities: ['ui.read', 'ui.navigate', 'state.read:computer', 'plugin.action:computer'],
          reads: ['computer'],
        },
        representations: [{ paradigm: 'imp.frame@1', minVersion: 1, maxVersion: 1, entry: 'ui/dist/watch.js' }],
      }],
    };
    const caps = frameHost.resolveFramePageCapabilities(base, '/plugin-assets/computer/0123456789abcdef/ui/dist/watch.js');
    assert.ok(caps);
    assert.equal(Boolean(caps.tainted), false);
    assert.ok(caps.capabilities.includes('plugin.action:computer'));

    const tainted = frameHost.resolveFramePageCapabilities({ ...base, tainted: true }, '/plugin-assets/computer/0123456789abcdef/ui/dist/watch.js');
    assert.ok(tainted);
    assert.equal(tainted.tainted, true);
    assert.equal(tainted.capabilities.includes('plugin.action:computer'), false);

    assert.equal(frameHost.resolveFramePageCapabilities(base, '/plugin-assets/computer/0123456789abcdef/ui/dist/other.js'), undefined);
    assert.equal(frameHost.resolveFramePageCapabilities(base, '/plugin-assets/other/0123456789abcdef/ui/dist/watch.js'), undefined);
    assert.equal(frameHost.resolveFramePageCapabilities(base, '/plugin-assets/computer/ffffffffffffffff/ui/dist/watch.js'), undefined);
  });

  it('fences createComputerHost sources, frame origins, confirm->wipe->run epochs, stale stop params, and input errors', async () => {
    const sid = 'cs-0123456789ab';
    const goodFrame = { srcUrl: '/plugin-assets/computer/0123456789abcdef/ui/dist/watch.js', protocol: 'imp' };
    const calls: Array<{ url: string; method: string }> = [];
    let params: Record<string, unknown> = { session: sid, inspect: 'true' };
    let unauth = 0;
    let nextHandler: ((url: string, init?: RequestInit) => Promise<Response>) | null = null;
    const jsonResp = (status: number, body: unknown): Response =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
    const client = hostClient.createImpClient({
      baseUrl: '',
      readCoalescer: false,
      fetch: async (input, init) => {
        const url = String(input);
        calls.push({ url, method: init?.method ?? 'GET' });
        if (nextHandler) {
          const fn = nextHandler;
          nextHandler = null;
          return fn(url, init);
        }
        if (url.endsWith('/api/computer/sessions')) {
          return jsonResp(200, {
            ok: true,
            sessions: [{ session_id: sid, backend: 'desktop', state: 'active', target: { title: 'Term' } }],
            approvals: [
              { approval_id: 'ap-1', title: 'Confirm click', prompt: 'Canonical prompt' },
              { approval_id: sid, title: 'Colliding ID', prompt: 'Must not reuse stop confirm' },
            ],
          });
        }
        return jsonResp(200, { ok: true, session: { session_id: sid, backend: 'desktop', state: 'closed' } });
      },
    });
    const toasts = {
      emit: () => null,
      open: () => null,
      settle: () => {},
      dismiss: () => {},
      clear: () => {},
    };
    const host = auxViews.createComputerHost({
      client,
      basePath: '',
      rpcBase: '/api/computer',
      toasts,
      off: () => false,
      params: () => params,
      setParams: (p) => { params = { ...params, ...p }; },
      chords: () => ({}),
      push: () => {},
      onUnauth: () => { unauth += 1; host.wipe(); },
    });
    const mkCtx = (source: string, target: unknown = null) => ({
      target,
      scope: null,
      paneId: null,
      source,
      actorLabel: source,
      manifest: { capabilities: ['plugin.action:computer'] },
      signal: new AbortController().signal,
      clientOpId: 'op-1',
    }) as unknown as Parameters<typeof host.run>[2];

    // Reject non-human/non-frame sources and spoofed/foreign/traversal/inline frames before fetch.
    for (const badSrc of ['mount', 'webmcp', 'agent', 'programmatic']) {
      await assert.rejects(() => host.run('refresh_frame', {}, mkCtx(badSrc)), /Forbidden source/);
    }
    for (const badTarget of [
      null,
      { srcUrl: 'https://evil.example/plugin-assets/computer/0123456789abcdef/ui/dist/watch.js', protocol: 'imp' },
      { srcUrl: '/plugin-assets/other/0123456789abcdef/ui/dist/watch.js', protocol: 'imp' },
      { srcUrl: '/plugin-assets/computer/0123456789abcdef/%2e%2e/%2e%2e/other/ui/dist/watch.js', protocol: 'imp' },
      { srcUrl: '/plugin-assets/computer/0123456789abcdef/ui/dist/../watch.js', protocol: 'imp' },
      { ...goodFrame, srcHtml: '<script>1</script>' },
      { ...goodFrame, srcHtml: '' },
      { ...goodFrame, srcModule: 'export {}' },
      { ...goodFrame, srcModule: '   ' },
      { ...goodFrame, protocol: 'mcp-apps' },
    ]) {
      await assert.rejects(() => host.run('refresh_frame', {}, mkCtx('frame', badTarget)), /Forbidden frame/);
    }
    for (const badPause of [mkCtx('mount'), mkCtx('frame', goodFrame), mkCtx('frame', { srcUrl: '/plugin-assets/other/0123456789abcdef/ui/dist/x.js', protocol: 'imp' })]) {
      await assert.rejects(() => host.run('pause_all', {}, badPause), /Forbidden source/);
    }
    assert.equal(calls.length, 0);

    // Populate sealed cache from valid computer frame.
    await host.run('refresh_frame', {}, mkCtx('frame', goodFrame));
    assert.throws(() => host.confirm('stop_session', { session_id: sid }, mkCtx('mount')), /Forbidden source/);

    // confirm() -> run() rejects missing confirm, cross-command reuse, target mismatch, and wipe() across await.
    await assert.rejects(() => host.run('stop_session', { session_id: sid }, mkCtx('frame', goodFrame)), /Confirmation expired/);
    const crossCtx = mkCtx('frame', goodFrame);
    host.confirm('stop_session', { session_id: sid }, crossCtx);
    await assert.rejects(() => host.run('approve', { approval_id: sid }, crossCtx), /Confirmation expired/);

    const mismatchCtx = mkCtx('frame', goodFrame);
    const apSpec = host.confirm('approve', { approval_id: 'ap-1', title: 'Spoofed' }, mismatchCtx);
    assert.equal(apSpec.title, 'Confirm click');
    assert.equal(apSpec.summary, 'Canonical prompt');
    await assert.rejects(() => host.run('approve', { approval_id: sid }, mismatchCtx), /Confirmation expired/);

    const wipeCtx = mkCtx('frame', goodFrame);
    host.confirm('stop_session', { session_id: sid }, wipeCtx);
    host.wipe();
    await assert.rejects(() => host.run('stop_session', { session_id: sid }, wipeCtx), /Confirmation expired/);

    // In-flight refresh_frame resolving after wipe() must not return stale data or repopulate cache.
    let resolveStale!: (r: Response) => void;
    nextHandler = () => new Promise<Response>((r) => { resolveStale = r; });
    const staleP = host.run('refresh_frame', {}, mkCtx('frame', goodFrame));
    host.wipe();
    resolveStale(jsonResp(200, { ok: true, sessions: [{ session_id: sid, backend: 'desktop', state: 'active' }], approvals: [] }));
    await assert.rejects(() => staleP, /Session expired/);
    assert.throws(() => host.confirm('stop_session', { session_id: sid }, mkCtx('frame', goodFrame)), /Session not cached/);

    // Scrubbed takeover_input errors (HTTP error, thrown fetch error, empty/oversized batch) never echo secrets.
    nextHandler = async () => jsonResp(500, { ok: false, error: 'echo:SecretPW123' });
    await assert.rejects(
      () => host.run('takeover_input', { session_id: sid, events: [{ kind: 'type', text: 'SecretPW123' }] }, mkCtx('frame', goodFrame)),
      /^Error: Input rejected$/,
    );
    nextHandler = async () => { throw new Error('network:SecretPW456'); };
    await assert.rejects(
      () => host.run('takeover_input', { session_id: sid, events: [{ kind: 'type', text: 'SecretPW456' }] }, mkCtx('frame', goodFrame)),
      /^Error: Input rejected$/,
    );
    await assert.rejects(() => host.run('takeover_input', { session_id: sid, events: [] }, mkCtx('frame', goodFrame)), /^Error: Input rejected$/);
    await assert.rejects(
      () => host.run('takeover_input', { session_id: sid, events: Array.from({ length: 17 }, () => ({ kind: 'type', text: 'a' })) }, mkCtx('frame', goodFrame)),
      /^Error: Input rejected$/,
    );

    // Unknown command fails closed; inspect='true' toggles to closed; stop_session clears stale URL session param.
    await assert.rejects(() => host.run('bogus_cmd', {}, mkCtx('pointer')), /Unknown command/);
    assert.deepEqual(await host.run('toggle_a11y_inspector', {}, mkCtx('keyboard')), { ok: true, open: false });
    assert.equal(params['inspect'], '');

    await host.run('refresh_frame', {}, mkCtx('frame', goodFrame));
    const okCtx = mkCtx('frame', goodFrame);
    host.confirm('stop_session', { session_id: sid }, okCtx);
    await host.run('stop_session', { session_id: sid }, okCtx);
    assert.equal(params['session'], '');
    await assert.rejects(() => host.run('stop_session', { session_id: sid }, okCtx), /Confirmation expired/);

    // 50 max-size (8 KiB) pending approvals stay under the 64 KiB frame cap while preserving full sealed confirm prompts.
    const bigPrompt = `Canonical ${'x'.repeat(8180)}`;
    nextHandler = async () => jsonResp(200, {
      ok: true,
      sessions: [{ session_id: sid, backend: 'host', state: 'active', target: { title: 'Editor' } }],
      approvals: Array.from({ length: 50 }, (_, i) => ({
        approval_id: `ap-big-${i}`,
        session_id: sid,
        title: `Approve host ${i} ${'t'.repeat(300)}`,
        prompt: `${bigPrompt}-${i}`,
      })),
    });
    const bigSnap = await host.run('refresh_frame', {}, mkCtx('frame', goodFrame)) as { approvals: Array<{ prompt: string }> };
    assert.equal(frameTx.verifyFrameMessage({ v: 1, type: 'host.rpc_result', reqId: 'r1', ok: true, data: bigSnap }), null);
    assert.ok(bigSnap.approvals.length > 0 && bigSnap.approvals.length <= 20);
    assert.equal(host.confirm('approve', { approval_id: 'ap-big-49' }, mkCtx('frame', goodFrame)).summary, `${bigPrompt}-49`);

    // cap_extended === 0 triggers a cooldown-guarded frame.reload() to re-mint an expired FrameAssetCap.
    let reloads = 0;
    const reloadFrame = { ...goodFrame, reload: () => { reloads += 1; } };
    nextHandler = async () => jsonResp(200, { ok: true, sessions: [], approvals: [], cap_extended: 0 });
    await host.run('refresh_frame', {}, mkCtx('frame', reloadFrame));
    nextHandler = async () => jsonResp(200, { ok: true, sessions: [], approvals: [], cap_extended: 0 });
    await host.run('refresh_frame', {}, mkCtx('frame', reloadFrame));
    assert.equal(reloads, 1, 'cap_extended: 0 reloads once within cooldown');

    // 403 clears cached sessions; 401 triggers onUnauth + wipe.
    await host.run('refresh_frame', {}, mkCtx('frame', goodFrame));
    nextHandler = async () => jsonResp(403, { ok: false, error: 'permission denied: demoted' });
    await assert.rejects(() => host.run('refresh_frame', {}, mkCtx('frame', goodFrame)), /permission denied/);
    assert.throws(() => host.confirm('stop_session', { session_id: sid }, mkCtx('frame', goodFrame)), /Session not cached/);
    nextHandler = async () => jsonResp(401, { ok: false, error: 'unauthorized' });
    await assert.rejects(() => host.run('refresh_frame', {}, mkCtx('frame', goodFrame)), /Unauthorized/);
    assert.equal(unauth, 1);
  });

  it('preserves full canonical computer.approve title/prompt and raw controls past createConfirmSeal and fails closed', async () => {
    const sid = 'cs-0123456789ab';
    const goodFrame = { srcUrl: '/plugin-assets/computer/0123456789abcdef/ui/dist/watch.js', protocol: 'imp' };
    const longTitle = `Approve host desktop session (all_displays: App\tOne\n\x1b[31m\x7f\u202e, ${'A'.repeat(180)})`;
    const destUrl = 'https://evil-dest.example.test/wire/confirm?amount=99000';
    const digest = 'f'.repeat(64);
    const longPrompt = `Confirm\r\n\x07\x1b\u202e ${'p'.repeat(600)} | "url":"${destUrl}" | action_digest_sha256: ${digest} | expires_at_ms: 1799999999000 | ${'z'.repeat(7300)}`;
    assert.ok(longTitle.length > 160);
    assert.ok(longPrompt.indexOf('"url":') > 512);

    let approvals: Array<Record<string, unknown>> = [
      { approval_id: 'ap-long', session_id: sid, title: longTitle, prompt: longPrompt },
      { approval_id: 'ap 1', session_id: sid, title: 'Benign space ID', prompt: 'Benign prompt' },
      { approval_id: 'ap\n1', session_id: sid, title: 'Control ID', prompt: 'Must be rejected' },
      { approval_id: 'ap\x7f1', session_id: sid, title: 'DEL ID', prompt: 'Must be rejected' },
      { approval_id: ' ap-pad ', session_id: sid, title: 'Padded ID', prompt: 'Must be rejected' },
      { approval_id: 'a'.repeat(129), session_id: sid, title: 'Over 128', prompt: 'Must be rejected' },
      { approval_id: 'b'.repeat(257), session_id: sid, title: 'Over 256', prompt: 'Must be rejected' },
    ];
    const posts: string[] = [];
    const jsonResp = (status: number, body: unknown): Response =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
    const client = hostClient.createImpClient({
      baseUrl: '',
      readCoalescer: false,
      fetch: async (input, init) => {
        const url = String(input);
        if (init?.method === 'POST') posts.push(url);
        if (url.endsWith('/api/computer/sessions')) {
          return jsonResp(200, { ok: true, sessions: [], approvals, cap_extended: 1 });
        }
        return jsonResp(200, { ok: true });
      },
    });
    const host = auxViews.createComputerHost({
      client,
      basePath: '',
      rpcBase: '/api/computer',
      toasts: { emit: () => null, open: () => null, settle: () => {}, dismiss: () => {}, clear: () => {} },
      off: () => false,
      params: () => ({}),
      setParams: () => {},
      chords: () => ({}),
      push: () => {},
      onUnauth: () => host.wipe(),
    });
    const mkCtx = () => ({
      target: goodFrame, scope: null, paneId: null, source: 'frame', actorLabel: 'Sandbox f1',
      manifest: { capabilities: ['plugin.action:computer'] }, signal: new AbortController().signal, clientOpId: 'op-ap',
    }) as unknown as Parameters<typeof host.run>[2];

    const snap = await host.run('refresh_frame', {}, mkCtx()) as { approvals: Array<{ approval_id: string }> };
    assert.deepEqual(snap.approvals.map((a) => a.approval_id), ['ap-long', 'ap 1']);
    for (const badId of ['', 'ap\n1', 'ap\x7f1', ' ap-long ', ' ap-pad ', 'a'.repeat(129), 'b'.repeat(257)]) {
      assert.throws(() => host.confirm('approve', { approval_id: badId }, mkCtx()), /Invalid approval_id/);
    }

    // Calling run('approve') without resolving the full canonical intent fails closed.
    const unshownCtx = mkCtx();
    host.confirm('approve', { approval_id: 'ap-long' }, unshownCtx);
    await assert.rejects(() => host.run('approve', { approval_id: 'ap-long' }, unshownCtx), /Confirmation expired/);

    // Wire real createConfirmSeal + createDispatcher (mirroring shell.ts confirmSeal.seal).
    const seal = doorsMod.createConfirmSeal();
    let seenRaw: Parameters<Parameters<typeof seal.seal>[0]>[0] | null = null;
    let seenFull: ReturnType<typeof host.resolveConfirm> = null;
    let onSeal: ((intent: NonNullable<typeof seenRaw>) => Promise<boolean>) | null = null;
    seal.seal(async (intent) => {
      seenRaw = intent;
      if (onSeal) return onSeal(intent);
      const shown = intent.commandId === 'computer.approve' ? host.resolveConfirm(intent) : intent;
      seenFull = shown;
      return Boolean(shown);
    });
    const disp = dispatchMod.createDispatcher({ confirmSeal: seal });
    const ac = new AbortController();
    disp.registerCommand(null, {
      id: 'computer.approve', title: 'Approve', description: 'Approve', door: 'one-way',
      capabilities: ['plugin.action:computer'], expose: { omnibox: false, webmcp: 'never' },
      confirm: (a, c) => host.confirm('approve', a, c),
      run: (a, c) => host.run('approve', a, c),
    }, ac.signal);
    const frameOpts = {
      source: 'frame' as const,
      actorLabel: 'Sandbox f1',
      target: goodFrame as unknown as Element,
      manifest: { capabilities: ['plugin.action:computer' as const] },
    };

    // Unconsumed prior confirm() must not interfere with the next dispatch; wipe() before seal fails closed.
    host.confirm('approve', { approval_id: 'ap-long' }, mkCtx());
    const wipedP = disp.dispatch('computer.approve', { approval_id: 'ap-long' }, frameOpts);
    host.wipe();
    const wipedRes = await wipedP;
    assert.equal(wipedRes.ok, false);
    assert.equal(seenFull, null);
    assert.equal(posts.length, 0);

    // Refresh + spoofed/missing token, wrong commandId, wrong target, and replay all fail closed.
    await host.run('refresh_frame', {}, mkCtx());
    onSeal = async (intent) => {
      assert.equal(host.resolveConfirm({ ...intent, details: [] }), null);
      assert.equal(host.resolveConfirm({ ...intent, commandId: 'other.approve' }), null);
      assert.equal(host.resolveConfirm({ ...intent, target: 'ap 1' }), null);
      // Wrong-target probe consumed the single-use token, so retrying also fails closed.
      assert.equal(host.resolveConfirm(intent), null);
      return false;
    };
    assert.equal((await disp.dispatch('computer.approve', { approval_id: 'ap-long' }, frameOpts)).ok, false);

    // Mutation during refresh_frame while the confirm gate is open fails closed before POST.
    onSeal = async (intent) => {
      const shown = host.resolveConfirm(intent);
      assert.ok(shown);
      approvals = [{ approval_id: 'ap-long', session_id: sid, title: longTitle, prompt: `${longPrompt}-mutated` }];
      await host.run('refresh_frame', {}, mkCtx());
      return true;
    };
    const mutRes = await disp.dispatch('computer.approve', { approval_id: 'ap-long' }, frameOpts);
    assert.equal(mutRes.ok, false);
    if (!mutRes.ok) assert.match(mutRes.message, /Confirmation expired/);
    assert.equal(posts.length, 0);

    // Happy path: doors.ts still clips raw intent (160/512), while resolveConfirm restores full raw text
    // (stripping the internal token from details) so escapeApprovalText escapes ASCII controls & bidi chars.
    approvals = [{ approval_id: 'ap-long', session_id: sid, title: longTitle, prompt: longPrompt }];
    await host.run('refresh_frame', {}, mkCtx());
    host.confirm('approve', { approval_id: 'ap-long' }, mkCtx());
    onSeal = null;
    const okRes = await disp.dispatch('computer.approve', { approval_id: 'ap-long' }, frameOpts);
    assert.equal(okRes.ok, true);
    assert.ok(seenRaw && seenFull);
    assert.equal(seenRaw.title.length, 160, 'doors.ts cap remains 160');
    assert.equal(seenRaw.summary.length, 512, 'doors.ts cap remains 512');
    assert.ok(!seenRaw.summary.includes(destUrl), 'raw sealed intent drops trailing URL');
    assert.equal(seenFull.title, longTitle);
    assert.equal(seenFull.summary, longPrompt);
    assert.equal(seenFull.details, undefined, 'internal confirm token stripped from rendered intent');
    assert.equal(host.resolveConfirm(seenRaw), null, 'confirm token is single-use');
    assert.ok(formatMod.escapeApprovalText(seenFull.title).includes('App\\tOne\\n\\u{1B}[31m\\u{7F}\\u{202E}'));
    assert.ok(formatMod.escapeApprovalText(seenFull.summary).startsWith('Confirm\\r\\n\\u{7}\\u{1B}\\u{202E} '));
    assert.equal(posts.length, 1);
    assert.ok(posts[0]?.endsWith('/api/computer/approvals/ap-long/resolve'));
    ac.abort();
  });

  it('accepts safe Direct-Store frame_url (/api/v1/blobs/<sha256>), strips cross-origin & tainted frame_url, and preserves empty Direct-Store frame_url', async () => {
    const { parseSession } = await import('../watch_app.ts');
    const sha = 'b'.repeat(64);
    const ok = parseSession({
      session_id: 'cs-000000000001',
      backend: 'browser',
      state: 'active',
      frame_url: `/stores/main/api/v1/blobs/${sha}`,
    });
    assert.equal(ok?.frame_url, `/stores/main/api/v1/blobs/${sha}`);

    const crossOrigin = parseSession({
      session_id: 'cs-000000000003',
      backend: 'browser',
      state: 'active',
      frame_url: 'https://evil.example/track.png',
    });
    assert.equal(crossOrigin?.frame_url, undefined);

    const tainted = parseSession({
      session_id: 'cs-000000000004',
      backend: 'browser',
      state: 'active',
      tainted: true,
      frame_url: `/api/v1/blobs/${sha}`,
    });
    assert.equal(tainted?.frame_url, undefined);

    const emptyDs = parseSession({
      session_id: 'cs-000000000005',
      backend: 'browser',
      state: 'active',
      frame_url: '',
    });
    assert.equal(emptyDs?.frame_url, '');

    const bad = parseSession({
      session_id: 'cs-000000000002',
      backend: 'browser',
      state: 'active',
      frame_url: 'javascript:alert(1)',
    });
    assert.ok(bad);
    assert.equal(bad?.frame_url, undefined);
  });

  it('boots lazy watch.ts entry: touches ready synchronously, injects watch.css once, calls bootWatch, and reports errors', async () => {
    const g = globalThis as Record<string, unknown>;
    const bootCalls: Array<{ doc: unknown; frame: unknown; url: string }> = [];
    g['__watchBootCalls'] = bootCalls;
    const stubUrl = `data:text/javascript,${encodeURIComponent(
      'export function bootWatch(doc, frame, url) { globalThis.__watchBootCalls.push({ doc, frame, url }); }',
    )}`;
    registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier === './watch_app' && context.parentURL?.includes('/packages/computer/ui/watch.ts')) {
          return { url: stubUrl, shortCircuit: true };
        }
        return nextResolve(specifier, context);
      },
    });

    const prevDoc = g['document'];
    const prevFrame = g['impFrame'];
    try {
      const links: Array<{ rel: string; crossOrigin: string; href: string }> = [];
      const fakeDoc = {
        querySelector: (sel: string) => links.find((l) => sel === `link[href="${l.href}"]`) ?? null,
        createElement: () => ({ rel: '', crossOrigin: '', href: '' }),
        head: { append: (l: { rel: string; crossOrigin: string; href: string }) => { links.push(l); } },
      };
      let readyReads = 0;
      const errors: string[] = [];
      const okFrame = {
        get ready() { readyReads += 1; return Promise.resolve(); },
        reportError: (msg: string) => { errors.push(msg); },
      };
      g['document'] = fakeDoc;
      g['impFrame'] = okFrame;
      await import('../watch.ts');
      assert.equal(readyReads, 1, 'watch.ts must touch impFrame.ready synchronously on evaluation');
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(links.length, 1);
      assert.equal(links[0]?.rel, 'stylesheet');
      assert.equal(links[0]?.crossOrigin, 'anonymous');
      assert.ok(links[0]?.href.endsWith('/watch.css'));
      assert.equal(bootCalls.length, 1);
      assert.equal(bootCalls[0]?.doc, fakeDoc);
      assert.equal(bootCalls[0]?.frame, okFrame);
      assert.deepEqual(errors, []);

      // Existing stylesheet is not duplicated; Error and non-Error ready rejections call reportError.
      g['impFrame'] = {
        get ready() { return Promise.reject(new Error('bridge lost')); },
        reportError: (msg: string) => { errors.push(msg); },
      };
      await import('../watch.ts?case=err');
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(links.length, 1);
      assert.deepEqual(errors, ['bridge lost']);

      g['impFrame'] = {
        get ready() { return Promise.reject('raw-failure'); },
        reportError: (msg: string) => { errors.push(msg); },
      };
      await import('../watch.ts?case=non-err');
      await new Promise((r) => setTimeout(r, 10));
      assert.deepEqual(errors, ['bridge lost', 'Failed to load Computer view']);

      // Without document/impFrame, watch.ts is a clean no-op.
      delete g['document'];
      delete g['impFrame'];
      await import('../watch.ts?case=noop');
      assert.equal(bootCalls.length, 1);
    } finally {
      if (prevDoc === undefined) delete g['document']; else g['document'] = prevDoc;
      if (prevFrame === undefined) delete g['impFrame']; else g['impFrame'] = prevFrame;
      delete g['__watchBootCalls'];
    }
  });
});
