/**
 * Locale-safe, tabular-friendly `Intl`-backed formatters, strict URL safety check, and
 * progressive clipboard/share actions (`clients/web/SPEC.md` §1.1, §6.1, §7.2.2–§7.2.3, §7.4).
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
  /** Default `'medium'`. `'iso'` emits UTC ISO-8601; `'message'` shows `'time'` today, else brief weekday + date (+ year on prior years). */
  readonly style?: 'short' | 'medium' | 'long' | 'time' | 'message' | 'iso';
  /** Reference epoch ms for `'message'` calendar-day comparison; defaults to `Date.now()`. */
  readonly now?: number;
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

const U = undefined, N = null, M = Math, I = Intl, abs = M.abs, fl = M.floor, rd = M.round, mn = M.min, mx = M.max, fin = Number.isFinite,
  isN = (x: unknown): x is number => typeof x === 'number', isS = (x: unknown): x is string => typeof x === 'string',
  nc = new Map<string, Intl.NumberFormat>(), dc = new Map<string, Intl.DateTimeFormat>(), rc = new Map<string, Intl.RelativeTimeFormat>(),
  SB = 'B kB MB GB TB PB EB'.split(' '), IB = 'B KiB MiB GiB TiB PiB EiB'.split(' '),
  SP = 'p,n,µ,m,,k,M,G,T,P,E'.split(','),
  cGet = <V>(m: Map<string, V>, k: string, mk: () => V): V => {
    let h = m.get(k); if (h) return h;
    let v = mk(); if (m.size >= 64) m.delete(m.keys().next().value!);
    m.set(k, v); return v;
  },
  cl = (n: number | undefined, fb: number): number => fin(n) ? mn(20, mx(0, fl(n!))) : fb,
  nf = (l: string | undefined, lo: number, hi: number, sd: 'auto' | 'always' | 'exceptZero' | 'never' = 'auto', nt: 'standard' | 'compact' = 'standard', st: 'decimal' | 'percent' = 'decimal'): Intl.NumberFormat =>
    cGet(nc, `${l ?? ''}|${st}|${nt}|${lo}|${hi}|${sd}`, () => new I.NumberFormat(l, { style: st, notation: nt, minimumFractionDigits: lo, maximumFractionDigits: mx(lo, hi), signDisplay: sd, ...(nt === 'compact' ? { compactDisplay: 'short' } : {}) })),
  nfo = (o: NumberFormatOptions | undefined, lo: number, hi: number, nt?: 'standard' | 'compact', st?: 'decimal' | 'percent'): Intl.NumberFormat => nf(o?.locale, lo, hi, o?.signDisplay, nt, st),
  df = (l: string | undefined, st: 'short' | 'medium' | 'long' | 'time' | 'msg' | 'msgy', tz: string | undefined): Intl.DateTimeFormat =>
    cGet(dc, `${l ?? ''}|${st}|${tz ?? ''}`, () => {
      let d = '2-digit' as const, s = 'short' as const, nm = 'numeric' as const,
        o: Intl.DateTimeFormatOptions = st === 'time' ? { hour: d, minute: d, second: d }
          : st === 'msg' ? { weekday: s, month: s, day: nm }
          : st === 'msgy' ? { weekday: s, month: s, day: nm, year: nm }
          : { dateStyle: st, timeStyle: st === 'long' ? st : s };
      try { return new I.DateTimeFormat(l, tz !== U ? { ...o, timeZone: tz } : o); } catch { return new I.DateTimeFormat(l, o); }
    }),
  ymd = (d: Date, tz: string | undefined): readonly [number, number, number] => {
    if (tz === U) return [d.getFullYear(), d.getMonth() + 1, d.getDate()];
    if (tz === 'UTC') return [d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate()];
    let f = cGet(dc, `ymd|${tz}`, () => {
      let o: Intl.DateTimeFormatOptions = { year: 'numeric', month: '2-digit', day: '2-digit' };
      try { return new I.DateTimeFormat('en-CA', { ...o, timeZone: tz }); } catch { return new I.DateTimeFormat('en-CA', o); }
    });
    let y = 0, m = 0, dy = 0;
    for (let p of f.formatToParts(d)) { if (p.type === 'year') y = +p.value; else if (p.type === 'month') m = +p.value; else if (p.type === 'day') dy = +p.value; }
    return [y, m, dy];
  },
  bad = (v: number | null | undefined, fb = MISSING_VALUE): string | null => v == N ? fb : fin(v) ? N : v !== v ? 'NaN' : v > 0 ? '∞' : '-∞',
  nz = (v: number, d: number): number => !v || abs(v) < 0.5 * 10 ** -d ? 0 : v,
  rt = (v: number, d: number): number => { let f = 10 ** d; return rd(v * f) / f; },
  dg = (o: NumberFormatOptions | undefined, dm: number): [number, number] => { let f = cl(o?.decimals, dm); return o?.decimals !== U ? [f, f] : [0, cl(o?.maxDecimals, dm)]; },
  ep = (v: number | Date | string | null | undefined): number | null => {
    let t = isN(v) ? v : v instanceof Date ? v.getTime() : isS(v) && v.trim() ? Date.parse(v.trim()) : NaN;
    return fin(t) ? t : N;
  },
  REL: readonly [number, number, Intl.RelativeTimeFormatUnit][] = [[45, 1, 'second'], [2700, 60, 'minute'], [79200, 3600, 'hour'], [2246400, 86400, 'day']];

/** Locale-grouped decimal number (tabular-safe; honest on `null`/`undefined`/`NaN`/`±Infinity`). */
export function formatNumber(v: number | null | undefined, o?: NumberFormatOptions): string {
  let b = bad(v); if (b !== N) return b;
  let [lo, hi] = dg(o, 2);
  return nfo(o, lo, hi).format(nz(v!, hi));
}

/** Locale-aware compact count (e.g. `'1.2K'`, `'3.4M'`). */
export function formatCount(v: number | null | undefined, o?: NumberFormatOptions): string {
  let b = bad(v); if (b !== N) return b;
  let [lo, hi] = dg(o, 1), c = v! || 0, sm = abs(c) < 1e3;
  return nfo(o, lo, hi, sm ? U : 'compact').format(sm ? nz(c, hi) : c);
}

/** Metric SI prefix formatter (`p..E`, 1000-based) with boundary-rollover safety and optional unit. */
export function formatSI(v: number | null | undefined, o?: UnitFormatOptions): string {
  let b = bad(v); if (b !== N) return b;
  let u = o?.unit ?? '', sf = u ? ' ' + u : '', [lo, hi] = dg(o, 1), n = v!, a = abs(n);
  if (!a) return nfo(o, lo, hi).format(0) + sf;
  let e = fl(M.log10(a) / 3);
  if (e < -4) return n.toExponential(hi) + sf;
  let i = mn(10, mx(0, 4 + e)), sc = 1e3 ** (i - 4);
  if (i < 10 && rt(a / sc, hi) >= 1e3) sc = 1e3 ** (++i - 4);
  let f = nfo(o, lo, hi).format(nz(n / sc, hi));
  return u ? `${f} ${SP[i]}${u}` : f + SP[i]!;
}

/** Byte size formatter supporting decimal SI (`1000`: `kB`, `MB`) and binary IEC (`1024`: `KiB`, `MiB`). */
export function formatBytes(v: number | null | undefined, o?: ByteFormatOptions): string {
  let b = bad(v); if (b !== N) return b;
  let iec = o?.base === 'iec', st = iec ? 1024 : 1e3, us = iec ? IB : SB, n = v!, a = abs(n),
    t = a > 0 ? mn(6, mx(0, fl(M.log(a) / M.log(st)))) : 0,
    d = dg(o, t ? 1 : 0), dv = st ** t;
  if (t < 6 && rt(a / dv, d[1]) >= st) { dv = st ** ++t; d = dg(o, 1); }
  return `${nfo(o, d[0], d[1]).format(nz(n / dv, d[1]))} ${us[t]}`;
}

/** Throughput / rate formatter (e.g. `1500` -> `'1.5k/s'`, `0.5` -> `'0.5/s'`, `'1.5 kB/s'` for `unit: 'B/s'`). */
export function formatRate(v: number | null | undefined, o?: UnitFormatOptions): string {
  let b = bad(v); if (b !== N) return b;
  let u = o?.unit?.trim() ?? '';
  if (u === 'B/s' || u === 'Bi/s' || u === 'iB/s') return formatBytes(v, u === 'B/s' ? o : { ...o, base: 'iec' }) + '/s';
  let { unit: _, ...no } = o ?? {}, n = v!, hi = cl(no.decimals ?? no.maxDecimals, 1),
    mg = rt(abs(n), hi) >= 1e3 ? formatSI(n, no) : formatNumber(n, no.decimals === U && no.maxDecimals === U ? { ...no, maxDecimals: 1 } : no);
  return u ? `${mg} ${u}` : mg + '/s';
}

/** Locale-safe percentage formatter from ratio (`0.125` -> `'12.5%'`, `1` -> `'100%'`). */
export function formatPercent(v: number | null | undefined, o?: NumberFormatOptions): string {
  let b = bad(v); if (b !== N) return b;
  let [lo, hi] = dg(o, 1);
  return nfo(o, lo, hi, U, 'percent').format(nz(v!, hi + 2));
}

/** Tabular-safe duration formatter from milliseconds (`ns`, `µs`, `ms`, `s`, `m s`, `h m`, `d h`). */
export function formatDuration(ms: number | null | undefined, o?: DurationFormatOptions): string {
  let b = bad(ms); if (b !== N) return b;
  let md = cl(o?.maxDecimals, 1), f = (n: number, d = 0): string => nf(o?.locale, 0, d).format(n),
    r = ms!, p = r < 0 ? '-' : '', a = abs(r);
  if (!r) return f(0) + 'ms';
  for (let [lim, mul, cap, u, nu] of [[1e-3, 1e6, 1e3, 'ns', 'µs'], [1, 1e3, 1e3, 'µs', 'ms'], [1e3, 1, 1e3, 'ms', 's'], [6e4, 1e-3, 60, 's', 'm']] as const) {
    if (a < lim) { let x = rt(a * mul, md); return !x && lim < 1e-2 ? f(0) + 'ms' : p + (x < cap ? f(x, md) + u : f(1, cap < 1e3 ? 0 : md) + nu); }
  }
  let pr = (t: number, m: number, u1: string, u2: string): string => { let rm = t % m; return p + f(fl(t / m)) + u1 + (rm ? ` ${f(rm)}${u2}` : ''); };
  if (a < 36e5) { let s = rd(a / 1e3); return s >= 3600 ? p + f(1) + 'h' : pr(s, 60, 'm', 's'); }
  if (a < 864e5) { let m = rd(a / 6e4); return m >= 1440 ? p + f(1) + 'd' : pr(m, 60, 'h', 'm'); }
  return pr(rd(a / 36e5), 24, 'd', 'h');
}

/** Locale- and timezone-safe absolute date/time formatter. */
export function formatDate(v: number | Date | string | null | undefined, o?: DateFormatOptions): string {
  let ms = ep(v); if (ms === N || abs(ms) > 8.64e15) return MISSING_VALUE;
  let d = new Date(ms), st = o?.style ?? 'medium', tz = o?.tz, z = !tz || tz === 'local' ? U : tz === 'utc' ? 'UTC' : tz;
  try {
    if (st === 'iso') return d.toISOString();
    if (st === 'message') {
      let nm = o?.now, r = new Date(fin(nm) && abs(nm!) <= 8.64e15 ? nm! : Date.now());
      let [dy, dm, dd] = ymd(d, z), [ry, rm, rd] = ymd(r, z);
      let prior = dy < ry || (dy === ry && (dm < rm || (dm === rm && dd < rd)));
      return df(o?.locale, prior ? (dy < ry ? 'msgy' : 'msg') : 'time', z).format(d);
    }
    return df(o?.locale, st, z).format(d);
  }
  catch { return MISSING_VALUE; }
}

/** Locale-safe `Intl.RelativeTimeFormat` relative timestamp (past & future, rollover-safe). */
export function formatRelativeTime(v: number | Date | string | null | undefined, o?: RelativeTimeOptions): string {
  let t = ep(v); if (t === N) return MISSING_VALUE;
  let ds = (t - (fin(o?.now) ? o!.now! : Date.now())) / 1e3;
  if (!fin(ds)) return MISSING_VALUE;
  let a = abs(ds), sg = ds < 0 ? -1 : 1, amt: number, u: Intl.RelativeTimeFormatUnit, hit = REL.find((x) => a < x[0]);
  if (hit) { amt = rd(ds / hit[1]); u = hit[2]; }
  else if (a < 27648e3) { amt = sg * mn(11, mx(1, rd(a / 2629746))); u = 'month'; }
  else { amt = sg * mx(1, rd(a / 31556952)); u = 'year'; }
  let st = o?.style ?? 'short', nm = o?.numeric ?? 'auto';
  return cGet(rc, `${o?.locale ?? ''}|${st}|${nm}`, () => new I.RelativeTimeFormat(o?.locale, { style: st, numeric: nm })).format(amt || 0, u);
}

/** Unified value formatter for `FormatKind` bindings, table columns, and plot axes. */
export function formatValue(v: unknown, k: FormatKind, o?: FormatValueOptions): string {
  let fb = o?.fallback ?? MISSING_VALUE;
  if (k === 'missing' || v == N) return fb;
  if (k === 'date' || k === 'reltime') {
    if (!isN(v) && !isS(v) && !(v instanceof Date)) return fb;
    let r = (k === 'date' ? formatDate : formatRelativeTime)(v, o);
    return r === MISSING_VALUE ? fb : r;
  }
  if (!isN(v)) return fb;
  return k === 'number' ? formatNumber(v, o)
    : k === 'compact' ? formatCount(v, o)
    : k === 'si' ? formatSI(v, o)
    : k === 'bytes' || k === 'iec' ? formatBytes(v, { ...o, base: k === 'iec' ? k : 'si' })
    : k === 'percent' ? formatPercent(v, o)
    : k === 'rate' ? formatRate(v, o)
    : formatDuration(v, o?.maxDecimals === U && o?.decimals !== U ? { ...o, maxDecimals: o.decimals } : o);
}

const INVISIBLE_RE = /[\u0000-\u001f\u007f-\u009f\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff\u{e0000}-\u{e007f}]/gu;

/** Escapes control, bidi, and invisible format characters for textContent without escaping backslashes. */
export function escapeApprovalText(raw: string): string {
  if (!raw) return '';
  return raw.replace(INVISIBLE_RE, (ch) => {
    const cp = ch.codePointAt(0)!;
    return cp === 9 ? '\\t' : cp === 10 ? '\\n' : cp === 13 ? '\\r' : `\\u{${cp.toString(16).toUpperCase()}}`;
  });
}

/**
 * URL allowlist (`clients/web/SPEC.md` §6.1): allows `https:`, `http:`, `mailto:`, and same-origin relative URLs;
 * rejects `javascript:`, `data:`, `vbscript:`, `blob:`, protocol-relative `//`, and embedded control chars.
 */
export function isSafeUrl(url: string): boolean {
  if (!isS(url)) return !1;
  let t = url.trim();
  if (!t || /[\x00-\x1f\x7f]/.test(t) || t[0] === '\\') return !1;
  if (t[0] === '/') return t[1] !== '/' && t[1] !== '\\';
  if (/^(?:\.\.?(?:\/|$)|[?#])/.test(t)) return !0;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(t)) { try { return /^(https?|mailto):$/.test(new URL(t).protocol); } catch { return !1; } }
  let c = t.indexOf(':'), d = t.search(/[/?#]/);
  return c < 0 || (d >= 0 && d < c);
}

/** Writes `text` to the system clipboard; returns `false` without throwing when unavailable or denied. */
export async function copyText(text: string): Promise<boolean> {
  try { let w = globalThis.navigator?.clipboard; if (w?.writeText) { await w.writeText(text); return !0; } } catch {}
  return !1;
}

/** Invokes native Web Share when supported, falling back to `copyText` (`clients/web/SPEC.md` §7.4 #22). */
export async function shareOrCopy(data: { readonly title?: string; readonly text?: string; readonly url?: string }): Promise<'shared' | 'copied' | 'failed'> {
  if (data.url !== U && !isSafeUrl(data.url)) return 'failed';
  let nv = globalThis.navigator;
  if (typeof nv?.share === 'function') {
    let p: ShareData = {};
    for (let k of ['title', 'text', 'url'] as const) if (data[k] !== U) p[k] = data[k]!;
    if (typeof nv.canShare !== 'function' || nv.canShare(p)) {
      try { await nv.share(p); return 'shared'; }
      catch (e) { if (e instanceof DOMException && e.name === 'AbortError') return 'failed'; }
    }
  }
  let fb = data.url ?? data.text ?? data.title ?? '';
  return fb && await copyText(fb) ? 'copied' : 'failed';
}
