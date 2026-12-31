/**
 * Deterministic unit, boundary, and 100k-row performance suite for M1a headless core modules:
 * `ui/core/{format,gesture,motion,floating,virtual}.ts` (paired with live headless Chrome CDP
 * tests in `clients/web/tests/m1a_core_cdp.test.ts` covering all 6 modules including `press.ts`).
 */

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !extname(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${specifier}.ts`);
      if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
    }
    return nextResolve(specifier, context);
  },
});

import { attachFloating, computeFloatingPosition, type Placement, type RectLike } from '../core/floating.ts';
import {
  MISSING_VALUE,
  copyText,
  escapeApprovalText,
  formatBytes,
  formatCount,
  formatDate,
  formatDuration,
  formatNumber,
  formatPercent,
  formatRate,
  formatRelativeTime,
  formatSI,
  formatValue,
  isSafeUrl,
  shareOrCopy,
} from '../core/format.ts';
const {
  APP_EDGE_BACK_MAX_PX,
  OS_EDGE_GUARD_PX,
  createWheelInertiaFilter,
  isInOsEdgeGuard,
  projectSnap,
  rubberBand,
  touchActionForRole,
} = await import('../core/gesture.ts');
import {
  LOADING_DELAY_MS,
  MOTION_DURATION_MS,
  MOTION_EASING,
  WARM_HANDOFF_MS,
  hapticTick,
  isHydrating,
  spring,
  tierDurationMs,
  withHydrating,
} from '../core/motion.ts';
import { createVirtualizer } from '../core/virtual.ts';

function rect(x: number, y: number, width: number, height: number): RectLike {
  return { x, y, width, height, top: y, right: x + width, bottom: y + height, left: x };
}

function normalizeSpaces(s: string): string {
  return s.replace(/[\u00a0\u202f]/g, ' ');
}

function percentile(sorted: readonly number[], p: number): number {
  if (sorted.length === 0) return 0;
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return sorted[idx]!;
}

describe('clients/web/core/format.ts', () => {
  it('formats numbers honestly across null, NaN, Infinity, negative zero, and locales', () => {
    assert.equal(formatNumber(null), MISSING_VALUE);
    assert.equal(formatNumber(undefined), MISSING_VALUE);
    assert.equal(formatNumber(Number.NaN), 'NaN');
    assert.equal(formatNumber(Number.POSITIVE_INFINITY), '∞');
    assert.equal(formatNumber(Number.NEGATIVE_INFINITY), '-∞');
    assert.equal(formatNumber(-0, { locale: 'en-US' }), '0');
    assert.equal(formatNumber(-0.0001, { locale: 'en-US', maxDecimals: 1 }), '0');
    assert.equal(formatNumber(-0.0001, { locale: 'en-US', decimals: 2, signDisplay: 'exceptZero' }), '0.00');
    assert.equal(formatNumber(1234567.891, { locale: 'en-US' }), '1,234,567.89');
    assert.equal(formatNumber(42.1, { locale: 'en-US', decimals: 3 }), '42.100');
    assert.equal(formatNumber(12.5, { locale: 'en-US', signDisplay: 'always' }), '+12.5');
    assert.equal(normalizeSpaces(formatNumber(1234567.5, { locale: 'de-DE' })), '1.234.567,5');
    assert.equal(normalizeSpaces(formatNumber(1234.5, { locale: 'fr-FR' })), '1 234,5');
  });

  it('formats compact counts and SI prefixes with clean rollover boundaries', () => {
    assert.equal(formatCount(0, { locale: 'en-US' }), '0');
    assert.equal(formatCount(-0, { locale: 'en-US' }), '0');
    assert.equal(formatCount(999, { locale: 'en-US' }), '999');
    assert.equal(formatCount(1200, { locale: 'en-US' }), '1.2K');
    assert.equal(formatCount(3_450_000, { locale: 'en-US' }), '3.5M');
    assert.equal(formatCount(-2_100_000_000, { locale: 'en-US' }), '-2.1B');
    assert.equal(formatCount(null), MISSING_VALUE);
    assert.equal(formatCount(Number.NaN), 'NaN');
    assert.ok(formatCount(10_000, { locale: 'ja-JP' }).includes('万'));

    assert.equal(formatSI(0, { locale: 'en-US' }), '0');
    assert.equal(formatSI(0, { locale: 'en-US', unit: 'Hz' }), '0 Hz');
    assert.equal(formatSI(999.95, { locale: 'en-US' }), '1k');
    assert.equal(formatSI(999_950, { locale: 'en-US', unit: 'Hz' }), '1 MHz');
    assert.equal(formatSI(1500, { locale: 'en-US' }), '1.5k');
    assert.equal(formatSI(2_500_000_000, { locale: 'en-US' }), '2.5G');
    assert.equal(formatSI(0.0042, { locale: 'en-US', unit: 's' }), '4.2 ms');
    assert.equal(formatSI(1.5e-6, { locale: 'en-US' }), '1.5µ');
    assert.equal(formatSI(2.5e-9, { locale: 'en-US' }), '2.5n');
    assert.equal(formatSI(-4200, { locale: 'en-US' }), '-4.2k');
    assert.equal(normalizeSpaces(formatSI(1500, { locale: 'de-DE', unit: 'W' })), '1,5 kW');
  });

  it('formats SI and IEC bytes with exact rollover and locale separators', () => {
    assert.equal(formatBytes(0, { locale: 'en-US' }), '0 B');
    assert.equal(formatBytes(-0, { locale: 'en-US' }), '0 B');
    assert.equal(formatBytes(512, { locale: 'en-US' }), '512 B');
    assert.equal(formatBytes(999, { locale: 'en-US' }), '999 B');
    assert.equal(formatBytes(999.9, { locale: 'en-US' }), '1 kB');
    assert.equal(formatBytes(1500, { locale: 'en-US' }), '1.5 kB');
    assert.equal(formatBytes(999_950, { locale: 'en-US' }), '1 MB');
    assert.equal(formatBytes(2_500_000_000, { locale: 'en-US' }), '2.5 GB');
    assert.equal(formatBytes(1e12, { locale: 'en-US' }), '1 TB');
    assert.equal(formatBytes(1e15, { locale: 'en-US' }), '1 PB');
    assert.equal(normalizeSpaces(formatBytes(1500, { locale: 'de-DE' })), '1,5 kB');

    assert.equal(formatBytes(0, { locale: 'en-US', base: 'iec' }), '0 B');
    assert.equal(formatBytes(1023, { locale: 'en-US', base: 'iec' }), '1,023 B');
    assert.equal(formatBytes(1023.9, { locale: 'en-US', base: 'iec' }), '1 KiB');
    assert.equal(formatBytes(1024, { locale: 'en-US', base: 'iec' }), '1 KiB');
    assert.equal(formatBytes(1024, { locale: 'en-US', base: 'iec', decimals: 2 }), '1.00 KiB');
    assert.equal(formatBytes(1536, { locale: 'en-US', base: 'iec' }), '1.5 KiB');
    assert.equal(formatBytes(-1536, { locale: 'en-US', base: 'iec' }), '-1.5 KiB');
    assert.equal(formatBytes(1024 ** 2, { locale: 'en-US', base: 'iec' }), '1 MiB');
    assert.equal(formatBytes(1024 ** 3, { locale: 'en-US', base: 'iec' }), '1 GiB');
    assert.equal(formatBytes(1024 ** 4, { locale: 'en-US', base: 'iec' }), '1 TiB');
    assert.equal(formatBytes(null), MISSING_VALUE);
    assert.equal(formatBytes(Number.NaN), 'NaN');
  });

  it('formats rates, percents, and durations across unit boundaries', () => {
    assert.equal(formatRate(1500, { locale: 'en-US' }), '1.5k/s');
    assert.equal(formatRate(0.5, { locale: 'en-US' }), '0.5/s');
    assert.equal(formatRate(0.5, { locale: 'en-US', unit: 'req/s' }), '0.5 req/s');
    assert.equal(formatRate(1500, { locale: 'en-US', unit: 'MB/s' }), '1.5k MB/s');
    assert.equal(formatRate(1500, { locale: 'en-US', unit: 'B/s' }), '1.5 kB/s');
    assert.equal(formatRate(1536, { locale: 'en-US', unit: 'iB/s' }), '1.5 KiB/s');
    assert.equal(formatRate(2400, { locale: 'en-US', unit: 'req/s' }), '2.4k req/s');
    assert.equal(formatRate(null), MISSING_VALUE);

    assert.equal(formatPercent(0, { locale: 'en-US' }), '0%');
    assert.equal(formatPercent(-0.00001, { locale: 'en-US' }), '0%');
    assert.equal(formatPercent(0.125, { locale: 'en-US' }), '12.5%');
    assert.equal(formatPercent(0.125, { locale: 'en-US', decimals: 2 }), '12.50%');
    assert.equal(formatPercent(1, { locale: 'en-US' }), '100%');
    assert.equal(formatPercent(-0.034, { locale: 'en-US' }), '-3.4%');
    assert.equal(normalizeSpaces(formatPercent(0.125, { locale: 'de-DE' })), '12,5 %');
    assert.equal(formatPercent(Number.NaN), 'NaN');

    assert.equal(formatDuration(0, { locale: 'en-US' }), '0ms');
    assert.equal(formatDuration(-0, { locale: 'en-US' }), '0ms');
    assert.equal(formatDuration(0.0005, { locale: 'en-US' }), '500ns');
    assert.equal(formatDuration(0.00099996, { locale: 'en-US' }), '1µs');
    assert.equal(formatDuration(0.25, { locale: 'en-US' }), '250µs');
    assert.equal(formatDuration(0.99996, { locale: 'en-US' }), '1ms');
    assert.equal(formatDuration(16.6, { locale: 'en-US' }), '16.6ms');
    assert.equal(formatDuration(999.96, { locale: 'en-US' }), '1s');
    assert.equal(formatDuration(1500, { locale: 'en-US' }), '1.5s');
    assert.equal(formatDuration(59_960, { locale: 'en-US' }), '1m');
    assert.equal(formatDuration(90_000, { locale: 'en-US' }), '1m 30s');
    assert.equal(formatDuration(120_000, { locale: 'en-US' }), '2m');
    assert.equal(formatDuration(3_599_600, { locale: 'en-US' }), '1h');
    assert.equal(formatDuration(5_400_000, { locale: 'en-US' }), '1h 30m');
    assert.equal(formatDuration(86_390_000, { locale: 'en-US' }), '1d');
    assert.equal(formatDuration(90_000_000, { locale: 'en-US' }), '1d 1h');
    assert.equal(formatDuration(-2500, { locale: 'en-US' }), '-2.5s');
    assert.equal(formatDuration(null), MISSING_VALUE);
    assert.equal(formatDuration(Number.NaN), 'NaN');
  });

  it('formats absolute and relative timestamps across locales and time zones', () => {
    const ref = Date.UTC(2026, 5, 15, 18, 30, 0);
    assert.equal(formatDate(ref, { style: 'iso' }), '2026-06-15T18:30:00.000Z');
    assert.ok(formatDate(ref, { locale: 'en-US', tz: 'utc', style: 'medium' }).includes('2026'));
    const tokyo = formatDate(ref, { locale: 'en-US', tz: 'Asia/Tokyo', style: 'short' });
    const utc = formatDate(ref, { locale: 'en-US', tz: 'utc', style: 'short' });
    assert.notEqual(tokyo, utc); // 18:30 UTC is next morning 03:30 in Tokyo.
    assert.notEqual(formatDate(ref, { locale: 'en-US', tz: 'Invalid/NoSuchZone' }), MISSING_VALUE);
    assert.equal(formatDate('not-a-date'), MISSING_VALUE);
    assert.equal(formatDate(Number.NaN), MISSING_VALUE);
    assert.equal(formatDate(null), MISSING_VALUE);

    // `style: 'message'`: same calendar day stays time-only; prior calendar day shows brief weekday + date (+ year on prior years).
    const nowUtc = Date.UTC(2026, 11, 29, 0, 0, 1); // Tue, Dec 29, 2026 00:00:01 UTC
    const sameDayStart = Date.UTC(2026, 11, 29, 0, 0, 0);
    const sameDayEnd = Date.UTC(2026, 11, 29, 23, 59, 59);
    const yestLate = Date.UTC(2026, 11, 28, 23, 59, 59); // 2s before nowUtc, previous calendar day
    const priorYear = Date.UTC(2025, 11, 31, 23, 59, 59);
    const jan1Now = Date.UTC(2026, 0, 1, 0, 0, 1);
    const futureSameDay = Date.UTC(2026, 11, 29, 12, 0, 0);
    const futureNextDay = Date.UTC(2026, 11, 30, 0, 0, 1);

    assert.equal(
      formatDate(sameDayStart, { locale: 'en-US', tz: 'utc', style: 'message', now: sameDayEnd }),
      formatDate(sameDayStart, { locale: 'en-US', tz: 'utc', style: 'time' }),
    );
    assert.equal(
      formatDate(sameDayEnd, { locale: 'en-US', tz: 'utc', style: 'message', now: sameDayStart }),
      formatDate(sameDayEnd, { locale: 'en-US', tz: 'utc', style: 'time' }),
    );
    assert.equal(
      formatDate(futureSameDay, { locale: 'en-US', tz: 'utc', style: 'message', now: nowUtc }),
      formatDate(futureSameDay, { locale: 'en-US', tz: 'utc', style: 'time' }),
    );
    assert.equal(
      formatDate(futureNextDay, { locale: 'en-US', tz: 'utc', style: 'message', now: nowUtc }),
      formatDate(futureNextDay, { locale: 'en-US', tz: 'utc', style: 'time' }),
    );
    const yestLabel = formatDate(yestLate, { locale: 'en-US', tz: 'utc', style: 'message', now: nowUtc });
    assert.match(yestLabel, /^Mon,\s*Dec\s+28$/);
    assert.ok(!yestLabel.includes('2026'), `same-year prior-day stamp omits year: ${yestLabel}`);
    assert.ok(!yestLabel.includes(':'), `prior-day brief date stamp omits clock time: ${yestLabel}`);

    const priorYearLabel = formatDate(priorYear, { locale: 'en-US', tz: 'utc', style: 'message', now: jan1Now });
    assert.match(priorYearLabel, /^Wed,\s*Dec\s+31,\s*2025$/);

    // Timezone calendar-day boundary: 2026-12-29T07:59:59Z is Dec 28 23:59:59 PST vs 08:00:01Z = Dec 29 00:00:01 PST,
    // while both are Dec 29 in UTC and Asia/Tokyo.
    const laYest = Date.UTC(2026, 11, 29, 7, 59, 59);
    const laToday = Date.UTC(2026, 11, 29, 8, 0, 1);
    assert.match(
      formatDate(laYest, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'message', now: laToday }),
      /^Mon,\s*Dec\s+28$/,
    );
    assert.equal(
      formatDate(laYest, { locale: 'en-US', tz: 'utc', style: 'message', now: laToday }),
      formatDate(laYest, { locale: 'en-US', tz: 'utc', style: 'time' }),
    );
    // Asia/Tokyo crosses midnight at 15:00 UTC: 14:59:59Z (Dec 28 23:59 JST) vs 15:00:01Z (Dec 29 00:00 JST).
    const tokyoYest = Date.UTC(2026, 11, 28, 14, 59, 59);
    const tokyoToday = Date.UTC(2026, 11, 28, 15, 0, 1);
    assert.match(
      formatDate(tokyoYest, { locale: 'en-US', tz: 'Asia/Tokyo', style: 'message', now: tokyoToday }),
      /^Mon,\s*Dec\s+28$/,
    );

    // DST transitions in America/Los_Angeles (spring-forward 2026-03-08, fall-back 2026-11-01).
    const dstSpringBefore = Date.UTC(2026, 2, 8, 7, 59, 59); // 2026-03-07 23:59:59 PST
    const dstSpringAfter = Date.UTC(2026, 2, 8, 8, 0, 1);   // 2026-03-08 00:00:01 PST
    const dstSpringLate = Date.UTC(2026, 2, 8, 12, 0, 0);   // 2026-03-08 05:00:00 PDT
    assert.match(
      formatDate(dstSpringBefore, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'message', now: dstSpringAfter }),
      /^Sat,\s*Mar\s+7$/,
    );
    assert.equal(
      formatDate(dstSpringAfter, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'message', now: dstSpringLate }),
      formatDate(dstSpringAfter, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'time' }),
    );
    const dstFallStart = Date.UTC(2026, 10, 1, 7, 0, 1);  // 2026-11-01 00:00:01 PDT
    const dstFallEnd = Date.UTC(2026, 10, 2, 7, 59, 59);  // 2026-11-01 23:59:59 PST (25h day!)
    assert.equal(
      formatDate(dstFallStart, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'message', now: dstFallEnd }),
      formatDate(dstFallStart, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'time' }),
    );
    const dstFallNext = Date.UTC(2026, 10, 2, 8, 0, 1);   // 2026-11-02 00:00:01 PST
    assert.match(
      formatDate(dstFallEnd, { locale: 'en-US', tz: 'America/Los_Angeles', style: 'message', now: dstFallNext }),
      /^Sun,\s*Nov\s+1$/,
    );

    // Local-tz fast path (`tz: undefined` and `tz: 'local'`): construct in local time so assertions hold under any host TZ.
    const localNow = new Date(2026, 11, 29, 12, 0, 0).getTime();
    const localSameDay = new Date(2026, 11, 29, 0, 0, 1).getTime();
    const localPriorDay = new Date(2026, 11, 28, 23, 59, 59).getTime();
    const localJan1Now = new Date(2026, 0, 1, 0, 0, 1).getTime();
    const localPriorYear = new Date(2025, 11, 31, 23, 59, 59).getTime();
    for (const tzOpt of [undefined, 'local'] as const) {
      const base = tzOpt === undefined ? { locale: 'en-US' } : { locale: 'en-US', tz: tzOpt };
      assert.equal(
        formatDate(localSameDay, { ...base, style: 'message', now: localNow }),
        formatDate(localSameDay, { ...base, style: 'time' }),
      );
      const localYest = formatDate(localPriorDay, { ...base, style: 'message', now: localNow });
      assert.match(localYest, /^Mon,\s*Dec\s+28$/);
      assert.ok(!localYest.includes('2026'), `local same-year prior-day stamp omits year: ${localYest}`);
      assert.match(
        formatDate(localPriorYear, { ...base, style: 'message', now: localJan1Now }),
        /^Wed,\s*Dec\s+31,\s*2025$/,
      );
    }

    // Multi-locale output (en-GB, ja-JP, ar-EG), invalid tz fallback, and invalid/out-of-range inputs.
    const yestSample = Date.UTC(2026, 11, 28, 14, 43, 0);
    assert.match(
      formatDate(yestSample, { locale: 'en-GB', tz: 'utc', style: 'message', now: nowUtc }),
      /Mon.*28.*Dec/,
    );
    assert.match(
      formatDate(yestSample, { locale: 'ja-JP', tz: 'utc', style: 'message', now: nowUtc }),
      /12月28日.*月/,
    );
    const arYest = formatDate(yestSample, { locale: 'ar-EG', tz: 'utc', style: 'message', now: nowUtc });
    assert.ok(arYest.length > 0 && arYest !== MISSING_VALUE && arYest !== formatDate(yestSample, { locale: 'ar-EG', tz: 'utc', style: 'time' }));
    assert.notEqual(
      formatDate(yestSample, { locale: 'en-US', tz: 'Invalid/NoSuchZone', style: 'message', now: nowUtc }),
      MISSING_VALUE,
    );
    assert.notEqual(
      formatDate(yestSample, { locale: 'en-US', tz: 'utc', style: 'message', now: Number.NaN }),
      MISSING_VALUE,
    );
    assert.notEqual(
      formatDate(yestSample, { locale: 'en-US', tz: 'utc', style: 'message', now: 1e16 }),
      MISSING_VALUE,
    );
    assert.equal(formatDate(1e16, { style: 'message', now: nowUtc }), MISSING_VALUE);
    assert.equal(formatDate(-1e16, { style: 'message', now: nowUtc }), MISSING_VALUE);
    assert.equal(formatDate('not-a-date', { style: 'message', now: nowUtc }), MISSING_VALUE);
    assert.equal(formatDate(Number.NaN, { style: 'message', now: nowUtc }), MISSING_VALUE);
    assert.equal(formatDate(null, { style: 'message', now: nowUtc }), MISSING_VALUE);

    assert.equal(formatRelativeTime(ref, { locale: 'en-US', now: ref }), 'now');
    assert.equal(formatRelativeTime(ref - 12_000, { locale: 'en-US', now: ref }), '12 sec. ago');
    assert.equal(formatRelativeTime(ref + 20_000, { locale: 'en-US', now: ref }), 'in 20 sec.');
    assert.equal(formatRelativeTime(ref - 45_000, { locale: 'en-US', now: ref }), '1 min. ago');
    assert.equal(formatRelativeTime(ref - 5 * 60_000, { locale: 'en-US', now: ref, style: 'long' }), '5 minutes ago');
    assert.equal(formatRelativeTime(ref - 3 * 3_600_000, { locale: 'en-US', now: ref }), '3 hr. ago');
    assert.equal(formatRelativeTime(ref - 86_400_000, { locale: 'en-US', now: ref }), 'yesterday');
    assert.equal(formatRelativeTime(ref + 86_400_000, { locale: 'en-US', now: ref }), 'tomorrow');
    assert.equal(formatRelativeTime(ref - 90 * 86_400_000, { locale: 'en-US', now: ref }), '3 mo. ago');
    assert.equal(formatRelativeTime(ref - 730 * 86_400_000, { locale: 'en-US', now: ref }), '2 yr. ago');
    assert.equal(formatRelativeTime(ref - 86_400_000, { locale: 'de-DE', now: ref }), 'gestern');
    assert.equal(formatRelativeTime(ref - 86_400_000, { locale: 'ja-JP', now: ref }), '昨日');
    assert.equal(formatRelativeTime(null, { now: ref }), MISSING_VALUE);

    // Unified `formatValue` across all 11 FormatKind variants.
    assert.equal(formatValue(1024, 'number', { locale: 'en-US' }), '1,024');
    assert.equal(formatValue(1500, 'compact', { locale: 'en-US' }), '1.5K');
    assert.equal(formatValue(1500, 'si', { locale: 'en-US', unit: 'Hz' }), '1.5 kHz');
    assert.equal(formatValue(1500, 'bytes', { locale: 'en-US' }), '1.5 kB');
    assert.equal(formatValue(1536, 'iec', { locale: 'en-US' }), '1.5 KiB');
    assert.equal(formatValue(0.25, 'percent', { locale: 'en-US' }), '25%');
    assert.equal(formatValue(2000, 'rate', { locale: 'en-US', unit: 'req/s' }), '2k req/s');
    assert.equal(formatValue(1500, 'duration', { locale: 'en-US' }), '1.5s');
    assert.ok(formatValue(ref, 'date', { locale: 'en-US', tz: 'utc' }).includes('2026'));
    assert.equal(formatValue(ref - 10_000, 'reltime', { locale: 'en-US', now: ref }), '10 sec. ago');
    assert.equal(formatValue(123, 'missing', { fallback: 'n/a' }), 'n/a');
    assert.equal(formatValue(null, 'bytes', { fallback: 'n/a' }), 'n/a');
  });

  it('enforces strict URL safety allowlist and fail-safe clipboard/share', async () => {
    for (const safe of [
      'https://example.com/path?a=1',
      'http://localhost:8080/health',
      'mailto:team@example.com',
      '/assets/app.js',
      '/docs?tab=1#top',
      './relative/file.png',
      '../parent',
      '?filter=open',
      '#section-2',
      'guide/intro.html',
      'docs/page?next=https://example.com/ok',
    ]) {
      assert.equal(isSafeUrl(safe), true, `expected safe: ${safe}`);
    }
    for (const unsafe of [
      '',
      '   ',
      'javascript:alert(1)',
      'JAVASCRIPT:void(0)',
      'java\tscript:alert(1)',
      'java\nscript:alert(1)',
      'data:text/html,<script>alert(1)</script>',
      'data:image/svg+xml,<svg/>',
      'vbscript:msgbox(1)',
      'blob:https://example.com/abc',
      'file:///etc/passwd',
      '//evil.example/phish',
      '/\\evil.example/phish',
      '\\evil.example',
      '/path\u0000injected',
    ]) {
      assert.equal(isSafeUrl(unsafe), false, `expected unsafe: ${JSON.stringify(unsafe)}`);
    }

    assert.equal(await copyText('hello'), false);
    assert.equal(await shareOrCopy({ url: 'javascript:alert(1)' }), 'failed');
    assert.equal(await shareOrCopy({}), 'failed');
  });

  it('escapes control, bidi, invisible format, and Plane-14 tag code points idempotently', () => {
    const unsafeRanges: readonly [number, number][] = [
      [0x0000, 0x001f],
      [0x007f, 0x009f],
      [0x00ad, 0x00ad],
      [0x061c, 0x061c],
      [0x200b, 0x200f],
      [0x2028, 0x202e],
      [0x2060, 0x206f],
      [0xfeff, 0xfeff],
      [0xe0000, 0xe007f],
    ];
    for (const [lo, hi] of unsafeRanges) {
      for (let cp = lo; cp <= hi; cp++) {
        const ch = String.fromCodePoint(cp);
        const want = cp === 9 ? '\\t' : cp === 10 ? '\\n' : cp === 13 ? '\\r' : `\\u{${cp.toString(16).toUpperCase()}}`;
        const got = escapeApprovalText(ch);
        assert.equal(got, want, `U+${cp.toString(16).toUpperCase()}`);
        assert.equal(escapeApprovalText(got), got, `idempotent U+${cp.toString(16).toUpperCase()}`);
      }
    }

    // Adjacent code points immediately outside each unsafe range remain untouched.
    for (const cp of [
      0x0020, 0x007e, 0x00a0, 0x00ac, 0x00ae, 0x061b, 0x061d,
      0x200a, 0x2010, 0x2027, 0x202f, 0x205f, 0x2070,
      0xfefe, 0xff00, 0xdffff, 0xe0080,
    ]) {
      const ch = String.fromCodePoint(cp);
      assert.equal(escapeApprovalText(ch), ch, `preserve U+${cp.toString(16).toUpperCase()}`);
    }

    const mixed =
      '\x00a\x07b\tc\nd\re\x7ff\x9fg\u00ADh\u061Ci\u200Bj\u2028k\u202El\u2060m\u2066n\u2069o\uFEFFp\u{E0001}q\u{E007F}   \\\n\\\u202E';
    const wantMixed =
      '\\u{0}a\\u{7}b\\tc\\nd\\re\\u{7F}f\\u{9F}g\\u{AD}h\\u{61C}i\\u{200B}j\\u{2028}k\\u{202E}l\\u{2060}m\\u{2066}n\\u{2069}o\\u{FEFF}p\\u{E0001}q\\u{E007F}   \\\\n\\\\u{202E}';
    assert.equal(escapeApprovalText(mixed), wantMixed);
    assert.equal(escapeApprovalText(wantMixed), wantMixed);

    for (const preserved of [
      '',
      'api.example.com',
      'a   b',
      '  a     b  ',
      '<img src=x onerror=alert(1)>',
      'C:\\temp\\new\\t\\n\\r\\u{202E}\\u{E0001}',
      'مرحبا بالعالم',
      'שלום עולם',
      '你好世界 こんにちは 안녕하세요',
      '🚀 ✅ 🎉 😀 👍🏽 🛡️',
    ]) {
      assert.equal(escapeApprovalText(preserved), preserved);
    }

    const src = readFileSync(new URL('../core/format.ts', import.meta.url), 'utf8');
    assert.equal(/^\s*import\b/m.test(src), false, 'format.ts must stay dependency-free');
    assert.equal(/\b(?:window|document|HTMLElement)\b/.test(src), false, 'format.ts must avoid DOM globals');
  });
});

describe('clients/web/core/gesture.ts (pure math & classifiers)', () => {
  it('bounds rubberBand asymptotically, projects detents, and guards 0..16px OS edges', () => {
    assert.equal(OS_EDGE_GUARD_PX, 16);
    assert.equal(APP_EDGE_BACK_MAX_PX, 32);
    assert.equal(rubberBand(0, 300), 0);
    assert.equal(rubberBand(100, 0), 0);
    assert.equal(rubberBand(Number.NaN, 300), 0);
    assert.ok(rubberBand(100, 300) > 0 && rubberBand(100, 300) < 55);
    assert.ok(rubberBand(200, 300) > rubberBand(100, 300));
    assert.ok(rubberBand(1e9, 300) <= 300);
    assert.equal(rubberBand(-120, 300), -rubberBand(120, 300));

    // d = 0.998/ms projects v = 1 px/ms by +499px.
    assert.equal(projectSnap(100, 0, [0, 300, 600]), 0);
    assert.equal(projectSnap(100, 1.0, [0, 300, 600]), 600);
    assert.equal(projectSnap(500, -0.9, [0, 300, 600]), 0);
    assert.equal(projectSnap(42, 1.0, []), 42);

    assert.equal(isInOsEdgeGuard(0, 390), true);
    assert.equal(isInOsEdgeGuard(15.9, 390), true);
    assert.equal(isInOsEdgeGuard(16, 390), false);
    assert.equal(isInOsEdgeGuard(32, 390), false);
    assert.equal(isInOsEdgeGuard(374, 390), false);
    assert.equal(isInOsEdgeGuard(374.1, 390), true);
    assert.equal(isInOsEdgeGuard(390, 390), true);

    assert.equal(touchActionForRole('splitter', 'x'), 'none');
    assert.equal(touchActionForRole('pan-zoom'), 'none');
    assert.equal(touchActionForRole('sortable'), 'none');
    assert.equal(touchActionForRole('swipe-row', 'x'), 'pan-y');
    assert.equal(touchActionForRole('edge-back', 'x'), 'pan-y');
    assert.equal(touchActionForRole('sheet', 'y'), 'pan-y');
    assert.equal(touchActionForRole('ptr', 'y'), 'pan-y');
    assert.equal(touchActionForRole('ptr', 'x'), 'pan-x');
  });

  it('distinguishes direct wheel gestures from post-lift OS momentum decay tails', () => {
    const filter = createWheelInertiaFilter();
    // Active finger contact ramping up.
    assert.equal(filter.isInertia(-18, 0), false);
    assert.equal(filter.isInertia(-42, 16), false);
    assert.equal(filter.isInertia(-64, 32), false);
    // Finger lifted: monotonically decaying tail within 140ms gaps.
    assert.equal(filter.isInertia(-48, 48), false); // first drop
    assert.equal(filter.isInertia(-34, 64), true); // second drop -> latched in tail
    assert.equal(filter.isInertia(-24, 80), true);
    assert.equal(filter.isInertia(-24, 96), true); // quantized micro-plateau stays latched
    assert.equal(filter.isInertia(-12, 112), true);
    assert.equal(filter.isInertia(-4, 128), true);

    // Active re-acceleration immediately exits inertia tail.
    assert.equal(filter.isInertia(-36, 144), false);

    // Decay again, then pause > 140ms -> new gesture is direct contact.
    assert.equal(filter.isInertia(-24, 160), false);
    assert.equal(filter.isInertia(-14, 176), true);
    assert.equal(filter.isInertia(-10, 340), false); // 164ms > 140ms

    // Sign flip also immediately resets tail.
    assert.equal(filter.isInertia(-7, 356), false);
    assert.equal(filter.isInertia(-4, 372), true);
    assert.equal(filter.isInertia(5, 388), false);
  });
});

describe('clients/web/core/floating.ts (pure solver)', () => {
  const viewport = rect(0, 0, 1024, 768);

  it('positions all 12 placements and computes exact anchor-relative --imp-transform-origin', () => {
    const anchor = rect(400, 300, 80, 32); // center = (440, 316)
    const size = { width: 200, height: 120 };

    const bs = computeFloatingPosition({ anchorRect: anchor, floatingSize: size, safeRect: viewport });
    assert.equal(bs.placement, 'bottom-start');
    assert.equal(bs.side, 'bottom');
    assert.equal(bs.x, 400);
    assert.equal(bs.y, 338);
    assert.equal(bs.transformOrigin, '40px 0px');

    const topCenter = computeFloatingPosition({
      anchorRect: anchor,
      floatingSize: size,
      safeRect: viewport,
      placement: 'top',
    });
    assert.equal(topCenter.x, 340);
    assert.equal(topCenter.y, 174);
    assert.equal(topCenter.transformOrigin, '100px 120px');

    const all: Placement[] = [
      'top', 'top-start', 'top-end',
      'bottom', 'bottom-start', 'bottom-end',
      'start', 'start-start', 'start-end',
      'end', 'end-start', 'end-end',
    ];
    for (const placement of all) {
      const p = computeFloatingPosition({ anchorRect: anchor, floatingSize: size, safeRect: viewport, placement });
      assert.equal(p.placement, placement);
      assert.ok(p.x >= viewport.left + 8 && p.x + size.width <= viewport.right - 8);
      assert.ok(p.y >= viewport.top + 8 && p.y + size.height <= viewport.bottom - 8);
    }
  });

  it('flips, shifts, positions arrows, clamps to safeWorkRect insets, and mirrors under RTL', () => {
    // Flip bottom-start -> top-start and shift left inside safeWorkRect with reserved bars + keyboard.
    const safe = rect(48, 44, 920, 420); // right = 968, bottom = 464
    const nearBottomRight = rect(880, 410, 60, 32); // centerX = 910
    const pos = computeFloatingPosition({
      anchorRect: nearBottomRight,
      floatingSize: { width: 220, height: 160 },
      safeRect: safe,
      placement: 'bottom-start',
      offset: 6,
      arrowSize: { width: 12, height: 12 },
    });
    assert.equal(pos.placement, 'top-start');
    assert.equal(pos.side, 'top');
    assert.equal(pos.x, 968 - 8 - 220); // 740
    assert.equal(pos.y, 410 - 6 - 160); // 244
    assert.ok(pos.x >= safe.left && pos.x + 220 <= safe.right);
    assert.ok(pos.y >= safe.top && pos.y + 160 <= safe.bottom);
    assert.equal(pos.transformOrigin, '170px 160px'); // 910 - 740 = 170
    assert.equal(pos.arrowX, 164); // 170 - 6 = 164
    assert.equal(pos.arrowY, null);

    // Tall menu clamps maxHeight to remaining safeWorkRect instead of escaping safe bounds.
    const tall = computeFloatingPosition({
      anchorRect: rect(200, 220, 100, 30),
      floatingSize: { width: 180, height: 900 },
      safeRect: safe,
      placement: 'bottom-start',
    });
    assert.ok(tall.maxHeight <= safe.bottom - 8 - (220 + 30 + 6));
    assert.ok(tall.y >= safe.top + 8 && tall.y + tall.maxHeight <= safe.bottom - 8);

    // Arrow clamps within 8px of corner when anchor is tiny near extreme edge.
    const edgeArrow = computeFloatingPosition({
      anchorRect: rect(952, 100, 12, 24), // centerX = 958
      floatingSize: { width: 200, height: 80 },
      safeRect: safe,
      placement: 'bottom-end',
      arrowSize: { width: 12, height: 12 },
    });
    assert.equal(edgeArrow.arrowX, 200 - 12 - 8); // 180 (clamped at 8px from right edge)

    // RTL logical placement mirroring.
    const anchor = rect(400, 300, 80, 32); // right = 480, centerX = 440
    const rtlBottomStart = computeFloatingPosition({
      anchorRect: anchor,
      floatingSize: { width: 200, height: 100 },
      safeRect: viewport,
      placement: 'bottom-start',
      rtl: true,
    });
    assert.equal(rtlBottomStart.x, 280); // 480 - 200
    assert.equal(rtlBottomStart.transformOrigin, '160px 0px'); // 440 - 280

    const rtlStart = computeFloatingPosition({
      anchorRect: anchor,
      floatingSize: { width: 120, height: 60 },
      safeRect: viewport,
      placement: 'start',
      rtl: true,
    });
    assert.equal(rtlStart.side, 'right');
    assert.equal(rtlStart.x, 486);
    assert.equal(rtlStart.transformOrigin, '0px 30px');

    const rtlEndFlip = computeFloatingPosition({
      anchorRect: rect(20, 300, 60, 32),
      floatingSize: { width: 160, height: 60 },
      safeRect: viewport,
      placement: 'end',
      rtl: true,
    });
    assert.equal(rtlEndFlip.placement, 'start');
    assert.equal(rtlEndFlip.side, 'right');
  });

  it('attachFloating ignores inner/sibling scrolls, skips redundant unclamps, and preserves scroll offsets on remeasure', () => {
    type Listener = (ev: { target: unknown }) => void;
    const listeners = new Map<string, Set<Listener>>();
    const rafQueue: Array<() => void> = [];
    const flushRaf = (): void => {
      while (rafQueue.length) rafQueue.shift()!();
    };
    const win = {
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }) {
        let set = listeners.get(type);
        if (!set) listeners.set(type, (set = new Set()));
        set.add(fn);
        opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
      },
      requestAnimationFrame(fn: () => void) {
        rafQueue.push(fn);
        return rafQueue.length;
      },
      cancelAnimationFrame() {
        rafQueue.length = 0;
      },
      getComputedStyle: () => ({ direction: 'ltr' }),
    };
    const doc = { defaultView: win, nodeType: 9 };
    const fireScroll = (target: unknown): void => {
      for (const fn of listeners.get('scroll') ?? []) fn({ target });
      flushRaf();
    };

    class FakeEl {
      readonly nodeType = 1;
      readonly ownerDocument = doc;
      isConnected = true;
      children: FakeEl[] = [];
      dataset: Record<string, string> = {};
      scrollTop = 0;
      scrollLeft = 0;
      bounds: RectLike = rect(0, 0, 0, 0);
      naturalW = 200;
      naturalH = 100;
      headerH = 0;
      unclampCount = 0;
      measureCount = 0;
      private readonly props = new Map<string, string>();
      private _maxW = '';
      private _maxH = '';
      readonly style: Record<string, unknown>;
      constructor() {
        const self = this;
        this.style = {
          position: '',
          inset: '',
          margin: '',
          left: '',
          top: '',
          inlineSize: '',
          get maxInlineSize() { return self._maxW; },
          set maxInlineSize(v: string) { self._maxW = v; },
          get maxBlockSize() { return self._maxH; },
          set maxBlockSize(v: string) {
            if (v === '' && self._maxH !== '') self.unclampCount++;
            self._maxH = v;
          },
          getPropertyValue: (k: string) => self.props.get(k) ?? '',
          setProperty: (k: string, v: string) => { self.props.set(k, v); },
        };
      }
      contains(other: unknown): boolean {
        if (other === this) return true;
        return this.children.some((c) => c.contains(other));
      }
      querySelectorAll(): FakeEl[] {
        const out: FakeEl[] = [];
        for (const c of this.children) out.push(c, ...c.querySelectorAll());
        return out;
      }
      closest(): null { return null; }
      getBoundingClientRect(): RectLike { return this.bounds; }
      private clampScrollsOnLayout(): void {
        // Mirror browser layout: expanding a clamped popover synchronously clamps scrollTop/scrollLeft.
        const maxH = Number.parseFloat(this._maxH);
        const effH = Number.isFinite(maxH) ? Math.min(this.naturalH, maxH) : this.naturalH;
        const maxW = Number.parseFloat(this._maxW);
        const effW = Number.isFinite(maxW) ? Math.min(this.naturalW, maxW) : this.naturalW;
        if (this.scrollTop > this.naturalH - effH) this.scrollTop = Math.max(0, this.naturalH - effH);
        if (this.scrollLeft < -(this.naturalW - effW)) this.scrollLeft = -(this.naturalW - effW);
        for (const c of this.children) {
          const bodyH = Math.max(0, effH - this.headerH);
          const bodyMax = Math.max(0, c.naturalH - bodyH);
          if (c.scrollTop > bodyMax) c.scrollTop = bodyMax;
          if (!Number.isFinite(maxW) && c.scrollLeft < 0) c.scrollLeft = 0;
        }
      }
      get offsetWidth(): number {
        this.measureCount++;
        this.clampScrollsOnLayout();
        const maxW = Number.parseFloat(this._maxW);
        return Number.isFinite(maxW) ? Math.min(this.naturalW, maxW) : this.naturalW;
      }
      get offsetHeight(): number {
        this.clampScrollsOnLayout();
        const maxH = Number.parseFloat(this._maxH);
        return Number.isFinite(maxH) ? Math.min(this.naturalH, maxH) : this.naturalH;
      }
    }

    const asEl = (e: FakeEl): HTMLElement => e as unknown as HTMLElement;
    const asSafe = (r: RectLike): DOMRectReadOnly => r as unknown as DOMRectReadOnly;
    let safe = rect(0, 52, 443, 698); // top=52, bottom=750, minY=60, maxY=742

    const feed = new FakeEl();
    const anchor = new FakeEl();
    anchor.bounds = rect(60, 436, 180, 28); // top space=370, bottom space=272
    feed.children.push(anchor);
    const sibling = new FakeEl();

    const pop = new FakeEl();
    pop.naturalW = 420;
    pop.naturalH = 530;
    pop.headerH = 60;
    const body = new FakeEl();
    body.naturalH = 470;
    const nestedAnchor = new FakeEl();
    nestedAnchor.bounds = rect(80, 200, 100, 24);
    body.children.push(nestedAnchor);
    pop.children.push(body);

    const nestedPop = new FakeEl();
    nestedPop.naturalW = 120;
    nestedPop.naturalH = 60;

    const ac = new AbortController();
    const ctl = attachFloating(asEl(anchor), asEl(pop), {
      placement: 'bottom-start',
      safeRect: () => asSafe(safe),
      signal: ac.signal,
    });
    attachFloating(asEl(nestedAnchor), asEl(nestedPop), {
      placement: 'bottom-start',
      safeRect: () => asSafe(safe),
      signal: ac.signal,
    });

    assert.equal(pop.dataset['side'], 'top');
    assert.equal(pop.style['maxBlockSize'], '370px');
    const baseMeasures = pop.measureCount;
    const nestedTop0 = nestedPop.style['top'];

    // Scrolling inside body/pop, sibling, or anchor itself must never re-measure pop or reset scrollTop.
    body.scrollTop = 95;
    body.scrollLeft = -32; // negative RTL offset
    pop.scrollTop = 40;
    nestedAnchor.bounds = rect(80, 150, 100, 24);
    for (const target of [body, pop, sibling, anchor]) fireScroll(target);
    assert.equal(pop.measureCount, baseMeasures, 'inner/sibling/self scroll must not re-measure floating');
    assert.equal(pop.unclampCount, 0);
    assert.equal(body.scrollTop, 95);
    assert.equal(body.scrollLeft, -32);
    assert.equal(pop.scrollTop, 40);
    // Nested popover anchored inside outer popover's scrolling body DOES reposition.
    assert.notEqual(nestedPop.style['top'], nestedTop0);
    assert.equal(nestedPop.style['top'], '180px');

    // Update with no extra room and same side (e.g. anchor pill width change) skips unclamping.
    anchor.bounds = rect(60, 436, 210, 28);
    ctl.update();
    assert.equal(pop.unclampCount, 0, 'redundant unclamp skipped when clamped with no extra room');
    assert.equal(body.scrollTop, 95);

    // Outer ancestor scroll expanding room (height + width) unclamps to measure natural size AND restores scroll offsets.
    safe = rect(0, 52, 460, 698);
    anchor.bounds = rect(60, 476, 210, 28); // top space=410 (> 370)
    fireScroll(feed);
    assert.equal(pop.style['maxBlockSize'], '410px');
    assert.equal(pop.unclampCount, 1);
    assert.equal(body.scrollTop, 95);
    assert.equal(body.scrollLeft, -32);
    assert.equal(pop.scrollTop, 40);

    // Document and window scroll events still reposition.
    anchor.bounds = rect(60, 496, 210, 28); // top space=430
    fireScroll(doc);
    assert.equal(pop.style['maxBlockSize'], '430px');
    assert.equal(body.scrollTop, 95);
    anchor.bounds = rect(60, 466, 210, 28); // top space=400 (shrinking skips unclamp)
    const unclampsBeforeShrink = pop.unclampCount;
    fireScroll(win);
    assert.equal(pop.style['maxBlockSize'], '400px');
    assert.equal(pop.unclampCount, unclampsBeforeShrink);
    assert.equal(body.scrollTop, 95);

    // Clamped on primary bottom side when opposite top side grows: unclamps, flips, preserves scrollTop.
    safe = rect(0, 100, 443, 400); // minY=108, maxY=492
    anchor.bounds = rect(60, 260, 180, 26); // top space=146, bottom space=200
    ctl.update();
    assert.equal(pop.dataset['side'], 'bottom');
    assert.equal(pop.style['maxBlockSize'], '200px');
    body.scrollTop = 120;
    safe = rect(0, 0, 443, 500); // minY=8, maxY=492 -> top space=246, bottom space=200
    ctl.update();
    assert.equal(pop.dataset['side'], 'top');
    assert.equal(pop.style['maxBlockSize'], '246px');
    assert.equal(body.scrollTop, 120);

    // Unclamped popover (smaller than clamp) never clears maxBlockSize on update.
    const small = new FakeEl();
    small.naturalW = 140;
    small.naturalH = 80;
    const smallCtl = attachFloating(asEl(anchor), asEl(small), {
      placement: 'bottom-start',
      safeRect: () => asSafe(safe),
      signal: ac.signal,
    });
    smallCtl.update();
    assert.equal(small.unclampCount, 0);

    ac.abort();
    assert.equal(listeners.get('scroll')?.size ?? 0, 0);
  });
});

describe('clients/web/core/virtual.ts', () => {
  it('matches exact prefix-sum reference across arbitrary variable heights, zero-height rows, and boundaries', () => {
    const empty = createVirtualizer({ count: 0, estimateSize: 34 });
    assert.deepEqual(empty.range().items, []);
    assert.equal(empty.totalSize, 0);
    assert.equal(empty.indexAtOffset(0), -1);
    assert.equal(empty.scrollToKey('missing'), null);

    // Exact viewport boundary: 10 rows of 40px, viewport 120px at offset 80 -> visible rows [2, 3, 4] only.
    const exact = createVirtualizer({ count: 10, estimateSize: 40, overscan: 0 });
    assert.equal(exact.offsetOf(Number.NaN), 0);
    assert.equal(exact.sizeOf(Number.NaN), 0);
    assert.equal(exact.measureIndex(Number.NaN, 80), 0);
    exact.setViewport(80, 120);
    const r0 = exact.range();
    assert.equal(r0.startIndex, 2);
    assert.equal(r0.endIndex, 5);
    assert.equal(r0.offsetBefore, 80);
    assert.equal(r0.offsetAfter, 200);

    // Deterministic fuzz against brute-force array prefix sums.
    const n = 250;
    const ref = new Array<number>(n).fill(32);
    const v = createVirtualizer({ count: n, estimateSize: 32, overscan: 3, keyFor: (i) => `k-${i}` });
    let seed = 0x12345678;
    const nextRand = (): number => {
      seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
      return seed / 0x1_0000_0000;
    };
    for (let step = 0; step < 500; step++) {
      const idx = Math.floor(nextRand() * n);
      const sz = nextRand() < 0.08 ? 0 : Math.floor(nextRand() * 180) + 16;
      ref[idx] = sz;
      v.measureIndex(idx, sz);
    }

    let running = 0;
    for (let i = 0; i < n; i++) {
      assert.equal(v.offsetOf(i), running);
      assert.equal(v.sizeOf(i), ref[i]);
      if (ref[i]! > 0) {
        assert.equal(v.indexAtOffset(running), i);
        assert.equal(v.indexAtOffset(running + ref[i]! - 0.5), i);
      }
      running += ref[i]!;
    }
    assert.equal(v.totalSize, running);

    v.setViewport(1500, 300);
    const win = v.range();
    assert.equal(
      win.offsetBefore + win.items.reduce((acc, it) => acc + it.size, 0) + win.offsetAfter,
      running,
    );
  });

  it('preserves scroll anchor on dynamic row resize, keeps pinnedKey mounted off-screen, and retains sizes across reorders', () => {
    const v = createVirtualizer({
      count: 1000,
      estimateSize: 30,
      overscan: 2,
      keyFor: (i) => `row-${i}`,
      pinnedKey: 'row-5',
    });
    v.setViewport(3000, 150); // anchor is row-100 at offset 3000

    const anchorVisualBefore = v.offsetOf(100) - v.scrollOffset;
    assert.equal(anchorVisualBefore, 0);

    // Row strictly above anchor grows by +70px -> scrollOffset advances by +70, zero anchor jump.
    const deltaAbove = v.measureKey('row-40', 100);
    assert.equal(deltaAbove, 70);
    assert.equal(v.offsetOf(100) - v.scrollOffset, anchorVisualBefore);

    // Anchor row and row below grow -> zero scrollOffset adjustment, zero anchor jump.
    assert.equal(v.measureKey('row-100', 80), 0);
    assert.equal(v.measureKey('row-120', 90), 0);
    assert.equal(v.offsetOf(100) - v.scrollOffset, anchorVisualBefore);

    // Pinned row-5 (far before startIndex=98) remains first item in range().items, strictly sorted.
    const rBefore = v.range();
    assert.equal(rBefore.items[0]?.key, 'row-5');
    assert.equal(rBefore.items[0]?.pinned, true);
    assert.equal(rBefore.items[1]?.index, 98);
    assert.equal(rBefore.items[1]?.pinned, false);

    // Pinned row after endIndex sits at end of items, strictly sorted.
    v.setPinnedKey('row-900');
    const rAfter = v.range();
    assert.equal(rAfter.items.at(-1)?.key, 'row-900');
    assert.equal(rAfter.items.at(-1)?.pinned, true);
    for (let i = 1; i < rAfter.items.length; i++) {
      assert.ok(rAfter.items[i]!.index > rAfter.items[i - 1]!.index);
    }

    // Pinned row inside visible window is marked pinned once without duplication.
    v.setPinnedKey('row-100');
    const rIn = v.range();
    assert.equal(rIn.items.filter((it) => it.key === 'row-100').length, 1);
    assert.equal(rIn.items.find((it) => it.key === 'row-100')?.pinned, true);

    // scrollToKey supports start, center, end, nearest.
    const centered = v.scrollToKey('row-500', { align: 'center' });
    assert.notEqual(centered, null);
    assert.equal(centered, v.offsetOf(500) - (150 - 30) * 0.5);
    assert.equal(v.scrollToKey('row-500', { align: 'nearest' }), centered);

    // Prepending 10 new items retains measured sizes of 'row-40' (100px) and 'row-100' (80px).
    v.setItems({
      count: 1010,
      keyFor: (i) => (i < 10 ? `new-${i}` : `row-${i - 10}`),
    });
    assert.equal(v.indexOfKey('row-40'), 50);
    assert.equal(v.sizeOf(50), 100);
    assert.equal(v.sizeOf(110), 80);
  });

  it('sustains 100,000 variable-height rows with p95 frame query far below 16.6 ms', () => {
    const count = 100_000;
    const buildStart = performance.now();
    const v = createVirtualizer({
      count,
      estimateSize: 34,
      overscan: 5,
      pinnedKey: 42,
    });
    v.setViewport(0, 680);
    // Measure 5,000 variable-height rows across the full 100k span (materializes & updates Fenwick tree).
    for (let i = 0; i < count; i += 20) {
      v.measureIndex(i, 28 + ((i * 37) % 96));
    }
    const buildMs = performance.now() - buildStart;

    const samples: number[] = [];
    const maxScroll = v.totalSize - 680;
    for (let f = 0; f < 1000; f++) {
      const t0 = performance.now();
      const pos = ((f * 9973) % 1000) * (maxScroll / 1000);
      v.setViewport(pos, 680);
      // Mix dynamic measurement + range computation in each frame.
      v.measureIndex((f * 97) % count, 30 + (f % 64));
      const r = v.range();
      assert.ok(r.items.length > 0 && r.items.length <= 45);
      assert.ok(r.items.some((it) => it.key === 42 && it.pinned));
      samples.push(performance.now() - t0);
    }
    samples.sort((a, b) => a - b);
    const p95 = percentile(samples, 95);
    assert.ok(buildMs < 200, `100k Fenwick build took ${buildMs.toFixed(2)}ms`);
    assert.ok(p95 <= 16.6, `100k virtualizer p95 ${p95.toFixed(3)}ms exceeded 16.6ms`);
  });
});

describe('clients/web/core/motion.ts (headless physics & tiers)', () => {
  it('exposes frequency-tiered durations, hydration guard, and desktop-safe hapticTick', () => {
    assert.equal(MOTION_DURATION_MS.instant, 0);
    assert.equal(MOTION_DURATION_MS.fast, 110);
    assert.equal(MOTION_DURATION_MS.normal, 150);
    assert.equal(MOTION_DURATION_MS.exit, 100);
    assert.equal(MOTION_DURATION_MS.spatial, 230);
    assert.equal(LOADING_DELAY_MS, 120);
    assert.equal(WARM_HANDOFF_MS, 300);
    assert.ok(MOTION_EASING.standard.startsWith('cubic-bezier('));
    assert.ok(MOTION_EASING.exit.startsWith('cubic-bezier('));
    assert.equal(tierDurationMs('normal'), 150);

    assert.equal(isHydrating(), false);
    assert.throws(() => {
      withHydrating(() => {
        assert.equal(isHydrating(), true);
        throw new Error('boom');
      });
    });
    assert.equal(isHydrating(), false);

    // Desktop / non-browser hapticTick is an unconditional no-op.
    hapticTick();
    hapticTick('threshold');
    hapticTick('confirm');
  });

  it('preserves instantaneous position and velocity across mid-flight spring().retarget() and stays critically damped', async () => {
    // Drive spring() with a deterministic monotonic clock + rAF harness so OS scheduler
    // preemption under parallel test load cannot drift tick/retarget timestamps.
    const g = globalThis as typeof globalThis & {
      requestAnimationFrame?: (cb: (t: number) => void) => number;
      cancelAnimationFrame?: (id: number) => void;
    };
    const perfObj = g.performance;
    const origNowDesc = Object.getOwnPropertyDescriptor(perfObj, 'now');
    const origRafDesc = Object.getOwnPropertyDescriptor(g, 'requestAnimationFrame');
    const origCancelDesc = Object.getOwnPropertyDescriptor(g, 'cancelAnimationFrame');

    let nowMs = 1_000;
    let nextRafId = 1;
    const pendingRafs = new Map<number, (t: number) => void>();
    const MAX_FRAMES = 200;

    const stepFrame = (dtMs = 16): boolean => {
      nowMs += dtMs;
      if (pendingRafs.size === 0) return false;
      const batch = [...pendingRafs.entries()];
      pendingRafs.clear();
      for (const [, cb] of batch) cb(nowMs);
      return true;
    };
    const runUntil = (cond: () => boolean, dtMs = 16, maxFrames = MAX_FRAMES): number => {
      let frames = 0;
      while (!cond()) {
        assert.ok(frames < maxFrames, `spring did not satisfy condition within ${maxFrames} frames (${maxFrames * dtMs}ms)`);
        assert.ok(pendingRafs.size > 0, `spring stopped scheduling frames after ${frames} frames before condition was met`);
        stepFrame(dtMs);
        frames++;
      }
      return frames;
    };
    const drainFrames = (dtMs = 16, maxFrames = MAX_FRAMES): number => {
      let frames = 0;
      while (pendingRafs.size > 0) {
        assert.ok(frames < maxFrames, `spring did not settle within ${maxFrames} frames (${maxFrames * dtMs}ms)`);
        stepFrame(dtMs);
        frames++;
      }
      return frames;
    };

    Object.defineProperty(perfObj, 'now', {
      configurable: true,
      writable: true,
      value: () => nowMs,
    });
    Object.defineProperty(g, 'requestAnimationFrame', {
      configurable: true,
      writable: true,
      value: (cb: (t: number) => void): number => {
        const id = nextRafId++;
        pendingRafs.set(id, cb);
        return id;
      },
    });
    Object.defineProperty(g, 'cancelAnimationFrame', {
      configurable: true,
      writable: true,
      value: (id: number): void => {
        pendingRafs.delete(id);
      },
    });

    const ac = new AbortController();
    try {
      const trace: number[] = [];
      let midReached = false;
      const s = spring(0, {
        preset: 'spatial',
        onUpdate: (v) => {
          trace.push(v);
          if (!midReached && v >= 90) midReached = true;
        },
        signal: ac.signal,
      });

      const first = s.retarget(200);
      runUntil(() => midReached);

      const posBefore = s.value.value;
      const velBefore = s.velocity();
      assert.ok(posBefore >= 90 && posBefore < 198, `expected mid-flight position, got ${posBefore}`);
      assert.ok(velBefore > 0, `expected positive forward velocity, got ${velBefore}`);

      const reversed = s.retarget(0);
      const posAfter = s.value.value;
      const velAfter = s.velocity();

      // C1-continuous: <= 2px position jump and exact velocity carryover before smooth turnaround.
      assert.ok(Math.abs(posAfter - posBefore) <= 2, `position jumped: ${posBefore} -> ${posAfter}`);
      assert.ok(Math.abs(velAfter - velBefore) < 0.05, `velocity jumped: ${velBefore} -> ${velAfter}`);
      assert.ok(velAfter > 0, 'positive momentum must carry smoothly into reversal');

      drainFrames();
      await first;
      await reversed;
      assert.equal(pendingRafs.size, 0, 'settled spring must leave 0 pending rAF callbacks');
      assert.equal(s.value.value, 0);
      assert.equal(s.value.peek(), 0);
      assert.equal(s.velocity(), 0);
      assert.ok(trace.length >= 4);

      // Sub-frame retarget (before first 16ms tick) preserves exact analytical position and velocity continuity.
      const sub = spring(0, { preset: 'spatial', signal: ac.signal });
      const sub1 = sub.retarget(200);
      nowMs += 12; // advance 12ms without firing the 16ms rAF
      const subPb = sub.value.value;
      const subVb = sub.velocity();
      const sub2 = sub.retarget(0);
      const subPa = sub.value.value;
      const subVa = sub.velocity();
      assert.ok(subPb > 5, `expected sub-frame position > 5, got ${subPb}`);
      assert.ok(Math.abs(subPa - subPb) < 1e-9, `sub-frame position jumped: ${subPb} -> ${subPa}`);
      assert.ok(subVb > 0.5, `expected sub-frame velocity > 0.5, got ${subVb}`);
      assert.ok(Math.abs(subVa - subVb) < 0.05, `sub-frame velocity dropped: ${subVb} -> ${subVa}`);
      drainFrames();
      await Promise.all([sub1, sub2]);
      assert.equal(pendingRafs.size, 0);
      assert.equal(sub.value.value, 0);

      // Re-entrant retarget() inside onUpdate (both mid-flight and on settle) completes cleanly.
      let reentrantPromise: Promise<void> | null = null;
      let chained = false;
      const reentrant = spring(0, {
        preset: 'snappy',
        signal: ac.signal,
        onUpdate: (v) => {
          if (!chained && v === 100) {
            chained = true;
            reentrantPromise = reentrant.retarget(50);
          }
        },
      });
      const reentrantFirst = reentrant.retarget(100);
      drainFrames();
      await reentrantFirst;
      assert.equal(chained, true);
      assert.notEqual(reentrantPromise, null);
      await reentrantPromise!;
      assert.equal(pendingRafs.size, 0);
      assert.equal(reentrant.value.value, 50);
      assert.equal(reentrant.velocity(), 0);

      // Small-domain spring (e.g. scale 0.96 -> 1.0) animates across frames without premature 0.01 snap.
      const smallSamples: number[] = [];
      const small = spring(0.96, {
        preset: 'snappy',
        signal: ac.signal,
        onUpdate: (v) => smallSamples.push(v),
      });
      const smallDone = small.retarget(1.0);
      drainFrames();
      await smallDone;
      assert.equal(pendingRafs.size, 0);
      assert.equal(small.value.value, 1.0);
      assert.ok(smallSamples.some((v) => v > 0.99 && v < 0.9999), `expected fine settle steps, got ${smallSamples.join(',')}`);

      // Critically damped snappy spring settles without overshoot.
      let maxVal = 0;
      const snappy = spring(0, {
        preset: 'snappy',
        onUpdate: (v) => {
          if (v > maxVal) maxVal = v;
        },
        signal: ac.signal,
      });
      const snappyDone = snappy.retarget(100);
      drainFrames();
      await snappyDone;
      assert.equal(pendingRafs.size, 0);
      assert.equal(snappy.value.value, 100);
      assert.ok(maxVal <= 100.01, `critically damped spring overshot to ${maxVal}`);

      // Bouncy (zeta = 0.80) overshoots <= 1.6% and settles cleanly.
      let bouncyMax = 0;
      const bouncy = spring(0, {
        preset: 'bouncy',
        onUpdate: (v) => {
          if (v > bouncyMax) bouncyMax = v;
        },
        signal: ac.signal,
      });
      const bouncyDone = bouncy.retarget(100);
      drainFrames();
      await bouncyDone;
      assert.equal(pendingRafs.size, 0);
      assert.equal(bouncy.value.value, 100);
      assert.ok(bouncyMax > 100 && bouncyMax <= 101.65, `expected <=1.6% overshoot, got ${bouncyMax - 100}%`);

      // AbortSignal tears down an in-flight spring and resolves its promise immediately.
      const abortCtrl = new AbortController();
      const aborted = spring(0, { preset: 'spatial', signal: abortCtrl.signal });
      const inflight = aborted.retarget(500);
      assert.equal(pendingRafs.size, 1);
      abortCtrl.abort();
      assert.equal(pendingRafs.size, 0, 'aborting an in-flight spring must cancel its scheduled rAF');
      await inflight;
      assert.equal(aborted.velocity(), 0);
      assert.ok(aborted.value.value < 500);
    } finally {
      ac.abort();
      if (origNowDesc) Object.defineProperty(perfObj, 'now', origNowDesc);
      else Reflect.deleteProperty(perfObj, 'now');
      if (origRafDesc) Object.defineProperty(g, 'requestAnimationFrame', origRafDesc);
      else Reflect.deleteProperty(g, 'requestAnimationFrame');
      if (origCancelDesc) Object.defineProperty(g, 'cancelAnimationFrame', origCancelDesc);
      else Reflect.deleteProperty(g, 'cancelAnimationFrame');
    }
  });
});
