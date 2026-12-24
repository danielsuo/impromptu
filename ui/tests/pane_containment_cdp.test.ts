/**
 * Headless Chrome CDP verification for inactive <imp-pane> content-visibility containment
 * and paused ResizeObservers across feed, list, pane, scroll, scroll_helpers, table, and split.
 */
import assert from 'node:assert/strict';
import { after, before, describe, it } from 'node:test';
import { type CdpHarness, findChromeBin, launchTierAHarness } from './craft_tier_a.ts';

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

interface CoverageReport {
  readonly count: number;
  readonly topGap: number;
  readonly bottomGap: number;
  readonly maxInnerGap: number;
  readonly clipped: number;
}

describe('inactive-pane containment & ResizeObserver pause/resume (CDP)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome not found' : false }, () => {
  let harness: CdpHarness;

  const setVp = async (width: number, height: number, mobile = width < 768): Promise<void> => {
    await harness.cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
  };

  before(async () => {
    if (!CHROME) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
    harness = await launchTierAHarness({
      componentCss: [
        '/components/icon.css',
        '/components/pane.css',
        '/components/split.css',
        '/components/scroll.css',
        '/components/row.css',
        '/components/list.css',
        '/components/message.css',
        '/components/feed.css',
        '/components/table.css',
      ],
      componentModules: [
        '/components/pane.js',
        '/components/split.js',
        '/components/scroll.js',
        '/components/list.js',
        '/components/feed.js',
        '/components/table.js',
      ],
      extraHeadHtml: `
        <style>
          html, body { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; overflow-x: clip; }
          body.pc-full { padding: 0; }
          body.pc-full #stage {
            display: block; position: relative; padding: 0; margin: 0;
            inline-size: 100%; block-size: 100dvh; min-inline-size: 0; box-sizing: border-box;
          }
          .pc-wrap-row { white-space: normal; overflow-wrap: anywhere; line-height: 20px; }
          .pc-wrap-pane {
            position: absolute; inset: 0; display: grid;
            grid-template-rows: minmax(0, 1fr) minmax(0, 1fr);
            inline-size: 100%; block-size: 100%;
          }
        </style>
        <script>
        (() => {
          const NativeRO = window.ResizeObserver;
          const instances = new Set();
          const targetsByRo = new WeakMap();
          const logs = [];
          const roErrors = [];
          window.addEventListener('error', (e) => {
            const msg = String(e.message || '');
            if (msg.includes('ResizeObserver')) roErrors.push(msg);
          });
          window.ResizeObserver = class CountingResizeObserver extends NativeRO {
            constructor(cb) {
              super((entries, obs) => {
                logs.push({
                  targets: entries.map((e) => e.target),
                  tags: entries.map((e) => e.target.tagName + (e.target.id ? '#' + e.target.id : '')),
                });
                return cb(entries, obs);
              });
              targetsByRo.set(this, new Set());
            }
            observe(t, o) {
              targetsByRo.get(this).add(t);
              instances.add(this);
              return super.observe(t, o);
            }
            unobserve(t) {
              const s = targetsByRo.get(this);
              s.delete(t);
              if (!s.size) instances.delete(this);
              return super.unobserve(t);
            }
            disconnect() {
              targetsByRo.get(this).clear();
              instances.delete(this);
              return super.disconnect();
            }
          };
          window.__roSpy = {
            reset() { logs.length = 0; },
            total() { return logs.length; },
            countIn(root) {
              return logs.filter((l) => l.targets.some((t) => t === root || root.contains(t))).length;
            },
            tagsIn(root) {
              return logs.filter((l) => l.targets.some((t) => t === root || root.contains(t))).flatMap((l) => l.tags);
            },
            activeTargetsIn(root) {
              let n = 0;
              for (const ro of instances) {
                for (const t of targetsByRo.get(ro)) if (t === root || root.contains(t)) n++;
              }
              return n;
            },
            activeTargets() {
              let n = 0;
              for (const ro of instances) n += targetsByRo.get(ro).size;
              return n;
            },
            errors: roErrors,
          };
        })();
        </script>
      `,
    });
    await harness.cdp.eval<void>(`(async () => {
      document.body.classList.add('pc-full');
      window.__focus = await import('/core/focus.js');
      window.__helpers = await import('/components/scroll_helpers.js');
      window.__frames = async (n = 3) => {
        for (let i = 0; i < n; i++) await new Promise((r) => requestAnimationFrame(r));
      };
      window.__coverage = (scroller, rowSelector, topInset = 0) => {
        const sr = scroller.getBoundingClientRect();
        const cs = getComputedStyle(scroller);
        const pt = parseFloat(cs.paddingTop) || 0;
        const pb = parseFloat(cs.paddingBottom) || 0;
        const rows = [...scroller.querySelectorAll(rowSelector)].filter((r) => !r.hasAttribute('data-offscreen-pin'));
        if (!rows.length) return { count: 0, topGap: 9999, bottomGap: 9999, maxInnerGap: 9999, clipped: 0 };
        const rects = rows.map((r) => r.getBoundingClientRect()).sort((a, b) => a.top - b.top);
        const visTop = sr.top + topInset + pt;
        const visBot = sr.bottom - pb;
        const topGap = Math.max(0, rects[0].top - visTop);
        const atEnd = scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 2;
        const bottomGap = atEnd ? 0 : Math.max(0, visBot - rects[rects.length - 1].bottom);
        let maxInnerGap = 0;
        let clipped = 0;
        for (let i = 0; i < rects.length; i++) {
          if (rects[i].height <= 0) clipped++;
          if (i > 0) maxInnerGap = Math.max(maxInnerGap, rects[i].top - rects[i - 1].bottom);
        }
        return { count: rows.length, topGap, bottomGap, maxInnerGap, clipped };
      };
    })()`);
  });

  after(async () => {
    if (harness) {
      const roErrs = await harness.cdp.eval<string[]>('window.__roSpy.errors').catch(() => []);
      const errs = [...harness.pageErrors, ...roErrs];
      await harness.close();
      assert.deepEqual(errs, [], `unexpected page/ResizeObserver errors: ${errs.join('; ')}`);
    }
  });

  it('applies content-visibility containment, blocks focus/Tab/F6/AX bleed, and restores synchronously with CLS = 0', async () => {
    const { cdp } = harness;
    await setVp(1440, 900, false);

    for (const mode of ['data-pane-inactive', 'data-detail-hidden', 'hidden'] as const) {
      const beforeHide = await cdp.eval<Record<string, unknown>>(`(async () => {
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const beforeBtn = Object.assign(document.createElement('button'), { id: 'before-btn', type: 'button', textContent: 'Before' });
        const shell = document.createElement('div');
        shell.style.cssText = 'position:relative;inline-size:100%;block-size:400px;';
        const pane = document.createElement('imp-pane');
        pane.id = 'target-pane';
        pane.label = 'Secret Pane';
        pane.style.cssText = 'position:absolute;inset:0;inline-size:100%;block-size:100%;';
        const innerBtn = Object.assign(document.createElement('button'), { id: 'inner-btn', type: 'button', textContent: 'Secret Action' });
        const innerInp = Object.assign(document.createElement('input'), { id: 'inner-inp', type: 'text', value: 'draft' });
        pane.append(innerBtn, innerInp);
        shell.append(pane);
        const afterBtn = Object.assign(document.createElement('button'), { id: 'after-btn', type: 'button', textContent: 'After' });
        stage.append(beforeBtn, shell, afterBtn);
        await window.__frames(2);
        const activeCs = getComputedStyle(pane);
        const activeContain = activeCs.contain;
        const activeCv = activeCs.contentVisibility;
        const innerRect0 = innerBtn.getBoundingClientRect();
        innerBtn.focus({ focusVisible: false });
        const focusedBefore = document.activeElement === innerBtn;

        if (${JSON.stringify(mode)} === 'hidden') pane.hidden = true;
        else pane.setAttribute(${JSON.stringify(mode)}, 'true');

        // Synchronous assertions right after setting the attribute (no await).
        const blurredSync = document.activeElement !== innerBtn && !pane.contains(document.activeElement);
        const inertSync = pane.inert;
        const ariaSync = pane.getAttribute('aria-hidden');
        innerBtn.focus();
        const focusBlocked = document.activeElement !== innerBtn;
        const cs = getComputedStyle(pane);
        const visibleFn = window.__focus.isElementVisible(pane);
        const cycled = window.__focus.cycleFocusRegion(1, document);
        const cycledIntoPane = Boolean(cycled && (cycled === pane || pane.contains(cycled)));
        beforeBtn.focus();
        await window.__frames(1);
        return {
          activeContain, activeCv, focusedBefore, blurredSync, inertSync, ariaSync, focusBlocked,
          cv: cs.contentVisibility, contain: cs.contain, visibility: cs.visibility,
          pointerEvents: cs.pointerEvents, display: cs.display, visibleFn, cycledIntoPane,
          innerY0: innerRect0.y, innerH0: innerRect0.height,
        };
      })()`);

      assert.equal(beforeHide['activeContain'], 'none', `${mode}: active pane must have contain: none`);
      assert.equal(beforeHide['activeCv'], 'visible', `${mode}: active pane content-visibility`);
      assert.equal(beforeHide['focusedBefore'], true);
      assert.equal(beforeHide['blurredSync'], true, `${mode}: focused descendant must blur synchronously`);
      assert.equal(beforeHide['inertSync'], true, `${mode}: inert must be set synchronously`);
      assert.equal(beforeHide['ariaSync'], 'true', `${mode}: aria-hidden must be set synchronously`);
      assert.equal(beforeHide['focusBlocked'], true, `${mode}: programmatic focus must be blocked`);
      assert.equal(beforeHide['cv'], 'hidden', `${mode}: content-visibility must be hidden`);
      assert.ok(
        beforeHide['contain'] === 'layout style paint' || beforeHide['contain'] === 'content',
        `${mode}: expected layout style paint containment, got ${String(beforeHide['contain'])}`,
      );
      assert.equal(beforeHide['visibility'], 'hidden', `${mode}: visibility`);
      assert.equal(beforeHide['pointerEvents'], 'none', `${mode}: pointer-events`);
      assert.equal(beforeHide['display'], mode === 'hidden' ? 'none' : 'flex', `${mode}: display`);
      assert.equal(beforeHide['visibleFn'], false, `${mode}: isElementVisible`);
      assert.equal(beforeHide['cycledIntoPane'], false, `${mode}: cycleFocusRegion must skip inactive pane`);

      // Real Tab press must jump straight from #before-btn to #after-btn.
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
      const afterTab = await cdp.eval<string>('document.activeElement?.id || ""');
      assert.equal(afterTab, 'after-btn', `${mode}: Tab must skip inactive pane`);

      // Full CDP accessibility tree must expose zero non-ignored nodes from the inactive pane.
      const ax = await cdp.send<{ nodes: Array<{ ignored?: boolean; name?: { value?: string } }> }>('Accessibility.getFullAXTree');
      const leakedAx = ax.nodes.filter((n) => !n.ignored && /Secret (Pane|Action)/.test(String(n.name?.value ?? '')));
      assert.deepEqual(leakedAx, [], `${mode}: AX tree leaked inactive pane nodes`);

      // Synchronous activation restores geometry, focusability, and CLS = 0.
      const restored = await cdp.eval<Record<string, unknown>>(`(async () => {
        const pane = document.getElementById('target-pane');
        const innerBtn = document.getElementById('inner-btn');
        let cls = 0;
        let rawShift = 0;
        const po = new PerformanceObserver((list) => {
          for (const e of list.getEntries()) {
            rawShift += e.value;
            if (!e.hadRecentInput) cls += e.value;
          }
        });
        po.observe({ type: 'layout-shift', buffered: false });
        if (${JSON.stringify(mode)} === 'hidden') pane.hidden = false;
        else pane.removeAttribute(${JSON.stringify(mode)});
        const inertSync = pane.inert;
        const ariaSync = pane.getAttribute('aria-hidden');
        const rect = pane.getBoundingClientRect();
        const innerSync = innerBtn.getBoundingClientRect();
        // Suppress synthetic :focus-visible outline repaint on the unlock frame (prior Tab sets
        // keyboard modality, triggering a Blink LayoutShiftTracker double-offset artifact on any
        // overflow:clip + content-visibility:hidden unlock with same-frame outline paint); verify
        // real :focus-visible focus after the activation frame below as well.
        innerBtn.focus({ focusVisible: false });
        const focusedSync = document.activeElement === innerBtn;
        const cs = getComputedStyle(pane);
        await window.__frames(3);
        const innerSettled = innerBtn.getBoundingClientRect();
        for (const e of po.takeRecords()) {
          rawShift += e.value;
          if (!e.hadRecentInput) cls += e.value;
        }
        po.disconnect();
        innerBtn.blur();
        innerBtn.focus({ focusVisible: true });
        const focusVisibleOk = document.activeElement === innerBtn && innerBtn.matches(':focus-visible');
        return {
          inertSync, ariaSync, focusedSync, focusVisibleOk, w: rect.width, h: rect.height,
          innerYSync: innerSync.y, innerHSync: innerSync.height,
          innerYSettled: innerSettled.y, innerHSettled: innerSettled.height,
          cv: cs.contentVisibility, contain: cs.contain, visibility: cs.visibility, cls, rawShift,
        };
      })()`);

      assert.equal(restored['inertSync'], false, `${mode}: inert restored synchronously`);
      assert.equal(restored['ariaSync'], null, `${mode}: aria-hidden restored synchronously`);
      assert.equal(restored['focusedSync'], true, `${mode}: focusable synchronously on activation`);
      assert.equal(restored['focusVisibleOk'], true, `${mode}: :focus-visible focusable after activation`);
      assert.equal(restored['w'], 1440, `${mode}: width restored synchronously`);
      assert.equal(restored['h'], 400, `${mode}: height restored synchronously`);
      assert.equal(restored['innerYSync'], beforeHide['innerY0'], `${mode}: inner y restored synchronously`);
      assert.equal(restored['innerHSync'], beforeHide['innerH0'], `${mode}: inner height restored synchronously`);
      assert.equal(restored['innerYSettled'], beforeHide['innerY0'], `${mode}: inner y 0px drift after settle`);
      assert.equal(restored['innerHSettled'], beforeHide['innerH0'], `${mode}: inner height 0px drift after settle`);
      assert.equal(restored['cv'], 'visible');
      assert.equal(restored['contain'], 'none');
      assert.equal(restored['visibility'], 'visible');
      assert.equal(restored['cls'], 0, `${mode}: expected CLS = 0 on activation`);
      assert.equal(restored['rawShift'], 0, `${mode}: expected 0 raw layout-shift on activation`);
    }
  });

  it('keeps imp-split[data-detail-hidden="true"] primary pane live while pausing its detail pane', async () => {
    const { cdp } = harness;
    await setVp(1440, 900, false);
    await cdp.eval<void>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const split = document.createElement('imp-split');
      split.id = 'wb-split';
      split.style.cssText = 'inline-size:100%;block-size:100%;';
      split.setAttribute('sizes', '0.64 0.36');
      split.dataset.detailHidden = 'true';

      const primary = document.createElement('imp-pane');
      primary.id = 'wb-primary';
      primary.chrome = 'none';
      const pList = document.createElement('imp-list');
      pList.id = 'p-list';
      pList.style.cssText = 'flex:1 1 auto;min-block-size:0;block-size:100%;';
      pList.items = Array.from({ length: 120 }, (_, i) => ({ id: 'p-' + i, title: 'Primary ' + i }));
      primary.append(pList);

      const detail = document.createElement('imp-pane');
      detail.id = 'wb-detail';
      detail.chrome = 'none';
      detail.dataset.detailHidden = 'true';
      const dList = document.createElement('imp-list');
      dList.id = 'd-list';
      dList.style.cssText = 'flex:1 1 auto;min-block-size:0;block-size:100%;';
      dList.items = Array.from({ length: 120 }, (_, i) => ({ id: 'd-' + i, title: 'Detail ' + i }));
      detail.append(dList);

      split.append(primary, detail);
      stage.append(split);
      await window.__frames(3);
      window.__roSpy.reset();
    })()`);

    await setVp(1024, 768, false);
    const res = await cdp.eval<Record<string, number | boolean>>(`(async () => {
      await window.__frames(3);
      const primary = document.getElementById('wb-primary');
      const detail = document.getElementById('wb-detail');
      return {
        primaryActive: window.__roSpy.activeTargetsIn(primary),
        primaryCb: window.__roSpy.countIn(primary),
        detailActive: window.__roSpy.activeTargetsIn(detail),
        detailCb: window.__roSpy.countIn(detail),
        detailInert: detail.inert,
        primaryInert: primary.inert,
      };
    })()`);

    assert.ok((res['primaryActive'] as number) > 0, 'primary pane must keep active RO targets');
    assert.ok((res['primaryCb'] as number) > 0, 'primary pane must receive RO callbacks on resize');
    assert.equal(res['detailActive'], 0, 'detail pane must have 0 active RO targets');
    assert.equal(res['detailCb'], 0, 'detail pane must fire 0 RO callbacks while hidden');
    assert.equal(res['detailInert'], true, 'split layout must not clear inert on data-detail-hidden pane');
    assert.equal(res['primaryInert'], false);
  });

  it('fires 0 hidden ResizeObserver callbacks across hide -> resize -> show and preserves scroll, pins, measurements & 0px gaps', async () => {
    const { cdp } = harness;
    const receipts: Record<string, unknown>[] = [];

    for (const mode of ['data-pane-inactive', 'hidden', 'data-detail-hidden', 'div-hidden'] as const) {
      await setVp(1440, 900, false);
      const init = await cdp.eval<Record<string, unknown>>(`(async () => {
        window.__pcAc?.abort();
        window.__pcAc = new AbortController();
        const stage = document.getElementById('stage');
        stage.replaceChildren();
        const counters = { listRender: 0, feedMidRender: 0, feedPinRender: 0, tableCell: 0, splitModes: 0 };
        window.__pcCounters = counters;

        const wrap = document.createElement('div');
        wrap.id = 'pc-wrap';
        wrap.style.cssText = 'position:relative;inline-size:100%;block-size:100%;';
        const pane = document.createElement('imp-pane');
        pane.id = 'pc-pane';
        pane.label = 'Workspace';
        pane.style.cssText = 'position:absolute;inset:0;inline-size:100%;block-size:100%;';

        const split = document.createElement('imp-split');
        split.id = 'pc-split';
        split.style.cssText = 'flex:1 1 auto;inline-size:100%;block-size:100%;min-block-size:0;';
        split.sizes = [0.5, 0.5];
        split.breakpoints = [{ belowPx: 700, mode: 'drawer-trail', primary: 'pc-left' }];
        split.addEventListener('imp-mode-change', () => { counters.splitModes++; });

        const left = document.createElement('div');
        left.id = 'pc-left';
        left.style.cssText = 'display:grid;grid-template-rows:repeat(4,minmax(0,1fr));inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;';

        const list = document.createElement('imp-list');
        list.id = 'pc-list';
        list.estimateSize = 40;
        list.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        list.renderItem = (it) => {
          counters.listRender++;
          const d = document.createElement('div');
          d.style.blockSize = it.h + 'px';
          d.textContent = it.label;
          return d;
        };
        list.items = Array.from({ length: 200 }, (_, i) => ({ id: 'l-' + i, label: 'List row ' + i, h: i === 40 ? 96 : 40 }));

        const feedMid = document.createElement('imp-feed');
        feedMid.id = 'pc-feed-mid';
        feedMid.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        feedMid.renderItem = (it, _i, prev) => {
          counters.feedMidRender++;
          const d = prev ?? document.createElement('div');
          d.style.blockSize = it.h + 'px';
          d.textContent = it.text;
          return d;
        };
        feedMid.items = Array.from({ length: 80 }, (_, i) => ({ id: 'm-' + i, text: 'Msg ' + i, h: i % 4 === 0 ? 84 : 52 }));

        const feedPin = document.createElement('imp-feed');
        feedPin.id = 'pc-feed-pin';
        feedPin.pin = 'bottom';
        feedPin.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        feedPin.renderItem = (it, _i, prev) => {
          counters.feedPinRender++;
          const d = prev ?? document.createElement('div');
          d.style.blockSize = it.h + 'px';
          d.textContent = it.text;
          return d;
        };
        feedPin.items = Array.from({ length: 60 }, (_, i) => ({ id: 'p-' + i, text: 'Pin ' + i, h: 56 }));

        const table = document.createElement('imp-table');
        table.id = 'pc-table';
        table.rowHeight = 32;
        table.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
        table.columns = [
          { id: 'name', header: 'Name', width: 220, cell: (r) => { counters.tableCell++; return String(r.name); } },
          { id: 'val', header: 'Value', width: 260 },
          { id: 'note', header: 'Note', width: 320 },
        ];
        table.rows = Array.from({ length: 200 }, (_, i) => ({ id: 'r-' + i, name: 'Row ' + i, val: i * 10, note: 'N' + i }));

        left.append(list, feedMid, feedPin, table);

        const right = document.createElement('div');
        right.id = 'pc-right';
        right.style.cssText = 'display:grid;grid-template-rows:repeat(4,minmax(0,1fr));inline-size:100%;block-size:100%;min-inline-size:0;min-block-size:0;';

        const mkScroll = (id, pin) => {
          const s = document.createElement('imp-scroll');
          s.id = id; s.pin = pin;
          s.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
          const box = document.createElement('div');
          box.style.blockSize = '1600px';
          s.append(box);
          return s;
        };
        const scMid = mkScroll('pc-sc-mid', 'bottom');
        const scPin = mkScroll('pc-sc-pin', 'bottom');
        const scEnd = mkScroll('pc-sc-end', 'none');
        const kbDiv = document.createElement('div');
        kbDiv.id = 'pc-kb';
        kbDiv.style.cssText = 'overflow-y:auto;inline-size:100%;block-size:100%;min-block-size:0;';
        const kbInner = document.createElement('div');
        kbInner.style.blockSize = '1200px';
        kbDiv.append(kbInner);
        window.__helpers.attachKeyboardScrollAnchor(kbDiv, { signal: window.__pcAc.signal });
        right.append(scMid, scPin, scEnd, kbDiv);

        const pip = document.createElement('imp-pane');
        pip.id = 'pc-pip';
        pip.pin = 'float';
        pip.label = 'Float';
        pip.width = 240;
        pip.height = 100;
        pip.offset = [1000, 500];

        split.append(left, right);
        pane.append(split, pip);
        wrap.append(pane);
        stage.append(wrap);
        await window.__frames(3);

        // Position every scroll surface and record a custom measured height on list & table.
        list.scrollToIndex(40, 'start');
        await window.__frames(2);
        const listTop0 = list.scrollTop;
        const listMounted0 = list.mountedCount;
        const listLead0 = parseFloat(list.querySelector('[data-part="spacer-before"]').style.blockSize);
        const listScrollH0 = list.scrollHeight;

        feedMid.scrollToItem('m-30', { align: 'start' });
        await window.__frames(2);
        const fmSc = feedMid.scrollerElement;
        const fmRel0 = feedMid.querySelector('[data-key="m-30"]').getBoundingClientRect().top - fmSc.getBoundingClientRect().top;

        feedPin.jumpToLatest();
        table.measureRow('r-50', 80);
        table.scrollToRow('r-50', 'start');
        const tvp = table.querySelector('[data-part="viewport"]');
        tvp.scrollLeft = 60;
        tvp.dispatchEvent(new Event('scroll'));

        scMid.scrollTop = 520;
        scMid.dispatchEvent(new Event('scroll'));
        scPin.scrollToBottom();
        scEnd.scrollTop = scEnd.scrollHeight - scEnd.clientHeight;
        scEnd.dispatchEvent(new Event('scroll'));
        await window.__frames(3);

        const activeBefore = window.__roSpy.activeTargetsIn(wrap);
        const tableTop0 = tvp.scrollTop;
        const tableLeft0 = tvp.scrollLeft;
        const scEndTop0 = scEnd.scrollTop;

        // Hide and reset spies BEFORE any frame runs.
        window.__roSpy.reset();
        Object.assign(counters, { listRender: 0, feedMidRender: 0, feedPinRender: 0, tableCell: 0, splitModes: 0 });
        const mode = ${JSON.stringify(mode)};
        if (mode === 'div-hidden') wrap.hidden = true;
        else if (mode === 'hidden') pane.hidden = true;
        else pane.setAttribute(mode, 'true');
        await Promise.resolve();
        const activeAfterHide = window.__roSpy.activeTargetsIn(wrap);
        await window.__frames(2);
        return {
          activeBefore, activeAfterHide, listTop0, listMounted0, listLead0, listScrollH0,
          fmRel0, tableTop0, tableLeft0, scEndTop0,
        };
      })()`);

      assert.ok((init['activeBefore'] as number) >= 8, `${mode}: expected active RO targets before hide`);
      assert.equal(init['activeAfterHide'], 0, `${mode}: expected 0 active RO targets immediately after hide`);

      // Resize across mobile and desktop while hidden.
      for (const [w, h, mob] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        await cdp.eval('window.__frames(2)');
      }

      const whileHidden = await cdp.eval<Record<string, unknown>>(`(async () => {
        const wrap = document.getElementById('pc-wrap');
        const list = document.getElementById('pc-list');
        const c = { ...window.__pcCounters };
        const roCbResize = window.__roSpy.countIn(wrap);
        const roTagsResize = window.__roSpy.tagsIn(wrap);
        const listMountedHidden = list.mountedCount;

        // Append live items while hidden to pinned & mid-scroll surfaces.
        const feedMid = document.getElementById('pc-feed-mid');
        feedMid.items = [...feedMid.items, { id: 'm-80', text: 'Msg 80', h: 64 }, { id: 'm-81', text: 'Msg 81', h: 64 }];
        const feedPin = document.getElementById('pc-feed-pin');
        feedPin.items = [...feedPin.items, { id: 'p-60', text: 'Pin 60', h: 90 }, { id: 'p-61', text: 'Pin 61', h: 110 }];
        const scMid = document.getElementById('pc-sc-mid');
        const scPin = document.getElementById('pc-sc-pin');
        for (const s of [scMid, scPin]) {
          const add = document.createElement('div');
          add.style.blockSize = '180px';
          s.append(add);
        }
        const table = document.getElementById('pc-table');
        table.rows = [...table.rows, { id: 'r-200', name: 'Row 200', val: 2000, note: 'N200' }];
        await window.__frames(2);
        return {
          roCbResize, roTagsResize,
          roCbAfterAppend: window.__roSpy.countIn(wrap),
          activeAfterAppend: window.__roSpy.activeTargetsIn(wrap),
          countersDuringResize: c,
          listMountedHidden,
        };
      })()`);

      assert.equal(whileHidden['roCbResize'], 0, `${mode}: hidden RO callbacks during resize: ${JSON.stringify(whileHidden['roTagsResize'])}`);
      assert.equal(whileHidden['roCbAfterAppend'], 0, `${mode}: hidden RO callbacks after append`);
      assert.equal(whileHidden['activeAfterAppend'], 0, `${mode}: active RO targets after hidden append`);
      assert.deepEqual(
        whileHidden['countersDuringResize'],
        { listRender: 0, feedMidRender: 0, feedPinRender: 0, tableCell: 0, splitModes: 0 },
        `${mode}: expected 0 hidden render/layout passes during resize`,
      );
      assert.equal(whileHidden['listMountedHidden'], init['listMounted0'], `${mode}: hidden imp-list must not evict mounted rows`);

      // Reveal at 1440x900 and verify exact scroll/pin/measurement restoration, coverage, and CLS = 0.
      const revealed = await cdp.eval<Record<string, unknown>>(`(async () => {
        const wrap = document.getElementById('pc-wrap');
        const pane = document.getElementById('pc-pane');
        let cls = 0;
        const po = new PerformanceObserver((l) => { for (const e of l.getEntries()) cls += e.value; });
        po.observe({ type: 'layout-shift', buffered: false });
        const t0 = performance.now();
        const mode = ${JSON.stringify(mode)};
        if (mode === 'div-hidden') wrap.hidden = false;
        else if (mode === 'hidden') pane.hidden = false;
        else pane.removeAttribute(mode);
        await Promise.resolve();
        const revealSyncMs = Number((performance.now() - t0).toFixed(2));
        await window.__frames(3);
        const revealSettleMs = Number((performance.now() - t0).toFixed(2));
        for (const e of po.takeRecords()) cls += e.value;
        po.disconnect();

        const list = document.getElementById('pc-list');
        const feedMid = document.getElementById('pc-feed-mid');
        const fmSc = feedMid.scrollerElement;
        const m30 = feedMid.querySelector('[data-key="m-30"]');
        const feedPin = document.getElementById('pc-feed-pin');
        const fpSc = feedPin.scrollerElement;
        const table = document.getElementById('pc-table');
        const tvp = table.querySelector('[data-part="viewport"]');
        const r50 = table.querySelector('[data-item-key="r-50"]');
        const scMid = document.getElementById('pc-sc-mid');
        const scPin = document.getElementById('pc-sc-pin');
        const scEnd = document.getElementById('pc-sc-end');
        const dist = (s) => Math.max(0, s.scrollHeight - s.clientHeight - s.scrollTop);
        return {
          revealSyncMs, revealSettleMs, cls,
          activeAfterShow: window.__roSpy.activeTargetsIn(wrap),
          listTop: list.scrollTop,
          listScrollH: list.scrollHeight,
          fmRel: m30 ? m30.getBoundingClientRect().top - fmSc.getBoundingClientRect().top : 9999,
          fmPinned: feedMid.pinned.value,
          fmUnread: feedMid.unreadCount.value,
          fpDist: dist(fpSc),
          fpPinned: feedPin.pinned.value,
          fpUnread: feedPin.unreadCount.value,
          fpHasLast: Boolean(feedPin.querySelector('[data-key="p-61"]')),
          tableTop: tvp.scrollTop,
          tableLeft: tvp.scrollLeft,
          r50H: r50 ? Math.round(r50.getBoundingClientRect().height) : 0,
          scMidTop: scMid.scrollTop,
          scMidUnread: scMid.unreadCount.value,
          scPinDist: dist(scPin),
          scPinAtBottom: scPin.atBottom.value,
          scEndTop: scEnd.scrollTop,
          overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      })()`);

      assert.ok((revealed['activeAfterShow'] as number) >= 8, `${mode}: RO targets must re-attach on reveal`);
      assert.ok(Math.abs((revealed['listTop'] as number) - (init['listTop0'] as number)) <= 1, `${mode}: list scrollTop ${revealed['listTop']} vs ${init['listTop0']}`);
      assert.equal(revealed['listScrollH'], init['listScrollH0'], `${mode}: list measured scrollHeight preserved`);
      assert.ok(Math.abs((revealed['fmRel'] as number) - (init['fmRel0'] as number)) <= 1, `${mode}: feedMid anchor drift`);
      assert.equal(revealed['fmPinned'], false, `${mode}: feedMid stays unpinned`);
      assert.equal(revealed['fmUnread'], 2, `${mode}: feedMid unread count`);
      assert.ok((revealed['fpDist'] as number) <= 1, `${mode}: feedPin dist=${revealed['fpDist']}`);
      assert.equal(revealed['fpPinned'], true, `${mode}: feedPin stays pinned`);
      assert.equal(revealed['fpUnread'], 0, `${mode}: feedPin unread=0`);
      assert.equal(revealed['fpHasLast'], true, `${mode}: feedPin shows appended item`);
      assert.ok(Math.abs((revealed['tableTop'] as number) - (init['tableTop0'] as number)) <= 1, `${mode}: table scrollTop ${revealed['tableTop']} vs ${init['tableTop0']}`);
      assert.ok(Math.abs((revealed['tableLeft'] as number) - (init['tableLeft0'] as number)) <= 1, `${mode}: table scrollLeft ${revealed['tableLeft']} vs ${init['tableLeft0']}`);
      assert.equal(revealed['r50H'], 80, `${mode}: table measureRow height preserved`);
      assert.ok(Math.abs((revealed['scMidTop'] as number) - 520) <= 1, `${mode}: scMid scrollTop=${revealed['scMidTop']}`);
      assert.equal(revealed['scMidUnread'], 1, `${mode}: scMid unread`);
      assert.ok((revealed['scPinDist'] as number) <= 1, `${mode}: scPin dist=${revealed['scPinDist']}`);
      assert.equal(revealed['scPinAtBottom'], true, `${mode}: scPin atBottom`);
      assert.ok(Math.abs((revealed['scEndTop'] as number) - (init['scEndTop0'] as number)) <= 1, `${mode}: scEnd scrollTop ${revealed['scEndTop']} vs ${init['scEndTop0']}`);
      assert.equal(revealed['overflowX'], 0, `${mode}: 0px horizontal overflow`);
      assert.equal(revealed['cls'], 0, `${mode}: CLS=${revealed['cls']}`);

      // Now hide at 1440x900, resize to 375x812 (and 443x862), reveal at mobile and check split mode, float clamp, coverage & overflow.
      await cdp.eval<void>(`(async () => {
        window.__roSpy.reset();
        const wrap = document.getElementById('pc-wrap'), pane = document.getElementById('pc-pane');
        const mode = ${JSON.stringify(mode)};
        if (mode === 'div-hidden') wrap.hidden = true;
        else if (mode === 'hidden') pane.hidden = true;
        else pane.setAttribute(mode, 'true');
        await Promise.resolve();
      })()`);
      await setVp(375, 812, true);
      await cdp.eval('window.__frames(2)');
      const mob = await cdp.eval<{
        hiddenCb: number; splitMode: string; pipRight: number; overflowX: number; paneOverflowX: number;
        listCov: CoverageReport; feedCov: CoverageReport; tableCov: CoverageReport; fpDist: number;
      }>(`(async () => {
        const wrap = document.getElementById('pc-wrap'), pane = document.getElementById('pc-pane');
        const hiddenCb = window.__roSpy.countIn(wrap);
        const mode = ${JSON.stringify(mode)};
        if (mode === 'div-hidden') wrap.hidden = false;
        else if (mode === 'hidden') pane.hidden = false;
        else pane.removeAttribute(mode);
        await window.__frames(3);
        const split = document.getElementById('pc-split');
        const pip = document.getElementById('pc-pip').getBoundingClientRect();
        const list = document.getElementById('pc-list');
        const fmSc = document.getElementById('pc-feed-mid').scrollerElement;
        const fpSc = document.getElementById('pc-feed-pin').scrollerElement;
        const tvp = document.getElementById('pc-table').querySelector('[data-part="viewport"]');
        const th = tvp.querySelector('[data-part="header"]').getBoundingClientRect().height;
        return {
          hiddenCb,
          splitMode: split.mode,
          pipRight: Math.round(pip.right),
          overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          paneOverflowX: pane.scrollWidth - pane.clientWidth,
          listCov: window.__coverage(list, ':scope > [data-list-managed]'),
          feedCov: window.__coverage(fmSc, '[data-part="item"]'),
          tableCov: window.__coverage(tvp, '[data-part="row"]', th),
          fpDist: Math.max(0, fpSc.scrollHeight - fpSc.clientHeight - fpSc.scrollTop),
        };
      })()`);

      assert.equal(mob.hiddenCb, 0, `${mode}: 0 RO callbacks hiding 1440->375`);
      assert.equal(mob.splitMode, 'drawer-trail', `${mode}: split switches to drawer-trail on 375 reveal`);
      assert.ok(mob.pipRight <= 375 - 8, `${mode}: free-float pane clamped inside 375px viewport (right=${mob.pipRight})`);
      assert.equal(mob.overflowX, 0, `${mode}: 0px doc overflow at 375`);
      assert.equal(mob.paneOverflowX, 0, `${mode}: 0px pane overflow at 375`);
      assert.ok(mob.fpDist <= 1, `${mode}: feedPin stays pinned at 375 (dist=${mob.fpDist})`);
      for (const [label, cov] of [['list', mob.listCov], ['feed', mob.feedCov], ['table', mob.tableCov]] as const) {
        assert.ok(cov.count > 0 && cov.topGap <= 1 && cov.bottomGap <= 1 && cov.maxInnerGap <= 1 && cov.clipped === 0,
          `${mode} 375 ${label} coverage gap: ${JSON.stringify(cov)}`);
      }

      receipts.push({
        mode,
        activeBefore: init['activeBefore'],
        activeHidden: init['activeAfterHide'],
        hiddenRoCb: whileHidden['roCbAfterAppend'],
        hiddenRoCbTo375: mob.hiddenCb,
        revealSyncMs: revealed['revealSyncMs'],
        cls: revealed['cls'],
        listTopDelta: Number(((revealed['listTop'] as number) - (init['listTop0'] as number)).toFixed(2)),
        feedAnchorDelta: Number(((revealed['fmRel'] as number) - (init['fmRel0'] as number)).toFixed(2)),
        tableTopDelta: Number(((revealed['tableTop'] as number) - (init['tableTop0'] as number)).toFixed(2)),
        scMidTop: revealed['scMidTop'],
        scPinDist: revealed['scPinDist'],
        fpDist: revealed['fpDist'],
      });
    }

    await cdp.eval('window.__pcAc?.abort(); delete window.__pcAc; delete window.__pcCounters;');
    console.log('S6C_RECEIPT ' + JSON.stringify(receipts));
  });

  it('fills wrapping rows with 0px blank gap on 375 -> 1440 reveal, handles 0-sized containers, and mounts hidden popover list rows synchronously', async () => {
    const { cdp } = harness;
    await setVp(375, 812, true);
    await cdp.eval<void>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      const pane = document.createElement('imp-pane');
      pane.id = 'wrap-pane';
      pane.chrome = 'none';
      pane.className = 'pc-wrap-pane';

      const list = document.createElement('imp-list');
      list.id = 'wrap-list';
      list.estimateSize = 40;
      list.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
      list.renderItem = (it) => {
        const d = document.createElement('div');
        d.className = 'pc-wrap-row';
        d.textContent = it.text;
        return d;
      };
      list.items = Array.from({ length: 100 }, (_, i) => ({ id: 'wl-' + i, text: ('item-' + i + ' ').repeat(28) }));

      const feed = document.createElement('imp-feed');
      feed.id = 'wrap-feed';
      feed.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
      feed.renderItem = (it, _i, prev) => {
        const d = prev ?? document.createElement('div');
        d.className = 'pc-wrap-row';
        d.textContent = it.text;
        return d;
      };
      feed.items = Array.from({ length: 100 }, (_, i) => ({ id: 'wf-' + i, text: ('entry-' + i + ' ').repeat(28) }));

      pane.append(list, feed);
      stage.append(pane);
      await window.__frames(3);
      list.scrollToIndex(20, 'start');
      feed.scrollToItem('wf-20', { align: 'start' });
      await window.__frames(3);
      window.__roSpy.reset();
      pane.dataset.paneInactive = 'true';
    })()`);

    await setVp(1440, 900, false);
    await cdp.eval('window.__frames(2)');
    const wide = await cdp.eval<{
      hiddenCb: number; listCov: CoverageReport; feedCov: CoverageReport; listTop: number; feedTop: number; overflowX: number;
    }>(`(async () => {
      const pane = document.getElementById('wrap-pane');
      const hiddenCb = window.__roSpy.countIn(pane);
      delete pane.dataset.paneInactive;
      await window.__frames(3);
      const list = document.getElementById('wrap-list');
      const fsc = document.getElementById('wrap-feed').scrollerElement;
      return {
        hiddenCb,
        listCov: window.__coverage(list, ':scope > [data-list-managed]'),
        feedCov: window.__coverage(fsc, '[data-part="item"]'),
        listTop: list.scrollTop,
        feedTop: fsc.scrollTop,
        overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()`);

    assert.equal(wide.hiddenCb, 0);
    assert.ok(wide.listTop > 0, 'wrapping list must keep non-zero mid-list scrollTop');
    assert.ok(wide.feedTop > 0, 'wrapping feed must keep non-zero mid-feed scrollTop');
    assert.equal(wide.overflowX, 0);
    for (const [label, cov] of [['list', wide.listCov], ['feed', wide.feedCov]] as const) {
      assert.ok(cov.count > 0 && cov.topGap <= 1 && cov.bottomGap <= 1 && cov.maxInnerGap <= 1 && cov.clipped === 0,
        `375->1440 ${label} coverage gap: ${JSON.stringify(cov)}`);
    }

    // 0-sized block-size:0px container (no hidden attr) short-circuits virtualizer/split work and recovers on expand.
    await cdp.eval<void>(`(async () => {
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__zCount = { renders: 0, modes: 0 };
      const box = document.createElement('div');
      box.id = 'zero-box';
      box.style.cssText = 'inline-size:100%;block-size:320px;overflow:hidden;';
      const split = document.createElement('imp-split');
      split.id = 'zero-split';
      split.style.cssText = 'inline-size:100%;block-size:100%;';
      split.breakpoints = [{ belowPx: 700, mode: 'drawer-trail' }];
      split.addEventListener('imp-mode-change', () => { window.__zCount.modes++; });
      const list = document.createElement('imp-list');
      list.id = 'zero-list';
      list.style.cssText = 'inline-size:100%;block-size:100%;min-block-size:0;';
      list.renderItem = (it) => { window.__zCount.renders++; const d = document.createElement('div'); d.style.blockSize = '40px'; d.textContent = it.id; return d; };
      list.items = Array.from({ length: 100 }, (_, i) => ({ id: 'z-' + i }));
      const other = document.createElement('div');
      split.append(list, other);
      box.append(split);
      stage.append(box);
      await window.__frames(3);
      list.scrollToIndex(30, 'start');
      await window.__frames(2);
      window.__zTop0 = list.scrollTop;
      window.__zCount = { renders: 0, modes: 0 };
      box.style.blockSize = '0px';
      await window.__frames(2);
    })()`);

    await setVp(443, 862, true);
    const zeroRes = await cdp.eval<Record<string, unknown>>(`(async () => {
      await window.__frames(2);
      const during = { ...window.__zCount };
      const box = document.getElementById('zero-box');
      const list = document.getElementById('zero-list');
      const split = document.getElementById('zero-split');
      box.style.blockSize = '480px';
      await window.__frames(3);
      const pop = document.createElement('div');
      pop.hidden = true;
      pop.style.cssText = 'inline-size:240px;block-size:200px;';
      const popList = document.createElement('imp-list');
      popList.style.cssText = 'inline-size:100%;block-size:100%;';
      pop.append(popList);
      document.getElementById('stage').append(pop);
      popList.items = Array.from({ length: 20 }, (_, i) => ({ id: 'pop-' + i, title: 'Pool ' + i }));
      pop.hidden = false;
      const syncPopRows = popList.querySelectorAll('[data-list-managed]').length;
      await window.__frames(2);
      const settledPopRows = popList.querySelectorAll('[data-list-managed]').length;
      const out = {
        during,
        modeAfter: split.mode,
        top0: window.__zTop0,
        topAfter: list.scrollTop,
        cov: window.__coverage(list, ':scope > [data-list-managed]'),
        syncPopRows,
        settledPopRows,
        overflowX: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
      delete window.__zCount;
      delete window.__zTop0;
      return out;
    })()`);

    assert.deepEqual(zeroRes['during'], { renders: 0, modes: 0 }, '0-sized container must skip render & split mode passes');
    assert.equal(zeroRes['modeAfter'], 'drawer-trail');
    assert.ok(Math.abs((zeroRes['topAfter'] as number) - (zeroRes['top0'] as number)) <= 1);
    const zCov = zeroRes['cov'] as CoverageReport;
    assert.ok(zCov.count > 0 && zCov.topGap <= 1 && zCov.bottomGap <= 1 && zCov.maxInnerGap <= 1 && zCov.clipped === 0);
    assert.ok((zeroRes['syncPopRows'] as number) >= 3, 'hidden popover list rows available synchronously on open');
    assert.ok((zeroRes['settledPopRows'] as number) >= (zeroRes['syncPopRows'] as number));
    assert.equal(zeroRes['overflowX'], 0);
  });

  it('leaks 0 listeners, ResizeObservers, MutationObservers, rAFs, or timers across 20x mount/hide/show/unmount cycles', async () => {
    const { cdp } = harness;
    await setVp(1280, 800, false);
    const leak = await cdp.eval<Record<string, number>>(`(async () => {
      window.__pcAc?.abort();
      delete window.__pcAc;
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      await window.__frames(2);
      const snap = () => {
        const t = window.__tierA.tracker;
        return {
          listeners: t.listeners, ro: t.ro, mo: t.mo, io: t.io,
          rafs: t.rafs.size, timers: t.timers.size, roTargets: window.__roSpy.activeTargets(),
        };
      };
      const base = snap();
      for (let i = 0; i < 20; i++) {
        const ac = new AbortController();
        const pane = document.createElement('imp-pane');
        pane.label = 'Cycle ' + i;
        pane.style.cssText = 'inline-size:640px;block-size:360px;';
        const split = document.createElement('imp-split');
        split.sizes = [0.5, 0.5];
        const a = document.createElement('imp-pane');
        const b = document.createElement('imp-pane');
        const list = document.createElement('imp-list');
        list.style.blockSize = '120px';
        list.items = Array.from({ length: 20 }, (_, k) => ({ id: 'l' + k, title: 'L' + k }));
        const feed = document.createElement('imp-feed');
        feed.style.blockSize = '120px';
        feed.items = Array.from({ length: 15 }, (_, k) => ({ id: 'f' + k, text: 'F' + k }));
        const sc = document.createElement('imp-scroll');
        sc.pin = 'bottom';
        sc.style.blockSize = '100px';
        const tbl = document.createElement('imp-table');
        tbl.style.blockSize = '120px';
        tbl.columns = [{ id: 'k', header: 'K' }];
        tbl.rows = Array.from({ length: 20 }, (_, k) => ({ id: 'r' + k, k }));
        const kb = document.createElement('div');
        window.__helpers.attachKeyboardScrollAnchor(kb, { signal: ac.signal });
        const pip = document.createElement('imp-pane');
        pip.pin = 'float';
        pip.label = 'PiP';
        a.append(list, feed);
        b.append(sc, tbl, kb);
        split.append(a, b);
        pane.append(split, pip);
        stage.append(pane);
        pane.dataset.paneInactive = 'true';
        await Promise.resolve();
        delete pane.dataset.paneInactive;
        await Promise.resolve();
        if (i % 2 === 0) pane.hidden = true;
        ac.abort();
        pane.remove();
      }
      await window.__frames(2);
      const end = snap();
      return {
        dListeners: end.listeners - base.listeners,
        dRo: end.ro - base.ro,
        dMo: end.mo - base.mo,
        dIo: end.io - base.io,
        dRafs: end.rafs - base.rafs,
        dTimers: end.timers - base.timers,
        roTargets: end.roTargets,
      };
    })()`);

    assert.deepEqual(leak, { dListeners: 0, dRo: 0, dMo: 0, dIo: 0, dRafs: 0, dTimers: 0, roTargets: 0 });
  });
});
