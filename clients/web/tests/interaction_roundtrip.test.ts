/**
 * Pure Node unit tests for `clients/web/tests/interaction_roundtrip.ts`:
 * inner-icon hit-point selection, viewport clipping, `aria-expanded` sync
 * checks, residue diffing, trusted CDP dispatch payloads, and report
 * formatting.
 */

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';

import type { ResidueSnapshot, RoundtripCdp, ViewportRect } from './interaction_roundtrip.ts';
import {
  checkAriaExpanded,
  chooseTriggerHitPoint,
  diffResidue,
  dispatchKey,
  dispatchPointerTap,
  dispatchTouchSwipe,
  formatRoundtripReport,
} from './interaction_roundtrip.ts';

function rect(left: number, top: number, width: number, height: number): ViewportRect {
  return { left, top, right: left + width, bottom: top + height, width, height };
}

function cleanResidue(overrides: Partial<ResidueSnapshot> = {}): ResidueSnapshot {
  return {
    inertIds: [],
    pointerNoneIds: [],
    htmlPointerEvents: 'auto',
    bodyPointerEvents: 'auto',
    htmlOverflow: 'visible',
    bodyOverflow: 'visible',
    htmlOverflowY: 'visible',
    bodyOverflowY: 'visible',
    htmlScrollLockAttrs: [],
    bodyScrollLockAttrs: [],
    visibleScrims: [],
    openOverlays: [],
    ...overrides,
  };
}

function recordingCdp(): {
  readonly cdp: RoundtripCdp;
  readonly calls: Array<{ readonly method: string; readonly params?: Record<string, unknown> }>;
} {
  const calls: Array<{ readonly method: string; readonly params?: Record<string, unknown> }> = [];
  return {
    calls,
    cdp: {
      async send(method, params) {
        calls.push({ method, params });
        return {};
      },
    },
  };
}

describe('interaction_roundtrip pure helpers', () => {
  it('prefers inner icon coordinates, supports center/edge, and clips to viewport', () => {
    const vp = { width: 443, height: 862 };
    const trig = rect(390, 100, 44, 44);
    const icon = rect(408, 118, 16, 16);

    assert.deepEqual(chooseTriggerHitPoint(trig, icon, vp, 'icon'), {
      point: { x: 416, y: 126 },
      hitInnerIcon: true,
    });
    assert.deepEqual(chooseTriggerHitPoint(trig, icon, vp, 'center'), {
      point: { x: 412, y: 122 },
      hitInnerIcon: false,
    });
    assert.deepEqual(chooseTriggerHitPoint(trig, icon, vp, 'edge'), {
      point: { x: 394, y: 104 },
      hitInnerIcon: false,
    });
    // Zero-size or off-screen icon falls back to clipped trigger center.
    assert.deepEqual(chooseTriggerHitPoint(trig, rect(0, 0, 0, 0), vp, 'icon'), {
      point: { x: 412, y: 122 },
      hitInnerIcon: false,
    });
    // Partially clipped trigger stays strictly inside [1, width-1] x [1, height-1].
    const clipped = chooseTriggerHitPoint(rect(430, 10, 40, 20), null, vp, 'center');
    assert.deepEqual(clipped, { point: { x: 436, y: 20 }, hitInnerIcon: false });
    // Completely off-screen trigger returns null.
    assert.equal(chooseTriggerHitPoint(rect(500, 10, 40, 40), null, vp, 'icon'), null);
  });

  it('diffs only newly added inert, pointer-events, scroll-lock, scrim, and overlay residue', () => {
    const base = cleanResidue({
      inertIds: ['div#pre-inert'],
      pointerNoneIds: ['div.ghost'],
      htmlOverflow: 'hidden',
      htmlOverflowY: 'hidden',
    });
    assert.deepEqual(diffResidue(base, base), []);

    const dirty = cleanResidue({
      inertIds: ['div#pre-inert', 'div#pre-inert', 'main#shell'],
      pointerNoneIds: ['div.ghost', 'trigger:button#more'],
      htmlPointerEvents: 'none',
      bodyPointerEvents: 'none',
      htmlOverflow: 'hidden',
      htmlOverflowY: 'hidden',
      bodyOverflow: 'hidden',
      bodyOverflowY: 'clip',
      htmlScrollLockAttrs: ['data-scroll-lock=1'],
      bodyScrollLockAttrs: ['data-modal-open=true'],
      visibleScrims: ['div.imp-sheet-scrim'],
      openOverlays: ['imp-menu#m'],
    });
    const issues = diffResidue(base, dirty);
    assert.equal(issues.length, 9, issues.join('\n'));
    assert.ok(issues.some((s) => s.includes('div#pre-inert, main#shell')));
    assert.ok(issues.some((s) => s.includes('trigger:button#more')));
    assert.ok(issues.some((s) => s.includes('html pointer-events: none')));
    assert.ok(issues.some((s) => s.includes('body pointer-events: none')));
    assert.ok(issues.some((s) => s.includes('body scroll-lock (overflow=hidden, y=clip)')));
    assert.ok(!issues.some((s) => s.includes('html scroll-lock (overflow=')));
    assert.ok(issues.some((s) => s.includes('data-scroll-lock=1')));
    assert.ok(issues.some((s) => s.includes('data-modal-open=true')));
    assert.ok(issues.some((s) => s.includes('div.imp-sheet-scrim')));
    assert.ok(issues.some((s) => s.includes('imp-menu#m')));
  });

  it('validates aria-expanded strictly once tracked and ignores absent untracked values', () => {
    assert.equal(checkAriaExpanded(null, 'true', false), null);
    assert.equal(checkAriaExpanded('true', 'true', true), null);
    assert.equal(checkAriaExpanded('false', 'false', true), null);
    assert.match(checkAriaExpanded(null, 'true', true) ?? '', /got null/);
    assert.match(checkAriaExpanded('false', 'true', false) ?? '', /got "false"/);
    assert.match(checkAriaExpanded('true', 'false', true) ?? '', /got "true"/);
  });

  it('dispatches trusted CDP mouse, touch, swipe, and keyboard event sequences', async () => {
    const rec = recordingCdp();
    await dispatchPointerTap(rec.cdp, { x: 12.34, y: 56.78 }, 'mouse');
    assert.deepEqual(
      rec.calls.map((c) => [c.method, c.params?.['type']]),
      [
        ['Input.dispatchMouseEvent', 'mouseMoved'],
        ['Input.dispatchMouseEvent', 'mousePressed'],
        ['Input.dispatchMouseEvent', 'mouseReleased'],
      ],
    );
    assert.equal(rec.calls[1]?.params?.['x'], 12.3);
    assert.equal(rec.calls[1]?.params?.['y'], 56.8);

    rec.calls.length = 0;
    await dispatchPointerTap(rec.cdp, { x: 20, y: 30 }, 'touch');
    assert.deepEqual(
      rec.calls.map((c) => [c.method, c.params?.['type']]),
      [
        ['Input.dispatchTouchEvent', 'touchStart'],
        ['Input.dispatchTouchEvent', 'touchEnd'],
      ],
    );

    rec.calls.length = 0;
    await dispatchTouchSwipe(rec.cdp, { x: 100, y: 200 }, { x: 100, y: 500 }, { steps: 3, stepDelayMs: 0 });
    assert.deepEqual(
      rec.calls.map((c) => c.params?.['type']),
      ['touchStart', 'touchMove', 'touchMove', 'touchMove', 'touchEnd'],
    );
    const lastMove = rec.calls[3]?.params?.['touchPoints'] as Array<{ y: number }>;
    assert.equal(lastMove[0]?.y, 500);

    rec.calls.length = 0;
    await dispatchKey(rec.cdp, 'Enter');
    await dispatchKey(rec.cdp, 'Space');
    await dispatchKey(rec.cdp, 'Escape');
    await dispatchKey(rec.cdp, 'Tab');
    assert.equal(rec.calls[0]?.params?.['text'], '\r');
    assert.equal(rec.calls[2]?.params?.['text'], ' ');
    assert.equal(rec.calls[4]?.params?.['text'], undefined);
    assert.equal(rec.calls[6]?.params?.['windowsVirtualKeyCode'], 9);
  });

  it('formats concise PASS and FAIL diagnostic lines', () => {
    const okLine = formatRoundtripReport({
      label: 'menu@d1440',
      ok: true,
      hitInnerIcon: true,
      steps: { open: 'passed', retap: 'passed', escape: 'passed' },
      violations: [],
    });
    assert.equal(okLine, 'PASS menu@d1440 (icon=true) [open=passed retap=passed escape=passed]');

    const failLine = formatRoundtripReport({
      label: 'menu@m443',
      ok: false,
      hitInnerIcon: true,
      steps: { open: 'passed', retap: 'failed' },
      violations: [{ code: 'retap_did_not_close', step: 'retap', message: 'overlay stayed open: imp-menu' }],
    });
    assert.match(failLine, /^FAIL menu@m443 \(icon=true\).*retap:retap_did_not_close: overlay stayed open: imp-menu$/);
  });
});
