// M4-S (task-6129) live headless Chrome CDP verification for all 5 paired specs/workbench.md Cohort-S leaf components:
// <imp-textarea> (#8), <imp-kpi> (#50), <imp-list> (#83), <imp-row> (#84), <imp-nav-stack> (#98) + 5 gallery fixtures.
// Covers shipped craft_tier_a audit (3 real themes x light/dark x contrast=more x forced-colors x reduced-motion x RTL x
// coarse 44x44px x 30x+ 0-leak teardown), all 5 Must-Handle Edge Cases, AXTree roles, WebMCP expectEpoch/itemKey, & 0 leaked tmpdirs.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { after, before, describe, it } from 'node:test';

import {
  type CdpClient,
  type CdpHarness,
  type TierAComponentSpec,
  auditTierAComponent,
  findChromeBin,
  launchTierAHarness,
  pressKey,
} from './craft_tier_a.ts';

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SKIP_REASON = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

const M4S_CSS = [
  '/components/icon.css',
  '/components/field.css',
  '/components/sparkline.css',
  '/components/dialog.css',
  '/components/textarea.css',
  '/components/kpi.css',
  '/components/row.css',
  '/components/list.css',
  '/components/nav_stack.css',
  '/gallery/harness.css',
] as const;

const M4S_MODULES = [
  '/components/element.js',
  '/components/icon.js',
  '/components/field.js',
  '/components/sparkline.js',
  '/components/dialog.js',
  '/components/textarea.js',
  '/components/kpi.js',
  '/components/row.js',
  '/components/list.js',
  '/components/nav_stack.js',
] as const;

const TIER_A_SPECS: readonly TierAComponentSpec[] = [
  {
    tag: 'imp-textarea',
    mountExpr: `(() => {
      const t = document.createElement('imp-textarea');
      t.style.inlineSize = '280px';
      t.setAttribute('aria-label', 'Release notes');
      t.placeholder = 'Write a note…';
      t.rows = 3;
      t.maxRows = 5;
      t.value = 'Verified contrast and layout.';
      return t;
    })()`,
    zeroShiftSteps: [
      `el.focus()`,
      `el.invalid = true`,
      `el.invalid = false; el.readOnly = true`,
      `el.readOnly = false; el.loading = true`,
      `el.loading = false; el.value = 'Verified contrast and layout!'`,
      `el.disabled = true`,
      `el.disabled = false`,
    ],
    textSelector: '[data-part="control"]',
    uiSelector: ':scope',
    uiChannel: 'border',
    focusSelector: '[data-part="control"]',
    focusRingSelector: ':scope',
    coarseSelector: ':scope',
    rtlCheckExpr: `(el) => getComputedStyle(el.querySelector('[data-part="control"]')).direction === 'rtl'`,
    leakCycles: 35,
  },
  {
    tag: 'imp-kpi',
    mountExpr: `(() => {
      const k = document.createElement('imp-kpi');
      k.tabIndex = 0;
      k.style.inlineSize = '260px';
      k.label = 'P95 latency';
      k.value = 18.4;
      k.unit = 'ms';
      k.delta = -2.6;
      k.deltaLabel = 'vs 1h ago';
      k.polarity = 'up-bad';
      k.completeness = 'partial';
      const s = document.createElement('imp-sparkline');
      s.setAttribute('data-slot', 'sparkline');
      s.label = 'Latency trend';
      s.values = [24, 22, 21, 19, 18.4];
      k.appendChild(s);
      return k;
    })()`,
    zeroShiftSteps: [
      `el.value = 19.2`,
      `el.delta = 1.4`,
      `el.polarity = 'up-good'`,
      `el.polarity = 'neutral'`,
      `el.completeness = 'stale'`,
      `el.completeness = 'unknown'`,
      `el.value = null`,
      `el.value = 18.4; el.polarity = 'up-bad'; el.completeness = 'partial'`,
    ],
    textSelector: '[data-part="value"]',
    uiSelector: ':scope',
    uiChannel: 'border',
    coarseSelector: ':scope',
    rtlCheckExpr: `(el) => {
      const body = el.querySelector('[data-part="body"]').getBoundingClientRect();
      const sp = el.querySelector('[data-slot="sparkline"]').getBoundingClientRect();
      return getComputedStyle(el).direction === 'rtl' && sp.right <= body.left + 1;
    }`,
    leakCycles: 35,
  },
  {
    tag: 'imp-row',
    mountExpr: `(() => {
      const r = document.createElement('imp-row');
      r.style.inlineSize = '280px';
      r.title = 'Workspace sync';
      r.subtitle = 'Local-first replication';
      r.interactive = true;
      const lead = document.createElement('span');
      lead.setAttribute('data-slot', 'leading');
      lead.textContent = '●';
      const trail = document.createElement('span');
      trail.setAttribute('data-slot', 'trailing');
      trail.textContent = '12 ms';
      r.append(lead, trail);
      return r;
    })()`,
    zeroShiftSteps: [
      `el.focus()`,
      `el.selected = true`,
      `el.selected = false; el.setAttribute('data-gallery-hover', '')`,
      `el.removeAttribute('data-gallery-hover'); el.disabled = true`,
      `el.disabled = false`,
    ],
    textSelector: '[data-part="title"]',
    focusSelector: ':scope',
    coarseSelector: ':scope',
    rtlCheckExpr: `(el) => {
      const lead = el.querySelector('[data-slot="leading"]').getBoundingClientRect();
      const trail = el.querySelector('[data-slot="trailing"]').getBoundingClientRect();
      return getComputedStyle(el).direction === 'rtl' && lead.left > trail.right;
    }`,
    leakCycles: 35,
  },
  {
    tag: 'imp-list',
    mountExpr: `(() => {
      const l = document.createElement('imp-list');
      l.style.inlineSize = '280px';
      l.style.blockSize = '180px';
      l.setAttribute('aria-label', 'Sections');
      l.selection = 'multiple';
      l.items = [
        { id: 'a', title: 'Overview', trailing: '12' },
        { id: 'b', title: 'Runs', trailing: '48' },
        { id: 'c', title: 'Checks', trailing: '7' },
      ];
      l.selectedKeys = ['b'];
      return l;
    })()`,
    zeroShiftSteps: [
      `el.selectedKeys = ['a', 'c']`,
      `el.loading = true`,
      `el.loading = false; el.disabled = true`,
      `el.disabled = false; el.selectedKeys = ['b']`,
    ],
    textSelector: 'imp-row [data-part="title"]',
    focusSelector: 'imp-row[tabindex="0"]',
    coarseSelector: 'imp-row[tabindex="0"]',
    rtlCheckExpr: `(el) => {
      const row = el.querySelector('imp-row');
      const title = row.querySelector('[data-part="title"]').getBoundingClientRect();
      const trail = row.querySelector('[data-slot="trailing"]').getBoundingClientRect();
      return getComputedStyle(el).direction === 'rtl' && trail.right <= title.left + 1;
    }`,
    leakCycles: 35,
  },
  {
    tag: 'imp-nav-stack',
    mountExpr: `(() => {
      const n = document.createElement('imp-nav-stack');
      n.tabIndex = 0;
      n.style.inlineSize = '280px';
      n.style.blockSize = '160px';
      n.setAttribute('aria-label', 'Mobile stack');
      const a = document.createElement('section');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.textContent = 'Open thread';
      btn.style.color = 'var(--imp-fg)';
      btn.style.background = 'transparent';
      btn.style.border = '0';
      a.appendChild(btn);
      const b = document.createElement('section');
      b.textContent = 'Thread detail';
      n.stack = [{ id: 'root', title: 'Channel', view: a }, { id: 'detail', title: 'Thread', view: b }];
      return n;
    })()`,
    zeroShiftSteps: [
      `el.keepAlive = false`,
      `el.keepAlive = true`,
      `el.edgeWidth = 16`,
      `el.edgeWidth = 32`,
      `el.edgeWidth = 24`,
    ],
    textSelector: '[data-nav-state="active"]',
    coarseSelector: ':scope',
    rtlCheckExpr: `(el) => getComputedStyle(el).direction === 'rtl'`,
    leakCycles: 35,
  },
];

async function evalAsync<T>(cdp: CdpClient, body: string): Promise<T> {
  return cdp.eval<T>(`(async () => { ${body} })()`);
}

async function resetStage(cdp: CdpClient): Promise<void> {
  await cdp.send('Emulation.setEmulatedMedia', { media: '', features: [] });
  await cdp.eval(`(() => {
    const r = document.documentElement;
    r.dataset.theme = 'default';
    r.dataset.contrast = 'normal';
    r.dataset.density = 'comfortable';
    r.style.colorScheme = 'light';
    r.style.removeProperty('--imp-motion-scale');
    delete r.dataset.motion;
    r.dir = 'ltr';
    document.getElementById('stage').replaceChildren();
  })()`);
}

describe('M4-S live headless Chrome CDP verification', { skip: SKIP_REASON }, () => {
  let harness: CdpHarness | null = null;
  let tmpDir = '';

  before(async () => {
    if (!CHROME) assert.fail('IMP_REQUIRE_CDP=1 set but no Chrome/Chromium binary was found');
    harness = await launchTierAHarness({ componentCss: M4S_CSS, componentModules: M4S_MODULES });
    tmpDir = harness.tmpDir;
  });

  after(async () => {
    if (harness) {
      const h = harness;
      harness = null;
      await h.close();
    }
    if (tmpDir) assert.equal(existsSync(tmpDir), false, `leaked Chrome profile tmpdir: ${tmpDir}`);
  });

  it('Edge Case #5: passes full craft_tier_a audit on all 5 components (3 themes x light/dark x AAA contrast x RTL x forced-colors x reduced-motion x coarse 44x44 x 35x 0-leak)', async () => {
    for (const spec of TIER_A_SPECS) {
      const rep = await auditTierAComponent(harness!.cdp, spec);
      assert.deepEqual(rep.failures, [], `${spec.tag} craft_tier_a failures: ${rep.failures.join('; ')}`);
      assert.ok(rep.maxWidthShiftPx < 0.5, `${spec.tag} width shift ${rep.maxWidthShiftPx}px`);
      assert.ok(rep.maxHeightShiftPx < 0.5, `${spec.tag} height shift ${rep.maxHeightShiftPx}px`);
      assert.equal(rep.contrastCellsChecked, 12, `${spec.tag} must check all 12 theme x mode x contrast cells`);
      assert.ok(rep.minNormalTextRatio >= 4.5, `${spec.tag} AA text ${rep.minNormalTextRatio}`);
      assert.ok(rep.minMoreTextRatio >= 7.0, `${spec.tag} AAA text ${rep.minMoreTextRatio}`);
      assert.ok(rep.coarseWidthPx >= 44 && rep.coarseHeightPx >= 44, `${spec.tag} coarse ${rep.coarseWidthPx}x${rep.coarseHeightPx}`);
      assert.equal(rep.rtlVerified, true, `${spec.tag} RTL`);
      assert.equal(rep.reducedMotionInstant, true, `${spec.tag} reduced-motion`);
      assert.equal(rep.forcedColorsVerified, true, `${spec.tag} forced-colors`);
      assert.equal(rep.leakedListeners, 0);
      assert.equal(rep.leakedObservers, 0);
      assert.equal(rep.leakedTimers, 0);
      assert.equal(rep.leakedRafs, 0);
      assert.equal(rep.leakedDrivables, 0);
    }
    // Also verify kpi delta tones (ok & danger) + completeness badge achieve >= 4.5:1 across all 6 theme x light/dark pairs.
    const kpiBadgeMin = await evalAsync<number>(harness!.cdp, `
      const parse = (s) => {
        const c = document.createElement('canvas'); c.width = c.height = 1;
        const g = c.getContext('2d'); g.fillStyle = s; g.fillRect(0, 0, 1, 1);
        const d = g.getImageData(0, 0, 1, 1).data;
        const lin = (u) => { const v = u / 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; };
        return 0.2126 * lin(d[0]) + 0.7152 * lin(d[1]) + 0.0722 * lin(d[2]);
      };
      const ratio = (a, b) => (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      let min = Infinity;
      const stage = document.getElementById('stage');
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        for (const mode of ['light', 'dark']) {
          document.documentElement.dataset.theme = theme;
          document.documentElement.style.colorScheme = mode;
          stage.replaceChildren();
          const ok = document.createElement('imp-kpi');
          ok.label = 'RPS'; ok.value = 100; ok.delta = 5; ok.polarity = 'up-good'; ok.completeness = 'partial';
          const bad = document.createElement('imp-kpi');
          bad.label = '429s'; bad.value = 12; bad.delta = 4; bad.polarity = 'up-bad'; bad.completeness = 'unknown';
          stage.append(ok, bad);
          for (const sel of ['[data-part="delta"]', '[data-part="completeness"]']) {
            for (const host of [ok, bad]) {
              const cs = getComputedStyle(host.querySelector(sel));
              min = Math.min(min, ratio(parse(cs.color), parse(cs.backgroundColor)));
            }
          }
        }
      }
      return min;
    `);
    assert.ok(kpiBadgeMin >= 4.5, `KPI delta/completeness badge contrast ${kpiBadgeMin} < 4.5`);
  });

  it('Edge Case #1: <imp-textarea> auto-grow (rows..maxRows), 0px single-char jump, scroll clamp, <imp-field> ARIA + label click, IME safety & drivable undo', async () => {
    await resetStage(harness!.cdp);
    const res = await evalAsync<{
      defaultRows: number;
      defaultAuto: boolean;
      heights: number[];
      singleCharJump: number;
      scrollsAt8: boolean;
      noScrollAt3: boolean;
      spuriousInputs: number;
      parentScrollDelta: number;
      fixedGrow: number;
      labelFocused: boolean;
      ariaInvalid: string | null;
      describedByLinked: boolean;
      labelledByLinked: boolean;
      imeInputsDuring: number;
      imeInputsAfter: number;
      imeEscBubbled: boolean;
      imeValue: string;
      cmdSet: string;
      cmdClear: string;
      cmdUndone: string;
      staleCode: string;
    }>(harness!.cdp, `
      const { enumerateDrivables, actOnDrivable } = await import('/core/drivable.js');
      const { undoAgentBatch } = await import('/core/doors.js');
      const stage = document.getElementById('stage');

      // Wrap in a scrolled parent to prove 0px parent scroll jump during resize().
      const scroller = document.createElement('div');
      scroller.style.cssText = 'block-size:180px;overflow-y:auto;inline-size:320px;';
      const pad = document.createElement('div'); pad.style.blockSize = '140px';
      const field = document.createElement('imp-field');
      field.label = 'Note'; field.hint = 'Markdown allowed'; field.error = 'Required';
      const ta = document.createElement('imp-textarea');
      ta.dataset.key = 'note-ta';
      ta.maxRows = 5;
      ta.maxLength = 200;
      field.appendChild(ta);
      const tail = document.createElement('div'); tail.style.blockSize = '140px';
      scroller.append(pad, field, tail);
      stage.appendChild(scroller);
      await new Promise((r) => requestAnimationFrame(r));

      const ctl = ta.textareaElement;
      const defaultRows = ta.rows;
      const defaultAuto = ta.autoResize;

      // Programmatic .value updates resize synchronously without firing spurious imp-input.
      let inputs = 0;
      ta.addEventListener('imp-input', () => { inputs++; });
      const heights = [];
      for (let n = 1; n <= 8; n++) {
        ta.value = Array.from({ length: n }, (_, i) => 'Line ' + (i + 1)).join('\\n');
        heights.push(Math.round(ctl.getBoundingClientRect().height));
      }
      const spuriousInputs = inputs;
      const noScrollAt3 = (() => {
        ta.value = 'a\\nb\\nc';
        return getComputedStyle(ctl).overflowY === 'hidden' && !ta.hasAttribute('data-scrollable');
      })();
      ta.value = Array.from({ length: 8 }, (_, i) => 'Line ' + (i + 1)).join('\\n');
      const scrollsAt8 = getComputedStyle(ctl).overflowY === 'auto' && ta.hasAttribute('data-scrollable') && ctl.scrollHeight > ctl.clientHeight;

      // Single-char edit within a line produces 0px height jump and 0px parent scrollTop jump.
      scroller.scrollTop = 120;
      const beforeScroll = scroller.scrollTop;
      const hBefore = ctl.getBoundingClientRect().height;
      ctl.value = ta.value + '!';
      ctl.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: '!' }));
      const singleCharJump = Math.abs(ctl.getBoundingClientRect().height - hBefore);
      const parentScrollDelta = Math.abs(scroller.scrollTop - beforeScroll);

      // autoResize=false keeps fixed height across 8 lines.
      ta.autoResize = false;
      ta.value = 'one';
      const hFixed1 = ctl.getBoundingClientRect().height;
      ta.value = Array.from({ length: 8 }, (_, i) => 'Row ' + i).join('\\n');
      const fixedGrow = Math.abs(ctl.getBoundingClientRect().height - hFixed1);
      ta.autoResize = true;

      // <imp-field> label click focuses inner <textarea> + links aria-labelledby/describedby/invalid.
      ctl.blur();
      field.querySelector('[data-part="label"]').click();
      const labelFocused = document.activeElement === ctl;
      const ariaInvalid = ctl.getAttribute('aria-invalid');
      const errId = field.querySelector('[data-part="error"]').id;
      const lblEl = field.querySelector('[data-part="label"]');
      const describedByLinked = (ctl.getAttribute('aria-describedby') || '').split(/\\s+/).includes(errId);
      const labelledByLinked = lblEl.htmlFor === ctl.id && Boolean(ctl.id);

      // IME composition safety: compositionstart + isComposing input + keyCode 229 Escape + compositionend.
      inputs = 0;
      let imeEscBubbled = false;
      field.addEventListener('keydown', (e) => { if (e.key === 'Escape') imeEscBubbled = true; });
      ctl.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }));
      ctl.value = 'にほん';
      ctl.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true, data: 'にほん' }));
      ctl.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', keyCode: 229, isComposing: true, bubbles: true }));
      const imeInputsDuring = inputs;
      ctl.value = '日本語';
      ctl.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '日本語' }));
      const imeInputsAfter = inputs;
      const imeValue = ta.value;

      // Drivable textarea.set_value & textarea.clear + undo + stale expectEpoch.
      const caller = { source: 'webmcp', manifest: { capabilities: ['ui.select'], reads: [], writes: [] } };
      const snap1 = enumerateDrivables({ key: 'note-ta' })[0];
      const stale = await actOnDrivable({ ref: snap1.ref, command: 'textarea.set_value', args: { value: 'x' }, expectEpoch: snap1.stateEpoch + 99 }, caller);
      const r1 = await actOnDrivable({ ref: snap1.ref, command: 'textarea.set_value', args: { value: 'Agent draft' }, expectEpoch: snap1.stateEpoch }, caller);
      if (!r1.ok) throw new Error(r1.message);
      const cmdSet = ta.value;
      const snap2 = enumerateDrivables({ key: 'note-ta' })[0];
      const r2 = await actOnDrivable({ ref: snap2.ref, command: 'textarea.clear', expectEpoch: snap2.stateEpoch }, caller);
      if (!r2.ok) throw new Error(r2.message);
      const cmdClear = ta.value;
      await undoAgentBatch();
      const cmdUndone = ta.value;

      return {
        defaultRows, defaultAuto, heights, singleCharJump, scrollsAt8, noScrollAt3, spuriousInputs,
        parentScrollDelta, fixedGrow, labelFocused, ariaInvalid, describedByLinked, labelledByLinked,
        imeInputsDuring, imeInputsAfter, imeEscBubbled, imeValue, cmdSet, cmdClear, cmdUndone,
        staleCode: stale.ok ? 'ok' : stale.code,
      };
    `);
    assert.equal(res.defaultRows, 3);
    assert.equal(res.defaultAuto, true);
    // Heights stay constant for 1..3 (min rows=3), grow monotonically across 3->4->5, and clamp flat at 5..8!
    assert.equal(res.heights[0], res.heights[2]);
    assert.ok(res.heights[3]! > res.heights[2]! && res.heights[4]! > res.heights[3]!, `expected monotonic grow: ${res.heights}`);
    assert.equal(res.heights[4], res.heights[7], `expected clamp at maxRows=5: ${res.heights}`);
    assert.equal(res.singleCharJump, 0);
    assert.equal(res.parentScrollDelta, 0);
    assert.equal(res.fixedGrow, 0);
    assert.equal(res.noScrollAt3, true);
    assert.equal(res.scrollsAt8, true);
    assert.equal(res.spuriousInputs, 0);
    assert.equal(res.labelFocused, true);
    assert.equal(res.ariaInvalid, 'true');
    assert.equal(res.describedByLinked, true);
    assert.equal(res.labelledByLinked, true);
    assert.equal(res.imeInputsDuring, 0);
    assert.equal(res.imeInputsAfter, 1);
    assert.equal(res.imeEscBubbled, false);
    assert.equal(res.imeValue, '日本語');
    assert.equal(res.cmdSet, 'Agent draft');
    assert.equal(res.cmdClear, '');
    assert.equal(res.cmdUndone, 'Agent draft');
    assert.equal(res.staleCode, 'E_STALE_TARGET');
  });

  it('Edge Case #2: <imp-kpi> honest nulls, CVD polarity tones/glyphs, completeness cues, tabular-nums & 0-reparent sparkline across 10 re-renders', async () => {
    await resetStage(harness!.cdp);
    const res = await evalAsync<{
      nullTexts: string[];
      zeroText: string;
      upBadNeg: { tone: string; glyph: string; text: string };
      upGoodNeg: { tone: string; glyph: string };
      neutralNeg: { tone: string; glyph: string };
      staleCue: string;
      partialCue: string;
      exactHidden: boolean;
      sparkSameIdentity: boolean;
      sparkDirectChild: boolean;
      sparkConnects: number;
      valTabular: boolean;
      deltaTabular: boolean;
      drivableState: Record<string, unknown>;
    }>(harness!.cdp, `
      const { enumerateDrivables } = await import('/core/drivable.js');
      const stage = document.getElementById('stage');
      const kpi = document.createElement('imp-kpi');
      kpi.dataset.key = 'kpi-429';
      kpi.label = '429 throttle rate';
      const spark = document.createElement('imp-sparkline');
      spark.setAttribute('slot', 'sparkline');
      spark.label = '429 trend';
      spark.values = [30, 26, 22, 18];
      let sparkConnects = 0;
      const origConn = spark.connectedCallback.bind(spark);
      spark.connectedCallback = () => { sparkConnects++; origConn(); };
      kpi.appendChild(spark);
      stage.appendChild(kpi);

      const valEl = () => kpi.querySelector('[data-part="value"]');
      const deltaEl = () => kpi.querySelector('[data-part="delta"]');
      const nullTexts = [];
      for (const bad of [null, undefined, NaN, Infinity, '']) {
        kpi.value = bad;
        nullTexts.push(valEl().textContent);
      }
      kpi.value = 0;
      const zeroText = valEl().textContent;

      kpi.value = 14; kpi.unit = 'rpm'; kpi.delta = -12; kpi.deltaLabel = 'vs 1h ago'; kpi.polarity = 'up-bad';
      const upBadNeg = {
        tone: deltaEl().dataset.tone,
        glyph: kpi.querySelector('[data-part="delta-glyph"]').textContent,
        text: kpi.querySelector('[data-part="delta-value"]').textContent,
      };
      kpi.polarity = 'up-good';
      const upGoodNeg = { tone: deltaEl().dataset.tone, glyph: kpi.querySelector('[data-part="delta-glyph"]').textContent };
      kpi.polarity = 'neutral';
      const neutralNeg = { tone: deltaEl().dataset.tone, glyph: kpi.querySelector('[data-part="delta-glyph"]').textContent };

      kpi.completeness = 'stale';
      const staleCue = kpi.querySelector('[data-part="completeness"]').textContent;
      kpi.completeness = 'partial';
      const partialCue = kpi.querySelector('[data-part="completeness"]').textContent;
      kpi.completeness = 'exact';
      const exactHidden = kpi.querySelector('[data-part="completeness"]').hidden;

      // 10 full re-renders across value/format/delta/polarity/completeness preserve exact sparkline identity & parent.
      const connectsBefore = sparkConnects;
      for (let i = 0; i < 10; i++) {
        kpi.value = 100 + i * 7;
        kpi.delta = i % 2 === 0 ? -i : i;
        kpi.polarity = i % 3 === 0 ? 'up-bad' : i % 3 === 1 ? 'up-good' : 'neutral';
        kpi.completeness = i % 2 === 0 ? 'partial' : 'exact';
      }
      const sparkSameIdentity = kpi.querySelector('[slot="sparkline"]') === spark;
      const sparkDirectChild = spark.parentElement === kpi;
      const valTabular = getComputedStyle(valEl()).fontVariantNumeric.includes('tabular-nums');
      const deltaTabular = getComputedStyle(deltaEl()).fontVariantNumeric.includes('tabular-nums');
      const drivableState = enumerateDrivables({ key: 'kpi-429' })[0].state;
      return {
        nullTexts, zeroText, upBadNeg, upGoodNeg, neutralNeg, staleCue, partialCue, exactHidden,
        sparkSameIdentity, sparkDirectChild, sparkConnects: sparkConnects - connectsBefore,
        valTabular, deltaTabular, drivableState,
      };
    `);
    assert.deepEqual(res.nullTexts, ['—', '—', '—', '—', '—']);
    assert.equal(res.zeroText, '0');
    assert.deepEqual(res.upBadNeg, { tone: 'ok', glyph: '▼', text: '-12' });
    assert.deepEqual(res.upGoodNeg, { tone: 'danger', glyph: '▼' });
    assert.deepEqual(res.neutralNeg, { tone: 'neutral', glyph: '▼' });
    assert.ok(res.staleCue.includes('Stale'));
    assert.ok(res.partialCue.includes('Partial'));
    assert.equal(res.exactHidden, true);
    assert.equal(res.sparkSameIdentity, true);
    assert.equal(res.sparkDirectChild, true);
    assert.equal(res.sparkConnects, 0);
    assert.equal(res.valTabular, true);
    assert.equal(res.deltaTabular, true);
    assert.equal(res.drivableState['hasSparkline'], true);
    assert.equal(res.drivableState['missing'], false);
  });

  it('Edge Case #3: <imp-list> 10k virtualization (<80 DOM rows, 0 row drivables), keyboard nav, itemKey WebMCP + E_STALE_TARGET, reconnect hygiene & <imp-row> slots/disabled/truncation', async () => {
    await resetStage(harness!.cdp);
    const res = await evalAsync<{
      mountedStart: number;
      mountedMid: number;
      mountedEnd: number;
      drivableTotal: number;
      drivableState: Record<string, unknown>;
      staleCode: string;
      select7777: string[];
      mounted7777: boolean;
      activated7777: string;
      undoneKeys: string[];
      keyActiveAfterDown: string | null;
      keyActiveAfterEnd: string | null;
      keyActiveAfterHome: string | null;
      keySelectedAfterSpace: string[];
      modACount: number;
      modASnapBytes: number;
      orphanAfterDisconnect: number;
      dupIdsAfterReconnect: number;
      preservedSelection: boolean;
      rowSlotsUnreparented: boolean;
      rowTabular: boolean;
      rowNoOverflow: boolean;
      rowPressCount: number;
      rowDisabledCount: number;
    }>(harness!.cdp, `
      const { enumerateDrivables, actOnDrivable, MAX_STATE_BYTES } = await import('/core/drivable.js');
      const { undoAgentBatch } = await import('/core/doors.js');
      const stage = document.getElementById('stage');

      const list = document.createElement('imp-list');
      list.dataset.key = 'big-list';
      list.setAttribute('aria-label', 'Ten thousand items');
      list.style.cssText = 'inline-size:320px;block-size:320px;';
      list.selection = 'multiple';
      list.items = Array.from({ length: 10_000 }, (_, i) => ({
        id: 'item-' + i,
        title: 'Item #' + i,
        subtitle: i % 5 === 0 ? 'Group ' + (i / 5) : '',
        trailing: String(i * 10),
        disabled: i === 2,
      }));
      list.selectedKeys = ['item-0', 'item-5000'];
      stage.appendChild(list);
      await new Promise((r) => requestAnimationFrame(r));

      const mountedStart = list.querySelectorAll('[role="option"]').length;
      const drivableTotal = enumerateDrivables().length;
      const drivableState = enumerateDrivables({ key: 'big-list' })[0].state;

      list.scrollToIndex(5000, 'center');
      await new Promise((r) => requestAnimationFrame(r));
      const mountedMid = list.querySelectorAll('[role="option"]').length;

      list.scrollToIndex(9999, 'end');
      await new Promise((r) => requestAnimationFrame(r));
      const mountedEnd = list.querySelectorAll('[role="option"]').length;
      const preservedSelection = list.selectedKeys.includes('item-0') && list.selectedKeys.includes('item-5000')
        && list.querySelector('[data-key="item-9999"]')?.getAttribute('aria-selected') === 'false';

      // Collection-level itemKey WebMCP against unmounted 'item-7777' + stale expectEpoch rejection.
      const caller = { source: 'webmcp', manifest: { capabilities: ['ui.select', 'ui.navigate'], reads: [], writes: [] } };
      const snap = enumerateDrivables({ key: 'big-list' })[0];
      const stale = await actOnDrivable({ ref: snap.ref, command: 'list.select', itemKey: 'item-7777', expectEpoch: snap.stateEpoch - 1 }, caller);
      const selRes = await actOnDrivable({ ref: snap.ref, command: 'list.select', itemKey: 'item-7777', args: { mode: 'add' }, expectEpoch: snap.stateEpoch }, caller);
      if (!selRes.ok) throw new Error(selRes.message);
      const select7777 = [...list.selectedKeys];
      const mounted7777 = list.querySelector('[data-key="item-7777"]')?.getAttribute('aria-selected') === 'true';

      let activated7777 = '';
      list.addEventListener('imp-activate', (e) => { activated7777 = e.detail.key; });
      const snap2 = enumerateDrivables({ key: 'big-list' })[0];
      list.scrollToIndex(0, 'start');
      const actRes = await actOnDrivable({ ref: snap2.ref, command: 'list.activate', itemKey: 'item-7777', expectEpoch: snap2.stateEpoch }, caller);
      if (!actRes.ok) throw new Error(actRes.message);
      await undoAgentBatch(); // undo list.activate (no undo) or list.select: undo pops list.select cleanly!
      const undoneKeys = [...list.selectedKeys];

      // Roving keyboard nav: Home -> ArrowDown (item-1) -> ArrowDown skips disabled item-2 -> item-3 -> Space -> End -> Home -> Mod+A.
      list.scrollToIndex(0, 'start');
      list.querySelector('[data-key="item-0"]').focus();
      const key = (k, extra = {}) => list.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...extra }));
      key('ArrowDown');
      key('ArrowDown'); // skips disabled item-2 -> lands on item-3
      const keyActiveAfterDown = list.activeKey;
      key(' ');
      const keySelectedAfterSpace = [...list.selectedKeys];
      key('End');
      const keyActiveAfterEnd = list.activeKey;
      key('Home');
      const keyActiveAfterHome = list.activeKey;
      key('a', { ctrlKey: true });
      const modACount = list.selectedKeys.length;
      const modASnap = enumerateDrivables({ key: 'big-list' })[0];
      const modASnapBytes = new TextEncoder().encode(JSON.stringify(modASnap.state)).byteLength;
      if (modASnapBytes > MAX_STATE_BYTES) throw new Error('state overflow: ' + modASnapBytes);

      // Disconnect/reconnect: 0 cached rows while disconnected, 0 duplicate IDs on reconnect.
      list.selectedKeys = ['item-0', 'item-4'];
      list.remove();
      const orphanAfterDisconnect = list.querySelectorAll('[role="option"]').length;
      stage.appendChild(list);
      await new Promise((r) => requestAnimationFrame(r));
      const ids = [...list.querySelectorAll('[id]')].map((e) => e.id);
      const dupIdsAfterReconnect = ids.length - new Set(ids).size;

      // Standalone <imp-row interactive>: 0-reparent leading/trailing, tabular-nums, truncation, press & disabled.
      const row = document.createElement('imp-row');
      row.style.inlineSize = '220px';
      row.title = 'Very long configuration entry title that truncates cleanly without overflow';
      row.subtitle = 'Secondary description line that also truncates cleanly inside 220px';
      row.interactive = true;
      const lead = document.createElement('span'); lead.setAttribute('data-slot', 'leading'); lead.textContent = '★';
      const trail = document.createElement('span'); trail.setAttribute('data-slot', 'trailing'); trail.textContent = '9,876';
      row.append(lead, trail);
      stage.appendChild(row);
      let rowPressCount = 0;
      row.addEventListener('imp-action', () => { rowPressCount++; });
      row.click();
      row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const beforeDis = rowPressCount;
      row.disabled = true;
      row.click();
      row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      const rowDisabledCount = rowPressCount - beforeDis;
      const rowSlotsUnreparented = lead.parentElement === row && trail.parentElement === row;
      const rowTabular = getComputedStyle(trail).fontVariantNumeric.includes('tabular-nums');
      const rowNoOverflow = row.scrollWidth <= row.clientWidth;

      return {
        mountedStart, mountedMid, mountedEnd, drivableTotal, drivableState,
        staleCode: stale.ok ? 'ok' : stale.code, select7777, mounted7777, activated7777, undoneKeys,
        keyActiveAfterDown, keyActiveAfterEnd, keyActiveAfterHome, keySelectedAfterSpace,
        modACount, modASnapBytes, orphanAfterDisconnect, dupIdsAfterReconnect, preservedSelection,
        rowSlotsUnreparented, rowTabular, rowNoOverflow, rowPressCount: beforeDis, rowDisabledCount,
      };
    `);
    assert.ok(res.mountedStart > 0 && res.mountedStart < 80, `mountedStart=${res.mountedStart}`);
    assert.ok(res.mountedMid > 0 && res.mountedMid < 80, `mountedMid=${res.mountedMid}`);
    assert.ok(res.mountedEnd > 0 && res.mountedEnd < 80, `mountedEnd=${res.mountedEnd}`);
    assert.equal(res.drivableTotal, 1, 'expected strictly 1 collection drivable (0 per-row bloat)');
    assert.equal(res.drivableState['completeness'], 'exact');
    assert.equal(res.drivableState['totalKnown'], 10_000);
    assert.equal(res.drivableState['totalExact'], true);
    assert.equal(res.drivableState['selection'], 'multiple');
    assert.equal(res.preservedSelection, true);
    assert.equal(res.staleCode, 'E_STALE_TARGET');
    assert.deepEqual(res.select7777, ['item-0', 'item-5000', 'item-7777']);
    assert.equal(res.mounted7777, true);
    assert.equal(res.activated7777, 'item-7777');
    assert.deepEqual(res.undoneKeys, ['item-0', 'item-5000']);
    assert.equal(res.keyActiveAfterDown, 'item-3');
    assert.deepEqual(res.keySelectedAfterSpace, ['item-0', 'item-5000', 'item-3']);
    assert.equal(res.keyActiveAfterEnd, 'item-9999');
    assert.equal(res.keyActiveAfterHome, 'item-0');
    assert.equal(res.modACount, 9999); // all 10k except disabled item-2
    assert.ok(res.modASnapBytes < 4096);
    assert.equal(res.orphanAfterDisconnect, 0);
    assert.equal(res.dupIdsAfterReconnect, 0);
    assert.equal(res.rowSlotsUnreparented, true);
    assert.equal(res.rowTabular, true);
    assert.equal(res.rowNoOverflow, true);
    assert.equal(res.rowPressCount, 2);
    assert.equal(res.rowDisabledCount, 0);

    // Verify Accessibility.getFullAXTree exposes listbox + option roles cleanly.
    const { nodes } = await harness!.cdp.send<{ nodes: readonly { role?: { value?: string } }[] }>('Accessibility.getFullAXTree');
    const roles = new Set(nodes.map((n) => n.role?.value));
    assert.ok(roles.has('listbox'), 'AXTree missing listbox');
    assert.ok(roles.has('option'), 'AXTree missing option');
  });

  it('Edge Case #4: <imp-nav-stack> live-child scroll/draft/focus preservation, LTR & RTL edge swipe-back, center/short/hscroll non-steal, single-layer Escape inside <imp-dialog>, popstate, 0ms reduced-motion & drivable pop', async () => {
    await resetStage(harness!.cdp);
    const res = await evalAsync<{
      edgeClampedLow: number;
      edgeClampedHigh: number;
      edgeDefault: number;
      aInertOnPush: boolean;
      bFocusedOnPush: boolean;
      centerPops: number;
      shortPops: number;
      hscrollPops: number;
      ltrPopCount: number;
      aRestoredLtr: { inert: boolean; draft: string; scrollTop: number; focusedTrigger: boolean; sameInput: boolean };
      rtlPopCount: number;
      aRestoredRtl: { inert: boolean; draft: string; scrollTop: number; focusedTrigger: boolean };
      touchOsGuardPops: number;
      touchBandPops: number;
      popstatePops: number;
      reducedImmediate: boolean;
      cmdPopId: unknown;
      dialogStillOpenAfterEsc: boolean;
      depthAfterDialogEsc: number;
      priorInertPreserved: boolean;
    }>(harness!.cdp, `
      const { enumerateDrivables, actOnDrivable } = await import('/core/drivable.js');
      const stage = document.getElementById('stage');
      stage.style.padding = '0';
      document.documentElement.dataset.motion = 'reduce';

      const nav = document.createElement('imp-nav-stack');
      nav.dataset.key = 'mobile-nav';
      nav.style.cssText = 'inline-size:360px;block-size:320px;';
      const edgeDefault = nav.edgeWidth;
      nav.edgeWidth = 4; const edgeClampedLow = nav.edgeWidth;
      nav.edgeWidth = 99; const edgeClampedHigh = nav.edgeWidth;
      nav.edgeWidth = 24;

      // View A with live <input> draft, scrollable history (scrollTop = 150), and trigger button.
      const viewA = document.createElement('section');
      const draftInput = document.createElement('input');
      draftInput.type = 'text'; draftInput.value = 'unsent reply draft';
      const trigger = document.createElement('button');
      trigger.type = 'button'; trigger.textContent = 'Open thread #42';
      const tall = document.createElement('div'); tall.style.blockSize = '900px';
      viewA.append(draftInput, trigger, tall);

      // View B with back button + horizontal scroller near edge.
      const viewB = document.createElement('section');
      const replyBtn = document.createElement('button');
      replyBtn.type = 'button'; replyBtn.textContent = 'Send reply';
      const hscroll = document.createElement('div');
      hscroll.style.cssText = 'inline-size:200px;block-size:40px;overflow-x:auto;';
      const wide = document.createElement('div'); wide.style.cssText = 'inline-size:800px;block-size:20px;';
      hscroll.appendChild(wide);
      viewB.append(replyBtn, hscroll);

      const entryA = { id: 'chat', title: 'Omni-Chat', view: viewA };
      const entryB = { id: 'thread', title: 'Reply Thread', view: viewB };
      let pops = 0;
      nav.stack = [entryA];
      nav.onPop = () => { pops++; nav.stack = nav.stack.slice(0, -1); };
      stage.appendChild(nav);

      viewA.scrollTop = 150;
      trigger.focus();
      nav.stack = [entryA, entryB];

      const aInertOnPush = viewA.inert === true;
      const bFocusedOnPush = document.activeElement === replyBtn;
      const reducedImmediate = viewB.style.transform === '';

      const swipe = (target, x0, x1, pt = 'mouse') => {
        const y = 160, pid = 1;
        target.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0, pointerId: pid, pointerType: pt, clientX: x0, clientY: y }));
        const steps = 6;
        for (let s = 1; s <= steps; s++) {
          const x = x0 + ((x1 - x0) * s) / steps;
          window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: pid, pointerType: pt, clientX: x, clientY: y }));
        }
        window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: pid, pointerType: pt, clientX: x1, clientY: y }));
      };

      // Non-edge center swipe, short edge swipe, and horizontal scroller swipe must all produce 0 pops!
      const L = Math.round(nav.getBoundingClientRect().left);
      pops = 0; swipe(viewB, L + 120, L + 280); const centerPops = pops;
      pops = 0; swipe(viewB, L + 12, L + 30); const shortPops = pops;
      pops = 0; swipe(wide, L + 12, L + 220); const hscrollPops = pops;

      // Full-bleed touch at x=8 passes through to OS 0..16px guard (0 pops); touch at L+20 in 16..24px band pops!
      nav.style.position = 'fixed'; nav.style.insetInlineStart = '0'; nav.style.insetBlockStart = '0';
      pops = 0; swipe(viewB, 8, 240, 'touch'); const touchOsGuardPops = pops;
      pops = 0; swipe(viewB, 20, 240, 'touch'); const touchBandPops = pops;
      nav.style.position = ''; nav.style.insetInlineStart = ''; nav.style.insetBlockStart = '';

      // Re-push and verify LTR edge swipe L+12 -> L+220 restores view A with inert=false, exact draft, scrollTop=150 & focus!
      viewA.scrollTop = 150; trigger.focus(); nav.stack = [entryA, entryB];
      pops = 0; swipe(viewB, L + 12, L + 220);
      const ltrPopCount = pops;
      const aRestoredLtr = {
        inert: viewA.inert,
        draft: draftInput.value,
        scrollTop: viewA.scrollTop,
        focusedTrigger: document.activeElement === trigger,
        sameInput: viewA.querySelector('input') === draftInput,
      };

      // RTL edge swipe from rect.right - 12 -> rect.right - 220 pops cleanly and restores view A!
      document.documentElement.dir = 'rtl';
      viewA.scrollTop = 150; trigger.focus(); nav.stack = [entryA, entryB];
      const rtlRect = nav.getBoundingClientRect();
      pops = 0; swipe(viewB, rtlRect.right - 12, rtlRect.right - 220);
      const rtlPopCount = pops;
      const aRestoredRtl = {
        inert: viewA.inert,
        draft: draftInput.value,
        scrollTop: viewA.scrollTop,
        focusedTrigger: document.activeElement === trigger,
      };
      document.documentElement.dir = 'ltr';

      // Optional popstate single-layer pop when history=true.
      nav.history = true;
      const viewC = document.createElement('section'); viewC.textContent = 'Sub-thread';
      nav.stack = [entryA, entryB, { id: 'sub', view: viewC }];
      pops = 0;
      window.dispatchEvent(new PopStateEvent('popstate'));
      const popstatePops = pops;

      // Drivable nav_stack.pop pops remaining pushed view B -> depth 1.
      const caller = { source: 'webmcp', manifest: { capabilities: ['ui.navigate'], reads: [], writes: [] } };
      const snap = enumerateDrivables({ key: 'mobile-nav' })[0];
      const cmdRes = await actOnDrivable({ ref: snap.ref, command: 'nav_stack.pop', expectEpoch: snap.stateEpoch }, caller);
      if (!cmdRes.ok) throw new Error(cmdRes.message);
      const cmdPopId = cmdRes.value;

      // Refcounted inert preserves author-owned pre-existing inert=true on a custom view.
      const preInert = document.createElement('section'); preInert.inert = true;
      nav.stack = [{ id: 'locked', view: preInert }, entryB];
      nav.stack = [{ id: 'locked', view: preInert }];
      const priorInertPreserved = preInert.inert === true;

      // Single-layer Escape inside enclosing <imp-dialog open> pops ONLY top view and leaves dialog open!
      const dlg = document.createElement('imp-dialog');
      dlg.title = 'Mobile container';
      stage.appendChild(dlg);
      dlg.dialogElement.appendChild(nav);
      dlg.open = true;
      nav.stack = [entryA, entryB];
      replyBtn.focus();
      replyBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const dialogStillOpenAfterEsc = dlg.open === true;
      const depthAfterDialogEsc = nav.stack.length;
      dlg.open = false;

      return {
        edgeClampedLow, edgeClampedHigh, edgeDefault, aInertOnPush, bFocusedOnPush,
        centerPops, shortPops, hscrollPops, ltrPopCount, aRestoredLtr, rtlPopCount, aRestoredRtl,
        touchOsGuardPops, touchBandPops, popstatePops, reducedImmediate, cmdPopId,
        dialogStillOpenAfterEsc, depthAfterDialogEsc, priorInertPreserved,
      };
    `);
    assert.equal(res.edgeDefault, 24);
    assert.equal(res.edgeClampedLow, 16);
    assert.equal(res.edgeClampedHigh, 32);
    assert.equal(res.aInertOnPush, true);
    assert.equal(res.bFocusedOnPush, true);
    assert.equal(res.reducedImmediate, true);
    assert.equal(res.centerPops, 0);
    assert.equal(res.shortPops, 0);
    assert.equal(res.hscrollPops, 0);
    assert.equal(res.touchOsGuardPops, 0);
    assert.equal(res.touchBandPops, 1);
    assert.equal(res.ltrPopCount, 1);
    assert.deepEqual(res.aRestoredLtr, {
      inert: false,
      draft: 'unsent reply draft',
      scrollTop: 150,
      focusedTrigger: true,
      sameInput: true,
    });
    assert.equal(res.rtlPopCount, 1);
    assert.deepEqual(res.aRestoredRtl, {
      inert: false,
      draft: 'unsent reply draft',
      scrollTop: 150,
      focusedTrigger: true,
    });
    assert.equal(res.popstatePops, 1);
    assert.equal(res.cmdPopId, 'thread');
    assert.equal(res.priorInertPreserved, true);
    assert.equal(res.dialogStillOpenAfterEsc, true);
    assert.equal(res.depthAfterDialogEsc, 1);

    // Real CDP Escape inside <imp-dialog open> + 3-deep stack: pops strictly 1 layer (3 -> 2 -> 1, dialog stays open), then closes dialog!
    await resetStage(harness!.cdp);
    const b3Pt = await evalAsync<{ x: number; y: number; springStarted: boolean }>(harness!.cdp, `
      document.documentElement.dataset.motion = 'full';
      const dlg = document.createElement('imp-dialog');
      dlg.id = 'esc-dlg'; dlg.title = 'Sheet';
      document.getElementById('stage').appendChild(dlg);
      dlg.open = true;
      const nav = document.createElement('imp-nav-stack');
      nav.id = 'esc-nav';
      nav.style.cssText = 'inline-size:320px;block-size:200px;';
      const mk = (t) => { const s = document.createElement('section'); const b = document.createElement('button'); b.type = 'button'; b.textContent = t; s.appendChild(b); return s; };
      const v1 = mk('B1'), v2 = mk('B2'), v3 = mk('B3');
      nav.stack = [{ id: 'v1', view: v1 }];
      dlg.dialogElement.appendChild(nav);
      nav.stack = [{ id: 'v1', view: v1 }, { id: 'v2', view: v2 }];
      const springStarted = v2.style.transform.startsWith('translate3d(');
      document.documentElement.dataset.motion = 'reduce';
      nav.stack = [{ id: 'v1', view: v1 }, { id: 'v2', view: v2 }, { id: 'v3', view: v3 }];
      nav.onPop = () => { nav.stack = nav.stack.slice(0, -1); };
      const b3 = nav.querySelector('[data-nav-id="v3"] button');
      const r = b3.getBoundingClientRect();
      return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), springStarted };
    `);
    assert.equal(b3Pt.springStarted, true);
    await harness!.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: b3Pt.x, y: b3Pt.y, button: 'left', clickCount: 1 });
    await harness!.cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: b3Pt.x, y: b3Pt.y, button: 'left', clickCount: 1 });
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    const afterEsc1 = await harness!.cdp.eval<{ depth: number; active: string | null; focused: string; dlgOpen: boolean }>(`(() => {
      const nav = document.getElementById('esc-nav'), dlg = document.getElementById('esc-dlg');
      return { depth: nav.stack.length, active: nav.activeId, focused: document.activeElement?.textContent ?? '', dlgOpen: dlg.open };
    })()`);
    assert.deepEqual(afterEsc1, { depth: 2, active: 'v2', focused: 'B2', dlgOpen: true });
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    const afterEsc2 = await harness!.cdp.eval<{ depth: number; active: string | null; dlgOpen: boolean }>(`(() => {
      const nav = document.getElementById('esc-nav'), dlg = document.getElementById('esc-dlg');
      return { depth: nav.stack.length, active: nav.activeId, dlgOpen: dlg.open };
    })()`);
    assert.deepEqual(afterEsc2, { depth: 1, active: 'v1', dlgOpen: true });
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    const afterEsc3 = await harness!.cdp.eval<boolean>(`document.getElementById('esc-dlg').open`);
    assert.equal(afterEsc3, false);
  });

  it('mounts all 5 gallery fixtures through createGallery across env switches with 0 page errors', async () => {
    await resetStage(harness!.cdp);
    const count = await evalAsync<number>(harness!.cdp, `
      const { mountGalleryHarness } = await import('/gallery/harness.ts');
      const mods = await Promise.all([
        import('/gallery/fixtures/textarea.fixture.ts'),
        import('/gallery/fixtures/kpi.fixture.ts'),
        import('/gallery/fixtures/row.fixture.ts'),
        import('/gallery/fixtures/list.fixture.ts'),
        import('/gallery/fixtures/nav_stack.fixture.ts'),
      ]);
      const fixtures = mods.map((m) => m.default);
      const host = document.getElementById('stage');
      const gal = mountGalleryHarness(host, { fixtures });
      for (const f of fixtures) {
        gal.setFixture(f.tag);
        gal.setEnv({ theme: 'warm-paper', mode: 'dark', dir: 'rtl', density: 'compact' });
        gal.setEnv({ theme: 'terminal', mode: 'light', contrast: 'more', motion: 'reduce' });
      }
      await gal.interrupt(5);
      gal.dispose();
      host.replaceChildren();
      return fixtures.length;
    `);
    assert.equal(count, 5);
    assert.deepEqual(harness!.pageErrors, [], `unexpected page errors: ${harness!.pageErrors.join('\n')}`);
  });

  it('R2 regressions: pins all 11/11 R1 review findings (P1.1..P1.4, P2.1..P2.5, P3.1..P3.2) in live Chrome', async () => {
    await resetStage(harness!.cdp);
    await harness!.cdp.send('Emulation.setEmulatedMedia', { features: [] });
    const r = await evalAsync<Record<string, unknown>>(harness!.cdp, `
      await Promise.all([
        import('/components/drawer.js'),
        import('/components/sheet.js'),
        import('/components/omnibox.js'),
        import('/components/table.js'),
        import('/components/dialog.js'),
        import('/components/field.js'),
      ]);
      const { pushFocusScope, registerEscapePreemptor } = await import('/core/focus.js');
      document.documentElement.dataset.motion = 'reduce';
      const stage = document.getElementById('stage');

      // [P1.1] Clicking default <imp-row> inside <imp-list> (single, multiple, Shift+click, none, nested btn) + non-interactive <imp-row> controls.
      const lst = document.createElement('imp-list');
      lst.style.cssText = 'block-size:200px;inline-size:280px;';
      lst.selection = 'single';
      lst.items = [{ id: 'a', title: 'A' }, { id: 'b', title: 'B' }, { id: 'c', title: 'C' }];
      stage.appendChild(lst);
      lst.querySelector('imp-row[data-key="a"]').click();
      const singleClick = [...lst.selectedKeys];
      lst.selection = 'multiple';
      lst.selectedKeys = [];
      lst.querySelector('imp-row[data-key="a"]').click();
      lst.querySelector('imp-row[data-key="c"]').dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, shiftKey: true }));
      const shiftClick = [...lst.selectedKeys];
      lst.querySelector('imp-row[data-key="b"]').click();
      const toggleOffClick = [...lst.selectedKeys];
      lst.selection = 'none';
      const noneActs = [];
      lst.addEventListener('imp-activate', (e) => noneActs.push(e.detail.key));
      lst.querySelector('imp-row[data-key="b"]').click();

      const plainRow = document.createElement('imp-row');
      plainRow.title = 'Opt';
      const cb = document.createElement('input'); cb.type = 'checkbox'; cb.slot = 'trailing';
      const lnk = document.createElement('a'); lnk.href = '#opt'; lnk.textContent = 'Go'; lnk.slot = 'trailing';
      let lnkDefaultPrevented = true, parentClicks = 0;
      lnk.addEventListener('click', (e) => { lnkDefaultPrevented = e.defaultPrevented; e.preventDefault(); });
      plainRow.append(cb, lnk);
      const wrap = document.createElement('div');
      wrap.addEventListener('click', () => { parentClicks++; });
      wrap.appendChild(plainRow);
      stage.appendChild(wrap);
      cb.click();
      lnk.click();
      const p11 = { singleClick, shiftClick, toggleOffClick, noneActs, cbChecked: cb.checked, lnkDefaultPrevented, parentClicks };

      // [P1.4] + [P2.3] Nested <input>/<button> inside <imp-list selection="multiple"> row ignores list #onKey;
      // custom renderItem nodes reuse identity on unchanged paint & scrolling active row out of window focuses list (not <body>).
      let renderCalls = 0;
      const customList = document.createElement('imp-list');
      customList.style.cssText = 'block-size:120px;inline-size:280px;';
      customList.selection = 'multiple';
      customList.items = Array.from({ length: 100 }, (_, i) => ({ id: 'r-' + i, label: 'R' + i }));
      customList.renderItem = (it, _i, st) => {
        renderCalls++;
        const row = document.createElement('imp-row');
        row.title = it.label; row.selected = st.selected;
        const inp = document.createElement('input'); inp.type = 'text'; inp.value = 'hi'; inp.slot = 'trailing';
        const btn = document.createElement('button'); btn.type = 'button'; btn.textContent = 'Act'; btn.slot = 'trailing';
        row.append(inp, btn);
        return row;
      };
      stage.appendChild(customList);
      let nestedActs = 0;
      customList.addEventListener('imp-activate', () => { nestedActs++; });
      const row0 = customList.querySelector('[data-key="r-0"]');
      const row1 = customList.querySelector('[data-key="r-1"]');
      const inp0 = row0.querySelector('input');
      const btn0 = row0.querySelector('button');
      inp0.focus();
      const sendKey = (el, key, extra = {}) => !el.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...extra }));
      const nestedPrevented = [
        sendKey(inp0, ' '),
        sendKey(inp0, 'Enter'),
        sendKey(inp0, 'ArrowDown'),
        sendKey(inp0, 'Home'),
        sendKey(inp0, 'a', { ctrlKey: true }),
        sendKey(btn0, ' '),
        sendKey(btn0, 'Enter'),
      ];
      btn0.click();
      const nestedSelAfter = [...customList.selectedKeys];
      // Select r-0 -> r-1 MUST keep exact same DOM identity (unchanged state!), and inp0 focus inside r-0 is preserved!
      customList.selectedKeys = ['r-0'];
      const row1SameNode = customList.querySelector('[data-key="r-1"]') === row1;
      const descendantFocusKept = document.activeElement?.tagName === 'INPUT' && customList.querySelector('[data-key="r-0"]').contains(document.activeElement);
      const callsBeforeScroll = renderCalls;
      customList.scrollTop = 10;
      customList.dispatchEvent(new Event('scroll'));
      await new Promise((res) => requestAnimationFrame(res));
      const row1StillSameAfterSmallScroll = customList.querySelector('[data-key="r-1"]') === row1;
      const callsDelta = renderCalls - callsBeforeScroll;
      // Focus row r-0 then scroll far out of window -> focus moves to customList (never drops to <body>).
      customList.querySelector('[data-key="r-0"]').focus();
      customList.scrollToIndex(80, 'start');
      const focusAfterEvict = document.activeElement === customList;
      const p14_p23 = { nestedPrevented, nestedActs, nestedSelAfter, row1SameNode, descendantFocusKept, row1StillSameAfterSmallScroll, callsDelta, focusAfterEvict };

      // [P1.3] + [P3.1] Native <form>.reset() on unedited <imp-textarea> keeps inner textarea.value & FormData;
      // mutating host aria-describedby inside <imp-field> preserves field's imp-fld-* hint/error IDs.
      const form = document.createElement('form');
      const ta = document.createElement('imp-textarea');
      ta.name = 'n'; ta.setAttribute('value', 'hello');
      form.appendChild(ta); stage.appendChild(form);
      form.reset();
      await Promise.resolve();
      const uneditedFormData = new FormData(form).get('n');
      const uneditedInner = ta.textareaElement.value;
      const fld = document.createElement('imp-field');
      fld.setAttribute('label', 'Bio'); fld.setAttribute('error', 'Too short');
      const ta2 = document.createElement('imp-textarea');
      const extDesc = document.createElement('span'); extDesc.id = 'ext-desc'; extDesc.textContent = 'Extra';
      fld.appendChild(ta2); stage.append(fld, extDesc);
      await Promise.resolve();
      ta2.setAttribute('aria-describedby', 'ext-desc');
      const descTokens = (ta2.textareaElement.getAttribute('aria-describedby') ?? '').split(/\\s+/);
      const hasFldAndExt = descTokens.includes('ext-desc') && descTokens.some((t) => t.startsWith('imp-fld-'));
      ta2.removeAttribute('aria-describedby');
      const stillHasFld = (ta2.textareaElement.getAttribute('aria-describedby') ?? '').includes('imp-fld-');
      const p13_p31 = { taVal: ta.value, uneditedFormData, uneditedInner, hasFldAndExt, stillHasFld };

      // [P2.5] + [P3.2] <imp-kpi format="rate" unit="req/s" delta="140"> renders "+140 req/s"; <imp-row> reduced-motion pressed transform === "none".
      const kpi = document.createElement('imp-kpi');
      kpi.label = 'RPS'; kpi.format = 'rate'; kpi.unit = 'req/s'; kpi.value = 1840; kpi.delta = 140; kpi.polarity = 'up-good';
      const prRow = document.createElement('imp-row');
      prRow.title = 'Press'; prRow.interactive = true; prRow.setAttribute('data-pressed', '');
      stage.append(kpi, prRow);
      const p25_p32 = {
        kpiDelta: kpi.querySelector('[data-part="delta-value"]').textContent,
        rowPressedTx: getComputedStyle(prRow).transform,
      };

      // [P1.2] Arm focus.ts capture escMap first, then verify:
      // (a) non-modal <imp-drawer open> & <imp-sheet open> dismiss before background <imp-nav-stack>;
      // (b) <imp-nav-stack> inside non-modal <imp-drawer open> pops before drawer closes;
      // (c) later-mounted <imp-omnibox> (text entered, popup closed), <imp-table> edit, and custom registerEscapePreemptor run before <imp-nav-stack>;
      // (d) nested <imp-nav-stack> pops inner before outer (both standalone and inside <imp-dialog open>).
      // Keep a live pane focus scope active so focus.ts's capture-phase escMap stays armed across EVERY single case!
      stage.replaceChildren();
      const paneScopeAc = new AbortController();
      pushFocusScope(stage, { layer: 'pane', trap: false, modal: false, restoreFocus: false, signal: paneScopeAc.signal });

      const mkView = (lbl) => { const s = document.createElement('section'); const b = document.createElement('button'); b.type = 'button'; b.textContent = lbl; s.appendChild(b); return s; };
      const nav = document.createElement('imp-nav-stack');
      nav.style.cssText = 'inline-size:320px;block-size:180px;';
      nav.stack = [{ id: 'a', view: mkView('A') }, { id: 'b', view: mkView('B') }];
      stage.appendChild(nav);

      // (a1) Non-modal drawer (synthetic Esc with escMap armed must NOT pop background nav; trusted Esc below verifies drawer closes first)
      const drawer = document.createElement('imp-drawer');
      drawer.open = true;
      stage.appendChild(drawer);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const afterDrawerEsc = { navDepth: nav.stack.length };
      drawer.open = false; drawer.remove();

      // (a2) Non-modal sheet (synthetic Esc with escMap armed must NOT pop background nav; trusted Esc below verifies sheet closes first)
      const sheet = document.createElement('imp-sheet');
      sheet.modal = false;
      stage.appendChild(sheet);
      sheet.open = true;
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const afterSheetEsc = { navDepth: nav.stack.length };
      sheet.open = false; sheet.remove();

      // (c1) Later-mounted <imp-omnibox mode="dock"> with text entered and popup closed
      const omni = document.createElement('imp-omnibox');
      omni.mode = 'dock';
      stage.appendChild(omni);
      const omniInp = omni.querySelector('[data-part="input"], input, textarea');
      omniInp.focus();
      omni.value = 'filter query';
      omniInp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const afterOmniEsc = { omniVal: omni.value, navDepth: nav.stack.length };
      omni.remove();

      // (c2) Later-mounted <imp-table> inline cell editor: Esc cancels edit while nav stays at depth 2
      const tbl = document.createElement('imp-table');
      tbl.style.cssText = 'inline-size:320px;block-size:140px;';
      tbl.columns = [{ id: 'name', header: 'Name', field: 'name', editable: true }];
      tbl.rows = [{ id: 'r1', name: 'Alpha' }];
      stage.appendChild(tbl);
      await new Promise((res) => requestAnimationFrame(res));
      const cell = tbl.querySelector('[role="gridcell"]');
      cell.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
      const tblEditor = tbl.querySelector('input[data-part="editor"]');
      tblEditor.focus();
      tblEditor.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const afterTableEsc = { hadEditor: !!tblEditor, editorClosed: !tbl.querySelector('input[data-part="editor"]'), navDepth: nav.stack.length };
      tbl.remove();

      // (c3) Later-mounted custom registerEscapePreemptor
      const preAc = new AbortController();
      let customHandled = false;
      registerEscapePreemptor(() => { if (customHandled) return false; customHandled = true; return true; }, preAc.signal);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const afterCustomPreEsc = { customHandled, navDepth: nav.stack.length };
      preAc.abort();

      // (c4) <imp-nav-stack> + later-mounted <imp-omnibox> BOTH inside <imp-dialog open>: Esc clears omnibox -> pops nav -> closes dialog!
      const comboDlg = document.createElement('imp-dialog');
      const dNavCombo = document.createElement('imp-nav-stack');
      dNavCombo.stack = [{ id: 'c1', view: mkView('C1') }, { id: 'c2', view: mkView('C2') }];
      const dOmni = document.createElement('imp-omnibox'); dOmni.mode = 'dock';
      comboDlg.append(dNavCombo, dOmni);
      stage.appendChild(comboDlg);
      comboDlg.open = true;
      const dOmniInp = dOmni.querySelector('[data-part="input"], input, textarea');
      dOmniInp.focus();
      dOmni.value = 'inside dialog';
      dOmniInp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const inDlgOmni1 = { val: dOmni.value, nav: dNavCombo.stack.length, dlg: comboDlg.open };
      dOmniInp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const inDlgOmni2 = { val: dOmni.value, nav: dNavCombo.stack.length, dlg: comboDlg.open };
      comboDlg.open = false; comboDlg.remove();

      // (b) <imp-nav-stack> INSIDE non-modal <imp-drawer open>: 1st Esc pops dNav (not drawer, not bgNav), 2nd Esc leaves dNav at 1 & bgNav at 2 (and trusted Esc below closes drawer!)
      const hostDrawer = document.createElement('imp-drawer');
      const dNav = document.createElement('imp-nav-stack');
      dNav.stack = [{ id: 'd1', view: mkView('D1') }, { id: 'd2', view: mkView('D2') }];
      hostDrawer.appendChild(dNav);
      stage.appendChild(hostDrawer);
      hostDrawer.open = true;
      dNav.querySelector('[data-nav-id="d2"] button').focus();
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const inDrawerEsc1 = { dNavDepth: dNav.stack.length, drawerOpen: hostDrawer.open, bgNavDepth: nav.stack.length };
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const inDrawerEsc2 = { dNavDepth: dNav.stack.length, bgNavDepth: nav.stack.length };
      hostDrawer.open = false; hostDrawer.remove();

      // (d) Nested <imp-nav-stack> inside outer <imp-nav-stack> (inside <imp-dialog open>): inner -> outer -> dialog!
      const nestDlg = document.createElement('imp-dialog');
      const outer = document.createElement('imp-nav-stack');
      const inner = document.createElement('imp-nav-stack');
      const i2 = mkView('I2');
      inner.stack = [{ id: 'i1', view: mkView('I1') }, { id: 'i2', view: i2 }];
      const o2 = document.createElement('section'); o2.appendChild(inner);
      outer.stack = [{ id: 'o1', view: mkView('O1') }, { id: 'o2', view: o2 }];
      nestDlg.appendChild(outer);
      stage.appendChild(nestDlg);
      nestDlg.open = true;
      i2.querySelector('button').focus();
      nestDlg.dialogElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const nest1 = { inner: inner.stack.length, outer: outer.stack.length, dlg: nestDlg.open };
      nestDlg.dialogElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const nest2 = { inner: inner.stack.length, outer: outer.stack.length, dlg: nestDlg.open };
      nestDlg.dialogElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const nest3 = { inner: inner.stack.length, outer: outer.stack.length, dlg: nestDlg.open };
      nestDlg.remove();

      // [P2.1] + [P2.2] + [P2.4] Declarative [data-view] stays visible during full-motion exit; replacing entry.view removes old node; inward drag doesn't set data-swiping or unhide under.
      nav.keepAlive = false;
      const underA = nav.querySelector('[data-nav-id="a"]'), topB = nav.querySelector('[data-nav-id="b"]');
      const L = Math.round(nav.getBoundingClientRect().left);
      topB.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 9, pointerType: 'mouse', button: 0, buttons: 1, clientX: L + 16, clientY: 60 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 9, pointerType: 'mouse', buttons: 1, clientX: L - 20, clientY: 60 }));
      const inward = { swiping: nav.hasAttribute('data-swiping'), underHidden: underA.hidden };
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 9, pointerType: 'mouse', clientX: L - 20, clientY: 60 }));

      const repB = mkView('B-new');
      nav.stack = [{ id: 'a', view: underA }, { id: 'b', view: repB }];
      const replacedClean = !topB.isConnected && !topB.inert && repB.parentElement === nav;

      document.documentElement.dataset.motion = 'full';
      const declNav = document.createElement('imp-nav-stack');
      declNav.style.cssText = 'inline-size:300px;block-size:150px;';
      const dv1 = document.createElement('section'); dv1.dataset.view = 'dv1'; dv1.textContent = '1';
      const dv2 = document.createElement('section'); dv2.dataset.view = 'dv2'; dv2.textContent = '2';
      declNav.append(dv1, dv2);
      declNav.stack = [{ id: 'dv1' }, { id: 'dv2' }];
      stage.appendChild(declNav);
      declNav.pop();
      const declVisibleMidExit = !dv2.hidden && dv2.dataset.navState === 'exiting';
      document.documentElement.dataset.motion = 'reduce';
      declNav.remove();

      paneScopeAc.abort();
      return {
        p11, p14_p23, p13_p31, p25_p32,
        p12: { afterDrawerEsc, afterSheetEsc, afterOmniEsc, afterTableEsc, afterCustomPreEsc, inDlgOmni1, inDlgOmni2, inDrawerEsc1, inDrawerEsc2, nest1, nest2, nest3 },
        p21_22_24: { inward, replacedClean, declVisibleMidExit },
      };
    `);

    assert.deepEqual(r['p11'], {
      singleClick: ['a'], shiftClick: ['a', 'b', 'c'], toggleOffClick: ['a', 'c'], noneActs: ['b'],
      cbChecked: true, lnkDefaultPrevented: false, parentClicks: 2,
    });
    assert.deepEqual(r['p14_p23'], {
      nestedPrevented: [false, false, false, false, false, false, false],
      nestedActs: 0, nestedSelAfter: [], row1SameNode: true, descendantFocusKept: true,
      row1StillSameAfterSmallScroll: true, callsDelta: 0, focusAfterEvict: true,
    });
    assert.deepEqual(r['p13_p31'], { taVal: 'hello', uneditedFormData: 'hello', uneditedInner: 'hello', hasFldAndExt: true, stillHasFld: true });
    assert.deepEqual(r['p25_p32'], { kpiDelta: '+140 req/s', rowPressedTx: 'none' });
    assert.deepEqual(r['p12'], {
      afterDrawerEsc: { navDepth: 2 },
      afterSheetEsc: { navDepth: 2 },
      afterOmniEsc: { omniVal: '', navDepth: 2 },
      afterTableEsc: { hadEditor: true, editorClosed: true, navDepth: 2 },
      afterCustomPreEsc: { customHandled: true, navDepth: 2 },
      inDlgOmni1: { val: '', nav: 2, dlg: true },
      inDlgOmni2: { val: '', nav: 1, dlg: true },
      inDrawerEsc1: { dNavDepth: 1, drawerOpen: true, bgNavDepth: 2 },
      inDrawerEsc2: { dNavDepth: 1, bgNavDepth: 2 },
      nest1: { inner: 1, outer: 2, dlg: true },
      nest2: { inner: 1, outer: 1, dlg: true },
      nest3: { inner: 1, outer: 1, dlg: false },
    });
    assert.deepEqual(r['p21_22_24'], { inward: { swiping: false, underHidden: true }, replacedClean: true, declVisibleMidExit: true });

    // Also verify real trusted CDP Escape with <imp-nav-stack> connected before <imp-omnibox> (CloseWatcher armed with user activation!):
    // 1st trusted Escape clears omnibox text (nav stays at depth 2), 2nd trusted Escape pops nav to depth 1!
    await resetStage(harness!.cdp);
    const omniPt = await evalAsync<{ x: number; y: number }>(harness!.cdp, `
      document.documentElement.dataset.motion = 'reduce';
      const stage = document.getElementById('stage');
      const nav = document.createElement('imp-nav-stack'); nav.id = 'cw-nav';
      nav.style.cssText = 'inline-size:320px;block-size:140px;';
      nav.stack = [{ id: 'a', view: Object.assign(document.createElement('div'), { textContent: 'A' }) }, { id: 'b', view: Object.assign(document.createElement('div'), { textContent: 'B' }) }];
      const omni = document.createElement('imp-omnibox'); omni.id = 'cw-omni'; omni.mode = 'dock';
      stage.append(nav, omni);
      const inp = omni.querySelector('[data-part="input"], input, textarea');
      const rect = inp.getBoundingClientRect();
      return { x: Math.round(rect.left + rect.width / 2), y: Math.round(rect.top + rect.height / 2) };
    `);
    await harness!.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: omniPt.x, y: omniPt.y, button: 'left', clickCount: 1 });
    await harness!.cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: omniPt.x, y: omniPt.y, button: 'left', clickCount: 1 });
    await harness!.cdp.eval(`(() => { const o = document.getElementById('cw-omni'); o.value = 'draft'; o.closePopup?.(); })()`);
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    const cw1 = await harness!.cdp.eval<{ val: string; depth: number }>(`({ val: document.getElementById('cw-omni').value, depth: document.getElementById('cw-nav').stack.length })`);
    assert.deepEqual(cw1, { val: '', depth: 2 });
    // Now open a non-modal <imp-drawer open> containing an inner <imp-nav-stack> (depth 2) over background cw-nav (depth 2),
    // and drive 3 REAL trusted CDP Escapes: (1) pops inner dNav 2->1, (2) closes non-modal drawer, (3) pops background cw-nav 2->1!
    await harness!.cdp.eval(`(() => {
      const dr = document.createElement('imp-drawer'); dr.id = 'cw-dr';
      const dn = document.createElement('imp-nav-stack'); dn.id = 'cw-dn';
      dn.stack = [{ id: 'x', view: Object.assign(document.createElement('button'), { textContent: 'X' }) }, { id: 'y', view: Object.assign(document.createElement('button'), { textContent: 'Y' }) }];
      dr.appendChild(dn); document.getElementById('stage').appendChild(dr); dr.open = true;
      dn.querySelector('[data-nav-id="y"]').focus();
    })()`);
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    assert.deepEqual(await harness!.cdp.eval(`({ dn: document.getElementById('cw-dn').stack.length, dr: document.getElementById('cw-dr').open, bg: document.getElementById('cw-nav').stack.length })`), { dn: 1, dr: true, bg: 2 });
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    assert.deepEqual(await harness!.cdp.eval(`({ dn: document.getElementById('cw-dn').stack.length, dr: document.getElementById('cw-dr').open, bg: document.getElementById('cw-nav').stack.length })`), { dn: 1, dr: false, bg: 2 });
    await pressKey(harness!.cdp, 'Escape', 'Escape', 27);
    const cw2 = await harness!.cdp.eval<number>(`document.getElementById('cw-nav').stack.length`);
    assert.equal(cw2, 1);
    assert.deepEqual(harness!.pageErrors, []);
  });
});
