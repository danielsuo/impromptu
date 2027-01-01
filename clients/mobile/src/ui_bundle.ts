// Fail-closed content-hashed UI hot-reload bundle verifier, manifest contract,
// and state-preserving reload helper (`specs/mobile-native.md`).
//
// Enforces Apple App Store Guideline 2.5.2 (interpreted HTML/JS/CSS/JSON/SVG/image/font
// assets only; zero native binaries, scripts, or WASM), semantic min_app_version gating,
// per-file SHA-256 verification, optional Ed25519 signature verification, atomic active-
// pointer activation, a 4s boot-ready handshake timeout, instant rollback with bad-version
// quarantine, and a clean pin/reset-to-bundled override.

/** Canonical subdirectory hosting `ui-bundle-manifest.json` + relative assets. */
export const UI_BUNDLE_SUBDIR = 'ui-bundle';
/** Canonical manifest filename inside every content-hashed UI bundle pack. */
export const UI_BUNDLE_MANIFEST_FILE = 'ui-bundle-manifest.json';
/** Default single-origin HTTPS OTA `ui-bundle-manifest.json` URL (GitHub Pages custom domain). */
export const DEFAULT_UI_BUNDLE_MANIFEST_URL =
  'https://www.danielsuo.com/impromptu/ui-bundle/ui-bundle-manifest.json';
/** Default pinned 32-byte Ed25519 public verifying key (64 lowercase hex chars) for the OTA release feed. */
export const DEFAULT_UI_BUNDLE_PUBLIC_KEY_HEX =
  '4e6c295d804eb771587d8c71366f4c627a9428dffdea19aa9abd433b223abb15';
/** Minimum cooldown between unattended launch/foreground OTA UI bundle checks (30 s). */
export const UI_BUNDLE_AUTO_CHECK_MIN_INTERVAL_MS = 30_000;
/** Supported `ui-bundle-manifest.json` schema version. */
export const UI_BUNDLE_SCHEMA_VERSION = 1;
/** Bounded `WKWebView` boot-ready handshake timeout before auto-rollback. */
export const UI_BUNDLE_BOOT_TIMEOUT_MS = 4_000;
/** Hard upper bound on file entries per `ui-bundle-manifest.json`. */
export const MAX_UI_BUNDLE_FILES = 2_048;
/** Hard upper bound on any single file inside a UI bundle (4 MiB). */
export const MAX_UI_BUNDLE_FILE_BYTES = 4 * 1024 * 1024;
/** Hard upper bound on cumulative uncompressed UI bundle size (64 MiB). */
export const MAX_UI_BUNDLE_TOTAL_BYTES = 64 * 1024 * 1024;

/** Origin of the currently active UI bundle (`bundled` vs verified `hot_reload`). */
export type UiBundleSource = 'bundled' | 'hot_reload';

/** Per-file byte length and lowercase hex SHA-256 digest in `ui-bundle-manifest.json`. */
export interface UiBundleFileEntry {
  readonly bytes: number;
  readonly sha256: string;
}

/** Per-plugin asset count and 16-hex content digest in `ui-bundle-manifest.json`. */
export interface UiBundlePluginEntry {
  readonly files: number;
  readonly hash: string;
}

/** Validated v1 content-hashed UI bundle manifest (optionally Ed25519-signed). */
export interface UiBundleManifest {
  readonly schema_version: 1;
  readonly ui_version: string;
  readonly min_app_version: string;
  readonly asset_manifest_hash: string;
  readonly files: Readonly<Record<string, UiBundleFileEntry>>;
  readonly plugins: Readonly<Record<string, UiBundlePluginEntry>>;
  readonly key_id?: string;
  readonly signature?: string;
}

/** Immutable snapshot of active/bundled UI versions, pin state, and last error. */
export interface UiBundleStatus {
  readonly activeSource: UiBundleSource;
  readonly activeVersion: string;
  readonly bundledVersion: string;
  readonly pinnedToBundled: boolean;
  readonly lastError?: string;
  readonly manifestUrl?: string;
  /** Verified OTA bundle version staged on disk awaiting explicit user opt-in via `uiBundle.apply`. */
  readonly pendingUpdateVersion?: string;
}

/** Outcome of a fail-closed live UI bundle check and atomic hot-reload attempt. */
export interface UiBundleCheckResult {
  readonly outcome: 'up_to_date' | 'updated' | 'pinned' | 'rolled_back' | 'rejected';
  readonly status: UiBundleStatus;
  readonly reason?: string;
}

/** Sanitized same-origin route and scroll offset preserved across a UI hot-reload. */
export interface PreservedNavigationState {
  readonly pathname: string;
  readonly search: string;
  readonly hash: string;
  readonly scrollY: number;
}

const ALLOWED_EXTENSIONS: ReadonlySet<string> = new Set([
  'html',
  'js',
  'mjs',
  'css',
  'json',
  'svg',
  'png',
  'jpg',
  'jpeg',
  'webp',
  'ico',
  'woff2',
  'woff',
  'webmanifest',
  'txt',
]);

const UI_VERSION_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
const PLUGIN_ID_RE = /^[a-z0-9_-]{1,64}$/;
const HEX16_RE = /^[0-9a-f]{16}$/;
const HEX64_RE = /^[0-9a-f]{64}$/;
const HEX128_RE = /^[0-9a-f]{128}$/;
const SEMVER_PART_RE = /^(?:0|[1-9][0-9]{0,8})$/;
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/;
const UTF8 = new TextEncoder();

/** Returns true when `raw` is a safe, bounded `ui_version` token without traversal. */
export function isValidUiVersion(raw: unknown): raw is string {
  return typeof raw === 'string' && UI_VERSION_RE.test(raw) && !raw.includes('..');
}

/** Parses a strict `MAJOR.MINOR.PATCH` semantic version without leading zeros. */
export function parseSemver(raw: string): readonly [number, number, number] | null {
  const parts = raw.split('.');
  if (parts.length !== 3) return null;
  const nums: number[] = [];
  for (const part of parts) {
    if (!SEMVER_PART_RE.test(part)) return null;
    nums.push(Number(part));
  }
  return [nums[0]!, nums[1]!, nums[2]!] as const;
}

/** Compares two strict `MAJOR.MINOR.PATCH` versions (`-1`, `0`, or `1`). */
export function compareSemver(a: string, b: string): number {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (!pa || !pb) {
    throw new Error(`Invalid semantic version comparison: "${a}" vs "${b}".`);
  }
  for (let i = 0; i < 3; i += 1) {
    if (pa[i]! !== pb[i]!) return pa[i]! < pb[i]! ? -1 : 1;
  }
  return 0;
}

/** Reject traversal, hidden segments, non-ui/plugin trees, and any non-interpreted asset. */
export function isAllowedUiBundlePath(rel: string): boolean {
  if (
    !rel ||
    rel.startsWith('/') ||
    rel.endsWith('/') ||
    rel.includes('\\') ||
    rel.includes('//') ||
    rel.includes('%') ||
    CONTROL_CHAR_RE.test(rel)
  ) {
    return false;
  }
  const segs = rel.split('/');
  if (segs.length < 2) return false;
  for (const seg of segs) {
    if (!seg || seg === '.' || seg === '..' || seg.startsWith('.')) return false;
  }
  if (segs.length === 3 && segs[0] === 'plugins' && segs[2] === 'plugin.toml') {
    return PLUGIN_ID_RE.test(segs[1]!);
  }
  const leaf = segs[segs.length - 1]!;
  const dot = leaf.lastIndexOf('.');
  if (dot <= 0 || dot === leaf.length - 1) return false;
  const ext = leaf.slice(dot + 1).toLowerCase();
  if (!ALLOWED_EXTENSIONS.has(ext)) return false;

  if (segs[0] === 'ui' || segs[0] === 'www') return true;
  if (
    segs[0] === 'plugins' &&
    segs.length >= 4 &&
    PLUGIN_ID_RE.test(segs[1]!) &&
    (segs[2] === 'ui' || segs[2] === 'assets')
  ) {
    return true;
  }
  return false;
}

/** Allow only HTTPS manifest URLs (or strict 127.0.0.1 / ::1 loopback in local dev). */
export function isAllowedUiBundleManifestUrl(raw: string): boolean {
  let parsed: URL;
  try {
    parsed = new URL(raw);
  } catch {
    return false;
  }
  if (parsed.username || parsed.password || parsed.hash) return false;
  if (parsed.protocol === 'https:') return true;
  if (parsed.protocol === 'http:') {
    return parsed.hostname === '127.0.0.1' || parsed.hostname === '[::1]';
  }
  return false;
}

/** Resolved OTA UI bundle release-channel config (1:1 with Swift `UIBundleChannelConfig`). */
export interface UiBundleChannelConfig {
  readonly defaultManifestUrl: string | null;
  readonly requiredPublicKeyHex: string | null;
  readonly autoCheckEnabled: boolean;
}

function isUnexpandedBuildSetting(raw: string): boolean {
  return (raw.startsWith('$(') && raw.endsWith(')')) || (raw.startsWith('${') && raw.endsWith('}'));
}

/** Resolve OTA UI bundle channel defaults from native `Info.plist` / config inputs. */
export function resolveUiBundleChannelConfig(
  info: {
    readonly IMPUIBundleManifestURL?: string;
    readonly IMPUIBundlePublicKeyHex?: string;
  } = {},
  defaultPublicKeyHex: string = DEFAULT_UI_BUNDLE_PUBLIC_KEY_HEX,
): UiBundleChannelConfig {
  let candidateKey: string | null;
  if (info.IMPUIBundlePublicKeyHex !== undefined) {
    const trimmed = info.IMPUIBundlePublicKeyHex.trim();
    if (trimmed.length === 0) {
      candidateKey = null;
    } else if (isUnexpandedBuildSetting(trimmed)) {
      candidateKey = defaultPublicKeyHex.trim() || null;
    } else {
      candidateKey = trimmed;
    }
  } else {
    candidateKey = defaultPublicKeyHex.trim() || null;
  }
  let requiredPublicKeyHex: string | null = null;
  let hasValidKeyPin = false;
  if (candidateKey !== null) {
    const lowered = candidateKey.toLowerCase();
    if (/^[0-9a-f]{64}$/.test(lowered)) {
      requiredPublicKeyHex = lowered;
      hasValidKeyPin = true;
    } else {
      requiredPublicKeyHex = candidateKey;
    }
  }

  let candidateManifest: string | null;
  if (info.IMPUIBundleManifestURL !== undefined) {
    const trimmed = info.IMPUIBundleManifestURL.trim();
    if (trimmed.length === 0) {
      candidateManifest = null;
    } else if (isUnexpandedBuildSetting(trimmed)) {
      candidateManifest = DEFAULT_UI_BUNDLE_MANIFEST_URL;
    } else if (isAllowedUiBundleManifestUrl(trimmed)) {
      candidateManifest = trimmed;
    } else {
      candidateManifest = null;
    }
  } else {
    candidateManifest = DEFAULT_UI_BUNDLE_MANIFEST_URL;
  }

  const defaultManifestUrl = hasValidKeyPin ? candidateManifest : null;
  return {
    defaultManifestUrl,
    requiredPublicKeyHex,
    autoCheckEnabled: defaultManifestUrl !== null,
  };
}

/**
 * Resolve a validated relative bundle file path (`ui/...`, `plugins/...`, or `www/...`)
 * strictly under the same origin and parent directory of `manifestUrl` (1:1 with
 * Swift `UIBundleManager.resolveAssetURL`).
 */
export function resolveUiBundleAssetUrl(relativePath: string, manifestUrl: string): string | null {
  if (!isAllowedUiBundlePath(relativePath) || !isAllowedUiBundleManifestUrl(manifestUrl)) {
    return null;
  }
  const base = new URL(manifestUrl);
  base.search = '';
  base.hash = '';
  const lastSlash = base.pathname.lastIndexOf('/');
  base.pathname = lastSlash >= 0 ? base.pathname.slice(0, lastSlash + 1) : '/';
  const basePrefix = base.pathname;
  const resolved = new URL(relativePath, base);
  if (
    resolved.origin !== base.origin ||
    !resolved.pathname.startsWith(basePrefix) ||
    !isAllowedUiBundleManifestUrl(resolved.toString())
  ) {
    return null;
  }
  return resolved.toString();
}

/** Parse and fail-closed validate a `ui-bundle-manifest.json` object. */
export function validateUiBundleManifest(
  raw: unknown,
  opts: { readonly currentAppVersion?: string } = {},
): UiBundleManifest {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    throw new Error('UI bundle manifest must be a JSON object.');
  }
  const rec = raw as Record<string, unknown>;
  if (rec['schema_version'] !== UI_BUNDLE_SCHEMA_VERSION) {
    throw new Error(`Unsupported UI bundle schema_version: ${String(rec['schema_version'])}.`);
  }
  const uiVersion = rec['ui_version'];
  if (!isValidUiVersion(uiVersion)) {
    throw new Error('UI bundle manifest has invalid ui_version.');
  }
  const minAppVersion = rec['min_app_version'];
  if (typeof minAppVersion !== 'string' || !parseSemver(minAppVersion)) {
    throw new Error('UI bundle manifest has invalid min_app_version.');
  }
  if (opts.currentAppVersion !== undefined && compareSemver(opts.currentAppVersion, minAppVersion) < 0) {
    throw new Error(`UI bundle requires app >= ${minAppVersion} (current ${opts.currentAppVersion}).`);
  }
  const assetManifestHash = rec['asset_manifest_hash'];
  if (typeof assetManifestHash !== 'string' || !HEX16_RE.test(assetManifestHash)) {
    throw new Error('UI bundle manifest has invalid asset_manifest_hash.');
  }
  const rawFiles = rec['files'];
  if (!rawFiles || typeof rawFiles !== 'object' || Array.isArray(rawFiles)) {
    throw new Error('UI bundle manifest missing files map.');
  }
  const fileKeys = Object.keys(rawFiles).sort();
  if (fileKeys.length === 0 || fileKeys.length > MAX_UI_BUNDLE_FILES) {
    throw new Error(`UI bundle file count ${fileKeys.length} out of bounds.`);
  }
  const files: Record<string, UiBundleFileEntry> = {};
  let totalBytes = 0;
  for (const rel of fileKeys) {
    if (!isAllowedUiBundlePath(rel)) {
      throw new Error(`Disallowed UI bundle path "${rel}".`);
    }
    const entry = (rawFiles as Record<string, unknown>)[rel];
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
      throw new Error(`Invalid file entry for "${rel}".`);
    }
    const er = entry as Record<string, unknown>;
    const bytes = er['bytes'];
    const sha256 = er['sha256'];
    if (
      typeof bytes !== 'number' ||
      !Number.isInteger(bytes) ||
      bytes < 0 ||
      bytes > MAX_UI_BUNDLE_FILE_BYTES
    ) {
      throw new Error(`File "${rel}" exceeds byte budget.`);
    }
    if (typeof sha256 !== 'string' || !HEX64_RE.test(sha256)) {
      throw new Error(`File "${rel}" has invalid sha256 digest.`);
    }
    totalBytes += bytes;
    if (totalBytes > MAX_UI_BUNDLE_TOTAL_BYTES) {
      throw new Error('UI bundle exceeds total byte cap.');
    }
    files[rel] = Object.freeze({ bytes, sha256 });
  }
  if (!files['ui/dist/asset_manifest.json'] || !files['ui/dist/theme.css']) {
    throw new Error('UI bundle missing required ui/dist/asset_manifest.json or ui/dist/theme.css.');
  }

  const rawPlugins = rec['plugins'];
  if (!rawPlugins || typeof rawPlugins !== 'object' || Array.isArray(rawPlugins)) {
    throw new Error('UI bundle manifest missing plugins map.');
  }
  const plugins: Record<string, UiBundlePluginEntry> = {};
  for (const pid of Object.keys(rawPlugins).sort()) {
    if (!PLUGIN_ID_RE.test(pid)) {
      throw new Error(`Invalid plugin identifier "${pid}".`);
    }
    const pe = (rawPlugins as Record<string, unknown>)[pid];
    if (!pe || typeof pe !== 'object' || Array.isArray(pe)) {
      throw new Error(`Invalid plugin entry "${pid}".`);
    }
    const pr = pe as Record<string, unknown>;
    const pfiles = pr['files'];
    const phash = pr['hash'];
    if (
      typeof pfiles !== 'number' ||
      !Number.isInteger(pfiles) ||
      pfiles <= 0 ||
      typeof phash !== 'string' ||
      !HEX16_RE.test(phash)
    ) {
      throw new Error(`Invalid plugin entry metadata for "${pid}".`);
    }
    plugins[pid] = Object.freeze({ files: pfiles, hash: phash });
  }

  let keyId: string | undefined;
  if (rec['key_id'] !== undefined && rec['key_id'] !== null) {
    if (!isValidUiVersion(rec['key_id'])) {
      throw new Error('UI bundle manifest has invalid key_id.');
    }
    keyId = rec['key_id'];
  }
  let signature: string | undefined;
  if (rec['signature'] !== undefined && rec['signature'] !== null) {
    if (typeof rec['signature'] !== 'string' || !HEX128_RE.test(rec['signature'])) {
      throw new Error('UI bundle manifest has invalid Ed25519 signature.');
    }
    signature = rec['signature'];
  }

  return Object.freeze({
    schema_version: UI_BUNDLE_SCHEMA_VERSION,
    ui_version: uiVersion,
    min_app_version: minAppVersion,
    asset_manifest_hash: assetManifestHash,
    files: Object.freeze(files),
    plugins: Object.freeze(plugins),
    ...(keyId !== undefined ? { key_id: keyId } : {}),
    ...(signature !== undefined ? { signature } : {}),
  });
}

/** Deterministic sorted-key UTF-8 signing payload identical to Rust & Swift verifiers. */
export function canonicalUiBundleSigningPayload(manifest: UiBundleManifest): Uint8Array {
  const sortedFiles: Record<string, { bytes: number; sha256: string }> = {};
  for (const k of Object.keys(manifest.files).sort()) {
    const f = manifest.files[k]!;
    sortedFiles[k] = { bytes: f.bytes, sha256: f.sha256 };
  }
  const sortedPlugins: Record<string, { files: number; hash: string }> = {};
  for (const k of Object.keys(manifest.plugins).sort()) {
    const p = manifest.plugins[k]!;
    sortedPlugins[k] = { files: p.files, hash: p.hash };
  }
  const obj: Record<string, unknown> = {
    asset_manifest_hash: manifest.asset_manifest_hash,
    files: sortedFiles,
    ...(manifest.key_id !== undefined ? { key_id: manifest.key_id } : {}),
    min_app_version: manifest.min_app_version,
    plugins: sortedPlugins,
    schema_version: manifest.schema_version,
    ui_version: manifest.ui_version,
  };
  return UTF8.encode(JSON.stringify(obj));
}

function hexToBytes(hex: string): Uint8Array<ArrayBuffer> {
  const buf = new ArrayBuffer(hex.length / 2);
  const out = new Uint8Array(buf);
  for (let i = 0; i < out.length; i += 1) {
    out[i] = Number(`0x${hex.slice(i * 2, i * 2 + 2)}`);
  }
  return out;
}

/** Computes the lowercase hex SHA-256 digest of `data` via Web Crypto. */
export async function sha256Hex(data: Uint8Array): Promise<string> {
  const copy = new Uint8Array(new ArrayBuffer(data.byteLength));
  copy.set(data);
  const digest = await crypto.subtle.digest('SHA-256', copy);
  const bytes = new Uint8Array(digest);
  let out = '';
  for (const b of bytes) out += b.toString(16).padStart(2, '0');
  return out;
}

/** Verifies the Ed25519 signature over `manifest`'s canonical unsigned payload. */
export async function verifyUiBundleSignature(
  manifest: UiBundleManifest,
  publicKeyHex: string,
): Promise<boolean> {
  if (!manifest.signature || !HEX64_RE.test(publicKeyHex)) return false;
  try {
    const key = await crypto.subtle.importKey(
      'raw',
      hexToBytes(publicKeyHex),
      { name: 'Ed25519' },
      false,
      ['verify'],
    );
    const payload = canonicalUiBundleSigningPayload(manifest);
    const payloadCopy = new Uint8Array(new ArrayBuffer(payload.byteLength));
    payloadCopy.set(payload);
    return await crypto.subtle.verify('Ed25519', key, hexToBytes(manifest.signature), payloadCopy);
  } catch {
    return false;
  }
}

/** Normalize preserved navigation route before restoring across a hot-reload. */
export function sanitizePreservedNavigation(raw: unknown): PreservedNavigationState {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return Object.freeze({ pathname: '/', search: '', hash: '', scrollY: 0 });
  }
  const rec = raw as Record<string, unknown>;
  const rawPath = typeof rec['pathname'] === 'string' ? rec['pathname'] : '/';
  const pathname =
    rawPath.startsWith('/') && !rawPath.startsWith('//') && !CONTROL_CHAR_RE.test(rawPath)
      ? rawPath
      : '/';
  const rawSearch = typeof rec['search'] === 'string' ? rec['search'] : '';
  const search =
    (!rawSearch || rawSearch.startsWith('?')) && !CONTROL_CHAR_RE.test(rawSearch) ? rawSearch : '';
  const rawHash = typeof rec['hash'] === 'string' ? rec['hash'] : '';
  const hash =
    (!rawHash || rawHash.startsWith('#')) && !CONTROL_CHAR_RE.test(rawHash) ? rawHash : '';
  const rawY = rec['scrollY'];
  const scrollY = typeof rawY === 'number' && Number.isFinite(rawY) && rawY >= 0 ? Math.round(rawY) : 0;
  return Object.freeze({ pathname, search, hash, scrollY });
}

/**
 * Atomic UI hot-reload state machine mirroring Swift `UIBundleManager` & Rust `UiBundleCache`.
 * Verifies every file SHA-256 (plus optional Ed25519 signature) before swapping the active
 * bundle, enforces the 5s boot-ready timeout, and rolls back + quarantines on any failure.
 */
export class UiBundleHotReloadController {
  readonly #appVersion: string;
  readonly #bundledVersion: string;
  readonly #publicKeyHex: string | null;
  readonly #bootTimeoutMs: number;
  #activeSource: UiBundleSource = 'bundled';
  #activeVersion: string;
  #previousVersion: string | null = null;
  #pendingBootVersion: string | null = null;
  #pinnedToBundled = false;
  #lastError: string | undefined;
  #manifestUrl: string | undefined;
  readonly #quarantined = new Set<string>();
  readonly #releases = new Map<string, ReadonlyMap<string, Uint8Array>>();

  constructor(opts: {
    readonly appVersion: string;
    readonly bundledVersion: string;
    readonly publicKeyHex?: string | null;
    readonly bootTimeoutMs?: number;
    readonly manifestUrl?: string;
  }) {
    if (!parseSemver(opts.appVersion)) {
      throw new Error(`Invalid appVersion "${opts.appVersion}".`);
    }
    if (!isValidUiVersion(opts.bundledVersion)) {
      throw new Error(`Invalid bundledVersion "${opts.bundledVersion}".`);
    }
    this.#appVersion = opts.appVersion;
    this.#bundledVersion = opts.bundledVersion;
    this.#activeVersion = opts.bundledVersion;
    this.#publicKeyHex = opts.publicKeyHex ?? null;
    this.#bootTimeoutMs = opts.bootTimeoutMs ?? UI_BUNDLE_BOOT_TIMEOUT_MS;
    this.#manifestUrl = opts.manifestUrl;
  }

  status(): UiBundleStatus {
    return Object.freeze({
      activeSource: this.#activeSource,
      activeVersion: this.#activeVersion,
      bundledVersion: this.#bundledVersion,
      pinnedToBundled: this.#pinnedToBundled,
      ...(this.#lastError !== undefined ? { lastError: this.#lastError } : {}),
      ...(this.#manifestUrl !== undefined ? { manifestUrl: this.#manifestUrl } : {}),
    });
  }

  isQuarantined(uiVersion: string): boolean {
    return this.#quarantined.has(uiVersion);
  }

  setPinned(pinned: boolean): UiBundleStatus {
    this.#pinnedToBundled = pinned;
    if (pinned) {
      this.#activeSource = 'bundled';
      this.#activeVersion = this.#bundledVersion;
      this.#pendingBootVersion = null;
      this.#lastError = undefined;
    }
    return this.status();
  }

  reset(): UiBundleStatus {
    this.#activeSource = 'bundled';
    this.#activeVersion = this.#bundledVersion;
    this.#previousVersion = null;
    this.#pendingBootVersion = null;
    this.#lastError = undefined;
    this.#quarantined.clear();
    this.#releases.clear();
    return this.status();
  }

  rollback(reason: string): UiBundleStatus {
    const failing =
      this.#pendingBootVersion ?? (this.#activeSource === 'hot_reload' ? this.#activeVersion : null);
    this.#pendingBootVersion = null;
    if (failing) {
      this.#quarantined.add(failing);
      this.#releases.delete(failing);
    }
    this.#lastError = reason;
    if (
      this.#previousVersion &&
      this.#previousVersion !== failing &&
      !this.#quarantined.has(this.#previousVersion) &&
      this.#releases.has(this.#previousVersion)
    ) {
      this.#activeSource = 'hot_reload';
      this.#activeVersion = this.#previousVersion;
      this.#previousVersion = null;
    } else {
      this.#previousVersion = null;
      this.#activeSource = 'bundled';
      this.#activeVersion = this.#bundledVersion;
    }
    return this.status();
  }

  async applyUpdate(opts: {
    readonly rawManifest: unknown;
    readonly fetchFile: (relPath: string) => Promise<Uint8Array>;
    readonly reloadAndAwaitBoot: (uiVersion: string, signal: AbortSignal) => Promise<void>;
  }): Promise<UiBundleCheckResult> {
    if (this.#pinnedToBundled) {
      return Object.freeze({ outcome: 'pinned', status: this.status() });
    }
    let manifest: UiBundleManifest;
    try {
      manifest = validateUiBundleManifest(opts.rawManifest, { currentAppVersion: this.#appVersion });
      if (this.#quarantined.has(manifest.ui_version)) {
        throw new Error(`UI bundle ${manifest.ui_version} is quarantined after a prior failure.`);
      }
      if (this.#publicKeyHex) {
        const ok = await verifyUiBundleSignature(manifest, this.#publicKeyHex);
        if (!ok) throw new Error('UI bundle Ed25519 signature verification failed.');
      }
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      this.#lastError = reason;
      return Object.freeze({ outcome: 'rejected', status: this.status(), reason });
    }

    if (manifest.ui_version === this.#activeVersion && this.#pendingBootVersion === null) {
      return Object.freeze({ outcome: 'up_to_date', status: this.status() });
    }

    // Stage and verify every single file in isolation before touching the active pointer.
    const staged = new Map<string, Uint8Array>();
    try {
      for (const [rel, entry] of Object.entries(manifest.files)) {
        const data = await opts.fetchFile(rel);
        if (data.byteLength !== entry.bytes) {
          throw new Error(`Size mismatch for "${rel}" (expected ${entry.bytes}, got ${data.byteLength}).`);
        }
        const actualSha = await sha256Hex(data);
        if (actualSha !== entry.sha256) {
          throw new Error(`SHA-256 mismatch for "${rel}".`);
        }
        staged.set(rel, data);
      }
      const amBytes = staged.get('ui/dist/asset_manifest.json')!;
      const am = JSON.parse(new TextDecoder().decode(amBytes)) as Record<string, unknown>;
      if (am['schema_version'] !== 1 || am['asset_manifest_hash'] !== manifest.asset_manifest_hash) {
        throw new Error('ui/dist/asset_manifest.json hash does not match ui-bundle-manifest.json.');
      }
    } catch (err) {
      const reason = err instanceof Error ? err.message : String(err);
      this.#lastError = reason;
      return Object.freeze({ outcome: 'rejected', status: this.status(), reason });
    }

    // Atomic activation + bounded boot-ready watchdog with fail-closed rollback.
    const prevHot =
      this.#activeSource === 'hot_reload' &&
      this.#activeVersion !== manifest.ui_version &&
      this.#pendingBootVersion === null
        ? this.#activeVersion
        : this.#previousVersion;
    this.#releases.set(manifest.ui_version, staged);
    this.#previousVersion = prevHot;
    this.#activeSource = 'hot_reload';
    this.#activeVersion = manifest.ui_version;
    this.#pendingBootVersion = manifest.ui_version;

    const ac = new AbortController();
    let timer: ReturnType<typeof setTimeout> | null = null;
    try {
      await Promise.race([
        opts.reloadAndAwaitBoot(manifest.ui_version, ac.signal),
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => {
            ac.abort();
            reject(new Error(`UI bundle ${manifest.ui_version} timed out waiting for boot handshake.`));
          }, this.#bootTimeoutMs);
        }),
      ]);
      this.#pendingBootVersion = null;
      this.#lastError = undefined;
      for (const ver of [...this.#releases.keys()]) {
        if (ver !== this.#activeVersion && ver !== this.#previousVersion) {
          this.#releases.delete(ver);
        }
      }
      return Object.freeze({ outcome: 'updated', status: this.status() });
    } catch (err) {
      ac.abort();
      const reason = err instanceof Error ? err.message : String(err);
      const rolled = this.rollback(reason);
      return Object.freeze({ outcome: 'rolled_back', status: rolled, reason });
    } finally {
      if (timer !== null) clearTimeout(timer);
    }
  }
}
