/**
 * Headless Chrome CDP suite for `clients/web/tests/interaction_roundtrip.ts`.
 *
 * Verifies real trusted mouse, coarse touch, swipe, and keyboard round-trips
 * across `1440x900`, `375x812`, and `443x862` for `@imp/components` primitives
 * (`<imp-menu>`, `<imp-popover>`, `<imp-sheet>`, `<imp-dialog>`, disclosures,
 * `<imp-filter-box>`, and split-detail `Escape`/`Back`), plus negative-oracle
 * fixtures proving the auditor catches bubbling double-toggle, stale
 * `aria-expanded`, lost focus, `click`-only `<imp-button>` triggers, and stuck
 * `inert` / `pointer-events: none` / scroll-lock / scrim residue.
 */

import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';

import type { CdpHarness } from './craft_tier_a.ts';
import { findChromeBin, launchTierAHarness } from './craft_tier_a.ts';
import type { PointerModality } from './interaction_roundtrip.ts';
import {
  auditDetailUnwindRoundtrip,
  auditDisclosureRoundtrip,
  auditFilterEscapeRoundtrip,
  auditOverlayRoundtrip,
  formatRoundtripReport,
} from './interaction_roundtrip.ts';

const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome not available (set IMP_REQUIRE_CDP=1 to fail)' : false;

const VIEWPORTS: ReadonlyArray<{
  readonly name: string;
  readonly width: number;
  readonly height: number;
  readonly mobile: boolean;
  readonly modality: PointerModality;
}> = [
  { name: 'd1440', width: 1440, height: 900, mobile: false, modality: 'mouse' },
  { name: 'm375', width: 375, height: 812, mobile: true, modality: 'touch' },
  { name: 'm443', width: 443, height: 862, mobile: true, modality: 'touch' },
];

describe('interaction_roundtrip CDP', { skip: SKIP, timeout: 120_000 }, () => {
  let harness: CdpHarness;

  async function setViewport(vp: (typeof VIEWPORTS)[number]): Promise<void> {
    await harness.cdp.send('Emulation.setDeviceMetricsOverride', {
      width: vp.width,
      height: vp.height,
      deviceScaleFactor: 1,
      mobile: vp.mobile,
    });
    await harness.cdp.send('Emulation.setTouchEmulationEnabled', {
      enabled: vp.mobile,
      ...(vp.mobile ? { maxTouchPoints: 5 } : {}),
    });
    await harness.cdp.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  }

  async function resetStage(setupJs: string): Promise<void> {
    await harness.cdp.eval(`(() => {
      for (const el of document.querySelectorAll('.imp-sheet-scrim, .imp-drawer-scrim, .rt-leak-scrim')) el.remove();
      document.documentElement.style.overflow = '';
      document.documentElement.style.pointerEvents = '';
      document.body.style.overflow = '';
      document.body.style.pointerEvents = '';
      document.body.removeAttribute('data-scroll-lock');
      const stage = document.getElementById('stage');
      stage.inert = false;
      stage.style.pointerEvents = '';
      stage.replaceChildren();
      ${setupJs}
    })()`);
    await harness.cdp.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  }

  before(async () => {
    assert.ok(CHROME, 'Headless Chrome required');
    harness = await launchTierAHarness({
      componentCss: [
        '/components/icon.css',
        '/components/button.css',
        '/components/input.css',
        '/components/chip.css',
        '/components/filter_box.css',
        '/components/menu.css',
        '/components/popover.css',
        '/components/sheet.css',
        '/components/dialog.css',
      ],
      componentModules: [
        '/components/icon.js',
        '/components/button.js',
        '/components/input.js',
        '/components/chip.js',
        '/components/filter_box.js',
        '/components/menu.js',
        '/components/popover.js',
        '/components/sheet.js',
        '/components/dialog.js',
      ],
    });
  });

  after(async () => {
    await harness?.close();
  });

  it('passes full <imp-menu> round-trip (inner icon, re-tap, outside, Tab, dismiss-then-open sibling, action, Enter/Space)', async () => {
    for (const vp of VIEWPORTS) {
      await setViewport(vp);
      await resetStage(`
        const mkBtn = (id, label) => {
          const b = document.createElement('button');
          b.type = 'button';
          b.id = id;
          b.setAttribute('aria-label', label);
          b.style.cssText = 'inline-size:44px;block-size:44px;display:inline-flex;align-items:center;justify-content:center;';
          const ic = document.createElement('imp-icon');
          ic.setAttribute('name', 'more-horizontal');
          b.appendChild(ic);
          return b;
        };
        const a = mkBtn('menu-a', 'Actions A');
        const b = mkBtn('menu-b', 'Actions B');
        const ma = document.createElement('imp-menu');
        ma.id = 'm-a';
        ma.items = [{ id: 'rename', label: 'Rename' }, { id: 'copy', label: 'Copy' }];
        const mb = document.createElement('imp-menu');
        mb.id = 'm-b';
        mb.items = [{ id: 'inspect', label: 'Inspect' }];
        const next = document.createElement('button');
        next.type = 'button';
        next.id = 'after-menu';
        next.textContent = 'Next';
        stage.append(a, b, ma, mb, next);
        ma.anchor = a;
        mb.anchor = b;
      `);
      const rep = await auditOverlayRoundtrip(harness.cdp, {
        label: `imp-menu@${vp.name}`,
        triggerSelector: '#menu-a',
        modality: vp.modality,
        retap: true,
        outsideTap: true,
        tabDismiss: true,
        actionSelector: '#m-a [data-item-id="rename"]',
        sibling: {
          selector: '#menu-b',
          mode: 'dismiss-then-open',
          isSiblingOpenExpr: `document.getElementById('m-b')?.open === true`,
        },
        requireAriaExpanded: true,
      });
      assert.equal(rep.ok, true, formatRoundtripReport(rep));
      assert.equal(rep.hitInnerIcon, true, `${vp.name}: expected inner <imp-icon> hit`);
      assert.equal(rep.steps['retap'], 'passed');
      assert.equal(rep.steps['reopen'], 'passed');
      assert.equal(rep.steps['outside'], 'passed');
      assert.equal(rep.steps['tab'], 'passed');
      assert.equal(rep.steps['sibling'], 'passed');
      assert.equal(rep.steps['action_select'], 'passed');
      assert.equal(rep.steps['escape'], 'passed');
      assert.equal(rep.steps['key_enter'], 'passed');
      assert.equal(rep.steps['key_space'], 'passed');
    }
  });

  it('passes full <imp-popover> round-trip including 1-tap sibling switch and manual <imp-button> trigger', async () => {
    for (const vp of VIEWPORTS) {
      await setViewport(vp);
      await resetStage(`
        const mkBtn = (id, label) => {
          const b = document.createElement('imp-button');
          b.id = id;
          b.setAttribute('icon-only', '');
          b.setAttribute('aria-label', label);
          b.setAttribute('aria-haspopup', 'true');
          b.setAttribute('aria-expanded', 'false');
          b.style.cssText = 'min-inline-size:44px;min-block-size:44px;';
          const ic = document.createElement('imp-icon');
          ic.setAttribute('name', 'filter');
          b.appendChild(ic);
          return b;
        };
        const a = mkBtn('pop-a', 'Filter A');
        const b = mkBtn('pop-b', 'Filter B');
        const pop = document.createElement('imp-popover');
        pop.id = 'shared-pop';
        pop.trigger = 'manual';
        pop.style.padding = '12px';
        const body = document.createElement('p');
        body.textContent = 'Popover content';
        pop.appendChild(body);
        let active = null;
        const sync = () => {
          a.setAttribute('aria-expanded', String(pop.open && active === a));
          b.setAttribute('aria-expanded', String(pop.open && active === b));
        };
        const toggleFor = (btn) => {
          if (pop.open && active === btn) { pop.hide(); return; }
          active = btn;
          body.textContent = 'For ' + btn.id;
          pop.show(btn);
          sync();
        };
        a.addEventListener('imp-action', () => toggleFor(a));
        b.addEventListener('imp-action', () => toggleFor(b));
        pop.addEventListener('imp-open-change', sync);
        stage.append(a, b, pop);
      `);
      const rep = await auditOverlayRoundtrip(harness.cdp, {
        label: `imp-popover@${vp.name}`,
        triggerSelector: '#pop-a',
        modality: vp.modality,
        retap: true,
        outsideTap: true,
        sibling: {
          selector: '#pop-b',
          mode: 'switch',
          isSiblingOpenExpr: `document.getElementById('shared-pop')?.open === true && document.getElementById('pop-b')?.getAttribute('aria-expanded') === 'true'`,
        },
        requireAriaExpanded: true,
      });
      assert.equal(rep.ok, true, formatRoundtripReport(rep));
      assert.equal(rep.hitInnerIcon, true, `${vp.name}: expected inner <imp-icon> hit`);
      assert.equal(rep.steps['sibling'], 'passed');
    }
  });

  it('passes <imp-sheet> (scrim, close button, touch swipe, Escape, Enter/Space) and <imp-dialog> round-trips', async () => {
    for (const vp of VIEWPORTS) {
      await setViewport(vp);
      await resetStage(`
        const sb = document.createElement('button');
        sb.type = 'button';
        sb.id = 'open-sheet';
        sb.setAttribute('aria-haspopup', 'dialog');
        sb.setAttribute('aria-expanded', 'false');
        sb.style.cssText = 'min-inline-size:44px;min-block-size:44px;';
        sb.textContent = 'Sheet';
        const sh = document.createElement('imp-sheet');
        sh.id = 'sh';
        sh.setAttribute('label', 'Options');
        const sp = document.createElement('div');
        sp.style.cssText = 'block-size:200px;padding:16px;';
        sp.textContent = 'Sheet body';
        sh.appendChild(sp);
        const syncSh = () => sb.setAttribute('aria-expanded', String(sh.open));
        sb.addEventListener('click', () => { if (sh.open) sh.close(); else sh.show(); syncSh(); });
        sh.addEventListener('imp-close', syncSh);
        sh.addEventListener('imp-open-change', syncSh);

        const db = document.createElement('button');
        db.type = 'button';
        db.id = 'open-dialog';
        db.setAttribute('aria-haspopup', 'dialog');
        db.style.cssText = 'min-inline-size:44px;min-block-size:44px;';
        const dic = document.createElement('imp-icon');
        dic.setAttribute('name', 'plus');
        db.appendChild(dic);
        db.setAttribute('aria-label', 'New item');
        const dlg = document.createElement('imp-dialog');
        dlg.id = 'dlg';
        dlg.setAttribute('label', 'New item');
        const dp = document.createElement('p');
        dp.textContent = 'Dialog content';
        dlg.appendChild(dp);
        db.addEventListener('click', () => { if (dlg.open) dlg.close(); else dlg.show(); });

        stage.append(sb, db, sh, dlg);
      `);

      const sheetRep = await auditOverlayRoundtrip(harness.cdp, {
        label: `imp-sheet@${vp.name}`,
        triggerSelector: '#open-sheet',
        modality: vp.modality,
        outsideTap: true,
        closeButtonSelector: '#sh .imp-sheet-close',
        ...(vp.mobile
          ? {
              swipeDismiss: {
                handleSelector: '#sh .imp-sheet-handle',
                direction: 'down' as const,
                distancePx: 360,
                steps: 8,
                stepDelayMs: 12,
              },
            }
          : {}),
        requireAriaExpanded: true,
      });
      assert.equal(sheetRep.ok, true, formatRoundtripReport(sheetRep));
      if (vp.mobile) assert.equal(sheetRep.steps['swipe'], 'passed');

      const dlgRep = await auditOverlayRoundtrip(harness.cdp, {
        label: `imp-dialog@${vp.name}`,
        triggerSelector: '#open-dialog',
        modality: vp.modality,
        outsideTap: true,
        closeButtonSelector: '#dlg .imp-dialog-close',
      });
      assert.equal(dlgRep.ok, true, formatRoundtripReport(dlgRep));
      assert.equal(dlgRep.hitInnerIcon, true);
    }
  });

  it('passes disclosure, <imp-filter-box> Escape/clear, and detail Escape/Back round-trips', async () => {
    for (const vp of VIEWPORTS) {
      await setViewport(vp);
      await resetStage(`
        const disc = document.createElement('button');
        disc.type = 'button';
        disc.id = 'disc-btn';
        disc.setAttribute('aria-expanded', 'false');
        disc.setAttribute('aria-controls', 'disc-panel');
        disc.style.cssText = 'min-inline-size:44px;min-block-size:44px;';
        const ic = document.createElement('imp-icon');
        ic.setAttribute('name', 'chevron-right');
        disc.append(ic, document.createTextNode('Details'));
        const panel = document.createElement('div');
        panel.id = 'disc-panel';
        panel.hidden = true;
        panel.textContent = 'Expanded';
        disc.addEventListener('click', () => {
          const next = disc.getAttribute('aria-expanded') !== 'true';
          disc.setAttribute('aria-expanded', String(next));
          panel.hidden = !next;
        });

        const det = document.createElement('details');
        const sum = document.createElement('summary');
        sum.id = 'sum-btn';
        sum.textContent = 'More';
        const sbody = document.createElement('p');
        sbody.textContent = 'Body';
        det.append(sum, sbody);

        const fb = document.createElement('imp-filter-box');
        fb.id = 'fb';
        fb.open = true;
        fb.style.inlineSize = '240px';

        const row = document.createElement('button');
        row.type = 'button';
        row.id = 'detail-row';
        row.textContent = 'Open item';
        const pane = document.createElement('section');
        pane.id = 'detail-pane';
        pane.hidden = true;
        const back = document.createElement('button');
        back.type = 'button';
        back.id = 'detail-back';
        back.textContent = 'Back';
        pane.appendChild(back);
        const closeDetail = (restore) => {
          pane.hidden = true;
          if (restore) row.focus({ preventScroll: true });
        };
        row.addEventListener('click', () => { pane.hidden = false; back.focus({ preventScroll: true }); });
        back.addEventListener('click', () => closeDetail(true));
        pane.addEventListener('keydown', (ev) => {
          if (ev.key === 'Escape') { ev.preventDefault(); closeDetail(true); }
        });

        stage.append(disc, panel, det, fb, row, pane);
      `);

      const dRep = await auditDisclosureRoundtrip(harness.cdp, {
        label: `disclosure@${vp.name}`,
        triggerSelector: '#disc-btn',
        modality: vp.modality,
      });
      assert.equal(dRep.ok, true, formatRoundtripReport(dRep));
      assert.equal(dRep.hitInnerIcon, true);

      const sRep = await auditDisclosureRoundtrip(harness.cdp, {
        label: `summary@${vp.name}`,
        triggerSelector: '#sum-btn',
        modality: vp.modality,
      });
      assert.equal(sRep.ok, true, formatRoundtripReport(sRep));

      const fRep = await auditFilterEscapeRoundtrip(harness.cdp, {
        label: `filter-box@${vp.name}`,
        modality: vp.modality,
        inputSelector: '#fb input',
        clearButtonSelector: '#fb [data-part="clear"]',
        readValueExpr: `document.getElementById('fb')?.value ?? ''`,
      });
      assert.equal(fRep.ok, true, formatRoundtripReport(fRep));

      const detRep = await auditDetailUnwindRoundtrip(harness.cdp, {
        label: `detail@${vp.name}`,
        modality: vp.modality,
        openSelector: '#detail-row',
        isOpenExpr: `!document.getElementById('detail-pane').hidden`,
        backSelector: '#detail-back',
        requireBackButton: true,
        focusRestoreSelector: '#detail-row',
      });
      assert.equal(detRep.ok, true, formatRoundtripReport(detRep));
    }
  });

  it('catches bubbling double-toggle, click-only <imp-button>, stale aria-expanded, lost focus, and stuck residue', async () => {
    await setViewport(VIEWPORTS[2]!);

    // 1. Delegated bubbling double-toggle on an <imp-popover> with default trigger="click"
    //    (mirrors the row-menu inner-icon second-tap bug).
    await resetStage(`
      const list = document.createElement('div');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.id = 'bad-dbl';
      btn.dataset.act = 'open';
      btn.style.cssText = 'inline-size:44px;block-size:44px;display:inline-flex;align-items:center;justify-content:center;';
      const ic = document.createElement('imp-icon');
      ic.setAttribute('name', 'more-horizontal');
      btn.appendChild(ic);
      const pop = document.createElement('imp-popover');
      pop.id = 'bad-pop';
      pop.textContent = 'Menu';
      pop.addEventListener('imp-close', () => { pop.anchor = null; });
      list.addEventListener('click', (ev) => {
        const hit = ev.target.closest('[data-act="open"]');
        if (!hit) return;
        if (pop.open && pop.anchor === hit) { pop.hide(); return; }
        pop.show(hit);
      });
      list.append(btn, pop);
      stage.appendChild(list);
    `);
    const dblRep = await auditOverlayRoundtrip(harness.cdp, {
      label: 'neg-double-toggle',
      triggerSelector: '#bad-dbl',
      modality: 'touch',
      retap: true,
      outsideTap: false,
      keyboardKeys: [],
      timeoutMs: 400,
    });
    assert.equal(dblRep.ok, false, formatRoundtripReport(dblRep));
    assert.equal(dblRep.hitInnerIcon, true);
    assert.ok(
      dblRep.violations.some((v) => v.code === 'retap_did_not_close' || v.code === 'retap_reopened'),
      formatRoundtripReport(dblRep),
    );

    // 2. <imp-button> bound only to `click` (misses Enter/Space) + stale aria-expanded
    //    + lost focus + stuck inert, pointer-events: none, scroll-lock, and scrim.
    await resetStage(`
      const btn = document.createElement('imp-button');
      btn.id = 'bad-kb';
      btn.setAttribute('aria-haspopup', 'true');
      btn.setAttribute('aria-expanded', 'false');
      btn.textContent = 'Broken';
      const pop = document.createElement('imp-popover');
      pop.id = 'bad-kb-pop';
      pop.trigger = 'manual';
      pop.textContent = 'Leaky';
      const decoy = document.createElement('div');
      decoy.id = 'decoy';
      decoy.textContent = 'Sibling';
      btn.addEventListener('click', () => {
        pop.toggle(btn);
        decoy.inert = true;
        decoy.style.pointerEvents = 'none';
        document.body.style.overflow = 'hidden';
        if (!document.querySelector('.rt-leak-scrim')) {
          const sc = document.createElement('div');
          sc.className = 'rt-leak-scrim';
          sc.setAttribute('data-part', 'scrim');
          sc.style.cssText = 'position:fixed;inset-block-end:0;inset-inline-end:0;inline-size:20px;block-size:20px;opacity:0.5;';
          document.body.appendChild(sc);
        }
      });
      pop.addEventListener('imp-close', () => {
        setTimeout(() => document.getElementById('focus-sentinel')?.focus(), 0);
      });
      stage.append(btn, pop, decoy);
    `);
    const leakRep = await auditOverlayRoundtrip(harness.cdp, {
      label: 'neg-kb-aria-focus-residue',
      triggerSelector: '#bad-kb',
      modality: 'touch',
      retap: false,
      outsideTap: false,
      timeoutMs: 350,
    });
    assert.equal(leakRep.ok, false, formatRoundtripReport(leakRep));
    const codes = new Set(leakRep.violations.map((v) => v.code));
    assert.ok(codes.has('aria_expanded_mismatch'), formatRoundtripReport(leakRep));
    assert.ok(codes.has('keyboard_open_failed'), formatRoundtripReport(leakRep));
    assert.ok(codes.has('focus_not_restored'), formatRoundtripReport(leakRep));
    assert.ok(codes.has('residue'), formatRoundtripReport(leakRep));
    const resMsg = leakRep.violations.find((v) => v.code === 'residue')?.message ?? '';
    assert.match(resMsg, /stuck inert/);
    assert.match(resMsg, /stuck pointer-events: none/);
    assert.match(resMsg, /stuck body scroll-lock/);
    assert.match(resMsg, /stuck visible scrim/);
  });
});
