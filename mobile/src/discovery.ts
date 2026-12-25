// Zone A server URL normalization, discovery handshake, and protocol-skew checks
// (specs/mobile-native.md §2.4, §3.1, §3.4, §6).

/** Canonical native shell version stamped by `mobile/scripts/release_meta.py`. */
export const APP_VERSION = '0.0.1621';
export const APP_MIN_PROTO = 1;
export const APP_MAX_PROTO = 1;
export const IMP_HOST_VERSION = 1;
export const DEFAULT_PROBE_TIMEOUT_MS = 3_000;
export const MAX_SERVER_URL_LENGTH = 2_048;
export const TAILSCALE_SERVE_HINT =
  'Run `imp setup tailscale` (or `tailscale serve --bg 7700`) on your server to expose an HTTPS *.ts.net URL, then open Settings → Paired Devices to pair.';
/** User-facing guidance shown when a verified server omits `device_pair` from `auth_modes`. */
export const DEVICE_PAIR_DISABLED_HINT =
  'Device pairing is disabled on this server. Set `device_auth = true` under `[ui]` in config.toml (or run `imp setup tailscale`), restart the server, and generate a code in Settings → Paired Devices.';

export type HostKind = 'tailscale_dns' | 'tailscale_cgnat' | 'loopback' | 'lan' | 'public';

export interface NormalizedServerUrl {
  readonly baseUrl: string;
  readonly origin: string;
  readonly scheme: 'https' | 'http';
  readonly host: string;
  readonly port: number;
  readonly explicitPort: boolean;
  readonly basePath: string;
  readonly tls: boolean;
  readonly hostKind: HostKind;
  readonly isCleartext: boolean;
  readonly isCleartextLan: boolean;
  readonly tailscaleHint: string | null;
}

export type NormalizeUrlResult =
  | { readonly ok: true; readonly value: NormalizedServerUrl }
  | { readonly ok: false; readonly error: string; readonly tailscaleHint?: string };

export interface NormalizeUrlOptions {
  readonly requireExplicitScheme?: boolean;
}

export interface DiscoveryLimits {
  readonly max_blob_bytes: number;
  readonly sse_max_gap: number;
}

export interface DiscoveryPush {
  readonly enabled: boolean;
  readonly modes: readonly string[];
  readonly webpush_vapid_pubkey: string | null;
}

export interface DiscoveryHandshake {
  readonly service: 'impromptu';
  readonly instance_id: string;
  readonly display_name: string | null;
  readonly protocol_version: number;
  readonly min_protocol_version: number;
  readonly ui_version: string;
  readonly asset_manifest_hash: string;
  readonly schema_version: number;
  readonly min_client_schema: number;
  readonly base_path: string;
  readonly auth_modes: readonly string[];
  readonly capabilities: readonly string[];
  readonly limits: DiscoveryLimits;
  readonly push: DiscoveryPush;
  readonly oidc: Readonly<Record<string, unknown>> | null;
}

export type ProtocolCompatibility =
  | { readonly status: 'compatible'; readonly negotiatedVersion: number }
  | { readonly status: 'server_too_old'; readonly badge: 'Update needed'; readonly message: string }
  | { readonly status: 'server_too_new'; readonly badge: 'Update needed'; readonly message: string }
  | { readonly status: 'invalid_range'; readonly badge: 'Update needed'; readonly message: string };

export type ServerProbeResult =
  | { readonly status: 'ok'; readonly baseUrl: string; readonly handshake: DiscoveryHandshake }
  | {
      readonly status: 'sso_required';
      readonly baseUrl: string;
      readonly httpStatus: number;
      readonly location?: string;
    }
  | { readonly status: 'legacy'; readonly baseUrl: string; readonly httpStatus: number }
  | {
      readonly status: 'unreachable';
      readonly baseUrl: string;
      readonly error: string;
      readonly tlsFailed?: boolean;
    };

const INSTANCE_ID_RE = /^[A-Za-z0-9._:-]{1,128}$/;
const SCHEME_PREFIX_RE = /^([a-zA-Z][a-zA-Z0-9+.-]*):/;
const HOST_PORT_TAIL_RE = /^\d{1,5}(?:[/?#]|$)/;
const CONTROL_OR_SPACE_RE = /[\u0000-\u0020\u007f]/;
const ENCODED_TRAVERSAL_RE = /%2[ef]|%5c/i;
const TLS_ERROR_RE = /(?:^|[^a-z0-9])(?:tls|ssl|cert|certificate|handshake|ats|sec_error|err_cert)(?:$|[^a-z0-9])/i;
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const FORBIDDEN_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

export function isValidInstanceId(value: string): boolean {
  return value !== '.' && value !== '..' && INSTANCE_ID_RE.test(value);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function hasForbiddenOwnKey(obj: Record<string, unknown>): boolean {
  for (const key of Object.getOwnPropertyNames(obj)) {
    if (FORBIDDEN_KEYS.has(key)) return true;
  }
  return false;
}

function isNonNegInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === 'string');
}

function parseIpv4(host: string): readonly [number, number, number, number] | null {
  const parts = host.split('.');
  if (parts.length !== 4) return null;
  const nums: number[] = [];
  for (const part of parts) {
    if (!/^(?:0|[1-9]\d{0,2})$/.test(part)) return null;
    const n = Number(part);
    if (n < 0 || n > 255) return null;
    nums.push(n);
  }
  return [nums[0]!, nums[1]!, nums[2]!, nums[3]!];
}

/** Classify a normalized lowercase hostname for TLS/LAN/Tailscale guidance. */
export function classifyHost(hostname: string): HostKind {
  const h = hostname.trim().toLowerCase();
  if (!h) return 'public';
  if (h.startsWith('[') && h.endsWith(']')) {
    const inner = h.slice(1, -1);
    if (inner === '::1' || inner === '0:0:0:0:0:0:0:1') return 'loopback';
    if (/^(?:fc|fd)[0-9a-f]{2}:/.test(inner) || /^fe[89ab][0-9a-f]:/.test(inner)) return 'lan';
    return 'public';
  }
  const v4 = parseIpv4(h);
  if (v4) {
    const [a, b] = v4;
    if (a === 127) return 'loopback';
    if (a === 100 && b >= 64 && b <= 127) return 'tailscale_cgnat';
    if (
      a === 10 ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      (a === 169 && b === 254)
    ) {
      return 'lan';
    }
    return 'public';
  }
  if (h === 'localhost' || h.endsWith('.localhost')) return 'loopback';
  if (h.endsWith('.ts.net')) return 'tailscale_dns';
  if (h.endsWith('.local') || !h.includes('.')) return 'lan';
  return 'public';
}

export function isValidBasePath(path: string): boolean {
  if (path === '') return true;
  if (!path.startsWith('/') || path.endsWith('/') || path.includes('\\') || path.includes('//')) {
    return false;
  }
  if (ENCODED_TRAVERSAL_RE.test(path)) return false;
  return path
    .slice(1)
    .split('/')
    .every((seg) => seg.length > 0 && seg !== '.' && seg !== '..');
}

/**
 * Normalize and validate a user-entered or QR-supplied Impromptu server URL.
 * Defaults to `https://` unless `requireExplicitScheme` is set, strips trailing
 * slashes, rejects non-`http(s)`, embedded credentials, query/fragment, and
 * cleartext `http://` on public or Tailscale hosts (specs/mobile-native.md §6).
 */
export function normalizeServerUrl(raw: string, opts: NormalizeUrlOptions = {}): NormalizeUrlResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: 'Enter a server URL (for example https://home.example.ts.net).' };
  }
  if (trimmed.length > MAX_SERVER_URL_LENGTH) {
    return { ok: false, error: 'Server URL is too long.' };
  }
  if (CONTROL_OR_SPACE_RE.test(trimmed) || trimmed.includes('\\')) {
    return { ok: false, error: 'Server URL must not contain spaces, control characters, or backslashes.' };
  }
  if (trimmed.startsWith('//')) {
    return { ok: false, error: 'Server URL must include an explicit http:// or https:// scheme.' };
  }

  let candidate = trimmed;
  const hasSlashScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(trimmed);
  if (hasSlashScheme) {
    const scheme = trimmed.slice(0, trimmed.indexOf(':')).toLowerCase();
    if (scheme !== 'http' && scheme !== 'https') {
      return { ok: false, error: `Unsupported URL scheme "${scheme}:". Only https:// and local http:// are allowed.` };
    }
  } else {
    const m = SCHEME_PREFIX_RE.exec(trimmed);
    if (m) {
      const rest = trimmed.slice(m[0].length);
      if (!HOST_PORT_TAIL_RE.test(rest)) {
        return {
          ok: false,
          error: `Unsupported URL scheme "${m[1]!.toLowerCase()}:". Only https:// and local http:// are allowed.`,
        };
      }
    }
    if (opts.requireExplicitScheme) {
      return { ok: false, error: 'Pairing URL must start with https:// or http://.' };
    }
    candidate = `https://${trimmed}`;
  }

  const afterScheme = candidate.slice(candidate.indexOf('://') + 3);
  const authEnd = afterScheme.search(/[/?#]/);
  const rawAuthority = authEnd === -1 ? afterScheme : afterScheme.slice(0, authEnd);
  const rawRest = authEnd === -1 ? '' : afterScheme.slice(authEnd);

  if (!rawAuthority) {
    return { ok: false, error: 'Server URL is missing a hostname.' };
  }
  if (rawAuthority.includes('@')) {
    return { ok: false, error: 'Server URL must not contain embedded user:pass@ credentials.' };
  }
  if (rawRest.includes('?') || rawRest.includes('#')) {
    return { ok: false, error: 'Server URL must not include query parameters or fragments.' };
  }
  if (rawRest) {
    if (ENCODED_TRAVERSAL_RE.test(rawRest)) {
      return { ok: false, error: 'Server URL path contains disallowed encoded traversal characters.' };
    }
    const strippedRaw = rawRest.replace(/\/+$/, '');
    if (strippedRaw && !isValidBasePath(strippedRaw)) {
      return { ok: false, error: 'Server URL path must not contain empty, ".", or ".." segments.' };
    }
  }

  let parsed: URL;
  try {
    parsed = new URL(candidate);
  } catch {
    return { ok: false, error: 'Enter a valid http:// or https:// server URL.' };
  }

  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    return { ok: false, error: 'Only https:// and local http:// server URLs are allowed.' };
  }
  if (parsed.username || parsed.password) {
    return { ok: false, error: 'Server URL must not contain embedded user:pass@ credentials.' };
  }
  if (!parsed.hostname) {
    return { ok: false, error: 'Server URL is missing a hostname.' };
  }
  if (parsed.search || parsed.hash) {
    return { ok: false, error: 'Server URL must not include query parameters or fragments.' };
  }

  const scheme: 'https' | 'http' = parsed.protocol === 'https:' ? 'https' : 'http';
  const host = parsed.hostname.toLowerCase();
  const defaultPort = scheme === 'https' ? 443 : 80;
  const explicitPort = parsed.port !== '';
  const port = explicitPort ? Number(parsed.port) : defaultPort;
  const basePath = parsed.pathname.replace(/\/+$/, '');
  if (!isValidBasePath(basePath)) {
    return { ok: false, error: 'Server URL base path is invalid.' };
  }

  const hostKind = classifyHost(host);
  const tls = scheme === 'https';
  const isCleartext = !tls;
  const isLocal = hostKind === 'lan' || hostKind === 'loopback';

  if (isCleartext && !isLocal) {
    if (hostKind === 'tailscale_cgnat' || hostKind === 'tailscale_dns') {
      return {
        ok: false,
        error: 'HTTPS is required for Tailscale hosts (100.64.0.0/10 and *.ts.net).',
        tailscaleHint: TAILSCALE_SERVE_HINT,
      };
    }
    return {
      ok: false,
      error: 'HTTPS is required for public server hosts. Cleartext http:// is allowed only on local LAN or loopback.',
    };
  }

  const origin = `${scheme}://${host}${explicitPort ? `:${port}` : ''}`;
  const baseUrl = `${origin}${basePath}`;
  const tailscaleHint = hostKind === 'tailscale_cgnat' ? TAILSCALE_SERVE_HINT : null;

  return {
    ok: true,
    value: Object.freeze({
      baseUrl,
      origin,
      scheme,
      host,
      port,
      explicitPort,
      basePath,
      tls,
      hostKind,
      isCleartext,
      isCleartextLan: isCleartext && isLocal,
      tailscaleHint,
    }),
  };
}

/** Return the Tailscale serve hint for bare 100.64.0.0/10 or unreachable LAN hosts. */
export function resolveTailscaleHint(
  parsed: NormalizedServerUrl | null,
  unreachable = false,
): string | null {
  if (!parsed) return null;
  if (parsed.hostKind === 'tailscale_cgnat') return TAILSCALE_SERVE_HINT;
  if (unreachable && parsed.hostKind === 'lan') return TAILSCALE_SERVE_HINT;
  return null;
}

/** Validate a URL for `system.openExternal` (strictly `http:` or `https:`, no credentials). */
export function isSafeExternalUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_SERVER_URL_LENGTH || CONTROL_OR_SPACE_RE.test(trimmed)) {
    return false;
  }
  try {
    const u = new URL(trimmed);
    if (u.protocol !== 'https:' && u.protocol !== 'http:') return false;
    if (u.username || u.password || !u.hostname) return false;
    const afterScheme = trimmed.slice(trimmed.indexOf('://') + 3);
    const authEnd = afterScheme.search(/[/?#]/);
    const authority = authEnd === -1 ? afterScheme : afterScheme.slice(0, authEnd);
    return !authority.includes('@');
  } catch {
    return false;
  }
}

/** Parse and validate a `GET /.well-known/impromptu` / `GET /api/hello` payload. */
export function parseDiscoveryHandshake(
  raw: unknown,
): { readonly ok: true; readonly value: DiscoveryHandshake } | { readonly ok: false; readonly error: string } {
  if (!isPlainObject(raw) || hasForbiddenOwnKey(raw)) {
    return { ok: false, error: 'Discovery response is not a valid JSON object.' };
  }
  if (raw['service'] !== 'impromptu') {
    return { ok: false, error: 'Discovery response rejected: service must be "impromptu".' };
  }
  const instanceId = raw['instance_id'];
  if (typeof instanceId !== 'string' || !isValidInstanceId(instanceId)) {
    return { ok: false, error: 'Discovery response is missing a valid instance_id.' };
  }
  const displayName = raw['display_name'];
  if (displayName !== null && typeof displayName !== 'string') {
    return { ok: false, error: 'Discovery response has an invalid display_name.' };
  }
  const protocolVersion = raw['protocol_version'];
  const minProtocolVersion = raw['min_protocol_version'];
  if (!isNonNegInt(protocolVersion) || !isNonNegInt(minProtocolVersion)) {
    return { ok: false, error: 'Discovery response has invalid protocol_version fields.' };
  }
  const uiVersion = raw['ui_version'];
  const assetManifestHash = raw['asset_manifest_hash'];
  if (typeof uiVersion !== 'string' || !uiVersion.trim() || typeof assetManifestHash !== 'string') {
    return { ok: false, error: 'Discovery response is missing ui_version or asset_manifest_hash.' };
  }
  const schemaVersion = raw['schema_version'];
  const minClientSchema = raw['min_client_schema'];
  if (!isNonNegInt(schemaVersion) || !isNonNegInt(minClientSchema)) {
    return { ok: false, error: 'Discovery response has invalid schema_version fields.' };
  }
  const basePath = raw['base_path'];
  if (typeof basePath !== 'string' || !isValidBasePath(basePath)) {
    return { ok: false, error: 'Discovery response has an invalid base_path.' };
  }
  const authModes = raw['auth_modes'];
  const capabilities = raw['capabilities'];
  if (!isStringArray(authModes) || !isStringArray(capabilities)) {
    return { ok: false, error: 'Discovery response has invalid auth_modes or capabilities.' };
  }
  const limitsRaw = raw['limits'];
  if (
    !isPlainObject(limitsRaw) ||
    hasForbiddenOwnKey(limitsRaw) ||
    !isNonNegInt(limitsRaw['max_blob_bytes']) ||
    !isNonNegInt(limitsRaw['sse_max_gap'])
  ) {
    return { ok: false, error: 'Discovery response has invalid limits.' };
  }
  const pushRaw = raw['push'];
  if (
    !isPlainObject(pushRaw) ||
    hasForbiddenOwnKey(pushRaw) ||
    typeof pushRaw['enabled'] !== 'boolean' ||
    !isStringArray(pushRaw['modes']) ||
    (pushRaw['webpush_vapid_pubkey'] !== null && typeof pushRaw['webpush_vapid_pubkey'] !== 'string')
  ) {
    return { ok: false, error: 'Discovery response has invalid push metadata.' };
  }
  const oidcRaw = raw['oidc'];
  if (oidcRaw !== null && (!isPlainObject(oidcRaw) || hasForbiddenOwnKey(oidcRaw))) {
    return { ok: false, error: 'Discovery response has invalid oidc metadata.' };
  }

  return {
    ok: true,
    value: Object.freeze({
      service: 'impromptu',
      instance_id: instanceId,
      display_name: displayName === null ? null : displayName.trim() || null,
      protocol_version: protocolVersion,
      min_protocol_version: minProtocolVersion,
      ui_version: uiVersion.trim(),
      asset_manifest_hash: assetManifestHash.trim(),
      schema_version: schemaVersion,
      min_client_schema: minClientSchema,
      base_path: basePath,
      auth_modes: Object.freeze([...authModes]),
      capabilities: Object.freeze([...capabilities]),
      limits: Object.freeze({
        max_blob_bytes: limitsRaw['max_blob_bytes'],
        sse_max_gap: limitsRaw['sse_max_gap'],
      }),
      push: Object.freeze({
        enabled: pushRaw['enabled'],
        modes: Object.freeze([...pushRaw['modes']]),
        webpush_vapid_pubkey: pushRaw['webpush_vapid_pubkey'],
      }),
      oidc: oidcRaw === null ? null : Object.freeze({ ...oidcRaw }),
    }),
  };
}

/** Evaluate server protocol range against `[APP_MIN_PROTO, APP_MAX_PROTO]` (§3.4). */
export function evaluateProtocolCompatibility(handshake: {
  readonly protocol_version: number;
  readonly min_protocol_version: number;
}): ProtocolCompatibility {
  const { protocol_version: maxV, min_protocol_version: minV } = handshake;
  if (!isNonNegInt(maxV) || !isNonNegInt(minV) || minV > maxV) {
    return {
      status: 'invalid_range',
      badge: 'Update needed',
      message: `Server reported an invalid protocol range (${minV}..${maxV}).`,
    };
  }
  if (maxV < APP_MIN_PROTO) {
    return {
      status: 'server_too_old',
      badge: 'Update needed',
      message: `Upgrade this Impromptu server (protocol v${maxV}; app requires v${APP_MIN_PROTO}–v${APP_MAX_PROTO}).`,
    };
  }
  if (minV > APP_MAX_PROTO) {
    return {
      status: 'server_too_new',
      badge: 'Update needed',
      message: `Update Impromptu app to connect (server requires protocol v${minV}; app supports v${APP_MIN_PROTO}–v${APP_MAX_PROTO}).`,
    };
  }
  return {
    status: 'compatible',
    negotiatedVersion: Math.min(maxV, APP_MAX_PROTO),
  };
}

function isHtmlResponse(res: Response): boolean {
  const ct = res.headers.get('content-type')?.toLowerCase() ?? '';
  return ct.includes('text/html') || ct.includes('application/xhtml+xml');
}

function isTlsError(err: unknown): boolean {
  if (!err) return false;
  const msg = err instanceof Error ? `${err.name} ${err.message}` : String(err);
  if (TLS_ERROR_RE.test(msg)) return true;
  if (err instanceof Error && err.cause) {
    const causeMsg = err.cause instanceof Error ? `${err.cause.name} ${err.cause.message}` : String(err.cause);
    return TLS_ERROR_RE.test(causeMsg);
  }
  return false;
}

async function fetchWithTimeout(
  fetchFn: typeof fetch,
  url: string,
  timeoutMs: number,
): Promise<Response> {
  const ac = new AbortController();
  const timer = setTimeout(() => ac.abort(), timeoutMs);
  try {
    return await fetchFn(url, {
      method: 'GET',
      headers: { Accept: 'application/json' },
      cache: 'no-store',
      redirect: 'manual',
      signal: ac.signal,
    });
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Probe `<baseUrl>/.well-known/impromptu`, falling back to `<baseUrl>/api/hello`
 * on 404, and checking `<baseUrl>/readyz` to detect pre-M1 legacy servers (§3.1, §3.4).
 */
export async function probeServerHttp(
  rawBaseUrl: string,
  opts: { readonly timeoutMs?: number; readonly fetch?: typeof fetch } = {},
): Promise<ServerProbeResult> {
  const norm = normalizeServerUrl(rawBaseUrl);
  if (!norm.ok) {
    return { status: 'unreachable', baseUrl: rawBaseUrl.trim(), error: norm.error };
  }
  const { baseUrl } = norm.value;
  const timeoutMs =
    opts.timeoutMs !== undefined && Number.isFinite(opts.timeoutMs) && opts.timeoutMs > 0
      ? Math.min(Math.trunc(opts.timeoutMs), 30_000)
      : DEFAULT_PROBE_TIMEOUT_MS;
  const fetchFn = opts.fetch ?? globalThis.fetch.bind(globalThis);

  const paths = ['/.well-known/impromptu', '/api/hello'] as const;
  try {
    for (const suffix of paths) {
      const res = await fetchWithTimeout(fetchFn, `${baseUrl}${suffix}`, timeoutMs);
      if (res.type === 'opaqueredirect' || REDIRECT_STATUSES.has(res.status)) {
        const location = res.headers.get('location')?.trim() || undefined;
        return {
          status: 'sso_required',
          baseUrl,
          httpStatus: res.status || 302,
          ...(location !== undefined ? { location } : {}),
        };
      }
      if (res.status === 404) {
        continue;
      }
      if (isHtmlResponse(res)) {
        return { status: 'sso_required', baseUrl, httpStatus: res.status };
      }
      if (res.status !== 200) {
        return {
          status: 'unreachable',
          baseUrl,
          error: `Discovery endpoint returned HTTP ${res.status}.`,
        };
      }
      const text = await res.text();
      if (/^\s*<!doctype\s+html|^\s*<html\b/i.test(text)) {
        return { status: 'sso_required', baseUrl, httpStatus: res.status };
      }
      let payload: unknown;
      try {
        payload = JSON.parse(text);
      } catch {
        return { status: 'unreachable', baseUrl, error: 'Discovery endpoint returned invalid JSON.' };
      }
      const parsed = parseDiscoveryHandshake(payload);
      if (!parsed.ok) {
        return { status: 'unreachable', baseUrl, error: parsed.error };
      }
      return { status: 'ok', baseUrl, handshake: parsed.value };
    }

    const readyz = await fetchWithTimeout(fetchFn, `${baseUrl}/readyz`, timeoutMs);
    if (readyz.status === 200) {
      return { status: 'legacy', baseUrl, httpStatus: 404 };
    }
    return {
      status: 'unreachable',
      baseUrl,
      error: 'No Impromptu discovery endpoint found (HTTP 404).',
    };
  } catch (err) {
    if (err instanceof Error && err.name === 'AbortError') {
      return { status: 'unreachable', baseUrl, error: `Connection timed out after ${timeoutMs} ms.` };
    }
    const tlsFailed = isTlsError(err);
    const msg = err instanceof Error && err.message ? err.message : 'Network request failed.';
    return {
      status: 'unreachable',
      baseUrl,
      error: tlsFailed ? `TLS verification failed: ${msg}` : msg,
      ...(tlsFailed ? { tlsFailed: true } : {}),
    };
  }
}
