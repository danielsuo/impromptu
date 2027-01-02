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

const {
  APP_MAX_PROTO,
  APP_MIN_PROTO,
  DEVICE_PAIR_DISABLED_HINT,
  TAILSCALE_SERVE_HINT,
  classifyHost,
  evaluateProtocolCompatibility,
  isSafeExternalUrl,
  isTailscaleHostKind,
  normalizeServerUrl,
  parseDiscoveryHandshake,
  probeServerHttp,
  resolveTailscaleHint,
  scrubPairingSecrets,
  scrubPairingUrl,
} = await import('../src/discovery.ts');

const {
  DEFAULT_PAIR_TTL_MS,
  classifyPairHttpError,
  describePairError,
  formatShortCode,
  formatShortCodeInput,
  isPairingUriCandidate,
  isValidWorkbenchSpaceId,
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
  removeInstance,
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
  parseNonNegativePx,
  createUnavailableZoneABridge,
  createWebKitZoneABridge,
  createZoneAHostBridge,
  parseZoneANativeEvent,
  validateBridgeJson,
} = await import('../src/host_bridge.ts');

const { createFakeZoneABridge } = await import('./fake_zone_a_bridge.ts');
const { ZoneAController, resolveActiveBackInstance } = await import('../src/controller.ts');
const {
  UI_BUNDLE_AUTO_CHECK_MIN_INTERVAL_MS,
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

    // Cleartext LAN/loopback parity with ServerURL.swift and clients/web/src/auth.rs:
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

  it('classifies all four Tailscale address forms strictly, keeps non-Tailscale ULAs/mapped LAN local, and rejects cleartext http://', () => {
    assert.equal(isTailscaleHostKind('tailscale_dns'), true);
    assert.equal(isTailscaleHostKind('tailscale_cgnat'), true);
    assert.equal(isTailscaleHostKind('lan'), false);
    assert.equal(isTailscaleHostKind('loopback'), false);
    assert.equal(isTailscaleHostKind('public'), false);

    // Tailscale IPv4 CGNAT (100.64.0.0/10) and IPv6 ULA (fd7a:115c:a1e0::/48),
    // bracketed/unbracketed, compressed/expanded, mixed case, plus IPv4-mapped CGNAT.
    for (const host of [
      '100.64.0.1',
      '100.100.100.100',
      '100.127.255.254',
      'fd7a:115c:a1e0::',
      'fd7a:115c:a1e0::1',
      '[fd7a:115c:a1e0::1]',
      'fd7a:115c:a1e0:0:0:0:0:1',
      '[FD7A:115C:A1E0:0000:0000:0000:0000:0001]',
      'fd7a:115c:a1e0:ab12:4843:cd96:6258:b240',
      '[fd7a:115c:a1e0:ab12:4843:cd96:6258:b240]',
      '[fd7a:115c:a1e0:ffff:ffff:ffff:ffff:ffff]',
      '::ffff:100.64.0.1',
      '[::ffff:6440:1]',
    ]) {
      assert.equal(classifyHost(host), 'tailscale_cgnat', `expected tailscale_cgnat for ${host}`);
    }

    // Non-Tailscale IPv6 ULAs, link-local, and RFC 1918 IPv4-mapped stay `lan`.
    for (const host of [
      'fd7a:115c:a1e1::1',
      '[fd7a:115c:a1e1::1]',
      'fd7a:115c:a1df::1',
      'fd7a:115c::1',
      'fd7a::1',
      'fd00::1',
      '[fd00::1]',
      'fc00::1',
      'fe80::1',
      '[fe80::1]',
      'febf::1',
      'fd00::ffff:192.168.1.1',
      '::ffff:192.168.1.10',
      '[::ffff:c0a8:10a]',
      '::ffff:10.0.0.5',
    ]) {
      assert.equal(classifyHost(host), 'lan', `expected lan for ${host}`);
    }

    // Loopback IPv6 (compressed/expanded/unbracketed/mapped) and localhost.
    for (const host of [
      '::1',
      '[::1]',
      '0:0:0:0:0:0:0:1',
      '[0000:0000:0000:0000:0000:0000:0000:0001]',
      '::ffff:127.0.0.1',
      'localhost.',
      'app.localhost.',
    ]) {
      assert.equal(classifyHost(host), 'loopback', `expected loopback for ${host}`);
    }

    // Tailscale DNS (*.ts.net and *.beta.tailscale.net), mixed case + optional single trailing dot.
    for (const host of [
      'box.tail1234.ts.net',
      'BOX.Tail1234.TS.NET',
      'box.tail1234.ts.net.',
      'BOX.TAIL1234.TS.NET.',
      'box.example.beta.tailscale.net',
      'Box.Example.BETA.Tailscale.NET.',
    ]) {
      assert.equal(classifyHost(host), 'tailscale_dns', `expected tailscale_dns for ${host}`);
    }

    // Non-Tailscale DNS boundaries, public IPv4-mapped, and malformed IPv6 fail closed to `public`.
    for (const host of [
      'ts.net',
      'ts.net.',
      '.ts.net',
      'notts.net',
      'evil-ts.net',
      'box.tail1234.ts.net..',
      'box..tail1234.ts.net',
      'box.tail1234.ts.net.evil.com',
      'beta.tailscale.net',
      'beta.tailscale.net.',
      '.beta.tailscale.net',
      'notbeta.tailscale.net',
      'evil-beta.tailscale.net',
      'tailscale.net',
      '100.63.255.255',
      '100.128.0.0',
      '::ffff:93.184.216.34',
      '::ffff:fd7a:115c',
      'fec0::1',
      'fd::1',
      '::',
      'fd7a:115c:a1e0',
      'fd7a:115c:a1e0::1::2',
      '[fd7a:115c:a1e0::1',
      'fd7a:115c:a1e0::1]',
      'fe80::1%eth0',
    ]) {
      assert.equal(classifyHost(host), 'public', `expected public for ${host}`);
    }

    // Auto-normalize bare Tailscale hosts (all four forms) to https://.
    const bareCases: ReadonlyArray<readonly [string, string, 'tailscale_dns' | 'tailscale_cgnat', boolean]> = [
      ['Box.Tail1234.ts.net', 'https://box.tail1234.ts.net', 'tailscale_dns', false],
      ['Box.Tail1234.ts.net.', 'https://box.tail1234.ts.net.', 'tailscale_dns', false],
      ['Box.Example.Beta.Tailscale.net:8443/imp/', 'https://box.example.beta.tailscale.net:8443/imp', 'tailscale_dns', false],
      ['100.64.0.10', 'https://100.64.0.10', 'tailscale_cgnat', true],
      ['fd7a:115c:a1e0::1', 'https://[fd7a:115c:a1e0::1]', 'tailscale_cgnat', true],
      ['[fd7a:115c:a1e0:ab12:4843:cd96:6258:b240]:8443', 'https://[fd7a:115c:a1e0:ab12:4843:cd96:6258:b240]:8443', 'tailscale_cgnat', true],
    ];
    for (const [raw, expectedBase, expectedKind, expectHint] of bareCases) {
      const res = normalizeServerUrl(raw);
      assert.equal(res.ok, true, `expected ok for bare ${raw}`);
      if (res.ok) {
        assert.equal(res.value.baseUrl, expectedBase);
        assert.equal(res.value.scheme, 'https');
        assert.equal(res.value.hostKind, expectedKind);
        assert.equal(res.value.tailscaleHint, expectHint ? TAILSCALE_SERVE_HINT : null);
      }
    }

    // Explicit cleartext http:// rejected on all four Tailscale address forms with remediation hint.
    for (const badHttp of [
      'http://100.64.0.1:7700',
      'http://[::ffff:100.64.0.1]:7700',
      'http://fd7a:115c:a1e0::1',
      'http://[fd7a:115c:a1e0::1]:7700',
      'http://[fd7a:115c:a1e0:0:0:0:0:1]',
      'http://[fd7a:115c:a1e0:ab12:4843:cd96:6258:b240]:7700',
      'http://box.tail1234.ts.net',
      'http://BOX.TAIL1234.TS.NET.',
      'http://box.example.beta.tailscale.net',
      'http://Box.Example.Beta.Tailscale.net.:8443',
    ]) {
      const res = normalizeServerUrl(badHttp);
      assert.equal(res.ok, false, `expected cleartext rejection for ${badHttp}`);
      if (!res.ok) {
        assert.equal(res.tailscaleHint, TAILSCALE_SERVE_HINT, `missing hint for ${badHttp}`);
        assert.match(res.tailscaleHint ?? '', /imp setup tailscale/);
        assert.match(res.tailscaleHint ?? '', /imp pair/);
        assert.match(res.error, /HTTPS is required for Tailscale hosts/);
      }
    }

    // Non-Tailscale ULA/link-local remain permitted as cleartext LAN; public IPv4-mapped stays rejected.
    for (const lanHttp of [
      'http://[fd7a:115c:a1e1::1]:7700',
      'http://[fd00::1]:7700',
      'http://[fe80::1]:7700',
      'http://[::ffff:192.168.1.10]:7700',
    ]) {
      const res = normalizeServerUrl(lanHttp);
      assert.equal(res.ok, true, `expected LAN http:// allowed for ${lanHttp}`);
      if (res.ok) {
        assert.equal(res.value.hostKind, 'lan');
        assert.equal(res.value.isCleartextLan, true);
      }
    }
    const pubMapped = normalizeServerUrl('http://[::ffff:93.184.216.34]:7700');
    assert.equal(pubMapped.ok, false);
    if (!pubMapped.ok) assert.equal(pubMapped.tailscaleHint, undefined);
    const bareTsNet = normalizeServerUrl('http://ts.net');
    assert.equal(bareTsNet.ok, false);
    if (!bareTsNet.ok) assert.equal(bareTsNet.tailscaleHint, undefined);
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

  it('rejects malformed, sub-delim, percent-encoded, and non-canonical numeric hosts while preserving boundaries and error ordering', () => {
    const secret = 'Zx9_Qw8-Er7Ty6Ui5Op4As';
    const label63 = 'a'.repeat(63);
    const label64 = 'a'.repeat(64);
    const host253 = `${'a'.repeat(63)}.${'b'.repeat(63)}.${'c'.repeat(63)}.${'d'.repeat(61)}`;
    const host254 = `${'a'.repeat(63)}.${'b'.repeat(63)}.${'c'.repeat(63)}.${'d'.repeat(62)}`;
    assert.equal(host253.length, 253);
    assert.equal(host254.length, 254);

    const invalidExplicit = [
      'https://store.example.ts.net&iid=x',
      `https://store.example.ts.net&iid=${INST_A}`,
      `https://store.example.ts.net&code=${secret}`,
      'https://store.example.ts.net=1',
      'https://store.example.ts.net;a',
      'https://store.example.ts.net,b',
      'https://store.example.ts.net+c',
      'https://store.example.ts.net!d',
      'https://store.example.ts.net$e',
      "https://store.example.ts.net'f",
      'https://store.example.ts.net(g)',
      'https://store.example.ts.net*h',
      'https://store_a.example.ts.net',
      'https://store~a.example.ts.net',
      'http://bad&host',
      'https://store.example.ts.net%61',
      'https://store.example.ts.net%61:8443',
      'https://store.example.ts.net%26iid%3Dx',
      'https://store.example.ts.net%253A8443',
      'https://store.example.ts.net%3A8443',
      'https://store.example.ts.net%20',
      'https://store.example.ts.net%FF',
      'https://store.example.ts.net&iid=x:8443',
      'https://store.example.ts.net:8443&iid=x',
      'https://bücher.example',
      'https://\u212a.example.com',
      'https://example\u3002com',
      'https://exa\u00a0mple.com',
      'https://exa\u0085mple.com',
      'https://.',
      'https://..',
      'https://.example.com',
      'https://store.example.ts.net..',
      'https://a..b.example.com',
      'https://-bad.example.com',
      'https://bad-.example.com',
      'https://-',
      `https://${label64}.example.com`,
      `https://${host254}`,
      `https://${host254}.`,
      'https://999.999.999.999',
      'https://1.2.3.4.5',
      'https://12345',
      'https://0177.0.0.1',
      'https://127.1',
      'https://127.0.0.1.',
      'https://0x7f.0.0.1',
      'https://0x7f000001',
      'http://0x64400001',
      'https://127.0.0.0x1',
      'https://example.123',
      'https://example.0x1',
      'https://[fe80::1%25en0]',
      'https://[fe80::1%25en0]:7700',
      'https://[fe80::1',
      'https://fe80::1]',
      'https://[::1]extra',
      'https://[[::1]]',
      'https://a[b.example.com',
      'https://[127.0.0.1]',
      'https://[]',
      'https://[v1.fe80::a+en1]',
      'https://[fd7a:115c:a1e0::1::2]',
    ];
    for (const bad of invalidExplicit) {
      const res = normalizeServerUrl(bad, { requireExplicitScheme: true });
      assert.equal(res.ok, false, `expected rejection for ${bad}`);
      if (!res.ok) {
        assert.equal(res.error, 'Enter a valid http:// or https:// server URL.', bad);
        assert.equal(res.error.includes(secret), false);
      }
    }

    for (const badBare of [
      'store.example.ts.net&iid=x',
      'store.example.ts.net%61',
      'https%3A%2F%2Fstore.example.ts.net',
      '0177.0.0.1',
      '12345',
      '.',
      '..',
      '-bad.example.com',
    ]) {
      const res = normalizeServerUrl(badBare);
      assert.equal(res.ok, false, `expected rejection for bare ${badBare}`);
      if (!res.ok) {
        assert.equal(res.error, 'Enter a valid http:// or https:// server URL.', badBare);
      }
    }

    for (const badCtrl of [
      'https://exa mple.com',
      'https://exa\tmple.com',
      'https://exa\u0000mple.com',
      'https://exa\u007fmple.com',
    ]) {
      const res = normalizeServerUrl(badCtrl, { requireExplicitScheme: true });
      assert.equal(res.ok, false, `expected control/space rejection for ${JSON.stringify(badCtrl)}`);
      if (!res.ok) assert.match(res.error, /spaces, control characters, or backslashes/);
    }

    const validCases: ReadonlyArray<readonly [string, string, 'tailscale_dns' | 'tailscale_cgnat' | 'loopback' | 'lan' | 'public']> = [
      ['Box.Tail1234.ts.net.', 'https://box.tail1234.ts.net.', 'tailscale_dns'],
      [`https://${label63}.example.com`, `https://${label63}.example.com`, 'public'],
      [`https://${host253}`, `https://${host253}`, 'public'],
      [`https://${host253}.`, `https://${host253}.`, 'public'],
      ['https://xn--bcher-kva.example', 'https://xn--bcher-kva.example', 'public'],
      ['https://123.example.com', 'https://123.example.com', 'public'],
      ['https://0x1.example.com', 'https://0x1.example.com', 'public'],
      ['http://macbook:7700', 'http://macbook:7700', 'lan'],
      ['http://localhost:7700', 'http://localhost:7700', 'loopback'],
      ['http://app.localhost:7700', 'http://app.localhost:7700', 'loopback'],
      ['http://nas.local:7700', 'http://nas.local:7700', 'lan'],
      ['100.64.0.10', 'https://100.64.0.10', 'tailscale_cgnat'],
      ['http://192.168.1.20:7700', 'http://192.168.1.20:7700', 'lan'],
      ['http://127.0.0.1:7700', 'http://127.0.0.1:7700', 'loopback'],
      ['::1', 'https://[::1]', 'loopback'],
      ['http://::1', 'http://[::1]', 'loopback'],
      ['https://[::1]:8443', 'https://[::1]:8443', 'loopback'],
      ['fd7a:115c:a1e0::1', 'https://[fd7a:115c:a1e0::1]', 'tailscale_cgnat'],
      ['http://[fe80::1]', 'http://[fe80::1]', 'lan'],
      ['http://[fe80::1]:7700', 'http://[fe80::1]:7700', 'lan'],
      ['http://[::ffff:192.168.1.10]', 'http://[::ffff:c0a8:10a]', 'lan'],
      ['https://[::ffff:100.64.0.1]', 'https://[::ffff:6440:1]', 'tailscale_cgnat'],
    ];
    for (const [raw, expectedBase, expectedKind] of validCases) {
      const res = normalizeServerUrl(raw);
      assert.equal(res.ok, true, `expected ok for ${raw}`);
      if (res.ok) {
        assert.equal(res.value.baseUrl, expectedBase);
        assert.equal(res.value.hostKind, expectedKind);
      }
    }

    for (const tsHttp of ['http://box.example.beta.tailscale.net.', 'http://[::ffff:100.64.0.1]']) {
      const res = normalizeServerUrl(tsHttp, { requireExplicitScheme: true });
      assert.equal(res.ok, false, `expected Tailscale cleartext rejection for ${tsHttp}`);
      if (!res.ok) assert.equal(res.tailscaleHint, TAILSCALE_SERVE_HINT);
    }

    const orderedErrors: ReadonlyArray<readonly [string, RegExp]> = [
      ['ftp://store.example.ts.net&iid=x', /Unsupported URL scheme/],
      ['https://user:pass@store.example.ts.net&iid=x', /embedded user:pass@ credentials/],
      ['https://@store.example.ts.net&iid=x', /embedded user:pass@ credentials/],
      ['https://', /missing a hostname/],
      ['https://example.com:65536', /^Enter a valid http:\/\/ or https:\/\/ server URL\.$/],
      ['https://example.com:abc', /^Enter a valid http:\/\/ or https:\/\/ server URL\.$/],
      [`https://store.example.ts.net&iid=x?token=${secret}`, /query parameters or fragments/],
      [`https://store.example.ts.net&iid=x#code=${secret}`, /query parameters or fragments/],
    ];
    for (const [raw, pattern] of orderedErrors) {
      const res = normalizeServerUrl(raw, { requireExplicitScheme: true });
      assert.equal(res.ok, false, `expected rejection for ${raw}`);
      if (!res.ok) {
        assert.match(res.error, pattern, raw);
        assert.equal(res.error.includes(secret), false);
      }
    }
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
      `impromptu://pair?v=1&url=${encodeURIComponent('http://[fd7a:115c:a1e0::1]:7700')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&url=${encodeURIComponent('https://b.example.com')}&code=${secret}`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&code=bad`,
      `impromptu://pair?v=1&url=${encodeURIComponent('https://a.example.com')}&code=${secret}&iid=../bad`,
      `impromptu://pair?code=${secret}#store=${encodeURIComponent('https://a.example.com')}`,
      `impromptu://pair#code=${secret}&store=${encodeURIComponent('https://a.example.com')}&extra=1`,
      `impromptu://pair#code=${secret}`,
      `impromptu://pair#code=K7M4-P9Q2&store=https%3A%2F%2Fstore.example.ts.net%26iid%3D${INST_A}`,
      `impromptu://pair#code=${secret}&store=https%3A%2F%2Fstore.example.ts.net%26code%3D${secret}`,
      `impromptu://pair#code=${secret}&store=https%253A%252F%252Fstore.example.ts.net`,
      `impromptu://pair#code=${secret}&store=https%3A%2F%2Fstore.example.ts.net%253A8443`,
      `impromptu://pair#code=${secret}&store=https%3A%2F%2Fstore.example.ts.net%2561`,
      `impromptu://pair#code=${secret}&store=https%3A%2F%2Fstore.example.ts.net%2526iid%253Dx`,
      `impromptu://pair?v=1&url=https%3A%2F%2Fstore.example.ts.net%26iid%3D${INST_A}&code=${secret}`,
      `https://ui.example.ts.net/pair#code=${secret}&store=https%3A%2F%2Fstore.example.ts.net%26iid%3D${INST_A}`,
      `https://store.example.ts.net&iid=x/pair#code=${secret}`,
    ]) {
      const res = parsePairingUri(bad);
      assert.equal(res.ok, false, `expected rejection for ${bad}`);
      if (!res.ok) {
        assert.equal(res.error.includes(secret), false);
        assert.equal(res.error.includes('K7M4-P9Q2'), false);
      }
    }

    // Hash-only impromptu://pair#code=...&store=... & /pair#code=...&store=...
    assert.equal(
      isPairingUriCandidate(`impromptu://pair#code=${secret}&store=${encodeURIComponent('https://store.example.ts.net')}`),
      true,
    );
    const nativeHash = parsePairingUri(
      `impromptu://pair#code=${secret}&store=${encodeURIComponent('https://store.example.ts.net/imp')}&iid=${INST_A}`,
    );
    assert.equal(nativeHash.ok, true);
    if (nativeHash.ok) {
      assert.equal(nativeHash.value.url.baseUrl, 'https://store.example.ts.net/imp');
      assert.equal(nativeHash.value.code, secret);
      assert.equal(nativeHash.value.expectedInstanceId, INST_A);
    }
    const webHashWithStore = parsePairingUri(
      `https://ui.example.ts.net/imp/pair#store=${encodeURIComponent('https://store-b.example.ts.net')}&code=k7m4p9q2`,
    );
    assert.equal(webHashWithStore.ok, true);
    if (webHashWithStore.ok) {
      assert.equal(webHashWithStore.value.url.baseUrl, 'https://store-b.example.ts.net');
      assert.equal(webHashWithStore.value.code, 'K7M4-P9Q2');
    }
    const webHashProxiedStore = parsePairingUri(
      `https://ui.example.ts.net/imp/pair#code=${secret}&store=${encodeURIComponent('/imp/stores/team-a')}`,
    );
    assert.equal(webHashProxiedStore.ok, true);
    if (webHashProxiedStore.ok) {
      assert.equal(webHashProxiedStore.value.url.baseUrl, 'https://ui.example.ts.net/imp/stores/team-a');
      assert.equal(webHashProxiedStore.value.code, secret);
    }
  });

  it('parses unified https://.../pair#code= links strictly, preserves base_path/port, and never leaks secrets', async () => {
    const secret = 'Zx9_Qw8-Er7Ty6Ui5Op4As';
    assert.equal(secret.length, 22);

    const validCases: ReadonlyArray<{
      readonly uri: string;
      readonly baseUrl: string;
      readonly basePath: string;
      readonly port: number;
      readonly code: string;
      readonly codeKind: 'qr_secret' | 'short_code';
    }> = [
      {
        uri: `https://box.tail1234.ts.net/pair#code=${secret}`,
        baseUrl: 'https://box.tail1234.ts.net',
        basePath: '',
        port: 443,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `https://box.tail1234.ts.net/pair/#code=${secret}`,
        baseUrl: 'https://box.tail1234.ts.net',
        basePath: '',
        port: 443,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `https://box.tail1234.ts.net/imp/pair#code=${secret}`,
        baseUrl: 'https://box.tail1234.ts.net/imp',
        basePath: '/imp',
        port: 443,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `https://box.tail1234.ts.net:8443/pair#code=${secret}`,
        baseUrl: 'https://box.tail1234.ts.net:8443',
        basePath: '',
        port: 8443,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `https://Box.Example.Beta.Tailscale.net:8443/nested/imp/pair#code=${secret}`,
        baseUrl: 'https://box.example.beta.tailscale.net:8443/nested/imp',
        basePath: '/nested/imp',
        port: 8443,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `https://[fd7a:115c:a1e0::1]:8443/pair/pair#code=${secret}`,
        baseUrl: 'https://[fd7a:115c:a1e0::1]:8443/pair',
        basePath: '/pair',
        port: 8443,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: 'https://box.tail1234.ts.net/pair#code=k7m4p9q2',
        baseUrl: 'https://box.tail1234.ts.net',
        basePath: '',
        port: 443,
        code: 'K7M4-P9Q2',
        codeKind: 'short_code',
      },
      {
        uri: `http://127.0.0.1:7700/pair#code=${secret}`,
        baseUrl: 'http://127.0.0.1:7700',
        basePath: '',
        port: 7700,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `http://localhost:7700/imp/pair#code=${secret}`,
        baseUrl: 'http://localhost:7700/imp',
        basePath: '/imp',
        port: 7700,
        code: secret,
        codeKind: 'qr_secret',
      },
      {
        uri: `http://[::1]:7700/pair#code=${secret}`,
        baseUrl: 'http://[::1]:7700',
        basePath: '',
        port: 7700,
        code: secret,
        codeKind: 'qr_secret',
      },
    ];

    for (const tc of validCases) {
      assert.equal(isPairingUriCandidate(tc.uri), true, `candidate for ${tc.baseUrl}`);
      const res = parsePairingUri(`  ${tc.uri}  `);
      assert.equal(res.ok, true, `expected ok for ${tc.baseUrl}`);
      if (res.ok) {
        assert.equal(res.value.v, 1);
        assert.equal(res.value.url.baseUrl, tc.baseUrl);
        assert.equal(res.value.url.basePath, tc.basePath);
        assert.equal(res.value.url.port, tc.port);
        assert.equal(res.value.url.baseUrl.includes('#code='), false);
        assert.equal(res.value.url.baseUrl.includes(tc.code), false);
        assert.equal(res.value.code, tc.code);
        assert.equal(res.value.codeKind, tc.codeKind);
        assert.equal(res.value.expectedInstanceId, null);
      }
    }

    assert.equal(isPairingUriCandidate('https://box.tail1234.ts.net/pair'), false);
    assert.equal(isPairingUriCandidate('https://example.com/?token=secret'), false);
    assert.equal(isPairingUriCandidate(`https://box.tail1234.ts.net/pair?code=${secret}`), true);
    assert.equal(isPairingUriCandidate('impromptu://pair?v=1'), true);

    const rejected: ReadonlyArray<readonly [string, boolean]> = [
      [`https://box.tail1234.ts.net/pair?code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair?code=${secret}#code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair?foo=1#code=${secret}`, false],
      [`http://box.tail1234.ts.net/pair#code=${secret}`, true],
      [`http://box.example.beta.tailscale.net/pair#code=${secret}`, true],
      [`http://100.64.0.10:7700/pair#code=${secret}`, true],
      [`http://[fd7a:115c:a1e0::1]:7700/pair#code=${secret}`, true],
      [`http://public.example.com/pair#code=${secret}`, false],
      [`http://192.168.1.9:7700/pair#code=${secret}`, false],
      [`http://macbook:7700/pair#code=${secret}`, false],
      [`http://[fd00::1]:7700/pair#code=${secret}`, false],
      [`https://alice:hunter2@box.tail1234.ts.net/pair#code=${secret}`, false],
      [`https://alice@box.tail1234.ts.net/pair#code=${secret}`, false],
      [`https://@box.tail1234.ts.net/pair#code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair`, false],
      [`https://box.tail1234.ts.net/pair#`, false],
      [`https://box.tail1234.ts.net/pair#code`, false],
      [`https://box.tail1234.ts.net/pair#code=`, false],
      [`https://box.tail1234.ts.net/pair#${secret}`, false],
      [`https://box.tail1234.ts.net/pair#CODE=${secret}`, false],
      [`https://box.tail1234.ts.net/pair#token=${secret}`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}&code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}&extra=1`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}&`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}#dup`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}?x=1`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}=`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}%20`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret}+`, false],
      [`https://box.tail1234.ts.net/pair#code=short`, false],
      [`https://box.tail1234.ts.net/pair#code=K7M4-P9QU`, false],
      [`https://box.tail1234.ts.net/notpair#code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair/extra#code=${secret}`, false],
      [`https://box.tail1234.ts.net/imp//pair#code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair//#code=${secret}`, false],
      [`https://box.tail1234.ts.net/imp/../pair#code=${secret}`, false],
      [`https://box.tail1234.ts.net/imp/%2e%2e/pair#code=${secret}`, false],
      [`https://box.tail1234.ts.net\\pair#code=${secret}`, false],
      [`https://box.tail1234.ts.net/pair#code=${secret} extra`, false],
    ];
    for (const [bad, expectTsHint] of rejected) {
      const res = parsePairingUri(bad);
      assert.equal(res.ok, false, `expected rejection for ${scrubPairingUrl(bad)}`);
      if (!res.ok) {
        assert.equal(res.error.includes(secret), false, `secret leaked in error: ${res.error}`);
        assert.equal(res.error.includes('hunter2'), false, `password leaked in error: ${res.error}`);
        assert.equal(res.error.includes('#code='), false, `#code= leaked in error: ${res.error}`);
        if (expectTsHint) assert.equal(res.tailscaleHint, TAILSCALE_SERVE_HINT);
        else assert.equal(res.tailscaleHint, undefined);
      }
    }

    // Scrubbing helpers and probeServerHttp never echo #code=, ?code=, or userinfo.
    assert.equal(
      scrubPairingUrl(`https://alice:hunter2@box.tail1234.ts.net/imp/pair#code=${secret}`),
      'https://box.tail1234.ts.net/imp/pair',
    );
    const scrubbed = scrubPairingSecrets(
      `Failed https://alice:hunter2@box.tail1234.ts.net/pair#code=${secret} and #code=${secret} and ?code=${secret} and raw ${secret}`,
      [secret],
    );
    assert.equal(scrubbed.includes(secret), false);
    assert.equal(scrubbed.includes('hunter2'), false);
    assert.equal(scrubbed.includes('#code='), false);

    const badProbe = await probeServerHttp(`https://alice:hunter2@box.tail1234.ts.net/pair#code=${secret}`);
    assert.equal(badProbe.status, 'unreachable');
    assert.equal(badProbe.baseUrl, 'https://box.tail1234.ts.net/pair');
    assert.equal(JSON.stringify(badProbe).includes(secret), false);
    assert.equal(JSON.stringify(badProbe).includes('hunter2'), false);
  });

  it('gates pair.exchange behind explicit exact-origin confirmation and never stores raw tokens', async () => {
    const storage = new MemoryStorage();
    let exchanges = 0;
    const bridge = createFakeZoneABridge({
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
      const bridge = createFakeZoneABridge({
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

  it('blocks pairing confirmation when auth_modes omits device_pair and keeps pairing hints accurate', async () => {
    let exchangeCalls = 0;
    const bridge = createFakeZoneABridge({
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

    // Ensure Zone A Tailscale remediation cites imp setup tailscale, Settings → Paired Devices,
    // and imp pair, while error/revoke copy keeps Settings → Paired Devices actionable.
    assert.match(TAILSCALE_SERVE_HINT, /imp setup tailscale/);
    assert.match(TAILSCALE_SERVE_HINT, /Settings → Paired Devices/);
    assert.match(TAILSCALE_SERVE_HINT, /imp pair/);
    assert.match(describePairError('code_expired'), /Settings → Paired Devices/);
    assert.match(describePairError('code_burned'), /Settings → Paired Devices/);
    for (const file of readdirSync(join(MOBILE_DIR, 'src'))) {
      if (!file.endsWith('.ts')) continue;
      const src = readFileSync(join(MOBILE_DIR, 'src', file), 'utf8');
      assert.equal(/\bimp pair revoke\b/.test(src), false, `unexpected 'imp pair revoke' in clients/mobile/src/${file}`);
      if (file !== 'discovery.ts') {
        assert.equal(/\bimp pair\b/.test(src), false, `unexpected 'imp pair' reference in clients/mobile/src/${file}`);
      }
    }
    const appSrc = readFileSync(join(MOBILE_DIR, 'src', 'app.ts'), 'utf8');
    assert.ok(appSrc.includes('device-pair-disabled-warning'));
  });

  it('accepts unified /pair#code= across QR scan, deep link, and manual paste without camera prompt and scrubs failures', async () => {
    const secret = 'Mn1_Bv2-Cx3Za4Sd5Fg6Hj';
    const storage = new MemoryStorage();
    const target = new EventTarget();
    let scanCalls = 0;
    let exchangeCalls = 0;
    let reported: { baseUrl?: string; summary: string } | null = null;
    const bridge = createFakeZoneABridge({
      storage,
      eventTarget: target,
      onScanQr: async () => {
        scanCalls += 1;
        return `https://box.tail1234.ts.net:8443/imp/pair#code=${secret}`;
      },
      onProbe: async ({ baseUrl }) => ({
        status: 'ok',
        baseUrl,
        handshake: makeHandshake({ base_path: baseUrl.endsWith('/imp') ? '/imp' : '' }),
      }),
      onExchange: async (args) => {
        exchangeCalls += 1;
        assert.equal(args.code, secret);
        return {
          pairingId: args.pairingId,
          deviceId: 'dev_ts',
          instanceId: args.expectedInstanceId,
          principal: 'human:owner',
          scopes: ['owner'],
        };
      },
      onReportIssue: async (args) => {
        reported = { ...(args.baseUrl !== undefined ? { baseUrl: args.baseUrl } : {}), summary: args.summary };
        return true;
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();

    // 1. Manual paste into Server URL input (via probeUrl) never triggers scanQr or auto-exchange.
    ctrl.setUrlInput(`https://box.tail1234.ts.net/imp/pair#code=${secret}`);
    await ctrl.probeUrl();
    assert.equal(scanCalls, 0);
    assert.equal(exchangeCalls, 0);
    assert.equal(ctrl.state.view, 'confirm_origin');
    assert.equal(ctrl.state.pendingConfirmation?.baseUrl, 'https://box.tail1234.ts.net/imp');
    assert.equal(ctrl.state.pendingConfirmation?.basePath, '/imp');
    assert.equal(ctrl.state.onboarding.urlInput, 'https://box.tail1234.ts.net/imp');
    assert.equal(ctrl.state.onboarding.qrUriInput, '');
    ctrl.cancelOriginConfirmation();

    // 2. Manual paste of rejected ?code= and http:// links fails closed and scrubs secret from state.
    ctrl.setUrlInput(`https://box.tail1234.ts.net/pair?code=${secret}`);
    await ctrl.probeUrl();
    assert.equal(scanCalls, 0);
    assert.equal(exchangeCalls, 0);
    assert.equal(ctrl.state.view, 'onboarding');
    assert.ok(ctrl.state.onboarding.qrError);
    assert.equal(JSON.stringify(ctrl.state).includes(secret), false);

    assert.equal(await ctrl.handlePairingUri(`http://box.tail1234.ts.net/pair#code=${secret}`), false);
    assert.equal(ctrl.state.onboarding.tailscaleHint, TAILSCALE_SERVE_HINT);
    assert.equal(JSON.stringify(ctrl.state).includes(secret), false);
    assert.equal(JSON.stringify(ctrl.state).includes('#code='), false);

    // 3. Native pair_uri deep link routes to mandatory origin confirmation without camera prompt.
    await ctrl.handleNativeEvent({
      type: 'pair_uri',
      uri: `https://box.tail1234.ts.net/pair#code=${secret}`,
    });
    assert.equal(scanCalls, 0);
    assert.equal(exchangeCalls, 0);
    assert.equal(ctrl.state.view, 'confirm_origin');
    assert.equal(ctrl.state.pendingConfirmation?.baseUrl, 'https://box.tail1234.ts.net');
    ctrl.cancelOriginConfirmation();

    // 4. Explicit QR scan accepts unified /pair#code=, preserves :8443 + /imp, and exchanges once on confirm.
    assert.equal(await ctrl.scanQr(), true);
    assert.equal(scanCalls, 1);
    assert.equal(exchangeCalls, 0);
    assert.equal(ctrl.state.pendingConfirmation?.baseUrl, 'https://box.tail1234.ts.net:8443/imp');
    assert.equal(ctrl.state.pendingConfirmation?.port, 8443);

    // reportIssue scrubs #code= and any active pairing secret before crossing the bridge.
    await ctrl.reportIssue({
      baseUrl: `https://box.tail1234.ts.net/pair#code=${secret}`,
      summary: `Could not pair with https://box.tail1234.ts.net/pair#code=${secret} (${secret})`,
    });
    assert.equal(reported?.baseUrl, 'https://box.tail1234.ts.net/pair');
    assert.equal(reported?.summary.includes(secret), false);
    assert.equal(reported?.summary.includes('#code='), false);

    const saved = await ctrl.confirmPairing('https://box.tail1234.ts.net:8443/imp');
    assert.ok(saved);
    assert.equal(exchangeCalls, 1);
    assert.equal(saved.base_url, 'https://box.tail1234.ts.net:8443/imp');
    const persisted = storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY) ?? '';
    assert.equal(persisted.includes(secret), false);
    assert.equal(persisted.includes('#code='), false);
    ctrl.dispose();
  });

  it('holds unconsumed pairing code strictly in memory on unreachable Tailscale host and retries to origin confirm -> single exchange', async () => {
    const secret = 'Kp2_Lm3-Nq4Rs5Tu6Vw7Xy';
    assert.equal(DEFAULT_PAIR_TTL_MS, 300_000);
    const storage = new MemoryStorage();
    let clock = NOW;
    let reachable = false;
    let probeCalls = 0;
    let exchangeCalls = 0;
    let exchangedCode = '';
    const fetchUrls: string[] = [];
    const bridge = createFakeZoneABridge({
      storage,
      eventTarget: new EventTarget(),
      fetch: (async (url: string, init?: RequestInit) => {
        fetchUrls.push(url);
        if (url.endsWith('/api/auth/pair/exchange')) {
          exchangeCalls += 1;
          const body = JSON.parse(String(init?.body ?? '{}')) as { code?: string };
          exchangedCode = body.code ?? '';
          return jsonRes(200, {
            device_id: 'dev_retry',
            instance_id: INST_A,
            principal: 'human:owner',
            scopes: ['owner'],
            access_token: 'tok_a',
            refresh_token: 'tok_r',
          });
        }
        probeCalls += 1;
        if (!reachable) {
          throw new TypeError(`DNS lookup failed for https://box.tail1234.ts.net/imp/pair#code=${secret}`);
        }
        return jsonRes(200, makeHandshake({ base_path: '/imp' }));
      }) as typeof fetch,
    });
    const ctrl = new ZoneAController({ bridge, now: () => clock });
    await ctrl.boot();

    // Unreachable Tailscale host: never calls pair/exchange, never writes storage, never exposes secret in state.
    assert.equal(await ctrl.handlePairingUri(`https://box.tail1234.ts.net/imp/pair#code=${secret}`), false);
    assert.equal(probeCalls, 1);
    assert.equal(exchangeCalls, 0);
    assert.equal(fetchUrls.some((u) => u.includes('/api/auth/pair/exchange')), false);
    assert.equal(storage.writes, 0);
    assert.equal(ctrl.state.view, 'onboarding');
    assert.equal(ctrl.state.pendingConfirmation, null);
    const retry1 = ctrl.state.onboarding.tailscaleRetry;
    assert.ok(retry1);
    assert.equal(retry1.url.baseUrl, 'https://box.tail1234.ts.net/imp');
    assert.equal(retry1.url.hostKind, 'tailscale_dns');
    assert.equal(retry1.source, 'qr');
    assert.equal(retry1.codeKind, 'qr_secret');
    assert.equal(retry1.expiresAt, NOW + DEFAULT_PAIR_TTL_MS);
    assert.equal(retry1.retrying, false);
    assert.equal(JSON.stringify(ctrl.state).includes(secret), false);
    assert.equal(JSON.stringify(ctrl.state).includes('#code='), false);

    // Second failed retry keeps original expiresAt (never extends TTL) and still skips exchange/storage.
    clock += 60_000;
    assert.equal(await ctrl.retryTailscalePairing(), false);
    assert.equal(probeCalls, 2);
    assert.equal(exchangeCalls, 0);
    assert.equal(storage.writes, 0);
    assert.equal(ctrl.state.onboarding.tailscaleRetry?.expiresAt, NOW + DEFAULT_PAIR_TTL_MS);

    // Tailnet connects: Retry proceeds to mandatory origin confirmation (still 0 exchanges).
    reachable = true;
    clock += 30_000;
    assert.equal(await ctrl.retryTailscalePairing(), true);
    assert.equal(probeCalls, 3);
    assert.equal(exchangeCalls, 0);
    assert.equal(storage.writes, 0);
    assert.equal(ctrl.state.view, 'confirm_origin');
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    assert.equal(ctrl.state.pendingConfirmation?.baseUrl, 'https://box.tail1234.ts.net/imp');

    // Explicit confirm executes a single exchange with the preserved unconsumed code.
    const saved = await ctrl.confirmPairing('https://box.tail1234.ts.net/imp');
    assert.ok(saved);
    assert.equal(exchangeCalls, 1);
    assert.equal(exchangedCode, secret);
    assert.equal((storage.getItem(ZONE_A_REGISTRY_STORAGE_KEY) ?? '').includes(secret), false);
    ctrl.dispose();
  });

  it('supports 8-char & tailscale_cgnat retry, ignores TLS/non-Tailscale failures, and wipes held code on Cancel, host edit, or TTL expiry', async () => {
    const secret = 'Qr8_St9-Uv0Wx1Yz2Ab3Cd';
    const shortCode = 'K7M4-P9Q2';
    let clock = NOW;
    let mode: 'offline' | 'tls' | 'ok' | 'hang' = 'offline';
    let releaseHang: (() => void) | null = null;
    let probeCalls = 0;
    let exchangeCalls = 0;
    const storage = new MemoryStorage();
    const bridge = createFakeZoneABridge({
      storage,
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) => {
        probeCalls += 1;
        if (mode === 'hang') {
          await new Promise<void>((ok) => {
            releaseHang = ok;
          });
          return { status: 'ok', baseUrl, handshake: makeHandshake() };
        }
        if (mode === 'tls') {
          return { status: 'unreachable', baseUrl, error: 'TLS verification failed: bad cert', tlsFailed: true };
        }
        if (mode === 'ok') {
          return { status: 'ok', baseUrl, handshake: makeHandshake() };
        }
        return { status: 'unreachable', baseUrl, error: 'Connection timed out after 3000 ms.' };
      },
      onExchange: async () => {
        exchangeCalls += 1;
        throw new Error('must not exchange');
      },
    });

    const ctrl = new ZoneAController({ bridge, now: () => clock });
    await ctrl.boot();

    // 1. 8-char code against Tailscale IPv6 ULA (tailscale_cgnat) holds in memory, then Cancel wipes immediately.
    ctrl.setUrlInput('fd7a:115c:a1e0::1');
    ctrl.setCodeInput('k7m4p9q2');
    assert.equal(await ctrl.prepareCodePairing(), false);
    assert.equal(ctrl.state.onboarding.tailscaleRetry?.url.hostKind, 'tailscale_cgnat');
    assert.equal(ctrl.state.onboarding.tailscaleRetry?.source, 'code');
    assert.equal(ctrl.state.onboarding.tailscaleRetry?.codeKind, 'short_code');
    assert.equal(JSON.stringify(ctrl.state).includes(shortCode), false);
    assert.equal(storage.writes, 0);

    ctrl.cancelTailscaleRetry();
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    assert.equal(ctrl.state.onboarding.codeInput, '');
    mode = 'ok';
    const probesAfterCancel = probeCalls;
    assert.equal(await ctrl.retryTailscalePairing(), false);
    assert.equal(probeCalls, probesAfterCancel);
    assert.equal(ctrl.state.pendingConfirmation, null);

    // 2. Mid-retry Cancel aborts in-flight probe and dedups concurrent Retry taps.
    mode = 'offline';
    assert.equal(await ctrl.handlePairingUri(`https://box.tail1234.ts.net/pair#code=${secret}`), false);
    mode = 'hang';
    const inflight = ctrl.retryTailscalePairing();
    assert.equal(ctrl.state.onboarding.tailscaleRetry?.retrying, true);
    assert.equal(await ctrl.retryTailscalePairing(), false);
    ctrl.cancelTailscaleRetry();
    releaseHang?.();
    assert.equal(await inflight, false);
    assert.equal(ctrl.state.view, 'onboarding');
    assert.equal(ctrl.state.pendingConfirmation, null);
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);

    // 3. Host edit scrubs the held code immediately (even if edited back to original host).
    mode = 'offline';
    assert.equal(await ctrl.handlePairingUri(`https://box.tail1234.ts.net/pair#code=${secret}`), false);
    assert.ok(ctrl.state.onboarding.tailscaleRetry);
    ctrl.setUrlInput('https://other.tail1234.ts.net');
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    ctrl.setUrlInput('https://box.tail1234.ts.net');
    mode = 'ok';
    const probesAfterEdit = probeCalls;
    assert.equal(await ctrl.retryTailscalePairing(), false);
    assert.equal(probeCalls, probesAfterEdit);

    // 4. TTL expiry (clock advance) scrubs code and emits code_expired without probing.
    mode = 'offline';
    assert.equal(
      await ctrl.handlePairingUri(
        `impromptu://pair?v=1&url=${encodeURIComponent('https://box.example.beta.tailscale.net')}&code=${secret}&iid=${INST_A}`,
      ),
      false,
    );
    assert.ok(ctrl.state.onboarding.tailscaleRetry);
    clock += DEFAULT_PAIR_TTL_MS;
    mode = 'ok';
    const probesBeforeExpiry = probeCalls;
    assert.equal(await ctrl.retryTailscalePairing(), false);
    assert.equal(probeCalls, probesBeforeExpiry);
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    assert.equal(ctrl.state.onboarding.pairErrorCode, 'code_expired');
    assert.equal(ctrl.state.pendingConfirmation, null);

    // 5. Real timer-driven TTL expiry scrubs automatically and notifies subscribers.
    const timedCtrl = new ZoneAController({ bridge, pairTtlMs: 25 });
    await timedCtrl.boot();
    mode = 'offline';
    const expiredSeen = new Promise<void>((ok) => {
      timedCtrl.subscribe((st) => {
        if (st.onboarding.tailscaleRetry === null && st.onboarding.pairErrorCode === 'code_expired') ok();
      });
    });
    assert.equal(await timedCtrl.handlePairingUri(`https://100.64.0.10/pair#code=${secret}`), false);
    assert.ok(timedCtrl.state.onboarding.tailscaleRetry);
    await expiredSeen;
    mode = 'ok';
    assert.equal(await timedCtrl.retryTailscalePairing(), false);
    timedCtrl.dispose();

    // 6. Legacy iid stays pinned across retry (mismatch fails closed and wipes held code).
    mode = 'offline';
    assert.equal(
      await ctrl.handlePairingUri(
        `impromptu://pair?v=1&url=${encodeURIComponent('https://box.tail1234.ts.net')}&code=${secret}&iid=${INST_B}`,
      ),
      false,
    );
    assert.ok(ctrl.state.onboarding.tailscaleRetry);
    mode = 'ok';
    assert.equal(await ctrl.retryTailscalePairing(), false);
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    assert.equal(ctrl.state.onboarding.pairErrorCode, 'identity_mismatch');
    assert.equal(ctrl.state.pendingConfirmation, null);

    // 7. Editing code input or navigating away wipes the held code immediately.
    mode = 'offline';
    assert.equal(await ctrl.handlePairingUri(`https://box.tail1234.ts.net/pair#code=${secret}`), false);
    assert.ok(ctrl.state.onboarding.tailscaleRetry);
    ctrl.setCodeInput('A');
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    assert.equal(await ctrl.handlePairingUri(`https://box.tail1234.ts.net/pair#code=${secret}`), false);
    assert.ok(ctrl.state.onboarding.tailscaleRetry);
    ctrl.showSettings();
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    ctrl.showAddServer();

    // 8. TLS failure on Tailscale host and unreachable non-Tailscale host do not enter tailscaleRetry.
    mode = 'tls';
    assert.equal(await ctrl.handlePairingUri(`https://box.tail1234.ts.net/pair#code=${secret}`), false);
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);
    assert.equal(ctrl.state.onboarding.probe.kind, 'unreachable');
    if (ctrl.state.onboarding.probe.kind === 'unreachable') {
      assert.equal(ctrl.state.onboarding.probe.tlsFailed, true);
    }

    mode = 'offline';
    assert.equal(await ctrl.handlePairingUri(`https://public.example.com/pair#code=${secret}`), false);
    assert.equal(ctrl.state.onboarding.tailscaleRetry, null);

    assert.equal(exchangeCalls, 0);
    assert.equal(storage.writes, 0);
    ctrl.dispose();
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
    assert.equal(createZoneAHostBridge({ handler: null }).kind, 'unavailable');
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
    const bridge = createFakeZoneABridge({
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
    const bridge = createFakeZoneABridge({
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

describe('Protocol-skew matrix ([1, 2]) & loop-free offline fallback', () => {
  it('evaluates the full protocol-skew matrix and blocks incompatible instance.open', async () => {
    assert.equal(APP_MIN_PROTO, 1);
    assert.equal(APP_MAX_PROTO, 2);
    assert.deepEqual(evaluateProtocolCompatibility({ protocol_version: 1, min_protocol_version: 1 }), {
      status: 'compatible',
      negotiatedVersion: 1,
    });
    assert.deepEqual(evaluateProtocolCompatibility({ protocol_version: 2, min_protocol_version: 1 }), {
      status: 'compatible',
      negotiatedVersion: 2,
    });
    assert.deepEqual(evaluateProtocolCompatibility({ protocol_version: 2, min_protocol_version: 2 }), {
      status: 'compatible',
      negotiatedVersion: 2,
    });
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 0, min_protocol_version: 0 }).status, 'server_too_old');
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 3, min_protocol_version: 3 }).status, 'server_too_new');
    assert.equal(evaluateProtocolCompatibility({ protocol_version: 1, min_protocol_version: 2 }).status, 'invalid_range');

    for (const [proto, minProto] of [
      [0, 0],
      [3, 3],
      [1, 2],
    ] as const) {
      let openCalls = 0;
      const bridge = createFakeZoneABridge({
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
    const bridge = createFakeZoneABridge({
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

  it('preserves Tailscale credentials, queued outbox, and SSE Last-Event-ID across roaming disconnect and reconnect', async () => {
    const { createFetchEventSource } = await import('@imp/core/host/client');
    let online = true;
    let revokes = 0;
    let wipes = 0;
    let exchanges = 0;
    const opens: Array<{ mode: string; hasCredential: boolean }> = [];
    const initial = makeRegistry(
      [
        makeSavedInstance({
          base_url: 'https://box.tail1234.ts.net',
          offline_shell: makeOfflineShell(),
          queued_outbox_count: 2,
        }),
      ],
      PAIR_A,
    );
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A],
      eventTarget: new EventTarget(),
      onProbe: async ({ baseUrl }) =>
        online
          ? { status: 'ok', baseUrl, handshake: makeHandshake() }
          : { status: 'unreachable', baseUrl, error: 'Network path changed (tailnet reconnecting)' },
      onOpenInstance: async (args, ctx) => {
        opens.push({ mode: args.mode ?? 'auto', hasCredential: ctx.hasCredential });
        return { state: args.mode === 'offline' ? 'opened_offline' : 'opened_online' };
      },
      onExchange: async () => {
        exchanges += 1;
        throw new Error('roaming reconnect must not re-pair');
      },
      onRevoke: async () => {
        revokes += 1;
        return true;
      },
      onWipePartition: () => {
        wipes += 1;
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();
    assert.equal(ctrl.state.statuses[PAIR_A], 'Connected');
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_A]);

    // Roaming drop (Wi-Fi -> cellular / tunnel switch): status becomes Offline, never Re-pair required.
    online = false;
    await ctrl.refreshStatuses();
    assert.equal(ctrl.state.statuses[PAIR_A], 'Offline');
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_A]);

    await ctrl.openInstance(PAIR_A);
    assert.equal(ctrl.state.openedMode, 'offline');
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_A]);
    assert.equal(ctrl.state.registry.instances[0]!.queued_outbox_count, 2);

    // Even after a transient network fallback to Zone A, credentials and outbox remain intact.
    await ctrl.handleNativeEvent({
      type: 'instance_fallback',
      pairingId: PAIR_A,
      reason: 'Network connection lost while roaming.',
      registry: ctrl.state.registry,
    });
    assert.equal(ctrl.state.statusCard?.kind, 'offline');
    assert.equal(ctrl.state.statuses[PAIR_A], 'Offline');
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_A]);

    // Tunnel returns: reconnects online with existing credential and zero wipe/revoke/re-pair.
    online = true;
    await ctrl.retryStatusCard();
    assert.equal(ctrl.state.statuses[PAIR_A], 'Connected');
    assert.equal(ctrl.state.openedMode, 'online');
    assert.deepEqual(ctrl.state.credentialPairingIds, [PAIR_A]);
    assert.equal(ctrl.state.registry.instances[0]!.queued_outbox_count, 2);
    assert.deepEqual(opens, [
      { mode: 'online', hasCredential: true },
      { mode: 'offline', hasCredential: true },
      { mode: 'online', hasCredential: true },
    ]);
    assert.equal(revokes, 0);
    assert.equal(wipes, 0);
    assert.equal(exchanges, 0);

    // SSE stream drop across roaming resumes with Last-Event-ID.
    const seenLastIds: Array<string | null> = [];
    const received: string[] = [];
    const enc = new TextEncoder();
    const ac = new AbortController();
    let sseAttempt = 0;
    const resumed = new Promise<void>((ok) => {
      const es = createFetchEventSource(
        async (init) => {
          sseAttempt += 1;
          const hdrs = init.headers as Record<string, string> | undefined;
          seenLastIds.push(hdrs?.['Last-Event-ID'] ?? null);
          if (sseAttempt === 1) {
            let sentFirst = false;
            return new Response(
              new ReadableStream<Uint8Array>({
                pull(c) {
                  if (!sentFirst) {
                    sentFirst = true;
                    c.enqueue(enc.encode('id: 42\ndata: first\n\n'));
                    return;
                  }
                  c.error(new TypeError('roaming socket reset'));
                },
              }),
              { status: 200, headers: { 'content-type': 'text/event-stream' } },
            );
          }
          return new Response(
            new ReadableStream<Uint8Array>({
              start(c) {
                c.enqueue(enc.encode('id: 43\ndata: second\n\n'));
                c.close();
              },
            }),
            { status: 200, headers: { 'content-type': 'text/event-stream' } },
          );
        },
        { retryMs: 5, maxRetryMs: 10, signal: ac.signal },
      );
      es.addEventListener('message', (ev) => {
        received.push(`${ev.lastEventId}:${String(ev.data)}`);
        if (received.length === 2) {
          es.close();
          ac.abort();
          ok();
        }
      });
    });
    await resumed;
    assert.deepEqual(seenLastIds, [null, '42']);
    assert.deepEqual(received, ['42:first', '43:second']);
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
    const bridge = createFakeZoneABridge({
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

  it('retires Try Demo ops/events and fails closed on createUnavailableZoneABridge with zero fake success', async () => {
    assert.equal(existsSync(resolve(MOBILE_DIR, 'src/demo.ts')), false, 'legacy bespoke demo.ts must stay deleted');
    assert.equal(
      existsSync(resolve(MOBILE_DIR, 'ios/App/EmbeddedDemoServer.swift')),
      false,
      'retired EmbeddedDemoServer.swift must stay deleted',
    );
    assert.equal(parseZoneANativeEvent({ type: 'demo_exited' }), null);
    const hbMod = await import('../src/host_bridge.ts');
    assert.equal('createFallbackZoneABridge' in hbMod, false, 'production host_bridge must not export fake fallback');

    const unavailable = createUnavailableZoneABridge({ eventTarget: new EventTarget() });
    assert.equal(Object.isFrozen(unavailable), true);
    assert.equal(unavailable.kind, 'unavailable');
    assert.deepEqual(await unavailable.loadRegistry(), {
      registry: createEmptyRegistry(),
      credentialPairingIds: [],
    });
    assert.deepEqual(await unavailable.getUiBundleStatus(), {
      activeSource: 'bundled',
      activeVersion: 'bundled',
      bundledVersion: 'bundled',
      pinnedToBundled: true,
    });

    const expectUnavailable = async (fn: () => Promise<unknown>, label: string): Promise<void> => {
      await assert.rejects(
        fn,
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'host_unavailable',
        `${label} must reject with host_unavailable`,
      );
    };
    await expectUnavailable(() => unavailable.saveRegistry(createEmptyRegistry()), 'registry.save');
    await expectUnavailable(() => unavailable.probeServer({ baseUrl: 'https://imp.example.ts.net' }), 'server.probe');
    await expectUnavailable(() => unavailable.scanQr(), 'pair.scanQr');
    await expectUnavailable(
      () => unavailable.exchangePair({
        pairingId: PAIR_A,
        baseUrl: 'https://imp.example.ts.net',
        expectedInstanceId: INST_A,
        code: 'K7M4-P9Q2',
        deviceLabel: 'Phone',
      }),
      'pair.exchange',
    );
    await expectUnavailable(() => unavailable.openInstance({ pairingId: PAIR_A, mode: 'auto' }), 'instance.open');
    await expectUnavailable(() => unavailable.disconnectInstance(PAIR_A), 'instance.disconnect');
    await expectUnavailable(() => unavailable.setInstancePushMode(PAIR_A, 'e2ee'), 'instance.setPushMode');
    await expectUnavailable(() => unavailable.wipeInstanceSpace(PAIR_A, 'team-core'), 'instance.wipeSpacePartition');
    await expectUnavailable(() => unavailable.openSso({ baseUrl: 'https://imp.example.ts.net' }), 'auth.openSso');
    await expectUnavailable(() => unavailable.openExternal('https://example.com'), 'system.openExternal');
    await expectUnavailable(() => unavailable.reportIssue({ summary: 'bug' }), 'system.reportIssue');
    await expectUnavailable(() => unavailable.unlockBiometric('Unlock'), 'biometric.unlock');
    await expectUnavailable(() => unavailable.checkUiBundle(), 'uiBundle.check');
    await expectUnavailable(() => unavailable.applyUiBundle(), 'uiBundle.apply');
    await expectUnavailable(() => unavailable.setUiBundlePinned(false), 'uiBundle.setPinned');
    await expectUnavailable(() => unavailable.resetUiBundle(), 'uiBundle.reset');

    const rawCall = unavailable.call as (op: string, args: Record<string, unknown>) => Promise<unknown>;
    for (const retiredOp of ['demo.open', 'demo.reset', 'demo.exit']) {
      await assert.rejects(
        () => rawCall(retiredOp, {}),
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_envelope',
        `${retiredOp} must be rejected as unknown op`,
      );
    }

    // Controller surfaces honest failure without unhandled rejections or mutating prefs.
    const ctrl = new ZoneAController({ bridge: unavailable, now: () => NOW });
    await ctrl.boot();
    assert.equal(ctrl.state.view, 'onboarding');
    assert.equal(ctrl.state.bridgeKind, 'unavailable');
    assert.equal(await ctrl.reportIssue({ summary: 'bug' }), false);
    assert.equal(ctrl.state.notice?.tone, 'warning');
    assert.equal(await ctrl.openSso({ baseUrl: 'https://imp.example.ts.net', oidc: true }), false);
    assert.equal(ctrl.state.notice?.tone, 'warning');
    assert.equal(await ctrl.unlockBiometric('Unlock'), false);
    assert.equal(ctrl.state.view, 'locked');
    const prevTheme = ctrl.state.registry.prefs.theme;
    await ctrl.updatePrefs({ theme: prevTheme === 'dark' ? 'light' : 'dark' });
    assert.equal(ctrl.state.registry.prefs.theme, prevTheme);
    ctrl.dispose();

    // Aligned forbidden Tier-1 cookie keys in registry + bridge envelope validator.
    for (const key of ['imp_ui_session', 'imp_ui_device', '__Host-imp_ui_session', '__Host-imp_ui_device']) {
      assert.throws(() => validateBridgeJson({ [key]: 'secret' }, 'test', { rejectTier1: true }));
    }

    // Cloud Mode B HTTPS `/?pair=<token>` pairing URI parity + secret scrubbing.
    const tok = 'AbCdEfGhIjKlMnOpQrStUv';
    assert.equal(isPairingUriCandidate(`https://cloud.example.com/?pair=${tok}`), true);
    assert.equal(isPairingUriCandidate(`http://cloud.example.com/?pair=${tok}`), true);
    const parsedRoot = parsePairingUri(`https://cloud.example.com/?pair=${tok}`);
    assert.equal(parsedRoot.ok, true);
    if (parsedRoot.ok) {
      assert.equal(parsedRoot.value.url.baseUrl, 'https://cloud.example.com');
      assert.equal(parsedRoot.value.code, tok);
      assert.equal(parsedRoot.value.codeKind, 'qr_secret');
      assert.equal(parsedRoot.value.expectedInstanceId, null);
    }
    const parsedSub = parsePairingUri(`https://cloud.example.com/imp/?pair=${tok}`);
    assert.equal(parsedSub.ok, true);
    if (parsedSub.ok) {
      assert.equal(parsedSub.value.url.baseUrl, 'https://cloud.example.com/imp');
    }
    for (const bad of [
      `http://cloud.example.com/?pair=${tok}`,
      `http://127.0.0.1:8080/?pair=${tok}`,
      'https://cloud.example.com/?pair=short',
      `https://cloud.example.com/?pair=${tok}&extra=1`,
      `https://cloud.example.com/?pair=${tok}#frag`,
      `https://cloud.example.com/pair?pair=${tok}`,
      `https://cloud.example.com/pair?code=${tok}`,
      `https://cloud.example.com/imp//?pair=${tok}`,
      `https://user:pass@cloud.example.com/?pair=${tok}`,
    ]) {
      const res = parsePairingUri(bad);
      assert.equal(res.ok, false, `expected reject for ${bad}`);
      if (!res.ok) assert.equal(res.error.includes(tok), false, 'error must not echo pairing token');
    }
    assert.equal(
      scrubPairingSecrets(`open https://cloud.example.com/?pair=${tok} and #pair=${tok}`),
      'open https://cloud.example.com/?pair=[redacted] and #[redacted]',
    );
  });

  it('enforces fail-closed live UI hot-reload (Guideline 2.5.2 allowlist, SHA-256, Ed25519, 4s boot watchdog, rollback, quarantine, pin/reset)', async () => {
    // Interpreted-asset allowlist (Apple Guideline 2.5.2) + traversal guard.
    assert.equal(isAllowedUiBundlePath('ui/dist/theme.css'), true);
    assert.equal(isAllowedUiBundlePath('www/index.html'), true);
    assert.equal(isAllowedUiBundlePath('www/zone-a/app.js'), true);
    assert.equal(isAllowedUiBundlePath('plugins/swarm/ui/dist/feed.js'), true);
    assert.equal(isAllowedUiBundlePath('plugins/tasks/plugin.toml'), true);
    for (const bad of [
      '../ui/dist/theme.css',
      'www/../evil.js',
      'www/zone-a/module.wasm',
      'ui/dist/.env',
      'ui/dist/module.wasm',
      'ui/dist/libnative.dylib',
      'ui/dist/helper.sh',
      'ui/dist/code.js.map',
      'plugins/swarm/bin/swarm',
      'clients/mobile/dist/main.js',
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

    const bridge = createFakeZoneABridge({
      onUiBundleCheck: async () => ({
        outcome: 'updated',
        status: {
          activeSource: 'hot_reload',
          activeVersion: 'v2-live',
          bundledVersion: 'v1-bundled',
          pinnedToBundled: false,
        },
      }),
    });
    const rawCheck = bridge.checkUiBundle as unknown as (args: unknown) => Promise<unknown>;
    await assert.rejects(() => rawCheck({ manifestUrl: 'http://insecure.example/ui-bundle-manifest.json' }));
    await assert.rejects(() => rawCheck({ manifestUrl: 'https://paired.example.com/ui-bundle-manifest.json' }));
    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();
    const checked = await ctrl.checkUiBundle();
    assert.equal(checked?.outcome, 'updated');
    assert.equal(ctrl.state.uiBundle?.activeVersion, 'v2-live');
    await ctrl.setUiBundlePinned(true);
    assert.equal(ctrl.state.uiBundle?.pinnedToBundled, true);
    await ctrl.resetUiBundle();
    assert.equal(ctrl.state.uiBundle?.activeSource, 'bundled');
    ctrl.dispose();
  });

  it('surfaces staged pendingUpdateVersion, enforces 30s cooldown parity, and applies via uiBundle.apply', async () => {
    assert.equal(UI_BUNDLE_AUTO_CHECK_MIN_INTERVAL_MS, 30_000);

    // Default fallback adapter supports uiBundle.apply with full parity and no Tier 1 keys.
    const defaultFallback = createFakeZoneABridge();
    assert.equal(Object.isFrozen(defaultFallback), true);
    const defaultApplied = await defaultFallback.applyUiBundle();
    assert.deepEqual(defaultApplied, {
      activeSource: 'bundled',
      activeVersion: 'bundled',
      bundledVersion: 'bundled',
      pinnedToBundled: false,
    });
    assert.equal(Object.isFrozen(defaultApplied), true);
    await defaultFallback.setUiBundlePinned(true);
    assert.equal((await defaultFallback.applyUiBundle()).pinnedToBundled, true);

    // WebKit bridge preserves valid pendingUpdateVersion, forwards uiBundle.apply envelope,
    // and rejects malformed pendingUpdateVersion or Tier 1 secret keys fail-closed.
    const sent: ZoneARequestEnvelope[] = [];
    let nextReply: unknown = null;
    const wkBridge = createWebKitZoneABridge({
      postMessage: async (msg: unknown) => {
        sent.push(msg as ZoneARequestEnvelope);
        return nextReply;
      },
    });

    nextReply = {
      activeSource: 'bundled',
      activeVersion: 'v1-bundled',
      bundledVersion: 'v1-bundled',
      pinnedToBundled: false,
      pendingUpdateVersion: 'v2-staged',
    };
    const stagedStatus = await wkBridge.getUiBundleStatus();
    assert.equal(stagedStatus.pendingUpdateVersion, 'v2-staged');
    assert.equal(Object.isFrozen(stagedStatus), true);

    nextReply = {
      activeSource: 'hot_reload',
      activeVersion: 'v2-staged',
      bundledVersion: 'v1-bundled',
      pinnedToBundled: false,
    };
    const wkApplied = await wkBridge.applyUiBundle();
    assert.equal(wkApplied.activeVersion, 'v2-staged');
    assert.equal(wkApplied.pendingUpdateVersion, undefined);
    const lastEnv = sent[sent.length - 1]!;
    assert.equal(lastEnv.op, 'uiBundle.apply');
    assert.deepEqual(lastEnv.args, {});

    for (const badPending of ['../evil', 'v1..v2', '', 'v2/slash', 42, null]) {
      nextReply = {
        activeSource: 'bundled',
        activeVersion: 'v1-bundled',
        bundledVersion: 'v1-bundled',
        pinnedToBundled: false,
        pendingUpdateVersion: badPending,
      };
      await assert.rejects(
        () => wkBridge.getUiBundleStatus(),
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_response',
        `expected invalid pendingUpdateVersion rejection for ${String(badPending)}`,
      );
      assert.equal(
        parseZoneANativeEvent({ type: 'ui_bundle_updated', status: nextReply }),
        null,
      );
    }

    nextReply = {
      activeSource: 'hot_reload',
      activeVersion: 'v2-staged',
      bundledVersion: 'v1-bundled',
      pinnedToBundled: false,
      access_token: 'must-never-cross-bridge',
    };
    await assert.rejects(
      () => wkBridge.applyUiBundle(),
      (err: unknown) => err instanceof ZoneABridgeError && err.code === 'token_leak_rejected',
    );

    // ZoneAController reports honest staged notices (both initial 'updated' and 304 'up_to_date'),
    // updates on native ui_bundle_updated events, and activates in 1 tap via applyUiBundle().
    const events = new EventTarget();
    let checkCount = 0;
    let applyMode: 'ok' | 'noop' | 'pinned' | 'fail' = 'ok';
    let releaseApply: (() => void) | null = null;
    const bridge = createFakeZoneABridge({
      eventTarget: events,
      onUiBundleCheck: async () => {
        checkCount += 1;
        return {
          outcome: checkCount === 1 ? 'updated' : 'up_to_date',
          status: {
            activeSource: 'bundled',
            activeVersion: 'v1-bundled',
            bundledVersion: 'v1-bundled',
            pinnedToBundled: false,
            pendingUpdateVersion: 'v2-staged',
          },
        };
      },
      onUiBundleApply: async () => {
        if (applyMode === 'ok') {
          await new Promise<void>((resolve) => {
            releaseApply = resolve;
          });
          return {
            activeSource: 'hot_reload',
            activeVersion: 'v2-staged',
            bundledVersion: 'v1-bundled',
            pinnedToBundled: false,
          };
        }
        if (applyMode === 'pinned') {
          return {
            activeSource: 'bundled',
            activeVersion: 'v1-bundled',
            bundledVersion: 'v1-bundled',
            pinnedToBundled: true,
          };
        }
        if (applyMode === 'fail') {
          throw new ZoneABridgeError('bridge_error', 'UI bundle integrity verification failed.');
        }
        return {
          activeSource: 'hot_reload',
          activeVersion: 'v2-staged',
          bundledVersion: 'v1-bundled',
          pinnedToBundled: false,
        };
      },
    });

    const ctrl = new ZoneAController({ bridge, now: () => NOW });
    await ctrl.boot();

    const firstCheck = await ctrl.checkUiBundle();
    assert.equal(firstCheck?.outcome, 'updated');
    assert.equal(ctrl.state.uiBundle?.activeVersion, 'v1-bundled');
    assert.equal(ctrl.state.uiBundle?.pendingUpdateVersion, 'v2-staged');
    assert.equal(ctrl.state.notice?.message, 'UI update v2-staged is ready — tap Update UI to reload.');

    // HTTP 304 conditional check while v2-staged is still pending must not claim up-to-date.
    const secondCheck = await ctrl.checkUiBundle();
    assert.equal(secondCheck?.outcome, 'up_to_date');
    assert.equal(ctrl.state.notice?.message, 'UI update v2-staged is ready — tap Update UI to reload.');

    // 1-tap apply guards against concurrent double-taps and promotes activeVersion.
    const pendingApply = ctrl.applyUiBundle();
    assert.equal(ctrl.state.uiBundleBusy, true);
    assert.equal(await ctrl.applyUiBundle(), null);
    assert.ok(releaseApply);
    (releaseApply as () => void)();
    const applied = await pendingApply;
    assert.equal(applied?.activeVersion, 'v2-staged');
    assert.equal(ctrl.state.uiBundleBusy, false);
    assert.equal(ctrl.state.uiBundle?.pendingUpdateVersion, undefined);
    assert.equal(ctrl.state.notice?.message, 'Updated Impromptu UI to v2-staged.');

    applyMode = 'noop';
    await ctrl.applyUiBundle();
    assert.equal(ctrl.state.notice?.message, 'Impromptu UI is up to date (v2-staged).');

    // Out-of-band foreground check event hydrates pendingUpdateVersion.
    events.dispatchEvent(new CustomEvent(ZONE_A_EVENT_NAME, {
      detail: {
        type: 'ui_bundle_updated',
        status: {
          activeSource: 'hot_reload',
          activeVersion: 'v2-staged',
          bundledVersion: 'v1-bundled',
          pinnedToBundled: false,
          pendingUpdateVersion: 'v3-staged',
        },
      },
    }));
    assert.equal(ctrl.state.uiBundle?.pendingUpdateVersion, 'v3-staged');

    applyMode = 'fail';
    assert.equal(await ctrl.applyUiBundle(), null);
    assert.equal(ctrl.state.notice?.tone, 'danger');
    assert.equal(ctrl.state.notice?.message, 'UI bundle integrity verification failed.');

    applyMode = 'pinned';
    await ctrl.applyUiBundle();
    assert.equal(ctrl.state.notice?.message, 'Pinned to bundled UI (v1-bundled).');
    ctrl.dispose();
  });
});

describe('sync_web.sh determinism & clients/mobile/src token/primitive purity', () => {
  it('stages index.html, hashed assets, and optional clients/web/dist/shell.html deterministically without plugin-assets', () => {
    const tmp = mkdtempSync(join(tmpdir(), 'imp-mobile-sync-'));
    try {
      const sha = (s: string): string => createHash('sha256').update(s).digest('hex');
      const themeCss = '@layer tokens { :root { --imp-bg: white; } }\n';
      const themeJs = 'export const setTheme = () => {};\n';
      const hash = '0123456789abcdef';
      mkdirSync(join(tmp, 'clients/web/dist'), { recursive: true });
      mkdirSync(join(tmp, 'clients/web/theme/dist'), { recursive: true });
      mkdirSync(join(tmp, 'packages/workbench/ui/dist'), { recursive: true });
      mkdirSync(join(tmp, 'clients/mobile/dist'), { recursive: true });
      writeFileSync(join(tmp, 'clients/web/dist/theme.css'), themeCss);
      writeFileSync(join(tmp, 'clients/web/theme/dist/index.js'), themeJs);
      writeFileSync(join(tmp, 'clients/web/dist/shell.html'), '<!doctype html><title>Static Shell</title>\n');
      writeFileSync(
        join(tmp, 'clients/web/dist/asset_manifest.json'),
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
        join(tmp, 'clients/web/dist/embedded_assets.in'),
        '&[\n' +
          '  EmbeddedUiAsset { path: "ui/theme.css", bytes: include_bytes!("theme.css") },\n' +
          '  EmbeddedUiAsset { path: "ui/theme/index.js", bytes: include_bytes!("../theme/dist/index.js") },\n' +
          ']\n',
      );
      writeFileSync(join(tmp, 'packages/workbench/ui/dist/index.js'), 'export const wb = 1;\n');
      writeFileSync(join(tmp, 'clients/mobile/dist/main.js'), 'export {};\n');
      writeFileSync(join(tmp, 'clients/mobile/dist/zone_a.css'), '@layer widgets {}\n');

      const script = resolve(MOBILE_DIR, 'scripts/sync_web.sh');
      const run1 = spawnSync('bash', [script, '--root', tmp, '--skip-build'], { encoding: 'utf8' });
      assert.equal(run1.status, 0, run1.stderr);
      const manifest1 = readFileSync(join(tmp, 'clients/mobile/www/sync_manifest.json'), 'utf8');
      const parsed = JSON.parse(manifest1) as {
        has_shell_html: boolean;
        files: Record<string, unknown>;
        plugins?: unknown;
      };
      assert.equal(parsed.has_shell_html, true);
      assert.equal(parsed.plugins, undefined);
      assert.equal(
        Object.keys(parsed.files).some((k) => k.startsWith('plugin-assets/')),
        false,
        'Zone A www/ must not bundle unused plugin-assets/*',
      );
      assert.equal(
        readFileSync(join(tmp, 'clients/mobile/www/shell.html'), 'utf8'),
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
      const idx = readFileSync(join(tmp, 'clients/mobile/www/index.html'), 'utf8');
      const wantHtml =
        themeMeta.default_color_scheme === 'system'
          ? `<html lang="en" data-theme="${themeMeta.default_theme_id}">`
          : `<html lang="en" data-theme="${themeMeta.default_theme_id}" data-scheme="${themeMeta.default_color_scheme}">`;
      assert.ok(idx.includes(wantHtml), `expected ${wantHtml} in index.html`);
      assert.match(idx, /name="viewport" content="[^"]*viewport-fit=cover/);
      assert.ok(idx.includes(`name="color-scheme" content="${themeMeta.color_scheme_meta}"`));
      assert.ok(idx.includes(`name="theme-color" content="${themeMeta.default_theme_color}"`));
      assert.ok(idx.includes('<link rel="icon" type="image/svg+xml" href="./icon.svg">'));
      assert.equal(readFileSync(join(tmp, 'clients/mobile/www/icon.svg'), 'utf8'), themeMeta.logo.svg);
      assert.match(idx, /type="importmap"/);
      assert.match(idx, new RegExp(`\\./assets/${hash}/ui/theme/index\\.js`));
      assert.match(idx, /Content-Security-Policy/);

      const chk = spawnSync('bash', [script, '--root', tmp, '--skip-build', '--check'], { encoding: 'utf8' });
      assert.equal(chk.status, 0, chk.stderr);
    } finally {
      rmSync(tmp, { recursive: true, force: true });
    }
  });

  it('uses only semantic --imp-* tokens, safe-area insets, and zero raw <select> in clients/mobile/src/', () => {
    const css = readFileSync(resolve(MOBILE_DIR, 'src/zone_a.css'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, 'no raw #hex colors in zone_a.css');
    assert.equal(/\b(?:rgba?|hsla?|oklch|oklab)\s*\(/i.test(css), false, 'no raw color functions in zone_a.css');
    assert.equal(/!important/.test(css), false, 'no !important in zone_a.css');
    assert.equal(/--_scale-/.test(css), false, 'no private --_scale-* tokens in zone_a.css');
    assert.doesNotMatch(css, /env\(\s*safe-area-inset-/i, 'zone_a.css must use canonical --imp-inset-* tokens, not raw env()');
    for (const side of ['bottom', 'left', 'right']) {
      assert.match(css, new RegExp(`var\\(--imp-inset-${side}`));
    }
    const tokensCss = readFileSync(resolve(MOBILE_DIR, '../web/theme/tokens.css'), 'utf8');
    for (const side of ['top', 'right', 'bottom', 'left']) {
      assert.match(tokensCss, new RegExp(`--imp-inset-${side}:\\s*env\\(safe-area-inset-${side}`));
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
      assert.equal(/from\s+['"][^'"]*(?:packages|plugins)\//.test(src), false, `cross-plugin import in ${name}`);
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
    const bridgeSwift = readFileSync(resolve(MOBILE_DIR, 'ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift'), 'utf8');
    assert.equal(rootVc.includes('zoneASafeAreaSyncScript'), false, 'RootViewController must let CSS env(safe-area-inset-*) own Zone A insets');
    assert.equal(bridgeSwift.includes('zoneASafeAreaSyncScript'), false, 'BridgeEnvelope must not ship a Zone A safe-area injection script');
    assert.equal(bridgeSwift.includes('--imp-inset-'), false, 'BridgeEnvelope must not inject --imp-inset-* CSS overrides');
    assert.equal(
      /\bescapeButton\b/.test(rootVc),
      false,
      'RootViewController must not float a native escapeButton over real Workbench topbar actions',
    );
    assert.match(
      rootVc,
      /UIScreenEdgePanGestureRecognizer/,
      'RootViewController must retain Zone A left-edge back gesture',
    );
    assert.equal(
      /UIScreenEdgePanGestureRecognizer\([^)]*handleEscapeEdgePan/.test(rootVc),
      false,
      'Zone B must not attach a 1-finger UIScreenEdgePanGestureRecognizer that hijacks swipe-back to Servers',
    );
    assert.match(
      rootVc,
      /escapePan\.minimumNumberOfTouches\s*=\s*2/,
      'RootViewController must retain a non-spoofable 2-finger native left-edge escape gesture on Zone B',
    );
    assert.match(
      rootVc,
      /override\s+func\s+accessibilityPerformEscape\(\)\s*->\s*Bool/,
      'RootViewController must support VoiceOver accessibilityPerformEscape back to Zone A',
    );
    assert.match(
      rootVc,
      /instanceManager\.goBackInActiveSlot\(\)/,
      'accessibilityPerformEscape must step back inside Zone B history before exiting to Zone A',
    );
    assert.equal(
      /listCredentialPairingIds\(\)\)\s*\?\?\s*\[\]/.test(rootVc),
      false,
      'emitRegistryUpdated must never synthesize [] on a transient Keychain error',
    );
    const ivmSwift = readFileSync(resolve(MOBILE_DIR, 'ios/App/InstanceViewManager.swift'), 'utf8');
    assert.match(
      ivmSwift,
      /allowsBackForwardNavigationGestures:\s*true/,
      'Zone B WKWebView must enable native allowsBackForwardNavigationGestures',
    );
    assert.equal(existsSync(resolve(MOBILE_DIR, 'ios/App/EmbeddedDemoServer.swift')), false, 'EmbeddedDemoServer.swift must stay deleted');
    const shellSwift = readFileSync(resolve(MOBILE_DIR, 'ios/App/WebViewShell.swift'), 'utf8');
    assert.match(shellSwift, /removeScriptMessageHandler/, 'WebViewShell.teardown must remove script message handlers');
    assert.match(shellSwift, /WKDownloadDelegate/, 'WebViewShell must provide shared WKDownloadDelegate');
    assert.match(shellSwift, /allowsInlineMediaPlayback\s*=\s*true/, 'WebViewShell must enable inline media playback');
    assert.match(shellSwift, /ignoresViewportScaleLimits\s*=\s*true/, 'WebViewShell must preserve user pinch-zoom alongside iOS maximum-scale=1 focus-zoom suppression');
    const constantsSwift = readFileSync(resolve(MOBILE_DIR, 'ios/Sources/ImpromptuIOSCore/Constants.swift'), 'utf8');
    const demoCapsMatch = constantsSwift.match(/impHostDemoCapabilities:\s*\[String\]\s*=\s*\[([\s\S]*?)\]/);
    assert.ok(demoCapsMatch, 'Constants.swift must declare impHostDemoCapabilities');
    assert.equal(/insets\.v1|haptics\.v1/.test(demoCapsMatch[1]), false, 'retired insets.v1/haptics.v1 must stay absent');
    assert.match(demoCapsMatch[1], /"status_bar\.v1"/);
    assert.match(demoCapsMatch[1], /"switcher\.v1"/);
    assert.equal(/auth\.session_v1|offline\.shell_warm_v1/.test(demoCapsMatch[1]), false);
    const fullCapsMatch = constantsSwift.match(/impHostCapabilities:\s*\[String\]\s*=\s*\[([\s\S]*?)\]/);
    assert.ok(fullCapsMatch, 'Constants.swift must declare impHostCapabilities');
    assert.match(fullCapsMatch[1], /"status_bar\.v1"/);
    assert.match(shellSwift, /scrollView\.keyboardDismissMode\s*=\s*\.interactive/, 'WebViewShell must set interactive keyboard dismiss');
    assert.match(shellSwift, /scrollView\.contentInsetAdjustmentBehavior\s*=\s*\.never/, 'WebViewShell must pin WKWebView edge-to-edge');
    assert.match(shellSwift, /scrollView\.bounces\s*=\s*false/, 'WebViewShell must disable outer WKWebView scrollView bounce');
    assert.match(shellSwift, /underPageBackgroundColor\s*=/, 'WebViewShell must sync underPageBackgroundColor to prevent flash');
    for (const swiftFile of ['RootViewController.swift', 'InstanceViewManager.swift']) {
      const swiftSrc = readFileSync(resolve(MOBILE_DIR, 'ios/App', swiftFile), 'utf8');
      assert.match(swiftSrc, /WebViewShell\.makeWebView\(/, `${swiftFile} must construct WKWebView via WebViewShell`);
      assert.match(swiftSrc, /WebViewShell\.applySurfaceColor\(/, `${swiftFile} must sync surface color via WebViewShell`);
    }
    const instanceSwift = readFileSync(resolve(MOBILE_DIR, 'ios/App/InstanceViewManager.swift'), 'utf8');
    assert.match(instanceSwift, /case let \.statusBarSetStyle\(appearance\):/);
    assert.equal(instanceSwift.includes('updateInsets('), false, 'Zone B must let CSS env(safe-area-inset-*) own insets without native updateInsets');
    assert.match(instanceSwift, /if activePairingId == slot\.pairingId\s*\{\s*delegate\?\.instanceViewManager\(self, didUpdateStatusBar:/);
    assert.match(instanceSwift, /impHostDemoCapabilities/, 'Debug live-host slot must scope ImpHost to demo capabilities');
    assert.match(rootVc, /override func viewWillTransition\(to size: CGSize/);
    assert.match(rootVc, /registryStore\.load\(\)\.prefs\.theme/, 'RootViewController must load persisted theme before first paint');
    assert.match(rootVc, /activeZoneBStatusBar = nil/, 'RootViewController must clear Zone B status bar override on exit');
    assert.match(rootVc, /view\.window\?\.backgroundColor = zoneBContainer\.isHidden \? Self\.launchSurfaceColor : zoneBSurface/);
    assert.match(
      rootVc,
      /default: style = zoneATheme\.uiUserInterfaceStyle\s*\}\s*zoneAWebView\?\.overrideUserInterfaceStyle = style/,
      'Zone A must use its own theme unless an embedding Workbench supplies a scheme',
    );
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
    const uiBundleMod = await import('../src/ui_bundle.ts');
    const {
      DEFAULT_UI_BUNDLE_MANIFEST_URL,
      UI_BUNDLE_BOOT_TIMEOUT_MS,
      resolveUiBundleAssetUrl,
      resolveUiBundleChannelConfig,
    } = uiBundleMod;
    const expectedDefaultPub = '4e6c295d804eb771587d8c71366f4c627a9428dffdea19aa9abd433b223abb15';
    assert.equal(UI_BUNDLE_BOOT_TIMEOUT_MS, 4_000);
    assert.equal(
      (uiBundleMod as Record<string, unknown>)['DEFAULT_UI_BUNDLE_PUBLIC_KEY_HEX'],
      expectedDefaultPub,
    );
    assert.equal('pairedHostUiBundleManifestUrl' in uiBundleMod, false);
    const validPub = '047a07368b0740275e3c107582829c556834e44b57236b23e1988525729866be';

    // Absent or unexpanded $(...) build settings default to the pinned release-feed Ed25519 key.
    assert.deepEqual(resolveUiBundleChannelConfig({}), {
      defaultManifestUrl: DEFAULT_UI_BUNDLE_MANIFEST_URL,
      requiredPublicKeyHex: expectedDefaultPub,
      autoCheckEnabled: true,
    });
    assert.deepEqual(
      resolveUiBundleChannelConfig({
        IMPUIBundleManifestURL: '$(IMP_UI_BUNDLE_MANIFEST_URL)',
        IMPUIBundlePublicKeyHex: '$(IMP_UI_BUNDLE_PUBLIC_KEY_HEX)',
      }),
      {
        defaultManifestUrl: DEFAULT_UI_BUNDLE_MANIFEST_URL,
        requiredPublicKeyHex: expectedDefaultPub,
        autoCheckEnabled: true,
      },
    );
    // Explicit empty key pin disables OTA and fails closed (never enables unsigned fetches).
    assert.deepEqual(resolveUiBundleChannelConfig({ IMPUIBundlePublicKeyHex: '' }), {
      defaultManifestUrl: null,
      requiredPublicKeyHex: null,
      autoCheckEnabled: false,
    });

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

    // Subdirectory GitHub Pages relative asset resolution (1:1 with Swift).
    assert.equal(
      resolveUiBundleAssetUrl('www/index.html', DEFAULT_UI_BUNDLE_MANIFEST_URL),
      'https://www.danielsuo.com/impromptu/ui-bundle/www/index.html',
    );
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

  it('validates and forwards native host_constraints events to :root and imp.prefetch.v1', async () => {
    const {
      PREFETCH_HINT_SYMBOL,
      PREFETCH_SCHEDULER_SYMBOL,
      attachZoneAHostConstraints,
    } = await import('../src/host_bridge.ts');
    assert.deepEqual(
      parseZoneANativeEvent({ type: 'host_constraints', lowData: true, lowPower: true }),
      { type: 'host_constraints', lowData: true, lowPower: true },
    );
    assert.equal(parseZoneANativeEvent({ type: 'host_constraints', lowData: 'yes', lowPower: false }), null);
    assert.equal(parseZoneANativeEvent({ type: 'host_constraints', lowData: true }), null);

    const attrs = new Map<string, string>([['data-low-data', 'true']]);
    const root = {
      getAttribute: (k: string) => attrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
    };
    const received: Array<{ lowData?: boolean; lowPower?: boolean }> = [];
    const scope: Record<symbol, unknown> = {
      [PREFETCH_SCHEDULER_SYMBOL]: { setHostConstraintHint: (h: { lowData?: boolean; lowPower?: boolean }) => received.push(h) },
    };
    const target = new EventTarget();
    const bridge = createZoneAHostBridge({
      handler: { postMessage: async () => ({ ok: true, result: {} }) },
      eventTarget: target,
    });
    const sub = attachZoneAHostConstraints({ bridge, root, globalScope: scope });
    assert.deepEqual(sub.get(), { lowData: true, lowPower: false });
    assert.deepEqual(scope[PREFETCH_HINT_SYMBOL], { lowData: true, lowPower: false });

    target.dispatchEvent(new CustomEvent('imp:zone-a', {
      detail: { type: 'host_constraints', lowData: false, lowPower: true },
    }));
    assert.equal(root.getAttribute('data-low-data'), null);
    assert.equal(root.getAttribute('data-low-power'), 'true');
    assert.deepEqual(received, [
      { lowData: true, lowPower: false },
      { lowData: false, lowPower: true },
    ]);
    sub.dispose();
  });

  it('bridges Zone A host_constraints into real @imp/core/prefetch and rejects malformed/token payloads', async () => {
    const {
      PREFETCH_HINT_SYMBOL,
      PREFETCH_SCHEDULER_SYMBOL,
      attachZoneAHostConstraints,
    } = await import('../src/host_bridge.ts');
    const { createPrefetchScheduler } = await import('@imp/core/prefetch');

    const valid = parseZoneANativeEvent({ type: 'host_constraints', lowData: true, lowPower: false });
    assert.deepEqual(valid, { type: 'host_constraints', lowData: true, lowPower: false });
    assert.equal(Object.isFrozen(valid), true);
    for (const bad of [
      { type: 'host_constraints', lowData: 'true', lowPower: false },
      { type: 'host_constraints', lowData: 1, lowPower: 0 },
      { type: 'host_constraints', lowData: true },
      { type: 'host_constraints', lowData: null, lowPower: false },
      { type: 'host_constraints', lowData: true, lowPower: false, refresh_token: 'leak' },
    ]) {
      assert.equal(parseZoneANativeEvent(bad), null);
    }

    const evTarget = new EventTarget();
    const bridge = createZoneAHostBridge({
      handler: { postMessage: async () => ({ ok: true, result: {} }) },
      eventTarget: evTarget,
    });
    const attrs = new Map<string, string>([['data-low-power', 'true']]);
    const root = {
      getAttribute: (k: string) => attrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
    };
    const pf = createPrefetchScheduler({ authState: 'authenticated', bootQuiescent: true });
    const scope: Record<symbol, unknown> = { [PREFETCH_SCHEDULER_SYMBOL]: pf };
    const changes: Array<{ lowData: boolean; lowPower: boolean }> = [];
    const sub = attachZoneAHostConstraints({
      bridge,
      root,
      globalScope: scope,
      onChange: (h) => changes.push(h),
    });
    const ctrl = new ZoneAController({ bridge, autoOpenOnBoot: false });

    const signals: AbortSignal[] = [];
    const loader = (ctx: { signal: AbortSignal }) => new Promise<string>((_res, rej) => {
      signals.push(ctx.signal);
      if (ctx.signal.aborted) {
        rej(ctx.signal.reason ?? new Error('aborted'));
        return;
      }
      ctx.signal.addEventListener('abort', () => rej(ctx.signal.reason ?? new Error('aborted')), { once: true });
    });

    assert.deepEqual(sub.get(), { lowData: false, lowPower: true });
    assert.deepEqual(scope[PREFETCH_HINT_SYMBOL], { lowData: false, lowPower: true });
    assert.equal(pf.intent('/api/tasks', loader, { source: 'pointerdown' }), false);

    evTarget.dispatchEvent(new CustomEvent('imp:zone-a', {
      detail: { type: 'host_constraints', lowData: false, lowPower: false },
    }));
    assert.equal(root.getAttribute('data-low-power'), null);
    assert.equal(pf.intent('/api/tasks', loader, { source: 'pointerdown' }), true);
    assert.equal(signals.length, 1);

    evTarget.dispatchEvent(new CustomEvent('imp:zone-a', {
      detail: { type: 'host_constraints', lowData: true, lowPower: false },
    }));
    assert.equal(signals[0]!.aborted, true);
    assert.equal(root.getAttribute('data-low-data'), 'true');
    assert.deepEqual(changes, [
      { lowData: false, lowPower: false },
      { lowData: true, lowPower: false },
    ]);

    sub.dispose();
    evTarget.dispatchEvent(new CustomEvent('imp:zone-a', {
      detail: { type: 'host_constraints', lowData: false, lowPower: true },
    }));
    assert.equal(root.getAttribute('data-low-power'), null);
    ctrl.dispose();
    pf.dispose();
    await new Promise((r) => setTimeout(r, 0));
  });

  it('routes instance.setPushMode through impZoneA with optimistic update, rollback, Tier 1 rejection, and exact pairing_id deep links', async () => {
    const pairA = '11111111-1111-4111-8111-111111111111';
    const pairB = '22222222-2222-4222-8222-222222222222';
    const instA = makeSavedInstance({
      pairing_id: pairA,
      instance_id: INST_A,
      base_url: 'https://a.example.com',
      handshake: {
        protocol_version: 1,
        min_protocol_version: 1,
        ui_version: '1.0.0',
        auth_modes: ['device_pair'],
        capabilities: ['push.relay_e2ee_v1', 'push.relay_wake_v1'],
      },
      unread_count: 0,
    });
    const instB = makeSavedInstance({
      pairing_id: pairB,
      instance_id: INST_A,
      base_url: 'https://b.example.com',
      unread_count: 0,
    });
    const initial = upsertInstance(upsertInstance(createEmptyRegistry(), instA), instB);

    // Tier 1 push secrets must be rejected across the Zone A JSON boundary.
    assert.throws(() => validateBridgeJson({ sender_tag: 'secret' }, 'test', { rejectTier1: true }));
    assert.throws(() => validateBridgeJson({ live_activity_token: 'secret' }, 'test', { rejectTier1: true }));
    assert.throws(() => validateBridgeJson({ push_token: 'secret' }, 'test', { rejectTier1: true }));

    const calls: Array<{ op: string; args: Record<string, unknown> }> = [];
    let currentReg = initial;
    let pushOutcome: 'ok' | 'denied' | 'throw' = 'ok';
    let releasePush: (() => void) | null = null;
    const evTarget = new EventTarget();
    const wkBridge = createWebKitZoneABridge(
      {
        postMessage: async (env) => {
        const rec = env as { op: string; args: Record<string, unknown> };
        calls.push(rec);
        if (rec.op === 'registry.load') {
          return { registry: currentReg, credentialPairingIds: [pairA, pairB] };
        }
        if (rec.op === 'registry.save') {
          currentReg = parseInstanceRegistry(rec.args['registry']);
          return { ok: true };
        }
        if (rec.op === 'instance.setPushMode') {
          if (releasePush === null) {
            await new Promise<void>((r) => { releasePush = r; });
          }
          if (pushOutcome === 'throw') throw new Error('relay unreachable');
          if (pushOutcome === 'denied') {
            return {
              ok: false,
              status: 'denied',
              reason: 'Notifications are blocked in device Settings.',
              registry: currentReg,
            };
          }
          const mode = rec.args['mode'] as 'e2ee' | 'wake' | 'off';
          currentReg = upsertInstance(currentReg, {
            ...instA,
            push: mode === 'off'
              ? createEmptyPushMeta()
              : {
                  enabled: true,
                  mode,
                  relay_url: 'https://push.impromptu.suo.is',
                  route_id: 'rt_123',
                  expires_at: 1_800_000_000_000,
                },
          });
          return { ok: true, status: mode === 'off' ? 'prompt' : 'granted', registry: currentReg };
        }
        if (rec.op === 'server.probe') {
          return {
            status: 'ok',
            baseUrl: rec.args['baseUrl'],
            handshake: makeHandshake({ instance_id: INST_A }),
          };
        }
        if (rec.op === 'instance.open') {
          return { state: 'opened_online', registry: currentReg };
        }
        throw new Error(`unexpected op ${rec.op}`);
        },
      },
      { eventTarget: evTarget },
    );

    const ctrl = new ZoneAController({ bridge: wkBridge, autoOpenOnBoot: false });
    await ctrl.boot();

    // Optimistic 0 ms update before native RPC resolves, then settles with native route_id metadata.
    const pending = ctrl.setPushMode(pairA, 'e2ee');
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.push.enabled, true);
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.push.mode, 'e2ee');
    await new Promise((r) => setTimeout(r, 0));
    (releasePush as (() => void) | null)?.();
    await pending;
    const afterOk = ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)!;
    assert.equal(afterOk.push.route_id, 'rt_123');
    assert.equal(afterOk.push.relay_url, 'https://push.impromptu.suo.is');
    assert.ok(calls.some((c) => c.op === 'instance.setPushMode' && c.args['pairingId'] === pairA && c.args['mode'] === 'e2ee'));

    // Denied native response rolls back to previous persisted mode and surfaces notice.
    pushOutcome = 'denied';
    await ctrl.setPushMode(pairA, 'wake');
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.push.mode, 'e2ee');
    assert.equal(ctrl.state.notice?.tone, 'warning');

    // Transport error also rolls back cleanly.
    pushOutcome = 'throw';
    await ctrl.setPushMode(pairA, 'off');
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.push.enabled, true);

    // Disable clears route metadata when native succeeds.
    pushOutcome = 'ok';
    await ctrl.setPushMode(pairA, 'off');
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.push.enabled, false);
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.push.route_id, null);

    // Background unread sync via registry_updated updates per-instance unread_count.
    const synced = upsertInstance(currentReg, { ...instB, unread_count: 5 });
    currentReg = synced;
    await ctrl.handleNativeEvent({ type: 'registry_updated', registry: synced, credentialPairingIds: [pairA, pairB] });
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairB)?.unread_count, 5);
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairA)?.unread_count, 0);

    // Exact pairing_id deep link disambiguates two pairings sharing the same instance_id.
    const badDl = parseZoneANativeEvent({
      type: 'deep_link',
      instanceId: INST_A,
      pairingId: 'not-a-uuid',
      route: { view: 'chat', channel: 'main' },
    });
    assert.equal(badDl, null);
    const exactDl = parseZoneANativeEvent({
      type: 'deep_link',
      instanceId: INST_A,
      pairingId: pairB.toUpperCase(),
      route: { view: 'chat', channel: 'main', thread: 'msg-9' },
    });
    assert.ok(exactDl && exactDl.type === 'deep_link' && exactDl.pairingId === pairB);
    await ctrl.handleNativeEvent(exactDl);
    const openCall = calls.find((c) => c.op === 'instance.open');
    assert.equal(openCall?.args['pairingId'], pairB);
    assert.deepEqual(openCall?.args['route'], { view: 'chat', channel: 'main', thread: 'msg-9' });

    // Fallback bridge supports instance.setPushMode for headless/web Zone A.
    const fb = createFakeZoneABridge({ initialRegistry: initial, initialCredentialPairingIds: [pairA, pairB] });
    const fbRes = await fb.setInstancePushMode(pairA, 'wake');
    assert.equal(fbRes.ok, true);
    assert.equal(fbRes.registry.instances.find((i) => i.pairing_id === pairA)?.push.mode, 'wake');
    ctrl.dispose();
  });

  it('guards setPushMode against concurrent disconnect resurrection, stale toggles, and re-pair push carryover', async () => {
    const pairA = '11111111-1111-4111-8111-111111111111';
    const pairB = '22222222-2222-4222-8222-222222222222';
    const instA = makeSavedInstance({
      pairing_id: pairA,
      instance_id: INST_A,
      base_url: 'https://a.example.com',
      offline_shell: makeOfflineShell(),
      queued_outbox_count: 3,
      handshake: {
        protocol_version: 1,
        min_protocol_version: 1,
        ui_version: '1.0.0',
        auth_modes: ['device_pair'],
        capabilities: ['push.relay_e2ee_v1', 'push.relay_wake_v1'],
      },
    });
    const instB = makeSavedInstance({
      pairing_id: pairB,
      instance_id: INST_B,
      base_url: 'https://b.example.com',
      offline_shell: makeOfflineShell(),
      queued_outbox_count: 2,
      handshake: {
        protocol_version: 1,
        min_protocol_version: 1,
        ui_version: '1.0.0',
        auth_modes: ['device_pair'],
        capabilities: ['push.relay_e2ee_v1', 'push.relay_wake_v1'],
      },
      push: {
        enabled: true,
        mode: 'e2ee',
        relay_url: 'https://push.impromptu.suo.is',
        route_id: 'rt_old_b',
        expires_at: 1_800_000_000_000,
      },
    });
    const initial = upsertInstance(upsertInstance(createEmptyRegistry(), instA), instB);
    let persisted = initial;
    const savedSnapshots: string[] = [];
    const pendingPush: Array<{
      pairingId: string;
      mode: string;
      resolve: (val: unknown) => void;
      reject: (err: Error) => void;
    }> = [];
    let exchangeFlags: Record<string, boolean> = {};

    const wkBridge = createWebKitZoneABridge(
      {
        postMessage: async (env) => {
          const rec = env as { op: string; args: Record<string, unknown> };
          if (rec.op === 'registry.load') {
            return { registry: persisted, credentialPairingIds: [pairA, pairB] };
          }
          if (rec.op === 'registry.save') {
            persisted = parseInstanceRegistry(rec.args['registry']);
            savedSnapshots.push(JSON.stringify(persisted.instances.map((i) => i.pairing_id)));
            return { ok: true };
          }
          if (rec.op === 'instance.setPushMode') {
            return new Promise((resolve, reject) => {
              pendingPush.push({
                pairingId: String(rec.args['pairingId']),
                mode: String(rec.args['mode']),
                resolve,
                reject,
              });
            });
          }
          if (rec.op === 'instance.disconnect') {
            persisted = removeInstance(persisted, String(rec.args['pairingId']));
            return { ok: true, serverRevoked: true, registry: persisted };
          }
          if (rec.op === 'server.probe') {
            return {
              status: 'ok',
              baseUrl: rec.args['baseUrl'],
              handshake: makeHandshake({
                instance_id: INST_B,
                capabilities: ['push.relay_e2ee_v1', 'push.relay_wake_v1'],
              }),
            };
          }
          if (rec.op === 'pair.exchange') {
            return {
              pairingId: rec.args['pairingId'],
              deviceId: 'dev_b_new',
              instanceId: INST_B,
              principal: 'human:bob',
              scopes: ['owner'],
              ...exchangeFlags,
            };
          }
          if (rec.op === 'instance.open') {
            return { state: 'opened_online', registry: persisted };
          }
          throw new Error(`unexpected op ${rec.op}`);
        },
      },
      { eventTarget: new EventTarget() },
    );

    const ctrl = new ZoneAController({ bridge: wkBridge, now: () => NOW, autoOpenOnBoot: false });
    await ctrl.boot();

    // 1. Rapid concurrent toggles: stale earlier response must not clobber newer toggle or concurrent alias edit.
    const t1 = ctrl.setPushMode(pairB, 'wake');
    const t2 = ctrl.setPushMode(pairB, 'off');
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(pendingPush.length, 2);
    await ctrl.renameAlias(pairB, 'Renamed B');
    const savesBeforeToggles = savedSnapshots.length;

    const regOff = setInstancePushMode(initial, pairB, 'off');
    pendingPush[1]!.resolve({ ok: true, status: 'prompt', registry: regOff });
    await t2;
    const regWake = setInstancePushMode(initial, pairB, 'wake');
    pendingPush[0]!.resolve({ ok: true, status: 'granted', registry: regWake });
    await t1;

    const bAfter = ctrl.state.registry.instances.find((i) => i.pairing_id === pairB)!;
    assert.equal(bAfter.push.enabled, false);
    assert.equal(bAfter.push.mode, null);
    assert.equal(bAfter.alias, 'Renamed B');
    assert.equal(savedSnapshots.length, savesBeforeToggles);

    // 2. Concurrent disconnect while setPushMode is in flight: stale pre-await registry must never resurrect pairA.
    pendingPush.length = 0;
    const staleA = ctrl.setPushMode(pairA, 'e2ee');
    const siblingB = ctrl.setPushMode(pairB, 'e2ee');
    await new Promise((r) => setTimeout(r, 0));
    await ctrl.disconnectInstance(pairA);
    const savesAfterDisconnect = savedSnapshots.length;

    pendingPush[0]!.resolve({
      ok: false,
      status: 'denied',
      reason: 'Notifications are blocked in device Settings.',
      registry: initial,
    });
    await staleA;
    assert.equal(ctrl.state.registry.instances.some((i) => i.pairing_id === pairA), false);
    assert.equal(persisted.instances.some((i) => i.pairing_id === pairA), false);
    assert.equal(savedSnapshots.length, savesAfterDisconnect);

    // Sibling setPushMode returning a stale snapshot containing pairA also must not resurrect pairA.
    pendingPush[1]!.resolve({ ok: true, status: 'granted', registry: initial });
    await siblingB;
    assert.equal(ctrl.state.registry.instances.some((i) => i.pairing_id === pairA), false);
    assert.equal(savedSnapshots.length, savesAfterDisconnect);
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairB)?.push.route_id, 'rt_old_b');

    // 3. Re-pairing pairB with a new deviceId/identity clears stale push metadata (and queued count on identity change).
    exchangeFlags = { identityChanged: false, deviceChanged: true };
    ctrl.showAddServer({ replacingPairingId: pairB, url: 'https://b.example.com' });
    ctrl.setCodeInput('K7M4-P9Q2');
    assert.equal(await ctrl.prepareCodePairing(), true);
    const repairedDev = await ctrl.confirmPairing('https://b.example.com');
    assert.ok(repairedDev);
    assert.equal(repairedDev.push.enabled, false);
    assert.equal(repairedDev.push.route_id, null);
    assert.equal(repairedDev.queued_outbox_count, 2);

    exchangeFlags = { identityChanged: true, deviceChanged: true };
    ctrl.showAddServer({ replacingPairingId: pairB, url: 'https://b.example.com' });
    ctrl.setCodeInput('K7M4-P9Q2');
    assert.equal(await ctrl.prepareCodePairing(), true);
    const repairedId = await ctrl.confirmPairing('https://b.example.com');
    assert.ok(repairedId);
    assert.equal(repairedId.push.enabled, false);
    assert.equal(repairedId.queued_outbox_count, 0);

    // 4. Two rapid toggles where the second throws roll back to the pre-toggle baseline, not toggle 1's optimistic state.
    pendingPush.length = 0;
    const r1 = ctrl.setPushMode(pairB, 'e2ee');
    const r2 = ctrl.setPushMode(pairB, 'wake');
    await new Promise((r) => setTimeout(r, 0));
    pendingPush[1]!.reject(new Error('network down'));
    await r2;
    pendingPush[0]!.reject(new Error('stale failure'));
    await r1;
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairB)?.push.enabled, false);
    assert.equal(ctrl.state.registry.instances.find((i) => i.pairing_id === pairB)?.push.mode, null);
    ctrl.dispose();
  });
});

describe('Direct-Store v2 discovery, pair/exchange fallback & cached handshake', () => {
  it('parses v2 DiscoveryHandshake role and store_api_prefix and rejects invalid v2 fields', () => {
    const ok = parseDiscoveryHandshake({
      ...makeHandshake({
        protocol_version: 2,
        min_protocol_version: 1,
        ui_version: 'none',
        asset_manifest_hash: 'none',
      }),
      role: 'store',
      store_api_prefix: '/api/v1',
    });
    assert.equal(ok.ok, true);
    if (ok.ok) {
      assert.equal(ok.value.role, 'store');
      assert.equal(ok.value.store_api_prefix, '/api/v1');
      assert.equal(ok.value.ui_version, 'none');
      assert.equal(ok.value.asset_manifest_hash, 'none');
      const cached = toCachedHandshake(ok.value);
      assert.equal(cached.role, 'store');
      assert.equal(cached.store_api_prefix, '/api/v1');
    }

    const badPrefix = parseDiscoveryHandshake({
      ...makeHandshake({ protocol_version: 2 }),
      role: 'store',
      store_api_prefix: 'api/v1',
    });
    assert.equal(badPrefix.ok, false);

    const badRole = parseDiscoveryHandshake({
      ...makeHandshake({ protocol_version: 2 }),
      role: '   ',
    });
    assert.equal(badRole.ok, false);
  });

  it('falls back from /api/auth/pair/exchange 404 to /api/v1/auth/pair/exchange', async () => {
    const calls: string[] = [];
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      eventTarget: new EventTarget(),
      fetch: async (input) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        calls.push(url);
        if (url.endsWith('/api/auth/pair/exchange')) {
          return new Response(JSON.stringify({ ok: false, error: 'not found' }), { status: 404 });
        }
        if (url.endsWith('/api/v1/auth/pair/exchange')) {
          return new Response(
            JSON.stringify({
              device_id: 'dev_v2',
              instance_id: INST_A,
              principal: 'human:owner',
              scopes: ['owner'],
              access_token: 'acc_v2',
              refresh_token: 'ref_v2',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      },
    });
    const out = await bridge.call('pair.exchange', {
      pairingId: PAIR_A,
      baseUrl: 'https://store.example.ts.net',
      expectedInstanceId: INST_A,
      code: 'K7M4-P9Q2',
      deviceLabel: 'iPhone',
    });
    assert.deepEqual(calls, [
      'https://store.example.ts.net/api/auth/pair/exchange',
      'https://store.example.ts.net/api/v1/auth/pair/exchange',
    ]);
    assert.equal(out.deviceId, 'dev_v2');
    assert.equal(out.instanceId, INST_A);
    assert.equal('access_token' in out, false);
  });

  it('enforces HTTPS on web #store= targets and rejects store_api_prefix "/" in registry', () => {
    const cleartextTarget = parsePairingUri(
      'https://ui.example.ts.net/pair#code=K7M4-P9Q2&store=http%3A%2F%2F192.168.1.5%3A7700',
    );
    assert.equal(cleartextTarget.ok, false);

    const loopbackTarget = parsePairingUri(
      'https://ui.example.ts.net/pair#code=K7M4-P9Q2&store=http%3A%2F%2F127.0.0.1%3A7701',
    );
    assert.equal(loopbackTarget.ok, true);

    const validReg = makeRegistry([makeSavedInstance()]);
    const badReg = {
      ...validReg,
      instances: [
        {
          ...validReg.instances[0]!,
          handshake: {
            ...validReg.instances[0]!.handshake,
            protocol_version: 2,
            store_api_prefix: '/',
          },
        },
      ],
    };
    assert.throws(() => parseInstanceRegistry(badReg), /store_api_prefix/);
  });

  it('discovers StaticUiHost role="ui" via same-origin /stores/<id>, routes pair & revoke, and fails closed on loops/cross-origin', async () => {
    const { proxiedStoreMountFromApiPrefix } = await import('../src/discovery.ts');
    assert.equal(proxiedStoreMountFromApiPrefix('/stores/default/api/v1'), '/stores/default');
    assert.equal(proxiedStoreMountFromApiPrefix('/stores/team_a-1/api/v1/'), '/stores/team_a-1');
    assert.equal(proxiedStoreMountFromApiPrefix('/api/v1'), '');
    assert.equal(proxiedStoreMountFromApiPrefix('/stores/../api/v1'), '');
    assert.equal(proxiedStoreMountFromApiPrefix('/stores/Bad/api/v1'), '');
    assert.equal(proxiedStoreMountFromApiPrefix(undefined), '');

    // 1. Default single-store StaticUiHost under /imp base_path + OIDC rewrite (no double-prefix) + pair + revoke.
    const calls: string[] = [];
    const uiHello = {
      service: 'impromptu',
      role: 'ui',
      protocol_version: 2,
      min_protocol_version: 1,
      ui_version: '0.0.1-s6',
      asset_manifest_hash: '7952e520bfe03d24',
      base_path: '/imp',
      stores: [{ id: 'default', url: '/imp/stores/default', proxied: true }],
    };
    const storeHello = {
      ...makeHandshake({
        protocol_version: 2,
        min_protocol_version: 1,
        ui_version: 'none',
        asset_manifest_hash: 'none',
        base_path: '',
        auth_modes: ['device_pair', 'oidc'],
        capabilities: ['auth.device', 'auth.oidc', 'store.v1'],
      }),
      role: 'store',
      store_api_prefix: '/api/v1',
      oidc: {
        issuer_url: 'https://idp.example.com',
        client_id: 'imp-ios',
        authorization_endpoint: 'https://idp.example.com/authorize',
        start_endpoint: '/api/auth/oidc/start',
        callback_endpoint: '/imp/stores/default/api/auth/oidc/callback',
        exchange_endpoint: '/stores/default/api/auth/oidc/exchange',
      },
    };
    const storage = new MemoryStorage();
    const bridge = createFakeZoneABridge({
      storage,
      eventTarget: new EventTarget(),
      fetch: async (input, init) => {
        const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
        calls.push(`${init?.method ?? 'GET'} ${url}`);
        if (url === 'https://box.tail1234.ts.net/imp/.well-known/impromptu') {
          return new Response(JSON.stringify(uiHello), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        if (url === 'https://box.tail1234.ts.net/imp/stores/default/.well-known/impromptu') {
          return new Response(JSON.stringify(storeHello), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        if (url === 'https://box.tail1234.ts.net/imp/stores/default/api/auth/pair/exchange') {
          return new Response(
            JSON.stringify({
              device_id: 'dev_static_1',
              instance_id: INST_A,
              principal: 'human:owner',
              scopes: ['owner'],
              access_token: 'acc_static',
              refresh_token: 'ref_static',
              access_expires_in: 900,
              refresh_expires_in: 86400,
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url === 'https://box.tail1234.ts.net/imp/stores/default/api/auth/devices/dev_static_1') {
          return new Response(JSON.stringify({ ok: true }), { status: 200 });
        }
        return new Response('not found', { status: 404 });
      },
    });

    const probe = await bridge.call('server.probe', { baseUrl: 'https://box.tail1234.ts.net/imp/' });
    assert.equal(probe.status, 'ok');
    if (probe.status !== 'ok') throw new Error('expected ok');
    assert.equal(probe.baseUrl, 'https://box.tail1234.ts.net/imp');
    assert.equal(probe.handshake.instance_id, INST_A);
    assert.equal(probe.handshake.role, 'store');
    assert.equal(probe.handshake.store_api_prefix, '/stores/default/api/v1');
    assert.equal(probe.handshake.ui_version, '0.0.1-s6');
    assert.equal(probe.handshake.asset_manifest_hash, '7952e520bfe03d24');
    assert.equal(probe.handshake.base_path, '/imp');
    assert.deepEqual(probe.handshake.oidc, {
      issuer_url: 'https://idp.example.com',
      client_id: 'imp-ios',
      authorization_endpoint: 'https://idp.example.com/authorize',
      start_endpoint: '/imp/stores/default/api/auth/oidc/start',
      callback_endpoint: '/imp/stores/default/api/auth/oidc/callback',
      exchange_endpoint: '/imp/stores/default/api/auth/oidc/exchange',
    });

    const exchanged = await bridge.call('pair.exchange', {
      pairingId: PAIR_A,
      baseUrl: 'https://box.tail1234.ts.net/imp',
      expectedInstanceId: INST_A,
      code: 'K7M4-P9Q2',
      deviceLabel: 'iPhone',
    });
    assert.equal(exchanged.deviceId, 'dev_static_1');

    // Save registry with store_api_prefix and verify disconnect hits /imp/stores/default/api/auth/devices/{id}.
    await bridge.call('registry.save', {
      registry: makeRegistry([
        makeSavedInstance({
          pairing_id: PAIR_A,
          instance_id: INST_A,
          base_url: 'https://box.tail1234.ts.net/imp',
          handshake: {
            protocol_version: 2,
            min_protocol_version: 1,
            ui_version: '0.0.1-s6',
            auth_modes: ['device_pair'],
            capabilities: ['auth.device', 'store.v1'],
            role: 'store',
            store_api_prefix: '/stores/default/api/v1',
          },
        }),
      ]),
    });
    const disc = await bridge.call('instance.disconnect', { pairingId: PAIR_A, attemptServerRevoke: true });
    assert.equal(disc.serverRevoked, true);
    assert.deepEqual(calls, [
      'GET https://box.tail1234.ts.net/imp/.well-known/impromptu',
      'GET https://box.tail1234.ts.net/imp/stores/default/.well-known/impromptu',
      'POST https://box.tail1234.ts.net/imp/stores/default/api/auth/pair/exchange',
      'DELETE https://box.tail1234.ts.net/imp/stores/default/api/auth/devices/dev_static_1',
    ]);

    // 2. Multi-store StaticUiHost reads /config.json default_store when hello omits it.
    const multiProbe = await probeServerHttp('https://multi.tail1234.ts.net', {
      fetch: async (input) => {
        const url = String(input);
        if (url === 'https://multi.tail1234.ts.net/.well-known/impromptu') {
          return new Response(
            JSON.stringify({
              service: 'impromptu',
              role: 'ui',
              protocol_version: 1,
              min_protocol_version: 1,
              ui_version: '1.0.0',
              asset_manifest_hash: 'abcdef0123456789',
              base_path: '',
              stores: [
                { id: 'alpha', url: '/stores/alpha', proxied: true },
                { id: 'team-b', url: '/stores/team-b', proxied: true },
              ],
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url === 'https://multi.tail1234.ts.net/config.json') {
          return new Response(JSON.stringify({ default_store: 'team-b' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        if (url === 'https://multi.tail1234.ts.net/stores/team-b/.well-known/impromptu') {
          return new Response(
            JSON.stringify({ ...storeHello, oidc: null }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('not found', { status: 404 });
      },
    });
    assert.equal(multiProbe.status, 'ok');
    if (multiProbe.status === 'ok') {
      assert.equal(multiProbe.handshake.store_api_prefix, '/stores/team-b/api/v1');
    }

    // 3. Cross-origin-only stores[] & nested role="ui" & traversal store mount all fail closed (0 cross-origin fetches).
    const crossCalls: string[] = [];
    const crossOnly = await probeServerHttp('https://cdn.tail1234.ts.net', {
      fetch: async (input) => {
        const url = String(input);
        crossCalls.push(url);
        return new Response(
          JSON.stringify({
            service: 'impromptu',
            role: 'ui',
            protocol_version: 1,
            min_protocol_version: 1,
            ui_version: '1.0.0',
            asset_manifest_hash: 'abcdef0123456789',
            base_path: '',
            stores: [{ id: 'remote', url: 'https://other.tail1234.ts.net', proxied: false }],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      },
    });
    assert.equal(crossOnly.status, 'unreachable');
    assert.deepEqual(crossCalls, ['https://cdn.tail1234.ts.net/.well-known/impromptu']);

    const nestedLoop = await probeServerHttp('https://loop.tail1234.ts.net', {
      fetch: async () =>
        new Response(
          JSON.stringify({
            service: 'impromptu',
            role: 'ui',
            protocol_version: 1,
            min_protocol_version: 1,
            ui_version: '1.0.0',
            asset_manifest_hash: 'abcdef0123456789',
            base_path: '',
            stores: [{ id: 'default', url: '/stores/default', proxied: true }],
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        ),
    });
    assert.equal(nestedLoop.status, 'unreachable');
    if (nestedLoop.status === 'unreachable') {
      assert.match(nestedLoop.error, /nested UI host/);
    }
  });
});

describe('instance.wipeSpacePartition and isValidWorkbenchSpaceId', () => {
  it('validates Workbench space IDs strictly and excludes reserved "all"', () => {
    assert.equal(typeof isValidWorkbenchSpaceId, 'function');
    for (const valid of ['a', '0', 'default', 'personal', 'team-core', 's_1.2-3', `a${'b'.repeat(63)}`]) {
      assert.equal(isValidWorkbenchSpaceId(valid), true, `expected valid space ID: ${valid}`);
    }
    for (const invalid of [
      '',
      '   ',
      ' team-core',
      'team-core ',
      'team-core\n',
      'all',
      'Team',
      'TEAM-CORE',
      '../x',
      '.hidden',
      '-lead',
      '_lead',
      'team/core',
      'team\\core',
      'team:core',
      'café',
      `a${'b'.repeat(64)}`,
    ]) {
      assert.equal(isValidWorkbenchSpaceId(invalid), false, `expected invalid space ID: ${JSON.stringify(invalid)}`);
    }
  });

  it('routes instance.wipeSpacePartition with strict UUIDv4 and shared storeId validation and fallback support', async () => {
    const sent: ZoneARequestEnvelope[] = [];
    let nextReply: unknown = { wiped: true };
    const wk = createWebKitZoneABridge(
      {
        postMessage: async (msg) => {
          sent.push(msg as ZoneARequestEnvelope);
          return nextReply;
        },
      },
      { eventTarget: new EventTarget() },
    );

    const invalidPairings: unknown[] = [
      '',
      'not-a-uuid',
      ` ${PAIR_A} `,
      '11111111-1111-1111-8111-111111111111',
      '11111111-1111-4111-c111-111111111111',
      null,
      42,
    ];
    for (const badPairing of invalidPairings) {
      await assert.rejects(
        () => wk.call('instance.wipeSpacePartition', { pairingId: badPairing as string, storeId: 'team-core' }),
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_envelope',
        `expected rejection for pairingId=${JSON.stringify(badPairing)}`,
      );
    }

    const invalidStores: unknown[] = [
      '',
      '   ',
      ' team-core',
      'team-core ',
      'Team-Core',
      'TEAM',
      'all',
      'default',
      'personal',
      'Default',
      'Personal',
      '../x',
      'team/x',
      'team\\x',
      'team:x',
      '-team',
      '.team',
      '_team',
      'café',
      `a${'b'.repeat(64)}`,
      null,
      undefined,
      123,
      true,
      [],
      {},
    ];
    for (const badStore of invalidStores) {
      await assert.rejects(
        () => wk.call('instance.wipeSpacePartition', { pairingId: PAIR_A, storeId: badStore as string }),
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_envelope',
        `expected rejection for storeId=${JSON.stringify(badStore)}`,
      );
    }
    await assert.rejects(
      () => wk.call('instance.wipeSpacePartition', { pairingId: PAIR_A } as unknown as { pairingId: string; storeId: string }),
      (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_envelope',
    );
    assert.equal(sent.length, 0, 'invalid wipeSpacePartition calls must never reach native postMessage');

    assert.deepEqual(await wk.wipeInstanceSpace(PAIR_A, 'team-core'), { wiped: true });
    nextReply = { wiped: false };
    assert.deepEqual(await wk.wipeInstanceSpace(PAIR_A.toUpperCase(), 's_1.2-3'), { wiped: false });
    assert.equal(sent.length, 2);
    assert.equal(sent[0]!.op, 'instance.wipeSpacePartition');
    assert.deepEqual(sent[0]!.args, { pairingId: PAIR_A, storeId: 'team-core' });
    assert.equal(sent[1]!.op, 'instance.wipeSpacePartition');
    assert.deepEqual(sent[1]!.args, { pairingId: PAIR_A.toUpperCase(), storeId: 's_1.2-3' });

    for (const badReply of [{}, { wiped: 'true' }, { wiped: 1 }, { wiped: null }, { ok: true }]) {
      nextReply = badReply;
      await assert.rejects(
        () => wk.wipeInstanceSpace(PAIR_A, 'team-core'),
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_response',
      );
    }
    nextReply = { wiped: true, access_token: 'leaked-secret' };
    await assert.rejects(
      () => wk.wipeInstanceSpace(PAIR_A, 'team-core'),
      (err: unknown) => err instanceof ZoneABridgeError && err.code === 'token_leak_rejected',
    );

    const instA = makeSavedInstance({ pairing_id: PAIR_A, instance_id: INST_A });
    const initial = upsertInstance(createEmptyRegistry(), instA, { makeActive: true });
    const fb = createFakeZoneABridge({
      storage: null,
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A],
      eventTarget: new EventTarget(),
    });
    assert.deepEqual(await fb.wipeInstanceSpace(PAIR_A, 'team-core'), { wiped: true });
    for (const blocked of ['all', 'default', 'personal', '../x', 'Team', ' team-core ', '']) {
      await assert.rejects(
        () => fb.wipeInstanceSpace(PAIR_A, blocked),
        (err: unknown) => err instanceof ZoneABridgeError && err.code === 'invalid_envelope',
      );
    }
    const loaded = await fb.loadRegistry();
    assert.deepEqual(loaded.registry.instances.map((i) => i.pairing_id), [PAIR_A]);
    assert.deepEqual(loaded.credentialPairingIds, [PAIR_A]);
  });

  it('detects Zone A host platform + ImpNativeIntake in host_bridge and bounds Zone A staging store', async () => {
    if (typeof globalThis.HTMLElement === 'undefined') {
      (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
    }
    const hb = await import('../src/host_bridge.ts');
    const zaNi = await import('../src/native_intake.ts');

    assert.equal(hb.detectZoneAHostPlatform({ webkit: { messageHandlers: { impZoneA: { postMessage: () => null } } } }), 'ios');
    assert.equal(hb.detectZoneAHostPlatform({}), 'web');
    assert.equal(hb.detectZoneAHostPlatform(null), 'web');

    const fakeIntake = {
      async ready() { return { ok: true }; },
      async drainPending() { return { actions: [] }; },
      async readShareItem() { return { base64: '', eof: true }; },
      async clearShare() { return { ok: true }; },
      async checkMicrophonePermission() { return { status: 'prompt' }; },
      async requestMicrophonePermission() { return { status: 'granted' }; },
    };
    const webBridge = hb.createZoneAHostBridge({
      handler: null,
      platform: 'web',
      nativeIntake: fakeIntake,
    });
    assert.equal(webBridge.kind, 'unavailable');
    assert.equal(webBridge.platform, 'web');
    assert.equal(webBridge.nativeIntake, fakeIntake);

    const attrs = new Map<string, string>();
    const root = {
      getAttribute: (k: string) => attrs.get(k) ?? null,
      setAttribute: (k: string, v: string) => { attrs.set(k, v); },
      removeAttribute: (k: string) => { attrs.delete(k); },
    };
    const hc = hb.attachZoneAHostConstraints({ bridge: webBridge, root, globalScope: null });
    assert.equal(attrs.get('data-imp-host'), undefined);
    hc.dispose();

    const store = zaNi.createZoneAIntakeStore({ idbFactory: null, maxItems: 2, maxBytes: 1024 });
    const c1 = await store.save({ kind: 'capture', note: 'first', files: [] });
    assert.equal(c1.ephemeral, true);
    const c2 = await store.save({
      kind: 'recording',
      title: 'clip.webm',
      files: [{ name: 'clip.webm', mime: 'audio/webm', size: 600, blob: new Blob([new Uint8Array(600)]) }],
    });
    assert.equal((await store.list()).length, 2);
    await assert.rejects(() => store.save({ kind: 'capture', note: 'third', files: [] }), /full/);
    await store.remove(c1.id);
    await assert.rejects(
      () => store.save({
        kind: 'recording',
        files: [{ name: 'big.webm', mime: 'audio/webm', size: 500, blob: new Blob([new Uint8Array(500)]) }],
      }),
      /space/,
    );
    await store.remove(c2.id);
    assert.equal((await store.list()).length, 0);

    // Regression: await tx.oncomplete/tx.onabort and merge ephemeral fallback entries with IDB (no split-brain).
    const idbRows = new Map<string, Record<string, unknown>>();
    let abortNextPut = false;
    const fakeIdb = {
      open() {
        const openReq: Record<string, unknown> = {};
        const db = {
          objectStoreNames: { contains: () => true },
          transaction() {
            const tx: {
              error: Error | null;
              oncomplete: (() => void) | null;
              onabort: (() => void) | null;
              onerror: (() => void) | null;
              objectStore: () => Record<string, unknown>;
            } = {
              error: null,
              oncomplete: null,
              onabort: null,
              onerror: null,
              objectStore: () => ({
                getAll() {
                  const r: { result?: unknown; onsuccess: (() => void) | null; onerror: (() => void) | null } = {
                    onsuccess: null,
                    onerror: null,
                  };
                  queueMicrotask(() => {
                    r.result = Array.from(idbRows.values());
                    r.onsuccess?.();
                    tx.oncomplete?.();
                  });
                  return r;
                },
                put(val: Record<string, unknown>) {
                  const r: { result?: unknown; onsuccess: (() => void) | null; onerror: (() => void) | null } = {
                    onsuccess: null,
                    onerror: null,
                  };
                  const shouldAbort = abortNextPut;
                  abortNextPut = false;
                  queueMicrotask(() => {
                    // Simulate req.onsuccess followed by a transaction-level QuotaExceededError abort.
                    r.result = val['id'];
                    r.onsuccess?.();
                    queueMicrotask(() => {
                      if (shouldAbort) {
                        tx.error = new Error('QuotaExceededError');
                        tx.onabort?.();
                      } else {
                        idbRows.set(String(val['id']), val);
                        tx.oncomplete?.();
                      }
                    });
                  });
                  return r;
                },
                delete(id: string) {
                  const r: { onsuccess: (() => void) | null; onerror: (() => void) | null } = {
                    onsuccess: null,
                    onerror: null,
                  };
                  queueMicrotask(() => {
                    idbRows.delete(id);
                    r.onsuccess?.();
                    tx.oncomplete?.();
                  });
                  return r;
                },
              }),
            };
            return tx;
          },
        };
        queueMicrotask(() => {
          openReq['result'] = db;
          (openReq['onsuccess'] as (() => void) | undefined)?.();
        });
        return openReq;
      },
    } as unknown as IDBFactory;

    const mixedStore = zaNi.createZoneAIntakeStore({ idbFactory: fakeIdb, maxItems: 2, maxBytes: 1024 });
    const durable = await mixedStore.save({ kind: 'capture', note: 'in-idb', files: [] });
    assert.equal(durable.ephemeral, undefined);
    abortNextPut = true;
    const fallback = await mixedStore.save({ kind: 'capture', note: 'in-mem', files: [] });
    assert.equal(fallback.ephemeral, true, 'tx.onabort after req.onsuccess must flag ephemeral fallback');
    const merged = await mixedStore.list();
    assert.deepEqual(new Set(merged.map((m) => m.id)), new Set([durable.id, fallback.id]));
    await assert.rejects(() => mixedStore.save({ kind: 'capture', note: 'overflow', files: [] }), /full/);
    await mixedStore.remove(fallback.id);
    assert.deepEqual((await mixedStore.list()).map((m) => m.id), [durable.id]);
    await mixedStore.remove(durable.id);
    assert.equal((await mixedStore.list()).length, 0);
  });

  it('task-7500: round-trips CLI & Workbench Settings pairing QR URIs 1:1 through parsePairingUri', async () => {
    if (typeof globalThis.HTMLElement === 'undefined') {
      (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
    }
    const wbSettings = await import('../../../packages/workbench/ui/settings.ts');
    const validWeb = [
      ['https://box.tail99.ts.net/pair#code=K7M4P9Q2abcdefghijklmn', 'https://box.tail99.ts.net'],
      ['https://box.tail99.ts.net:8443/pair#code=K7M4P9Q2abcdefghijklmn', 'https://box.tail99.ts.net:8443'],
      ['https://studio.tail1234.ts.net/stores/default/pair#code=K7M4P9Q2abcdefghijklmn', 'https://studio.tail1234.ts.net/stores/default'],
      ['https://studio.tail1234.ts.net/imp/pair#store=%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmn&v=1&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2', 'https://studio.tail1234.ts.net/imp/stores/default'],
      ['https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/pair#v=1&store=%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmnopqrstuvwxyz0123456789ABCDEF_-&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2', 'https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/stores/default'],
    ] as const;
    for (const [uri, server] of validWeb) {
      assert.equal(wbSettings.sanitizeWebPairUrl(uri), uri);
      assert.equal(wbSettings.extractPairingServerUrl(uri), server);
      assert.ok(wbSettings.encodeQrMatrix(uri), `QR must encode ${uri}`);
      const parsed = parsePairingUri(uri);
      assert.equal(parsed.ok, true, `parsePairingUri failed: ${parsed.ok ? '' : parsed.error}`);
      if (parsed.ok) assert.equal(parsed.value.url.baseUrl, server);
    }
    const validNative = [
      ['impromptu://pair?v=1&url=https%3A%2F%2Fbox.tail99.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2', 'https://box.tail99.ts.net'],
      ['impromptu://pair#v=1&store=https%3A%2F%2Fstore.tail1234.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2', 'https://store.tail1234.ts.net'],
      ['impromptu://pair?v=1&url=https%3A%2F%2Fworkstation-alpha-01.tailnet-example-9876.ts.net%3A8443%2Fworkspace%2Fstores%2Fdefault&code=K7M4P9Q2abcdefghijklmnopqrstuvwxyz0123456789ABCDEF_-&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2', 'https://workstation-alpha-01.tailnet-example-9876.ts.net:8443/workspace/stores/default'],
    ] as const;
    for (const [uri, server] of validNative) {
      assert.equal(wbSettings.sanitizePairUri(uri), uri);
      assert.equal(wbSettings.extractPairingServerUrl(uri), server);
      assert.ok(wbSettings.encodeQrMatrix(uri), `QR must encode ${uri}`);
      const parsed = parsePairingUri(uri);
      assert.equal(parsed.ok, true, `parsePairingUri failed: ${parsed.ok ? '' : parsed.error}`);
      if (parsed.ok) assert.equal(parsed.value.url.baseUrl, server);
    }
    for (const bad of [
      'https://studio.tail1234.ts.net/pair?#code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#code=K7M4P9Q2abcdefghijklmn&evil=1',
      'https://studio.tail1234.ts.net/pair#v=2&code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#store=http%3A%2F%2Fevil.example&code=K7M4P9Q2abcdefghijklmn',
      'https://studio.tail1234.ts.net/pair#store=%2Fetc%2Fpasswd&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=1&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn#frag',
      'impromptu://pair#store=https%3A%2F%2Fbox.ts.net&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn',
      'impromptu://pair?v=1&url=https%3A%2F%2Fbox.ts.net&code=K7M4P9Q2abcdefghijklmn&iid=',
    ]) {
      assert.equal(wbSettings.sanitizeWebPairUrl(bad), null);
      assert.equal(wbSettings.sanitizePairUri(bad), null);
      assert.equal(parsePairingUri(bad).ok, false);
    }
    // URL-only external-auth fallback encodes a valid discovery URL (not a /pair#code= pairing URI).
    assert.equal(normalizeServerUrl('https://a.ts.net', { requireExplicitScheme: true }).ok, true);
    assert.equal(parsePairingUri('https://a.ts.net').ok, false);
  });

  it('keeps thin-PWA Zone A free of legacy keyboard-inset trackers and preserves /pair#code= short-code QR scan parity', async () => {
    // Pure pixel parser retained for Zone A scroll-reveal padding math.
    assert.equal(parseNonNegativePx('24px'), 24);
    assert.equal(parseNonNegativePx(' 12.5 '), 12.5);
    assert.equal(parseNonNegativePx('0px'), 0);
    assert.equal(parseNonNegativePx('-8px'), 0);
    assert.equal(parseNonNegativePx(''), 0);
    assert.equal(parseNonNegativePx('NaN'), 0);
    assert.equal(parseNonNegativePx(null), 0);

    // Legacy pre-v0.0.2672 keyboard-inset tracker is deleted; <imp-shell> owns keyboard sizing.
    const hostBridgeSrc = readFileSync(resolve(MOBILE_DIR, 'src/host_bridge.ts'), 'utf8');
    const appSrc = readFileSync(resolve(MOBILE_DIR, 'src/app.ts'), 'utf8');
    for (const removed of [
      'createZoneAKeyboardInsetTracker',
      'computeEffectiveKeyboardInset',
      'KEYBOARD_LAYOUT_SHRINK_TOLERANCE_PX',
      'isViewportUnzoomed',
      'data-imp-host-kb',
      'data-imp-host-height',
    ]) {
      assert.equal(hostBridgeSrc.includes(removed), false, `host_bridge.ts must omit ${removed}`);
      assert.equal(appSrc.includes(removed), false, `app.ts must omit ${removed}`);
    }

    // Verify the thin-PWA BridgeEnvelope.swift never injects inset CSS, host keyboard attributes,
    // outer window.scrollTo, or synthetic resize events into Zone A or Zone B.
    const bridgeSrc = readFileSync(resolve(MOBILE_DIR, 'ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift'), 'utf8');
    for (const forbidden of [
      'zoneASafeAreaSyncScript',
      'applyInsetVars',
      'computeEffectiveKb',
      'resetOuterScroll',
      'dispatchInsetResize',
      'syncViewportInsets',
      '--imp-inset-',
      'data-imp-host-kb',
      'data-imp-host-height',
      'window.scrollTo(',
      "new Event('resize')",
      'normalizeInsets',
      'insets: freeze(',
      'haptics: freeze(',
      'captureEditableCaret',
      'window.SharedWorker',
    ]) {
      assert.equal(bridgeSrc.includes(forbidden), false, `BridgeEnvelope must stay thin-PWA (found ${forbidden})`);
    }

    // Hyphenated short-code /pair#code= QR scan populates both server URL and pairing code and pauses on confirm_origin.
    const qrParsed = parsePairingUri('https://box.tail1234.ts.net/pair#code=K7M4-P9Q2');
    assert.equal(qrParsed.ok, true);
    if (qrParsed.ok) {
      assert.equal(qrParsed.value.url.baseUrl, 'https://box.tail1234.ts.net');
      assert.equal(qrParsed.value.code, 'K7M4-P9Q2');
      assert.equal(qrParsed.value.codeKind, 'short_code');
    }
    const baseBridge = createFakeZoneABridge({
      fetch: async () => new Response(JSON.stringify(makeHandshake()), { status: 200, headers: { 'content-type': 'application/json' } }),
    });
    const scanBridge = {
      ...baseBridge,
      scanQr: async () => ({ uri: 'https://box.tail1234.ts.net/pair#code=K7M4-P9Q2' }),
    };
    const ctrl = new ZoneAController({ bridge: scanBridge, now: () => NOW });
    try {
      await ctrl.boot();
      assert.equal(await ctrl.scanQr(), true);
      assert.equal(ctrl.state.view, 'confirm_origin');
      assert.equal(ctrl.state.onboarding.urlInput, 'https://box.tail1234.ts.net');
      assert.equal(ctrl.state.onboarding.codeInput, 'K7M4-P9Q2');
      assert.equal(ctrl.state.pendingConfirmation?.baseUrl, 'https://box.tail1234.ts.net');
      assert.equal(ctrl.state.pendingConfirmation?.code, 'K7M4-P9Q2');
    } finally {
      ctrl.dispose();
    }
  });
});

describe('Servers view Back/exit & warm resume', () => {
  it('parses switcher_opened strictly and rejects invalid UUIDs or Tier-1 keys', () => {
    assert.deepEqual(
      parseZoneANativeEvent({ type: 'switcher_opened', activePairingId: PAIR_A.toUpperCase() }),
      { type: 'switcher_opened', activePairingId: PAIR_A },
    );
    assert.deepEqual(
      parseZoneANativeEvent({ type: 'switcher_opened', activePairingId: null }),
      { type: 'switcher_opened', activePairingId: null },
    );
    assert.deepEqual(
      parseZoneANativeEvent({ type: 'switcher_opened' }),
      { type: 'switcher_opened', activePairingId: null },
    );
    assert.equal(parseZoneANativeEvent({ type: 'switcher_opened', activePairingId: 'not-a-uuid' }), null);
    assert.equal(
      parseZoneANativeEvent({ type: 'switcher_opened', activePairingId: PAIR_A, access_token: 'secret' }),
      null,
    );
  });

  it('embeds the switcher in a Workbench page: keeps sub-views, forwards actions, and expands only for overlays', async () => {
    const fullscreen: boolean[] = [];
    let probes = 0;
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: makeRegistry([makeSavedInstance({ display_name: 'Home Lab' })], PAIR_A),
      initialCredentialPairingIds: [PAIR_A],
      onProbe: async ({ baseUrl }) => {
        probes += 1;
        return { status: 'ok', baseUrl, handshake: makeHandshake({}) };
      },
      onSetFullscreen: (v) => { fullscreen.push(v); },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    const shown = {
      type: 'switcher_presentation', embedded: true, activePairingId: PAIR_A,
      theme: 'default', scheme: 'dark', backgroundColor: '#101012',
    } as const;
    const hidden = {
      type: 'switcher_presentation', embedded: false, activePairingId: null,
      theme: null, scheme: null, backgroundColor: null,
    } as const;
    try {
      await ctrl.boot();
      assert.equal(ctrl.state.embed, null);

      // Full screen: overlays need no native help and Workbench actions are ignored.
      assert.equal(ctrl.setOverlayOpen(true), false);
      ctrl.setOverlayOpen(false);
      await ctrl.handleNativeEvent({ type: 'switcher_action', action: 'settings' });
      assert.equal(ctrl.state.view, 'switcher');
      assert.deepEqual(fullscreen, []);

      await ctrl.handleNativeEvent(shown);
      assert.deepEqual(ctrl.state.embed, { theme: 'default', scheme: 'dark', backgroundColor: '#101012' });
      assert.equal(ctrl.state.openedPairingId, PAIR_A, 'the hosting server is the one already open');

      await ctrl.handleNativeEvent({ type: 'switcher_action', action: 'refresh' });
      assert.equal(probes, 1);
      await ctrl.handleNativeEvent({ type: 'switcher_action', action: 'add' });
      assert.equal(ctrl.state.view, 'onboarding');
      await ctrl.handleNativeEvent({ type: 'switcher_action', action: 'settings' });
      assert.equal(ctrl.state.view, 'settings');

      // Workbench hides and reshows the embed around its own menus; that must not lose the sub-view.
      await ctrl.handleNativeEvent(hidden);
      assert.equal(ctrl.state.embed, null);
      await ctrl.handleNativeEvent(shown);
      assert.equal(ctrl.state.view, 'settings');

      // One request per change, never an emit (a re-render would detach the menu's anchor).
      let emits = 0;
      const unsub = ctrl.subscribe(() => { emits += 1; });
      assert.equal(ctrl.setOverlayOpen(true), true);
      assert.equal(ctrl.setOverlayOpen(true), true);
      assert.equal(ctrl.setOverlayOpen(false), false);
      assert.equal(emits, 0);
      unsub();
      assert.deepEqual(fullscreen, [true, false]);

      // Leaving the embed restores the native layout by itself, and the next one starts collapsed.
      ctrl.setOverlayOpen(true);
      await ctrl.handleNativeEvent(hidden);
      assert.equal(ctrl.setOverlayOpen(false), false);
      assert.deepEqual(fullscreen, [true, false, true]);
      await ctrl.handleNativeEvent(shown);
      assert.deepEqual(fullscreen, [true, false, true]);
    } finally {
      ctrl.dispose();
    }
  });

  it('validates embedded switcher native events', () => {
    const ok = parseZoneANativeEvent({
      type: 'switcher_presentation', embedded: true, activePairingId: PAIR_A.toUpperCase(),
      theme: 'Default', scheme: 'sepia', backgroundColor: 'red',
    });
    assert.deepEqual(ok, {
      type: 'switcher_presentation', embedded: true, activePairingId: PAIR_A,
      theme: 'default', scheme: null, backgroundColor: null,
    });
    assert.equal(parseZoneANativeEvent({ type: 'switcher_presentation', embedded: 'yes' }), null);
    assert.equal(parseZoneANativeEvent({ type: 'switcher_presentation', embedded: true, activePairingId: 'nope' }), null);
    assert.deepEqual(parseZoneANativeEvent({ type: 'switcher_action', action: 'add' }), { type: 'switcher_action', action: 'add' });
    assert.equal(parseZoneANativeEvent({ type: 'switcher_action', action: 'disconnect' }), null);
  });

  it('resolves Back target, resumes opened active workspace via mode=auto without re-probing, and clears stuck openingPairingId on error', async () => {
    let probes = 0;
    let throwOpen = false;
    let spoofIdentity = false;
    const opens: Array<{ pairingId: string; mode: string }> = [];
    const initial = makeRegistry([makeSavedInstance({ display_name: 'Home Lab' })], PAIR_A);
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A],
      onProbe: async ({ baseUrl }) => {
        probes += 1;
        return {
          status: 'ok',
          baseUrl,
          handshake: makeHandshake(spoofIdentity ? { instance_id: INST_B } : {}),
        };
      },
      onOpenInstance: async (args) => {
        opens.push({ pairingId: args.pairingId, mode: args.mode ?? 'auto' });
        if (throwOpen) throw new Error('Bridge timeout');
        return { state: 'opened_online' };
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    try {
      await ctrl.boot();
      assert.equal(ctrl.state.view, 'switcher');
      assert.equal(resolveActiveBackInstance(ctrl.state)?.pairing_id, PAIR_A);

      // Cold-booted (no openedPairingId yet): resumeInstance delegates to full fail-closed probe.
      await ctrl.resumeInstance();
      assert.equal(probes, 1);
      assert.deepEqual(opens, [{ pairingId: PAIR_A, mode: 'online' }]);
      assert.equal(ctrl.state.openedPairingId, PAIR_A);

      // Leave Zone A on settings; switcher_opened returns to switcher and keeps active pairing synced.
      ctrl.showSettings();
      assert.equal(ctrl.state.view, 'settings');
      await ctrl.handleNativeEvent({ type: 'switcher_opened', activePairingId: PAIR_A });
      assert.equal(ctrl.state.view, 'switcher');
      assert.equal(ctrl.state.openedPairingId, PAIR_A);

      // Active opened workspace: resumeInstance calls mode=auto with zero extra probe.
      probes = 0;
      opens.length = 0;
      await ctrl.resumeInstance();
      assert.equal(probes, 0);
      assert.deepEqual(opens, [{ pairingId: PAIR_A, mode: 'auto' }]);
      assert.equal(ctrl.state.openingPairingId, null);

      // Thrown bridge error on resumeInstance and openInstance must never leave openingPairingId stuck.
      throwOpen = true;
      await ctrl.resumeInstance(PAIR_A);
      assert.equal(ctrl.state.openingPairingId, null);
      assert.equal(ctrl.state.notice?.tone, 'danger');
      await ctrl.openInstance(PAIR_A);
      assert.equal(ctrl.state.openingPairingId, null);
      assert.equal(ctrl.state.notice?.tone, 'danger');
      throwOpen = false;

      // Once flagged (Identity changed), Back target is omitted and resumeInstance fails closed via probe.
      spoofIdentity = true;
      await ctrl.refreshStatuses();
      assert.equal(ctrl.state.statuses[PAIR_A], 'Identity changed');
      assert.equal(resolveActiveBackInstance(ctrl.state), null);
      opens.length = 0;
      await ctrl.resumeInstance(PAIR_A);
      assert.deepEqual(opens, []);
      assert.equal(ctrl.state.statusCard?.badge, 'Identity changed');

      // 0 paired servers: Back target is null and view is onboarding.
      await ctrl.handleNativeEvent({
        type: 'registry_updated',
        registry: makeRegistry([], null),
        credentialPairingIds: [],
      });
      assert.equal(ctrl.state.view, 'onboarding');
      assert.equal(resolveActiveBackInstance(ctrl.state), null);
    } finally {
      ctrl.dispose();
    }
  });

  it('defers switcher_opened during boot() without flashing onboarding or auto-opening out of Servers', async () => {
    const initial = makeRegistry([makeSavedInstance({ display_name: 'Home Lab' })], PAIR_A);
    assert.equal(initial.prefs.auto_open_last_instance, true);
    const opens: string[] = [];
    let releaseLoad!: () => void;
    const gate = new Promise<void>((r) => {
      releaseLoad = r;
    });
    const base = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A],
      onOpenInstance: async (args) => {
        opens.push(args.pairingId);
        return { state: 'opened_online' };
      },
    });
    const bridge = {
      ...base,
      async loadRegistry() {
        await gate;
        return base.loadRegistry();
      },
    };
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: true });
    const seenViews: string[] = [];
    ctrl.subscribe((s) => seenViews.push(s.view));
    try {
      const bootPromise = ctrl.boot();
      // Native didFinish flushes switcher_opened while loadRegistry() is still suspended.
      await ctrl.handleNativeEvent({ type: 'switcher_opened', activePairingId: PAIR_A });
      assert.equal(ctrl.state.view, 'loading', 'must not flash onboarding on empty pre-boot registry');
      releaseLoad();
      await bootPromise;
      assert.equal(seenViews.includes('onboarding'), false, `unexpected onboarding flash: ${seenViews.join(' -> ')}`);
      assert.equal(ctrl.state.view, 'switcher');
      assert.equal(ctrl.state.openedPairingId, PAIR_A);
      assert.equal(resolveActiveBackInstance(ctrl.state)?.pairing_id, PAIR_A);
      assert.deepEqual(opens, [], 'must not bounce out of Servers via auto_open_last_instance');
    } finally {
      ctrl.dispose();
    }
  });

  it('clears missing-credential-only Re-pair required when credentials return, while preserving auth_required', async () => {
    const instA = makeSavedInstance({ pairing_id: PAIR_A, instance_id: INST_A, display_name: 'Home Lab' });
    const instB = makeSavedInstance({
      pairing_id: PAIR_B,
      instance_id: INST_B,
      base_url: 'https://work.example.ts.net',
      display_name: 'Work Lab',
      handshake: { ...instA.handshake },
    });
    const initial = makeRegistry([instA, instB], PAIR_A);
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A, PAIR_B],
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    try {
      await ctrl.boot();
      // Mark B with a genuine auth_required while A is healthy.
      await ctrl.handleNativeEvent({
        type: 'instance_fallback',
        pairingId: PAIR_B,
        reason: 'auth_required',
        registry: initial,
      });
      ctrl.showSwitcher();
      assert.equal(ctrl.state.statuses[PAIR_B], 'Re-pair required');

      // Transient empty credential list flags A as missing-credential Re-pair required.
      await ctrl.handleNativeEvent({ type: 'registry_updated', registry: initial, credentialPairingIds: [] });
      assert.equal(ctrl.state.statuses[PAIR_A], 'Re-pair required');
      assert.equal(resolveActiveBackInstance(ctrl.state), null);

      // Restoring credentials restores A (and Back button) while keeping B's genuine auth_required.
      await ctrl.handleNativeEvent({ type: 'registry_updated', registry: initial, credentialPairingIds: [PAIR_A, PAIR_B] });
      assert.notEqual(ctrl.state.statuses[PAIR_A], 'Re-pair required');
      assert.equal(resolveActiveBackInstance(ctrl.state)?.pairing_id, PAIR_A);
      assert.equal(ctrl.state.statuses[PAIR_B], 'Re-pair required');
    } finally {
      ctrl.dispose();
    }
  });

  it('ignores cancelled instance.open fallback and scopes inactive-server fallback away from active server', async () => {
    const shellMeta = {
      warmed_ui_version: '7c3a91e4f0b28d11',
      asset_manifest_hash: '4e8b12c9a03f7715',
      schema_version: 1,
      warmed_at: NOW - 60_000,
      asset_count: 42,
      decoded_bytes: 512_000,
      needs_rewarm: false,
    };
    const instA = makeSavedInstance({ pairing_id: PAIR_A, instance_id: INST_A, display_name: 'Home Lab', offline_shell: shellMeta });
    const instB = makeSavedInstance({
      pairing_id: PAIR_B,
      instance_id: INST_B,
      base_url: 'https://work.example.ts.net',
      display_name: 'Work Lab',
      offline_shell: shellMeta,
    });
    const initial = makeRegistry([instA, instB], PAIR_A);
    let nextOpen: 'ok' | 'cancelled' = 'ok';
    const bridge = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A, PAIR_B],
      onOpenInstance: async () => {
        if (nextOpen === 'cancelled') {
          return { state: 'fallback', reason: 'Open request was cancelled.' };
        }
        return { state: 'opened_online' };
      },
    });
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    try {
      await ctrl.boot();
      await ctrl.handleNativeEvent({ type: 'switcher_opened', activePairingId: PAIR_A });
      assert.equal(ctrl.state.openedPairingId, PAIR_A);

      // Cancelled open must NOT poison offlineBootFailed, wipe offline_shell, or show "Server offline".
      nextOpen = 'cancelled';
      await ctrl.resumeInstance(PAIR_A);
      assert.equal(ctrl.state.view, 'switcher');
      assert.equal(ctrl.state.statusCard, null);
      assert.deepEqual(ctrl.state.offlineBootFailedIds, []);
      assert.notEqual(ctrl.state.registry.instances.find((i) => i.pairing_id === PAIR_A)?.offline_shell, null);

      // Inactive server B's auth_required marks B without replacing Servers list or dropping A's Back target.
      await ctrl.handleNativeEvent({
        type: 'instance_fallback',
        pairingId: PAIR_B,
        reason: 'auth_required',
        registry: initial,
      });
      assert.equal(ctrl.state.view, 'switcher');
      assert.equal(ctrl.state.statusCard, null);
      assert.equal(ctrl.state.statuses[PAIR_B], 'Re-pair required');
      assert.equal(ctrl.state.openedPairingId, PAIR_A);
      assert.equal(resolveActiveBackInstance(ctrl.state)?.pairing_id, PAIR_A);
    } finally {
      ctrl.dispose();
    }
  });

  it('re-checks warm-resume eligibility after biometric unlock await', async () => {
    const initial = {
      ...makeRegistry([makeSavedInstance({ display_name: 'Home Lab' })], PAIR_A),
      prefs: { ...makeRegistry([], null).prefs, biometric_lock: true },
    };
    const opens: Array<{ pairingId: string; mode: string }> = [];
    let releaseBio!: (ok: boolean) => void;
    const base = createFakeZoneABridge({
      storage: new MemoryStorage(),
      initialRegistry: initial,
      initialCredentialPairingIds: [PAIR_A],
      onOpenInstance: async (args) => {
        opens.push({ pairingId: args.pairingId, mode: args.mode ?? 'auto' });
        return { state: 'opened_online' };
      },
    });
    const bridge = {
      ...base,
      unlockBiometric: () => new Promise<{ readonly unlocked: boolean }>((r) => {
        releaseBio = (unlocked) => r({ unlocked });
      }),
    };
    const ctrl = new ZoneAController({ bridge, now: () => NOW, autoOpenOnBoot: false });
    try {
      await ctrl.boot();
      await ctrl.handleNativeEvent({ type: 'switcher_opened', activePairingId: PAIR_A });
      const resuming = ctrl.resumeInstance(PAIR_A);
      // Credential disappears while Face ID prompt is open.
      await ctrl.handleNativeEvent({ type: 'registry_updated', registry: initial, credentialPairingIds: [] });
      releaseBio(true);
      await resuming;
      assert.deepEqual(opens, [], 'must not call instance.open(mode=auto) after credential revocation during biometric prompt');
      assert.equal(ctrl.state.statuses[PAIR_A], 'Re-pair required');
    } finally {
      ctrl.dispose();
    }
  });
});
