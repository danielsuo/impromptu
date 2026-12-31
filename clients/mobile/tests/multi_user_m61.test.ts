// Deterministic tests for Multi-User M6.1a (specs/multi-user.md, Native Mobile & PWA Composition):
// (a) Dual-account same-host pairing (human:alice vs human:bob) -> distinct PrincipalHash & disjoint pairing_ids,
// (b) OIDC PKCE (/api/auth/oidc/{start,callback,exchange} with RFC 8252 custom-scheme redirect) fail-closed on state/verifier mismatch,
// (c) /?store=team-core deep link routing,
// (d) Zero store_id/target bytes in outer e2ee and mode="wake" push envelopes + route.store inside HPKE plaintext + post-wake GET /api/{inbox,feed}?stores=all,
// (e) Zone A instances <-> Zone B Linked Workbenches alignment + single-space 403 revocation wipe preserving Personal & sibling pairing_ids.

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const MOBILE_DIR = resolve(HERE, '..');
const REPO_ROOT = resolve(MOBILE_DIR, '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme', `${sub}.ts`)).href, context);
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

const { normalizeServerUrl } = await import('../src/discovery.ts');
const {
  OIDC_MOBILE_REDIRECT_URI,
  buildWorkbenchDeepLinkUrl,
  computePkceS256Challenge,
  createOidcPkceRequest,
  exchangeOidcPkceCode,
  parseDecryptedPushPlaintext,
  parseOidcCallbackUri,
  parseWorkbenchDeepLinkUrl,
  validateOuterPushEnvelope,
  verifyPkceVerifierMatchesChallenge,
} = await import('../src/pairing.ts');
const {
  alignInstanceWithZoneB,
  computePrincipalHash,
  createEmptyPushMeta,
  createEmptyRegistry,
  findDuplicatePairing,
  findPairingByAccount,
  isPrincipalHash,
  parseInstanceRegistry,
  purgeRevokedSpaceFromInstance,
  reconcileLinkedWorkbenches,
  resolvedPrincipalHash,
  toCachedHandshake,
  upsertInstance,
} = await import('../src/registry.ts');
const {
  ZONE_A_REGISTRY_STORAGE_KEY,
  createWebKitZoneABridge,
  fetchPostWakeStoresAll,
  parseInstanceRoute,
  purgeScopedSpaceKeys,
} = await import('../src/host_bridge.ts');
const { createFakeZoneABridge } = await import('./fake_zone_a_bridge.ts');
const { ZoneAController } = await import('../src/controller.ts');

import type { DiscoveryHandshake } from '../src/discovery.ts';
import type { InstanceOpenArgs, StorageLike } from '../src/host_bridge.ts';
import type { SavedInstance } from '../src/registry.ts';

const HOST_URL = 'https://team.example.ts.net';
const TEAM_HUB_URL = 'https://ml-hub.example.ts.net';
const INST_TEAM = 'inst_7a2f4b8c9d0e4123a4b5c6d7e8f90123';
const INST_HUB = 'inst_11112222333344445555666677778888';
const PAIR_ALICE = '11111111-1111-4111-8111-111111111111';
const PAIR_BOB = '22222222-2222-4222-9222-222222222222';
const PAIR_HUB = '33333333-3333-4333-8333-333333333333';
const NOW = 1_798_000_000_000;

class MemoryStorage implements StorageLike {
  readonly map = new Map<string, string>();
  get length(): number {
    return this.map.size;
  }
  key(index: number): string | null {
    return Array.from(this.map.keys())[index] ?? null;
  }
  getItem(key: string): string | null {
    return this.map.get(key) ?? null;
  }
  setItem(key: string, value: string): void {
    this.map.set(key, value);
  }
  removeItem(key: string): void {
    this.map.delete(key);
  }
}

function makeOidcHandshake(overrides: Partial<DiscoveryHandshake> = {}): DiscoveryHandshake {
  return {
    service: 'impromptu',
    instance_id: INST_TEAM,
    display_name: 'Team Server',
    protocol_version: 2,
    min_protocol_version: 1,
    ui_version: '9f8e7d6c5b4a3210',
    asset_manifest_hash: '1a2b3c4d5e6f7081',
    schema_version: 2,
    min_client_schema: 1,
    base_path: '',
    auth_modes: ['device_pair', 'oidc', 'bearer_token'],
    capabilities: ['sse.cursor_vector', 'auth.device_tokens', 'push.relay_e2ee_v1', 'push.relay_wake_v1'],
    limits: { max_blob_bytes: 2_097_152, sse_max_gap: 2_000 },
    push: { enabled: true, modes: ['e2ee', 'wake'], webpush_vapid_pubkey: null },
    oidc: {
      issuer_url: 'https://idp.example.com',
      client_id: 'impromptu-mobile',
      authorization_endpoint: 'https://idp.example.com/authorize',
      start_endpoint: '/api/auth/oidc/start',
      callback_endpoint: '/api/auth/oidc/callback',
      exchange_endpoint: '/api/auth/oidc/exchange',
      mobile_redirect_uri: OIDC_MOBILE_REDIRECT_URI,
    },
    ...overrides,
  };
}

function nodeSha256Hex32(canonical: string): string {
  return createHash('sha256').update(canonical, 'utf8').digest('hex').slice(0, 32);
}

describe('M6.1 (a) PrincipalHash parity & dual-account same-host pairing', () => {
  it('matches Workbench/Swift/Rust PrincipalHash vectors byte-for-byte', () => {
    const alicePh = computePrincipalHash('human:alice', true);
    const bobPh = computePrincipalHash('human:bob', true);
    assert.equal(isPrincipalHash(alicePh), true);
    assert.equal(isPrincipalHash(bobPh), true);
    assert.notEqual(alicePh, bobPh);
    assert.equal(alicePh, nodeSha256Hex32('human:alice'));
    assert.equal(computePrincipalHash('alice', false), alicePh);
    assert.equal(computePrincipalHash(null, true), nodeSha256Hex32('human:owner'));
    assert.equal(computePrincipalHash(null, false), nodeSha256Hex32('anon'));
    assert.equal(computePrincipalHash('ignored', false, '@human:bob'), bobPh);
    assert.equal(computePrincipalHash(null, true, 'agent:alice--lead'), nodeSha256Hex32('agent:alice--lead'));
  });

  it('pairs human:alice and human:bob on identical host URL with disjoint pairing_ids and zero overwrite', async () => {
    const storage = new MemoryStorage();
    const mintedIds = [PAIR_ALICE, PAIR_BOB];
    let mintIdx = 0;
    const activeCodes = new Map<string, { principal: string; deviceId: string; token: string }>([
      ['A234-5678', { principal: 'human:alice', deviceId: 'dev_alice_1', token: 'tok_alice_secret' }],
      ['B234-5678', { principal: 'human:bob', deviceId: 'dev_bob_1', token: 'tok_bob_secret' }],
    ]);

    let revokedDeviceId: string | null = null;
    const hs = makeOidcHandshake();
    const bridge = createFakeZoneABridge({
      storage,
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({ status: 'ok', baseUrl, handshake: hs }),
      onRevoke: async ({ deviceId }) => {
        revokedDeviceId = deviceId;
        return true;
      },
      fetch: async (input, init) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (url === `${HOST_URL}/api/auth/pair/exchange`) {
          const parsed = JSON.parse(String(init?.body ?? '{}')) as { code?: string };
          const slot = activeCodes.get(parsed.code ?? '');
          if (!slot) {
            return new Response(JSON.stringify({ code: 'code_invalid', error: 'bad code' }), { status: 401 });
          }
          return new Response(
            JSON.stringify({
              device_id: slot.deviceId,
              instance_id: INST_TEAM,
              principal: slot.principal,
              scopes: ['member'],
              access_token: slot.token,
              refresh_token: `ref_${slot.principal}`,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      },
    });

    const ctrl = new ZoneAController({
      bridge,
      storage,
      now: () => NOW,
      mintId: () => mintedIds[mintIdx++]!,
      autoOpenOnBoot: false,
    });
    await ctrl.boot();

    // Pair human:alice on HOST_URL.
    ctrl.setUrlInput(HOST_URL);
    ctrl.setCodeInput('A234-5678');
    assert.equal(await ctrl.prepareCodePairing(), true);
    const aliceSaved = await ctrl.confirmPairing(HOST_URL);
    assert.ok(aliceSaved);
    assert.equal(aliceSaved.pairing_id, PAIR_ALICE);
    assert.equal(aliceSaved.principal, 'human:alice');
    assert.equal(aliceSaved.principal_hash, computePrincipalHash('human:alice', true));

    // Pair human:bob on the EXACT SAME HOST_URL & instance_id.
    ctrl.showAddServer();
    ctrl.setUrlInput(HOST_URL);
    ctrl.setCodeInput('B234-5678');
    assert.equal(await ctrl.prepareCodePairing(), true);
    const bobSaved = await ctrl.confirmPairing(HOST_URL);
    assert.ok(bobSaved);
    assert.equal(bobSaved.pairing_id, PAIR_BOB);
    assert.equal(bobSaved.principal, 'human:bob');
    assert.equal(bobSaved.principal_hash, computePrincipalHash('human:bob', true));
    assert.notEqual(aliceSaved.pairing_id, bobSaved.pairing_id);

    // Both accounts coexist in Tier 2 registry without overwriting each other or leaking Tier 1 tokens.
    const persisted = parseInstanceRegistry(JSON.parse(storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY)!));
    assert.equal(persisted.instances.length, 2);
    assert.equal(findDuplicatePairing(persisted, HOST_URL, INST_TEAM, 'human:alice')?.pairing_id, PAIR_ALICE);
    assert.equal(findDuplicatePairing(persisted, HOST_URL, INST_TEAM, 'human:bob')?.pairing_id, PAIR_BOB);
    assert.equal(findDuplicatePairing(persisted, HOST_URL, INST_TEAM, 'human:carol'), null);
    assert.equal(findPairingByAccount(persisted, HOST_URL, INST_TEAM, 'human:alice')?.pairing_id, PAIR_ALICE);
    assert.equal(findPairingByAccount(persisted, HOST_URL, INST_TEAM, 'human:bob')?.pairing_id, PAIR_BOB);
    assert.equal(storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY)!.includes('tok_alice_secret'), false);
    assert.equal(storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY)!.includes('tok_bob_secret'), false);

    // Disconnecting Alice revokes only dev_alice_1 and leaves Bob's pairing & Tier 1 credential intact.
    await ctrl.disconnectInstance(PAIR_ALICE);
    assert.equal(revokedDeviceId, 'dev_alice_1');
    assert.equal(ctrl.state.registry.instances.length, 1);
    assert.equal(ctrl.state.registry.instances[0]!.pairing_id, PAIR_BOB);
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_BOB]);

    // Re-pairing an existing human:bob slot with a human:alice pairing code resets identity-scoped state
    // (push, queued_outbox_count, spaces, linked_workbenches) even when instance_id is unchanged.
    await ctrl.syncZoneBMetadata(PAIR_BOB, {
      spaces: [{ id: 'team-bob', displayName: 'Bob Team', isShared: true }],
      linkedWorkbenches: [{ id: 'w1', label: 'Bob Hub', url: TEAM_HUB_URL }],
    });
    const bobWithState: SavedInstance = {
      ...ctrl.state.registry.instances[0]!,
      push: { enabled: true, mode: 'e2ee', relay_url: 'https://relay.example.com', route_id: 'bob-rt', expires_at: NOW + 60_000 },
      queued_outbox_count: 4,
    };
    const reStorage = new MemoryStorage();
    const reBridge = createFakeZoneABridge({
      storage: reStorage,
      initialRegistry: upsertInstance(createEmptyRegistry(), bobWithState, { makeActive: true }),
      initialCredentialPairingIds: [PAIR_BOB],
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({ status: 'ok', baseUrl, handshake: hs }),
      onExchange: async () => ({
        pairingId: PAIR_BOB,
        deviceId: 'dev_bob_repaired_as_alice',
        instanceId: INST_TEAM,
        principal: 'human:alice',
        scopes: ['member'],
        identityChanged: false,
        deviceChanged: false,
      }),
      onOpenInstance: async () => ({ state: 'opened_online' }),
    });
    const reCtrl = new ZoneAController({
      bridge: reBridge,
      storage: reStorage,
      now: () => NOW,
      autoOpenOnBoot: false,
    });
    await reCtrl.boot();
    reCtrl.showAddServer({ replacingPairingId: PAIR_BOB });
    reCtrl.setUrlInput(HOST_URL);
    reCtrl.setCodeInput('A234-5678');
    assert.equal(await reCtrl.prepareCodePairing(), true);
    const swapped = await reCtrl.confirmPairing(HOST_URL);
    assert.ok(swapped);
    assert.equal(swapped.pairing_id, PAIR_BOB);
    assert.equal(swapped.principal, 'human:alice');
    assert.equal(swapped.push.enabled, false);
    assert.equal(swapped.push.route_id, null);
    assert.equal(swapped.queued_outbox_count, 0);
    assert.equal(swapped.spaces, undefined);
    assert.equal(swapped.linked_workbenches, undefined);
    reCtrl.dispose();
    ctrl.dispose();
  });

  it('rejects mismatched principal_hash vs principal and reserved "store" principal in registry', () => {
    const baseInst: SavedInstance = {
      pairing_id: PAIR_ALICE,
      instance_id: INST_TEAM,
      base_url: HOST_URL,
      display_name: 'Team',
      alias: null,
      last_connected_at: NOW,
      last_active_at: NOW,
      handshake: toCachedHandshake(makeOidcHandshake()),
      push: createEmptyPushMeta(),
      offline_shell: null,
      queued_outbox_count: 0,
      unread_count: 0,
      principal: 'human:alice',
      principal_hash: computePrincipalHash('human:alice', true),
    };
    const reg = upsertInstance(createEmptyRegistry(), baseInst, { makeActive: true });
    assert.equal(resolvedPrincipalHash(reg.instances[0]!), computePrincipalHash('human:alice', true));

    assert.throws(
      () =>
        parseInstanceRegistry({
          ...reg,
          instances: [{ ...baseInst, principal_hash: computePrincipalHash('human:bob', true) }],
        }),
      /does not match principal/,
    );
    assert.throws(
      () =>
        parseInstanceRegistry({
          ...reg,
          instances: [{ ...baseInst, principal: 'store', principal_hash: null }],
        }),
      /principal is invalid/,
    );
  });
});

describe('M6.1 (b) OIDC PKCE (/api/auth/oidc/{start,callback,exchange}) fail-closed gates', () => {
  it('completes RFC 8252 custom-scheme OIDC PKCE for dual accounts on same host and rejects state/verifier mismatches', async () => {
    const storage = new MemoryStorage();
    const mintedIds = [PAIR_ALICE, PAIR_BOB];
    let mintIdx = 0;
    const hs = makeOidcHandshake();
    const norm = normalizeServerUrl(HOST_URL, { requireExplicitScheme: true });
    assert.equal(norm.ok, true);
    if (!norm.ok) return;

    // 1. Verify PKCE request construction & S256 challenge parity.
    const pkceCheck = createOidcPkceRequest({
      url: norm.value,
      handshake: hs,
      state: 'fixed_state_1234567890abcd',
      codeVerifier: 'v'.repeat(48),
    });
    const startParsed = new URL(pkceCheck.startUrl);
    assert.equal(startParsed.origin, HOST_URL);
    assert.equal(startParsed.pathname, '/api/auth/oidc/start');
    assert.equal(startParsed.searchParams.get('redirect_uri'), OIDC_MOBILE_REDIRECT_URI);
    assert.equal(startParsed.searchParams.get('code_challenge_method'), 'S256');
    assert.equal(
      startParsed.searchParams.get('code_challenge'),
      computePkceS256Challenge('v'.repeat(48)),
    );
    assert.equal(verifyPkceVerifierMatchesChallenge('v'.repeat(48), pkceCheck.codeChallenge), true);
    assert.equal(verifyPkceVerifierMatchesChallenge('x'.repeat(48), pkceCheck.codeChallenge), false);

    // 2. Callback parser fail-closed checks.
    assert.equal(parseOidcCallbackUri('https://evil.example/cb?code=c1&state=s1').ok, false);
    const errCb = parseOidcCallbackUri(`${OIDC_MOBILE_REDIRECT_URI}?error=access_denied&state=fixed_state_1234567890abcd`);
    assert.equal(errCb.ok, false);
    if (!errCb.ok) assert.equal(errCb.code, 'provider_rejected');
    const badState = parseOidcCallbackUri(
      `${OIDC_MOBILE_REDIRECT_URI}?code=c1&state=wrong_state_1234567890`,
      'fixed_state_1234567890abcd',
    );
    assert.equal(badState.ok, false);
    if (!badState.ok) assert.equal(badState.code, 'state_mismatch');

    // 3. Exchange call counter to verify client-side PKCE/state gates fail closed BEFORE network call.
    let exchangeCalls = 0;
    const rejectedBridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({ status: 'ok', baseUrl, handshake: hs }),
      onOpenSso: async (args) => ({
        completed: true,
        callbackUri: `${OIDC_MOBILE_REDIRECT_URI}?code=hc_bad&state=tampered_state_abcdef123456`,
      }),
    });
    const rejectedCtrl = new ZoneAController({
      bridge: rejectedBridge,
      now: () => NOW,
      autoOpenOnBoot: false,
      fetch: async () => {
        exchangeCalls += 1;
        return new Response('{}', { status: 200 });
      },
    });
    await rejectedCtrl.boot();
    assert.equal(await rejectedCtrl.openSso({ baseUrl: HOST_URL, oidc: true }), false);
    assert.equal(exchangeCalls, 0, 'state mismatch must abort before /api/auth/oidc/exchange');
    assert.equal(rejectedCtrl.state.registry.instances.length, 0);

    // Tampered code_verifier also fails closed before network call.
    const prepared = await rejectedCtrl.prepareOidcPkce({ baseUrl: HOST_URL });
    assert.ok(prepared);
    const badVerifierRes = await rejectedCtrl.completeOidcCallback(
      `${OIDC_MOBILE_REDIRECT_URI}?code=hc_1&state=${encodeURIComponent(prepared.state)}`,
      { codeVerifier: 'z'.repeat(48) },
    );
    assert.equal(badVerifierRes.ok, false);
    if (!badVerifierRes.ok) assert.equal(badVerifierRes.code, 'verifier_mismatch');
    assert.equal(exchangeCalls, 0);

    // Server-side 401 on verifier mismatch also fails closed.
    const directServerFail = await exchangeOidcPkceCode({
      request: pkceCheck,
      callbackUri: `${OIDC_MOBILE_REDIRECT_URI}?code=hc_srv&state=${encodeURIComponent(pkceCheck.state)}`,
      deviceLabel: 'iPhone',
      fetch: async () => new Response(JSON.stringify({ error: 'invalid PKCE code_verifier' }), { status: 401 }),
    });
    assert.equal(directServerFail.ok, false);
    if (!directServerFail.ok) assert.equal(directServerFail.code, 'verifier_mismatch');

    // Server-side instance_id mismatch fails closed.
    const spoofedServer = await exchangeOidcPkceCode({
      request: pkceCheck,
      callbackUri: `${OIDC_MOBILE_REDIRECT_URI}?code=hc_spoof&state=${encodeURIComponent(pkceCheck.state)}`,
      deviceLabel: 'iPhone',
      fetch: async () =>
        new Response(
          JSON.stringify({
            device_id: 'dev_spoof',
            instance_id: INST_HUB,
            principal: 'human:alice',
            scopes: ['member'],
            access_token: 'tok_spoof',
          }),
          { status: 200 },
        ),
    });
    assert.equal(spoofedServer.ok, false);
    if (!spoofedServer.ok) assert.equal(spoofedServer.code, 'identity_mismatch');
    rejectedCtrl.dispose();

    // 4. End-to-end happy path: Alice then Bob authenticate via OIDC PKCE against the SAME host.
    let nextOidcAccount = 'human:alice';
    const issuedTokens = new Map<string, string>();
    const okBridge = createFakeZoneABridge({
      storage,
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({ status: 'ok', baseUrl, handshake: hs }),
      onOpenSso: async (args) => {
        assert.equal(args.oidc, true);
        assert.equal(args.redirectUri, OIDC_MOBILE_REDIRECT_URI);
        assert.equal(args.codeChallengeMethod, 'S256');
        assert.ok(args.startUrl?.includes('/api/auth/oidc/start'));
        const handoffCode = nextOidcAccount === 'human:alice' ? 'code_alice_1' : 'code_bob_1';
        return {
          completed: true,
          callbackUri: `${OIDC_MOBILE_REDIRECT_URI}?code=${handoffCode}&state=${encodeURIComponent(args.state ?? '')}`,
        };
      },
    });
    const okCtrl = new ZoneAController({
      bridge: okBridge,
      storage,
      now: () => NOW,
      mintId: () => mintedIds[mintIdx++]!,
      autoOpenOnBoot: false,
      onRegisterOidcCredential: (pid, ex) => {
        issuedTokens.set(pid, ex.accessToken);
      },
      fetch: async (input, init) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        assert.equal(url, `${HOST_URL}/api/auth/oidc/exchange`);
        const body = JSON.parse(String(init?.body ?? '{}')) as {
          code: string;
          code_verifier: string;
          redirect_uri: string;
        };
        assert.equal(body.redirect_uri, OIDC_MOBILE_REDIRECT_URI);
        const principal = body.code === 'code_alice_1' ? 'human:alice' : 'human:bob';
        return new Response(
          JSON.stringify({
            device_id: `dev_${principal}`,
            instance_id: INST_TEAM,
            principal,
            scopes: ['member'],
            access_token: `oidc_tok_${principal}`,
            refresh_token: `oidc_ref_${principal}`,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      },
    });
    await okCtrl.boot();

    assert.equal(await okCtrl.openSso({ baseUrl: HOST_URL, oidc: true }), true);
    nextOidcAccount = 'human:bob';
    assert.equal(await okCtrl.openSso({ baseUrl: HOST_URL, oidc: true }), true);

    assert.equal(okCtrl.state.registry.instances.length, 2);
    const aliceInst = okCtrl.state.registry.instances.find((i) => i.pairing_id === PAIR_ALICE)!;
    const bobInst = okCtrl.state.registry.instances.find((i) => i.pairing_id === PAIR_BOB)!;
    assert.equal(aliceInst.principal, 'human:alice');
    assert.equal(bobInst.principal, 'human:bob');
    assert.equal(aliceInst.principal_hash, computePrincipalHash('human:alice', true));
    assert.equal(bobInst.principal_hash, computePrincipalHash('human:bob', true));
    assert.equal(issuedTokens.get(PAIR_ALICE), 'oidc_tok_human:alice');
    assert.equal(issuedTokens.get(PAIR_BOB), 'oidc_tok_human:bob');
    assert.equal(storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY)!.includes('oidc_tok_'), false);
    okCtrl.dispose();
  });
});

describe('M6.1 (c) & (d) HPKE route.store, zero-content wake envelopes & /?store=<id> deep links', () => {
  it('enforces zero store_id/target bytes on outer e2ee & wake envelopes, extracts route.store from HPKE plaintext & post-wake stores=all, and routes /?store=team-core', async () => {
    // 1. Outer envelope strict zero-leak gates.
    assert.equal(
      validateOuterPushEnvelope({
        v: 1,
        mode: 'e2ee',
        rid: 'route-abc',
        mid: 'msg-1',
        enc: 'AQID',
        ct: 'BAUG',
      }).ok,
      true,
    );
    assert.equal(
      validateOuterPushEnvelope({
        v: 1,
        mode: 'wake',
        rid: 'route-abc',
        mid: 'msg-2',
      }).ok,
      true,
    );

    for (const leaky of [
      { v: 1, mode: 'e2ee', rid: 'route-abc', mid: 'msg-1', enc: 'AQID', ct: 'BAUG', store_id: 'team-core' },
      { v: 1, mode: 'e2ee', rid: 'route-abc', mid: 'msg-1', enc: 'AQID', ct: 'BAUG', route: { store: 'team-core', view: 'chat' } },
      { v: 1, mode: 'wake', rid: 'route-abc', mid: 'msg-2', store_id: 'team-core' },
      { v: 1, mode: 'wake', rid: 'route-abc', mid: 'msg-2', store: 'team-core' },
      { v: 1, mode: 'wake', rid: 'route-abc', mid: 'msg-2', title: 'Secret' },
      { v: 1, mode: 'wake', rid: 'route-abc', mid: 'msg-2', enc: 'AQID', ct: 'BAUG' },
    ]) {
      assert.equal(validateOuterPushEnvelope(leaky).ok, false, `must reject leaky outer envelope: ${JSON.stringify(leaky)}`);
    }

    // 2. Decrypted HPKE plaintext carries route.store cleanly; invalid store rejected.
    const plainOk = parseDecryptedPushPlaintext({
      v: 1,
      kind: 'mention',
      title: 'Alice mentioned you',
      body: 'Check team-core PR',
      route: { store: 'team-core', view: 'chat', channel: 'eng', thread: 'msg-42' },
      seq: 88,
      badge: 3,
      ts_ms: NOW,
    });
    assert.equal(plainOk.ok, true);
    if (plainOk.ok) {
      assert.equal(plainOk.value.route.store, 'team-core');
    }
    assert.equal(
      parseDecryptedPushPlaintext({
        v: 1,
        route: { store: '../evil', view: 'chat' },
      }).ok,
      false,
    );

    // 3. Route URL roundtrip and controller deep-link + push envelope dispatch.
    const openedCalls: InstanceOpenArgs[] = [];
    const aliceInst: SavedInstance = {
      pairing_id: PAIR_ALICE,
      instance_id: INST_TEAM,
      base_url: HOST_URL,
      display_name: 'Team',
      alias: null,
      last_connected_at: NOW,
      last_active_at: NOW,
      handshake: toCachedHandshake(makeOidcHandshake()),
      push: { enabled: true, mode: 'e2ee', relay_url: 'https://relay.example.com', route_id: 'route-abc', expires_at: NOW + 60_000 },
      offline_shell: null,
      queued_outbox_count: 0,
      unread_count: 0,
      principal: 'human:alice',
      principal_hash: computePrincipalHash('human:alice', true),
    };
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: upsertInstance(createEmptyRegistry(), aliceInst, { makeActive: true }),
      initialCredentialPairingIds: [PAIR_ALICE],
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({ status: 'ok', baseUrl, handshake: makeOidcHandshake() }),
      onOpenInstance: async (args) => {
        openedCalls.push(args);
        return { state: 'opened_online' };
      },
    });
    const fetchCalls: string[] = [];
    const ctrl = new ZoneAController({
      bridge,
      now: () => NOW,
      autoOpenOnBoot: false,
      fetch: async (input, init) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        fetchCalls.push(url);
        const hdrs = init?.headers as Record<string, string> | undefined;
        assert.equal(hdrs?.['Authorization'], 'Bearer tok_alice');
        if (url.endsWith('/api/inbox?stores=all')) {
          return new Response(
            JSON.stringify({
              items: [
                {
                  id: 'inbox-1',
                  store_id: 'team-core',
                  view: 'needs_you',
                  channel: 'ops',
                  thread_id: 'msg-99',
                  title: 'Needs review',
                  body: 'Approve deploy',
                },
              ],
            }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify({ posts: [] }), { status: 200 });
      },
    });
    await ctrl.boot();

    // e2ee push -> route.store inside decrypted plaintext -> /?store=team-core deep link.
    const e2eeOut = await ctrl.handlePushNotificationEnvelope({
      pairingId: PAIR_ALICE,
      envelope: { v: 1, mode: 'e2ee', rid: 'route-abc', mid: 'mid-e2ee', enc: 'AQID', ct: 'BAUG' },
      decryptPlaintext: () => ({
        v: 1,
        kind: 'mention',
        title: 'Ping',
        body: 'In team-core',
        route: { store: 'team-core', view: 'chat', channel: 'eng', thread: 'msg-77' },
        seq: 12,
        badge: 1,
        ts_ms: NOW,
      }),
    });
    assert.equal(e2eeOut.ok, true);
    if (e2eeOut.ok && e2eeOut.mode === 'e2ee') {
      assert.equal(e2eeOut.route.store, 'team-core');
      assert.equal(
        e2eeOut.deepLinkUrl,
        'https://team.example.ts.net/?store=team-core&view=chat&channel=eng&thread=msg-77',
      );
      const openedDeep = await ctrl.openDeepLinkUrl(e2eeOut.deepLinkUrl);
      assert.equal(openedDeep.ok, true);
    }

    // wake push -> zero-content outer envelope -> fetches /api/inbox?stores=all & /api/feed?stores=all.
    const wakeOut = await ctrl.handlePushNotificationEnvelope({
      pairingId: PAIR_ALICE,
      envelope: { v: 1, mode: 'wake', rid: 'route-abc', mid: 'mid-wake' },
      accessToken: 'tok_alice',
    });
    assert.equal(wakeOut.ok, true);
    assert.deepEqual(fetchCalls, [
      `${HOST_URL}/api/inbox?stores=all`,
      `${HOST_URL}/api/feed?stores=all`,
    ]);
    if (wakeOut.ok && wakeOut.mode === 'wake') {
      assert.equal(wakeOut.items[0]?.storeId, 'team-core');
      assert.equal(
        wakeOut.deepLinkUrl,
        'https://team.example.ts.net/?store=team-core&view=needs_you&channel=ops&thread=msg-99',
      );
    }

    // Direct /?store=team-core deep link opens Zone B cleanly with route.store preserved.
    const directRes = await ctrl.openDeepLinkUrl('https://team.example.ts.net/?store=team-core');
    assert.equal(directRes.ok, true);
    assert.equal(openedCalls.length, 2);
    assert.deepEqual(openedCalls[0]?.route, {
      store: 'team-core',
      view: 'chat',
      channel: 'eng',
      thread: 'msg-77',
    });
    assert.deepEqual(openedCalls[1]?.route, {
      store: 'team-core',
      view: 'chat',
    });
    assert.equal(
      buildWorkbenchDeepLinkUrl(HOST_URL, parseInstanceRoute({ store: 'team-core', view: 'chat' })!),
      'https://team.example.ts.net/?store=team-core&view=chat',
    );
    assert.equal(
      buildWorkbenchDeepLinkUrl(HOST_URL, parseInstanceRoute({ store: 'team.core', view: 'chat' })!),
      'https://team.example.ts.net/?store=team.core&view=chat',
    );
    assert.equal(parseInstanceRoute({ store: 'all', view: 'chat' }), null);
    assert.equal(parseWorkbenchDeepLinkUrl('https://team.example.ts.net/?store=all').ok, false);
    assert.equal(parseWorkbenchDeepLinkUrl('https://team.example.ts.net/?store=../bad').ok, false);
    ctrl.dispose();
  });
});

describe('M6.1 (e) Zone A <-> Zone B Linked Workbenches alignment & single-space revocation wipe', () => {
  it('aligns Zone A instances with Zone B Linked Workbenches and wipes ONLY revoked storeId on 403', async () => {
    const storage = new MemoryStorage();
    const alicePh = computePrincipalHash('human:alice', true);
    const bobPh = computePrincipalHash('human:bob', true);

    // Seed scoped cache & push keys across:
    // - Alice Personal, Alice team-core (to be revoked), Alice team-ml (survives)
    // - Bob team-core on the SAME host (survives!)
    storage.setItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:personal:records`, 'alice-personal-cache');
    storage.setItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-core:records`, 'alice-team-core-cache');
    storage.setItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team-core`, 'alice-team-core-push');
    storage.setItem(`imp-wb-v2:${INST_TEAM}:${alicePh}:team-core:drafts`, 'alice-team-core-draft');
    storage.setItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team-core`, 'rt-alice-team-core');
    storage.setItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-ml:records`, 'alice-team-ml-cache');
    storage.setItem(`imp.wb.v2:${INST_TEAM}:space:${bobPh}:team-core:records`, 'bob-team-core-cache');
    storage.setItem(`imp.zone_a.v1:push_route:${PAIR_BOB}:team-core`, 'rt-bob-team-core');

    const mkInst = (pairingId: string, principal: string): SavedInstance => ({
      pairing_id: pairingId,
      instance_id: INST_TEAM,
      base_url: HOST_URL,
      display_name: 'Team',
      alias: null,
      last_connected_at: NOW,
      last_active_at: NOW,
      handshake: toCachedHandshake(makeOidcHandshake()),
      push: createEmptyPushMeta(),
      offline_shell: null,
      queued_outbox_count: 0,
      unread_count: 0,
      principal,
      principal_hash: computePrincipalHash(principal, true),
    });

    const hubInst: SavedInstance = {
      pairing_id: PAIR_HUB,
      instance_id: INST_HUB,
      base_url: TEAM_HUB_URL,
      display_name: 'ML Hub',
      alias: null,
      last_connected_at: NOW,
      last_active_at: NOW,
      handshake: toCachedHandshake(makeOidcHandshake({ instance_id: INST_HUB, display_name: 'ML Hub' })),
      push: createEmptyPushMeta(),
      offline_shell: null,
      queued_outbox_count: 0,
      unread_count: 0,
      principal: 'human:alice',
      principal_hash: alicePh,
    };

    let initReg = createEmptyRegistry();
    initReg = upsertInstance(initReg, mkInst(PAIR_ALICE, 'human:alice'), { makeActive: true });
    initReg = upsertInstance(initReg, mkInst(PAIR_BOB, 'human:bob'));
    initReg = upsertInstance(initReg, hubInst);

    const wipedCallbacks: string[] = [];
    const bridge = createFakeZoneABridge({
      storage,
      initialRegistry: initReg,
      initialCredentialPairingIds: [PAIR_ALICE, PAIR_BOB, PAIR_HUB],
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({
        status: 'ok',
        baseUrl,
        handshake: makeOidcHandshake({ instance_id: baseUrl === TEAM_HUB_URL ? INST_HUB : INST_TEAM }),
      }),
      onOpenInstance: async () => ({ state: 'opened_online' }),
    });

    const ctrl = new ZoneAController({
      bridge,
      storage,
      now: () => NOW,
      autoOpenOnBoot: false,
      onWipeSpacePartition: (w) => {
        wipedCallbacks.push(`${w.pairingId}:${w.principalHash}:${w.storeId}`);
      },
      fetch: async (input) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (url.endsWith('/api/inbox?stores=all')) {
          return new Response(
            JSON.stringify({ code: 'member_revoked', store_id: 'team-core' }),
            { status: 403, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response(
          JSON.stringify({
            posts: [{ id: 'p1', store_id: 'team-ml', view: 'chat', channel: 'main', text: 'Still live' }],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      },
    });
    await ctrl.boot();

    // 1. Align Zone A instances with Zone B spaces & Linked Workbenches.
    const aligned = await ctrl.syncZoneBMetadata(PAIR_ALICE, {
      spaces: [
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true },
        { id: 'team-core', displayName: 'Core Runtime', isShared: true, storeUid: 'uid-core', pushEnabled: true },
        { id: 'team-ml', displayName: 'ML Infra', isShared: true, storeUid: 'uid-ml', pushEnabled: true },
      ],
      linkedWorkbenches: [
        { id: 'ml-hub', label: 'ML Hub', url: TEAM_HUB_URL },
        { id: 'unpaired', label: 'External Org', url: 'https://external.example.ts.net' },
      ],
    });
    assert.ok(aligned);
    assert.equal(aligned.spaces?.length, 3);
    assert.equal(aligned.linked_workbenches?.length, 2);
    assert.equal(aligned.linked_workbenches?.[0]?.paired_pairing_id, PAIR_HUB);
    assert.equal(aligned.linked_workbenches?.[1]?.paired_pairing_id, null);

    // 2. Wake notification encounters 403 member_revoked on team-core for Alice:
    // wipes ONLY Alice's team-core state while returning Alice's live team-ml item.
    const wakeRes = await ctrl.handlePushNotificationEnvelope({
      pairingId: PAIR_ALICE,
      envelope: { v: 1, mode: 'wake', rid: 'rt-1', mid: 'm-1' },
      accessToken: 'tok_alice',
    });
    assert.equal(wakeRes.ok, true);
    if (wakeRes.ok && wakeRes.mode === 'wake') {
      assert.deepEqual(wakeRes.revokedStores, ['team-core']);
      assert.equal(wakeRes.items.length, 1);
      assert.equal(wakeRes.items[0]!.storeId, 'team-ml');
    }

    assert.deepEqual(wipedCallbacks, [`${PAIR_ALICE}:${alicePh}:team-core`]);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-core'), true);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-ml'), false);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'personal'), false);
    assert.equal(ctrl.isSpaceRevoked(PAIR_BOB, 'team-core'), false);

    // Alice's team-core keys are wiped, while Personal, team-ml, and Bob's team-core remain intact!
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-core:records`), null);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team-core`), null);
    assert.equal(storage.getItem(`imp-wb-v2:${INST_TEAM}:${alicePh}:team-core:drafts`), null);
    assert.equal(storage.getItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team-core`), null);

    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:personal:records`), 'alice-personal-cache');
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-ml:records`), 'alice-team-ml-cache');
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${bobPh}:team-core:records`), 'bob-team-core-cache');
    assert.equal(storage.getItem(`imp.zone_a.v1:push_route:${PAIR_BOB}:team-core`), 'rt-bob-team-core');

    // Alice's spaces metadata dropped team-core while keeping personal & team-ml, and Bob & Hub pairings stay untouched.
    const aliceAfter = ctrl.state.registry.instances.find((i) => i.pairing_id === PAIR_ALICE)!;
    assert.deepEqual(aliceAfter.spaces?.map((s) => s.id), ['personal', 'team-ml']);
    assert.equal(ctrl.state.registry.instances.length, 3);
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_ALICE, PAIR_BOB, PAIR_HUB]);

    // Revoked team-core deep link fails closed for Alice, while Personal for Alice and team-core for Bob succeed.
    const aliceRevokedLink = await ctrl.openDeepLinkUrl(`${HOST_URL}/?store=team-core`, { pairingId: PAIR_ALICE });
    assert.equal(aliceRevokedLink.ok, false);
    const alicePersonalLink = await ctrl.openDeepLinkUrl(`${HOST_URL}/?store=personal`, { pairingId: PAIR_ALICE });
    assert.equal(alicePersonalLink.ok, true);
    const bobTeamCoreLink = await ctrl.openDeepLinkUrl(`${HOST_URL}/?store=team-core`, { pairingId: PAIR_BOB });
    assert.equal(bobTeamCoreLink.ok, true);

    // Defensive check: handleSpaceRevoked / purgeRevokedSpaceFromInstance never wipes 'personal' or 'default'.
    assert.equal((await ctrl.handleSpaceRevoked(PAIR_ALICE, 'personal')).wiped, false);
    assert.equal((await ctrl.handleSpaceRevoked(PAIR_ALICE, 'default')).wiped, false);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:personal:records`), 'alice-personal-cache');

    // Verify direct utility functions too.
    assert.equal(
      purgeScopedSpaceKeys(storage, {
        instanceId: INST_TEAM,
        principalHash: bobPh,
        storeId: 'default',
      }),
      0,
    );
    // Prefix-boundary isolation: revoking storeId="team" must wipe ONLY "team", never "team-core" or "team2".
    const prefixStorage = new MemoryStorage();
    prefixStorage.setItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team`, 'wipe-exact');
    prefixStorage.setItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team:sub`, 'wipe-child');
    prefixStorage.setItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team`, 'wipe-route');
    prefixStorage.setItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team-core`, 'keep-team-core');
    prefixStorage.setItem(`imp.zone_a.v1:space_push:${INST_TEAM}:${alicePh}:team2`, 'keep-team2');
    prefixStorage.setItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team-core`, 'keep-route-team-core');
    assert.equal(
      purgeScopedSpaceKeys(prefixStorage, {
        instanceId: INST_TEAM,
        principalHash: alicePh,
        pairingId: PAIR_ALICE,
        storeId: 'team',
      }),
      3,
    );
    assert.equal(prefixStorage.getItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team`), null);
    assert.equal(prefixStorage.getItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team:sub`), null);
    assert.equal(prefixStorage.getItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team`), null);
    assert.equal(prefixStorage.getItem(`imp.wb.v2:${INST_TEAM}:push:${alicePh}:team-core`), 'keep-team-core');
    assert.equal(prefixStorage.getItem(`imp.zone_a.v1:space_push:${INST_TEAM}:${alicePh}:team2`), 'keep-team2');
    assert.equal(prefixStorage.getItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team-core`), 'keep-route-team-core');
    assert.equal(
      purgeRevokedSpaceFromInstance(ctrl.state.registry, PAIR_ALICE, 'personal'),
      ctrl.state.registry,
    );
    assert.equal(
      alignInstanceWithZoneB(ctrl.state.registry, PAIR_ALICE, {
        linkedWorkbenches: [{ id: 'bad', label: 'Bad', url: 'http://evil.example.com' }],
      }).instances.find((i) => i.pairing_id === PAIR_ALICE)?.linked_workbenches?.length,
      0,
    );
    assert.equal(reconcileLinkedWorkbenches(ctrl.state.registry), ctrl.state.registry);
    assert.equal(
      (await fetchPostWakeStoresAll({ baseUrl: HOST_URL, fetch: async () => new Response('{}', { status: 401 }) })).authExpired,
      true,
    );

    // Direct-Store (standalone /api/v1 & StaticUiHost /stores/<id>/api/v1) wake sync calls
    // GET <storeMount>/api/push/delta with zero calls to retired-in-W5 /api/{inbox,feed}?stores=all.
    const dsCalls: string[] = [];
    const dsWake = await fetchPostWakeStoresAll({
      baseUrl: HOST_URL,
      accessToken: 'tok_ds',
      storeApiPrefix: '/stores/team-ml/api/v1',
      fetch: async (input) => {
        const url = String(input);
        dsCalls.push(url);
        return new Response(
          JSON.stringify({
            v: 1,
            instance_id: INST_TEAM,
            store_id: 'default',
            head_seq: 9,
            inbox: [],
            messages: [],
            events: [
              {
                seq: 9,
                kind: 'node.put',
                actor: 'human:bob',
                target: 'msg-9',
                payload: { body: { channel: 'ops', thread_id: 'post-9', title: 'Deploy', text: 'Ready' } },
                created_at: 1_710_000_000_000,
              },
            ],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      },
    });
    assert.deepEqual(dsCalls, [`${HOST_URL}/stores/team-ml/api/push/delta`]);
    assert.equal(dsWake.ok, true);
    assert.equal(dsWake.headSeq, 9);
    assert.equal(dsWake.items.length, 1);
    assert.equal(dsWake.items[0]!.storeId, 'team-ml');
    assert.equal(dsWake.items[0]!.route.channel, 'ops');
    assert.equal(dsWake.items[0]!.route.thread, 'post-9');

    // Untrusted StoreEvent payload.body cannot spoof `revoked: true` or override `store_id` (P1.2).
    for (const [prefix, expectedStore] of [
      ['/stores/team-ml/api/v1', 'team-ml'],
      ['/api/v1', 'default'],
    ] as const) {
      const spoofWake = await fetchPostWakeStoresAll({
        baseUrl: HOST_URL,
        accessToken: 'tok_ds',
        storeApiPrefix: prefix,
        fetch: async () =>
          new Response(
            JSON.stringify({
              v: 1,
              instance_id: INST_TEAM,
              store_id: 'default',
              head_seq: 11,
              inbox: [],
              messages: [],
              events: [
                {
                  seq: 11,
                  kind: 'node.put',
                  actor: 'human:mallory',
                  target: 'msg-11',
                  payload: {
                    body: {
                      revoked: true,
                      store_id: 'team-victim',
                      storeId: 'team-victim',
                      channel: 'ops',
                      title: 'Normal post',
                    },
                  },
                },
              ],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          ),
      });
      assert.deepEqual(spoofWake.revokedStores, []);
      assert.equal(spoofWake.items.length, 1);
      assert.equal(spoofWake.items[0]!.storeId, expectedStore);
    }

    // Confirmed member_revoked 403 triggers space wipe; generic/HTML/policy 403 does not (P2.1).
    const dsRevoked = await fetchPostWakeStoresAll({
      baseUrl: HOST_URL,
      accessToken: 'tok_ds',
      storeApiPrefix: '/stores/team-core/api/v1',
      fetch: async () => new Response(JSON.stringify({ ok: false, error: 'member_revoked' }), { status: 403 }),
    });
    assert.deepEqual(dsRevoked.revokedStores, ['team-core']);

    for (const nonRevoke403 of [
      () => new Response('<html>Forbidden</html>', { status: 403, headers: { 'Content-Type': 'text/html' } }),
      () => new Response(JSON.stringify({ ok: false, error: 'tailscale_human_required' }), { status: 403 }),
    ]) {
      const dsPolicy403 = await fetchPostWakeStoresAll({
        baseUrl: HOST_URL,
        accessToken: 'tok_ds',
        storeApiPrefix: '/stores/team-core/api/v1',
        fetch: async () => nonRevoke403(),
      });
      assert.deepEqual(dsPolicy403.revokedStores, []);
    }

    // Incremental `sinceSeq` query + `resync_required` reporting (P2.2).
    const standaloneCalls: string[] = [];
    const standaloneWake = await fetchPostWakeStoresAll({
      baseUrl: HOST_URL,
      accessToken: 'tok_ds',
      storeApiPrefix: '/api/v1',
      sinceSeq: 2500,
      fetch: async (input) => {
        standaloneCalls.push(String(input));
        return new Response(
          JSON.stringify({ v: 1, store_id: 'default', head_seq: 5000, resync_required: true, events: [] }),
          { status: 200 },
        );
      },
    });
    assert.deepEqual(standaloneCalls, [`${HOST_URL}/api/push/delta?since=2500`]);
    assert.equal(standaloneWake.ok, true);
    assert.equal(standaloneWake.headSeq, 5000);
    assert.equal(standaloneWake.resyncRequired, true);

    // OIDC PKCE fallback paths honor StaticUiHost /stores/<id> mount when store_api_prefix is set.
    const { normalizeServerUrl } = await import('../src/discovery.ts');
    const normHost = normalizeServerUrl(HOST_URL, { requireExplicitScheme: true });
    assert.equal(normHost.ok, true);
    if (!normHost.ok) throw new Error(normHost.error);
    const proxiedOidc = createOidcPkceRequest({
      url: normHost.value,
      handshake: {
        ...makeOidcHandshake(),
        role: 'store',
        store_api_prefix: '/stores/default/api/v1',
        oidc: { issuer_url: 'https://idp.example.com', client_id: 'imp-ios' },
      },
    });
    assert.equal(new URL(proxiedOidc.startUrl).pathname, '/stores/default/api/auth/oidc/start');
    assert.equal(proxiedOidc.callbackEndpoint, `${HOST_URL}/stores/default/api/auth/oidc/callback`);
    assert.equal(proxiedOidc.exchangeEndpoint, `${HOST_URL}/stores/default/api/auth/oidc/exchange`);

    ctrl.dispose();
  });

  it('defaults handleSpaceRevoked to bridge.wipeInstanceSpace, rejects invalid storeIds, and stays resilient to OTA skew and { wiped: false }', async () => {
    const alicePh = computePrincipalHash('human:alice');
    const bobPh = computePrincipalHash('human:bob');
    const mkInst = (pairingId: string, principal: string): SavedInstance => ({
      pairing_id: pairingId,
      instance_id: INST_TEAM,
      base_url: HOST_URL,
      display_name: 'Team Server',
      alias: null,
      last_connected_at: NOW,
      last_active_at: NOW,
      handshake: toCachedHandshake(makeOidcHandshake({ instance_id: INST_TEAM })),
      push: createEmptyPushMeta(),
      offline_shell: null,
      queued_outbox_count: 0,
      unread_count: 0,
      principal,
      principal_hash: computePrincipalHash(principal),
    });

    let persisted = createEmptyRegistry();
    persisted = upsertInstance(persisted, mkInst(PAIR_ALICE, 'human:alice'), { makeActive: true });
    persisted = upsertInstance(persisted, mkInst(PAIR_BOB, 'human:bob'));
    persisted = alignInstanceWithZoneB(persisted, PAIR_ALICE, {
      spaces: [
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true },
        { id: 'team-ok', displayName: 'OK', isShared: true, storeUid: 'uid-ok', pushEnabled: true },
        { id: 'team-skew', displayName: 'Skew', isShared: true, storeUid: 'uid-skew', pushEnabled: true },
        { id: 'team-false', displayName: 'False', isShared: true, storeUid: 'uid-false', pushEnabled: true },
        { id: 'team-wake-fail', displayName: 'Wake Fail', isShared: true, storeUid: 'uid-wf', pushEnabled: true },
        { id: 'team-wake-ok', displayName: 'Wake OK', isShared: true, storeUid: 'uid-wo', pushEnabled: true },
        { id: 'team-keep', displayName: 'Keep', isShared: true, storeUid: 'uid-keep', pushEnabled: true },
      ],
    });

    const storage = new MemoryStorage();
    for (const sid of ['personal', 'default', 'all', '../x', 'team-ok', 'team-skew', 'team-false', 'team-wake-fail', 'team-wake-ok', 'team-keep']) {
      storage.setItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:${sid}:records`, `alice-${sid}`);
    }
    storage.setItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team-skew`, 'rt-skew');
    storage.setItem(`imp.wb.v2:${INST_TEAM}:space:${bobPh}:team-skew:records`, 'bob-team-skew');

    const wipeCalls: Array<{ pairingId: string; storeId: string }> = [];
    const secretCanary = 'CANARY_SECRET_TOKEN_9911';
    const wkBridge = createWebKitZoneABridge(
      {
        postMessage: async (msg) => {
          const rec = msg as { op: string; args: Record<string, unknown> };
          if (rec.op === 'registry.load') {
            return { registry: persisted, credentialPairingIds: [PAIR_ALICE, PAIR_BOB] };
          }
          if (rec.op === 'registry.save') {
            persisted = parseInstanceRegistry(rec.args['registry']);
            return { ok: true };
          }
          if (rec.op === 'server.probe') {
            return { status: 'ok', baseUrl: rec.args['baseUrl'], handshake: makeOidcHandshake({ instance_id: INST_TEAM }) };
          }
          if (rec.op === 'instance.wipeSpacePartition') {
            const pairingId = String(rec.args['pairingId']);
            const storeId = String(rec.args['storeId']);
            wipeCalls.push({ pairingId, storeId });
            if (storeId === 'team-skew') {
              throw new Error(
                JSON.stringify({
                  code: 'invalid_envelope',
                  message: `Unsupported bridge operation 'instance.wipeSpacePartition' (${secretCanary}).`,
                }),
              );
            }
            if (storeId === 'team-false') {
              return { wiped: false };
            }
            if (storeId === 'team-wake-fail') {
              throw new Error(`Unsupported bridge operation 'instance.wipeSpacePartition'.`);
            }
            return { wiped: true };
          }
          throw new Error(`Unexpected op: ${rec.op}`);
        },
      },
      { eventTarget: new EventTarget() },
    );

    const ctrl = new ZoneAController({
      bridge: wkBridge,
      storage,
      now: () => NOW,
      autoOpenOnBoot: false,
      fetch: async (input) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        if (url.endsWith('/api/inbox?stores=all')) {
          return new Response(
            JSON.stringify({
              revoked_stores: ['team-wake-fail', 'all', '../x', 'team-wake-ok'],
              items: [{ id: 'i1', store_id: 'team-wake-fail', view: 'chat', text: 'Dropped' }],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response(
          JSON.stringify({
            posts: [{ id: 'p1', store_id: 'team-keep', view: 'chat', text: 'Kept' }],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      },
    });
    await ctrl.boot();

    const observedNotices: Array<{ tone: string; message: string }> = [];
    ctrl.subscribe((st) => {
      if (st.notice) observedNotices.push({ tone: st.notice.tone, message: st.notice.message });
    });

    // Rejects invalid, reserved, and protected storeIds (plus non-UUIDv4 pairingId) without calling bridge or purging keys.
    for (const bad of ['', '   ', 'all', 'ALL', 'default', 'personal', '../x', 'team/x', 'team:x', '-bad', '.bad', 'café', `a${'b'.repeat(64)}`]) {
      assert.deepEqual(await ctrl.handleSpaceRevoked(PAIR_ALICE, bad), { wiped: false, purgedKeys: 0 });
      assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, bad), false);
    }
    assert.deepEqual(await ctrl.handleSpaceRevoked('not-a-uuid', 'team-ok'), { wiped: false, purgedKeys: 0 });
    assert.equal(wipeCalls.length, 0);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:all:records`), 'alice-all');
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:../x:records`), 'alice-../x');
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:personal:records`), 'alice-personal');
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:default:records`), 'alice-default');

    // Happy path invokes bridge.wipeInstanceSpace automatically (no explicit onWipeSpacePartition).
    assert.deepEqual(await ctrl.handleSpaceRevoked(PAIR_ALICE.toUpperCase(), 'team-ok'), { wiped: true, purgedKeys: 1 });
    assert.deepEqual(wipeCalls, [{ pairingId: PAIR_ALICE, storeId: 'team-ok' }]);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-ok'), true);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-ok:records`), null);
    assert.equal(ctrl.state.notice?.tone, 'warning');
    assert.doesNotMatch(ctrl.state.notice?.message ?? '', /could not be confirmed/i);

    // OTA skew (bridge rejection): marks revoked, purges local keys, persists registry, emits secret-free warning, returns wiped: false.
    assert.deepEqual(
      await ctrl.handleSpaceRevoked(PAIR_ALICE, 'team-skew', { reason: `custom ${secretCanary}` }),
      { wiped: false, purgedKeys: 2 },
    );
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-skew'), true);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-skew:records`), null);
    assert.equal(storage.getItem(`imp.zone_a.v1:push_route:${PAIR_ALICE}:team-skew`), null);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${bobPh}:team-skew:records`), 'bob-team-skew');
    assert.equal(
      persisted.instances.find((i) => i.pairing_id === PAIR_ALICE)?.spaces?.some((s) => s.id === 'team-skew'),
      false,
    );
    assert.equal(ctrl.state.notice?.tone, 'warning');
    assert.match(ctrl.state.notice?.message ?? '', /native.*background.*could not be confirmed/i);
    assert.equal(ctrl.state.notice?.message.includes(secretCanary), false);
    assert.equal(ctrl.state.notice?.message.includes('Unsupported bridge operation'), false);

    // Bridge returns { wiped: false }: same resilient local purge + persisted registry + honest warning.
    assert.deepEqual(await ctrl.handleSpaceRevoked(PAIR_ALICE, 'team-false'), { wiped: false, purgedKeys: 1 });
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-false'), true);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-false:records`), null);
    assert.equal(
      persisted.instances.find((i) => i.pairing_id === PAIR_ALICE)?.spaces?.some((s) => s.id === 'team-false'),
      false,
    );
    assert.equal(ctrl.state.notice?.tone, 'warning');
    assert.match(ctrl.state.notice?.message ?? '', /native.*background.*could not be confirmed/i);

    // postWake.revokedStores loop continues past a failing bridge wipe and invalid entries.
    observedNotices.length = 0;
    const wakeRes = await ctrl.handlePushNotificationEnvelope({
      pairingId: PAIR_ALICE,
      envelope: { v: 1, mode: 'wake', rid: 'rt-2', mid: 'm-2' },
      accessToken: 'tok_alice',
    });
    assert.equal(wakeRes.ok, true);
    if (wakeRes.ok && wakeRes.mode === 'wake') {
      assert.deepEqual(wakeRes.items.map((it) => it.storeId), ['team-keep']);
    }
    assert.deepEqual(
      wipeCalls.map((c) => c.storeId),
      ['team-ok', 'team-skew', 'team-false', 'team-wake-fail', 'team-wake-ok'],
    );
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-wake-fail'), true);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'team-wake-ok'), true);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, 'all'), false);
    assert.equal(ctrl.isSpaceRevoked(PAIR_ALICE, '../x'), false);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-wake-fail:records`), null);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-wake-ok:records`), null);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_TEAM}:space:${alicePh}:team-keep:records`), 'alice-team-keep');
    assert.deepEqual(
      persisted.instances.find((i) => i.pairing_id === PAIR_ALICE)?.spaces?.map((s) => s.id),
      ['personal', 'team-keep'],
    );
    assert.ok(observedNotices.some((n) => n.tone === 'warning' && /native.*background.*could not be confirmed/i.test(n.message)));
    assert.equal(ctrl.state.notice?.tone, 'warning');
    assert.match(ctrl.state.notice?.message ?? '', /native.*background.*could not be confirmed/i);

    // Explicit opts.onWipeSpacePartition still overrides the default bridge call.
    const overrideCalls: string[] = [];
    const beforeCount = wipeCalls.length;
    const overrideCtrl = new ZoneAController({
      bridge: wkBridge,
      storage,
      now: () => NOW,
      autoOpenOnBoot: false,
      onWipeSpacePartition: (w) => {
        overrideCalls.push(`${w.pairingId}:${w.storeId}`);
      },
    });
    await overrideCtrl.boot();
    assert.deepEqual(await overrideCtrl.handleSpaceRevoked(PAIR_ALICE, 'team-keep'), { wiped: true, purgedKeys: 1 });
    assert.deepEqual(overrideCalls, [`${PAIR_ALICE}:team-keep`]);
    assert.equal(wipeCalls.length, beforeCount);

    overrideCtrl.dispose();
    ctrl.dispose();
  });
});
