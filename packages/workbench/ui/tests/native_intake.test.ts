// Unit tests for the shared 1:1 iOS/Android/PWA ImpNativeIntake router, boundary
// parsers, chunked readShareItem reader, Workbench intake helpers, bundle
// budgets, and PWA manifest parity.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const MAX_MODULE_GZ = 12 * 1024;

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
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const ni = await import('../../../../clients/web/components/native_intake.ts');
const vr = await import('../../../../clients/web/components/voice_recorder.ts');
const si = await import('../../../../clients/web/components/share_intake.ts');
const wbNi = await import('../native_intake.ts');

function collectStaticDistClosure(entryFile: string): Set<string> {
  const distDir = resolve(WB_UI, 'dist');
  const seen = new Set<string>();
  const queue = [entryFile];
  const staticRe = /(?:^|\n)\s*(?:import|export)\s+(?:[^'"\n]*?\s+from\s+)?['"](\.[^'"]+)['"]/g;
  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (seen.has(cur)) continue;
    seen.add(cur);
    const src = readFileSync(resolve(distDir, cur), 'utf8');
    for (const m of src.matchAll(staticRe)) {
      let rel = m[1]!.replace(/^\.\//, '');
      if (!rel.endsWith('.js')) rel += '.js';
      if (existsSync(resolve(distDir, rel))) queue.push(rel);
    }
  }
  return seen;
}

function makeFakeWindow(opts: {
  readonly search?: string;
  readonly pathname?: string;
  readonly hash?: string;
  readonly pending?: unknown[];
  readonly bridge?: unknown;
} = {}) {
  const et = new EventTarget();
  const docEt = new EventTarget();
  const doc = {
    visibilityState: 'visible' as 'visible' | 'hidden',
    addEventListener: docEt.addEventListener.bind(docEt),
    removeEventListener: docEt.removeEventListener.bind(docEt),
    dispatchEvent: docEt.dispatchEvent.bind(docEt),
  };
  const replaced: string[] = [];
  const location = {
    origin: 'https://imp.example.test',
    pathname: opts.pathname ?? '/',
    search: opts.search ?? '',
    hash: opts.hash ?? '',
  };
  const history = {
    state: { k: 1 },
    replaceState(_data: unknown, _unused: string, url?: string | null) {
      if (typeof url === 'string') {
        replaced.push(url);
        const u = new URL(url, location.origin);
        location.pathname = u.pathname;
        location.search = u.search;
        location.hash = u.hash;
      }
    },
  };
  const win: {
    ImpNativeIntake?: unknown;
    __impPendingNativeActions?: unknown[];
    __impDispatchNativeAction?: ((p: unknown) => boolean) | undefined;
    location: typeof location;
    history: typeof history;
    document: typeof doc;
    addEventListener: EventTarget['addEventListener'];
    removeEventListener: EventTarget['removeEventListener'];
    dispatchEvent: EventTarget['dispatchEvent'];
  } = {
    ...(opts.bridge !== undefined ? { ImpNativeIntake: opts.bridge } : {}),
    ...(opts.pending !== undefined ? { __impPendingNativeActions: opts.pending } : {}),
    location,
    history,
    document: doc,
    addEventListener: et.addEventListener.bind(et),
    removeEventListener: et.removeEventListener.bind(et),
    dispatchEvent: et.dispatchEvent.bind(et),
  };
  return { win, doc, replaced };
}

const UUID_A = '550e8400-e29b-41d4-a716-446655440000';
const UUID_B = '6ba7b810-9dad-41d1-80b4-00c04fd430c8';

describe('native intake contract, router, budgets & PWA parity', () => {
  it('1. keeps all 4 lazy modules <= 12 KiB gz, outside boot/index static closures, in LAZY_UI_JS, and CSS-clean', () => {
    for (const rel of [
      'clients/web/components/dist/native_intake.js',
      'clients/web/components/dist/voice_recorder.js',
      'clients/web/components/dist/share_intake.js',
      'packages/workbench/ui/dist/native_intake.js',
    ]) {
      const fp = resolve(REPO_ROOT, rel);
      assert.equal(existsSync(fp), true, `${rel} must be compiled`);
      const raw = readFileSync(fp);
      const gz = gzipSync(raw, { level: 9 }).byteLength;
      assert.ok(gz <= MAX_MODULE_GZ, `${rel} is ${gz}B gz (> ${MAX_MODULE_GZ}B)`);
      const txt = raw.toString('utf8');
      for (const m of txt.matchAll(/(?:from|import)\s*\(?['"]((?:\.|@imp\/(?:core|components)\/)[^'"]+)['"]/g)) {
        assert.ok(m[1]!.endsWith('.js'), `${rel} has extensionless ESM specifier: ${m[1]}`);
      }
    }
    for (const stem of ['native_intake', 'voice_recorder', 'share_intake']) {
      assert.equal(existsSync(resolve(REPO_ROOT, `clients/web/components/${stem}.css`)), false, `${stem} has no paired CSS`);
    }
    assert.equal(collectStaticDistClosure('boot.js').has('native_intake.js'), false);
    assert.equal(collectStaticDistClosure('index.js').has('native_intake.js'), false);
    const bootJs = readFileSync(resolve(WB_UI, 'dist/boot.js'), 'utf8');
    assert.match(bootJs, /import\(['"]\.\/native_intake\.js['"]\)/);

    const assetPack = readFileSync(resolve(REPO_ROOT, 'clients/web/src/asset_pack.rs'), 'utf8');
    for (const stem of ['native_intake', 'share_intake', 'voice_recorder']) {
      assert.ok(assetPack.includes(`"ui/components/${stem}.js"`), `${stem} in asset_pack.rs`);
    }
    const wbPack = readFileSync(resolve(REPO_ROOT, 'clients/web/embedded_assets/src/plugins/workbench.rs'), 'utf8');
    assert.ok(wbPack.includes('"ui/dist/native_intake.js"'), 'embedded in workbench.rs');

    for (const rel of ['clients/web/components/voice_recorder.ts', 'clients/web/components/share_intake.ts']) {
      const src = readFileSync(resolve(REPO_ROOT, rel), 'utf8');
      assert.ok(src.includes('@layer widgets {'), `${rel} wraps CSS in @layer widgets`);
      assert.doesNotMatch(src, /!important/, `${rel} forbids !important`);
      assert.doesNotMatch(src, /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch)\(/, `${rel} forbids raw colors`);
      assert.doesNotMatch(src, /\bsetInterval\s*\(/, `${rel} avoids setInterval`);
      assert.doesNotMatch(src, /role=['"]tablist['"]/, `${rel} avoids rogue tablist`);
    }
  });

  it('2. declares PWA shortcuts and GET share_target in clients/web/static/manifest.webmanifest', () => {
    const mf = JSON.parse(readFileSync(resolve(REPO_ROOT, 'clients/web/static/manifest.webmanifest'), 'utf8')) as {
      shortcuts: Array<{ name: string; url: string; icons: Array<{ src: string }> }>;
      share_target: { action: string; method: string; params: Record<string, string> };
    };
    assert.deepEqual(
      mf.shortcuts.map((s) => [s.name, s.url]),
      [
        ['Start Recording', '/?action=record'],
        ['Quick Capture', '/?action=capture'],
        ['Search', '/?action=search'],
      ],
    );
    assert.ok(mf.shortcuts.every((s) => s.icons.length >= 1 && s.icons[0]!.src.startsWith('/')));
    // GET share_target replaces the action URL's query string (W3C mutate action URL),
    // so action must carry no query string and params must be namespaced.
    assert.equal(mf.share_target.action, '/');
    assert.equal(mf.share_target.action.includes('?'), false);
    assert.equal(mf.share_target.method, 'GET');
    assert.deepEqual(mf.share_target.params, {
      title: 'share_title',
      text: 'share_text',
      url: 'share_url',
    });
  });

  it('3. strictly validates IDs, paths, MIME types, filenames, URLs, deep links, actions, and PWA query params', () => {
    assert.equal(ni.normalizeShareId(UUID_A.toUpperCase()), UUID_A);
    assert.equal(ni.normalizeShareId('web-share-1'), null);
    assert.equal(ni.normalizeShareId('../550e8400'), null);

    assert.equal(ni.isSafeShareRelativePath('photo-1.png'), true);
    for (const bad of ['', '.', '..', '.hidden', 'trailing.', 'a..b', 'a/b', 'a\\b', 'a:b', 'a\u0000b', 'a\u202eb', ' pad', 'x'.repeat(129)]) {
      assert.equal(ni.isSafeShareRelativePath(bad), false, `expected unsafe path: ${JSON.stringify(bad)}`);
    }

    assert.equal(ni.NATIVE_INTAKE_LIMITS.maxMimeBytes, 127);
    assert.equal(ni.sanitizeShareMime(`application/${'a'.repeat(115)}`), `application/${'a'.repeat(115)}`);
    assert.equal(ni.sanitizeShareMime(`application/${'a'.repeat(116)}`), 'application/octet-stream');
    assert.equal(ni.sanitizeShareMime('IMAGE/PNG; charset=binary'), 'image/png');
    assert.equal(ni.sanitizeShareMime('bogus/type'), 'application/octet-stream');
    assert.equal(ni.sanitizeShareMime('image/*'), 'application/octet-stream');
    assert.equal(ni.sanitizeShareFilename('/tmp/dir/a:b*c?d\u202e.txt'), 'a_b_c_d_.txt');
    assert.equal(ni.sanitizeShareFilename('...'), 'attachment');

    assert.equal(ni.sanitizeShareHttpUrl('https://example.com/a?b=1'), 'https://example.com/a?b=1');
    assert.equal(ni.sanitizeShareHttpUrl('javascript:alert(1)'), null);
    assert.equal(ni.sanitizeShareHttpUrl('data:text/html,hi'), null);
    assert.equal(ni.sanitizeShareHttpUrl('file:///etc/passwd'), null);

    assert.deepEqual(ni.parseIntakeDeepLink('impromptu://action/record'), { type: 'shortcut', action: 'record' });
    assert.deepEqual(ni.parseIntakeDeepLink('impromptu://action/capture'), { type: 'shortcut', action: 'capture' });
    assert.deepEqual(ni.parseIntakeDeepLink('impromptu://action/search'), { type: 'shortcut', action: 'search' });
    for (const bad of [
      'impromptu://action/record/',
      'impromptu://action/record?x=1',
      'impromptu://action/record#h',
      'impromptu://action:80/record',
      'impromptu://u:p@action/record',
      'impromptu://action/%72ecord',
      'impromptu://action/other',
      'https://action/record',
    ]) {
      assert.equal(ni.parseIntakeDeepLink(bad), null, `reject deep link ${bad}`);
    }

    const parsed = ni.parseNativeAction({
      type: 'share',
      id: UUID_A.toUpperCase(),
      title: '  Release notes  ',
      url: 'javascript:bad',
      text: 'Body text',
      items: [
        { mime: 'image/png', name: 'a.png', size: 100, path: 'a.png' },
        { mime: 'text/plain', name: 'evil.txt', size: 10, path: '../evil.txt' },
        { mime: 'video/mp4', name: 'huge.mp4', size: 26 * 1024 * 1024, path: 'huge.mp4' },
      ],
    });
    assert.ok(parsed && parsed.type === 'share');
    assert.equal(parsed.id, UUID_A);
    assert.equal(parsed.title, 'Release notes');
    assert.equal(parsed.url, undefined);
    assert.equal(parsed.items.length, 1);
    assert.equal(parsed.skippedItems, 2);

    assert.deepEqual(ni.parseIntakeUrlParams('?action=record&view=chat'), { type: 'shortcut', action: 'record' });
    // Post-SetQueryStr PWA Web Share Target URL (no `share=1` flag).
    const pwaShare = ni.parseIntakeUrlParams('?share_title=News&share_text=https%3A%2F%2Fexample.com%2Fnews');
    assert.ok(pwaShare && pwaShare.type === 'share');
    assert.equal(pwaShare.title, 'News');
    assert.equal(pwaShare.url, 'https://example.com/news');
    assert.equal(pwaShare.text, undefined);
    assert.equal(ni.isValidShareId(pwaShare.id), false);
    const pwaFull = ni.parseIntakeUrlParams(
      '?share_title=Doc&share_text=Body&share_url=https%3A%2F%2Fexample.com%2Fd&url=https%3A%2F%2Fpair.example',
    );
    assert.ok(pwaFull && pwaFull.type === 'share');
    assert.equal(pwaFull.url, 'https://example.com/d');
    assert.equal(pwaFull.text, 'Body');
    // Pairing `?url=` alone must never trigger share intake or be stripped by namespaced share params.
    assert.equal(ni.parseIntakeUrlParams('?url=https%3A%2F%2Fpair.example'), null);
    const pwaNoCollide = ni.parseIntakeUrlParams('?share_title=Only&url=https%3A%2F%2Fpair.example');
    assert.ok(pwaNoCollide && pwaNoCollide.type === 'share');
    assert.equal(pwaNoCollide.url, undefined);
    assert.equal(
      ni.stripIntakeUrlParams({
        pathname: '/imp/',
        search: '?share_title=News&share_text=Hi&share_url=https%3A%2F%2Fa.test&url=https%3A%2F%2Fpair.example',
        hash: '#code=1234',
      }),
      '/imp/?url=https%3A%2F%2Fpair.example#code=1234',
    );
    assert.equal(
      ni.stripIntakeUrlParams({ pathname: '/', search: '?share_title=News&share_text=https%3A%2F%2Fexample.com' }),
      '/',
    );
    // Explicit `?share=1` remains supported for direct links.
    const webShare = ni.parseIntakeUrlParams('?share=1&title=Doc&text=https%3A%2F%2Fexample.com%2Fp');
    assert.ok(webShare && webShare.type === 'share');
    assert.equal(webShare.url, 'https://example.com/p');
    assert.equal(webShare.text, undefined);
    assert.equal(ni.isValidShareId(webShare.id), false);
    assert.equal(ni.parseIntakeUrlParams('?view=chat&title=ignored'), null);

    assert.equal(
      ni.stripIntakeUrlParams({ pathname: '/imp/', search: '?view=chat&share=1&title=Hi&text=Yo&url=https://a.test', hash: '#top' }),
      '/imp/?view=chat#top',
    );
    assert.equal(ni.stripIntakeUrlParams({ pathname: '/', search: '?action=search' }), '/');
    assert.equal(ni.stripIntakeUrlParams({ pathname: '/', search: '?view=chat' }), null);
  });

  it('4. reassembles multi-chunk base64 readShareItem and rejects stalls, mismatches, overflow, and abort', async () => {
    const raw = new Uint8Array(250);
    for (let i = 0; i < raw.length; i += 1) raw[i] = (i * 37 + 11) & 0xff;
    const calls: Array<{ offset?: number; length?: number }> = [];
    const progress: number[] = [];
    const loaded = await ni.readShareItemBlob(
      {
        async readShareItem(args) {
          calls.push({ offset: args.offset, length: args.length });
          const off = args.offset ?? 0;
          const len = Math.min(args.length ?? 100, 100);
          const slice = raw.subarray(off, Math.min(raw.length, off + len));
          return {
            base64: Buffer.from(slice).toString('base64'),
            offset: off,
            bytesRead: slice.byteLength,
            size: raw.length,
            eof: off + slice.byteLength >= raw.length,
            mime: 'image/png',
            name: 'shot.png',
          };
        },
      },
      {
        id: UUID_A,
        path: 'shot.png',
        chunkBytes: 100,
        maxBytes: 512,
        onProgress: (n) => progress.push(n),
      },
    );
    assert.equal(calls.length, 3);
    assert.deepEqual(progress, [100, 200, 250]);
    assert.equal(loaded.mime, 'image/png');
    assert.equal(loaded.name, 'shot.png');
    assert.deepEqual(new Uint8Array(await loaded.file.arrayBuffer()), raw);

    // 0-byte EOF succeeds.
    const empty = await ni.readShareItemBlob(
      { async readShareItem() { return { base64: '', offset: 0, bytesRead: 0, size: 0, eof: true }; } },
      { id: UUID_A, path: 'empty.txt' },
    );
    assert.equal(empty.size, 0);

    // Empty non-EOF stalls -> rejected.
    await assert.rejects(
      () => ni.readShareItemBlob(
        { async readShareItem() { return { base64: '', offset: 0, bytesRead: 0, eof: false }; } },
        { id: UUID_A, path: 'stall.bin' },
      ),
      /stalled/,
    );
    // bytesRead mismatch -> rejected.
    await assert.rejects(
      () => ni.readShareItemBlob(
        { async readShareItem() { return { base64: 'AQID', offset: 0, bytesRead: 99, eof: true }; } },
        { id: UUID_A, path: 'bad.bin' },
      ),
      /mismatch/,
    );
    // Oversized -> rejected.
    await assert.rejects(
      () => ni.readShareItemBlob(
        { async readShareItem() { return { base64: 'AQIDBA==', offset: 0, bytesRead: 4, size: 4, eof: true }; } },
        { id: UUID_A, path: 'big.bin', maxBytes: 2 },
      ),
      /exceeds/,
    );
    // Invalid base64 -> rejected.
    await assert.rejects(
      () => ni.readShareItemBlob(
        { async readShareItem() { return { base64: 'not!valid', offset: 0, eof: true }; } },
        { id: UUID_A, path: 'b64.bin' },
      ),
      /base64/,
    );
    // AbortSignal -> rejected.
    const ac = new AbortController();
    ac.abort();
    await assert.rejects(
      () => ni.readShareItemBlob(
        { async readShareItem() { return { base64: '', eof: true }; } },
        { id: UUID_A, path: 'ab.bin', signal: ac.signal },
      ),
      /abort/i,
    );

    // clearNativeShare skips synthetic web IDs and swallows bridge failures.
    const cleared: string[] = [];
    assert.equal(await ni.clearNativeShare({ async clearShare({ id }) { cleared.push(id); return { ok: true }; } }, 'web-share-1'), false);
    assert.equal(await ni.clearNativeShare({ async clearShare({ id }) { cleared.push(id); return { ok: true }; } }, UUID_A.toUpperCase()), true);
    assert.deepEqual(cleared, [UUID_A]);
    assert.equal(await ni.clearNativeShare({ async clearShare() { throw new Error('boom'); } }, UUID_A), false);
  });

  it('5. deduplicates cold-start, warm triple-delivery, shares, supports releaseShortcut, defer/reclaim, and URL strip', async () => {
    const coldPayload = { type: 'shortcut', action: 'record' };
    let readyCalls = 0;
    let drainCalls = 0;
    let clock = 1000;
    const bridge = {
      async ready() { readyCalls += 1; return { ok: true }; },
      async drainPending() {
        drainCalls += 1;
        return { actions: [coldPayload, { type: 'shortcut', action: 'record' }] };
      },
      async readShareItem() { return { base64: '', eof: true }; },
      async clearShare() { return { ok: true }; },
    };
    const { win, doc } = makeFakeWindow({ pending: [coldPayload], bridge });
    const received: Array<{ action: unknown; source: string }> = [];
    const router = ni.createNativeActionRouter({
      window: win,
      now: () => clock,
      onAction: (action, source) => { received.push({ action, source }); },
    });
    await router.start();
    assert.equal(readyCalls, 1);
    assert.equal(drainCalls, 1);
    assert.equal(received.length, 1, 'cold-start record opens exactly once');
    assert.deepEqual(win.__impPendingNativeActions, []);

    // Releasing shortcut lets immediate reopen succeed even at the same timestamp.
    router.releaseShortcut('record');
    const warm = { type: 'shortcut', action: 'record' };
    win.__impPendingNativeActions!.push(warm);
    assert.equal(win.__impDispatchNativeAction!(warm), true);
    win.dispatchEvent(new CustomEvent(ni.NATIVE_INTAKE_EVENT, { detail: warm }));
    assert.equal(received.length, 2, 'warm triple delivery fires once');
    assert.deepEqual(win.__impPendingNativeActions, [], 'spliced out for Android/iOS');

    // Share dedup across distinct objects (case-insensitive UUID).
    const s1 = { type: 'share', id: UUID_A, text: 'hello', items: [] };
    const s2 = { type: 'share', id: UUID_A.toUpperCase(), text: 'hello', items: [] };
    assert.equal(win.__impDispatchNativeAction!(s1), true);
    assert.equal(win.__impDispatchNativeAction!(s2), true);
    assert.equal(received.length, 3);

    // Visibility resume calls drainPending without duplicating.
    doc.visibilityState = 'visible';
    doc.dispatchEvent(new Event('visibilitychange'));
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(drainCalls, 2);
    assert.equal(received.length, 3);

    // After dedup window elapses, deep link dispatches cleanly.
    clock += 1000;
    assert.equal(router.dispatchDeepLink('impromptu://action/record'), true);
    assert.equal(received.length, 4);

    router.dispose();
    assert.equal(win.__impDispatchNativeAction, undefined);

    // Zone A defer-for-reclaim leaves payload in __impPendingNativeActions and returns false.
    let defer = true;
    let deferredDrains = 0;
    const shareB = { type: 'share', id: UUID_B, title: 'Keep', items: [] };
    const za = makeFakeWindow({
      pending: [shareB],
      bridge: {
        ...bridge,
        async drainPending() { deferredDrains += 1; return { actions: [] }; },
      },
    });
    const zaGot: unknown[] = [];
    const zaRouter = ni.createNativeActionRouter({
      window: za.win,
      shouldDefer: () => defer,
      onAction: (a) => { zaGot.push(a); },
    });
    await zaRouter.start();
    assert.equal(zaGot.length, 0);
    assert.equal(deferredDrains, 0, 'skips drainPending while Zone B transition is active');
    assert.equal(za.win.__impDispatchNativeAction!(shareB), false);
    assert.deepEqual(za.win.__impPendingNativeActions, [shareB]);
    defer = false;
    await zaRouter.drain();
    assert.equal(zaGot.length, 1);
    assert.equal(deferredDrains, 1);
    assert.deepEqual(za.win.__impPendingNativeActions, []);
    zaRouter.dispose();

    // initialSearch survives shell URL rewrite and strips remaining intake params.
    const pwa = makeFakeWindow({ search: '?view=chat&action=capture' });
    const pwaGot: Array<{ action: unknown; source: string }> = [];
    const pwaRouter = ni.createNativeActionRouter({
      window: pwa.win,
      initialSearch: '?view=chat&action=capture',
      onAction: (action, source) => { pwaGot.push({ action, source }); },
    });
    await pwaRouter.start();
    assert.deepEqual(pwaGot, [{ action: { type: 'shortcut', action: 'capture' }, source: 'web' }]);
    assert.deepEqual(pwa.replaced, ['/?view=chat']);
    pwaRouter.dispose();
  });

  it('6. formats recording clock/MIME/filename, share MIME badges, and Workbench body/task fields', () => {
    assert.equal(vr.formatRecordingClock(0), '00:00');
    assert.equal(vr.formatRecordingClock(65_900), '01:05');
    assert.equal(vr.formatRecordingClock(3_661_000), '1:01:01');
    assert.equal(vr.pickRecordingMime((m) => m === 'audio/mp4'), 'audio/mp4');
    assert.equal(vr.pickRecordingMime(() => false), '');
    assert.equal(vr.audioExtensionForMime('audio/mp4;codecs=mp4a'), 'm4a');
    assert.equal(vr.audioExtensionForMime('audio/webm;codecs=opus'), 'webm');
    assert.match(vr.buildRecordingFilename('audio/ogg', Date.UTC(2026, 11, 29, 18, 0, 0)), /^recording-20261229T180000Z\.ogg$/);

    assert.equal(si.formatMimeBadge('image/jpeg'), 'JPG');
    assert.equal(si.formatMimeBadge('application/pdf'), 'PDF');
    assert.equal(si.formatMimeBadge('text/plain'), 'TXT');
    assert.equal(si.formatMimeBadge('application/octet-stream'), 'FILE');
    assert.equal(si.iconForMime('audio/mp4'), 'mic');
    assert.equal(si.iconForMime('video/mp4'), 'video');
    assert.equal(si.iconForMime('image/png'), 'image');

    assert.equal(
      wbNi.composeIntakeBody({ note: 'Check this', title: 'Spec', url: 'https://example.com/s', text: 'Summary' }),
      'Check this\n\n[Spec](https://example.com/s)\n\nSummary',
    );
    assert.equal(
      wbNi.composeIntakeBody({ title: 'Wiki', url: 'https://en.wikipedia.org/wiki/Foo_(bar)' }),
      '[Wiki](<https://en.wikipedia.org/wiki/Foo_(bar)>)',
    );
    const task = wbNi.deriveTaskFields({ note: 'Follow up\nDetails here', url: 'https://example.com/s' });
    assert.equal(task.title, 'Follow up');
    assert.ok(task.description.includes('Details here') && task.description.includes('https://example.com/s'));
  });
});
