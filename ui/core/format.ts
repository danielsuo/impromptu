/**
 * Locale-safe, tabular-friendly `Intl`-backed formatters, strict URL safety check, and
 * progressive clipboard/share actions (`ui/SPEC.md` §1.1, §6.1, §7.2.2–§7.2.3, §7.4).
 * Domain-free, zero third-party dependencies.
 */

export type FormatKind =
  | 'number'
  | 'compact'
  | 'si'
  | 'bytes'
  | 'iec'
  | 'percent'
  | 'rate'
  | 'duration'
  | 'date'
  | 'reltime'
  | 'missing';

/** Explicit placeholder for `null` / `undefined` / missing data (never coerced to `'0'`). */
export const MISSING_VALUE = '—';

export interface NumberFormatOptions {
  readonly locale?: string;
  /** Exact fixed fraction digits (for column-aligned tabular displays). */
  readonly decimals?: number;
  /** Upper fraction-digit bound when `decimals` is omitted. */
  readonly maxDecimals?: number;
  readonly signDisplay?: 'auto' | 'always' | 'exceptZero' | 'never';
}

export interface ByteFormatOptions extends NumberFormatOptions {
  /** `'si'` (1000: B, kB, MB, GB, TB, PB, EB) or `'iec'` (1024: B, KiB, MiB, GiB, TiB, PiB, EiB). Default `'si'`. */
  readonly base?: 'si' | 'iec';
}

export interface UnitFormatOptions extends NumberFormatOptions {
  readonly unit?: string;
}

export interface DurationFormatOptions {
  readonly locale?: string;
  /** Maximum fraction digits for single-unit sub-minute durations; default `1`. */
  readonly maxDecimals?: number;
}

export interface DateFormatOptions {
  readonly locale?: string;
  /** `'local'` (default), `'utc'`, or a valid IANA time zone (e.g. `'America/Los_Angeles'`). */
  readonly tz?: 'local' | 'utc' | string;
  /** Default `'medium'`. `'iso'` emits canonical UTC ISO-8601 (`YYYY-MM-DDTHH:mm:ss.sssZ`). */
  readonly style?: 'short' | 'medium' | 'long' | 'time' | 'iso';
}

export interface RelativeTimeOptions {
  readonly locale?: string;
  /** Reference epoch ms; defaults to `Date.now()`. */
  readonly now?: number;
  /** Default `'short'`. */
  readonly style?: 'long' | 'short' | 'narrow';
  /** Default `'auto'`. */
  readonly numeric?: 'always' | 'auto';
}

export interface FormatValueOptions {
  readonly locale?: string;
  readonly unit?: string;
  readonly tz?: 'local' | 'utc' | string;
  readonly now?: number;
  readonly decimals?: number;
  readonly maxDecimals?: number;
  readonly fallback?: string;
}

const MAX_FORMATTER_CACHE = 64;
const numberCache = new Map<string, Intl.NumberFormat>();
const dateCache = new Map<string, Intl.DateTimeFormat>();
const relTimeCache = new Map<string, Intl.RelativeTimeFormat>();

const SI_BYTE_UNITS = ['B', 'kB', 'MB', 'GB', 'TB', 'PB', 'EB'] as const;
const IEC_BYTE_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB'] as const;
const SI_PREFIXES = ['p', 'n', 'µ', 'm', '', 'k', 'M', 'G', 'T', 'P', 'E'] as const;
const SI_ZERO_INDEX = 4;

const ALLOWED_PROTOCOLS = new Set(['https:', 'http:', 'mailto:']);
const SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;

function hasControlChar(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const code = s.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

function cacheSet<V>(map: Map<string, V>, key: string, val: V): V {
  if (map.size >= MAX_FORMATTER_CACHE) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
  map.set(key, val);
  return val;
}

function clampDigits(n: number | undefined, fallback: number): number {
  if (n === undefined || !Number.isFinite(n)) return fallback;
  return Math.min(20, Math.max(0, Math.floor(n)));
}

function getNumberFormatter(
  locale: string | undefined,
  minFrac: number,
  maxFrac: number,
  signDisplay: 'auto' | 'always' | 'exceptZero' | 'never',
  notation: 'standard' | 'compact' = 'standard',
  style: 'decimal' | 'percent' = 'decimal',
): Intl.NumberFormat {
  const key = `${locale ?? ''}|${style}|${notation}|${minFrac}|${maxFrac}|${signDisplay}`;
  const hit = numberCache.get(key);
  if (hit) return hit;
  const nfOpts: Intl.NumberFormatOptions = {
    style,
    notation,
    minimumFractionDigits: minFrac,
    maximumFractionDigits: Math.max(minFrac, maxFrac),
    signDisplay,
  };
  if (notation === 'compact') {
    nfOpts.compactDisplay = 'short';
  }
  return cacheSet(numberCache, key, new Intl.NumberFormat(locale, nfOpts));
}

function getDateFormatter(
  locale: string | undefined,
  style: 'short' | 'medium' | 'long' | 'time',
  timeZone: string | undefined,
): Intl.DateTimeFormat {
  const key = `${locale ?? ''}|${style}|${timeZone ?? ''}`;
  const hit = dateCache.get(key);
  if (hit) return hit;
  const dtOpts: Intl.DateTimeFormatOptions =
    style === 'time'
      ? { hour: '2-digit', minute: '2-digit', second: '2-digit' }
      : { dateStyle: style, timeStyle: style === 'long' ? 'long' : 'short' };
  if (timeZone !== undefined) {
    dtOpts.timeZone = timeZone;
  }
  try {
    return cacheSet(dateCache, key, new Intl.DateTimeFormat(locale, dtOpts));
  } catch {
    // Fall back to default timezone if caller passes an unrecognized IANA zone.
    const { timeZone: _ignored, ...safeOpts } = dtOpts;
    void _ignored;
    return cacheSet(dateCache, key, new Intl.DateTimeFormat(locale, safeOpts));
  }
}

function getRelTimeFormatter(
  locale: string | undefined,
  style: 'long' | 'short' | 'narrow',
  numeric: 'always' | 'auto',
): Intl.RelativeTimeFormat {
  const key = `${locale ?? ''}|${style}|${numeric}`;
  const hit = relTimeCache.get(key);
  if (hit) return hit;
  return cacheSet(relTimeCache, key, new Intl.RelativeTimeFormat(locale, { style, numeric }));
}

function guardNonFinite(value: number | null | undefined, fallback = MISSING_VALUE): string | null {
  if (value === null || value === undefined) return fallback;
  if (Number.isNaN(value)) return 'NaN';
  if (!Number.isFinite(value)) return value > 0 ? '∞' : '-∞';
  return null;
}

/** Prevents `"-0"` / `"-0.0"` when negative magnitudes round to zero at `maxFrac` digits. */
function normalizeRoundedZero(value: number, maxFrac: number): number {
  if (value === 0) return 0;
  const halfUlp = 0.5 * Math.pow(10, -maxFrac);
  return Math.abs(value) < halfUlp ? 0 : value;
}

function roundTo(value: number, digits: number): number {
  const factor = Math.pow(10, digits);
  return Math.round(value * factor) / factor;
}

function resolveDigits(opts: NumberFormatOptions | undefined, defaultMax: number): { min: number; max: number } {
  if (opts?.decimals !== undefined) {
    const fixed = clampDigits(opts.decimals, defaultMax);
    return { min: fixed, max: fixed };
  }
  return { min: 0, max: clampDigits(opts?.maxDecimals, defaultMax) };
}

/** Locale-grouped decimal number (tabular-safe; honest on `null`/`undefined`/`NaN`/`±Infinity`). */
export function formatNumber(value: number | null | undefined, opts?: NumberFormatOptions): string {
  const bad = guardNonFinite(value);
  if (bad !== null) return bad;
  const { min, max } = resolveDigits(opts, 2);
  const clean = normalizeRoundedZero(value!, max);
  return getNumberFormatter(opts?.locale, min, max, opts?.signDisplay ?? 'auto').format(clean);
}

/** Locale-aware compact count (e.g. `'1.2K'`, `'3.4M'`). */
export function formatCount(value: number | null | undefined, opts?: NumberFormatOptions): string {
  const bad = guardNonFinite(value);
  if (bad !== null) return bad;
  const { min, max } = resolveDigits(opts, 1);
  const clean = value! === 0 ? 0 : value!;
  const sign = opts?.signDisplay ?? 'auto';
  if (Math.abs(clean) < 1000) {
    const norm = normalizeRoundedZero(clean, max);
    return getNumberFormatter(opts?.locale, min, max, sign, 'standard').format(norm);
  }
  return getNumberFormatter(opts?.locale, min, max, sign, 'compact').format(clean);
}

/** Metric SI prefix formatter (`p..E`, 1000-based) with boundary-rollover safety and optional unit. */
export function formatSI(value: number | null | undefined, opts?: UnitFormatOptions): string {
  const unit = opts?.unit ?? '';
  const suffixBase = unit !== '' ? ` ${unit}` : '';
  const bad = guardNonFinite(value);
  if (bad !== null) return bad;

  const { min, max } = resolveDigits(opts, 1);
  const sign = opts?.signDisplay ?? 'auto';
  const num = value!;
  const abs = Math.abs(num);

  if (abs === 0) {
    return `${getNumberFormatter(opts?.locale, min, max, sign).format(0)}${suffixBase}`;
  }

  const rawExp = Math.floor(Math.log10(abs) / 3);
  if (rawExp < -SI_ZERO_INDEX) {
    return `${num.toExponential(max)}${suffixBase}`;
  }
  let idx = Math.min(SI_PREFIXES.length - 1, Math.max(0, SI_ZERO_INDEX + rawExp));
  let scale = Math.pow(1000, idx - SI_ZERO_INDEX);
  if (idx < SI_PREFIXES.length - 1 && roundTo(abs / scale, max) >= 1000) {
    idx += 1;
    scale = Math.pow(1000, idx - SI_ZERO_INDEX);
  }

  const scaled = normalizeRoundedZero(num / scale, max);
  const prefix = SI_PREFIXES[idx]!;
  const formatted = getNumberFormatter(opts?.locale, min, max, sign).format(scaled);
  if (unit !== '') {
    return `${formatted} ${prefix}${unit}`;
  }
  return `${formatted}${prefix}`;
}

/** Byte size formatter supporting decimal SI (`1000`: `kB`, `MB`) and binary IEC (`1024`: `KiB`, `MiB`). */
export function formatBytes(value: number | null | undefined, opts?: ByteFormatOptions): string {
  const bad = guardNonFinite(value);
  if (bad !== null) return bad;

  const isIec = opts?.base === 'iec';
  const step = isIec ? 1024 : 1000;
  const units = isIec ? IEC_BYTE_UNITS : SI_BYTE_UNITS;
  const sign = opts?.signDisplay ?? 'auto';
  const num = value!;
  const abs = Math.abs(num);

  let tier = 0;
  if (abs > 0) {
    tier = Math.min(units.length - 1, Math.max(0, Math.floor(Math.log(abs) / Math.log(step))));
  }

  const tierDigits = (t: number): { min: number; max: number } =>
    resolveDigits(opts, t === 0 ? 0 : 1);

  let digits = tierDigits(tier);
  let divisor = Math.pow(step, tier);
  if (tier < units.length - 1 && roundTo(abs / divisor, digits.max) >= step) {
    tier += 1;
    divisor = Math.pow(step, tier);
    digits = tierDigits(tier);
  }

  const scaled = normalizeRoundedZero(num / divisor, digits.max);
  const formatted = getNumberFormatter(opts?.locale, digits.min, digits.max, sign).format(scaled);
  return `${formatted} ${units[tier]!}`;
}

/** Throughput / rate formatter (e.g. `1500` -> `'1.5k/s'`, `0.5` -> `'0.5/s'`, `'1.5 kB/s'` for `unit: 'B/s'`). */
export function formatRate(value: number | null | undefined, opts?: UnitFormatOptions): string {
  const bad = guardNonFinite(value);
  if (bad !== null) return bad;
  const unit = opts?.unit?.trim() ?? '';
  if (unit === 'B/s') {
    return `${formatBytes(value, opts)}/s`;
  }
  if (unit === 'Bi/s' || unit === 'iB/s') {
    return `${formatBytes(value, { ...opts, base: 'iec' })}/s`;
  }
  const { unit: _drop, ...numOpts } = opts ?? {};
  void _drop;
  const num = value!;
  const max = numOpts.decimals !== undefined ? clampDigits(numOpts.decimals, 1) : clampDigits(numOpts.maxDecimals, 1);
  // Avoid confusing sub-unity SI prefixes (`500m/s`, `500m req/s`) and never double-prefix units (`MB/s`).
  const mag =
    roundTo(Math.abs(num), max) >= 1000
      ? formatSI(num, numOpts)
      : formatNumber(num, { ...numOpts, ...(numOpts.decimals === undefined && numOpts.maxDecimals === undefined ? { maxDecimals: 1 } : {}) });
  return unit !== '' ? `${mag} ${unit}` : `${mag}/s`;
}

/** Locale-safe percentage formatter from ratio (`0.125` -> `'12.5%'`, `1` -> `'100%'`). */
export function formatPercent(ratio: number | null | undefined, opts?: NumberFormatOptions): string {
  const bad = guardNonFinite(ratio);
  if (bad !== null) return bad;
  const { min, max } = resolveDigits(opts, 1);
  // Ratio is multiplied by 100 inside Intl percent formatting, so zero threshold is shifted by 2 digits.
  const clean = normalizeRoundedZero(ratio!, max + 2);
  return getNumberFormatter(opts?.locale, min, max, opts?.signDisplay ?? 'auto', 'standard', 'percent').format(clean);
}

/** Tabular-safe duration formatter from milliseconds (`ns`, `µs`, `ms`, `s`, `m s`, `h m`, `d h`). */
export function formatDuration(ms: number | null | undefined, opts?: DurationFormatOptions): string {
  const bad = guardNonFinite(ms);
  if (bad !== null) return bad;

  const maxDec = clampDigits(opts?.maxDecimals, 1);
  const loc = opts?.locale;
  const fmt = (n: number, max: number): string => getNumberFormatter(loc, 0, max, 'auto').format(n);
  const fmtInt = (n: number): string => getNumberFormatter(loc, 0, 0, 'auto').format(n);

  const raw = ms!;
  if (raw === 0) return `${fmtInt(0)}ms`;
  const prefix = raw < 0 ? '-' : '';
  const abs = Math.abs(raw);

  if (abs < 0.001) {
    const ns = roundTo(abs * 1_000_000, maxDec);
    if (ns === 0) return `${fmtInt(0)}ms`;
    if (ns < 1000) return `${prefix}${fmt(ns, maxDec)}ns`;
    return `${prefix}${fmt(1, maxDec)}µs`;
  }
  if (abs < 1) {
    const us = roundTo(abs * 1000, maxDec);
    if (us < 1000) return `${prefix}${fmt(us, maxDec)}µs`;
    return `${prefix}${fmt(1, maxDec)}ms`;
  }
  if (abs < 1000) {
    const roundedMs = roundTo(abs, maxDec);
    if (roundedMs < 1000) return `${prefix}${fmt(roundedMs, maxDec)}ms`;
    return `${prefix}${fmt(1, maxDec)}s`;
  }
  if (abs < 60_000) {
    const sec = roundTo(abs / 1000, maxDec);
    if (sec < 60) return `${prefix}${fmt(sec, maxDec)}s`;
    return `${prefix}${fmtInt(1)}m`;
  }
  if (abs < 3_600_000) {
    const totalSec = Math.round(abs / 1000);
    if (totalSec >= 3600) return `${prefix}${fmtInt(1)}h`;
    const mins = Math.floor(totalSec / 60);
    const secs = totalSec % 60;
    return secs === 0 ? `${prefix}${fmtInt(mins)}m` : `${prefix}${fmtInt(mins)}m ${fmtInt(secs)}s`;
  }
  if (abs < 86_400_000) {
    const totalMin = Math.round(abs / 60_000);
    if (totalMin >= 1440) return `${prefix}${fmtInt(1)}d`;
    const hours = Math.floor(totalMin / 60);
    const mins = totalMin % 60;
    return mins === 0 ? `${prefix}${fmtInt(hours)}h` : `${prefix}${fmtInt(hours)}h ${fmtInt(mins)}m`;
  }
  const totalHours = Math.round(abs / 3_600_000);
  const days = Math.floor(totalHours / 24);
  const hours = totalHours % 24;
  return hours === 0 ? `${prefix}${fmtInt(days)}d` : `${prefix}${fmtInt(days)}d ${fmtInt(hours)}h`;
}

function toEpochMs(value: number | Date | string | null | undefined): number | null {
  if (value === null || value === undefined) return null;
  if (typeof value === 'number') return Number.isFinite(value) ? value : null;
  if (value instanceof Date) {
    const t = value.getTime();
    return Number.isFinite(t) ? t : null;
  }
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (trimmed === '') return null;
    const t = Date.parse(trimmed);
    return Number.isFinite(t) ? t : null;
  }
  return null;
}

/** Locale- and timezone-safe absolute date/time formatter. */
export function formatDate(value: number | Date | string | null | undefined, opts?: DateFormatOptions): string {
  const ms = toEpochMs(value);
  if (ms === null) return MISSING_VALUE;
  const date = new Date(ms);
  const style = opts?.style ?? 'medium';
  if (style === 'iso') {
    try {
      return date.toISOString();
    } catch {
      return MISSING_VALUE;
    }
  }
  const tzOpt = opts?.tz;
  const timeZone = tzOpt === undefined || tzOpt === 'local' ? undefined : tzOpt === 'utc' ? 'UTC' : tzOpt;
  try {
    return getDateFormatter(opts?.locale, style, timeZone).format(date);
  } catch {
    return MISSING_VALUE;
  }
}

/** Locale-safe `Intl.RelativeTimeFormat` relative timestamp (past & future, rollover-safe). */
export function formatRelativeTime(
  value: number | Date | string | null | undefined,
  opts?: RelativeTimeOptions,
): string {
  const targetMs = toEpochMs(value);
  if (targetMs === null) return MISSING_VALUE;
  const refMs = opts?.now !== undefined && Number.isFinite(opts.now) ? opts.now : Date.now();
  const diffSec = (targetMs - refMs) / 1000;
  if (!Number.isFinite(diffSec)) return MISSING_VALUE;

  const absSec = Math.abs(diffSec);
  let amount: number;
  let unit: Intl.RelativeTimeFormatUnit;

  if (absSec < 45) {
    amount = Math.round(diffSec);
    unit = 'second';
  } else if (absSec < 45 * 60) {
    amount = Math.round(diffSec / 60);
    unit = 'minute';
  } else if (absSec < 22 * 3600) {
    amount = Math.round(diffSec / 3600);
    unit = 'hour';
  } else if (absSec < 26 * 86_400) {
    amount = Math.round(diffSec / 86_400);
    unit = 'day';
  } else if (absSec < 320 * 86_400) {
    const sign = diffSec < 0 ? -1 : 1;
    amount = sign * Math.min(11, Math.max(1, Math.round(absSec / (30.436875 * 86_400))));
    unit = 'month';
  } else {
    const sign = diffSec < 0 ? -1 : 1;
    amount = sign * Math.max(1, Math.round(absSec / (365.2425 * 86_400)));
    unit = 'year';
  }

  const rtf = getRelTimeFormatter(opts?.locale, opts?.style ?? 'short', opts?.numeric ?? 'auto');
  return rtf.format(amount === 0 ? 0 : amount, unit);
}

/** Unified value formatter for `FormatKind` bindings, table columns, and plot axes. */
export function formatValue(value: unknown, kind: FormatKind, opts?: FormatValueOptions): string {
  const fallback = opts?.fallback ?? MISSING_VALUE;
  if (kind === 'missing' || value === null || value === undefined) return fallback;

  if (kind === 'date' || kind === 'reltime') {
    if (typeof value !== 'number' && typeof value !== 'string' && !(value instanceof Date)) {
      return fallback;
    }
    const out =
      kind === 'date'
        ? formatDate(value, {
            ...(opts?.locale !== undefined ? { locale: opts.locale } : {}),
            ...(opts?.tz !== undefined ? { tz: opts.tz } : {}),
          })
        : formatRelativeTime(value, {
            ...(opts?.locale !== undefined ? { locale: opts.locale } : {}),
            ...(opts?.now !== undefined ? { now: opts.now } : {}),
          });
    return out === MISSING_VALUE ? fallback : out;
  }

  if (typeof value !== 'number') return fallback;
  const numOpts: NumberFormatOptions = {
    ...(opts?.locale !== undefined ? { locale: opts.locale } : {}),
    ...(opts?.decimals !== undefined ? { decimals: opts.decimals } : {}),
    ...(opts?.maxDecimals !== undefined ? { maxDecimals: opts.maxDecimals } : {}),
  };

  switch (kind) {
    case 'number':
      return formatNumber(value, numOpts);
    case 'compact':
      return formatCount(value, numOpts);
    case 'si':
      return formatSI(value, { ...numOpts, ...(opts?.unit !== undefined ? { unit: opts.unit } : {}) });
    case 'bytes':
      return formatBytes(value, { ...numOpts, base: 'si' });
    case 'iec':
      return formatBytes(value, { ...numOpts, base: 'iec' });
    case 'percent':
      return formatPercent(value, numOpts);
    case 'rate':
      return formatRate(value, { ...numOpts, ...(opts?.unit !== undefined ? { unit: opts.unit } : {}) });
    case 'duration':
      return formatDuration(value, {
        ...(opts?.locale !== undefined ? { locale: opts.locale } : {}),
        ...(opts?.maxDecimals !== undefined
          ? { maxDecimals: opts.maxDecimals }
          : opts?.decimals !== undefined
            ? { maxDecimals: opts.decimals }
            : {}),
      });
  }
}

/**
 * URL allowlist (`ui/SPEC.md` §6.1): allows `https:`, `http:`, `mailto:`, and same-origin relative URLs;
 * rejects `javascript:`, `data:`, `vbscript:`, `blob:`, protocol-relative `//`, and embedded control chars.
 */
export function isSafeUrl(url: string): boolean {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (trimmed === '' || hasControlChar(trimmed)) return false;

  if (trimmed.startsWith('/')) {
    return !trimmed.startsWith('//') && !trimmed.startsWith('/\\');
  }
  if (trimmed.startsWith('\\')) return false;
  if (
    trimmed.startsWith('./') ||
    trimmed.startsWith('../') ||
    trimmed.startsWith('?') ||
    trimmed.startsWith('#') ||
    trimmed === '.' ||
    trimmed === '..'
  ) {
    return true;
  }

  if (SCHEME_RE.test(trimmed)) {
    try {
      const parsed = new URL(trimmed);
      return ALLOWED_PROTOCOLS.has(parsed.protocol);
    } catch {
      return false;
    }
  }

  const colon = trimmed.indexOf(':');
  if (colon === -1) return true;
  // Allow colons in relative path/query/hash segments (`docs/page?next=https://x`) after the first delimiter.
  const delim = trimmed.search(/[/?#]/);
  return delim !== -1 && delim < colon;
}

/** Writes `text` to the system clipboard; returns `false` without throwing when unavailable or denied. */
export async function copyText(text: string): Promise<boolean> {
  if (typeof navigator === 'undefined' || !navigator.clipboard?.writeText) return false;
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** Invokes native Web Share when supported, falling back to `copyText` (`ui/SPEC.md` §7.4 #22). */
export async function shareOrCopy(data: {
  readonly title?: string;
  readonly text?: string;
  readonly url?: string;
}): Promise<'shared' | 'copied' | 'failed'> {
  if (data.url !== undefined && !isSafeUrl(data.url)) return 'failed';
  if (typeof navigator !== 'undefined' && typeof navigator.share === 'function') {
    const payload: ShareData = {
      ...(data.title !== undefined ? { title: data.title } : {}),
      ...(data.text !== undefined ? { text: data.text } : {}),
      ...(data.url !== undefined ? { url: data.url } : {}),
    };
    const canShare = typeof navigator.canShare !== 'function' || navigator.canShare(payload);
    if (canShare) {
      try {
        await navigator.share(payload);
        return 'shared';
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') {
          return 'failed';
        }
      }
    }
  }
  const fallback = data.url ?? data.text ?? data.title ?? '';
  if (fallback === '') return 'failed';
  return (await copyText(fallback)) ? 'copied' : 'failed';
}
