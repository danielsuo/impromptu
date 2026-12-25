// Deterministic unit tests for the OSS Zone A mobile companion shell (M2.1 + M2.2).
// Covers URL normalization, discovery fallback, QR/Crockford code parsing, mandatory
// origin confirmation, impZoneA envelope/token guards, InstanceRegistry v1 persistence
// & missing-Tier-1 restore, spoofed instance_id fail-closed guard, [1, 1] protocol-skew
// matrix, loop-free offline fallback, atomic offline-safe Disconnect & Revoke,
// zero-storage Try Demo, sync_web.sh determinism (incl. shell.html), and token purity.

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash, generateKeyPairSync, sign as cryptoSign } from 'node:crypto';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const MOBILE_DIR = resolve(HERE, '..');
const REPO_ROOT = resolve(MOBILE_DIR, '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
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

const {
  APP_MAX_PROTO,
  APP_MIN_PROTO,
  DEVICE_PAIR_DISABLED_HINT,
  TAILSCALE_SERVE_HINT,
  evaluateProtocolCompatibility,
  isSafeExternalUrl,
  normalizeServerUrl,
  probeServerHttp,
  resolveTailscaleHint,
} = await import('../src/discovery.ts');

const {
  classifyPairHttpError,
  describePairError,
  formatShortCode,
  formatShortCodeInput,
  normalizeShortCode,
  parsePairingUri,
} = await import('../src/pairing.ts');

const {
  activeInstanceId,
  createEmptyPushMeta,
  createEmptyRegistry,
  effectiveDisplayName,
  findDuplicatePairing,
  isUuidV4,
  mintPairingId,
  parseInstanceRegistry,
  reconcileRegistryCredentials,
  setInstancePushMode,
  supportedPushModes,
  toCachedHandshake,
  upsertInstance,
} = await import('../src/registry.ts');

const {
  ZONE_A_EVENT_NAME,
  ZONE_A_MAX_DEPTH,
  ZONE_A_MAX_ENVELOPE_BYTES,
  ZONE_A_REGISTRY_STORAGE_KEY,
  ZoneABridgeError,
  createFallbackZoneABridge,
  createWebKitZoneABridge,
  createZoneAHostBridge,
  parseZoneANativeEvent,
  validateBridgeJson,
} = await import('../src/host_bridge.ts');

const { ZoneAController } = await import('../src/controller.ts');
const {
  UiBundleHotReloadController,
  canonicalUiBundleSigningPayload,
  compareSemver,
  isAllowedUiBundleManifestUrl,
  isAllowedUiBundlePath,
  parseSemver,
  sanitizePreservedNavigation,
  sha256Hex,
  validateUiBundleManifest,
  verifyUiBundleSignature,
} = await import('../src/ui_bundle.ts');

import type { DiscoveryHandshake } from '../src/discovery.ts';
import type { StorageLike, ZoneARequestEnvelope } from '../src/host_bridge.ts';
import type { InstanceRegistry, OfflineShellState, SavedInstance } from '../src/registry.ts';

const PAIR_A = '11111111-1111-4111-8111-111111111111';
const PAIR_B = '22222222-2222-4222-9222-222222222222';
const INST_A = 'inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2';
const INST_B = 'inst_0123456789abcdef0123456789abcdef';
const NOW = 1_797_950_000_000;

function makeHandshake(overrides: Partial<DiscoveryHandshake> = {}): DiscoveryHandshake {
  return {
    service: 'impromptu',
    instance_id: INST_A,
    display_name: 'Home Lab',
    protocol_version: 1,
    min_protocol_version: 1,
    ui_version: '7c3a91e4f0b28d11',
    asset_manifest_hash: '4e8b12c9a03f7715',
    schema_version: 1,
    min_client_schema: 1,
    base_path: '',
    auth_modes: ['device_pair', 'bearer_token', 'cookie'],
    capabilities: ['sse.cursor_vector', 'auth.device_tokens', 'auth.session_bridge', 'push.relay_e2ee_v1'],
    limits: { max_blob_bytes: 2_097_152, sse_max_gap: 2_000 },
    push: { enabled: true, modes: ['e2ee'], webpush_vapid_pubkey: null },
    oidc: null,
    ...overrides,
  };
}

function makeOfflineShell(overrides: Partial<OfflineShellState> = {}): OfflineShellState {
  return {
    warmed_ui_version: '7c3a91e4f0b28d11',
    asset_manifest_hash: '4e8b12c9a03f7715',
    schema_version: 1,
    warmed_at: NOW - 60_000,
    asset_count: 42,
    decoded_bytes: 512_000,
    needs_rewarm: false,
    ...overrides,
  };
}

function makeSavedInstance(overrides: Partial<SavedInstance> = {}): SavedInstance {
  return {
    pairing_id: PAIR_A,
    instance_id: INST_A,
    base_url: 'https://home.example.ts.net',
    display_name: 'Home Lab',
    alias: null,
    last_connected_at: NOW - 120_000,
    last_active_at: NOW - 60_000,
    handshake: toCachedHandshake(makeHandshake()),
    push: createEmptyPushMeta(),
    offline_shell: null,
    queued_outbox_count: 0,
    unread_count: 0,
    ...overrides,
  };
}

function makeRegistry(instances: SavedInstance[], activeId: string | null = null): InstanceRegistry {
  let reg = createEmptyRegistry();
  for (const inst of instances) {
    reg = upsertInstance(reg, inst, { makeActive: inst.pairing_id === activeId });
  }
  return reg;
}

class MemoryStorage implements StorageLike {
  readonly map = new Map<string, string>();
  writes = 0;
  removes = 0;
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
    this.writes += 1;
    this.map.set(key, value);
  }
  removeItem(key: string): void {
    this.removes += 1;
    this.map.delete(key);
  }
}

function jsonRes(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

describe('URL normalization & discovery fallback', () => {
  it('defaults to https://, strips trailing slashes, preserves subpath/port, and classifies hosts', () => {
    const ts = normalizeServerUrl('  Home.Example.ts.net/imp/// ');
    assert.equal(ts.ok, true);
    if (ts.ok) {
      assert.equal(ts.value.baseUrl, 'https://home.example.ts.net/imp');
      assert.equal(ts.value.origin, 'https://home.example.ts.net');
      assert.equal(ts.value.scheme, 'https');
      assert.equal(ts.value.port, 443);
      assert.equal(ts.value.basePath, '/imp');
      assert.equal(ts.value.tls, true);
      assert.equal(ts.value.hostKind, 'tailscale_dns');
      assert.equal(ts.value.isCleartextLan, false);
      assert.equal(ts.value.tailscaleHint, null);
    }

    const lan = normalizeServerUrl('http://192.168.1.42:7700/');
    assert.equal(lan.ok, true);
    if (lan.ok) {
      assert.equal(lan.value.baseUrl, 'http://192.168.1.42:7700');
      assert.equal(lan.value.port, 7700);
      assert.equal(lan.value.hostKind, 'lan');
      assert.equal(lan.value.isCleartextLan, true);
      assert.equal(resolveTailscaleHint(lan.value, false), null);
      assert.equal(resolveTailscaleHint(lan.value, true), TAILSCALE_SERVE_HINT);
    }

    // Cleartext LAN/loopback parity with ServerURL.swift and ui/src/auth.rs:
    // single-label LAN, *.localhost, and full 16-bit-hextet IPv6 ULA [fc00::1] are allowed;
    // [fc::1] (00fc::1, outside fc00::/7) is public and rejected over plain http://.
    const singleLabel = normalizeServerUrl('http://macbook:7700');
    assert.equal(singleLabel.ok, true);
    if (singleLabel.ok) {
      assert.equal(singleLabel.value.hostKind, 'lan');
      assert.equal(singleLabel.value.isCleartextLan, true);
    }
    const subLocalhost = normalizeServerUrl('http://app.localhost:7700');
    assert.equal(subLocalhost.ok, true);
    if (subLocalhost.ok) {
      assert.equal(subLocalhost.value.hostKind, 'loopback');
    }
    const ula = normalizeServerUrl('http://[fc00::1]:7700');
    assert.equal(ula.ok, true);
    if (ula.ok) {
      assert.equal(ula.value.hostKind, 'lan');
      assert.equal(ula.value.isCleartextLan, true);
    }
    const notUla = normalizeServerUrl('http://[fc::1]:7700');
    assert.equal(notUla.ok, false);
    const notUlaHttps = normalizeServerUrl('https://[fc::1]:7700');
    assert.equal(notUlaHttps.ok, true);
    if (notUlaHttps.ok) {
      assert.equal(notUlaHttps.value.hostKind, 'public');
    }

    const hostPort = normalizeServerUrl('nas.local:8443');
    assert.equal(hostPort.ok, true);
    if (hostPort.ok) {
      assert.equal(hostPort.value.baseUrl, 'https://nas.local:8443');
      assert.equal(hostPort.value.port, 8443);
    }

    const cgnatBare = normalizeServerUrl('100.64.12.5:7700');
    assert.equal(cgnatBare.ok, true);
    if (cgnatBare.ok) {
      assert.equal(cgnatBare.value.hostKind, 'tailscale_cgnat');
      assert.match(cgnatBare.value.tailscaleHint ?? '', /tailscale serve --bg 7700/);
    }

    const cgnatHttp = normalizeServerUrl('http://100.100.1.2:7700');
    assert.equal(cgnatHttp.ok, false);
    if (!cgnatHttp.ok) {
      assert.match(cgnatHttp.tailscaleHint ?? '', /tailscale serve --bg 7700/);
    }

    const outsideCgnat = normalizeServerUrl('https://100.128.0.1');
    assert.equal(outsideCgnat.ok, true);
    if (outsideCgnat.ok) assert.equal(outsideCgnat.value.hostKind, 'public');
  });

  it('rejects non-http(s), credentials, queries, fragments, traversal, and public cleartext http://', () => {
    for (const bad of [
      '',
      'javascript:alert(1)',
      'file:///etc/passwd',
      'ftp://example.com',
      'capacitor://localhost',
      '//example.com',
      'https://user:pass@example.com',
      'https://user@example.com',
      'https://@example.com',
      'https://example.com/?token=secret',
      'https://example.com/#frag',
      'https://example.com/a/../b',
      'https://example.com/a/%2e%2e/b',
      'https://example.com/a//b',
      'http://example.com',
      'http://node.tail.ts.net',
      'https://exa mple.com',
    ]) {
      const res = normalizeServerUrl(bad);
      assert.equal(res.ok, false, `expected rejection for ${bad}`);
    }
    assert.equal(isSafeExternalUrl('https://example.com/docs'), true);
    assert.equal(isSafeExternalUrl('http://127.0.0.1:7700'), true);
    assert.equal(isSafeExternalUrl('javascript:alert(1)'), false);
    assert.equal(isSafeExternalUrl('https://u:p@example.com'), false);
    assert.equal(isSafeExternalUrl('impromptu://pair?v=1'), false);
  });

  it('probes /.well-known/impromptu -> /api/hello -> /readyz and classifies SSO, legacy, bad service, and TLS', async () => {
    const calls: string[] = [];
    const okFallback = await probeServerHttp('https://home.example.ts.net/imp/', {
      fetch: (async (url: string) => {
        calls.push(url);
        if (url.endsWith('/.well-known/impromptu')) return new Response('nope', { status: 404 });
        return jsonRes(200, makeHandshake({ base_path: '/imp' }));
      }) as typeof fetch,
    });
    assert.deepEqual(calls, [
      'https://home.example.ts.net/imp/.well-known/impromptu',
      'https://home.example.ts.net/imp/api/hello',
    ]);
    assert.equal(okFallback.status, 'ok');
    if (okFallback.status === 'ok') assert.equal(okFallback.handshake.base_path, '/imp');

    const legacy = await probeServerHttp('https://old.example.com', {
      fetch: (async (url: string) =>
        url.endsWith('/readyz') ? jsonRes(200, { ok: true }) : new Response('', { status: 404 })) as typeof fetch,
    });
    assert.deepEqual(legacy, { status: 'legacy', baseUrl: 'https://old.example.com', httpStatus: 404 });

    const ssoRedirect = await probeServerHttp('https://sso.example.com', {
      fetch: (async () =>
        new Response(null, { status: 302, headers: { location: 'https://idp.example.com/login' } })) as typeof fetch,
    });
    assert.deepEqual(ssoRedirect, {
      status: 'sso_required',
      baseUrl: 'https://sso.example.com',
      httpStatus: 302,
      location: 'https://idp.example.com/login',
    });

    const ssoHtml = await probeServerHttp('https://sso.example.com', {
      fetch: (async () =>
        new Response('<!doctype html><html>Sign in</html>', {
          status: 200,
          headers: { 'content-type': 'text/html; charset=utf-8' },
        })) as typeof fetch,
    });
    assert.equal(ssoHtml.status, 'sso_required');

    const wrongService = await probeServerHttp('https://other.example.com', {
      fetch: (async () => jsonRes(200, { ...makeHandshake(), service: 'not-impromptu' })) as typeof fetch,
    });
    assert.equal(wrongService.status, 'unreachable');

    const tlsErr = await probeServerHttp('https://badcert.example.com', {
      fetch: (async () => {
        throw new TypeError('fetch failed', { cause: new Error('ERR_CERT_AUTHORITY_INVALID') });
      }) as typeof fetch,
    });
    assert.equal(tlsErr.status, 'unreachable');
    if (tlsErr.status === 'unreachable') assert.equal(tlsErr.tlsFailed, true);
  });
});

describe('QR URI, Crockford Base32 code & mandatory origin confirmation', () => {
  it('normalizes 8-char Crockford Base32 codes and maps typed pairing errors', () => {
    assert.equal(normalizeShortCode(' k7m4-p9q2 '), 'K7M4P9Q2');
    assert.equal(normalizeShortCode('oil0-1234'), '01101234');
    assert.equal(normalizeShortCode('k7m4 p9q2'), 'K7M4P9Q2');
    assert.equal(formatShortCode('k7m4p9q2'), 'K7M4-P9Q2');
    assert.equal(formatShortCodeInput('k7m4p9'), 'K7M4-P9');
    assert.equal(normalizeShortCode('K7M4-P9QU'), null);
    assert.equal(normalizeShortCode('K7M4-P9Q'), null);
    assert.equal(normalizeShortCode('K7M4-P9Q22'), null);

    assert.equal(classifyPairHttpError(401, { error: 'pairing code expired' }), 'code_expired');
    assert.equal(
      classifyPairHttpError(401, { error: 'pairing code burned after too many failed attempts' }),
      'code_burned',
    );
    assert.equal(classifyPairHttpError(401, { error: 'pairing code already used' }), 'code_burned');
    assert.equal(classifyPairHttpError(401, { error: 'invalid or expired pairing code' }), 'code_invalid');
    assert.equal(classifyPairHttpError(429, { error: 'slow down' }), 'rate_limited');
    assert.match(describePairError('code_expired'), /expired/i);
    assert.match(describePairError('code_burned'), /burned/i);
    assert.match(describePairError('rate_limited'), /too many/i);
  });

  it('validates impromptu://pair URIs strictly', () => {
    const secret = 'AbCdEfGhIjKlMnOpQrStUv';
    const good = parsePairingUri(
      `impromptu://pair?v=1&url=${encodeURIComponent('http://192.168.1.9:7700/imp/')}&code=${secret}&iid=${INST_A}`,
    );
    assert.equal(good.ok, true);
    if (good.ok) {
      assert.equal(good.value.url.baseUrl, 'http://192.168.1.9:7700/imp');
      assert.equal(good.value.url.isCleartextLan, true);
      assert.equal(good.value.code, secret);
      assert.equal(good.value.codeKind, 'qr_secret');
      assert.equal(good.value.expectedInstanceId, INST_A);
    }

    const short = parsePairingUri(
      `impromptu://pair?v=1&url=${encodeURIComponent('https://home.example.ts.net')}&code=k7m4p9q2`,
    );
    assert.equal(short.ok, true);
    if (short.ok) {
      assert.equal(short.value.code, 'K7M4-P9Q2');
      assert.equal(short.value.codeKind, 'short_code');
    }

    for (const bad of [
      `https://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&code=${secret}`,
      `impromptu://pair?v=2&url=${encodeURIComponent('https://a.example.com')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('javascript:alert(1)')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('a.example.com')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://user:pass@a.example.com')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('http://public.example.com')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&url=${encodeURIComponent('https://b.example.com')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&code=bad`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&code=${secret}&iid=../bad`,
    ]) {
      assert.equal(parsePairingUri(bad).ok, false, `expected rejection for ${bad}`);
    }
  });

  it('gates pair.exchange behind explicit exact-origin confirmation and never stores raw tokens', async () => {
    const storage = new MemoryStorage();
    let exchanges = 0;
    const bridge = createFallbackZoneABridge({
      storage,
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({
        status: 'ok',
        baseUrl,
        handshake: makeHandshake({ base_path: '/imp' }),
      }),
      fetch: (async (url: string) => {
        assert.equal(url, 'http://192.168.1.9:7700/imp/api/auth/pair/exchange');
        exchanges += 1;
        return jsonRes(200, {
          device_id: 'dev_1',
          instance_id: INST_A,
          principal: 'human:owner',
          scopes: ['owner'],
          access_token: 'secret_access_must_not_leak',
          refresh_token: 'secret_refresh_must_not_leak',
        });
      }) as typeof fetch,
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();

    await assert.rejects(
      () => ctrl.confirmPairing('http://192.168.1.9:7700/imp'),
      /Explicit origin confirmation/,
    );
    assert.equal(exchanges, 0);

    const ready = await ctrl.handlePairingUri(
      `impromptu://pair?v=1&url=${encodeURIComponent('http://192.168.1.9:7700/imp')}&code=k7m4-p9q2&iid=${INST_A}`,
    );
    assert.equal(ready, true);
    assert.equal(exchanges, 0, 'QR URI must never auto-exchange before user confirmation');
    assert.equal(ctrl.state.view, 'confirm_origin');
    const c = ctrl.state.pendingConfirmation!;
    assert.equal(c.scheme, 'http');
    assert.equal(c.host, '192.168.1.9');
    assert.equal(c.port, 7700);
    assert.equal(c.basePath, '/imp');
    assert.equal(c.tls, false);
    assert.equal(c.isCleartextLan, true);

    await assert.rejects(() => ctrl.confirmPairing('https://evil.example.com'), /Explicit origin confirmation/);
    assert.equal(exchanges, 0);

    const saved = await ctrl.confirmPairing('http://192.168.1.9:7700/imp');
    assert.ok(saved);
    assert.equal(exchanges, 1);
    assert.equal(isUuidV4(saved.pairing_id), true);
    const serialized = storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY) ?? '';
    assert.equal(serialized.includes('secret_access_must_not_leak'), false);
    assert.equal(serialized.includes('secret_refresh_must_not_leak'), false);
    assert.equal(serialized.includes('access_token'), false);
    assert.equal(serialized.includes('refresh_token'), false);
    ctrl.dispose();
  });

  it('surfaces typed code_expired, code_burned, and rate_limited errors from pair.exchange', async () => {
    for (const code of ['code_expired', 'code_burned', 'rate_limited'] as const) {
      const bridge = createFallbackZoneABridge({
        storage: new MemoryStorage(),
        eventTarget: new EventTarget(),
        onProbe: async ({ baseUrl }) => ({ status: 'ok', baseUrl, handshake: makeHandshake() }),
        onExchange: async () => {
          throw new ZoneABridgeError(code, describePairError(code));
        },
      });
      const ctrl = new ZoneAController({ bridge, now: () => NOW });
      await ctrl.boot();
      ctrl.setUrlInput('https://home.example.ts.net');
      ctrl.setCodeInput('k7m4p9q2');
      assert.equal(await ctrl.prepareCodePairing(), true);
      assert.equal(await ctrl.confirmPairing('https://home.example.ts.net'), null);
      assert.equal(ctrl.state.onboarding.pairErrorCode, code);
      assert.equal(ctrl.state.onboarding.pairErrorMessage, describePairError(code));
      assert.equal(ctrl.state.registry.instances.length, 0);
      ctrl.dispose();
    }
  });

  it('blocks pairing confirmation when auth_modes omits device_pair and avoids stale imp pair copy', async () => {
    let exchangeCalls = 0;
    const bridge = createFallbackZoneABridge({
      storage: new MemoryStorage(),
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => ({
        status: 'ok',
        baseUrl,
        handshake: makeHandshake({ auth_modes: ['bearer_token', 'cookie'] }),
      }),
      onExchange: async () => {
        exchangeCalls++;
        throw new Error('must not exchange when device_pair is disabled');
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();
    ctrl.setUrlInput('http://macbook:7700');
    ctrl.setCodeInput('k7m4p9q2');
    assert.equal(await ctrl.prepareCodePairing(), false);
    assert.equal(ctrl.state.pendingConfirmation, null);
    assert.notEqual(ctrl.state.view, 'confirm_origin');
    assert.equal(ctrl.state.onboarding.pairErrorCode, null);
    assert.equal(ctrl.state.onboarding.pairErrorMessage, DEVICE_PAIR_DISABLED_HINT);
    assert.equal(exchangeCalls, 0);
    await assert.rejects(() => ctrl.confirmPairing('http://macbook:7700'), /Explicit origin confirmation/);
    ctrl.dispose();

    // Ensure Zone A hints reference Settings → Paired Devices / imp setup tailscale,
    // never the nonexistent `imp pair` CLI command.
    assert.match(TAILSCALE_SERVE_HINT, /imp setup tailscale/);
    assert.match(TAILSCALE_SERVE_HINT, /Settings → Paired Devices/);
    assert.match(describePairError('code_expired'), /Settings → Paired Devices/);
    assert.match(describePairError('code_burned'), /Settings → Paired Devices/);
    for (const file of readdirSync(join(MOBILE_DIR, 'src'))) {
      if (!file.endsWith('.ts')) continue;
      const src = readFileSync(join(MOBILE_DIR, 'src', file), 'utf8');
      assert.equal(/\bimp pair\b/.test(src), false, `stale 'imp pair' reference in mobile/src/${file}`);
    }
    const appSrc = readFileSync(join(MOBILE_DIR, 'src', 'app.ts'), 'utf8');
    assert.ok(appSrc.includes('device-pair-disabled-warning'));
  });
});

describe('impZoneA JSON bridge contract', () => {
  it('enforces frozen bridge, <= 64 KiB, depth <= 16, forbidden keys, http(s) openExternal, and no token leaks', async () => {
    // Depth exactly 16 passes; 17 fails.
    const nest = (d: number): unknown => (d === 0 ? 'leaf' : { a: nest(d - 1) });
    assert.doesNotThrow(() => validateBridgeJson(nest(ZONE_A_MAX_DEPTH)));
    assert.throws(() => validateBridgeJson(nest(ZONE_A_MAX_DEPTH + 1)), /depth exceeds 16/);

    // Size > 64 KiB fails.
    assert.throws(
      () => validateBridgeJson({ pad: 'x'.repeat(ZONE_A_MAX_ENVELOPE_BYTES) }),
      /exceeds 65536 bytes/,
    );

    // Forbidden prototype-pollution keys fail.
    for (const key of ['__proto__', 'constructor', 'prototype']) {
      const evil = JSON.parse(`{"${key}":{"polluted":true}}`) as unknown;
      assert.throws(() => validateBridgeJson(evil), new RegExp(`forbidden key "${key}"`));
    }

    const sent: ZoneARequestEnvelope[] = [];
    const target = new EventTarget();
    const wk = createWebKitZoneABridge(
      {
        postMessage(msg) {
          const env = msg as ZoneARequestEnvelope;
          sent.push(env);
          if (env.op === 'pair.exchange') {
            return Promise.resolve({
              pairingId: PAIR_A,
              deviceId: 'dev_1',
              instanceId: INST_A,
              principal: 'human:owner',
              scopes: ['owner'],
              access_token: 'leaked',
            });
          }
          if (env.op === 'pair.scanQr') return Promise.resolve({ uri: null });
          if (env.op === 'system.openExternal') return Promise.resolve({ opened: true });
          return Promise.reject(new Error('{"code":"code_burned"}'));
        },
      },
      { eventTarget: target },
    );
    assert.equal(Object.isFrozen(wk), true);
    assert.equal(wk.kind, 'webkit');
    assert.deepEqual(await wk.scanQr(), { uri: null });
    assert.deepEqual(sent[0], { v: 1, id: 'za-1', op: 'pair.scanQr', args: {} });

    await assert.rejects(
      () => wk.openExternal('javascript:alert(1)'),
      (e: unknown) => e instanceof ZoneABridgeError && e.code === 'invalid_url',
    );
    await assert.rejects(
      () =>
        wk.exchangePair({
          pairingId: PAIR_A,
          baseUrl: 'https://home.example.ts.net',
          expectedInstanceId: INST_A,
          code: 'K7M4-P9Q2',
          deviceLabel: 'Phone',
        }),
      (e: unknown) => e instanceof ZoneABridgeError && e.code === 'token_leak_rejected',
    );

    const events: string[] = [];
    const unsub = wk.onEvent((ev) => events.push(ev.type));
    target.dispatchEvent(new CustomEvent(ZONE_A_EVENT_NAME, { detail: { type: 'pair_uri', uri: 'impromptu://pair?v=1' } }));
    target.dispatchEvent(
      new CustomEvent(ZONE_A_EVENT_NAME, { detail: JSON.parse('{"type":"pair_uri","uri":"x","__proto__":{}}') }),
    );
    unsub();
    assert.deepEqual(events, ['pair_uri']);
    assert.equal(
      parseZoneANativeEvent({ type: 'deep_link', instanceId: INST_A, route: { view: 'chat', channel: 'main' } })?.type,
      'deep_link',
    );
    assert.equal(createZoneAHostBridge({ handler: null, fallback: { storage: null } }).kind, 'fallback');
  });
});

describe('InstanceRegistry v1, missing-Tier-1 restore & spoofed instance_id', () => {
  it('persists registry, rejects Tier 1 keys, and clears offline_shell + queued_outbox_count on missing Tier 1', async () => {
    const instA = makeSavedInstance({
      pairing_id: PAIR_A,
      offline_shell: makeOfflineShell(),
      queued_outbox_count: 5,
      unread_count: 3,
      alias: 'My Lab',
    });
    const instB = makeSavedInstance({
      pairing_id: PAIR_B,
      instance_id: INST_B,
      base_url: 'https://work.example.ts.net',
      offline_shell: makeOfflineShell(),
      queued_outbox_count: 2,
    });
    const reg = makeRegistry([instA, instB], PAIR_A);
    assert.equal(activeInstanceId(reg), INST_A);
    assert.equal(effectiveDisplayName(instA), 'My Lab');
    assert.deepEqual(supportedPushModes(instA), ['e2ee']);
    assert.equal(setInstancePushMode(reg, PAIR_A, 'e2ee').instances[0]!.push.mode, 'e2ee');
    assert.throws(() => setInstancePushMode(reg, PAIR_A, 'wake'), /not supported/);
    assert.throws(() => parseInstanceRegistry({ ...reg, refresh_token: 'nope' }), /Tier 1 secret/);
    assert.equal(isUuidV4(mintPairingId(new Set([PAIR_A]))), true);

    const rec = reconcileRegistryCredentials(reg, [PAIR_B]);
    assert.equal(rec.changed, true);
    assert.deepEqual(rec.missingCredentialIds, [PAIR_A]);
    assert.equal(rec.registry.instances[0]!.offline_shell, null);
    assert.equal(rec.registry.instances[0]!.queued_outbox_count, 0);
    assert.ok(rec.registry.instances[1]!.offline_shell);
    assert.equal(rec.registry.instances[1]!.queued_outbox_count, 2);

    const storage = new MemoryStorage();
    storage.setItem(ZONE_A_REGISTRY_STORAGE_KEY, JSON.stringify(reg));
    let openCalls = 0;
    const bridge = createFallbackZoneABridge({
      storage,
      initialCredentialPairingIds: [PAIR_B],
      eventTarget: new EventTarget(),
      onOpenInstance: async () => {
        openCalls += 1;
        return { state: 'opened_online' };
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();
    assert.equal(openCalls, 0, 'missing Tier 1 credential must never boot InstanceView');
    assert.equal(ctrl.state.statuses[PAIR_A], 'Re-pair required');
    assert.equal(ctrl.state.view, 'status');
    assert.equal(ctrl.state.statusCard?.badge, 'Re-pair required');
    const persisted = parseInstanceRegistry(JSON.parse(storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY)!));
    assert.equal(persisted.instances[0]!.offline_shell, null);
    assert.equal(persisted.instances[0]!.queued_outbox_count, 0);
    ctrl.dispose();
  });

  it('isolates Server B spoofing Server A instance_id and fails closed on identity change', async () => {
    const instA = makeSavedInstance({
      pairing_id: PAIR_A,
      instance_id: INST_A,
      base_url: 'https://server-a.example.com',
      offline_shell: makeOfflineShell(),
    });
    let serverAInstanceId = INST_A;
    let serverAOffline = false;
    const openCalls: string[] = [];
    const bridge = createFallbackZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: makeRegistry([instA], PAIR_A),
      initialCredentialPairingIds: [PAIR_A],
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => {
        if (baseUrl === 'https://server-a.example.com') {
          if (serverAOffline) return { status: 'unreachable', baseUrl, error: 'offline' };
          return { status: 'ok', baseUrl, handshake: makeHandshake({ instance_id: serverAInstanceId }) };
        }
        // Server B spoofs Server A's instance_id.
        return { status: 'ok', baseUrl, handshake: makeHandshake({ instance_id: INST_A, display_name: 'Spoof B' }) };
      },
      onExchange: async (args) => ({
        pairingId: args.pairingId,
        deviceId: 'dev_b',
        instanceId: args.expectedInstanceId,
        principal: 'human:owner',
        scopes: ['owner'],
      }),
      onOpenInstance: async (args) => {
        openCalls.push(`${args.pairingId}:${args.mode}`);
        return { state: 'opened_online' };
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    await ctrl.boot();

    assert.equal(findDuplicatePairing(ctrl.state.registry, 'https://server-b.example.com', INST_A), null);
    ctrl.showAddServer();
    ctrl.setUrlInput('https://server-b.example.com');
    ctrl.setCodeInput('K7M4-P9Q2');
    assert.equal(await ctrl.prepareCodePairing(), true);
    const savedB = await ctrl.confirmPairing('https://server-b.example.com');
    assert.ok(savedB);
    assert.notEqual(savedB.pairing_id, PAIR_A);
    assert.equal(isUuidV4(savedB.pairing_id), true);
    assert.equal(ctrl.state.registry.instances.length, 2);
    assert.equal(ctrl.state.registry.instances[0]!.base_url, 'https://server-a.example.com');

    // Ambiguous deep link matching both A and B stays in switcher without auto-opening.
    openCalls.length = 0;
    await ctrl.handleNativeEvent({ type: 'deep_link', instanceId: INST_A, route: { view: 'chat' } });
    assert.equal(openCalls.length, 0);
    assert.equal(ctrl.state.view, 'switcher');

    // Server A changes instance_id -> fail closed, block instance.open (even if later offline).
    serverAInstanceId = INST_B;
    await ctrl.openInstance(PAIR_A);
    assert.equal(openCalls.length, 0);
    assert.equal(ctrl.state.statuses[PAIR_A], 'Identity changed');
    assert.equal(ctrl.state.statusCard?.badge, 'Identity changed');
    assert.equal(ctrl.state.statusCard?.observedInstanceId, INST_B);

    serverAOffline = true;
    await ctrl.refreshStatuses();
    assert.equal(ctrl.state.statuses[PAIR_A], 'Identity changed');
    await ctrl.openInstance(PAIR_A);
    assert.equal(openCalls.length, 0);
    ctrl.dispose();
  });
});

describe('Protocol-skew matrix ([1, 1]) & loop-free offline fallback', () => {
  it('evaluates the full protocol-skew matrix and blocks incompatible instance.open', async () => {
    assert.equal(APP_MIN_PROTO, 1);
    assert.equal(APP_MAX_PROTO, 1);
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 1, min_protocol_version: 1 }).status, 'compatible');
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 2, min_protocol_version: 1 }).status, 'compatible');
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 0, min_protocol_version: 0 }).status, 'server_too_old');
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 2, min_protocol_version: 2 }).status, 'server_too_new');
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 1, min_protocol_version: 2 }).status, 'invalid_range');

    for (const [proto, minProto] of [
      [0, 0],
      [2, 2],
      [1, 2],
    ] as const) {
      let openCalls = 0;
      const bridge = createFallbackZoneABridge({
        storage: new MemoryStorage(),
        initialRegistry: makeRegistry([makeSavedInstance()], PAIR_A),
        initialCredentialPairingIds: [PAIR_A],
        eventTarget: new EventTarget(),
        onProbe: async ({ baseUrl }) => ({
          status: 'ok',
          baseUrl,
          handshake: makeHandshake({ protocol_version: proto, min_protocol_version: minProto }),
        }),
        onOpenInstance: async () => {
          openCalls += 1;
          return { state: 'opened_online' };
        },
      });
      const ctrl = new ZoneAController({ bridge, now: () => NOW });
      await ctrl.boot();
      assert.equal(openCalls, 0);
      assert.equal(ctrl.state.statuses[PAIR_A], 'Update needed');
      assert.equal(ctrl.state.statusCard?.badge, 'Update needed');
      ctrl.dispose();
    }
  });

  it('attempts offline open once and stays on Zone A offline card with zero loops on fallback/instance_fallback', async () => {
    let online = false;
    let tlsFailed = false;
    const openModes: string[] = [];
    const target = new EventTarget();
    const initial = makeRegistry(
      [makeSavedInstance({ offline_shell: makeOfflineShell(), queued_outbox_count: 4, unread_count: 7 })],
      PAIR_A,
    );
    const bridge = createFallbackZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A],
      eventTarget: target,
      onProbe: async ({ baseUrl }) =>
        online
          ? { status: 'ok', baseUrl, handshake: makeHandshake() }
          : { status: 'unreachable', baseUrl, error: 'DNS lookup failed', ...(tlsFailed ? { tlsFailed: true } : {}) },
      onOpenInstance: async (args) => {
        openModes.push(args.mode ?? 'auto');
        if (args.mode === 'offline') {
          return { state: 'fallback', reason: 'Cached shell evicted by WebKit.' };
        }
        return { state: 'opened_online' };
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    await ctrl.boot();

    // TLS failure must never boot cached offline shell.
    tlsFailed = true;
    await ctrl.openInstance(PAIR_A);
    assert.deepEqual(openModes, []);
    assert.equal(ctrl.state.statusCard?.kind, 'tls_failed');

    // Transport failure attempts offline open exactly once, then latches and preserves queued count.
    tlsFailed = false;
    await ctrl.openInstance(PAIR_A);
    assert.deepEqual(openModes, ['offline']);
    assert.equal(ctrl.state.view, 'status');
    assert.equal(ctrl.state.statusCard?.kind, 'offline');
    assert.equal(ctrl.state.statusCard?.queuedOutboxCount, 4);
    assert.equal(ctrl.state.statusCard?.canRetry, true);
    assert.equal(ctrl.state.registry.instances[0]!.offline_shell, null);
    assert.equal(ctrl.state.registry.instances[0]!.queued_outbox_count, 4);

    // Retry while still offline (even if registry still carried offline_shell) never loops.
    await ctrl.handleNativeEvent({
      type: 'instance_fallback',
      pairingId: PAIR_A,
      reason: 'Watchdog expired',
      registry: initial,
    });
    assert.deepEqual(openModes, ['offline']);
    assert.equal(ctrl.state.statusCard?.queuedOutboxCount, 4);
    await ctrl.retryStatusCard();
    await ctrl.retryStatusCard();
    assert.deepEqual(openModes, ['offline']);

    // Reconnecting online clears the latch and unread_count.
    online = true;
    await ctrl.retryStatusCard();
    assert.deepEqual(openModes, ['offline', 'online']);
    assert.equal(ctrl.state.statuses[PAIR_A], 'Connected');
    assert.deepEqual(ctrl.state.offlineBootFailedIds, []);
    assert.equal(ctrl.state.registry.instances[0]!.unread_count, 0);
    ctrl.dispose();
  });
});

describe('Atomic offline-safe Disconnect & Revoke and ephemeral Try Demo', () => {
  it('wipes local Tier 1/2/3 state even when server revoke fails offline, leaving sibling intact', async () => {
    const storage = new MemoryStorage();
    storage.setItem(`imp.wb.v2:${INST_A}:session`, '{"u":"a"}');
    storage.setItem(`imp-ui-v2:lock:${INST_A}:outbox`, '1');
    storage.setItem(`imp:theme:${INST_A}`, 'dark');
    storage.setItem(`imp.wb.v2:${INST_B}:session`, '{"u":"b"}');
    const wiped: string[] = [];
    const bridge = createFallbackZoneABridge({
      storage,
      initialRegistry: makeRegistry(
        [
          makeSavedInstance({ pairing_id: PAIR_A, instance_id: INST_A, offline_shell: makeOfflineShell(), queued_outbox_count: 3 }),
          makeSavedInstance({ pairing_id: PAIR_B, instance_id: INST_B, base_url: 'https://work.example.ts.net' }),
        ],
        PAIR_A,
      ),
      initialCredentialPairingIds: [PAIR_A, PAIR_B],
      eventTarget: new EventTarget(),
      onRevoke: async () => {
        throw new Error('Network offline');
      },
      onWipePartition: ({ pairingId }) => {
        wiped.push(pairingId);
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    await ctrl.boot();
    const res = await ctrl.disconnectInstance(PAIR_A);
    assert.equal(res.serverRevoked, false);
    assert.deepEqual(wiped, [PAIR_A]);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_A}:session`), null);
    assert.equal(storage.getItem(`imp-ui-v2:lock:${INST_A}:outbox`), null);
    assert.equal(storage.getItem(`imp:theme:${INST_A}`), null);
    assert.equal(storage.getItem(`imp.wb.v2:${INST_B}:session`), '{"u":"b"}');
    assert.equal(ctrl.state.registry.active_pairing_id, null);
    assert.deepEqual(ctrl.state.registry.instances.map((i) => i.pairing_id), [PAIR_B]);
    const reloaded = await bridge.loadRegistry();
    assert.deepEqual(reloaded.credentialPairingIds, [PAIR_B]);
    ctrl.dispose();
  });

  it('hands Try Demo off to native embedded Impromptu UI + demo.sqlite with zero Tier 1/2/3 mutations and zero bespoke demo.ts', async () => {
    assert.equal(existsSync(resolve(MOBILE_DIR, 'src/demo.ts')), false, 'legacy bespoke demo.ts must stay deleted');
    const storage = new MemoryStorage();
    const seenOps: string[] = [];
    const target = new EventTarget();
    const bridge = createWebKitZoneABridge(
      {
        postMessage(msg) {
          const env = msg as ZoneARequestEnvelope;
          seenOps.push(env.op);
          if (env.op === 'registry.load') {
            return Promise.resolve({ registry: createEmptyRegistry(), credentialPairingIds: [] });
          }
          if (env.op === 'demo.open') {
            return Promise.resolve({
              state: 'opened',
              uiVersion: '10e7f7bc8a09d4db',
              storeAction: 'copied_initial',
            });
          }
          if (env.op === 'demo.reset') {
            return Promise.resolve({
              state: 'opened',
              uiVersion: '10e7f7bc8a09d4db',
              storeAction: 'reset_from_bundle',
            });
          }
          if (env.op === 'demo.exit') {
            return Promise.resolve({ ok: true });
          }
          throw new Error(`Unexpected bridge call during demo: ${env.op}`);
        },
      },
      { eventTarget: target },
    );
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();

    const opened = await ctrl.enterDemo();
    assert.equal(opened?.state, 'opened');
    assert.equal(ctrl.state.demoSession.active, true);
    assert.equal(ctrl.state.demoSession.uiVersion, '10e7f7bc8a09d4db');
    assert.equal(ctrl.state.demoSession.storeAction, 'copied_initial');

    const reset = await ctrl.resetDemo();
    assert.equal(reset?.storeAction, 'reset_from_bundle');
    assert.equal(ctrl.state.demoSession.storeAction, 'reset_from_bundle');

    // Native left-edge swipe / escape hatch emits `demo_exited` cleanly.
    const exitEv = parseZoneANativeEvent({ type: 'demo_exited' });
    assert.deepEqual(exitEv, { type: 'demo_exited' });
    await ctrl.handleNativeEvent(exitEv!);
    assert.equal(ctrl.state.demoSession.active, false);

    // Explicit exitDemo also leaves onboarding intact and writes zero Tier 1/2/3 keys.
    await ctrl.enterDemo();
    await ctrl.exitDemo();
    assert.equal(ctrl.state.demoSession.active, false);
    assert.equal(ctrl.state.view, 'onboarding');
    assert.equal(ctrl.state.registry.instances.length, 0);
    assert.deepEqual(seenOps, ['registry.load', 'demo.open', 'demo.reset', 'demo.open', 'demo.exit']);
    assert.equal(storage.writes, 0);
    ctrl.dispose();
  });

  it('enforces fail-closed live UI hot-reload (Guideline 2.5.2 allowlist, SHA-256, Ed25519, 5s boot watchdog, rollback, quarantine, pin/reset)', async () => {
    // Interpreted-asset allowlist (Apple Guideline 2.5.2) + traversal guard.
    assert.equal(isAllowedUiBundlePath('ui/dist/theme.css'), true);
    assert.equal(isAllowedUiBundlePath('plugins/swarm/ui/dist/feed.js'), true);
    assert.equal(isAllowedUiBundlePath('plugins/tasks/plugin.toml'), true);
    for (const bad of [
      '../ui/dist/theme.css',
      'ui/dist/.env',
      'ui/dist/module.wasm',
      'ui/dist/libnative.dylib',
      'ui/dist/helper.sh',
      'ui/dist/code.js.map',
      'plugins/swarm/bin/swarm',
      'mobile/dist/main.js',
    ]) {
      assert.equal(isAllowedUiBundlePath(bad), false, `expected disallowed: ${bad}`);
    }

    // HTTPS-only manifest URLs (with explicit 127.0.0.1 loopback exception).
    assert.equal(isAllowedUiBundleManifestUrl('https://imp.example.com/ui-bundle-manifest.json'), true);
    assert.equal(isAllowedUiBundleManifestUrl('http://127.0.0.1:8765/ui-bundle-manifest.json'), true);
    assert.equal(isAllowedUiBundleManifestUrl('http://imp.example.com/ui-bundle-manifest.json'), false);
    assert.equal(isAllowedUiBundleManifestUrl('https://user:pw@imp.example.com/ui-bundle-manifest.json'), false);

    // State-preserving navigation sanitizer blocks open redirects.
    assert.deepEqual(
      sanitizePreservedNavigation({ pathname: '/w/sudoku', search: '?tab=tasks', hash: '#task-3', scrollY: 128 }),
      { pathname: '/w/sudoku', search: '?tab=tasks', hash: '#task-3', scrollY: 128 },
    );
    assert.equal(sanitizePreservedNavigation({ pathname: '//evil.example/' }).pathname, '/');

    // Generate real Ed25519 keypair and build signed content-hashed bundles.
    const { publicKey, privateKey } = generateKeyPairSync('ed25519');
    const spki = publicKey.export({ format: 'der', type: 'spki' });
    const pubHex = Buffer.from(spki.subarray(spki.length - 32)).toString('hex');
    const enc = new TextEncoder();

    async function buildBundle(version: string, css: string, opts?: { minApp?: string; sign?: boolean }) {
      const cssBytes = enc.encode(css);
      const cssSha = await sha256Hex(cssBytes);
      const amHash = createHash('sha256')
        .update('ui/theme.css\0')
        .update(cssSha)
        .update('\0')
        .digest('hex')
        .slice(0, 16);
      const amBytes = enc.encode(
        JSON.stringify({
          schema_version: 1,
          asset_manifest_hash: amHash,
          ui_version: amHash,
          assets: { 'ui/theme.css': { bytes: cssBytes.byteLength, sha256: cssSha } },
        }),
      );
      const amSha = await sha256Hex(amBytes);
      const base = {
        schema_version: 1 as const,
        ui_version: version,
        min_app_version: opts?.minApp ?? '0.0.1',
        asset_manifest_hash: amHash,
        files: {
          'ui/dist/asset_manifest.json': { bytes: amBytes.byteLength, sha256: amSha },
          'ui/dist/theme.css': { bytes: cssBytes.byteLength, sha256: cssSha },
        },
        plugins: {},
        ...(opts?.sign !== false ? { key_id: 'prod-2026' } : {}),
      };
      const payload = canonicalUiBundleSigningPayload(validateUiBundleManifest(base));
      const signature =
        opts?.sign === false ? undefined : cryptoSign(null, Buffer.from(payload), privateKey).toString('hex');
      const manifest = { ...base, ...(signature ? { signature } : {}) };
      const files = new Map<string, Uint8Array>([
        ['ui/dist/asset_manifest.json', amBytes],
        ['ui/dist/theme.css', cssBytes],
      ]);
      return { manifest, files };
    }

    const loader = new UiBundleHotReloadController({
      appVersion: '0.0.1',
      bundledVersion: 'v1-bundled',
      publicKeyHex: pubHex,
      bootTimeoutMs: 40,
    });
    assert.equal(loader.status().activeSource, 'bundled');

    // Unsigned, min_app_version mismatch, and SHA-256 tampered bundles all reject cleanly.
    const unsigned = await buildBundle('v2-unsigned', ':root{--x:0}', { sign: false });
    assert.equal(
      (
        await loader.applyUpdate({
          rawManifest: unsigned.manifest,
          fetchFile: async (p) => unsigned.files.get(p)!,
          reloadAndAwaitBoot: async () => {},
        })
      ).outcome,
      'rejected',
    );
    const future = await buildBundle('v2-future', ':root{--x:1}', { minApp: '9.0.0' });
    assert.equal(
      (
        await loader.applyUpdate({
          rawManifest: future.manifest,
          fetchFile: async (p) => future.files.get(p)!,
          reloadAndAwaitBoot: async () => {},
        })
      ).outcome,
      'rejected',
    );
    const tampered = await buildBundle('v2-tampered', ':root{--x:2}');
    assert.equal(
      (
        await loader.applyUpdate({
          rawManifest: tampered.manifest,
          fetchFile: async (p) => (p.endsWith('.css') ? enc.encode(':root{--x:999}') : tampered.files.get(p)!),
          reloadAndAwaitBoot: async () => {},
        })
      ).outcome,
      'rejected',
    );
    assert.equal(loader.status().activeVersion, 'v1-bundled');

    // Valid signed v2 activates and passes boot handshake.
    const v2 = await buildBundle('v2-live', ':root{--x:22}');
    const r2 = await loader.applyUpdate({
      rawManifest: v2.manifest,
      fetchFile: async (p) => v2.files.get(p)!,
      reloadAndAwaitBoot: async () => {},
    });
    assert.equal(r2.outcome, 'updated');
    assert.equal(loader.status().activeSource, 'hot_reload');
    assert.equal(loader.status().activeVersion, 'v2-live');

    // Signed v3 stalls past boot timeout -> auto-rolls back to v2-live and quarantines v3.
    const v3 = await buildBundle('v3-hung', ':root{--x:33}');
    const r3 = await loader.applyUpdate({
      rawManifest: v3.manifest,
      fetchFile: async (p) => v3.files.get(p)!,
      reloadAndAwaitBoot: (_ver, signal) =>
        new Promise((_res, rej) => signal.addEventListener('abort', () => rej(new Error('boot timeout')))),
    });
    assert.equal(r3.outcome, 'rolled_back');
    assert.equal(loader.status().activeSource, 'hot_reload');
    assert.equal(loader.status().activeVersion, 'v2-live');
    assert.equal(loader.isQuarantined('v3-hung'), true);

    // Pin + reset restore app-bundled UI and wire through ZoneAController + impZoneA bridge.
    assert.equal(loader.setPinned(true).activeSource, 'bundled');
    loader.setPinned(false);
    assert.equal(loader.reset().activeVersion, 'v1-bundled');

    const bridge = createFallbackZoneABridge({
      onUiBundleCheck: async (args) => ({
        outcome: 'updated',
        status: {
          activeSource: 'hot_reload',
          activeVersion: 'v2-live',
          bundledVersion: 'v1-bundled',
          pinnedToBundled: false,
          ...(args.manifestUrl ? { manifestUrl: args.manifestUrl } : {}),
        },
      }),
    });
    await assert.rejects(() => bridge.checkUiBundle({ manifestUrl: 'http://insecure.example/ui-bundle-manifest.json' }));
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();
    const checked = await ctrl.checkUiBundle('https://imp.example.com/ui-bundle-manifest.json');
    assert.equal(checked?.outcome, 'updated');
    assert.equal(ctrl.state.uiBundle?.activeVersion, 'v2-live');
    await ctrl.setUiBundlePinned(true);
    assert.equal(ctrl.state.uiBundle?.pinnedToBundled, true);
    await ctrl.resetUiBundle();
    assert.equal(ctrl.state.uiBundle?.activeSource, 'bundled');
    ctrl.dispose();
  });
});

describe('sync_web.sh determinism & mobile/src token/primitive purity', () => {
  it('stages index.html, hashed assets, plugin dist, and optional ui/dist/shell.html deterministically', () => {
    const tmp = mkdtempSync(join(tmpdir(), 'imp-mobile-sync-'));
    try {
      const sha = (s: string): string => createHash('sha256').update(s).digest('hex');
      const themeCss = '@layer tokens { :root { --imp-bg: white; } }\n';
      const themeJs = 'export const setTheme = () => {};\n';
      const hash = '0123456789abcdef';
      mkdirSync(join(tmp, 'ui/dist'), { recursive: true });
      mkdirSync(join(tmp, 'ui/theme/dist'), { recursive: true });
      mkdirSync(join(tmp, 'plugins/workbench/ui/dist'), { recursive: true });
      mkdirSync(join(tmp, 'mobile/dist'), { recursive: true });
      writeFileSync(join(tmp, 'ui/dist/theme.css'), themeCss);
      writeFileSync(join(tmp, 'ui/theme/dist/index.js'), themeJs);
      writeFileSync(join(tmp, 'ui/dist/shell.html'), '<!doctype html><title>Static Shell</title>\n');
      writeFileSync(
        join(tmp, 'ui/dist/asset_manifest.json'),
        JSON.stringify({
          asset_manifest_hash: hash,
          ui_version: hash,
          theme_bootstrap: 'void 0;',
          assets: {
            'ui/theme.css': { sha256: sha(themeCss) },
            'ui/theme/index.js': { sha256: sha(themeJs) },
          },
        }),
      );
      writeFileSync(
        join(tmp, 'ui/dist/embedded_assets.in'),
        '&[\n' +
          '  EmbeddedUiAsset { path: "ui/theme.css", bytes: include_bytes!("theme.css") },\n' +
          '  EmbeddedUiAsset { path: "ui/theme/index.js", bytes: include_bytes!("../theme/dist/index.js") },\n' +
          ']\n',
      );
      writeFileSync(join(tmp, 'plugins/workbench/ui/dist/index.js'), 'export const wb = 1;\n');
      writeFileSync(join(tmp, 'mobile/dist/main.js'), 'export {};\n');
      writeFileSync(join(tmp, 'mobile/dist/zone_a.css'), '@layer widgets {}\n');

      const script = resolve(MOBILE_DIR, 'scripts/sync_web.sh');
      const run1 = spawnSync('bash', [script, '--root', tmp, '--skip-build'], { encoding: 'utf8' });
      assert.equal(run1.status, 0, run1.stderr);
      const manifest1 = readFileSync(join(tmp, 'mobile/www/sync_manifest.json'), 'utf8');
      const parsed = JSON.parse(manifest1) as { has_shell_html: boolean; plugins: Record<string, { sha16: string }> };
      assert.equal(parsed.has_shell_html, true);
      assert.ok(parsed.plugins['workbench']?.sha16);
      assert.equal(
        readFileSync(join(tmp, 'mobile/www/shell.html'), 'utf8'),
        '<!doctype html><title>Static Shell</title>\n',
      );
      const themeMetaRun = spawnSync(
        'python3',
        [resolve(MOBILE_DIR, 'scripts/sync_theme.py'), '--root', REPO_ROOT, '--json'],
        { encoding: 'utf8' },
      );
      assert.equal(themeMetaRun.status, 0, themeMetaRun.stderr);
      const themeMeta = JSON.parse(themeMetaRun.stdout) as {
        default_theme_id: string;
        default_color_scheme: 'system' | 'light' | 'dark';
        color_scheme_meta: string;
        default_theme_color: string;
        logo: { svg: string };
      };
      const idx = readFileSync(join(tmp, 'mobile/www/index.html'), 'utf8');
      const wantHtml =
        themeMeta.default_color_scheme === 'system'
          ? `<html lang="en" data-theme="${themeMeta.default_theme_id}">`
          : `<html lang="en" data-theme="${themeMeta.default_theme_id}" data-scheme="${themeMeta.default_color_scheme}">`;
      assert.ok(idx.includes(wantHtml), `expected ${wantHtml} in index.html`);
      assert.match(idx, /name="viewport" content="[^"]*viewport-fit=cover/);
      assert.ok(idx.includes(`name="color-scheme" content="${themeMeta.color_scheme_meta}"`));
      assert.ok(idx.includes(`name="theme-color" content="${themeMeta.default_theme_color}"`));
      assert.ok(idx.includes('<link rel="icon" type="image/svg+xml" href="./icon.svg">'));
      assert.equal(readFileSync(join(tmp, 'mobile/www/icon.svg'), 'utf8'), themeMeta.logo.svg);
      assert.match(idx, /type="importmap"/);
      assert.match(idx, new RegExp(`\\./assets/${hash}/ui/theme/index\\.js`));
      assert.match(idx, /Content-Security-Policy/);

      const chk = spawnSync('bash', [script, '--root', tmp, '--skip-build', '--check'], { encoding: 'utf8' });
      assert.equal(chk.status, 0, chk.stderr);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it('uses only semantic --imp-* tokens, safe-area insets, and zero raw <select> in mobile/src/', () => {
    const css = readFileSync(resolve(MOBILE_DIR, 'src/zone_a.css'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, 'no raw #hex colors in zone_a.css');
    assert.equal(/\b(?:rgba?|hsla?|oklch|oklab)\s*\(/i.test(css), false, 'no raw color functions in zone_a.css');
    assert.equal(/!important/.test(css), false, 'no !important in zone_a.css');
    assert.equal(/--_scale-/.test(css), false, 'no private --_scale-* tokens in zone_a.css');
    for (const side of ['top', 'right', 'bottom', 'left']) {
      assert.match(css, new RegExp(`env\\(safe-area-inset-${side}`));
    }
    const varRefs = [...css.matchAll(/var\(\s*(--[a-zA-Z0-9_-]+)/g)].map((m) => m[1]!);
    assert.ok(varRefs.length > 10);
    for (const ref of varRefs) {
      assert.match(ref, /^--imp-/, `non-semantic CSS variable ${ref}`);
    }

    for (const name of readdirSync(resolve(MOBILE_DIR, 'src'))) {
      if (!name.endsWith('.ts')) continue;
      const src = readFileSync(resolve(MOBILE_DIR, 'src', name), 'utf8');
      assert.equal(/<select\b|createElement\(\s*['"]select['"]\)|el\(\s*doc\s*,\s*['"]select['"]/.test(src), false, `raw <select> in ${name}`);
      assert.equal(/from\s+['"][^'"]*plugins\//.test(src), false, `cross-plugin import in ${name}`);
    }

    const appSrc = readFileSync(resolve(MOBILE_DIR, 'src/app.ts'), 'utf8');
    for (const comp of [
      'shell', 'pane', 'row', 'avatar', 'badge', 'button', 'field',
      'input', 'select', 'dialog', 'menu', 'switch', 'icon', 'state_card',
    ]) {
      assert.match(appSrc, new RegExp(`@imp/components/${comp}`), `app.ts must reuse @imp/components/${comp}`);
    }
    assert.equal(/renderDemo\b|demo-messages|demo-task-list|demo-agents/.test(appSrc), false, 'bespoke demo UI deleted from Zone A');
    assert.match(appSrc, /M24 24H36V52H28V30H24Z/, 'app.ts must render Concept B5 brand mark');
    assert.equal(/\.imp-za-card\b|\.imp-za-demo-bar\b|\.imp-za-demo-trigger\b/.test(css), false, 'legacy boxed card & bespoke demo CSS removed');

    const rootVc = readFileSync(resolve(MOBILE_DIR, 'ios/App/RootViewController.swift'), 'utf8');
    for (const key of ['top', 'right', 'bottom', 'left', 'kb']) {
      assert.match(rootVc, new RegExp(`--imp-inset-${key}`), `RootViewController must sync --imp-inset-${key} to Zone A`);
    }
    assert.match(rootVc, /scrollView\.bounces\s*=\s*false/);
    assert.equal(
      /\bescapeButton\b/.test(rootVc),
      false,
      'RootViewController must not float a native escapeButton over real Workbench topbar actions',
    );
    assert.match(
      rootVc,
      /UIScreenEdgePanGestureRecognizer/,
      'RootViewController must retain non-spoofable native left-edge escape gesture',
    );
    assert.match(
      rootVc,
      /override\s+func\s+accessibilityPerformEscape\(\)\s*->\s*Bool/,
      'RootViewController must support VoiceOver accessibilityPerformEscape back to Zone A',
    );
    const demoSwift = readFileSync(resolve(MOBILE_DIR, 'ios/App/EmbeddedDemoServer.swift'), 'utf8');
    assert.match(demoSwift, /ImpHostScripts\.makeBootstrapScript/, 'EmbeddedDemoServer must install canonical ImpHost bootstrap');
    assert.match(demoSwift, /impHostDemoCapabilities/, 'EmbeddedDemoServer must scope ImpHost to demo capabilities');
    assert.match(demoSwift, /injectionTime:\s*\.atDocumentStart/, 'EmbeddedDemoServer must inject ImpHost/insets at document start');
    assert.match(demoSwift, /removeScriptMessageHandler/, 'EmbeddedDemoServer must remove script message handler on close');
    const constantsSwift = readFileSync(resolve(MOBILE_DIR, 'ios/Sources/ImpromptuIOSCore/Constants.swift'), 'utf8');
    const demoCapsMatch = constantsSwift.match(/impHostDemoCapabilities:\s*\[String\]\s*=\s*\[([\s\S]*?)\]/);
    assert.ok(demoCapsMatch, 'Constants.swift must declare impHostDemoCapabilities');
    assert.match(demoCapsMatch[1], /"insets\.v1"/);
    assert.match(demoCapsMatch[1], /"switcher\.v1"/);
    assert.equal(/auth\.session_v1|offline\.shell_warm_v1/.test(demoCapsMatch[1]), false);
    for (const swiftFile of ['RootViewController.swift', 'InstanceViewManager.swift', 'EmbeddedDemoServer.swift']) {
      const swiftSrc = readFileSync(resolve(MOBILE_DIR, 'ios/App', swiftFile), 'utf8');
      assert.match(
        swiftSrc,
        /scrollView\.keyboardDismissMode\s*=\s*\.interactive/,
        `${swiftFile} must set scrollView.keyboardDismissMode = .interactive`,
      );
    }
  });

  it('matches the fixed Rust/TS/Swift cross-language Ed25519 UI bundle manifest vector', async () => {
    const pubHex = '2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12';
    const expectedPayload =
      '{"asset_manifest_hash":"68583ca3ff839fd3","files":{"plugins/chat/ui/dist/index.js":{"bytes":23,"sha256":"9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a"},"ui/dist/asset_manifest.json":{"bytes":154,"sha256":"6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca"},"ui/dist/theme.css":{"bytes":21,"sha256":"1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3"}},"key_id":"release-2026","min_app_version":"0.0.1","plugins":{"chat":{"files":1,"hash":"0079527c632f9dc1"}},"schema_version":1,"ui_version":"crosslang-v1"}';
    const sigHex =
      'c07bf7c15becd1e509381999abc0145c1de4d3e4718299cc0e85aa96484291fca83d2b1e1b734f24a7c641bfcf943ef224e95aee00257fca2c6986bd78792608';

    const manifest = validateUiBundleManifest({
      schema_version: 1,
      ui_version: 'crosslang-v1',
      min_app_version: '0.0.1',
      asset_manifest_hash: '68583ca3ff839fd3',
      // Intentionally unsorted input keys to verify canonical sorting + unescaped '/'.
      files: {
        'ui/dist/theme.css': {
          bytes: 21,
          sha256: '1db69af2c3c79529d40ae2d700a0fccda6e99b3900d05ed4b9c2ec902cc214e3',
        },
        'plugins/chat/ui/dist/index.js': {
          bytes: 23,
          sha256: '9b3573034490015288e2eb0111e7e3ff390264bf8896725c55d26c8aef6b5c3a',
        },
        'ui/dist/asset_manifest.json': {
          bytes: 154,
          sha256: '6c6c916eaf8f2ce5db155f1c2da54aeb593e2bc285572948dac1e32038b56cca',
        },
      },
      plugins: { chat: { files: 1, hash: '0079527c632f9dc1' } },
      key_id: 'release-2026',
      signature: sigHex,
    });

    const payload = new TextDecoder().decode(canonicalUiBundleSigningPayload(manifest));
    assert.equal(payload.includes('\\/'), false, 'slashes must stay unescaped');
    assert.equal(payload, expectedPayload);
    assert.equal(await verifyUiBundleSignature(manifest, pubHex), true);

    const tampered = validateUiBundleManifest({ ...manifest, signature: `d${sigHex.slice(1)}` });
    assert.equal(await verifyUiBundleSignature(tampered, pubHex), false);
  });

  it('resolves OTA release-channel Info.plist config and single-origin GitHub Pages URLs fail-closed', async () => {
    const {
      DEFAULT_UI_BUNDLE_MANIFEST_URL,
      pairedHostUiBundleManifestUrl,
      resolveUiBundleAssetUrl,
      resolveUiBundleChannelConfig,
    } = await import('../src/ui_bundle.ts');
    const validPub = '047a07368b0740275e3c107582829c556834e44b57236b23e1988525729866be';

    // Unpinned or unexpanded $(...) build settings never enable unsigned public release-feed fetches.
    assert.deepEqual(resolveUiBundleChannelConfig({}), {
      defaultManifestUrl: null,
      requiredPublicKeyHex: null,
      autoCheckEnabled: false,
    });
    assert.deepEqual(
      resolveUiBundleChannelConfig({
        IMPUIBundleManifestURL: '$(IMP_UI_BUNDLE_MANIFEST_URL)',
        IMPUIBundlePublicKeyHex: '$(IMP_UI_BUNDLE_PUBLIC_KEY_HEX)',
      }),
      { defaultManifestUrl: null, requiredPublicKeyHex: null, autoCheckEnabled: false },
    );

    // Pinned 64-hex Ed25519 key (case-normalized) enables default and custom HTTPS GitHub Pages feeds.
    assert.deepEqual(
      resolveUiBundleChannelConfig({ IMPUIBundlePublicKeyHex: ` ${validPub.toUpperCase()} ` }),
      {
        defaultManifestUrl: DEFAULT_UI_BUNDLE_MANIFEST_URL,
        requiredPublicKeyHex: validPub,
        autoCheckEnabled: true,
      },
    );
    const forkUrl = 'https://fork.github.io/impromptu/ui-bundle/ui-bundle-manifest.json';
    assert.deepEqual(
      resolveUiBundleChannelConfig({
        IMPUIBundleManifestURL: forkUrl,
        IMPUIBundlePublicKeyHex: validPub,
      }),
      { defaultManifestUrl: forkUrl, requiredPublicKeyHex: validPub, autoCheckEnabled: true },
    );

    // Empty override, cleartext http://, fragment, and malformed key pins all fail closed.
    assert.deepEqual(
      resolveUiBundleChannelConfig({ IMPUIBundleManifestURL: '', IMPUIBundlePublicKeyHex: validPub }),
      { defaultManifestUrl: null, requiredPublicKeyHex: validPub, autoCheckEnabled: false },
    );
    assert.equal(
      resolveUiBundleChannelConfig({
        IMPUIBundleManifestURL: 'http://fork.github.io/impromptu/ui-bundle/ui-bundle-manifest.json',
        IMPUIBundlePublicKeyHex: validPub,
      }).autoCheckEnabled,
      false,
    );
    assert.deepEqual(
      resolveUiBundleChannelConfig({
        IMPUIBundleManifestURL: forkUrl,
        IMPUIBundlePublicKeyHex: 'bad-key',
      }),
      { defaultManifestUrl: null, requiredPublicKeyHex: 'bad-key', autoCheckEnabled: false },
    );

    // Paired host URL + subdirectory GitHub Pages relative asset resolution (1:1 with Swift).
    assert.equal(
      pairedHostUiBundleManifestUrl('https://imp.example.com/sub/'),
      'https://imp.example.com/sub/ui-bundle/ui-bundle-manifest.json',
    );
    assert.equal(pairedHostUiBundleManifestUrl('http://imp.example.com'), null);
    assert.equal(
      resolveUiBundleAssetUrl('ui/dist/theme.css', DEFAULT_UI_BUNDLE_MANIFEST_URL),
      'https://www.danielsuo.com/impromptu/ui-bundle/ui/dist/theme.css',
    );
    assert.equal(
      resolveUiBundleAssetUrl('plugins/chat/ui/dist/index.js', DEFAULT_UI_BUNDLE_MANIFEST_URL),
      'https://www.danielsuo.com/impromptu/ui-bundle/plugins/chat/ui/dist/index.js',
    );
    assert.equal(resolveUiBundleAssetUrl('../ui/dist/theme.css', DEFAULT_UI_BUNDLE_MANIFEST_URL), null);
    assert.equal(resolveUiBundleAssetUrl('/ui/dist/theme.css', DEFAULT_UI_BUNDLE_MANIFEST_URL), null);
    assert.equal(resolveUiBundleAssetUrl('demo.sqlite', DEFAULT_UI_BUNDLE_MANIFEST_URL), null);

    // Large monotonic patch numbers (e.g. 0.0.1420) parse and compare numerically.
    assert.deepEqual(parseSemver('0.0.1420'), [0, 0, 1420]);
    assert.equal(parseSemver('0.0.01420'), null);
    assert.ok(compareSemver('0.0.1420', '0.0.4') > 0);
    assert.ok(compareSemver('0.0.1420', '0.0.9999') < 0);
  });
});
