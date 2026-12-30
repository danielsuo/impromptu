/**
 * Live headless Chrome CDP verification for lazy `<imp-diff-view>`:
 * - Unified/split layout, `< 1024 px` auto-collapse preserving desktop preference,
 *   zero outer overflow at `375x812`, `443x862`, `1024x768`, `1440x900`, and `isInHorizontalScroller`
 * - Intra-line `<ins>`/`<del>` highlights, `> 2,000` char & `< 0.25` similarity skips,
 *   syntax highlighting (TS/C/Lean), `wrap`, `ignore-whitespace`, `show-blame`, empty slot
 * - Clean copy (both `Selection.toString()` and `copy` event, unified & split) excluding
 *   gutter line numbers, blame, and `+`/`-` glyphs
 * - Expandable context gaps (`+20 above`, `+20 below`, `Expand all`, `contextAvailable = false`),
 *   line/range/hunk selection & comment events, keyboard navigation & ARIA, overlay/editable guards
 * - Live update DOM stability (scroll offset, focus, and keyed draft `<textarea>` preserved)
 * - 4,096 B line truncation with `Show full line` (incl. 128 KiB cap & server-truncated lines)
 * - 1,000-line `createVirtualizer` virtualization + pinned focused inline annotation
 * - `attachDrivable` WebMCP commands (with undo) + gallery fixture mount
 * - Tier-A craft audit (focus ring, coarse `>= 44x44px`, RTL, reduced-motion, forced-colors,
 *   50x zero-leak mount/unmount) + 16-cell contrast sweep (4 themes x light/dark x normal/more)
 */

import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import {
  type CdpHarness,
  auditTierAComponent,
  findChromeBin,
  launchTierAHarness,
} from './craft_tier_a.ts';

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const ALL_THEMES = ['default', 'warm-paper', 'terminal', 'terminal-one-dark'] as const;

describe('<imp-diff-view> headless Chrome CDP suite', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome not found' : false }, () => {
  let harness: CdpHarness;

  before(async () => {
    if (!CHROME) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
    harness = await launchTierAHarness({
      componentCss: [
        '/theme/themes/terminal-one-dark.css',
        '/components/icon.css',
        '/components/diff_view.css',
      ],
      componentModules: [
        '/components/diff_view.js',
        '/components/nav_stack.js',
      ],
      extraHeadHtml: `<style>
        body.dv-tight { padding: 0; }
        body.dv-tight #stage { display: block; padding: 8px; min-inline-size: 0; inline-size: 100%; box-sizing: border-box; }
      </style>`,
    });
    await harness.cdp.eval<void>(`(async () => {
      const fx = await import('/gallery/fixtures/diff_view.fixture.ts');
      const nav = await import('/components/nav_stack.js');
      window.__dvFx = fx;
      window.__isInHScroll = nav.isInHorizontalScroller;
      window.__mountSample = (opts = {}) => {
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        return fx.diffViewFixture.render(stage, opts).element;
      };
      window.__raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  });

  after(async () => {
    if (harness) {
      const errs = [...harness.pageErrors];
      await harness.close();
      assert.deepEqual(errs, [], `unexpected page errors: ${errs.join('; ')}`);
    }
  });

  it('auto-collapses split -> unified below 1024px without clobbering mode, with 0px overflow and isInHorizontalScroller', async () => {
    const { cdp } = harness;
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.eval<void>(`(async () => {
      document.body.classList.add('dv-tight');
      const el = window.__mountSample({ mode: 'split', wrap: false });
      const wide = 'export const VERY_LONG_IDENTIFIER = "' + 'abcdefghij'.repeat(24) + '";';
      el.hunks = [
        {
          hunk_id: 'h:wide',
          old_start: 1,
          old_count: 3,
          new_start: 1,
          new_count: 3,
          header_symbol: 'wideExample',
          lines: [
            { kind: 'context', old_line: 1, new_line: 1, text: wide },
            { kind: 'del', old_line: 2, text: 'const count = 1;' },
            { kind: 'add', new_line: 2, text: 'const count = 2;' },
            { kind: 'context', old_line: 3, new_line: 3, text: 'export default count;' },
          ],
        },
      ];
      window.__dv = el;
      await window.__raf();
    })()`);

    const probe = () =>
      cdp.eval<{
        mode: string;
        attrMode: string | null;
        effective: string;
        collapsed: boolean;
        splitRows: number;
        uniRows: number;
        docOverflow: number;
        elWidth: number;
        winWidth: number;
        inHScroll: boolean;
        ctxVisibleLns: number;
        delVisibleLns: number;
      }>(`(async () => {
        await window.__raf();
        const el = window.__dv;
        const code = el.querySelector('[data-part="code"]');
        const stage = document.getElementById('stage');
        const vis = (row) => row ? [...row.querySelectorAll('[data-part="line-number"]')].filter((n) => getComputedStyle(n).display !== 'none').length : -1;
        return {
          mode: el.mode,
          attrMode: el.getAttribute('mode'),
          effective: el.effectiveMode,
          collapsed: el.hasAttribute('data-mode-collapsed'),
          splitRows: el.querySelectorAll('[data-part="split-row"]').length,
          uniRows: el.querySelectorAll('[data-part="line"]').length,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          elWidth: el.getBoundingClientRect().width,
          winWidth: window.innerWidth,
          inHScroll: window.__isInHScroll(stage, code),
          ctxVisibleLns: vis(el.querySelector('.imp-dv-line[data-kind="context"]')),
          delVisibleLns: vis(el.querySelector('.imp-dv-line[data-kind="del"]')),
        };
      })()`);

    const d1440 = await probe();
    assert.equal(d1440.mode, 'split');
    assert.equal(d1440.effective, 'split');
    assert.equal(d1440.collapsed, false);
    assert.equal(d1440.splitRows, 3);
    assert.equal(d1440.uniRows, 0);
    assert.ok(d1440.docOverflow <= 0, `1440 overflow=${d1440.docOverflow}`);
    assert.equal(d1440.inHScroll, true);

    for (const [width, height, mobile] of [
      [375, 812, true],
      [443, 862, true],
      [1023, 768, false],
    ] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
      const p = await probe();
      assert.equal(p.mode, 'split', `${width}px must preserve mode preference`);
      assert.equal(p.attrMode, 'split');
      assert.equal(p.effective, 'unified', `${width}px must collapse to unified`);
      assert.equal(p.collapsed, true);
      assert.equal(p.splitRows, 0);
      assert.equal(p.uniRows, 4);
      assert.ok(p.docOverflow <= 0, `${width}x${height} overflow=${p.docOverflow}`);
      assert.ok(p.elWidth <= p.winWidth, `${width}px elWidth=${p.elWidth}`);
      assert.equal(p.inHScroll, true, `${width}px must yield to isInHorizontalScroller`);
      if (width < 600) {
        assert.equal(p.ctxVisibleLns, 1, `${width}px compact single gutter on context`);
        assert.equal(p.delVisibleLns, 1, `${width}px compact single gutter on del`);
      } else {
        assert.equal(p.ctxVisibleLns, 2);
      }
    }

    // Enabling wrap removes horizontal scrolling at 375x812.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 1, mobile: true });
    const wrapped = await cdp.eval<{ inHScroll: boolean; docOverflow: number }>(`(async () => {
      window.__dv.wrap = true;
      await window.__raf();
      return {
        inHScroll: window.__isInHScroll(document.getElementById('stage'), window.__dv.querySelector('[data-part="code"]')),
        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()`);
    assert.equal(wrapped.inHScroll, false);
    assert.ok(wrapped.docOverflow <= 0);

    // Restores split at exactly 1024px and 1440px.
    for (const [width, height] of [[1024, 768], [1440, 900]] as const) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
      const p = await probe();
      assert.equal(p.effective, 'split', `${width}px must restore split`);
      assert.equal(p.collapsed, false);
      assert.equal(p.splitRows, 3);
      assert.ok(p.docOverflow <= 0);
    }

    await cdp.eval<void>(`document.body.classList.remove('dv-tight'); delete window.__dv;`);
    await cdp.send('Emulation.clearDeviceMetricsOverride');
  });

  it('renders intra-line <ins>/<del>, syntax tokens, blame, ignore-whitespace, ARIA markers, and empty slot', async () => {
    const res = await harness.cdp.eval<{
      insTexts: string[];
      delTexts: string[];
      hasKw: boolean;
      markers: Array<{ mark: string | undefined; label: string | null; role: string | null; userSelect: string }>;
      lnNumeric: string;
      lnUserSelect: string;
      blameLabels: string[];
      blameHiddenCount: number;
      longHasInsDel: boolean;
      lowSimHasInsDel: boolean;
      iwWsOnly: boolean;
      iwLineCount: number;
      leanMeta: boolean;
      defaultEmptyVisible: boolean;
      customEmptyVisible: boolean;
      defaultEmptyHiddenWithSlot: boolean;
    }>(`(async () => {
      const el = window.__mountSample({ mode: 'unified', showBlame: true });
      await window.__raf();
      const insTexts = [...el.querySelectorAll('ins.imp-dv-ins')].map((n) => n.textContent);
      const delTexts = [...el.querySelectorAll('del.imp-dv-del')].map((n) => n.textContent);
      const hasKw = el.querySelectorAll('.imp-tok-kw').length > 0;
      const markers = ['context', 'del', 'add'].map((k) => {
        const m = el.querySelector('.imp-dv-line[data-kind="' + k + '"] [data-part="marker"]');
        return { mark: m.dataset.mark, label: m.getAttribute('aria-label'), role: m.getAttribute('role'), userSelect: getComputedStyle(m).userSelect };
      });
      const ln = el.querySelector('button.imp-dv-ln');
      const lnCs = getComputedStyle(ln);
      const lnNumeric = lnCs.fontVariantNumeric;
      const lnUserSelect = lnCs.userSelect;
      const blameLabels = [...el.querySelectorAll('[data-part="blame"][data-blame]')].map((n) => n.dataset.blame);
      el.showBlame = false;
      const blameHiddenCount = el.querySelectorAll('[data-part="blame"]').length;

      // > 2,000 chars and < 0.25 similarity skip <ins>/<del>.
      el.hunks = [
        {
          hunk_id: 'h:long', old_start: 1, old_count: 1, new_start: 1, new_count: 1,
          lines: [
            { kind: 'del', old_line: 1, text: 'a'.repeat(2001) + ' old' },
            { kind: 'add', new_line: 1, text: 'a'.repeat(2001) + ' new' },
          ],
        },
        {
          hunk_id: 'h:low', old_start: 2, old_count: 1, new_start: 2, new_count: 1,
          lines: [
            { kind: 'del', old_line: 2, text: 'keep a1 a2 a3 a4' },
            { kind: 'add', new_line: 2, text: 'keep b1 b2 b3 b4' },
          ],
        },
      ];
      const longHasInsDel = el.querySelectorAll('[data-hunk-id="h:long"] :is(ins, del)').length > 0;
      const lowSimHasInsDel = el.querySelectorAll('[data-hunk-id="h:low"] :is(ins, del)').length > 0;

      // ignore-whitespace
      el.hunks = [{
        hunk_id: 'h:ws', old_start: 1, old_count: 1, new_start: 1, new_count: 1,
        lines: [
          { kind: 'del', old_line: 1, text: '  return 1;' },
          { kind: 'add', new_line: 1, text: '    return 1;' },
        ],
      }];
      el.ignoreWhitespace = true;
      const iwWsOnly = el.querySelector('[data-part="hunk-header"]').hasAttribute('data-ws-only');
      const iwLineCount = el.querySelectorAll('[data-part="line"]').length;

      // Lean highlighting
      el.language = 'lean';
      el.hunks = [{
        hunk_id: 'h:lean', old_start: 1, old_count: 1, new_start: 1, new_count: 1,
        lines: [{ kind: 'add', new_line: 1, text: '@[simp] theorem t : True := trivial -- ok' }],
      }];
      const leanMeta = el.querySelector('.imp-tok-meta')?.textContent === '@[simp]';

      // Empty state + custom data-slot="empty"
      el.hunks = [];
      const defaultEmptyVisible = !el.querySelector('[data-part="empty"]').hidden && el.hasAttribute('data-empty');
      const slot = document.createElement('p');
      slot.setAttribute('data-slot', 'empty');
      slot.textContent = 'Binary file unchanged';
      el.appendChild(slot);
      el.hunks = [];
      const customEmptyVisible = getComputedStyle(slot).display !== 'none';
      const defaultEmptyHiddenWithSlot = el.querySelector('[data-part="empty"]').hidden;

      return {
        insTexts, delTexts, hasKw, markers,
        lnNumeric, lnUserSelect,
        blameLabels, blameHiddenCount, longHasInsDel, lowSimHasInsDel,
        iwWsOnly, iwLineCount, leanMeta,
        defaultEmptyVisible, customEmptyVisible, defaultEmptyHiddenWithSlot,
      };
    })()`);

    assert.ok(res.insTexts.includes('128'), `expected 128 in ${JSON.stringify(res.insTexts)}`);
    assert.ok(res.delTexts.includes('64'), `expected 64 in ${JSON.stringify(res.delTexts)}`);
    assert.equal(res.hasKw, true);
    assert.deepEqual(res.markers, [
      { mark: ' ', label: 'Unchanged line', role: 'img', userSelect: 'none' },
      { mark: '-', label: 'Deleted line', role: 'img', userSelect: 'none' },
      { mark: '+', label: 'Added line', role: 'img', userSelect: 'none' },
    ]);
    assert.ok(res.lnNumeric.includes('tabular-nums'), res.lnNumeric);
    assert.equal(res.lnUserSelect, 'none');
    assert.deepEqual(res.blameLabels, ['a1b2c3d Ada', '4c5d6e7 Linus']);
    assert.equal(res.blameHiddenCount, 0);
    assert.equal(res.longHasInsDel, false);
    assert.equal(res.lowSimHasInsDel, false);
    assert.equal(res.iwWsOnly, true);
    assert.equal(res.iwLineCount, 1);
    assert.equal(res.leanMeta, true);
    assert.equal(res.defaultEmptyVisible, true);
    assert.equal(res.customEmptyVisible, true);
    assert.equal(res.defaultEmptyHiddenWithSlot, true);
  });

  it('copies clean code lines without gutter line numbers, blame, or +/- glyphs (unified & split)', async () => {
    const res = await harness.cdp.eval<{
      uniSel: string;
      uniCopy: string;
      splitNewCopy: string;
      selectedText: string;
    }>(`(async () => {
      const el = window.__mountSample({ mode: 'unified', showBlame: true });
      await window.__raf();
      const lines = [...el.querySelectorAll('.imp-dv-line[data-hunk-id="h:fedcba9876543210"]')];
      const sel = window.getSelection();
      const rg = document.createRange();
      rg.setStartBefore(lines[0]);
      rg.setEndAfter(lines[lines.length - 1]);
      sel.removeAllRanges();
      sel.addRange(rg);
      const uniSel = sel.toString();

      const fireCopy = (target) => {
        const dt = new DataTransfer();
        const ev = new ClipboardEvent('copy', { bubbles: true, cancelable: true, clipboardData: dt });
        target.dispatchEvent(ev);
        return dt.getData('text/plain');
      };
      const uniCopy = fireCopy(lines[0].querySelector('[data-part="code"]'));

      // Split mode: selecting inside the new side copies only new-side lines.
      el.mode = 'split';
      await window.__raf();
      const newCodes = [...el.querySelectorAll('.imp-dv-split[data-hunk-id="h:fedcba9876543210"] [data-part="code"][data-side="new"]')];
      const rg2 = document.createRange();
      rg2.setStart(newCodes[0], 0);
      rg2.setEnd(newCodes[newCodes.length - 1], newCodes[newCodes.length - 1].childNodes.length);
      sel.removeAllRanges();
      sel.addRange(rg2);
      const splitNewCopy = fireCopy(newCodes[0]);

      el.selectLines({ hunk_id: 'h:fedcba9876543210', side: 'new', start_line: 64, end_line: 65 });
      const selectedText = el.getSelectedText();
      sel.removeAllRanges();
      return { uniSel, uniCopy, splitNewCopy, selectedText };
    })()`);

    const expectedUni = [
      '// Maximum items buffered per batch.',
      'export const DEFAULT_LIMIT = 64;',
      'export const DEFAULT_LIMIT = 128;',
      'export const MIN_LIMIT = 1;',
    ].join('\n');
    assert.equal(res.uniCopy, expectedUni);
    assert.equal(res.uniSel.trim(), expectedUni);
    assert.equal(
      res.splitNewCopy,
      [
        '// Maximum items buffered per batch.',
        'export const DEFAULT_LIMIT = 128;',
        'export const MIN_LIMIT = 1;',
      ].join('\n'),
    );
    assert.equal(res.selectedText, 'export const DEFAULT_LIMIT = 128;\nexport const MIN_LIMIT = 1;');
  });

  it('emits context-expand, line/range/hunk selection & comment events, handles keyboard & guards, and preserves draft DOM + scroll', async () => {
    const res = await harness.cdp.eval<{
      expands: Array<{ direction: string; count: number; old_start: number; new_end: number }>;
      disabledAll: boolean;
      disabledReason: string;
      disabledExpandCount: number;
      selects: Array<{ side: string | null; start_line: number | null; end_line: number | null }>;
      comments: Array<{ kind: string; side: string | null; start_line: number | null; end_line: number | null; quote: string }>;
      hunkFocuses: Array<{ index: number; hunk_id: string }>;
      editableSuppressed: boolean;
      sameTextarea: boolean;
      sameBody: boolean;
      draftValue: string;
      stillFocused: boolean;
      scrollBefore: number;
      scrollAfter: number;
      slottedText: string;
    }>(`(async () => {
      const el = window.__mountSample({ mode: 'unified' });
      el.style.blockSize = '220px';
      const expands = [], selects = [], comments = [], hunkFocuses = [];
      el.addEventListener('imp-context-expand', (e) => expands.push({ direction: e.detail.direction, count: e.detail.count, old_start: e.detail.old_start, new_end: e.detail.new_end }));
      el.addEventListener('imp-line-select', (e) => selects.push({ side: e.detail.side, start_line: e.detail.start_line, end_line: e.detail.end_line }));
      el.addEventListener('imp-comment-open', (e) => comments.push({ kind: e.detail.kind, side: e.detail.side, start_line: e.detail.start_line, end_line: e.detail.end_line, quote: e.detail.quote }));
      el.addEventListener('imp-hunk-focus', (e) => hunkFocuses.push({ index: e.detail.index, hunk_id: e.detail.hunk_id }));
      await window.__raf();

      // Middle gap (index 1) has +20 below, +20 above, Expand all.
      for (const dir of ['below', 'above', 'all']) {
        el.querySelector('[data-part="gap"][data-gap-index="1"] [data-dir="' + dir + '"]').click();
      }
      el.contextAvailable = false;
      const gapBtns = [...el.querySelectorAll('[data-part="expand-context"]')];
      const disabledAll = gapBtns.length > 0 && gapBtns.every((b) => b.disabled);
      const disabledReason = el.querySelector('[data-part="gap"] .imp-dv-gap-label').textContent;
      const beforeDis = expands.length;
      gapBtns[0].click();
      el.expandContext(1, 'all');
      const disabledExpandCount = expands.length - beforeDis;
      el.contextAvailable = true;

      // Click line 13, Shift+click line 15 -> range selection -> click comment button -> range comment.
      const ln13 = el.querySelector('button[data-action="select-line"][data-side="new"][data-line="13"]');
      const ln15 = el.querySelector('button[data-action="select-line"][data-side="new"][data-line="15"]');
      ln13.click();
      ln15.dispatchEvent(new MouseEvent('click', { bubbles: true, shiftKey: true }));
      el.querySelector('button[data-action="comment-line"][data-side="new"][data-line="14"]').click();
      // Click comment outside range -> single line comment.
      el.querySelector('button[data-action="comment-line"][data-side="new"][data-line="12"]').click();
      // Click hunk comment.
      el.querySelector('button[data-action="comment-hunk"][data-hunk-id="h:0123456789abcdef"]').click();

      // Keyboard: Escape clears selection, j focuses hunk 1, c opens hunk comment, k returns to hunk 0,
      // ArrowDown + Shift+ArrowDown selects range.
      const sc = el.querySelector('[data-part="scroller"]');
      const key = (target, k, shiftKey = false) => target.dispatchEvent(new KeyboardEvent('keydown', { key: k, shiftKey, bubbles: true, cancelable: true }));
      sc.focus();
      key(sc, 'Escape');
      key(sc, 'j');
      key(sc, 'c');
      key(sc, 'k');
      key(sc, 'ArrowDown');
      key(sc, 'ArrowDown', true);

      // Open modal overlay scope suppresses view-scoped shortcuts.
      const focusMod = await import('/core/focus.js');
      const dlg = document.createElement('div');
      document.body.appendChild(dlg);
      const ovAc = new AbortController();
      focusMod.pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, signal: ovAc.signal });
      const focusBeforeDlg = hunkFocuses.length;
      key(sc, 'j');
      const overlaySuppressed = hunkFocuses.length === focusBeforeDlg;
      ovAc.abort();
      dlg.remove();

      // Inline annotation stability across hunks + annotations updates.
      el.renderAnnotation = (ann, existing) => {
        if (existing) return existing;
        const ta = document.createElement('textarea');
        ta.dataset.draft = ann.id;
        return ta;
      };
      el.annotations = [{ id: 'draft-1', hunk_id: 'h:0123456789abcdef', side: 'new', line: 14, label: 'Draft note' }];
      await window.__raf();
      const ta = el.querySelector('textarea[data-draft="draft-1"]');
      const body = el.getAnnotationSlot('draft-1');
      ta.value = 'unsaved review thought';
      ta.focus();
      const focusBefore = hunkFocuses.length;
      key(ta, 'j');
      key(ta, 'c');
      const editableSuppressed = hunkFocuses.length === focusBefore && overlaySuppressed;

      sc.scrollTop = 95;
      await window.__raf();
      const scrollBefore = sc.scrollTop;

      // Update hunks (fresh cloned array + extra trailing line) and add a second annotation.
      const nextHunks = JSON.parse(JSON.stringify(window.__dvFx.SAMPLE_HUNKS));
      nextHunks[1].lines.push({ kind: 'context', old_line: 65, new_line: 66, text: 'export const STEP = 1;' });
      nextHunks[1].old_count = 4;
      nextHunks[1].new_count = 4;
      el.hunks = nextHunks;
      el.annotations = [
        { id: 'draft-1', hunk_id: 'h:0123456789abcdef', side: 'new', line: 14, label: 'Draft note updated' },
        { id: 'draft-2', hunk_id: 'h:fedcba9876543210', side: 'new', line: 64 },
      ];
      await window.__raf();
      const sameTextarea = el.querySelector('textarea[data-draft="draft-1"]') === ta;
      const sameBody = el.getAnnotationSlot('draft-1') === body;
      const draftValue = ta.value;
      const stillFocused = document.activeElement === ta;
      const scrollAfter = sc.scrollTop;

      // Direct data-anchor-id slotted node without renderAnnotation.
      const el2 = document.createElement('imp-diff-view');
      const note = document.createElement('div');
      note.setAttribute('data-anchor-id', 'slot-1');
      note.textContent = 'Slotted inline note';
      el2.appendChild(note);
      el2.hunks = window.__dvFx.SAMPLE_HUNKS;
      el2.annotations = [{ id: 'slot-1', hunk_id: 'h:0123456789abcdef', side: 'new', line: 12 }];
      document.getElementById('stage').appendChild(el2);
      const slottedText = el2.getAnnotationSlot('slot-1')?.textContent ?? '';

      return {
        expands, disabledAll, disabledReason, disabledExpandCount,
        selects, comments, hunkFocuses, editableSuppressed,
        sameTextarea, sameBody, draftValue, stillFocused,
        scrollBefore, scrollAfter, slottedText,
      };
    })()`);

    assert.deepEqual(res.expands.map((e) => [e.direction, e.count]), [
      ['below', 20],
      ['above', 20],
      ['all', 45],
    ]);
    assert.equal(res.disabledAll, true);
    assert.ok(res.disabledReason.includes('Context unavailable in patch bundle'), res.disabledReason);
    assert.equal(res.disabledExpandCount, 0);
    assert.deepEqual(res.selects.slice(0, 3), [
      { side: 'new', start_line: 13, end_line: 13 },
      { side: 'new', start_line: 13, end_line: 15 },
      { side: null, start_line: null, end_line: null },
    ]);
    assert.equal(res.selects.length, 4, 'Shift+ArrowDown should extend selection');
    assert.deepEqual(res.comments.map((c) => [c.kind, c.side, c.start_line, c.end_line]), [
      ['range', 'new', 13, 15],
      ['line', 'new', 12, 12],
      ['hunk', null, null, null],
      ['hunk', null, null, null],
    ]);
    assert.ok(res.comments[0]!.quote.includes('Number.isFinite'));
    assert.deepEqual(res.hunkFocuses.map((h) => h.index), [1, 0]);
    assert.equal(res.editableSuppressed, true);
    assert.equal(res.sameTextarea, true);
    assert.equal(res.sameBody, true);
    assert.equal(res.draftValue, 'unsaved review thought');
    assert.equal(res.stillFocused, true);
    assert.ok(res.scrollBefore > 0 && Math.abs(res.scrollAfter - res.scrollBefore) <= 1, `${res.scrollBefore} -> ${res.scrollAfter}`);
    assert.equal(res.slottedText, 'Slotted inline note');
  });

  it('truncates lines > 4,096 B with Show full line (up to 128 KiB cap) and handles server-truncated lines', async () => {
    const res = await harness.cdp.eval<{
      initLen: number;
      initBtn: string;
      expLen: number;
      expBtn: string;
      colLen: number;
      hugeExpLen: number;
      hugeNote: string;
      events: Array<{ expanded: boolean; full_bytes: number; server_truncated: boolean }>;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const el = document.createElement('imp-diff-view');
      const events = [];
      el.addEventListener('imp-line-expand', (e) => events.push({
        expanded: e.detail.expanded,
        full_bytes: e.detail.full_bytes,
        server_truncated: e.detail.server_truncated,
      }));
      el.hunks = [{
        hunk_id: 'h:trunc', old_start: 1, old_count: 3, new_start: 1, new_count: 3,
        lines: [
          { kind: 'context', old_line: 1, new_line: 1, text: 'x'.repeat(6000) },
          { kind: 'add', new_line: 2, text: 'y'.repeat(140_000) },
          { kind: 'context', old_line: 2, new_line: 3, text: 'z'.repeat(100), truncated: true, full_bytes: 9000 },
        ],
      }];
      stage.appendChild(el);
      await window.__raf();
      const row = (n) => el.querySelector('.imp-dv-line[data-new-line="' + n + '"]');
      const initLen = row(1).querySelector('[data-part="code"]').textContent.length;
      const initBtn = row(1).querySelector('[data-part="toggle-line"]').textContent;
      row(1).querySelector('[data-part="toggle-line"]').click();
      const expLen = row(1).querySelector('[data-part="code"]').textContent.length;
      const expBtn = row(1).querySelector('[data-part="toggle-line"]').textContent;
      row(1).querySelector('[data-part="toggle-line"]').click();
      const colLen = row(1).querySelector('[data-part="code"]').textContent.length;

      row(2).querySelector('[data-part="toggle-line"]').click();
      const hugeExpLen = row(2).querySelector('[data-part="code"]').textContent.length;
      const hugeNote = row(2).querySelector('.imp-dv-trunc-note').textContent;

      row(3).querySelector('[data-part="toggle-line"]').click();
      return { initLen, initBtn, expLen, expBtn, colLen, hugeExpLen, hugeNote, events };
    })()`);

    assert.equal(res.initLen, 4096);
    assert.equal(res.initBtn, 'Show full line');
    assert.equal(res.expLen, 6000);
    assert.equal(res.expBtn, 'Collapse line');
    assert.equal(res.colLen, 4096);
    assert.equal(res.hugeExpLen, 131_072);
    assert.ok(res.hugeNote.includes('128'), res.hugeNote);
    assert.deepEqual(res.events, [
      { expanded: true, full_bytes: 6000, server_truncated: false },
      { expanded: false, full_bytes: 6000, server_truncated: false },
      { expanded: true, full_bytes: 140_000, server_truncated: false },
      { expanded: true, full_bytes: 9000, server_truncated: true },
    ]);
  });

  it('virtualizes 1,000-line diffs, pins focused inline draft off-screen, and exposes attachDrivable WebMCP commands', async () => {
    const res = await harness.cdp.eval<{
      virtualized: boolean;
      rowCount: number;
      mountedInitial: number;
      hasLine800: boolean;
      mountedAfterScroll: number;
      pinnedConnected: boolean;
      pinnedAttr: boolean;
      pinnedValue: string;
      cmdIds: string[];
      modeAfter: { mode: string; effectiveMode: string };
      optsAfter: { wrap: boolean; ignoreWhitespace: boolean; showBlame: boolean };
      focusedOk: boolean;
      selAfter: { start_line: number; end_line: number };
      commentFired: boolean;
      expandFired: boolean;
      clearedSel: unknown;
      smallVirtualized: boolean;
    }>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const el = document.createElement('imp-diff-view');
      el.language = 'c';
      const lines = Array.from({ length: 1000 }, (_, i) => ({
        kind: i % 50 === 0 ? 'add' : 'context',
        old_line: i % 50 === 0 ? undefined : i + 10,
        new_line: i + 10,
        text: 'int v_' + i + ' = ' + i + ';',
      }));
      el.hunks = [{ hunk_id: 'h:big', old_start: 10, old_count: 980, new_start: 10, new_count: 1000, header_symbol: 'big_fn', lines }];
      const ta = document.createElement('textarea');
      ta.value = 'pinned draft';
      el.annotations = [{ id: 'pin-1', hunk_id: 'h:big', side: 'new', line: 12, node: ta }];
      stage.appendChild(el);
      await window.__raf();
      const virtualized = el.isVirtualized && el.hasAttribute('data-virtualized');
      const rowCount = el.rowCount;
      const mountedInitial = el.querySelectorAll('[data-part="line"]').length;

      ta.focus();
      el.scrollToLine(800, 'new');
      await window.__raf();
      const hasLine800 = !!el.querySelector('.imp-dv-line[data-new-line="800"]');
      const mountedAfterScroll = el.querySelectorAll('[data-part="line"]').length;
      const pinnedConnected = ta.isConnected;
      const pinnedAttr = !!ta.closest('.imp-dv-ann')?.hasAttribute('data-pinned-offscreen');
      const pinnedValue = ta.value;

      // Drivable WebMCP commands.
      const ref = el.drivableRef;
      const snap = window.__inspectDrivable(ref);
      const cmdIds = snap.commands.map((c) => c.id).sort();
      let commentFired = false, expandFired = false;
      el.addEventListener('imp-comment-open', () => { commentFired = true; });
      el.addEventListener('imp-context-expand', () => { expandFired = true; });
      const modeAfter = await window.__actDrivable(ref, 'diff_view.set_mode', { mode: 'split' });
      const disp = await import('/core/dispatch.js');
      await disp.defaultDispatcher.undoStack.undo();
      if (el.mode !== 'unified') throw new Error('expected undo to restore unified, got ' + el.mode);
      await window.__actDrivable(ref, 'diff_view.set_mode', { mode: 'split' });
      const optsAfter = await window.__actDrivable(ref, 'diff_view.set_options', { wrap: true, ignoreWhitespace: true, showBlame: true });
      const focusedOk = await window.__actDrivable(ref, 'diff_view.focus_hunk', { index: 0 });
      const selAfter = await window.__actDrivable(ref, 'diff_view.select_lines', { side: 'new', start_line: 10, end_line: 12 });
      await window.__actDrivable(ref, 'diff_view.open_comment', {});
      await window.__actDrivable(ref, 'diff_view.expand_context', { gap_index: 0, direction: 'all' });
      const clearedSel = await window.__actDrivable(ref, 'diff_view.select_lines', { clear: true });

      // Shrinking below VIRTUALIZE_THRESHOLD drops virtualizer cleanly.
      el.hunks = window.__dvFx.SAMPLE_HUNKS;
      const smallVirtualized = el.isVirtualized;
      return {
        virtualized, rowCount, mountedInitial, hasLine800, mountedAfterScroll,
        pinnedConnected, pinnedAttr, pinnedValue,
        cmdIds, modeAfter, optsAfter, focusedOk, selAfter, commentFired, expandFired, clearedSel,
        smallVirtualized,
      };
    })()`);

    assert.equal(res.virtualized, true);
    assert.ok(res.rowCount > 1000);
    assert.ok(res.mountedInitial > 0 && res.mountedInitial < 120, `mountedInitial=${res.mountedInitial}`);
    assert.equal(res.hasLine800, true);
    assert.ok(res.mountedAfterScroll > 0 && res.mountedAfterScroll < 120, `mountedAfterScroll=${res.mountedAfterScroll}`);
    assert.equal(res.pinnedConnected, true);
    assert.equal(res.pinnedAttr, true);
    assert.equal(res.pinnedValue, 'pinned draft');
    assert.deepEqual(res.cmdIds, [
      'diff_view.copy',
      'diff_view.expand_context',
      'diff_view.focus_hunk',
      'diff_view.open_comment',
      'diff_view.select_lines',
      'diff_view.set_mode',
      'diff_view.set_options',
    ]);
    assert.deepEqual(res.modeAfter, { mode: 'split', effectiveMode: 'split' });
    assert.deepEqual(res.optsAfter, { wrap: true, ignoreWhitespace: true, showBlame: true });
    assert.equal(res.focusedOk, true);
    assert.equal(res.selAfter.start_line, 10);
    assert.equal(res.selAfter.end_line, 12);
    assert.equal(res.commentFired, true);
    assert.equal(res.expandFired, true);
    assert.equal(res.clearedSel, null);
    assert.equal(res.smallVirtualized, false);
  });

  it('passes Tier-A craft audit (focus ring, coarse >= 44px, RTL, reduced-motion, forced-colors, 50x zero-leak) and 16-cell contrast sweep', async () => {
    const { cdp } = harness;
    const report = await auditTierAComponent(cdp, {
      tag: 'imp-diff-view',
      mountExpr: `(() => window.__dvFx.diffViewFixture.render(document.getElementById('stage'), { mode: 'unified', showBlame: true }).element)()`,
      zeroShiftSteps: [
        `el.selectLines({ hunk_id: 'h:0123456789abcdef', side: 'new', start_line: 13, end_line: 15 });`,
        `el.focusHunk(1);`,
        `el.contextAvailable = false;`,
        `el.contextAvailable = true;`,
        `el.selectLines(null);`,
      ],
      textSelector: '.imp-dv-line[data-kind="add"] .imp-dv-code',
      uiSelector: '.imp-dv-gap-btn',
      uiChannel: 'border',
      focusSelector: '[data-part="scroller"]',
      focusRingSelector: ':scope',
      coarseSelector: '.imp-dv-gap-btn',
      leakCycles: 50,
    });
    assert.deepEqual(report.failures, [], `Tier-A failures: ${report.failures.join(' | ')}`);

    // Exhaustive 16-cell contrast sweep across all 4 themes x light/dark x normal/more
    // covering code, add/del/context gutters, markers, intra-line <ins>/<del>, syntax tokens,
    // hunk header/symbol, gap button/label, and blame gutter.
    const failures: string[] = [];
    for (const theme of ALL_THEMES) {
      for (const mode of ['light', 'dark'] as const) {
        await cdp.setMedia([{ name: 'prefers-color-scheme', value: mode }]);
        for (const contrast of ['normal', 'more'] as const) {
          const minRatio = contrast === 'more' ? 7.0 : 4.5;
          const cellFails = await cdp.eval<string[]>(`(async () => {
            const { effectiveBg, contrast } = window.__tierA;
            const html = document.documentElement;
            html.setAttribute('data-theme', ${JSON.stringify(theme)});
            html.setAttribute('data-scheme', ${JSON.stringify(mode)});
            html.setAttribute('data-contrast', ${JSON.stringify(contrast)});
            html.style.colorScheme = ${JSON.stringify(mode)};
            const el = window.__mountSample({ mode: 'unified', showBlame: true });
            el.selectLines({ hunk_id: 'h:0123456789abcdef', side: 'new', start_line: 12, end_line: 12 });
            await window.__raf();
            const sels = [
              '.imp-dv-gap-btn',
              '.imp-dv-gap-label',
              '.imp-dv-hunk-range',
              '.imp-dv-hunk-sym',
              '.imp-dv-line[data-kind="context"] .imp-dv-code',
              '.imp-dv-line[data-kind="context"] .imp-dv-ln',
              '.imp-dv-line[data-kind="context"] .imp-dv-blame[data-blame]',
              '.imp-dv-line[data-kind="add"] .imp-dv-code',
              '.imp-dv-line[data-kind="add"] .imp-dv-ln[data-side="new"]',
              '.imp-dv-line[data-kind="add"] .imp-dv-mark',
              '.imp-dv-line[data-kind="add"] .imp-tok-kw',
              '.imp-dv-line[data-kind="add"] .imp-tok-cmt',
              '.imp-dv-line[data-kind="del"] .imp-dv-code',
              '.imp-dv-line[data-kind="del"] .imp-dv-ln[data-side="old"]',
              '.imp-dv-line[data-kind="del"] .imp-dv-mark',
              '.imp-dv-line[data-kind="del"] .imp-tok-kw',
              '.imp-dv-line[data-kind="del"] .imp-tok-cmt',
              '.imp-dv-ins',
              '.imp-dv-del',
              '.imp-dv-ins [data-tok]',
              '.imp-dv-del [data-tok]',
              '.imp-dv-line[data-selected] .imp-dv-add-btn',
            ];
            const out = [];
            for (const sel of sels) {
              const n = el.querySelector(sel);
              if (!n) { out.push('missing ' + sel); continue; }
              const r = contrast(getComputedStyle(n).color, effectiveBg(n, false));
              if (r + 0.02 < ${minRatio}) out.push(sel + '=' + r.toFixed(2) + '<' + ${minRatio});
            }
            return out;
          })()`);
          for (const f of cellFails) failures.push(`${theme}/${mode}/${contrast}: ${f}`);
        }
      }
    }
    assert.deepEqual(failures, [], `Contrast failures:\n${failures.join('\n')}`);
  });
});
