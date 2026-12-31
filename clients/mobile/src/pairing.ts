// QR pairing URI validation, 8-char Crockford Base32 short-code normalization,
// mandatory origin-confirmation model, and typed pairing error mapping
// (specs/mobile-native.md; mirrors clients/web/src/device_auth.rs).

import {
  APP_VERSION,
  type DiscoveryHandshake,
  type NormalizedServerUrl,
  isSafeExternalUrl,
  isValidBasePath,
  isValidInstanceId,
  normalizeServerUrl,
  proxiedStoreMountFromApiPrefix,
  scrubPairingSecrets,
} from './discovery.js';
import {
  FORBIDDEN_PROTO_KEYS,
  FORBIDDEN_TIER1_KEYS,
  computePrincipalHash,
  normalizePrincipalHandle,
  sha256BytesSync,
} from './registry.js';

export const CROCKFORD_ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
export const SHORT_CODE_LENGTH = 8;
export const MAX_PAIRING_URI_LENGTH = 4_096;
export const MAX_DEVICE_LABEL_LENGTH = 64;
/** Default pairing-code lifetime in milliseconds (mirrors `DEFAULT_PAIR_TTL_SECS` in `clients/web/src/device_auth.rs`). */
export const DEFAULT_PAIR_TTL_MS = 300_000;

export type PairingCodeKind = 'short_code' | 'qr_secret';

export interface ParsedPairingUri {
  readonly v: 1;
  readonly url: NormalizedServerUrl;
  readonly code: string;
  readonly codeKind: PairingCodeKind;
  readonly expectedInstanceId: string | null;
}

export type ParsePairingUriResult =
  | { readonly ok: true; readonly value: ParsedPairingUri }
  | { readonly ok: false; readonly error: string; readonly tailscaleHint?: string };

export const PAIR_ERROR_CODES = Object.freeze([
  'code_expired',
  'code_burned',
  'code_invalid',
  'rate_limited',
  'identity_mismatch',
  'tls_failed',
  'network_error',
] as const);

export type PairErrorCode = (typeof PAIR_ERROR_CODES)[number];

const PAIR_ERROR_SET: ReadonlySet<string> = new Set<string>(PAIR_ERROR_CODES);
const CROCKFORD_SET: ReadonlySet<string> = new Set<string>(CROCKFORD_ALPHABET.split(''));
const QR_SECRET_RE = /^[A-Za-z0-9_-]{16,128}$/;

export interface OriginConfirmation {
  readonly scheme: 'https' | 'http';
  readonly host: string;
  readonly port: number;
  readonly basePath: string;
  readonly origin: string;
  readonly baseUrl: string;
  readonly tls: boolean;
  readonly isCleartextLan: boolean;
  readonly displayName: string | null;
  readonly instanceId: string;
  readonly uiVersion: string;
  readonly protocolVersion: number;
  readonly handshake: DiscoveryHandshake;
  readonly source: 'qr' | 'code';
  readonly code: string;
  readonly codeKind: PairingCodeKind;
  readonly deviceLabel: string;
  readonly duplicatePairingId: string | null;
  readonly replacingPairingId: string | null;
}

export function isPairErrorCode(value: unknown): value is PairErrorCode {
  return typeof value === 'string' && PAIR_ERROR_SET.has(value);
}

/**
 * Normalize an 8-character Crockford Base32 pairing code (case-insensitive,
 * optional hyphens/spaces, `O -> 0`, `I`/`L -> 1`, rejecting `U` and non-alphabet).
 * Matches `normalize_crockford_short_code` in `clients/web/src/device_auth.rs`.
 */
export function normalizeShortCode(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 16) return null;
  let out = '';
  for (let i = 0; i < trimmed.length; i += 1) {
    const ch = trimmed[i]!;
    if (ch === '-' || ch === ' ') continue;
    const upper = ch.toUpperCase();
    let mapped: string;
    if (upper === 'O') mapped = '0';
    else if (upper === 'I' || upper === 'L') mapped = '1';
    else if (CROCKFORD_SET.has(upper)) mapped = upper;
    else return null;
    if (out.length >= SHORT_CODE_LENGTH) return null;
    out += mapped;
  }
  return out.length === SHORT_CODE_LENGTH ? out : null;
}

/** Format a canonical 8-char Crockford Base32 code as `XXXX-XXXX`. */
export function formatShortCode(canonical: string): string {
  const norm = normalizeShortCode(canonical);
  if (!norm) throw new Error('Expected a valid 8-character Crockford Base32 pairing code.');
  return `${norm.slice(0, 4)}-${norm.slice(4)}`;
}

/** Auto-hyphenate live device-code input (`K7M4-P9Q2`) without hiding invalid chars. */
export function formatShortCodeInput(raw: string): string {
  const compact = raw.replace(/[\s-]+/g, '').toUpperCase().slice(0, SHORT_CODE_LENGTH);
  if (compact.length <= 4) return compact;
  return `${compact.slice(0, 4)}-${compact.slice(4)}`;
}

/** Validate a base64url QR pairing secret (128-bit secret is 22 chars). */
export function isValidQrSecret(raw: string): boolean {
  return QR_SECRET_RE.test(raw);
}

/** Normalize a pairing code supplied via QR URI (short code or base64url secret). */
export function parsePairingCode(
  raw: string,
): { readonly code: string; readonly codeKind: PairingCodeKind } | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const short = normalizeShortCode(trimmed);
  if (short) {
    return { code: `${short.slice(0, 4)}-${short.slice(4)}`, codeKind: 'short_code' };
  }
  if (isValidQrSecret(trimmed)) {
    return { code: trimmed, codeKind: 'qr_secret' };
  }
  return null;
}

/** Normalize an optional user-editable device label. */
export function normalizeDeviceLabel(raw: string): string {
  const cleaned = raw.replace(/[\u0000-\u001f\u007f]/g, '').trim().slice(0, MAX_DEVICE_LABEL_LENGTH);
  return cleaned || 'Phone';
}

const NATIVE_PAIR_CANDIDATE_RE = /^impromptu:\/\/pair(?:\/)?(?:[?#]|$)/i;
const WEB_PAIR_CANDIDATE_RE = /^https?:\/\/[^\s?#]+\/pair\/*[?#]/i;
const CLOUD_PAIR_CANDIDATE_RE = /^https?:\/\/[^\s?#]+\?pair=/i;
const QUERY_CODE_PARAM_RE = /[?&]code(?:=|$|&)/i;
const INVALID_FRAGMENT_CODE_CHAR_RE = /[&#?=%+]/;
export const STORE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const ALLOWED_WEB_FRAGMENT_KEYS = new Set(['code', 'store', 'iid', 'v']);
const ALLOWED_NATIVE_FRAGMENT_KEYS = new Set(['code', 'store', 'url', 'iid', 'v']);

function parseFragmentParams(
  rawFragment: string,
  allowedKeys: ReadonlySet<string>,
): { readonly ok: true; readonly params: ReadonlyMap<string, string> } | { readonly ok: false; readonly error: string } {
  if (!rawFragment || rawFragment.includes('#')) {
    return { ok: false, error: 'Pairing link has a malformed pairing code fragment.' };
  }
  const map = new Map<string, string>();
  for (const part of rawFragment.split('&')) {
    const eq = part.indexOf('=');
    if (!part || eq <= 0) {
      return { ok: false, error: 'Pairing link has a malformed pairing code fragment.' };
    }
    const key = part.slice(0, eq);
    const val = part.slice(eq + 1);
    if (!allowedKeys.has(key) || map.has(key) || !val) {
      return { ok: false, error: 'Pairing link has a malformed pairing code fragment.' };
    }
    map.set(key, val);
  }
  return { ok: true, params: map };
}

function decodeFragmentValue(rawValue: string): string | null {
  if (rawValue.includes('+')) return null;
  try {
    const decoded = decodeURIComponent(rawValue);
    if (!decoded || /[\u0000-\u0020\u007f]/.test(decoded)) return null;
    return decoded;
  } catch {
    return null;
  }
}

function resolveStoreTarget(
  rawStore: string,
  baseServerUrl: NormalizedServerUrl | null,
  rawCodeForScrub?: string,
): { readonly ok: true; readonly value: NormalizedServerUrl } | { readonly ok: false; readonly error: string; readonly tailscaleHint?: string } {
  const decoded = decodeFragmentValue(rawStore);
  if (!decoded) {
    return { ok: false, error: 'Pairing link contains an invalid store URL.' };
  }
  let targetInput = decoded;
  if (decoded.startsWith('/')) {
    if (!baseServerUrl) {
      return { ok: false, error: 'Pairing link contains an invalid store URL.' };
    }
    const clean = decoded.length > 1 && decoded.endsWith('/') ? decoded.slice(0, -1) : decoded;
    const prefix = baseServerUrl.basePath ? `${baseServerUrl.basePath}/stores/` : '/stores/';
    let storeId: string | null = null;
    if (clean.startsWith('/stores/')) {
      storeId = clean.slice('/stores/'.length);
    } else if (baseServerUrl.basePath && clean.startsWith(prefix)) {
      storeId = clean.slice(prefix.length);
    }
    if (!storeId || !STORE_ID_RE.test(storeId)) {
      return { ok: false, error: 'Pairing link contains an invalid store mount path.' };
    }
    const resolvedPath = baseServerUrl.basePath
      ? `${baseServerUrl.basePath}/stores/${storeId}`
      : `/stores/${storeId}`;
    targetInput = `${baseServerUrl.origin}${resolvedPath}`;
  }
  const norm = normalizeServerUrl(targetInput, { requireExplicitScheme: true });
  if (!norm.ok) {
    return {
      ok: false,
      error: scrubPairingSecrets(norm.error, rawCodeForScrub ? [rawCodeForScrub] : []),
      ...(norm.tailscaleHint !== undefined ? { tailscaleHint: norm.tailscaleHint } : {}),
    };
  }
  return { ok: true, value: norm.value };
}

/** True when pasted text looks like a native `impromptu://pair`, unified `http(s)://.../pair`, or Cloud Mode B `http(s)://.../?pair=` pairing link. */
export function isPairingUriCandidate(raw: string): boolean {
  const trimmed = raw.trim();
  return (
    NATIVE_PAIR_CANDIDATE_RE.test(trimmed) ||
    WEB_PAIR_CANDIDATE_RE.test(trimmed) ||
    CLOUD_PAIR_CANDIDATE_RE.test(trimmed)
  );
}

/**
 * Parse a strict Cloud Mode B `https://<host>[<base_path>]/?pair=<token>` link
 * (single `pair` query parameter, no fragment, non-`/pair` path, HTTPS only).
 * Mirrors `ImpromptuURI.parseCloudBootstrapPairingURI` in `ServerURL.swift`.
 */
function parseCloudBootstrapPairingUri(
  scheme: string,
  rawAuthority: string,
  rawPath: string,
  rawQuery: string,
  rawFragment: string | null,
  beforeHash: string,
): ParsePairingUriResult {
  if (rawFragment !== null || !rawQuery.startsWith('pair=') || rawQuery.includes('&')) {
    return {
      ok: false,
      error: QUERY_CODE_PARAM_RE.test(beforeHash)
        ? 'Pairing code must not appear in the URL query string. Request a fresh pairing link.'
        : 'Pairing link must not include query parameters.',
    };
  }
  let cleanPath: string;
  if (!rawPath || rawPath === '/') {
    cleanPath = '';
  } else if (rawPath.endsWith('/')) {
    cleanPath = rawPath.slice(0, -1);
    if (cleanPath.endsWith('/')) {
      return { ok: false, error: 'Pairing link path is invalid.' };
    }
  } else {
    cleanPath = rawPath;
  }
  if (cleanPath && !isValidBasePath(cleanPath)) {
    return { ok: false, error: 'Pairing link path is invalid.' };
  }
  if (cleanPath === '/pair' || cleanPath.endsWith('/pair')) {
    return { ok: false, error: 'Pairing link must not include query parameters.' };
  }
  const rawToken = rawQuery.slice('pair='.length);
  const normUrl = normalizeServerUrl(`${scheme}://${rawAuthority}${cleanPath}`, {
    requireExplicitScheme: true,
  });
  if (!normUrl.ok) {
    return {
      ok: false,
      error: scrubPairingSecrets(normUrl.error, rawToken ? [rawToken] : []),
      ...(normUrl.tailscaleHint !== undefined ? { tailscaleHint: normUrl.tailscaleHint } : {}),
    };
  }
  if (normUrl.value.scheme !== 'https') {
    return { ok: false, error: 'HTTPS is required for cloud pairing links.' };
  }
  if (!isValidQrSecret(rawToken)) {
    return { ok: false, error: 'Pairing link contains an invalid pairing code.' };
  }
  return {
    ok: true,
    value: Object.freeze({
      v: 1,
      url: normUrl.value,
      code: rawToken,
      codeKind: 'qr_secret',
      expectedInstanceId: null,
    }),
  };
}

function parseWebPairingUri(trimmed: string): ParsePairingUriResult {
  if (trimmed.includes('\\')) {
    return { ok: false, error: 'Pairing link must not contain backslashes.' };
  }
  const schemeEnd = trimmed.indexOf('://');
  const scheme = trimmed.slice(0, schemeEnd).toLowerCase();
  const afterScheme = trimmed.slice(schemeEnd + 3);
  const authEnd = afterScheme.search(/[/?#]/);
  const rawAuthority = authEnd === -1 ? afterScheme : afterScheme.slice(0, authEnd);
  const rawRest = authEnd === -1 ? '' : afterScheme.slice(authEnd);

  if (!rawAuthority) {
    return { ok: false, error: 'Pairing link is missing a hostname.' };
  }
  if (rawAuthority.includes('@')) {
    return { ok: false, error: 'Pairing link must not contain embedded credentials.' };
  }

  const hashIdx = rawRest.indexOf('#');
  const beforeHash = hashIdx === -1 ? rawRest : rawRest.slice(0, hashIdx);
  const rawFragment = hashIdx === -1 ? null : rawRest.slice(hashIdx + 1);

  const queryIdx = beforeHash.indexOf('?');
  if (queryIdx !== -1) {
    return parseCloudBootstrapPairingUri(
      scheme,
      rawAuthority,
      beforeHash.slice(0, queryIdx),
      beforeHash.slice(queryIdx + 1),
      rawFragment,
      beforeHash,
    );
  }

  const cleanPath = beforeHash.length > 1 && beforeHash.endsWith('/') ? beforeHash.slice(0, -1) : beforeHash;
  if (!cleanPath || !isValidBasePath(cleanPath)) {
    return { ok: false, error: 'Pairing link path is invalid.' };
  }
  if (cleanPath !== '/pair' && !cleanPath.endsWith('/pair')) {
    return { ok: false, error: 'Pairing link must target a /pair URL path.' };
  }
  const basePath = cleanPath === '/pair' ? '' : cleanPath.slice(0, -'/pair'.length);

  const normUrl = normalizeServerUrl(`${scheme}://${rawAuthority}${basePath}`, {
    requireExplicitScheme: true,
  });
  if (!normUrl.ok) {
    return {
      ok: false,
      error: scrubPairingSecrets(normUrl.error),
      ...(normUrl.tailscaleHint !== undefined ? { tailscaleHint: normUrl.tailscaleHint } : {}),
    };
  }
  if (normUrl.value.scheme === 'http' && normUrl.value.hostKind !== 'loopback') {
    return { ok: false, error: 'HTTPS is required for web pairing links outside loopback.' };
  }

  if (rawFragment === null || !rawFragment) {
    return { ok: false, error: 'Pairing link is missing its pairing code fragment.' };
  }
  const fragResult = parseFragmentParams(rawFragment, ALLOWED_WEB_FRAGMENT_KEYS);
  if (!fragResult.ok) {
    return fragResult;
  }
  const frag = fragResult.params;
  const version = frag.get('v');
  if (version !== undefined && version !== '1') {
    return { ok: false, error: 'Unsupported pairing URI version (expected v=1).' };
  }
  const rawCode = frag.get('code');
  if (!rawCode) {
    return { ok: false, error: 'Pairing link is missing its pairing code.' };
  }
  if (INVALID_FRAGMENT_CODE_CHAR_RE.test(rawCode)) {
    return { ok: false, error: 'Pairing link has a malformed pairing code fragment.' };
  }
  const parsedCode = parsePairingCode(rawCode);
  if (!parsedCode) {
    return { ok: false, error: 'Pairing link contains an invalid pairing code.' };
  }

  let targetUrl = normUrl.value;
  const rawStore = frag.get('store');
  if (rawStore !== undefined) {
    const storeRes = resolveStoreTarget(rawStore, normUrl.value, rawCode);
    if (!storeRes.ok) {
      return storeRes;
    }
    targetUrl = storeRes.value;
    if (targetUrl.scheme === 'http' && targetUrl.hostKind !== 'loopback') {
      return { ok: false, error: 'HTTPS is required for web pairing links outside loopback.' };
    }
  }

  let expectedInstanceId: string | null = null;
  const rawIid = frag.get('iid');
  if (rawIid !== undefined) {
    const decodedIid = decodeFragmentValue(rawIid);
    if (!decodedIid || !isValidInstanceId(decodedIid)) {
      return { ok: false, error: 'Pairing link contains an invalid "iid" instance identifier.' };
    }
    expectedInstanceId = decodedIid;
  }

  return {
    ok: true,
    value: Object.freeze({
      v: 1,
      url: targetUrl,
      code: parsedCode.code,
      codeKind: parsedCode.codeKind,
      expectedInstanceId,
    }),
  };
}

/**
 * Parse and strictly validate `impromptu://pair?v=1&url=...&code=...(&iid=...)`,
 * unified `https://<host>[:port][<base_path>]/pair#code=<secret>` (`http://` loopback only),
 * or Cloud Mode B `https://<host>[:port][<base_path>]/?pair=<token>` (HTTPS only).
 * Never echoes pairing secrets, fragments, or embedded credentials in error text.
 */
export function parsePairingUri(raw: string): ParsePairingUriResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: 'Pairing URI is empty.' };
  }
  if (trimmed.length > MAX_PAIRING_URI_LENGTH) {
    return { ok: false, error: 'Pairing URI is too long.' };
  }
  if (/[\u0000-\u0020\u007f]/.test(trimmed)) {
    return { ok: false, error: 'Pairing URI must not contain whitespace or control characters.' };
  }
  if (/^https?:\/\//i.test(trimmed)) {
    return parseWebPairingUri(trimmed);
  }
  if (/^impromptu:\/\/pair(?:\/)?#/i.test(trimmed)) {
    if (trimmed.includes('?')) {
      return { ok: false, error: 'Pairing URI must not mix query parameters with a hash fragment.' };
    }
    const hashIdx = trimmed.indexOf('#');
    const rawFragment = trimmed.slice(hashIdx + 1);
    const fragResult = parseFragmentParams(rawFragment, ALLOWED_NATIVE_FRAGMENT_KEYS);
    if (!fragResult.ok) {
      return fragResult;
    }
    const frag = fragResult.params;
    const version = frag.get('v');
    if (version !== undefined && version !== '1') {
      return { ok: false, error: 'Unsupported pairing URI version (expected v=1).' };
    }
    if (frag.has('store') && frag.has('url')) {
      return { ok: false, error: 'Pairing URI must not specify both "store" and "url".' };
    }
    const rawStore = frag.get('store') ?? frag.get('url');
    if (!rawStore) {
      return { ok: false, error: 'Pairing URI is missing the required "store" parameter.' };
    }
    const rawCode = frag.get('code');
    if (!rawCode || INVALID_FRAGMENT_CODE_CHAR_RE.test(rawCode)) {
      return { ok: false, error: 'Pairing URI contains an invalid pairing code.' };
    }
    const parsedCode = parsePairingCode(rawCode);
    if (!parsedCode) {
      return { ok: false, error: 'Pairing URI contains an invalid pairing code.' };
    }
    const storeRes = resolveStoreTarget(rawStore, null, rawCode);
    if (!storeRes.ok) {
      return storeRes;
    }
    let expectedInstanceId: string | null = null;
    const rawIid = frag.get('iid');
    if (rawIid !== undefined) {
      const decodedIid = decodeFragmentValue(rawIid);
      if (!decodedIid || !isValidInstanceId(decodedIid)) {
        return { ok: false, error: 'Pairing URI contains an invalid "iid" instance identifier.' };
      }
      expectedInstanceId = decodedIid;
    }
    return {
      ok: true,
      value: Object.freeze({
        v: 1,
        url: storeRes.value,
        code: parsedCode.code,
        codeKind: parsedCode.codeKind,
        expectedInstanceId,
      }),
    };
  }
  if (!/^impromptu:\/\/pair(?:\/)?\?/i.test(trimmed)) {
    return { ok: false, error: 'Pairing link must start with impromptu://pair#, impromptu://pair?, or an HTTPS /pair URL.' };
  }
  if (trimmed.includes('#')) {
    return { ok: false, error: 'Pairing URI must not contain a fragment.' };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, error: 'Pairing URI is malformed.' };
  }
  if (
    parsed.protocol !== 'impromptu:' ||
    parsed.hostname.toLowerCase() !== 'pair' ||
    parsed.username ||
    parsed.password ||
    parsed.port ||
    (parsed.pathname !== '' && parsed.pathname !== '/')
  ) {
    return { ok: false, error: 'Pairing URI must target impromptu://pair without credentials or port.' };
  }

  const params = parsed.searchParams;
  for (const key of ['v', 'url', 'code', 'iid'] as const) {
    if (params.getAll(key).length > 1) {
      return { ok: false, error: `Pairing URI contains duplicate "${key}" parameter.` };
    }
  }
  if (params.get('v') !== '1') {
    return { ok: false, error: 'Unsupported pairing URI version (expected v=1).' };
  }
  const rawUrl = params.get('url');
  if (!rawUrl) {
    return { ok: false, error: 'Pairing URI is missing the required "url" parameter.' };
  }
  const normUrl = normalizeServerUrl(rawUrl, { requireExplicitScheme: true });
  if (!normUrl.ok) {
    const rawCodeParam = params.get('code');
    return {
      ok: false,
      error: scrubPairingSecrets(normUrl.error, rawCodeParam ? [rawCodeParam] : []),
      ...(normUrl.tailscaleHint !== undefined ? { tailscaleHint: normUrl.tailscaleHint } : {}),
    };
  }

  const rawCode = params.get('code');
  if (!rawCode) {
    return { ok: false, error: 'Pairing URI is missing the required "code" parameter.' };
  }
  const parsedCode = parsePairingCode(rawCode);
  if (!parsedCode) {
    return { ok: false, error: 'Pairing URI contains an invalid pairing code.' };
  }

  const rawIid = params.get('iid');
  if (rawIid !== null && !isValidInstanceId(rawIid)) {
    return { ok: false, error: 'Pairing URI contains an invalid "iid" instance identifier.' };
  }

  return {
    ok: true,
    value: Object.freeze({
      v: 1,
      url: normUrl.value,
      code: parsedCode.code,
      codeKind: parsedCode.codeKind,
      expectedInstanceId: rawIid,
    }),
  };
}

/** Build the frozen exact-origin confirmation snapshot required before `pair.exchange`. */
export function buildOriginConfirmation(args: {
  readonly url: NormalizedServerUrl;
  readonly handshake: DiscoveryHandshake;
  readonly source: 'qr' | 'code';
  readonly code: string;
  readonly codeKind: PairingCodeKind;
  readonly deviceLabel: string;
  readonly duplicatePairingId: string | null;
  readonly replacingPairingId: string | null;
}): OriginConfirmation {
  return Object.freeze({
    scheme: args.url.scheme,
    host: args.url.host,
    port: args.url.port,
    basePath: args.url.basePath,
    origin: args.url.origin,
    baseUrl: args.url.baseUrl,
    tls: args.url.tls,
    isCleartextLan: args.url.isCleartextLan,
    displayName: args.handshake.display_name,
    instanceId: args.handshake.instance_id,
    uiVersion: args.handshake.ui_version,
    protocolVersion: args.handshake.protocol_version,
    handshake: args.handshake,
    source: args.source,
    code: args.code,
    codeKind: args.codeKind,
    deviceLabel: normalizeDeviceLabel(args.deviceLabel),
    duplicatePairingId: args.duplicatePairingId,
    replacingPairingId: args.replacingPairingId,
  });
}

/** Map an HTTP `POST /api/auth/pair/exchange` failure into a canonical `PairErrorCode`. */
export function classifyPairHttpError(status: number, body: unknown): PairErrorCode {
  if (status === 429) return 'rate_limited';
  if (body && typeof body === 'object' && !Array.isArray(body)) {
    const rec = body as Record<string, unknown>;
    if (isPairErrorCode(rec['code'])) return rec['code'];
    const msg = typeof rec['error'] === 'string' ? rec['error'] : typeof rec['message'] === 'string' ? rec['message'] : '';
    if (/burned|too many failed attempts|already used/i.test(msg)) return 'code_burned';
    if (/expired/i.test(msg) && !/invalid or expired/i.test(msg)) return 'code_expired';
    if (/rate.?limit|too many requests/i.test(msg)) return 'rate_limited';
    if (/identity|instance_id mismatch/i.test(msg)) return 'identity_mismatch';
  }
  if (status === 400 || status === 401 || status === 403 || status === 404 || status === 409 || status === 410) {
    return status === 410 ? 'code_expired' : 'code_invalid';
  }
  return 'network_error';
}

/** User-facing guidance for each canonical `PairErrorCode`. */
export function describePairError(code: PairErrorCode): string {
  switch (code) {
    case 'code_expired':
      return 'This pairing code has expired (codes last 5 minutes). Generate a new one in Settings → Paired Devices on the server.';
    case 'code_burned':
      return 'This pairing code was burned after too many failed attempts or was already used. Generate a fresh code in Settings → Paired Devices on the server.';
    case 'code_invalid':
      return 'Pairing code is invalid. Check the 8-character code (or scan a fresh QR code) and try again.';
    case 'rate_limited':
      return 'Too many pairing attempts. Wait a moment before trying again.';
    case 'identity_mismatch':
      return 'Server identity changed during pairing. Pairing was blocked to protect your credentials.';
    case 'tls_failed':
      return 'TLS certificate verification failed. Confirm the server certificate before pairing.';
    case 'network_error':
      return 'Could not reach the server to complete pairing. Check your connection and try again.';
  }
}

// ── Multi-User M6.1: RFC 8252 OIDC PKCE, HPKE/Wake Envelopes & Deep Links ──

export const OIDC_MOBILE_REDIRECT_URI = 'impromptu://auth/callback' as const;
const PKCE_VERIFIER_RE = /^[A-Za-z0-9._~-]{43,128}$/;
const OIDC_STATE_RE = /^[A-Za-z0-9._~-]{16,256}$/;
const ROUTE_TOKEN_RE = /^[A-Za-z0-9._:-]{1,128}$/;
const WORKBENCH_SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const OPAQUE_ID_RE = /^[A-Za-z0-9._:-]{1,64}$/;
const B64URL_RE = /^[A-Za-z0-9_-]+$/;
const FORBIDDEN_OUTER_PUSH_KEYS: ReadonlySet<string> = new Set([
  'store',
  'store_id',
  'storeId',
  'store_uid',
  'storeUid',
  'route',
  'view',
  'channel',
  'thread',
  'title',
  'body',
  'target',
  'principal',
  'principal_hash',
  'sender_tag',
  'kind',
]);

/** Validate a Workbench space (`store`) ID against `/^[a-z0-9][a-z0-9._-]{0,63}$/`, excluding reserved `"all"`. */
export function isValidWorkbenchSpaceId(value: string): boolean {
  return value !== 'all' && WORKBENCH_SPACE_ID_RE.test(value);
}

export interface InstanceRoute {
  readonly store?: string;
  readonly view: string;
  readonly channel?: string;
  readonly thread?: string;
}

export function parseInstanceRoute(raw: unknown): InstanceRoute | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const rec = raw as Record<string, unknown>;
  const view = rec['view'];
  if (typeof view !== 'string' || !ROUTE_TOKEN_RE.test(view)) return null;
  const store = rec['store'];
  const channel = rec['channel'];
  const thread = rec['thread'];
  if (
    store !== undefined &&
    store !== null &&
    (typeof store !== 'string' || !isValidWorkbenchSpaceId(store))
  ) {
    return null;
  }
  if (channel !== undefined && channel !== null && (typeof channel !== 'string' || !ROUTE_TOKEN_RE.test(channel))) {
    return null;
  }
  if (thread !== undefined && thread !== null && (typeof thread !== 'string' || !ROUTE_TOKEN_RE.test(thread))) {
    return null;
  }
  return Object.freeze({
    ...(typeof store === 'string' ? { store } : {}),
    view,
    ...(typeof channel === 'string' ? { channel } : {}),
    ...(typeof thread === 'string' ? { thread } : {}),
  });
}

const B64URL_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';

function base64UrlEncode(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i]!;
    const hasB1 = i + 1 < bytes.length;
    const hasB2 = i + 2 < bytes.length;
    const b1 = hasB1 ? bytes[i + 1]! : 0;
    const b2 = hasB2 ? bytes[i + 2]! : 0;
    const n = (b0 << 16) | (b1 << 8) | b2;
    out += B64URL_ALPHABET[(n >>> 18) & 0x3f]!;
    out += B64URL_ALPHABET[(n >>> 12) & 0x3f]!;
    if (hasB1) out += B64URL_ALPHABET[(n >>> 6) & 0x3f]!;
    if (hasB2) out += B64URL_ALPHABET[n & 0x3f]!;
  }
  return out;
}

function randomBase64Url(byteCount: number): string {
  const cryptoObj = globalThis.crypto;
  if (!cryptoObj || typeof cryptoObj.getRandomValues !== 'function') {
    throw new Error('Cryptographically secure random generator is unavailable for OIDC PKCE.');
  }
  const bytes = new Uint8Array(byteCount);
  cryptoObj.getRandomValues(bytes);
  return base64UrlEncode(bytes);
}

/** Constant-time ASCII string comparison for PKCE/CSRF checks. */
export function constantTimeEqual(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) {
    diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  }
  return diff === 0;
}

/** Compute unpadded RFC 7636 `S256` PKCE challenge synchronously from a `code_verifier`. */
export function computePkceS256Challenge(codeVerifier: string): string {
  if (!PKCE_VERIFIER_RE.test(codeVerifier)) {
    throw new Error('PKCE code_verifier must be 43-128 unreserved characters.');
  }
  return base64UrlEncode(sha256BytesSync(codeVerifier));
}

export function verifyPkceVerifierMatchesChallenge(
  codeVerifier: string,
  expectedChallenge: string,
): boolean {
  if (!PKCE_VERIFIER_RE.test(codeVerifier) || !B64URL_RE.test(expectedChallenge)) return false;
  return constantTimeEqual(computePkceS256Challenge(codeVerifier), expectedChallenge);
}

export interface OidcPkceRequest {
  readonly baseUrl: string;
  readonly expectedInstanceId: string;
  readonly startUrl: string;
  readonly callbackEndpoint: string;
  readonly exchangeEndpoint: string;
  readonly redirectUri: string;
  readonly state: string;
  readonly codeVerifier: string;
  readonly codeChallenge: string;
  readonly codeChallengeMethod: 'S256';
}

function resolveSameOriginEndpoint(
  url: NormalizedServerUrl,
  rawEndpoint: unknown,
  defaultPath: string,
): string {
  if (typeof rawEndpoint !== 'string' || !rawEndpoint.trim()) {
    return `${url.baseUrl}${defaultPath}`;
  }
  const trimmed = rawEndpoint.trim();
  if (trimmed.startsWith('/')) {
    if (!isValidBasePath(trimmed)) {
      throw new Error(`Invalid OIDC endpoint path "${trimmed}".`);
    }
    return `${url.origin}${trimmed}`;
  }
  if (!isSafeExternalUrl(trimmed)) {
    throw new Error('OIDC endpoint URL must use http(s)://.');
  }
  const parsed = new URL(trimmed);
  if (parsed.origin !== url.origin) {
    throw new Error('OIDC server endpoint must match the paired server origin.');
  }
  return `${parsed.origin}${parsed.pathname.replace(/\/+$/, '')}`;
}

export function isValidMobileOidcRedirectUri(raw: string): boolean {
  return raw === OIDC_MOBILE_REDIRECT_URI;
}

/**
 * Create an RFC 8252 custom-scheme OIDC Authorization Code + PKCE (`S256`) request
 * targeting `/api/auth/oidc/{start,callback,exchange}`.
 */
export function createOidcPkceRequest(args: {
  readonly url: NormalizedServerUrl;
  readonly handshake: DiscoveryHandshake;
  readonly redirectUri?: string;
  readonly state?: string;
  readonly codeVerifier?: string;
}): OidcPkceRequest {
  if (!args.handshake.auth_modes.includes('oidc') || args.handshake.oidc === null) {
    throw new Error('OIDC authentication is not enabled on this server.');
  }
  const redirectUri = args.redirectUri ?? OIDC_MOBILE_REDIRECT_URI;
  if (!isValidMobileOidcRedirectUri(redirectUri)) {
    throw new Error(`Unsupported mobile OIDC redirect_uri (expected ${OIDC_MOBILE_REDIRECT_URI}).`);
  }
  const state = args.state ?? randomBase64Url(24);
  if (!OIDC_STATE_RE.test(state)) {
    throw new Error('OIDC PKCE state is invalid.');
  }
  const codeVerifier = args.codeVerifier ?? randomBase64Url(32);
  if (!PKCE_VERIFIER_RE.test(codeVerifier)) {
    throw new Error('OIDC PKCE code_verifier is invalid.');
  }
  const codeChallenge = computePkceS256Challenge(codeVerifier);
  const oidcMeta = args.handshake.oidc;
  const storeMount = proxiedStoreMountFromApiPrefix(args.handshake.store_api_prefix);
  const startBase = resolveSameOriginEndpoint(
    args.url,
    oidcMeta['start_endpoint'],
    `${storeMount}/api/auth/oidc/start`,
  );
  const callbackEndpoint = resolveSameOriginEndpoint(
    args.url,
    oidcMeta['callback_endpoint'],
    `${storeMount}/api/auth/oidc/callback`,
  );
  const exchangeEndpoint = resolveSameOriginEndpoint(
    args.url,
    oidcMeta['exchange_endpoint'],
    `${storeMount}/api/auth/oidc/exchange`,
  );

  const startUrlObj = new URL(startBase);
  startUrlObj.searchParams.set('redirect_uri', redirectUri);
  startUrlObj.searchParams.set('code_challenge', codeChallenge);
  startUrlObj.searchParams.set('code_challenge_method', 'S256');
  startUrlObj.searchParams.set('state', state);

  return Object.freeze({
    baseUrl: args.url.baseUrl,
    expectedInstanceId: args.handshake.instance_id,
    startUrl: startUrlObj.toString(),
    callbackEndpoint,
    exchangeEndpoint,
    redirectUri,
    state,
    codeVerifier,
    codeChallenge,
    codeChallengeMethod: 'S256',
  });
}

export type OidcCallbackParseResult =
  | { readonly ok: true; readonly code: string; readonly state: string }
  | {
      readonly ok: false;
      readonly code: 'invalid_callback' | 'provider_rejected' | 'state_mismatch';
      readonly error: string;
    };

/**
 * Strictly parse an RFC 8252 `impromptu://auth/callback?code=...&state=...` redirect
 * and reject `error` parameters or `state` mismatches fail-closed.
 */
export function parseOidcCallbackUri(
  rawUri: string,
  expectedState?: string | null,
): OidcCallbackParseResult {
  const trimmed = rawUri.trim();
  if (!trimmed || trimmed.length > MAX_PAIRING_URI_LENGTH || /[\u0000-\u0020\u007f]/.test(trimmed)) {
    return { ok: false, code: 'invalid_callback', error: 'OIDC callback URI is malformed.' };
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, code: 'invalid_callback', error: 'OIDC callback URI is malformed.' };
  }
  const normalizedBase = `${parsed.protocol}//${parsed.host}${parsed.pathname}`.toLowerCase();
  if (normalizedBase !== OIDC_MOBILE_REDIRECT_URI || parsed.hash || parsed.username || parsed.password) {
    return { ok: false, code: 'invalid_callback', error: 'OIDC callback URI did not match impromptu://auth/callback.' };
  }
  const errParam = parsed.searchParams.get('error');
  if (errParam !== null && errParam.trim() !== '') {
    return { ok: false, code: 'provider_rejected', error: 'OIDC provider rejected authentication.' };
  }
  const code = parsed.searchParams.get('code')?.trim() ?? '';
  const state = parsed.searchParams.get('state')?.trim() ?? '';
  if (!code || !state) {
    return { ok: false, code: 'invalid_callback', error: 'OIDC callback URI is missing code or state.' };
  }
  if (expectedState !== undefined && expectedState !== null) {
    if (!constantTimeEqual(state, expectedState)) {
      return { ok: false, code: 'state_mismatch', error: 'OIDC callback state mismatch; login aborted.' };
    }
  }
  return { ok: true, code, state };
}

export interface OidcExchangeSuccess {
  readonly ok: true;
  readonly deviceId: string;
  readonly instanceId: string;
  readonly principal: string;
  readonly principalHash: string;
  readonly scopes: readonly string[];
  readonly accessToken: string;
  readonly refreshToken: string | null;
}

export type OidcExchangeResult =
  | OidcExchangeSuccess
  | {
      readonly ok: false;
      readonly code: 'invalid_callback' | 'provider_rejected' | 'state_mismatch' | 'verifier_mismatch' | 'identity_mismatch' | 'exchange_failed';
      readonly error: string;
    };

/**
 * Exchange an OIDC PKCE callback code at `POST /api/auth/oidc/exchange`, failing closed on
 * state mismatch, PKCE `code_verifier` mismatch, or `instance_id` mismatch.
 */
export async function exchangeOidcPkceCode(args: {
  readonly request: OidcPkceRequest;
  readonly callbackUri: string;
  readonly deviceLabel: string;
  readonly expectedState?: string | null;
  readonly codeVerifier?: string;
  readonly fetch?: typeof fetch;
}): Promise<OidcExchangeResult> {
  const cb = parseOidcCallbackUri(
    args.callbackUri,
    args.expectedState === undefined ? args.request.state : args.expectedState,
  );
  if (!cb.ok) return cb;

  const verifier = (args.codeVerifier ?? args.request.codeVerifier).trim();
  if (!verifyPkceVerifierMatchesChallenge(verifier, args.request.codeChallenge)) {
    return {
      ok: false,
      code: 'verifier_mismatch',
      error: 'OIDC PKCE code_verifier does not match the issued code_challenge.',
    };
  }

  const fetchFn = args.fetch ?? (typeof globalThis.fetch === 'function' ? globalThis.fetch.bind(globalThis) : null);
  if (!fetchFn) {
    return { ok: false, code: 'exchange_failed', error: 'Network fetch is unavailable for OIDC exchange.' };
  }

  let res: Response;
  try {
    res = await fetchFn(args.request.exchangeEndpoint, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      cache: 'no-store',
      body: JSON.stringify({
        code: cb.code,
        code_verifier: verifier,
        redirect_uri: args.request.redirectUri,
        device_label: normalizeDeviceLabel(args.deviceLabel),
        platform: 'web',
        app_version: APP_VERSION,
      }),
    });
  } catch {
    return { ok: false, code: 'exchange_failed', error: 'Could not reach server for OIDC token exchange.' };
  }

  const body: unknown = await res.json().catch(() => null);
  if (!res.ok || !body || typeof body !== 'object' || Array.isArray(body)) {
    return {
      ok: false,
      code: res.status === 401 ? 'verifier_mismatch' : 'exchange_failed',
      error: `OIDC token exchange failed (HTTP ${res.status}).`,
    };
  }
  const rec = body as Record<string, unknown>;
  const instanceId = rec['instance_id'];
  const accessToken = rec['access_token'];
  const principalRaw = rec['principal'];
  const deviceIdRaw = rec['device_id'];
  const refreshTokenRaw = rec['refresh_token'];
  const scopesRaw = rec['scopes'];
  const singleScopeRaw = rec['scope'];

  if (typeof instanceId !== 'string' || instanceId !== args.request.expectedInstanceId) {
    return {
      ok: false,
      code: 'identity_mismatch',
      error: describePairError('identity_mismatch'),
    };
  }
  const principal = typeof principalRaw === 'string' ? normalizePrincipalHandle(principalRaw) : null;
  if (!principal || typeof accessToken !== 'string' || !accessToken.trim()) {
    return { ok: false, code: 'exchange_failed', error: 'Server returned malformed OIDC token payload.' };
  }
  const scopes: string[] = Array.isArray(scopesRaw) && scopesRaw.every((s) => typeof s === 'string')
    ? [...scopesRaw]
    : typeof singleScopeRaw === 'string' && singleScopeRaw.trim()
      ? [singleScopeRaw.trim()]
      : [];
  const deviceId =
    typeof deviceIdRaw === 'string' && deviceIdRaw.trim()
      ? deviceIdRaw.trim()
      : `oidc-${computePrincipalHash(null, true, principal).slice(0, 12)}`;
  const refreshToken = typeof refreshTokenRaw === 'string' && refreshTokenRaw.trim() ? refreshTokenRaw.trim() : null;

  return {
    ok: true,
    deviceId,
    instanceId,
    principal,
    principalHash: computePrincipalHash(null, true, principal),
    scopes: Object.freeze(scopes),
    accessToken,
    refreshToken,
  };
}

export type PushRelayEnvelope =
  | {
      readonly v: 1;
      readonly mode: 'e2ee';
      readonly rid: string;
      readonly mid: string;
      readonly enc: string;
      readonly ct: string;
    }
  | {
      readonly v: 1;
      readonly mode: 'wake';
      readonly rid: string;
      readonly mid: string;
    };

export interface DecryptedPushPlaintext {
  readonly v: 1;
  readonly kind: string;
  readonly title: string;
  readonly body: string;
  readonly route: InstanceRoute;
  readonly seq: number;
  readonly badge: number;
  readonly ts_ms: number;
  readonly sender_tag?: string;
}

/**
 * Strictly validate an outer push relay envelope (`specs/multi-user.md`).
 * Enforces ZERO `store_id` or target metadata in both outer `e2ee` and `mode = "wake"`
 * envelopes (`wake` stays strictly `{ v: 1, mode: 'wake', rid, mid }`).
 */
export function validateOuterPushEnvelope(
  raw: unknown,
): { readonly ok: true; readonly value: PushRelayEnvelope } | { readonly ok: false; readonly error: string } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ok: false, error: 'Push envelope must be an object.' };
  }
  const proto = Object.getPrototypeOf(raw);
  if (proto !== Object.prototype && proto !== null) {
    return { ok: false, error: 'Push envelope must be a plain object.' };
  }
  const rec = raw as Record<string, unknown>;
  for (const key of Object.getOwnPropertyNames(rec)) {
    if (FORBIDDEN_PROTO_KEYS.has(key) || FORBIDDEN_TIER1_KEYS.has(key)) {
      return { ok: false, error: `Push envelope contains forbidden key "${key}".` };
    }
    if (FORBIDDEN_OUTER_PUSH_KEYS.has(key)) {
      return { ok: false, error: `Outer push envelope must not leak target field "${key}".` };
    }
  }
  if (rec['v'] !== 1) {
    return { ok: false, error: 'Unsupported push envelope version.' };
  }
  const mode = rec['mode'];
  const rid = rec['rid'];
  const mid = rec['mid'];
  if (typeof rid !== 'string' || !OPAQUE_ID_RE.test(rid) || typeof mid !== 'string' || !OPAQUE_ID_RE.test(mid)) {
    return { ok: false, error: 'Push envelope rid/mid is invalid.' };
  }
  if (mode === 'wake') {
    const allowedWake = new Set(['v', 'mode', 'rid', 'mid']);
    for (const key of Object.getOwnPropertyNames(rec)) {
      if (!allowedWake.has(key)) {
        return { ok: false, error: `Zero-content wake envelope forbids extra key "${key}".` };
      }
    }
    return { ok: true, value: Object.freeze({ v: 1, mode: 'wake', rid, mid }) };
  }
  if (mode === 'e2ee') {
    const allowedE2ee = new Set(['v', 'mode', 'rid', 'mid', 'enc', 'ct']);
    for (const key of Object.getOwnPropertyNames(rec)) {
      if (!allowedE2ee.has(key)) {
        return { ok: false, error: `Outer e2ee envelope forbids extra key "${key}".` };
      }
    }
    const enc = rec['enc'];
    const ct = rec['ct'];
    if (typeof enc !== 'string' || !B64URL_RE.test(enc) || typeof ct !== 'string' || !B64URL_RE.test(ct)) {
      return { ok: false, error: 'E2EE push envelope requires valid enc and ct fields.' };
    }
    return { ok: true, value: Object.freeze({ v: 1, mode: 'e2ee', rid, mid, enc, ct }) };
  }
  return { ok: false, error: 'Push envelope mode must be "e2ee" or "wake".' };
}

/** Parse and strictly validate decrypted HPKE push plaintext carrying `route.store`. */
export function parseDecryptedPushPlaintext(
  raw: unknown,
): { readonly ok: true; readonly value: DecryptedPushPlaintext } | { readonly ok: false; readonly error: string } {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ok: false, error: 'Decrypted push plaintext must be an object.' };
  }
  const rec = raw as Record<string, unknown>;
  for (const key of Object.getOwnPropertyNames(rec)) {
    if (FORBIDDEN_PROTO_KEYS.has(key) || FORBIDDEN_TIER1_KEYS.has(key)) {
      return { ok: false, error: `Decrypted push plaintext contains forbidden key "${key}".` };
    }
  }
  if (rec['v'] !== 1) {
    return { ok: false, error: 'Unsupported push plaintext version.' };
  }
  const route = parseInstanceRoute(rec['route']);
  if (!route) {
    return { ok: false, error: 'Decrypted push plaintext contains invalid route.' };
  }
  const kind = typeof rec['kind'] === 'string' && rec['kind'].trim() ? rec['kind'].trim() : 'inbox';
  const title = typeof rec['title'] === 'string' ? rec['title'] : '';
  const body = typeof rec['body'] === 'string' ? rec['body'] : '';
  const seq = typeof rec['seq'] === 'number' && Number.isSafeInteger(rec['seq']) && rec['seq'] >= 0 ? rec['seq'] : 0;
  const badge = typeof rec['badge'] === 'number' && Number.isSafeInteger(rec['badge']) && rec['badge'] >= 0 ? rec['badge'] : 0;
  const tsMs = typeof rec['ts_ms'] === 'number' && Number.isFinite(rec['ts_ms']) ? Math.trunc(rec['ts_ms']) : 0;
  const senderTag = typeof rec['sender_tag'] === 'string' && rec['sender_tag'].trim() ? rec['sender_tag'].trim() : undefined;
  return {
    ok: true,
    value: Object.freeze({
      v: 1,
      kind,
      title,
      body,
      route,
      seq,
      badge,
      ts_ms: tsMs,
      ...(senderTag !== undefined ? { sender_tag: senderTag } : {}),
    }),
  };
}

/** Build a Zone B Workbench deep-link URL (`https://.../?store=<id>&...`) from an `InstanceRoute`. */
export function buildWorkbenchDeepLinkUrl(baseUrl: string, route: InstanceRoute): string {
  const norm = normalizeServerUrl(baseUrl, { requireExplicitScheme: true });
  if (!norm.ok) {
    throw new Error(`Invalid baseUrl for deep link: ${norm.error}`);
  }
  const parsedRoute = parseInstanceRoute(route);
  if (!parsedRoute) {
    throw new Error('Invalid route for Workbench deep link.');
  }
  const url = new URL(`${norm.value.baseUrl}/`);
  if (parsedRoute.store) url.searchParams.set('store', parsedRoute.store);
  if (parsedRoute.view) url.searchParams.set('view', parsedRoute.view);
  if (parsedRoute.channel) url.searchParams.set('channel', parsedRoute.channel);
  if (parsedRoute.thread) url.searchParams.set('thread', parsedRoute.thread);
  return url.toString();
}

/** Parse a Zone B `/?store=<id>&...` or `impromptu://open?store=<id>&...` deep link. */
export function parseWorkbenchDeepLinkUrl(
  rawUrl: string,
):
  | { readonly ok: true; readonly baseUrl: string | null; readonly instanceId: string | null; readonly route: InstanceRoute }
  | { readonly ok: false; readonly error: string } {
  const trimmed = rawUrl.trim();
  if (!trimmed || trimmed.length > MAX_PAIRING_URI_LENGTH || /[\u0000-\u0020\u007f]/.test(trimmed)) {
    return { ok: false, error: 'Deep link URL is malformed.' };
  }
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return { ok: false, error: 'Deep link URL is malformed.' };
  }
  const view = url.searchParams.get('view')?.trim() || 'chat';
  const store = url.searchParams.get('store')?.trim() ?? undefined;
  const channel = url.searchParams.get('channel')?.trim() ?? undefined;
  const thread = url.searchParams.get('thread')?.trim() ?? undefined;
  const route = parseInstanceRoute({
    ...(store !== undefined ? { store } : {}),
    view,
    ...(channel !== undefined ? { channel } : {}),
    ...(thread !== undefined ? { thread } : {}),
  });
  if (!route) {
    return { ok: false, error: 'Deep link contains invalid route or store parameters.' };
  }
  if (url.protocol === 'impromptu:') {
    if (url.host.toLowerCase() !== 'open') {
      return { ok: false, error: 'Unsupported impromptu:// deep-link action.' };
    }
    const iid = url.searchParams.get('instance')?.trim() ?? null;
    if (iid !== null && !isValidInstanceId(iid)) {
      return { ok: false, error: 'Deep link contains invalid instance identifier.' };
    }
    return { ok: true, baseUrl: null, instanceId: iid, route };
  }
  const basePath = url.pathname.replace(/\/+$/, '');
  const norm = normalizeServerUrl(`${url.origin}${basePath}`, { requireExplicitScheme: true });
  if (!norm.ok) {
    return { ok: false, error: norm.error };
  }
  return { ok: true, baseUrl: norm.value.baseUrl, instanceId: null, route };
}
