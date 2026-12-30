// M3-A live headless Chrome CDP verification: reusable craft_tier_a across all 6 components + all 5 Must-Handle Edge Cases + gallery harness + legacy shim.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { after, before, describe, it } from 'node:test';

import {
  type CdpHarness,
  type TierAComponentReport,
  type TierAComponentSpec,
  auditTierAComponent,
  findChromeBin,
  launchTierAHarness,
  pressKey,
} from './craft_tier_a.ts';

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const SKIP_REASON = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

const M3A_CSS = [
  '/components/button.css',
  '/components/input.css',
  '/components/checkbox.css',
  '/components/switch.css',
  '/components/select.css',
  '/components/field.css',
  '/components/form.css',
  '/gallery/harness.css',
] as const;

const M3A_MODULES = [
  '/components/element.js',
  '/components/button.js',
  '/components/input.js',
  '/components/checkbox.js',
  '/components/switch.js',
  '/components/field.js',
  '/components/form.js',
] as const;

const TIER_A_SPECS: readonly TierAComponentSpec[] = [
  {
    tag: 'imp-button',
    mountExpr: `(() => { const b = document.createElement('imp-button'); b.variant = 'primary'; b.textContent = 'Save changes'; return b; })()`,
    zeroShiftSteps: [
      `el.setAttribute('data-pressed', '')`,
      `el.removeAttribute('data-pressed'); el.focus()`,
      `el.loading = true`,
      `el.loading = false; el.setAttribute('data-copied', '')`,
      `el.removeAttribute('data-copied'); el.disabled = true`,
      `el.disabled = false; el.variant = 'secondary'`,
      `el.variant = 'outline'`,
      `el.variant = 'ghost'`,
      `el.variant = 'danger'`,
      `el.variant = 'primary'`,
    ],
    textSelector: ':scope',
    uiSelector: ':scope',
    uiChannel: 'bg',
    focusSelector: ':scope',
    coarseSelector: ':scope',
  },
  {
    tag: 'imp-input',
    mountExpr: `(() => { const i = document.createElement('imp-input'); i.setAttribute('aria-label', 'Workspace'); i.placeholder = 'Search…'; i.clearable = true; i.value = 'impromptu'; return i; })()`,
    zeroShiftSteps: [
      `el.focus()`,
      `el.invalid = true`,
      `el.invalid = false; el.readonly = true`,
      `el.readonly = false; el.loading = true`,
      `el.loading = false; el.value = ''`,
      `el.value = 'impromptu'; el.type = 'password'`,
      `el.toggleReveal(true)`,
      `el.toggleReveal(false); el.disabled = true`,
      `el.disabled = false; el.type = 'text'`,
    ],
    textSelector: '[data-part="control"]',
    uiSelector: ':scope',
    uiChannel: 'border',
    focusSelector: '[data-part="control"]',
    focusRingSelector: ':scope',
    coarseSelector: ':scope',
    rtlCheckExpr: `(el) => {
      const inp = el.querySelector('[data-part="control"]').getBoundingClientRect();
      const clr = el.querySelector('[data-part="clear"]').getBoundingClientRect();
      return clr.right <= inp.left + 1;
    }`,
  },
  {
    tag: 'imp-checkbox',
    mountExpr: `(() => { const c = document.createElement('imp-checkbox'); c.name = 'audit'; c.append('Persist audit log'); return c; })()`,
    zeroShiftSteps: [
      `el.focus()`,
      `el.checked = true`,
      `el.indeterminate = true`,
      `el.indeterminate = false; el.invalid = true`,
      `el.invalid = false; el.disabled = true`,
      `el.disabled = false; el.checked = false`,
    ],
    textSelector: ':scope',
    uiSelector: '[data-part="box"]',
    uiChannel: 'border',
    focusSelector: '[data-part="control"]',
    focusRingSelector: '[data-part="box"]',
    coarseSelector: ':scope',
    rtlCheckExpr: `(el) => {
      const host = el.getBoundingClientRect(), box = el.querySelector('[data-part="box"]').getBoundingClientRect();
      return Math.abs(host.right - box.right) < 2;
    }`,
  },
  {
    tag: 'imp-switch',
    mountExpr: `(() => { const s = document.createElement('imp-switch'); s.name = 'live'; s.append('Live stream'); return s; })()`,
    zeroShiftSteps: [
      `el.focus()`,
      `el.checked = true`,
      `el.invalid = true`,
      `el.invalid = false; el.disabled = true`,
      `el.disabled = false; el.checked = false`,
    ],
    textSelector: ':scope',
    uiSelector: '[data-part="control"]',
    uiChannel: 'border',
    focusSelector: '[data-part="control"]',
    focusRingSelector: '[data-part="control"]',
    coarseSelector: ':scope',
    rtlCheckExpr: `async (el) => {
      const html = document.documentElement, prev = html.getAttribute('data-motion');
      html.setAttribute('data-motion', 'reduce');
      const ctl = el.querySelector('[data-part="control"]'), th = el.querySelector('[data-part="thumb"]');
      el.checked = false; await new Promise(r => requestAnimationFrame(r));
      const offX = th.getBoundingClientRect().left, cr = ctl.getBoundingClientRect();
      const startsRight = offX > cr.left + cr.width * 0.35;
      el.checked = true; await new Promise(r => requestAnimationFrame(r));
      const onX = th.getBoundingClientRect().left;
      if (prev) html.setAttribute('data-motion', prev); else html.removeAttribute('data-motion');
      return startsRight && onX < offX - 8;
    }`,
  },
  {
    tag: 'imp-field',
    mountExpr: `(() => {
      const f = document.createElement('imp-field'); f.style.inlineSize = '280px';
      f.label = 'Project slug'; f.hint = 'Lowercase a-z and hyphens.'; f.required = true;
      const i = document.createElement('imp-input'); i.name = 'slug'; i.value = 'core'; f.appendChild(i);
      return f;
    })()`,
    zeroShiftSteps: [
      `el.querySelector('imp-input').focus()`,
      `el.error = 'Slug is required.'`,
      `el.error = ''; el.hint = ''`,
      `el.error = 'Use lowercase letters.'`,
      `el.error = ''; el.disabled = true`,
      `el.disabled = false; el.hint = 'Updated inline hint.'`,
    ],
    textSelector: '[data-part="label"]',
    uiSelector: 'imp-input',
    uiChannel: 'border',
    focusSelector: 'imp-input [data-part="control"]',
    focusRingSelector: 'imp-input',
    coarseSelector: 'imp-input',
  },
  {
    tag: 'imp-form',
    mountExpr: `(() => {
      const form = document.createElement('imp-form'); form.style.inlineSize = '320px';
      form.setAttribute('aria-label', 'Quick config');
      form.schema = {
        type: 'object', required: ['name'],
        properties: {
          name: { type: 'string', title: 'Name', default: 'impromptu' },
          mode: { type: 'string', title: 'Mode', enum: ['fast', 'strict'], default: 'fast' },
          enabled: { type: 'boolean', title: 'Enabled', default: true },
        },
      };
      return form;
    })()`,
    zeroShiftSteps: [
      `el.setValue('name', 'impromptu-v2')`,
      `el.busy = true`,
      `el.busy = false; el.disabled = true`,
      `el.disabled = false; el.reset()`,
    ],
    textSelector: 'imp-field [data-part="label"]',
    uiSelector: 'imp-select[data-imp-enum] .imp-select-trigger',
    uiChannel: 'border',
    focusSelector: 'imp-input [data-part="control"]',
    focusRingSelector: 'imp-input',
    coarseSelector: 'imp-select[data-imp-enum] .imp-select-trigger',
  },
];

async function dispatchMouse(cdp: CdpHarness['cdp'], type: 'mousePressed' | 'mouseMoved' | 'mouseReleased', x: number, y: number): Promise<void> {
  await cdp.send('Input.dispatchMouseEvent', {
    type, x, y,
    button: type === 'mouseMoved' ? 'none' : 'left',
    buttons: type === 'mouseReleased' ? 0 : 1,
    clickCount: 1,
  });
}

describe('M3-A real-Chromium CDP craft gate + 5 Must-Handle Edge Cases', { skip: SKIP_REASON }, () => {
  let harness: CdpHarness | null = null;
  let tmpPath = '';

  before(async () => {
    harness = await launchTierAHarness({
      componentCss: M3A_CSS,
      componentModules: M3A_MODULES,
      extraHeadHtml: '<link rel="stylesheet" href="/theme/themes/terminal-one-dark.css">',
    });
    tmpPath = harness.tmpDir;
  });

  after(async () => {
    if (harness) {
      const errs = harness.pageErrors;
      await harness.close();
      harness = null;
      assert.deepEqual(errs, [], `zero uncaught browser errors (saw ${JSON.stringify(errs)})`);
    }
    if (tmpPath) assert.equal(existsSync(tmpPath), false, `tmpdir leaked: ${tmpPath}`);
  });

  it('passes craft_tier_a across all 6 M3-A components (72/72 AA/AAA cells, 0px shift, focus, 44px coarse, RTL, motion, forced-colors, 50x 0-leak)', async () => {
    const reports: TierAComponentReport[] = [];
    for (const spec of TIER_A_SPECS) {
      const rep = await auditTierAComponent(harness!.cdp, spec);
      reports.push(rep);
      assert.deepEqual(rep.failures, [], `${spec.tag} Tier-A failures: ${rep.failures.join('; ')}`);
      assert.ok(rep.maxWidthShiftPx < 0.5 && rep.maxHeightShiftPx < 0.5);
      assert.equal(rep.contrastCellsChecked, 12);
      assert.ok(rep.minNormalTextRatio >= 4.48 && rep.minMoreTextRatio >= 6.98);
      assert.ok(rep.minNormalUiRatio >= 2.98 && rep.minMoreUiRatio >= 4.48);
      assert.equal(rep.focusUnclipped, true);
      assert.ok(rep.coarseWidthPx >= 43.5 && rep.coarseHeightPx >= 43.5);
      assert.equal(rep.rtlVerified, true);
      assert.equal(rep.reducedMotionInstant, true);
      assert.equal(rep.forcedColorsVerified, true);
      assert.equal(rep.leakedListeners + rep.leakedObservers + rep.leakedTimers + rep.leakedRafs + rep.leakedDrivables, 0);
    }
    // Also verify all 5 button variants + field error/hint text contrast across all 3 themes x light/dark x normal/more.
    const extraContrast = await harness!.cdp.eval<{ checked: number; failures: string[] }>(`(async () => {
      const { effectiveBg, contrast } = window.__tierA;
      const stage = document.getElementById('stage'), html = document.documentElement;
      const failures = []; let checked = 0;
      for (const theme of ['default', 'warm-paper', 'terminal']) {
        for (const mode of ['light', 'dark']) {
          for (const c of ['normal', 'more']) {
            html.setAttribute('data-theme', theme); html.setAttribute('data-contrast', c); html.style.colorScheme = mode;
            stage.replaceChildren();
            for (const v of ['primary', 'secondary', 'outline', 'ghost', 'danger']) {
              const b = document.createElement('imp-button'); b.variant = v; b.textContent = v; stage.appendChild(b);
            }
            const f = document.createElement('imp-field'); f.label = 'Email'; f.hint = 'Hint'; f.error = 'Required';
            const inp = document.createElement('imp-input'); f.appendChild(inp); stage.appendChild(f);
            await new Promise(r => requestAnimationFrame(r));
            const min = c === 'more' ? 7.0 : 4.5;
            for (const el of [...stage.querySelectorAll('imp-button'), f.hintElement, f.errorElement]) {
              const ratio = contrast(getComputedStyle(el).color, effectiveBg(el, false));
              checked++;
              if (ratio + 0.02 < min) failures.push(theme + '/' + mode + '/' + c + ' ' + el.tagName + '(' + el.textContent + ')=' + ratio.toFixed(2));
            }
          }
        }
      }
      stage.replaceChildren(); html.setAttribute('data-theme', 'default'); html.setAttribute('data-contrast', 'normal'); html.style.colorScheme = 'light';
      return { checked, failures };
    })()`);
    assert.equal(extraContrast.checked, 84);
    assert.deepEqual(extraContrast.failures, []);
    assert.equal(reports.length, 6);
  });

  it('Edge Case 1: <imp-button> 0px loading/copy shift, loading+disabled lock, 1.5s copy revert & disconnect timer cancel', async () => {
    const cdp = harness!.cdp;
    const setup = await cdp.eval<{ x: number; y: number; w: number; h: number; iconName: string }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      let actions = 0, submits = 0;
      const form = document.createElement('imp-form');
      const sub = document.createElement('imp-button'); sub.id = 'sub'; sub.type = 'submit'; sub.variant = 'primary'; sub.textContent = 'Deploy now';
      const ico = document.createElement('imp-button'); ico.id = 'ico'; ico.iconOnly = true; ico.setAttribute('title', 'Refresh');
      form.append(sub, ico); stage.appendChild(form);
      sub.addEventListener('imp-action', () => actions++);
      form.addEventListener('imp-submit', () => submits++);
      window.__btnState = () => ({ actions, submits });
      await new Promise(r => requestAnimationFrame(r));
      const r = sub.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height, iconName: ico.accessibleName };
    })()`);
    assert.equal(setup.iconName, 'Refresh');

    // Real pointer press -> 1 action + 1 submit.
    await dispatchMouse(cdp, 'mousePressed', setup.x, setup.y);
    const pressedAttr = await cdp.eval<boolean>(`document.getElementById('sub').hasAttribute('data-pressed')`);
    assert.equal(pressedAttr, true);
    await dispatchMouse(cdp, 'mouseReleased', setup.x, setup.y);
    await cdp.eval<void>(`new Promise(r => setTimeout(r, 10))`);
    assert.deepEqual(await cdp.eval<{ actions: number; submits: number }>(`window.__btnState()`), { actions: 1, submits: 1 });

    // Lock under loading=true: 0px width/height shift, 0 actions on click + real Enter + real Space + button.press drivable.
    const loadDims = await cdp.eval<{ dw: number; dh: number; busy: string | null; dis: string | null }>(`(() => {
      const b = document.getElementById('sub'); b.loading = true; b.focus();
      const r = b.getBoundingClientRect();
      return { dw: Math.abs(r.width - ${setup.w}), dh: Math.abs(r.height - ${setup.h}), busy: b.getAttribute('aria-busy'), dis: b.getAttribute('aria-disabled') };
    })()`);
    assert.ok(loadDims.dw < 0.5 && loadDims.dh < 0.5);
    assert.equal(loadDims.busy, 'true');
    assert.equal(loadDims.dis, 'true');
    await dispatchMouse(cdp, 'mousePressed', setup.x, setup.y);
    await dispatchMouse(cdp, 'mouseReleased', setup.x, setup.y);
    await pressKey(cdp, 'Enter', 'Enter', 13);
    await pressKey(cdp, ' ', 'Space', 32);
    await cdp.eval<void>(`(async () => {
      const b = document.getElementById('sub'); b.click();
      await window.__actDrivable(b.drivableRef, 'button.press');
      b.loading = false; b.disabled = true; b.click();
    })()`);
    await pressKey(cdp, 'Enter', 'Enter', 13);
    assert.deepEqual(await cdp.eval<{ actions: number; submits: number }>(`window.__btnState()`), { actions: 1, submits: 1 });

    // copy="hello-v2": writes clipboard, announces, shows checkmark w/ 0px shift, reverts after 1.5s, and cancels timer on disconnect.
    const copyRes = await cdp.eval<{
      copiedDuring: boolean; dw: number; dh: number; clipText: string; announced: string;
      revertedAfter: boolean; leakedTimersOnDisconnect: number;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      let written = '';
      try {
        Object.defineProperty(navigator.clipboard, 'writeText', { configurable: true, value: async (t) => { written = t; } });
      } catch { /* fallback execCommand still succeeds */ }
      const b = document.createElement('imp-button'); b.variant = 'outline'; b.copy = 'hello-v2'; b.textContent = 'Copy token';
      assertNoAttr: if (b.hasAttribute('copy')) throw new Error('copy prop must not reflect');
      stage.appendChild(b);
      await new Promise(r => requestAnimationFrame(r));
      const base = b.getBoundingClientRect();
      await window.__actDrivable(b.drivableRef, 'button.copy');
      const r2 = b.getBoundingClientRect();
      const copiedDuring = b.copied && b.hasAttribute('data-copied');
      const clipText = written;
      await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
      const live = document.querySelector('[data-focus-live="polite"]');
      const announced = live?.textContent ?? '';
      await new Promise(r => setTimeout(r, 1560));
      const revertedAfter = !b.copied && !b.hasAttribute('data-copied');

      // Disconnect mid-feedback must immediately clear the 1.5s timer.
      const beforeTimers = window.__tierA.tracker.timers.size;
      const b2 = document.createElement('imp-button'); b2.copy = 'transient'; b2.textContent = 'Copy';
      stage.appendChild(b2);
      await window.__actDrivable(b2.drivableRef, 'button.copy');
      if (!b2.copied) throw new Error('expected b2 copied');
      b2.remove();
      const leakedTimersOnDisconnect = Math.max(0, window.__tierA.tracker.timers.size - beforeTimers);
      stage.replaceChildren();
      return { copiedDuring, dw: Math.abs(r2.width - base.width), dh: Math.abs(r2.height - base.height), clipText, announced, revertedAfter, leakedTimersOnDisconnect };
    })()`);
    assert.equal(copyRes.copiedDuring, true);
    assert.ok(copyRes.dw < 0.5 && copyRes.dh < 0.5);
    if (copyRes.clipText) assert.equal(copyRes.clipText, 'hello-v2');
    assert.equal(copyRes.announced, 'Copied');
    assert.equal(copyRes.revertedAfter, true);
    assert.equal(copyRes.leakedTimersOnDisconnect, 0);
  });

  it('Edge Case 2: <imp-input> IME composition safety, search/clearable Esc, 0-reparent slots, password reveal caret & drivable redaction + undo', async () => {
    const res = await harness!.cdp.eval<{
      imeSubmits: number; imeInputsDuring: number; searchPreserved: string; committedValue: string; postImeSubmits: number;
      escCleared: boolean; escBubbledWhenEmpty: boolean; slotZeroReparent: boolean;
      pwTypes: [string, string, string]; pwPressed: [string, string]; pwLabels: [string, string];
      selPreserved: [number | null, number | null]; pwLeakedInHtml: boolean; pwLeakedInDrivable: boolean;
      undoRedoValues: [string, string, string];
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const form = document.createElement('imp-form');
      const search = document.createElement('imp-input');
      search.type = 'search'; search.name = 'q'; search.clearable = true; search.setAttribute('aria-label', 'Query');
      const lead = document.createElement('span'); lead.setAttribute('data-slot', 'leading'); lead.textContent = '/';
      const trail = document.createElement('span'); trail.setAttribute('data-slot', 'trailing'); trail.textContent = 'K';
      search.append(lead, trail);
      const pw = document.createElement('imp-input');
      pw.type = 'password'; pw.name = 'secret'; pw.setAttribute('aria-label', 'Secret');
      pw.setAttribute('value', 'UltraS3cret!42');
      form.append(search, pw); stage.appendChild(form);
      await new Promise(r => requestAnimationFrame(r));

      const slotZeroReparent = lead.parentElement === search && trail.parentElement === search;
      let submits = 0, inputs = 0;
      form.addEventListener('imp-submit', () => submits++);
      search.addEventListener('imp-input', () => inputs++);

      // Active IME composition: Enter & Escape (and keyCode 229) must NOT submit form or clear search.
      const inp = search.inputElement;
      inp.focus();
      inp.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true, data: '' }));
      inp.value = '日本';
      inp.dispatchEvent(new CompositionEvent('compositionupdate', { bubbles: true, data: '日本' }));
      inp.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true, data: '日本' }));
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, isComposing: true }));
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true, isComposing: true }));
      const k229 = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
      Object.defineProperty(k229, 'keyCode', { value: 229 });
      inp.dispatchEvent(k229);
      const imeSubmits = submits, imeInputsDuring = inputs, searchPreserved = inp.value;

      // Finish composition -> commits '日本語' once, then normal Enter submits form.
      inp.value = '日本語';
      inp.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '日本語' }));
      const committedValue = search.value;
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
      await new Promise(r => setTimeout(r, 10));
      const postImeSubmits = submits;

      // Non-composing Escape clears search; second Escape on empty input bubbles to ancestor.
      let parentEsc = 0;
      form.addEventListener('keydown', (e) => { if (e.key === 'Escape') parentEsc++; });
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const escCleared = search.value === '' && parentEsc === 0;
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      const escBubbledWhenEmpty = parentEsc === 1;

      // Password reveal preserves selection & never leaks plaintext to DOM attrs or drivable state.
      const pinp = pw.inputElement, rbtn = pw.querySelector('[data-part="reveal"]');
      const t0 = pinp.type, p0 = rbtn.getAttribute('aria-pressed'), l0 = rbtn.getAttribute('aria-label');
      pinp.focus(); pinp.setSelectionRange(2, 7);
      rbtn.click();
      const t1 = pinp.type, p1 = rbtn.getAttribute('aria-pressed'), l1 = rbtn.getAttribute('aria-label');
      const selPreserved = [pinp.selectionStart, pinp.selectionEnd];
      const pwLeakedInHtml = form.outerHTML.includes('UltraS3cret!42') || pw.hasAttribute('value') || pinp.hasAttribute('value');
      const drvSnap = JSON.stringify([
        window.__inspectDrivable(pw.drivableRef),
        window.__inspectDrivable(form.drivableRef),
      ]);
      const pwLeakedInDrivable = drvSnap.includes('UltraS3cret!42') || !drvSnap.includes('"redacted":true');
      form.reset();
      const t2 = pinp.type;

      // Drivable input.set with undo/redo via core/doors undo stack.
      window.__impDoors.defaultUndoStack.clear();
      await window.__actDrivable(search.drivableRef, 'input.set', { value: 'alpha' });
      const vSet = search.value;
      await window.__impDoors.defaultUndoStack.undo();
      const vUndo = search.value;
      await window.__impDoors.defaultUndoStack.redo();
      const vRedo = search.value;
      stage.replaceChildren();
      return {
        imeSubmits, imeInputsDuring, searchPreserved, committedValue, postImeSubmits,
        escCleared, escBubbledWhenEmpty, slotZeroReparent,
        pwTypes: [t0, t1, t2], pwPressed: [p0, p1], pwLabels: [l0, l1],
        selPreserved, pwLeakedInHtml, pwLeakedInDrivable,
        undoRedoValues: [vSet, vUndo, vRedo],
      };
    })()`);
    assert.equal(res.slotZeroReparent, true);
    assert.equal(res.imeSubmits, 0);
    assert.equal(res.imeInputsDuring, 0);
    assert.equal(res.searchPreserved, '日本');
    assert.equal(res.committedValue, '日本語');
    assert.equal(res.postImeSubmits, 1);
    assert.equal(res.escCleared, true);
    assert.equal(res.escBubbledWhenEmpty, true);
    assert.deepEqual(res.pwTypes, ['password', 'text', 'password']);
    assert.deepEqual(res.pwPressed, ['false', 'true']);
    assert.deepEqual(res.pwLabels, ['Show password', 'Hide password']);
    assert.deepEqual(res.selPreserved, [2, 7]);
    assert.equal(res.pwLeakedInHtml, false);
    assert.equal(res.pwLeakedInDrivable, false);
    assert.deepEqual(res.undoRedoValues, ['alpha', '', 'alpha']);
  });

  it('Edge Case 3: <imp-field> auto id/for across all control kinds, external aria-describedby merge, dynamic error swap & 0px control jump', async () => {
    const res = await harness!.cdp.eval<{
      uniqueIds: boolean; labelClicksWork: boolean; actionZeroReparent: boolean;
      beforeDesc: string; beforeInvalid: string | null; beforeErrMsg: string | null;
      errDesc: string; errInvalid: string | null; errMsg: string | null; errRole: string | null; errDangling: boolean;
      afterDesc: string; afterInvalid: string | null; afterErrMsg: string | null;
      ctlShiftPx: number; nativeKindsOk: boolean; clonedUniqueId: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const ext = document.createElement('div'); ext.id = 'ext-note'; ext.textContent = 'External note';
      const mkField = (lbl, hint, ctl) => {
        const f = document.createElement('imp-field'); f.label = lbl; if (hint) f.hint = hint; f.appendChild(ctl); stage.appendChild(f); return f;
      };
      const inp = document.createElement('imp-input'); inp.name = 'email';
      const f1 = mkField('Email', 'Work address', inp);
      f1.required = true;
      const act = document.createElement('a'); act.href = '#help'; act.setAttribute('data-slot', 'actions'); act.textContent = 'Help';
      f1.appendChild(act);
      inp.inputElement.setAttribute('aria-describedby', 'ext-note');
      f1.hint = 'Corporate email'; // re-sync preserving ext-note

      const cb = document.createElement('imp-checkbox'); cb.name = 'agree';
      const f2 = mkField('Agree', '', cb);
      const sw = document.createElement('imp-switch'); sw.name = 'notify';
      const f3 = mkField('Notify', '', sw);
      const natIn = document.createElement('input'); natIn.name = 'n1';
      const f4 = mkField('Native input', 'h', natIn);
      const natSel = document.createElement('select'); natSel.name = 'n2';
      const f5 = mkField('Native select', '', natSel);
      const natTa = document.createElement('textarea'); natTa.name = 'n3';
      const f6 = mkField('Native textarea', '', natTa);
      const clone = f1.cloneNode(true);
      stage.append(ext, clone);
      await new Promise(r => requestAnimationFrame(r));

      const fields = [f1, f2, f3, f4, f5, f6, clone];
      const ctlIds = fields.map((f) => f.controlElement.id);
      const forIds = fields.map((f) => f.labelElement.htmlFor);
      const uniqueIds = ctlIds.every(Boolean) && new Set(ctlIds).size === fields.length && ctlIds.every((id, i) => id === forIds[i]);
      const clonedUniqueId = clone.controlElement.id !== f1.controlElement.id;
      const actionZeroReparent = act.parentElement === f1;

      // Native <label for> links directly to inner focusable control and toggles checkbox/switch once (no double-toggle).
      const inpLinked = f1.labelElement.control === inp.inputElement && inp.inputElement.labels?.[0] === f1.labelElement;
      f2.labelElement.click();
      f3.labelElement.click();
      if (!inpLinked || !cb.checked || !sw.checked) {
        throw new Error('labelClick detail: ' + JSON.stringify({
          inpLinked, ctlTag: f1.labelElement.control?.tagName, byIdEq: document.getElementById(f1.labelElement.htmlFor) === inp.inputElement,
          lblConn: f1.labelElement.isConnected, lblNs: f1.labelElement.namespaceURI, lblHtml: f1.labelElement.outerHTML,
          cb: cb.checked, cbDis: cb.disabled, cbInpDis: cb.inputElement.disabled, sw: sw.checked, swDis: sw.disabled,
        }));
      }
      const labelClicksWork = true;

      const ctl = inp.inputElement;
      const r0 = inp.getBoundingClientRect();
      const beforeDesc = ctl.getAttribute('aria-describedby') ?? '';
      const beforeInvalid = ctl.getAttribute('aria-invalid');
      const beforeErrMsg = ctl.getAttribute('aria-errormessage');

      // Swap error '' -> 'Required' -> 'Invalid domain' -> '' (zero duplicate tokens, zero dangling IDs, 0px control shift).
      f1.error = 'Required';
      f1.error = 'Invalid domain';
      await new Promise(r => requestAnimationFrame(r));
      const r1 = inp.getBoundingClientRect();
      const ctlShiftPx = Math.max(Math.abs(r1.top - r0.top), Math.abs(r1.left - r0.left), Math.abs(r1.width - r0.width), Math.abs(r1.height - r0.height));
      const errDesc = ctl.getAttribute('aria-describedby') ?? '';
      const errTokens = errDesc.split(/\\s+/).filter(Boolean);
      const errInvalid = ctl.getAttribute('aria-invalid');
      const errMsg = ctl.getAttribute('aria-errormessage');
      const errRole = f1.errorElement.getAttribute('role');
      const errDangling = new Set(errTokens).size !== errTokens.length
        || !errTokens.includes('ext-note')
        || errTokens.length !== 3
        || errTokens.some((id) => { const n = document.getElementById(id); return !n || n.hidden || !n.textContent; });

      f1.error = '';
      await new Promise(r => requestAnimationFrame(r));
      const afterDesc = ctl.getAttribute('aria-describedby') ?? '';
      const afterInvalid = ctl.getAttribute('aria-invalid');
      const afterErrMsg = ctl.getAttribute('aria-errormessage');

      // Native controls receive aria-invalid on error too.
      f4.error = 'Bad'; f5.error = 'Bad'; f6.error = 'Bad';
      const nativeKindsOk = [natIn, natSel, natTa].every((n) => n.getAttribute('aria-invalid') === 'true' && Boolean(n.getAttribute('aria-errormessage')));
      stage.replaceChildren();
      return {
        uniqueIds, labelClicksWork, actionZeroReparent,
        beforeDesc, beforeInvalid, beforeErrMsg,
        errDesc, errInvalid, errMsg, errRole, errDangling,
        afterDesc, afterInvalid, afterErrMsg,
        ctlShiftPx, nativeKindsOk, clonedUniqueId,
      };
    })()`);
    assert.equal(res.uniqueIds, true);
    assert.equal(res.clonedUniqueId, true);
    assert.equal(res.labelClicksWork, true);
    assert.equal(res.actionZeroReparent, true);
    assert.match(res.beforeDesc, /^ext-note imp-fld-\d+-hint$/);
    assert.equal(res.beforeInvalid, null);
    assert.equal(res.beforeErrMsg, null);
    assert.equal(res.errInvalid, 'true');
    assert.match(res.errMsg ?? '', /^imp-fld-\d+-err$/);
    assert.equal(res.errRole, 'alert');
    assert.equal(res.errDangling, false);
    assert.equal(res.afterDesc, res.beforeDesc);
    assert.equal(res.afterInvalid, null);
    assert.equal(res.afterErrMsg, null);
    assert.ok(res.ctlShiftPx < 0.5, `control jumped ${res.ctlShiftPx}px on error toggle`);
    assert.equal(res.nativeKindsOk, true);
  });

  it('Edge Case 4: <imp-form> JsonSchema rendering, focus-first-invalid, aborted superseded async validation, double-submit lock, dirty & reset', async () => {
    const res = await harness!.cdp.eval<{
      fieldCount: number;
      invalidErrors: Record<string, string>; firstFocusedName: string; secondFocusedName: string;
      abortedCount: number; finalAsyncError: string;
      submitCount: number; busyDuring: boolean; busyAfter: boolean;
      submittedValues: Record<string, unknown>;
      dirtyTrace: boolean[];
      afterReset: { dirty: boolean; errors: Record<string, string>; values: Record<string, unknown> };
      undoResetDirty: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const form = document.createElement('imp-form');
      form.schema = {
        type: 'object',
        title: 'Runtime settings',
        required: ['slug', 'tier', 'workers', 'ratio', 'confirm'],
        properties: {
          slug: { type: 'string', title: 'Slug', description: 'Lowercase slug.', minLength: 3, pattern: '^[a-z0-9-]+$' },
          tier: { type: 'string', title: 'Tier', enum: ['dev', 'prod'], enumLabels: ['Development', 'Production'] },
          workers: { type: 'integer', title: 'Workers', minimum: 1, maximum: 8, default: 2 },
          ratio: { type: 'number', title: 'Sample ratio', minimum: 0.1, maximum: 1.0, default: 0.5 },
          confirm: { type: 'boolean', title: 'Confirm rollout', default: false },
        },
      };
      const footer = document.createElement('div'); footer.setAttribute('data-slot', 'footer');
      const rstBtn = document.createElement('imp-button'); rstBtn.type = 'reset'; rstBtn.textContent = 'Reset';
      const subBtn = document.createElement('imp-button'); subBtn.type = 'submit'; subBtn.variant = 'primary'; subBtn.textContent = 'Apply';
      footer.append(rstBtn, subBtn); form.appendChild(footer);
      stage.appendChild(form);
      await new Promise(r => requestAnimationFrame(r));

      const dirtyTrace = [];
      form.addEventListener('imp-dirty', (e) => dirtyTrace.push(e.detail.dirty));
      const fieldCount = form.querySelectorAll('imp-field').length;

      // 1. Invalid submit: integer=2.5, ratio=1.5, slug='A!', tier='', confirm=false -> all 5 invalid, focus moves to slug (first in DOM order).
      form.setValue('slug', 'A!');
      form.setValue('workers', 2.5);
      form.setValue('ratio', 1.5);
      let invalidErrors = {};
      form.addEventListener('imp-invalid', (e) => { invalidErrors = e.detail.errors; }, { once: true });
      const ok1 = await form.requestSubmit();
      if (ok1) throw new Error('expected invalid submit to fail');
      const firstFocusedName = document.activeElement?.getAttribute('name') ?? '';

      // Fix slug (still pattern-bad 'AB!' -> check pattern, then fix to 'imp-1') -> next invalid submit focuses 'tier'.
      form.setValue('slug', 'AB!');
      await form.validate('slug');
      if (!form.errors.slug) throw new Error('expected pattern failure on AB!');
      form.setValue('slug', 'imp-1');
      await form.requestSubmit();
      const secondFocusedName = document.activeElement?.closest('[name]')?.getAttribute('name') ?? '';

      // 2. Async validation cancellation: rapid edit supersedes slow validator #1 (aborts its AbortSignal & ignores stale result).
      form.setValue('tier', 'prod');
      form.setValue('workers', 4);
      form.setValue('ratio', 0.75);
      form.setValue('confirm', true);
      let abortedCount = 0, call = 0;
      form.validator = async (vals, { signal }) => {
        const myCall = ++call;
        signal.addEventListener('abort', () => { abortedCount++; }, { once: true });
        await new Promise((r) => setTimeout(r, myCall === 1 ? 60 : 10));
        return myCall === 1 ? { slug: 'STALE_ERROR_FROM_CALL_1' } : (vals.slug === 'taken' ? { slug: 'Slug already taken.' } : {});
      };
      const p1 = form.validate('slug'); // superseded immediately by setValue + p2 below
      form.validateOn = 'submit';
      form.setValue('slug', 'taken');
      const p2 = form.validate('slug');
      await Promise.all([p1, p2]);
      await new Promise((r) => setTimeout(r, 70));
      const finalAsyncError = form.errors.slug ?? '';

      // 3. Valid async submit + double-submit lock while in flight.
      form.setValue('slug', 'imp-prod');
      let submitCount = 0, releaseSubmit, busyDuring = false;
      const submitted = [];
      form.addEventListener('imp-submit', (e) => submitted.push(e.detail.values));
      form.onSubmit = async () => {
        submitCount++;
        await new Promise((r) => { releaseSubmit = r; });
      };
      const firstSub = form.requestSubmit();
      // Wait for async validator (10ms) to resolve and enter onSubmit.
      await new Promise((r) => setTimeout(r, 25));
      busyDuring = form.busy && form.getAttribute('aria-busy') === 'true' && subBtn.disabled;
      const dup1 = await form.requestSubmit();
      subBtn.click();
      const dup2 = await window.__actDrivable(form.drivableRef, 'form.submit');
      if (dup1 !== false || dup2 !== false) throw new Error('expected duplicate submits rejected while busy');
      releaseSubmit();
      await firstSub;
      const busyAfter = form.busy || form.hasAttribute('aria-busy') || subBtn.disabled;

      // 4. reset() restores initial schema defaults, clears dirty & errors, and form.reset supports undo.
      form.setErrors({ slug: 'Server note' });
      window.__impDoors.defaultUndoStack.clear();
      await window.__actDrivable(form.drivableRef, 'form.reset');
      const afterReset = { dirty: form.dirty, errors: { ...form.errors }, values: form.values };
      await window.__impDoors.defaultUndoStack.undo();
      const undoResetDirty = form.dirty && form.values.slug === 'imp-prod';
      stage.replaceChildren();
      return {
        fieldCount, invalidErrors, firstFocusedName, secondFocusedName,
        abortedCount, finalAsyncError,
        submitCount, busyDuring, busyAfter, submittedValues: submitted[0],
        dirtyTrace, afterReset, undoResetDirty,
      };
    })()`);
    assert.equal(res.fieldCount, 5);
    assert.deepEqual(Object.keys(res.invalidErrors), ['slug', 'tier', 'workers', 'ratio', 'confirm']);
    assert.equal(res.firstFocusedName, 'slug');
    assert.equal(res.secondFocusedName, 'tier');
    assert.equal(res.abortedCount, 1);
    assert.equal(res.finalAsyncError, 'Slug already taken.');
    assert.equal(res.submitCount, 1);
    assert.equal(res.busyDuring, true);
    assert.equal(res.busyAfter, false);
    assert.deepEqual(res.submittedValues, { slug: 'imp-prod', tier: 'prod', workers: 4, ratio: 0.75, confirm: true });
    assert.deepEqual(res.afterReset, {
      dirty: false,
      errors: {},
      values: { slug: '', tier: '', workers: 2, ratio: 0.5, confirm: false },
    });
    assert.equal(res.dirtyTrace[0], true);
    assert.equal(res.undoResetDirty, true);
  });

  it('Edge Case 5: <imp-checkbox indeterminate>, <imp-switch> RTL drag/tap/pointercancel, gallery harness + 6 fixtures & legacy shim', async () => {
    const cdp = harness!.cdp;

    // 5a. Checkbox indeterminate -> Space clears indeterminate & checks; undo restores indeterminate.
    await cdp.eval<void>(`(() => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const cb = document.createElement('imp-checkbox'); cb.id = 'cb'; cb.indeterminate = true; cb.append('Select all');
      stage.appendChild(cb); cb.focus();
    })()`);
    const cbBefore = await cdp.eval<{ ind: boolean; aria: string | null; chk: boolean }>(`(() => {
      const cb = document.getElementById('cb');
      return { ind: cb.inputElement.indeterminate, aria: cb.inputElement.getAttribute('aria-checked'), chk: cb.checked };
    })()`);
    assert.deepEqual(cbBefore, { ind: true, aria: 'mixed', chk: false });
    await pressKey(cdp, ' ', 'Space', 32);
    const cbAfter = await cdp.eval<{ ind: boolean; aria: string | null; chk: boolean; undoMixed: boolean }>(`(async () => {
      const cb = document.getElementById('cb');
      const ind = cb.indeterminate || cb.inputElement.indeterminate, aria = cb.inputElement.getAttribute('aria-checked'), chk = cb.checked;
      cb.checked = false; cb.indeterminate = true;
      window.__impDoors.defaultUndoStack.clear();
      await window.__actDrivable(cb.drivableRef, 'checkbox.toggle');
      await window.__impDoors.defaultUndoStack.undo();
      const undoMixed = cb.indeterminate && !cb.checked && cb.inputElement.getAttribute('aria-checked') === 'mixed';
      return { ind, aria, chk, undoMixed };
    })()`);
    assert.deepEqual(cbAfter, { ind: false, aria: 'true', chk: true, undoMixed: true });

    // 5b. Switch RTL drag (-dx checks, +dx unchecks), < 4px tap toggles, pointercancel emits 0 imp-change & leaves Space working.
    const swRes = await cdp.eval<{
      rtlNegDxChecked: boolean; rtlPosDxUnchecked: boolean; tapToggled: boolean;
      cancelChanges: number; cancelChecked: boolean; draggingCleared: boolean;
    }>(`(async () => {
      const html = document.documentElement, stage = document.getElementById('stage');
      html.setAttribute('dir', 'rtl'); stage.replaceChildren();
      const sw = document.createElement('imp-switch'); sw.id = 'sw'; sw.append('وضع مباشر');
      stage.appendChild(sw);
      await new Promise(r => requestAnimationFrame(r));
      const btn = sw.controlElement;
      const ptr = (type, x) => btn.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerId: 7, pointerType: 'touch', isPrimary: true, button: 0, clientX: x, clientY: 10 }));

      // In RTL, dragging left (-dx) checks; dragging right (+dx) unchecks.
      ptr('pointerdown', 100); ptr('pointermove', 86); ptr('pointermove', 74); ptr('pointerup', 74);
      const rtlNegDxChecked = sw.checked === true && btn.getAttribute('aria-checked') === 'true';

      ptr('pointerdown', 74); ptr('pointermove', 88); ptr('pointermove', 102); ptr('pointerup', 102);
      const rtlPosDxUnchecked = sw.checked === false && btn.getAttribute('aria-checked') === 'false';

      // < 4px movement behaves as a crisp tap toggle.
      ptr('pointerdown', 100); ptr('pointermove', 98); ptr('pointerup', 98);
      const tapToggled = sw.checked === true;

      // pointercancel mid-drag snaps back with 0 imp-change events.
      let cancelChanges = 0;
      sw.addEventListener('imp-change', () => cancelChanges++);
      ptr('pointerdown', 80); ptr('pointermove', 104); ptr('pointercancel', 104);
      const cancelChecked = sw.checked, draggingCleared = !sw.hasAttribute('data-dragging');
      sw.focus();
      return { rtlNegDxChecked, rtlPosDxUnchecked, tapToggled, cancelChanges, cancelChecked, draggingCleared };
    })()`);
    assert.equal(swRes.rtlNegDxChecked, true);
    assert.equal(swRes.rtlPosDxUnchecked, true);
    assert.equal(swRes.tapToggled, true);
    assert.equal(swRes.cancelChanges, 0);
    assert.equal(swRes.cancelChecked, true);
    assert.equal(swRes.draggingCleared, true);
    // Real Space key right after pointercancel must still toggle (no stuck suppressClick).
    await pressKey(cdp, ' ', 'Space', 32);
    const afterSpace = await cdp.eval<boolean>(`(() => { const v = document.getElementById('sw').checked; document.documentElement.setAttribute('dir', 'ltr'); return v; })()`);
    assert.equal(afterSpace, false);

    // 5c. Gallery harness mounts all 6 fixtures across 9-state grid + live env toggles + clean dispose.
    const galAndLegacy = await cdp.eval<{
      cellsPerFixture: number[]; envApplied: boolean; restoredAfterDispose: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const { mountGalleryHarness } = await import('/gallery/harness.ts');
      const fxMods = await Promise.all([
        import('/gallery/fixtures/button.fixture.ts'),
        import('/gallery/fixtures/input.fixture.ts'),
        import('/gallery/fixtures/checkbox.fixture.ts'),
        import('/gallery/fixtures/switch.fixture.ts'),
        import('/gallery/fixtures/field.fixture.ts'),
        import('/gallery/fixtures/form.fixture.ts'),
      ]);
      const fixtures = fxMods.map((m) => m.default);
      const host = document.createElement('div'); stage.appendChild(host);
      const g = mountGalleryHarness(host, { fixtures });
      const cellsPerFixture = [];
      for (const fx of fixtures) {
        g.setFixture(fx.tag);
        cellsPerFixture.push(g.grid.querySelectorAll('[data-gallery-state]').length);
      }
      g.setFixture('imp-switch');
      g.setEnv({ theme: 'warm-paper', mode: 'dark', contrast: 'more', motion: 'slow', dir: 'rtl', density: 'comfortable', pointer: 'coarse', textScale: 2 });
      const html = document.documentElement;
      const envApplied = html.getAttribute('data-theme') === 'warm-paper'
        && html.style.colorScheme === 'dark'
        && html.getAttribute('data-contrast') === 'more'
        && html.style.getPropertyValue('--imp-motion-scale') === '4'
        && html.getAttribute('dir') === 'rtl'
        && html.getAttribute('data-density') === 'comfortable'
        && html.getAttribute('data-pointer') === 'coarse'
        && html.style.getPropertyValue('--imp-text-scale') === '2';
      await g.interrupt(10);
      g.dispose();
      const restoredAfterDispose = host.childElementCount === 0
        && html.getAttribute('data-theme') === 'default'
        && html.getAttribute('dir') === 'ltr'
        && html.style.getPropertyValue('--imp-motion-scale') === '';
      stage.replaceChildren();
      return { cellsPerFixture, envApplied, restoredAfterDispose };
    })()`);
    assert.deepEqual(galAndLegacy.cellsPerFixture, [9, 9, 9, 9, 9, 9]);
    assert.equal(galAndLegacy.envApplied, true);
    assert.equal(galAndLegacy.restoredAfterDispose, true);
  });

  it('R2 behavioral regressions: all 10 R1 P0/P1 defects + P2/P3 invariants verified in real Chromium', async () => {
    const cdp = harness!.cdp;

    const r2 = await cdp.eval<Record<string, unknown>>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const raf = () => new Promise((r) => requestAnimationFrame(r));
      const wait = (ms) => new Promise((r) => setTimeout(r, ms));
      let unhandled = 0;
      const onRej = () => { unhandled++; };
      window.addEventListener('unhandledrejection', onRej);

      // P0.1: <imp-field> wrapping undefined/lazy OR host-only defined custom element never loops queueMicrotask.
      const origQm = window.queueMicrotask;
      let qmLazy = 0, qmHost = 0;
      window.queueMicrotask = (fn) => { if (++qmLazy <= 25) origQm(fn); };
      const fLazy = document.createElement('imp-field'); fLazy.label = 'Lazy';
      fLazy.appendChild(document.createElement('imp-select-lazy-r2'));
      stage.appendChild(fLazy);
      await wait(10);
      window.queueMicrotask = origQm;
      customElements.define('imp-select-lazy-r2', class extends HTMLElement {
        connectedCallback() { const b = document.createElement('button'); b.type = 'button'; b.setAttribute('data-part', 'trigger'); this.appendChild(b); }
      });
      await wait(10);
      const lazyUpgraded = Boolean(fLazy.labelElement?.htmlFor) && fLazy.labelElement?.htmlFor === fLazy.querySelector('[data-part="trigger"]')?.id;

      customElements.define('imp-host-only-r2', class extends HTMLElement { connectedCallback() { this.tabIndex = 0; } });
      window.queueMicrotask = (fn) => { if (++qmHost <= 25) origQm(fn); };
      const fHost = document.createElement('imp-field'); fHost.label = 'Host';
      fHost.appendChild(document.createElement('imp-host-only-r2'));
      stage.appendChild(fHost);
      await wait(10);
      window.queueMicrotask = origQm;
      stage.replaceChildren();

      // P1.2: button.press (ui.select) cannot trigger clipboard copy; button.copy enforces ui.clipboard.
      let clipWrites = 0;
      const origClip = navigator.clipboard?.writeText;
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async () => { clipWrites++; } },
      });
      const cpBtn = document.createElement('imp-button'); cpBtn.copy = 'secret-token'; cpBtn.append('Copy');
      const plainBtn = document.createElement('imp-button'); plainBtn.append('Run');
      stage.append(cpBtn, plainBtn);
      const selCtx = { source: 'agent', manifest: { id: 'a', capabilities: ['ui.select'] } };
      const clipCtx = { source: 'agent', manifest: { id: 'a', capabilities: ['ui.clipboard'] } };
      const copyDenied = await window.__impDrivable.actOnDrivable({ ref: cpBtn.drivableRef, command: 'button.copy', args: {} }, selCtx);
      const pressCopy = await window.__impDrivable.actOnDrivable({ ref: cpBtn.drivableRef, command: 'button.press', args: {} }, selCtx);
      const writesAfterPress = clipWrites;
      const pressPlain = await window.__impDrivable.actOnDrivable({ ref: plainBtn.drivableRef, command: 'button.press', args: {} }, selCtx);
      const copyAllowed = await window.__impDrivable.actOnDrivable({ ref: cpBtn.drivableRef, command: 'button.copy', args: {} }, clipCtx);
      const writesAfterCopy = clipWrites;
      if (origClip) Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: origClip } });
      stage.replaceChildren();

      // P1.3(a & b): <imp-field> vertical/horizontal/action-slot layout + 0px error swap (with & without hint) + <imp-form> footer button.
      const col = document.createElement('div');
      col.style.cssText = 'display:flex;flex-direction:column;gap:12px;inline-size:320px';
      const f1 = document.createElement('imp-field'); f1.label = 'Email'; f1.hint = 'Work address';
      const act = document.createElement('imp-button'); act.variant = 'ghost'; act.size = 'sm'; act.setAttribute('data-slot', 'actions'); act.append('Help');
      const i1 = document.createElement('imp-input'); i1.name = 'email';
      f1.append(i1, act);
      const f2 = document.createElement('imp-field'); f2.label = 'Code';
      const i2 = document.createElement('imp-input'); i2.name = 'code';
      f2.appendChild(i2);
      const f3 = document.createElement('imp-field'); f3.label = 'Sibling';
      f3.appendChild(document.createElement('imp-input'));
      const fh = document.createElement('imp-field'); fh.orientation = 'horizontal'; fh.label = 'Host'; fh.hint = 'FQDN';
      const ih = document.createElement('imp-input'); fh.appendChild(ih);
      col.append(f1, f2, f3, fh); stage.appendChild(col);
      await raf();
      const lr = f1.labelElement.getBoundingClientRect(), ir = i1.getBoundingClientRect(), hr = f1.hintElement.getBoundingClientRect();
      const ar = act.getBoundingClientRect(), fr = f1.getBoundingClientRect();
      const vertOrderOk = lr.bottom <= ir.top + 0.5 && ir.bottom <= hr.top + 0.5
        && Math.abs(ir.width - fr.width) < 1 && ar.bottom <= ir.top + 0.5 && ar.left >= lr.right - 0.5;
      const vertDebug = { lT: lr.top, lB: lr.bottom, lR: lr.right, iT: ir.top, iB: ir.bottom, iW: ir.width, fW: fr.width, hT: hr.top, aT: ar.top, aB: ar.bottom, aL: ar.left };
      const hlr = fh.labelElement.getBoundingClientRect(), hir = ih.getBoundingClientRect(), hhr = fh.hintElement.getBoundingClientRect();
      const horizOrderOk = hir.left >= hlr.right - 0.5 && hhr.left >= hir.left - 0.5 && hhr.top >= hir.bottom - 0.5;
      const f1H0 = fr.height, f2H0 = f2.getBoundingClientRect().height, f3Top0 = f3.getBoundingClientRect().top, fhH0 = fh.getBoundingClientRect().height;
      f1.error = 'Required'; f2.error = 'Required'; fh.error = 'Required';
      await raf();
      const hintHiddenUnderErr = getComputedStyle(f1.hintElement).visibility === 'hidden' && getComputedStyle(f1.errorElement).visibility === 'visible';
      const errShiftPx = Math.max(
        Math.abs(f1.getBoundingClientRect().height - f1H0),
        Math.abs(f2.getBoundingClientRect().height - f2H0),
        Math.abs(f3.getBoundingClientRect().top - f3Top0),
        Math.abs(fh.getBoundingClientRect().height - fhH0),
      );
      f1.error = ''; f2.error = ''; fh.error = '';
      await raf();
      const clearShiftPx = Math.max(Math.abs(f1.getBoundingClientRect().height - f1H0), Math.abs(f3.getBoundingClientRect().top - f3Top0));
      const fForm = document.createElement('imp-form');
      const fFoot = document.createElement('imp-button'); fFoot.setAttribute('data-slot', 'footer'); fFoot.append('Save');
      fForm.appendChild(fFoot); stage.appendChild(fForm); await raf();
      const formFooterStyled = parseFloat(getComputedStyle(fFoot).paddingTop) >= 3;
      stage.replaceChildren();

      // P1.4: all 3 themes resolve distinct --imp-bg tokens and distinct rendered sRGB surfaces in both light and dark.
      const html = document.documentElement, themeTokens = new Set(), themeLightRgb = new Set(), themeDarkRgb = new Set();
      for (const t of ['default', 'warm-paper', 'terminal']) {
        html.setAttribute('data-theme', t);
        html.style.colorScheme = 'light';
        themeTokens.add(getComputedStyle(html).getPropertyValue('--imp-bg').trim());
        themeLightRgb.add(getComputedStyle(document.body).backgroundColor);
        html.style.colorScheme = 'dark';
        themeDarkRgb.add(getComputedStyle(document.body).backgroundColor);
      }
      html.setAttribute('data-theme', 'default'); html.style.colorScheme = 'light';

      // P1.5: <imp-field required> survives subsequent inp.value / cb.checked / sw.checked edits and releases cleanly.
      const rf1 = document.createElement('imp-field'); rf1.label = 'U'; rf1.required = true;
      const ri = document.createElement('imp-input'); ri.name = 'u'; rf1.appendChild(ri);
      const rf2 = document.createElement('imp-field'); rf2.label = 'C'; rf2.required = true;
      const rc = document.createElement('imp-checkbox'); rc.name = 'c'; rf2.appendChild(rc);
      const rf3 = document.createElement('imp-field'); rf3.label = 'S'; rf3.required = true;
      const rs = document.createElement('imp-switch'); rs.name = 's'; rf3.appendChild(rs);
      stage.append(rf1, rf2, rf3);
      ri.value = 'alice'; rc.checked = true; rs.checked = true;
      const reqKept = ri.inputElement.required && rc.inputElement.required && rs.controlElement.getAttribute('aria-required') === 'true';
      rf1.required = false; rf2.required = false; rf3.required = false;
      const reqReleased = !ri.inputElement.required && !rc.inputElement.required && !rs.controlElement.hasAttribute('aria-required');
      stage.replaceChildren();

      // P1.6: native <form>.reset() restores host + inner control + FormData (and never writes password value attr).
      const nf = document.createElement('form');
      const ni = document.createElement('imp-input'); ni.name = 'u'; ni.setAttribute('value', 'alice');
      const np = document.createElement('imp-input'); np.type = 'password'; np.name = 'pw'; np.defaultValue = 's3cr3t'; np.value = 's3cr3t';
      const nc = document.createElement('imp-checkbox'); nc.name = 'ok'; nc.checked = true;
      const ns = document.createElement('imp-switch'); ns.name = 'sw'; ns.checked = true;
      nf.append(ni, np, nc, ns); stage.appendChild(nf);
      ni.value = 'bob'; np.value = 'changed'; np.toggleReveal(true); nc.checked = false; nc.indeterminate = true; ns.checked = false;
      nf.reset();
      await Promise.resolve();
      const fd = Object.fromEntries(new FormData(nf).entries());
      const nativeResetOk = ni.value === 'alice' && ni.inputElement.value === 'alice'
        && np.value === 's3cr3t' && np.inputElement.value === 's3cr3t' && !np.revealed && !np.hasAttribute('value') && !np.inputElement.hasAttribute('value')
        && nc.checked && nc.inputElement.checked && !nc.indeterminate && !nc.inputElement.indeterminate
        && ns.checked && fd.u === 'alice' && fd.pw === 's3cr3t' && fd.ok === 'on' && fd.sw === 'on';
      stage.replaceChildren();

      // P1.8 + P2.6: <imp-switch> pointercancel & lostpointercapture never leave sticky #suppressClick.
      const sf = document.createElement('imp-field'); sf.label = 'Notify';
      const sw = document.createElement('imp-switch'); sf.appendChild(sw); stage.appendChild(sf);
      await Promise.resolve();
      const sb = sw.controlElement;
      sb.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0, pointerId: 7, clientX: 10 }));
      sb.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 7, clientX: 22 }));
      sb.dispatchEvent(new PointerEvent('pointercancel', { bubbles: true, isPrimary: true, pointerId: 7, clientX: 22 }));
      sf.labelElement.click();
      const afterCancelLabelClick = sw.checked;
      sb.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, button: 0, pointerId: 8, clientX: 20 }));
      sb.dispatchEvent(new PointerEvent('lostpointercapture', { bubbles: true, isPrimary: true, pointerId: 8 }));
      sb.click();
      const afterLostCapClick = !sw.checked;
      stage.replaceChildren();

      // P1.9: cloneNode(true) adopts existing [data-part] nodes without duplication and keeps <label for> bound to live input.
      const cf = document.createElement('imp-field'); cf.label = 'Clone';
      const ci = document.createElement('imp-input'); ci.value = 'v'; ci.clearable = true; cf.appendChild(ci);
      const cb0 = document.createElement('imp-button'); cb0.append('Go');
      const cc0 = document.createElement('imp-checkbox'); cc0.checked = true; cc0.append('Yes');
      const cs0 = document.createElement('imp-switch'); cs0.checked = true; cs0.append('On');
      stage.append(cf, cb0, cc0, cs0);
      const cfC = cf.cloneNode(true), cbC = cb0.cloneNode(true), ccC = cc0.cloneNode(true), csC = cs0.cloneNode(true);
      stage.append(cfC, cbC, ccC, csC);
      const ciC = cfC.querySelector('imp-input');
      const cloneOk = cfC.querySelectorAll('[data-part="control"]').length === 1
        && cfC.querySelectorAll('[data-part="clear"]').length === 1
        && cfC.querySelectorAll('[data-part="reveal"]').length === 1
        && cfC.labelElement.control === ciC.inputElement && ciC.inputElement.id !== ci.inputElement.id
        && cbC.querySelectorAll('[data-part="overlay"]').length === 1
        && ccC.querySelectorAll('[data-part="control"]').length === 1 && ccC.querySelectorAll('[data-part="box"]').length === 1
        && csC.querySelectorAll('[data-part="control"]').length === 1 && csC.querySelectorAll('[data-part="form-value"]').length === 1;
      stage.replaceChildren();

      // P1.10(a,b,c,d) + P2.4: <imp-form> async validation races, single keystroke call, IME safety, busy disconnect reset, Object.hasOwn & step="any".
      const mkForm = (mode) => {
        const fm = document.createElement('imp-form'); fm.validateOn = mode;
        const inp = document.createElement('imp-input'); inp.name = 'slug'; inp.value = 'good';
        fm.appendChild(inp); stage.appendChild(fm); return { fm, inp };
      };
      const typeVal = (inp, v) => { inp.inputElement.value = v; inp.inputElement.dispatchEvent(new InputEvent('input', { bubbles: true })); };

      // 10a: edit during pending validateOn="submit" aborts validator and prevents unvalidated submit.
      let r10a, sig10a, sub10a = null;
      const a = mkForm('submit');
      a.fm.validator = (_v, { signal }) => { sig10a = signal; return new Promise((r) => { r10a = r; }); };
      a.fm.onSubmit = (v) => { sub10a = v; };
      const p10a = a.fm.requestSubmit();
      typeVal(a.inp, 'bad');
      r10a({});
      const ok10a = await p10a;
      const race10aOk = sig10a.aborted && !ok10a && sub10a === null;

      // 10b: focusout during pending submit validation (validateOn="blur") does NOT cancel requestSubmit().
      let r10b, sub10b = 0;
      const b = mkForm('blur');
      b.fm.validator = () => new Promise((r) => { r10b = r; });
      b.fm.onSubmit = () => { sub10b++; };
      const p10b = b.fm.requestSubmit();
      b.inp.inputElement.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
      r10b({});
      const ok10b = await p10b;
      const race10bOk = ok10b && sub10b === 1;

      // 10c: single validator call per keystroke + 0 mid-IME calls.
      let calls10c = 0;
      const c = mkForm('change');
      c.fm.validator = () => { calls10c++; return {}; };
      typeVal(c.inp, 'x');
      const singleKeyCalls = calls10c;
      c.inp.inputElement.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      c.inp.inputElement.value = 'xに';
      c.inp.inputElement.dispatchEvent(new InputEvent('input', { bubbles: true, isComposing: true }));
      const midImeCalls = calls10c;
      c.inp.inputElement.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: 'xに' }));
      const postImeCalls = calls10c;

      // 10d: re-submit after edit supersedes slow non-abort-aware validator without waiting; double-submit w/o edit stays locked.
      const resolvers10d = [], subs10d = [];
      const d = mkForm('submit');
      d.fm.validator = () => new Promise((r) => resolvers10d.push(r));
      d.fm.onSubmit = (v) => { subs10d.push(v.slug); };
      const p10d1 = d.fm.requestSubmit();
      const dupLocked = !(await d.fm.requestSubmit());
      typeVal(d.inp, 'fast');
      const p10d2 = d.fm.requestSubmit();
      resolvers10d[1]({});
      const ok10d2 = await p10d2;
      resolvers10d[0]({});
      const ok10d1 = await p10d1;
      const race10dOk = dupLocked && ok10d2 && !ok10d1 && subs10d.length === 1 && subs10d[0] === 'fast';

      // P2.4: disconnect mid-onSubmit resets busy & restores owned disabled; Object.hasOwn & step="any" + caught blur rejection.
      let finishSub;
      const e = mkForm('blur');
      const sbBtn = document.createElement('imp-button'); sbBtn.type = 'submit'; sbBtn.append('Save'); e.fm.appendChild(sbBtn);
      e.fm.onSubmit = () => new Promise((r) => { finishSub = r; });
      const pSub = e.fm.requestSubmit();
      await Promise.resolve();
      const busyMid = e.fm.busy && sbBtn.disabled;
      e.fm.remove();
      finishSub();
      await pSub;
      stage.appendChild(e.fm);
      const busyClearedAfterReconnect = !e.fm.busy && !sbBtn.disabled;
      e.fm.validator = async () => { throw new Error('boom'); };
      e.inp.inputElement.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
      await wait(10);

      const sf2 = document.createElement('imp-form');
      sf2.schema = { type: 'object', properties: { ratio: { type: 'number' }, toString: { type: 'string' } } };
      stage.appendChild(sf2);
      sf2.values = { ratio: 0.5 };
      const ratioInp = sf2.querySelector('imp-input[name="ratio"]');
      const strInp = sf2.querySelector('imp-input[name="toString"]');
      const formP2Ok = busyMid && busyClearedAfterReconnect && ratioInp.inputElement.step === 'any'
        && ratioInp.inputElement.validity.valid && strInp.value === '';
      stage.replaceChildren();

      // P2.1 + P2.3 + P2.7: button loading 120ms no blank flash; disconnected password scrub + slot btn focus + IME non-prevented Enter; mixed v2+legacy.
      const lb = document.createElement('imp-button'); lb.append('Deploy'); stage.appendChild(lb);
      lb.loading = true;
      await wait(25);
      const alphaAt25ms = window.__tierA.parseRgba(getComputedStyle(lb).color)[3];
      const spinAt25ms = parseFloat(getComputedStyle(lb.querySelector('[data-part="spinner"]')).opacity);
      await wait(240);
      const alphaAfterDelay = window.__tierA.parseRgba(getComputedStyle(lb).color)[3];
      const spinAfterDelay = parseFloat(getComputedStyle(lb.querySelector('[data-part="spinner"]')).opacity);
      const loadingNoFlash = alphaAt25ms > 0.8 && spinAt25ms < 0.05 && alphaAfterDelay < 0.05 && spinAfterDelay > 0.9;

      const discPw = document.createElement('imp-input');
      discPw.setAttribute('value', 'top-secret');
      discPw.setAttribute('type', 'password');
      const discScrubbed = !discPw.hasAttribute('value') && discPw.value === 'top-secret';
      const slotBtn = document.createElement('button'); slotBtn.type = 'button'; slotBtn.setAttribute('data-slot', 'trailing'); slotBtn.textContent = '?';
      const slotInp = document.createElement('imp-input'); slotInp.appendChild(slotBtn); stage.appendChild(slotInp);
      slotBtn.focus();
      slotBtn.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
      await raf();
      const slotFocusKept = document.activeElement === slotBtn;
      let bubbledIme = false;
      stage.addEventListener('keydown', () => { bubbledIme = true; }, { once: true });
      slotInp.inputElement.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      const imeEv = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true, isComposing: true });
      slotInp.inputElement.dispatchEvent(imeEv);
      const imeNotPrevented = !imeEv.defaultPrevented && !bubbledIme;
      slotInp.inputElement.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));

      // P2.2 + P3.1: element.ts reflects attr BEFORE signal write so sync effects see host attr; whitespace error clears aria-invalid.
      const elMod = await import('/components/element.js');
      let attrVisibleInEffect = false;
      class ImpSyncProbeR2 extends elMod.ImpElement {
        static props = Object.freeze({ active: { kind: 'boolean' } });
        setup() { this.effect(() => { if (this.active) attrVisibleInEffect = this.hasAttribute('active'); }); }
      }
      elMod.defineComponent('imp-sync-probe-r2', ImpSyncProbeR2);
      const probe = document.createElement('imp-sync-probe-r2'); stage.appendChild(probe);
      probe.active = true;
      const syncF = document.createElement('imp-field'); syncF.label = 'Sync'; syncF.error = '   ';
      const syncI = document.createElement('imp-input'); syncI.invalid = true; syncF.appendChild(syncI); stage.appendChild(syncF);
      syncI.invalid = false;
      const sawAttrInSyncEffect = attrVisibleInEffect && !syncF.hasAttribute('data-invalid') && !syncI.inputElement.hasAttribute('aria-invalid');

      // P2.7: craft_tier_a once-listener removeEventListener detaches actual wrapper without firing or miscounting.
      const tr = window.__tierA.tracker, bOnce = tr.listeners;
      let onceFired = 0;
      const onceHost = document.createElement('div'), onceFn = () => { onceFired++; };
      onceHost.addEventListener('x', onceFn, { once: true });
      onceHost.removeEventListener('x', onceFn);
      onceHost.dispatchEvent(new Event('x'));
      const onceDetachOk = onceFired === 0 && tr.listeners === bOnce;

      // R3 regressions: (1) JsonSchema enum <imp-select> (0 raw <select>) + native <input> inside ancestor [data-part="body"],
      // (2) <imp-input> padding pointerdown inside [tabindex="-1"] pane + disconnected .type='password' scrub,
      // (3) sync-validate 1-microtask edit cancels #submitValSeq.
      const enumForm = document.createElement('imp-form'); enumForm.validateOn = 'change';
      enumForm.schema = { type: 'object', properties: { tier: { type: 'string', description: 'Pick tier', enum: ['dev', 'prod'] } }, required: ['tier'] };
      let enumChanges = 0, enumValCalls = 0;
      enumForm.addEventListener('imp-change', (e) => { if (e.target === enumForm) enumChanges++; });
      enumForm.validator = () => { enumValCalls++; return {}; };
      stage.appendChild(enumForm);
      await Promise.resolve();
      const enumSel = enumForm.querySelector('imp-select[name="tier"]');
      const enumField = enumSel.closest('imp-field');
      enumField.error = 'Required';
      enumSel.show();
      const keptFieldAria = enumSel.triggerElement.getAttribute('aria-invalid') === 'true'
        && (enumSel.triggerElement.getAttribute('aria-describedby') || '').includes(enumField.errorElement.id);
      enumSel.hide();
      enumSel.selectValue('prod');
      await Promise.resolve();
      const enumSelectOk = !enumForm.querySelector('select') && keptFieldAria && enumForm.dirty && enumChanges === 1 && enumValCalls === 1 && enumForm.values.tier === 'prod';

      const bodyWrap = document.createElement('div'); bodyWrap.setAttribute('data-part', 'body');
      const nestedFm = document.createElement('imp-form'); nestedFm.validateOn = 'submit';
      const natIn = document.createElement('input'); natIn.name = 'q'; natIn.value = 'a';
      nestedFm.appendChild(natIn); bodyWrap.appendChild(nestedFm); stage.appendChild(bodyWrap);
      let nestedSubs = 0; nestedFm.onSubmit = () => { nestedSubs++; };
      const pSyncSub = nestedFm.requestSubmit();
      natIn.value = 'b'; natIn.dispatchEvent(new InputEvent('input', { bubbles: true }));
      const syncSubOk = await pSyncSub;
      const nestedNativeOk = nestedFm.dirty && !syncSubOk && nestedSubs === 0;

      const pane = document.createElement('div'); pane.tabIndex = -1;
      const paneInp = document.createElement('imp-input'); pane.appendChild(paneInp); stage.appendChild(pane);
      pane.focus();
      paneInp.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
      await raf();
      const inputInTabindexPaneFocused = document.activeElement === paneInp.inputElement;

      const discPwProp = document.createElement('imp-input');
      discPwProp.setAttribute('value', 'prop-secret');
      discPwProp.type = 'password';
      const discPwPropScrubbed = !discPwProp.hasAttribute('value') && discPwProp.value === 'prop-secret';

      const r3Ok = enumSelectOk && nestedNativeOk && inputInTabindexPaneFocused && discPwPropScrubbed;
      stage.replaceChildren();
      window.removeEventListener('unhandledrejection', onRej);

      return {
        qmLazy, lazyUpgraded, qmHost,
        copyDenied: copyDenied.ok === false && copyDenied.code === 'E_CAP_DENIED',
        pressCopyBlocked: pressCopy.ok === true && pressCopy.value === false && writesAfterPress === 0,
        pressPlainOk: pressPlain.ok === true && pressPlain.value === true,
        copyAllowedOk: copyAllowed.ok === true && copyAllowed.value === true && writesAfterCopy === 1,
        vertOrderOk, vertDebug, horizOrderOk, hintHiddenUnderErr, errShiftPx, clearShiftPx, formFooterStyled,
        distinctThemes: themeTokens.size === 3 && themeLightRgb.size === 3 && themeDarkRgb.size === 3,
        reqKept, reqReleased, nativeResetOk,
        afterCancelLabelClick, afterLostCapClick, cloneOk,
        race10aOk, race10bOk, singleKeyCalls, midImeCalls, postImeCalls, race10dOk, formP2Ok,
        loadingNoFlash, discScrubbed, slotFocusKept, imeNotPrevented, sawAttrInSyncEffect, onceDetachOk, r3Ok, unhandled,
      };
    })()`);

    assert.equal(r2['qmLazy'], 0);
    assert.equal(r2['lazyUpgraded'], true);
    assert.equal(r2['qmHost'], 1);
    assert.equal(r2['copyDenied'], true);
    assert.equal(r2['pressCopyBlocked'], true);
    assert.equal(r2['pressPlainOk'], true);
    assert.equal(r2['copyAllowedOk'], true);
    assert.equal(r2['vertOrderOk'], true, JSON.stringify(r2['vertDebug']));
    assert.equal(r2['horizOrderOk'], true);
    assert.equal(r2['hintHiddenUnderErr'], true);
    assert.ok((r2['errShiftPx'] as number) < 0.5, `expected <0.5px error shift, got ${String(r2['errShiftPx'])}`);
    assert.ok((r2['clearShiftPx'] as number) < 0.5, `expected <0.5px clear shift, got ${String(r2['clearShiftPx'])}`);
    assert.equal(r2['formFooterStyled'], true);
    assert.equal(r2['distinctThemes'], true);
    assert.equal(r2['reqKept'], true);
    assert.equal(r2['reqReleased'], true);
    assert.equal(r2['nativeResetOk'], true);
    assert.equal(r2['afterCancelLabelClick'], true);
    assert.equal(r2['afterLostCapClick'], true);
    assert.equal(r2['cloneOk'], true);
    assert.equal(r2['race10aOk'], true);
    assert.equal(r2['race10bOk'], true);
    assert.equal(r2['singleKeyCalls'], 1);
    assert.equal(r2['midImeCalls'], 1);
    assert.equal(r2['postImeCalls'], 2);
    assert.equal(r2['race10dOk'], true);
    assert.equal(r2['formP2Ok'], true);
    assert.equal(r2['loadingNoFlash'], true);
    assert.equal(r2['discScrubbed'], true);
    assert.equal(r2['slotFocusKept'], true);
    assert.equal(r2['imeNotPrevented'], true);
    assert.equal(r2['sawAttrInSyncEffect'], true);
    assert.equal(r2['onceDetachOk'], true);
    assert.equal(r2['r3Ok'], true);
    assert.equal(r2['unhandled'], 0);

    // P1.7: real Chromium Accessibility.getFullAXTree names for standalone + mutated + field-wrapped checkbox & switch.
    await cdp.eval<void>(`(() => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const cb = document.createElement('imp-checkbox'); cb.id = 'ax-cb'; cb.append('Persist audit log');
      const sw = document.createElement('imp-switch'); sw.id = 'ax-sw'; sw.append('Live stream');
      const fl = document.createElement('imp-field'); fl.label = 'Field opt-in';
      const fcb = document.createElement('imp-checkbox'); fl.appendChild(fcb);
      stage.append(cb, sw, fl);
    })()`);
    await cdp.send('Accessibility.enable');
    type AxNode = { role?: { value?: string }; name?: { value?: string } };
    const readAx = async (): Promise<Array<{ role: string; name: string }>> => {
      const tree = await cdp.send<{ nodes: AxNode[] }>('Accessibility.getFullAXTree');
      return tree.nodes
        .filter((n) => n.role?.value === 'checkbox' || n.role?.value === 'switch')
        .map((n) => ({ role: n.role?.value ?? '', name: n.name?.value ?? '' }));
    };
    assert.deepEqual(await readAx(), [
      { role: 'checkbox', name: 'Persist audit log' },
      { role: 'switch', name: 'Live stream' },
      { role: 'checkbox', name: 'Field opt-in' },
    ]);
    await cdp.eval<void>(`(() => {
      const cb = document.getElementById('ax-cb'), sw = document.getElementById('ax-sw');
      cb.lastChild.textContent = 'Keep history'; sw.childNodes[1].textContent = 'Auto sync';
    })()`);
    assert.deepEqual(await readAx(), [
      { role: 'checkbox', name: 'Keep history' },
      { role: 'switch', name: 'Auto sync' },
      { role: 'checkbox', name: 'Field opt-in' },
    ]);

    // P2.5: under coarse pointer, <imp-checkbox> control is >= 44x44px AND does not cover inline <a href> in label.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    const coarseCb = await cdp.eval<{ ctlW: number; ctlH: number; linkHit: boolean }>(`(async () => {
      const stage = document.getElementById('stage'); stage.replaceChildren();
      const cb = document.createElement('imp-checkbox');
      const link = document.createElement('a'); link.href = '#terms'; link.textContent = 'Terms of Service';
      cb.append('I agree to the repository ', link);
      stage.appendChild(cb);
      await new Promise((r) => requestAnimationFrame(r));
      const cr = cb.inputElement.getBoundingClientRect(), lr = link.getBoundingClientRect();
      const hit = document.elementFromPoint(lr.left + lr.width * 0.75, lr.top + lr.height * 0.5);
      stage.replaceChildren();
      return { ctlW: cr.width, ctlH: cr.height, linkHit: hit === link };
    })()`);
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Emulation.clearDeviceMetricsOverride');
    assert.ok(coarseCb.ctlW >= 43.5 && coarseCb.ctlH >= 43.5, `coarse ctl ${coarseCb.ctlW}x${coarseCb.ctlH}`);
    assert.equal(coarseCb.linkHit, true);
  });

  it('F6: disabled primary (all tones) & danger <imp-button> contrast >= 4.5:1 across 4 themes, forced-colors, loading+disabled & 0px shift', async () => {
    const cdp = harness!.cdp;

    // EC1: All 4 themes x light/dark x normal/more x surface-1/surface-2 across primary (all tones) + danger,
    // plus visual distinction from enabled primary/danger/secondary/outline and sanity check on disabled non-filled variants.
    const ec1 = await cdp.eval<{
      checked: number;
      minNormalRatio: number;
      minMoreRatio: number;
      minOtherDisabledRatio: number;
      failures: string[];
    }>(`(async () => {
      const { parseRgba, blend, effectiveBg } = window.__tierA;
      const lin = (c) => (c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4));
      const lum = (c) => 0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2]);
      const wcag = (a, b) => {
        const l1 = lum(a), l2 = lum(b);
        return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
      };
      const effectiveTextContrast = (el) => {
        const cs = getComputedStyle(el);
        const op = Math.min(1, Math.max(0, parseFloat(cs.opacity || '1')));
        const parentBg = effectiveBg(el, true);
        const selfBg = parseRgba(cs.backgroundColor);
        const selfFg = parseRgba(cs.color);
        const bgRendered = blend([selfBg[0], selfBg[1], selfBg[2], selfBg[3] * op], parentBg);
        const fgInGroup = blend(selfFg, selfBg);
        const fgRendered = blend([fgInGroup[0], fgInGroup[1], fgInGroup[2], fgInGroup[3] * op], parentBg);
        return wcag(fgRendered, bgRendered);
      };
      const stage = document.getElementById('stage'), html = document.documentElement;
      const themes = ['default', 'warm-paper', 'terminal', 'terminal-one-dark'];
      const cases = [
        { variant: 'primary', tone: 'neutral', label: 'primary' },
        { variant: 'primary', tone: 'ok', label: 'primary[ok]' },
        { variant: 'primary', tone: 'warn', label: 'primary[warn]' },
        { variant: 'primary', tone: 'danger', label: 'primary[danger]' },
        { variant: 'primary', tone: 'info', label: 'primary[info]' },
        { variant: 'danger', tone: 'neutral', label: 'danger' },
      ];
      const failures = [];
      let checked = 0, minNormalRatio = Infinity, minMoreRatio = Infinity, minOtherDisabledRatio = Infinity;
      for (const theme of themes) {
        for (const mode of ['light', 'dark']) {
          for (const c of ['normal', 'more']) {
            html.setAttribute('data-theme', theme);
            html.setAttribute('data-contrast', c);
            html.style.colorScheme = mode;
            for (const surf of ['var(--imp-surface-1)', 'var(--imp-surface-2)']) {
              stage.replaceChildren();
              const wrap = document.createElement('div');
              wrap.style.background = surf;
              wrap.style.padding = '12px';
              wrap.style.display = 'flex';
              wrap.style.gap = '8px';
              const mk = (variant, tone, disabled, text) => {
                const b = document.createElement('imp-button');
                b.variant = variant;
                if (tone && tone !== 'neutral') b.tone = tone;
                b.disabled = disabled;
                b.textContent = text;
                wrap.appendChild(b);
                return b;
              };
              const enPrimary = mk('primary', 'neutral', false, 'En Primary');
              const enDanger = mk('danger', 'neutral', false, 'En Danger');
              const enSecondary = mk('secondary', 'neutral', false, 'En Secondary');
              const enOutline = mk('outline', 'neutral', false, 'En Outline');
              const disFilled = cases.map((k) => ({ ...k, el: mk(k.variant, k.tone, true, k.label) }));
              const disOther = ['secondary', 'outline', 'ghost'].map((v) => ({ v, el: mk(v, 'neutral', true, v) }));
              stage.appendChild(wrap);
              await new Promise((r) => requestAnimationFrame(r));

              const sPri = getComputedStyle(enPrimary);
              const sDan = getComputedStyle(enDanger);
              const sSec = getComputedStyle(enSecondary);
              const sOut = getComputedStyle(enOutline);
              const minReq = c === 'more' ? 7.0 : 4.5;
              const tag = theme + '/' + mode + '/' + c + '@' + surf;

              for (const item of disFilled) {
                const cs = getComputedStyle(item.el);
                const op = parseFloat(cs.opacity);
                const ratio = effectiveTextContrast(item.el);
                checked++;
                if (c === 'normal') minNormalRatio = Math.min(minNormalRatio, ratio);
                else minMoreRatio = Math.min(minMoreRatio, ratio);
                if (Math.abs(op - 1) > 0.001) failures.push(tag + ' ' + item.label + ' opacity=' + cs.opacity);
                if (cs.pointerEvents !== 'none' || cs.cursor !== 'not-allowed') {
                  failures.push(tag + ' ' + item.label + ' interaction=' + cs.pointerEvents + '/' + cs.cursor);
                }
                if (cs.boxShadow !== 'none') failures.push(tag + ' ' + item.label + ' shadow=' + cs.boxShadow);
                if (ratio + 0.02 < minReq) failures.push(tag + ' ' + item.label + ' ratio=' + ratio.toFixed(2) + ' < ' + minReq);
                // Distinct from enabled primary, danger, secondary, outline.
                if (cs.backgroundColor === sPri.backgroundColor) failures.push(tag + ' ' + item.label + ' matches enabled primary bg');
                if (cs.backgroundColor === sDan.backgroundColor) failures.push(tag + ' ' + item.label + ' matches enabled danger bg');
                if (cs.backgroundColor === sSec.backgroundColor && cs.color === sSec.color && cs.borderTopColor === sSec.borderTopColor) {
                  failures.push(tag + ' ' + item.label + ' indistinguishable from enabled secondary');
                }
                if (cs.color === sSec.color) failures.push(tag + ' ' + item.label + ' fg matches enabled secondary fg');
                if (cs.backgroundColor === sOut.backgroundColor) failures.push(tag + ' ' + item.label + ' bg matches enabled outline bg');
                if (cs.borderTopColor === sSec.borderTopColor) failures.push(tag + ' ' + item.label + ' border matches enabled secondary border');
              }

              for (const item of disOther) {
                const ratio = effectiveTextContrast(item.el);
                minOtherDisabledRatio = Math.min(minOtherDisabledRatio, ratio);
              }
            }
          }
        }
      }
      stage.replaceChildren();
      html.setAttribute('data-theme', 'default');
      html.setAttribute('data-contrast', 'normal');
      html.style.colorScheme = 'light';
      return { checked, minNormalRatio, minMoreRatio, minOtherDisabledRatio, failures };
    })()`);
    assert.equal(ec1.checked, 192);
    assert.deepEqual(ec1.failures, [], `EC1 failures: ${ec1.failures.slice(0, 12).join('; ')}`);
    assert.ok(ec1.minNormalRatio >= 4.48, `min normal ratio ${ec1.minNormalRatio}`);
    assert.ok(ec1.minMoreRatio >= 6.98, `min contrast=more ratio ${ec1.minMoreRatio}`);

    // EC2: forced-colors: active preserves ButtonFace bg + GrayText color/border on disabled primary & danger.
    await cdp.setMedia([{ name: 'forced-colors', value: 'active' }]);
    const ec2 = await cdp.eval<{ failures: string[] }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const ref = document.createElement('div');
      ref.style.forcedColorAdjust = 'none';
      ref.style.backgroundColor = 'ButtonFace';
      ref.style.color = 'GrayText';
      ref.style.border = '1px solid GrayText';
      const refHi = document.createElement('div');
      refHi.style.forcedColorAdjust = 'none';
      refHi.style.backgroundColor = 'Highlight';
      refHi.style.color = 'HighlightText';
      const enPri = document.createElement('imp-button'); enPri.variant = 'primary'; enPri.textContent = 'En';
      const disPri = document.createElement('imp-button'); disPri.variant = 'primary'; disPri.disabled = true; disPri.textContent = 'Dis Pri';
      const disPriDangerTone = document.createElement('imp-button'); disPriDangerTone.variant = 'primary'; disPriDangerTone.tone = 'danger'; disPriDangerTone.disabled = true; disPriDangerTone.textContent = 'Dis Pri Tone';
      const disDan = document.createElement('imp-button'); disDan.variant = 'danger'; disDan.disabled = true; disDan.textContent = 'Dis Dan';
      stage.append(ref, refHi, enPri, disPri, disPriDangerTone, disDan);
      await new Promise((r) => requestAnimationFrame(r));
      const rc = getComputedStyle(ref);
      const hc = getComputedStyle(refHi);
      const failures = [];
      const check = (name, el) => {
        const cs = getComputedStyle(el);
        if (cs.opacity !== '1') failures.push(name + ' opacity=' + cs.opacity);
        if (cs.backgroundColor !== rc.backgroundColor) failures.push(name + ' bg=' + cs.backgroundColor + ' != ButtonFace(' + rc.backgroundColor + ')');
        if (cs.color !== rc.color) failures.push(name + ' fg=' + cs.color + ' != GrayText(' + rc.color + ')');
        if (cs.borderTopColor !== rc.borderTopColor) failures.push(name + ' bd=' + cs.borderTopColor + ' != GrayText(' + rc.borderTopColor + ')');
      };
      check('disPri', disPri);
      check('disPriDangerTone', disPriDangerTone);
      check('disDan', disDan);
      const ep = getComputedStyle(enPri);
      if (ep.backgroundColor !== hc.backgroundColor || ep.color !== hc.color) {
        failures.push('enPri not Highlight/HighlightText');
      }
      stage.replaceChildren();
      return { failures };
    })()`);
    await cdp.setMedia([{ name: 'forced-colors', value: 'none' }]);
    assert.deepEqual(ec2.failures, [], `EC2 forced-colors failures: ${ec2.failures.join('; ')}`);

    // EC3: 0px shift on disabled toggle, click/keyboard/drivable blocked, loading+disabled & data-copied+disabled preserve transparent label + visible overlay.
    const ec3 = await cdp.eval<{
      maxDw: number;
      maxDh: number;
      actions: number;
      loadingOk: boolean;
      copiedOk: boolean;
      failures: string[];
    }>(`(async () => {
      const { effectiveBg, contrast } = window.__tierA;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      let actions = 0;
      const failures = [];
      let maxDw = 0, maxDh = 0;
      const btns = [
        ['primary', 'neutral', 'Join space'],
        ['primary', 'ok', 'Confirm'],
        ['danger', 'neutral', 'Remove'],
      ].map(([variant, tone, label]) => {
        const b = document.createElement('imp-button');
        b.variant = variant;
        if (tone !== 'neutral') b.tone = tone;
        b.textContent = label;
        b.addEventListener('imp-action', () => actions++);
        stage.appendChild(b);
        return b;
      });
      await new Promise((r) => requestAnimationFrame(r));
      const bases = btns.map((b) => b.getBoundingClientRect());
      for (let i = 0; i < btns.length; i++) {
        const b = btns[i];
        b.disabled = true;
        await new Promise((r) => requestAnimationFrame(r));
        const r = b.getBoundingClientRect();
        maxDw = Math.max(maxDw, Math.abs(r.width - bases[i].width));
        maxDh = Math.max(maxDh, Math.abs(r.height - bases[i].height));
        b.click();
        b.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        b.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
        await window.__actDrivable(b.drivableRef, 'button.press');
      }

      // loading + disabled with data-loading-shown: label stays color:transparent, spinner overlay visible & >= 4.5:1.
      const lp = btns[0];
      lp.loading = true;
      lp.setAttribute('data-loading-shown', '');
      await new Promise((r) => requestAnimationFrame(r));
      const ov = lp.querySelector('[data-part="overlay"]');
      for (const anim of ov.getAnimations()) anim.finish();
      const sp = lp.querySelector('[data-part="spinner"]');
      for (const anim of sp.getAnimations()) {
        if (anim.animationName === 'imp-button-reveal') anim.finish();
      }
      const lpCs = getComputedStyle(lp);
      const ovCs = getComputedStyle(ov);
      const spCs = getComputedStyle(sp);
      const ovRatio = contrast(ovCs.color, effectiveBg(lp, false));
      const lpRect = lp.getBoundingClientRect();
      maxDw = Math.max(maxDw, Math.abs(lpRect.width - bases[0].width));
      maxDh = Math.max(maxDh, Math.abs(lpRect.height - bases[0].height));
      const loadingOk = lpCs.opacity === '1'
        && (lpCs.color === 'rgba(0, 0, 0, 0)' || lpCs.color === 'transparent')
        && ovCs.opacity === '1'
        && spCs.opacity === '1'
        && ovRatio >= 4.48;
      if (!loadingOk) failures.push('loading+disabled: color=' + lpCs.color + ' op=' + lpCs.opacity + ' ovOp=' + ovCs.opacity + ' spOp=' + spCs.opacity + ' ovRatio=' + ovRatio.toFixed(2));
      lp.loading = false;
      lp.removeAttribute('data-loading-shown');

      // data-copied + disabled: label stays color:transparent, check overlay visible.
      const dp = btns[2];
      dp.setAttribute('data-copied', '');
      await new Promise((r) => requestAnimationFrame(r));
      const dOv = dp.querySelector('[data-part="overlay"]');
      for (const anim of dOv.getAnimations()) anim.finish();
      const dChk = dp.querySelector('[data-part="check"]');
      const dpCs = getComputedStyle(dp);
      const copiedOk = dpCs.opacity === '1'
        && (dpCs.color === 'rgba(0, 0, 0, 0)' || dpCs.color === 'transparent')
        && getComputedStyle(dOv).opacity === '1'
        && getComputedStyle(dChk).opacity === '1';
      if (!copiedOk) failures.push('copied+disabled: color=' + dpCs.color + ' op=' + dpCs.opacity + ' ovOp=' + getComputedStyle(dOv).opacity + ' chkOp=' + getComputedStyle(dChk).opacity);

      stage.replaceChildren();
      return { maxDw, maxDh, actions, loadingOk, copiedOk, failures };
    })()`);
    assert.deepEqual(ec3.failures, []);
    assert.ok(ec3.maxDw < 0.5 && ec3.maxDh < 0.5, `shift dw=${ec3.maxDw} dh=${ec3.maxDh}`);
    assert.equal(ec3.actions, 0);
    assert.equal(ec3.loadingOk, true);
    assert.equal(ec3.copiedOk, true);
  });
});
