// QR pairing URI validation, 8-char Crockford Base32 short-code normalization,
// mandatory origin-confirmation model, and typed pairing error mapping
// (specs/mobile-native.md §2.4, §4.2; mirrors ui/src/device_auth.rs).

import {
  type DiscoveryHandshake,
  type NormalizedServerUrl,
  isValidBasePath,
  isValidInstanceId,
  normalizeServerUrl,
  scrubPairingSecrets,
} from './discovery.js';

export const CROCKFORD_ALPHABET = '0123456789ABCDEFGHJKMNPQRSTVWXYZ';
export const SHORT_CODE_LENGTH = 8;
export const MAX_PAIRING_URI_LENGTH = 4_096;
export const MAX_DEVICE_LABEL_LENGTH = 64;
/** Default pairing-code lifetime in milliseconds (mirrors `DEFAULT_PAIR_TTL_SECS` in `ui/src/device_auth.rs`). */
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
 * Matches `normalize_crockford_short_code` in `ui/src/device_auth.rs`.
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

const NATIVE_PAIR_CANDIDATE_RE = /^impromptu:\/\/pair(?:\/)?(?:\?|$)/i;
const WEB_PAIR_CANDIDATE_RE = /^https?:\/\/[^\s?#]+\/pair\/*[?#]/i;
const QUERY_CODE_PARAM_RE = /[?&]code(?:=|$|&)/i;
const INVALID_FRAGMENT_CODE_CHAR_RE = /[&#?=%+]/;

/** True when pasted text looks like a native `impromptu://pair` or unified `http(s)://.../pair` pairing link. */
export function isPairingUriCandidate(raw: string): boolean {
  const trimmed = raw.trim();
  return NATIVE_PAIR_CANDIDATE_RE.test(trimmed) || WEB_PAIR_CANDIDATE_RE.test(trimmed);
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

  if (beforeHash.includes('?')) {
    return {
      ok: false,
      error: QUERY_CODE_PARAM_RE.test(beforeHash)
        ? 'Pairing code must not appear in the URL query string. Request a fresh pairing link.'
        : 'Pairing link must not include query parameters.',
    };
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
  if (!rawFragment.startsWith('code=')) {
    return { ok: false, error: 'Pairing link has a malformed pairing code fragment.' };
  }
  const rawCode = rawFragment.slice('code='.length);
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

  return {
    ok: true,
    value: Object.freeze({
      v: 1,
      url: normUrl.value,
      code: parsedCode.code,
      codeKind: parsedCode.codeKind,
      expectedInstanceId: null,
    }),
  };
}

/**
 * Parse and strictly validate either `impromptu://pair?v=1&url=...&code=...(&iid=...)`
 * or unified `https://<host>[:port][<base_path>]/pair#code=<secret>` (`http://` loopback only).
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
  if (!/^impromptu:\/\/pair(?:\/)?\?/i.test(trimmed)) {
    return { ok: false, error: 'Pairing link must start with impromptu://pair? or an HTTPS /pair URL.' };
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
