// Unit tests for lazy Settings -> Profile validation, CAS commit ops, Direct-Store API
// self-only guards, and Document-scoped human author profile propagation.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [profMod, msgHelpers, settingsMod, dsMod] = await Promise.all([
  import('../profile_settings.ts'),
  import('@imp/components/message_helpers'),
  import('../settings.ts'),
  import('../direct_store.ts'),
]);

const SHA = 'a'.repeat(64);

function makeFakeDoc(metaUser = ''): Document {
  return {
    querySelector: (sel: string) => {
      if (sel === 'meta[name="imp-user-name"]' && metaUser) {
        return { getAttribute: (k: string) => (k === 'content' ? metaUser : null) };
      }
      return null;
    },
  } as unknown as Document;
}

describe('profile_settings', () => {
  it('1. validates and normalizes profile drafts and avatar files in parity with Rust', () => {
    const ok = profMod.validateProfileDraft({
      displayName: '  Alex Rivera  ',
      handle: ' @alex.r ',
      title: '  Systems Engineer ',
      bio: 'Line one\r\nLine two  ',
      avatar: `/stores/default/api/v1/blobs/${SHA}`,
    });
    assert.equal(ok.ok, true);
    if (ok.ok) {
      assert.deepEqual(ok.value, {
        displayName: 'Alex Rivera',
        handle: 'alex.r',
        title: 'Systems Engineer',
        bio: 'Line one\nLine two',
        avatar: `/stores/default/api/v1/blobs/${SHA}`,
      });
    }

    // Unicode code-point counting matches Rust chars().count() (128 emoji ok, 129 rejected).
    const emoji128 = '🙂'.repeat(profMod.MAX_PROFILE_DISPLAY_NAME_CHARS);
    assert.equal(profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: emoji128 }).ok, true);
    const emoji129 = profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: `${emoji128}🙂` });
    assert.equal(emoji129.ok, false);
    if (!emoji129.ok) assert.match(emoji129.errors.displayName ?? '', /128/);

    // Blank / whitespace / control chars rejected unless allowEmptyDisplayName (for Reset/Undo).
    for (const badName of ['', '   ', 'Alex\nRivera', 'Alex\u0000', 'Alex\u0085']) {
      const r = profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: badName });
      assert.equal(r.ok, false, `expected invalid displayName: ${JSON.stringify(badName)}`);
      if (!r.ok) assert.ok(r.errors.displayName);
    }
    assert.equal(profMod.validateProfileDraft(profMod.EMPTY_USER_PROFILE, { allowEmptyDisplayName: true }).ok, true);

    for (const badHandle of ['Alice', 'alice--bot', '-alice', 'alice.', 'a b', 'a'.repeat(33), '@@alice']) {
      const r = profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: 'Alice', handle: badHandle });
      assert.equal(r.ok, false, `expected invalid handle: ${badHandle}`);
      if (!r.ok) assert.ok(r.errors.handle);
    }

    assert.equal(profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: 'A', title: 'x'.repeat(129) }).ok, false);
    assert.equal(profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: 'A', title: 'a\nb' }).ok, false);
    assert.equal(profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: 'A', bio: 'x'.repeat(501) }).ok, false);
    assert.equal(profMod.validateProfileDraft({ ...profMod.EMPTY_USER_PROFILE, displayName: 'A', bio: 'a\u0007b' }).ok, false);

    for (const goodAv of [`/api/v1/blobs/${SHA}`, `/stores/default/api/v1/blobs/${SHA}`, `/imp/stores/team-a/api/v1/blobs/${SHA}`]) {
      assert.equal(msgHelpers.isSafeProfileAvatarPath(goodAv), true, goodAv);
    }
    for (const badAv of [
      'javascript:alert(1)',
      'data:image/png;base64,AAAA',
      `https://example.test/api/v1/blobs/${SHA}`,
      `//example.test/stores/default/api/v1/blobs/${SHA}`,
      `/stores/../api/v1/blobs/${SHA}`,
      `/stores/./api/v1/blobs/${SHA}`,
      `/other/api/v1/blobs/${SHA}`,
      `/api/v1/blobs/${SHA}?w=64`,
      '/api/v1/blobs/short',
      ` /api/v1/blobs/${SHA}`,
    ]) {
      assert.equal(msgHelpers.isSafeProfileAvatarPath(badAv), false, badAv);
    }

    // parseProfileBody strips unsafe avatars and ignores non-profile fields.
    assert.deepEqual(
      profMod.parseProfileBody({
        display_name: '  Alice ',
        handle: 'alice',
        title: 'Lead',
        bio: 'Hi',
        avatar: 'javascript:alert(1)',
        role: 'owner',
        user_name: 'ignored',
      }),
      { displayName: 'Alice', handle: 'alice', title: 'Lead', bio: 'Hi', avatar: '' },
    );

    // Avatar file checks.
    assert.deepEqual(profMod.validateAvatarFile({ type: 'image/png', size: 1024 }), { ok: true, mime: 'image/png' });
    assert.deepEqual(profMod.validateAvatarFile({ type: 'image/jpg', size: 1024 }), { ok: true, mime: 'image/jpeg' });
    assert.equal(profMod.validateAvatarFile({ type: 'image/svg+xml', size: 100 }).ok, false);
    assert.equal(profMod.validateAvatarFile({ type: 'image/png', size: 0 }).ok, false);
    assert.equal(profMod.validateAvatarFile({ type: 'image/png', size: profMod.MAX_PROFILE_AVATAR_UPLOAD_BYTES + 1 }).ok, false);
  });

  it('2. builds minimal CAS commit ops preserving existing tags and clearing via RFC 7396 null', () => {
    assert.equal(profMod.buildProfileCommitOps('human:owner', 0, [], profMod.EMPTY_USER_PROFILE, profMod.EMPTY_USER_PROFILE), null);

    const createOps = profMod.buildProfileCommitOps(
      'human:owner',
      0,
      [],
      profMod.EMPTY_USER_PROFILE,
      { displayName: 'Alex', handle: 'alex', title: '', bio: '', avatar: '' },
    );
    assert.deepEqual(createOps, [{
      PutNode: {
        id: 'human:owner',
        tags: ['actor', 'human'],
        owner: 'human:owner',
        body: { display_name: 'Alex', handle: 'alex' },
      },
    }]);

    // Existing store-seeded node missing `actor` and `human` gets PatchNode + AddTags.
    const patchOps = profMod.buildProfileCommitOps(
      'human:bob',
      3,
      ['kind:human', 'role:member'],
      { displayName: 'Bob', handle: 'bobby', title: 'Eng', bio: '', avatar: '' },
      { displayName: 'Bob Patel', handle: '', title: 'Eng', bio: 'Hello', avatar: '' },
    );
    assert.deepEqual(patchOps, [
      {
        PatchNode: {
          id: 'human:bob',
          patch: { display_name: 'Bob Patel', handle: null, bio: 'Hello' },
          actor: 'human:bob',
        },
      },
      {
        AddTags: {
          id: 'human:bob',
          tags: ['actor', 'human'],
          actor: 'human:bob',
        },
      },
    ]);

    // Already-tagged node emits only PatchNode; unchanged returns null.
    const same = { displayName: 'Bob', handle: '', title: '', bio: '', avatar: '' };
    assert.equal(profMod.buildProfileCommitOps('human:bob', 4, ['actor', 'human'], same, same), null);
    const taggedOps = profMod.buildProfileCommitOps('human:bob', 4, ['actor', 'human', 'role:member'], same, { ...same, displayName: 'Robert' });
    assert.equal(taggedOps?.length, 1);
    assert.ok(taggedOps && 'PatchNode' in taggedOps[0]!);
  });

  it('3. propagates Document-scoped author profiles with solo alias, non-human isolation, optimistic rollback & clear', () => {
    const doc = makeFakeDoc('tester');
    const ac = new AbortController();
    let notifications = 0;
    msgHelpers.watchDocumentAuthorProfiles(doc, () => { notifications += 1; }, ac.signal);

    // Solo Store: human:owner maps to `owner`, `user`, and `ownerAlias` (`tester`), never to agents.
    msgHelpers.syncDocumentAuthorProfiles(doc, [
      { id: 'human:owner', tags: ['actor', 'human'], version: 1, body: { display_name: 'Alex Rivera', avatar: `/api/v1/blobs/${SHA}` } },
      { id: 'human:alice', tags: ['actor', 'human'], version: 2, body: { display_name: 'Alice Chen' } },
      { id: 'agent:tester', tags: ['actor', 'agent'], version: 1, body: { display_name: 'Bot' } },
    ], 'tester');
    assert.equal(notifications, 1);
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester'), 'Alex Rivera');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'human:owner'), 'Alex Rivera');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'user'), 'Alex Rivera');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'alice'), 'Alice Chen');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'bob'), 'bob');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester', true), 'tester');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'agent:alice'), 'alice');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'system:cron'), 'cron');
    assert.equal(msgHelpers.resolveMessageAuthorProfile(doc, 'tester')?.avatar, `/api/v1/blobs/${SHA}`);
    assert.equal(msgHelpers.resolveMessageAuthorProfile(doc, 'tester', true), null);

    // Unrelated agent heartbeat does not re-notify listeners.
    msgHelpers.syncDocumentAuthorProfiles(doc, [
      { id: 'human:owner', tags: ['actor', 'human'], version: 1, body: { display_name: 'Alex Rivera', avatar: `/api/v1/blobs/${SHA}` } },
      { id: 'human:alice', tags: ['actor', 'human'], version: 2, body: { display_name: 'Alice Chen' } },
      { id: 'agent:lead', tags: ['actor', 'agent'], version: 99, body: { heartbeat_ms: 12345 } },
    ], 'tester');
    assert.equal(notifications, 1);

    // 0 ms optimistic override -> rollback -> commit -> auto-prune when SSE catches up.
    msgHelpers.setDocumentAuthorProfileOverride(doc, 'human:owner', { displayName: 'Optimistic' });
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester'), 'Optimistic');
    msgHelpers.setDocumentAuthorProfileOverride(doc, 'human:owner', undefined);
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester'), 'Alex Rivera');

    msgHelpers.setDocumentAuthorProfileOverride(doc, 'human:owner', { displayName: 'Saved V2', version: 2 }, 2);
    // Stale v1 SSE does not clobber v2 override.
    msgHelpers.syncDocumentAuthorProfiles(doc, [
      { id: 'human:owner', tags: ['actor', 'human'], version: 1, body: { display_name: 'Alex Rivera' } },
    ], 'tester');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester'), 'Saved V2');
    // Newer v3 SSE clearing profile prunes override.
    msgHelpers.syncDocumentAuthorProfiles(doc, [
      { id: 'human:owner', tags: ['actor', 'human'], version: 3, body: {} },
    ], 'tester');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester'), 'tester');

    // Shared Store (no ownerAlias): `bob` never inherits `human:owner`.
    msgHelpers.syncDocumentAuthorProfiles(doc, [
      { id: 'human:owner', tags: ['actor', 'human'], version: 4, body: { display_name: 'Owner Name' } },
    ], '');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'bob'), 'bob');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'tester'), 'tester');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'user'), 'tester');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'you'), 'tester');
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'human:owner'), 'Owner Name');

    // Clear on sign-out & AbortSignal unsubscribe.
    msgHelpers.clearDocumentAuthorProfiles(doc);
    assert.equal(msgHelpers.displayMessageAuthor(doc, 'human:owner'), 'tester');
    const beforeAbort = notifications;
    ac.abort();
    msgHelpers.setDocumentAuthorProfileOverride(doc, 'human:owner', { displayName: 'After' });
    assert.equal(notifications, beforeAbort);
    msgHelpers.clearDocumentAuthorProfiles(doc);
  });

  it('4. enforces lazy profile_settings.js boundary and matchesProfileFilter', () => {
    const shellDist = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    const settingsDist = readFileSync(resolve(WB_UI, 'dist/settings.js'), 'utf8');
    assert.equal(/^import\s+.*profile_settings/m.test(shellDist), false, 'dist/shell.js must not eagerly import profile_settings');
    assert.equal(/^import\s+.*profile_settings/m.test(settingsDist), false, 'dist/settings.js must not eagerly import profile_settings');
    assert.equal(/import\(['"]\.\/profile_settings\.js['"]\)/.test(settingsDist), true, 'dist/settings.js must lazily import profile_settings.js');

    assert.equal(settingsMod.matchesProfileFilter('', false, ''), true);
    assert.equal(settingsMod.matchesProfileFilter('', true, ''), false);
    assert.equal(settingsMod.matchesProfileFilter('', false, 'profile'), true);
    assert.equal(settingsMod.matchesProfileFilter('', false, 'account'), true);
    assert.equal(settingsMod.matchesProfileFilter('', false, 'spaces'), false);
    assert.equal(settingsMod.matchesProfileFilter('avatar', false, ''), true);
    assert.equal(settingsMod.matchesProfileFilter('rivera', false, '', 'Alex Rivera'), true);
    assert.equal(settingsMod.matchesProfileFilter('zzzz-nope', false, '', 'Alex Rivera'), false);
  });

  it('5. createDirectProfileSettingsApi fails closed on cross-user, read-only, unauth, and 409', async () => {
    let authBody: Record<string, unknown> = { authenticated: true, principal: 'human:bob', read_only: false };
    let commitStatus = 200;
    const calls: string[] = [];
    const jsonResp = (status: number, body: unknown) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    const client = {
      baseUrl: '',
      fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        calls.push(`${init?.method ?? 'GET'} ${url}`);
        if (url === '/config.json') {
          return jsonResp(200, {
            stores: [{ id: 'default', url: '/stores/default', default: true }],
          });
        }
        if (url.endsWith('/api/auth/status')) return jsonResp(200, authBody);
        if (url.endsWith('/api/v1/read')) {
          return jsonResp(200, {
            result: {
              Node: {
                id: 'human:bob',
                tags: ['actor', 'human'],
                owner: 'human:bob',
                version: 2,
                body: { display_name: 'Bob' },
              },
            },
          });
        }
        if (url.endsWith('/api/v1/commit')) {
          if (commitStatus === 409) return jsonResp(409, { code: 'E_CONFLICT', error: 'stale' });
          return jsonResp(200, {
            head_seq: 10,
            nodes: [{ id: 'human:bob', tags: ['actor', 'human'], version: 3 }],
          });
        }
        if (url.endsWith('/api/v1/blobs')) {
          return jsonResp(200, { id: SHA, sha256: SHA, mime_type: 'image/png', size_bytes: 4 });
        }
        return jsonResp(404, { error: 'not found' });
      },
    } as unknown as import('@imp/core/host/client').ImpClient;

    // Seed binding via resolveDirectStoreBinding probe.
    const binding = await dsMod.resolveDirectStoreBinding(client, { probe: true, basePath: '' });
    assert.ok(binding, 'direct store binding resolved');
    const api = profMod.createDirectProfileSettingsApi(client);

    const loaded = await api.load();
    assert.equal(loaded.principal, 'human:bob');
    assert.equal(loaded.version, 2);
    assert.equal(loaded.writable, true);
    assert.equal(loaded.profile.displayName, 'Bob');

    // Cross-user save rejected 403 before issuing /api/v1/commit.
    const commitsBefore = calls.filter((c) => c.includes('/api/v1/commit')).length;
    await assert.rejects(
      () => api.save({
        principal: 'human:alice',
        expectedVersion: 1,
        tags: ['actor', 'human'],
        previous: profMod.EMPTY_USER_PROFILE,
        profile: { ...profMod.EMPTY_USER_PROFILE, displayName: 'Spoof' },
      }),
      (err: unknown) => (err as { status?: number }).status === 403,
    );
    assert.equal(calls.filter((c) => c.includes('/api/v1/commit')).length, commitsBefore);

    // Read-only session rejected 403.
    authBody = { authenticated: true, principal: 'human:bob', read_only: true };
    await assert.rejects(
      () => api.save({
        principal: 'human:bob',
        expectedVersion: 2,
        tags: ['actor', 'human'],
        previous: loaded.profile,
        profile: { ...loaded.profile, displayName: 'Bob 2' },
      }),
      (err: unknown) => (err as { status?: number }).status === 403,
    );

    // Unauthenticated rejected 401.
    authBody = { authenticated: false };
    await assert.rejects(() => api.load(), (err: unknown) => (err as { status?: number }).status === 401);

    // 409 conflict surfaced clearly, then 200 succeeds and returns v3.
    authBody = { authenticated: true, principal: 'human:bob', read_only: false };
    commitStatus = 409;
    await assert.rejects(
      () => api.save({
        principal: 'human:bob',
        expectedVersion: 2,
        tags: ['actor', 'human'],
        previous: loaded.profile,
        profile: { ...loaded.profile, displayName: 'Bob 2' },
      }),
      (err: unknown) => (err as { status?: number }).status === 409,
    );
    commitStatus = 200;
    const saved = await api.save({
      principal: 'human:bob',
      expectedVersion: 2,
      tags: ['actor', 'human'],
      previous: loaded.profile,
      profile: { ...loaded.profile, displayName: '  Bob Patel ' },
    });
    assert.equal(saved.version, 3);
    assert.equal(saved.profile.displayName, 'Bob Patel');

    // Avatar upload returns proxied same-origin Store blob path and rejects SVG.
    const png = new File([new Uint8Array([1, 2, 3, 4])], 'av.png', { type: 'image/png' });
    assert.equal(await api.uploadAvatar!(png), `/stores/default/api/v1/blobs/${SHA}`);
    const svg = new File(['<svg/>'], 'av.svg', { type: 'image/svg+xml' });
    await assert.rejects(() => api.uploadAvatar!(svg), (err: unknown) => (err as { status?: number }).status === 400);
  });

  it('toProfileWirePayload and saveSignupProfile validate, merge safely, propagate, and roll back on error/abort', async () => {
    assert.equal(profMod.toProfileWirePayload(profMod.EMPTY_USER_PROFILE), null);
    assert.deepEqual(
      profMod.toProfileWirePayload({
        displayName: 'Alex Rivera',
        handle: 'alex.r',
        title: '',
        bio: 'Hi',
        avatar: '',
      }),
      { display_name: 'Alex Rivera', handle: 'alex.r', bio: 'Hi' },
    );

    // Invalid draft rejected 400 before touching API.
    let loads = 0;
    let saves = 0;
    const base = {
      principal: 'human:owner',
      version: 2,
      tags: ['actor', 'human'],
      writable: true,
      profile: { displayName: 'Old', handle: 'old.h', title: 'Eng', bio: 'Keep me', avatar: '' },
    };
    let nextMode: 'ok' | 'fail500' | 'abort' = 'ok';
    let abortCtrl: AbortController | null = null;
    const fakeDoc = { querySelectorAll: () => [] } as unknown as Document;
    const api = {
      async load() {
        loads += 1;
        return base;
      },
      async save(input: Parameters<typeof profMod.saveSignupProfile>[0] extends { save(i: infer I): unknown } ? I : never) {
        saves += 1;
        // 0 ms optimistic override is active while save is in flight.
        assert.equal(msgHelpers.resolveMessageAuthorProfile(fakeDoc, 'human:owner')?.displayName, input.profile.displayName);
        if (nextMode === 'fail500') throw Object.assign(new Error('boom'), { status: 500 });
        if (nextMode === 'abort') {
          abortCtrl?.abort();
          return { ...base, version: 3, profile: input.profile };
        }
        return { ...base, version: 3, profile: input.profile };
      },
    };

    await assert.rejects(
      () => profMod.saveSignupProfile(api, { ...profMod.EMPTY_USER_PROFILE, handle: 'Bad--Handle' }),
      (err: unknown) => (err as { status?: number }).status === 400,
    );
    assert.equal(loads, 0);
    assert.equal(saves, 0);

    // Blank draft with mergeOnly is a zero-RPC no-op.
    assert.equal(await profMod.saveSignupProfile(api, profMod.EMPTY_USER_PROFILE, { mergeOnly: true }), null);
    assert.equal(loads, 0);
    assert.equal(saves, 0);

    // Error rolls back optimistic override to base v2.
    nextMode = 'fail500';
    await assert.rejects(
      () => profMod.saveSignupProfile(
        api,
        { ...profMod.EMPTY_USER_PROFILE, displayName: '  New Name ' },
        { mergeOnly: true, doc: fakeDoc, ownerAlias: 'tester' },
      ),
      /boom/,
    );
    assert.equal(msgHelpers.resolveMessageAuthorProfile(fakeDoc, 'human:owner')?.displayName, 'Old');

    // Abort clears optimistic override instead of pinning Infinity.
    nextMode = 'abort';
    abortCtrl = new AbortController();
    const aborted = await profMod.saveSignupProfile(
      api,
      { ...profMod.EMPTY_USER_PROFILE, displayName: 'Aborted' },
      { base, mergeOnly: true, doc: fakeDoc, signal: abortCtrl.signal },
    );
    assert.equal(aborted, null);
    assert.equal(msgHelpers.resolveMessageAuthorProfile(fakeDoc, 'human:owner'), null);

    // Successful mergeOnly trims displayName, strips leading @ on handle, and preserves bio/title.
    nextMode = 'ok';
    const saved = await profMod.saveSignupProfile(
      api,
      { ...profMod.EMPTY_USER_PROFILE, displayName: '  New Name ', handle: '@new.h' },
      { base, mergeOnly: true, doc: fakeDoc, ownerAlias: 'tester' },
    );
    assert.ok(saved);
    assert.equal(saved.version, 3);
    assert.deepEqual(saved.profile, {
      displayName: 'New Name',
      handle: 'new.h',
      title: 'Eng',
      bio: 'Keep me',
      avatar: '',
    });
    assert.equal(msgHelpers.resolveMessageAuthorProfile(fakeDoc, 'human:owner')?.displayName, 'New Name');
    assert.equal(msgHelpers.resolveMessageAuthorProfile(fakeDoc, 'tester')?.displayName, 'New Name');
    msgHelpers.clearDocumentAuthorProfiles(fakeDoc);
  });
});
