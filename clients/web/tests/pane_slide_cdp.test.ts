/**
 * Headless Chrome CDP regression tests for fast, compositor-only, interruptible
 * slide-in/out transitions on <imp-pane>, <imp-split>, <imp-drawer> (overlay and
 * pin="docked"), <imp-sheet>, and <imp-nav-stack> across desktop (1440x900),
 * tablet (1024x768), and mobile (443x862, 375x812).
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { type CdpHarness, findChromeBin, launchTierAHarness } from './craft_tier_a.ts';

const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const REPO_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const SHELL_CSS = readFileSync(resolve(REPO_DIR, 'packages/workbench/ui/shell.css'), 'utf8');

describe('pane slide-in/out transitions (CDP)', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome not found' : false }, () => {
  let harness: CdpHarness;

  const ev = async <T>(body: string): Promise<T> => {
    const res = (await harness.cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    })) as { result?: { value?: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } };
    if (res.exceptionDetails) {
      throw new Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text ?? 'CDP eval failed');
    }
    return res.result?.value as T;
  };

  const setVp = async (width: number, height: number, mobile = width < 768): Promise<void> => {
    await harness.cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await ev('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  };

  const clickAt = async (x: number, y: number): Promise<void> => {
    await harness.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await harness.cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  };

  const pressEscape = async (): Promise<void> => {
    await harness.cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await harness.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  };

  const resetStage = async (dir: 'ltr' | 'rtl' = 'ltr'): Promise<void> => {
    await harness.cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    await ev(`
      const html = document.documentElement;
      html.setAttribute('data-motion', 'full');
      html.setAttribute('dir', ${JSON.stringify(dir)});
      html.style.removeProperty('--imp-motion-scale');
      html.style.overflow = '';
      document.body.className = 'ps-full';
      const stage = document.getElementById('stage');
      stage.replaceChildren();
      window.__cls.reset();
      await new Promise((r) => requestAnimationFrame(r));
    `);
  };

  before(async () => {
    if (!CHROME) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome binary found');
    harness = await launchTierAHarness({
      componentCss: [
        '/components/icon.css',
        '/components/shell.css',
        '/components/pane.css',
        '/components/split.css',
        '/components/drawer.css',
        '/components/sheet.css',
        '/components/nav_stack.css',
      ],
      componentModules: [
        '/components/shell.js',
        '/components/pane.js',
        '/components/split.js',
        '/components/drawer.js',
        '/components/sheet.js',
        '/components/nav_stack.js',
      ],
      extraHeadHtml: `
        <style>${SHELL_CSS}</style>
        <style>
          html, body { margin: 0; padding: 0; inline-size: 100%; block-size: 100%; }
          body.ps-full { padding: 0; }
          body.ps-full #stage {
            display: block; position: relative; padding: 0; margin: 0;
            inline-size: 100%; block-size: 100dvh; min-inline-size: 0; overflow: clip; box-sizing: border-box;
          }
          .ps-dock-host {
            position: relative; display: flex; inline-size: 100%; block-size: 100%; overflow: clip;
          }
          .ps-dock-main { flex: 1 1 auto; min-inline-size: 0; }
        </style>
        <script>
          (() => {
            let cls = 0;
            let raw = 0;
            const po = new PerformanceObserver((list) => {
              for (const e of list.getEntries()) {
                raw += e.value;
                if (!e.hadRecentInput) cls += e.value;
              }
            });
            po.observe({ type: 'layout-shift', buffered: true });
            window.__cls = {
              reset() { po.takeRecords(); cls = 0; raw = 0; },
              read() {
                for (const e of po.takeRecords()) { raw += e.value; if (!e.hadRecentInput) cls += e.value; }
                return { cls, raw };
              },
            };
            window.__animInfo = (el) => {
              const as = el.getAnimations().filter((a) => a.playState === 'running');
              if (!as.length) return null;
              const a = as[0];
              const kfs = a.effect.getKeyframes();
              const props = [...new Set(kfs.flatMap((k) => Object.keys(k).filter((p) => !['offset', 'computedOffset', 'easing', 'composite'].includes(p))))];
              const tx = (s) => {
                const m = /translate3d\\(([-\\d.]+)(?:px|%),\\s*([-\\d.]+)(?:px|%),\\s*0/.exec(String(s || ''));
                return m ? [Number(m[1]), Number(m[2])] : [0, 0];
              };
              return {
                count: as.length,
                duration: Number(a.effect.getComputedTiming().duration || 0),
                props,
                first: tx(kfs[0]?.transform),
                last: tx(kfs[kfs.length - 1]?.transform),
              };
            };
            window.__ov = () => document.documentElement.scrollWidth - document.documentElement.clientWidth;
            window.__wait = (ms) => new Promise((r) => setTimeout(r, ms));
            window.__waitAnims = async (el) => {
              const as = el.getAnimations();
              if (as.length) await Promise.allSettled(as.map((a) => a.finished));
              await new Promise((r) => setTimeout(r, 20));
            };
          })();
        </script>
      `,
    });
  });

  after(async () => {
    await harness?.close();
  });

  it('desktop 1440x900: <imp-split> collapse/expand, edge-peek, rapid reversal, RTL, drag 0ms, cold mount 0ms, preserveDom & CLS <= 0.01', async () => {
    await setVp(1440, 900, false);
    for (const dir of ['ltr', 'rtl'] as const) {
      await resetStage(dir);
      const sign = dir === 'rtl' ? -1 : 1;
      const r = await ev<{
        mountAnims: number;
        colExit: { duration: number; props: string[]; first: number[]; last: number[] } | null;
        colMidInert: boolean;
        colMidPe: string;
        colMidVis: string;
        colMidW: number;
        colMidOv: number;
        colSettledVis: string;
        colSettledState: string | null;
        expEnter: { duration: number; props: string[]; first: number[]; last: number[] } | null;
        expSettledInert: boolean;
        expSettledPe: string;
        leadExit: { duration: number; last: number[] } | null;
        peekEnter: { duration: number; first: number[] } | null;
        peekExit: { duration: number; last: number[] } | null;
        peekSettledAttr: boolean;
        revEnter: { duration: number; first: number[] } | null;
        revSettled: { inert: boolean; pe: string; hidden: boolean; state: string | null; val: string; scrollTop: number; reparents: number };
        dragAnims: number;
        midSlideRawCls: number;
        btnRect: { x: number; y: number };
      }>(`
        const stage = document.getElementById('stage');
        const sp = document.createElement('imp-split');
        sp.setAttribute('sizes', '0.6 0.4');
        sp.setAttribute('min-px', '200 200');
        sp.setAttribute('collapsible', 'true true');
        const p0 = document.createElement('imp-pane'); p0.id = 'p0'; p0.chrome = 'none';
        const btn = document.createElement('button'); btn.id = 'tog'; btn.textContent = 'Toggle';
        btn.addEventListener('click', () => sp.toggleCollapse(1));
        p0.appendChild(btn);
        const p1 = document.createElement('imp-pane'); p1.id = 'p1'; p1.chrome = 'none';
        const inp = document.createElement('input'); inp.value = 'keep-me';
        const sc = document.createElement('div'); sc.style.cssText = 'overflow-y:auto;height:120px;';
        const tall = document.createElement('div'); tall.style.cssText = 'height:600px;width:100px;'; tall.textContent = 'row'; sc.appendChild(tall);
        p1.append(inp, sc);
        sp.append(p0, p1);
        stage.appendChild(sp);
        const mountAnims = p0.getAnimations().length + p1.getAnimations().length;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        sc.scrollTop = 180;
        let reparents = 0;
        const mo = new MutationObserver((rs) => {
          for (const rec of rs) for (const n of [...rec.addedNodes, ...rec.removedNodes]) if (n === p0 || n === p1) reparents++;
        });
        mo.observe(sp, { childList: true });

        // Collapse trailing pane (index 1 -> end).
        sp.setCollapsed(1, true);
        const colExit = window.__animInfo(p1);
        const csMid = getComputedStyle(p1);
        const colMidInert = p1.inert;
        const colMidPe = csMid.pointerEvents;
        const colMidVis = csMid.visibility;
        const colMidW = Math.round(p1.getBoundingClientRect().width);
        const colMidOv = window.__ov();
        await new Promise((r) => requestAnimationFrame(r));
        window.__cls.reset();
        await window.__waitAnims(p1);
        const midSlideRawCls = window.__cls.read().raw;
        const colSettledVis = getComputedStyle(p1).visibility;
        const colSettledState = p1.dataset.slideState ?? null;

        // Expand trailing pane.
        sp.setCollapsed(1, false);
        const expEnter = window.__animInfo(p1);
        await window.__waitAnims(p1);
        const expSettledInert = p1.inert;
        const expSettledPe = getComputedStyle(p1).pointerEvents;

        // Collapse leading pane (index 0 -> start), then edge-peek open & close.
        sp.setCollapsed(0, true);
        const leadExit = window.__animInfo(p0);
        await window.__waitAnims(p0);
        sp.openPeek(0);
        const peekEnter = window.__animInfo(p0);
        await window.__waitAnims(p0);
        sp.closePeek();
        const peekExit = window.__animInfo(p0);
        await window.__waitAnims(p0);
        const peekSettledAttr = p0.hasAttribute('data-peeking');
        sp.setCollapsed(0, false);
        await window.__waitAnims(p0);

        // Rapid close -> open mid-flight reversal on trailing pane.
        sp.setCollapsed(1, true);
        await window.__wait(40);
        sp.setCollapsed(1, false);
        const revEnter = window.__animInfo(p1);
        await window.__waitAnims(p1);
        const revSettled = {
          inert: p1.inert,
          pe: getComputedStyle(p1).pointerEvents,
          hidden: p1.hidden,
          state: p1.dataset.slideState ?? null,
          val: inp.value,
          scrollTop: sc.scrollTop,
          reparents,
        };

        // Live splitter drag-resize must stay 0ms (0 animations).
        const sep = sp.querySelector('[data-part="separator"]');
        const sr = sep.getBoundingClientRect();
        const cx = sr.left + sr.width / 2, cy = sr.top + sr.height / 2;
        sep.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, isPrimary: true, pointerId: 1, button: 0, clientX: cx, clientY: cy }));
        window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, isPrimary: true, pointerId: 1, clientX: cx - 80, clientY: cy }));
        const dragAnims = p0.getAnimations().length + p1.getAnimations().length;
        window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, isPrimary: true, pointerId: 1, clientX: cx - 80, clientY: cy }));
        mo.disconnect();

        const br = btn.getBoundingClientRect();
        return {
          mountAnims, colExit, colMidInert, colMidPe, colMidVis, colMidW, colMidOv,
          colSettledVis, colSettledState, expEnter, expSettledInert, expSettledPe,
          leadExit, peekEnter, peekExit, peekSettledAttr, revEnter, revSettled,
          dragAnims, midSlideRawCls, btnRect: { x: br.left + br.width / 2, y: br.top + br.height / 2 },
        };
      `);
      assert.equal(r.mountAnims, 0, `${dir}: cold mount must be 0ms`);
      assert.ok(r.colExit && r.colExit.duration >= 100 && r.colExit.duration <= 130, `${dir}: colExit=${JSON.stringify(r.colExit)}`);
      assert.deepEqual(r.colExit.props, ['transform']);
      assert.ok(r.colExit.last[0]! * sign > 0, `${dir}: trailing exit sign ${JSON.stringify(r.colExit.last)}`);
      assert.equal(r.colMidInert, true);
      assert.equal(r.colMidPe, 'none');
      assert.equal(r.colMidVis, 'visible', `${dir}: exiting pane stays visible during slide-out`);
      assert.ok(r.colMidW >= 400, `${dir}: exiting pane keeps width (${r.colMidW}px)`);
      assert.ok(r.colMidOv <= 0, `${dir}: 0px horizontal overflow`);
      assert.equal(r.colSettledVis, 'hidden');
      assert.equal(r.colSettledState, null);
      assert.ok(r.expEnter && r.expEnter.duration >= 140 && r.expEnter.duration <= 180, `${dir}: expEnter=${JSON.stringify(r.expEnter)}`);
      assert.ok(r.expEnter.first[0]! * sign > 0, `${dir}: trailing enter sign`);
      assert.equal(r.expSettledInert, false);
      assert.notEqual(r.expSettledPe, 'none');
      assert.ok(r.leadExit && r.leadExit.last[0]! * sign < 0, `${dir}: leading exit sign`);
      assert.ok(r.peekEnter && r.peekEnter.duration >= 140 && r.peekEnter.duration <= 180 && r.peekEnter.first[0]! * sign < 0, `${dir}: peekEnter=${JSON.stringify(r.peekEnter)}`);
      assert.ok(r.peekExit && r.peekExit.duration >= 100 && r.peekExit.duration <= 130 && r.peekExit.last[0]! * sign < 0, `${dir}: peekExit=${JSON.stringify(r.peekExit)}`);
      assert.equal(r.peekSettledAttr, false);
      assert.ok(r.revEnter && r.revEnter.duration >= 140 && r.revEnter.duration <= 180, `${dir}: revEnter`);
      assert.deepEqual(r.revSettled, { inert: false, pe: 'auto', hidden: false, state: null, val: 'keep-me', scrollTop: 180, reparents: 0 });
      assert.equal(r.dragAnims, 0, `${dir}: splitter drag must be 0ms`);
      assert.ok(r.midSlideRawCls <= 0.01, `${dir}: mid-slide raw CLS ${r.midSlideRawCls}`);

      // Real user-click CLS check.
      await ev('window.__cls.reset();');
      await clickAt(r.btnRect.x, r.btnRect.y);
      await ev('await window.__wait(220);');
      await clickAt(r.btnRect.x, r.btnRect.y);
      const clickCls = await ev<number>('await window.__wait(260); return window.__cls.read().cls;');
      assert.ok(clickCls <= 0.01, `${dir}: click CLS ${clickCls} > 0.01`);
    }
  });

  it('desktop 1440x900 & tablet 1024x768: <imp-drawer> overlay + pin="docked", nested double-slide skip, Escape/backdrop, focus restore & RTL', async () => {
    for (const [w, h, dir] of [[1440, 900, 'ltr'], [1024, 768, 'rtl']] as const) {
      await setVp(w, h, false);
      await resetStage(dir);
      const sign = dir === 'rtl' ? -1 : 1;
      const r = await ev<{
        coldAnims: number;
        dockEnter: { duration: number; first: number[] } | null;
        dockSwapAnims: number;
        dockExit: { duration: number; last: number[] } | null;
        dockMidHidden: boolean;
        dockMidInert: boolean;
        dockMidPe: string;
        dockSettledHidden: boolean;
        nestedAnims: number;
        ovEnter: { duration: number; first: number[] } | null;
        ovMidOv: number;
        revSettled: { open: boolean; hidden: boolean; inert: boolean; pe: string; scrims: number; overflow: string };
      }>(`
        const stage = document.getElementById('stage');
        // Cold-mounted open drawer must be 0ms.
        const cold = document.createElement('imp-drawer');
        cold.setAttribute('side', 'end');
        cold.setAttribute('pin', 'docked');
        cold.setAttribute('open', '');
        stage.appendChild(cold);
        const coldAnims = cold.getAnimations().length;
        cold.remove();

        // Docked drawer slides in/out quickly; item swap while open is 0ms.
        const host = document.createElement('div'); host.className = 'ps-dock-host';
        const main = document.createElement('div'); main.className = 'ps-dock-main';
        const opener = document.createElement('button'); opener.id = 'opener'; opener.textContent = 'Open';
        main.appendChild(opener);
        const dock = document.createElement('imp-drawer');
        dock.side = 'end'; dock.pin = 'docked'; dock.title = 'Item 1';
        host.append(main, dock);
        stage.appendChild(host);
        await new Promise((r) => requestAnimationFrame(r));
        dock.show();
        const dockEnter = window.__animInfo(dock);
        await window.__waitAnims(dock);
        dock.title = 'Item 2';
        const dockSwapAnims = dock.getAnimations().length;
        dock.close();
        const dockExit = window.__animInfo(dock);
        const dockMidHidden = dock.hidden;
        const dockMidInert = dock.inert;
        const dockMidPe = getComputedStyle(dock).pointerEvents;
        await window.__waitAnims(dock);
        const dockSettledHidden = dock.hidden;

        // Docked drawer inside imp-pane[data-slide-side] skips double-slide.
        const outer = document.createElement('imp-pane');
        outer.dataset.slideSide = 'end';
        const nested = document.createElement('imp-drawer');
        nested.side = 'end'; nested.pin = 'docked';
        outer.appendChild(nested);
        stage.appendChild(outer);
        nested.show();
        const nestedAnims = nested.getAnimations().length;
        nested.close();
        outer.remove();

        // Overlay drawer: open -> close -> open mid-flight, then leave open for Escape test.
        const ov = document.createElement('imp-drawer');
        ov.id = 'ov'; ov.side = 'end'; ov.title = 'Overlay';
        const inside = document.createElement('button'); inside.textContent = 'Inside'; inside.setAttribute('data-initial-focus', '');
        ov.appendChild(inside);
        stage.appendChild(ov);
        opener.focus();
        ov.show();
        const ovEnter = window.__animInfo(ov);
        const ovMidOv = window.__ov();
        await window.__wait(40);
        ov.close();
        await window.__wait(30);
        ov.show();
        await window.__waitAnims(ov);
        const revSettled = {
          open: ov.open, hidden: ov.hidden, inert: ov.inert,
          pe: getComputedStyle(ov).pointerEvents,
          scrims: document.querySelectorAll('.imp-drawer-scrim').length,
          overflow: document.documentElement.style.overflow,
        };
        return {
          coldAnims, dockEnter, dockSwapAnims, dockExit, dockMidHidden, dockMidInert, dockMidPe, dockSettledHidden,
          nestedAnims, ovEnter, ovMidOv, revSettled,
        };
      `);
      assert.equal(r.coldAnims, 0, `${w}/${dir}: cold-mounted drawer must be 0ms`);
      assert.ok(r.dockEnter && r.dockEnter.duration >= 140 && r.dockEnter.duration <= 180 && r.dockEnter.first[0]! * sign > 0, `${w}/${dir}: dockEnter=${JSON.stringify(r.dockEnter)}`);
      assert.equal(r.dockSwapAnims, 0, `${w}/${dir}: docked item swap must be 0ms`);
      assert.ok(r.dockExit && r.dockExit.duration >= 100 && r.dockExit.duration <= 130 && r.dockExit.last[0]! * sign > 0, `${w}/${dir}: dockExit=${JSON.stringify(r.dockExit)}`);
      assert.equal(r.dockMidHidden, false);
      assert.equal(r.dockMidInert, true);
      assert.equal(r.dockMidPe, 'none');
      assert.equal(r.dockSettledHidden, true);
      assert.equal(r.nestedAnims, 0, `${w}/${dir}: nested docked drawer inside sliding pane skips double-slide`);
      assert.ok(r.ovEnter && r.ovEnter.duration >= 140 && r.ovEnter.duration <= 180 && r.ovEnter.first[0]! * sign > 0, `${w}/${dir}: ovEnter=${JSON.stringify(r.ovEnter)}`);
      assert.ok(r.ovMidOv <= 0);
      assert.deepEqual(r.revSettled, { open: true, hidden: false, inert: false, pe: 'auto', scrims: 1, overflow: 'hidden' });

      // Escape closes with immediate focus restore & inert, then cleans scrim + scroll lock.
      await pressEscape();
      const esc = await ev<{
        focusId: string; midInert: boolean; midHidden: boolean;
        exitDur: number; settledHidden: boolean; scrims: number; overflow: string; cls: number;
      }>(`
        const ov = document.getElementById('ov');
        const info = window.__animInfo(ov);
        const focusId = document.activeElement?.id ?? '';
        const midInert = ov.inert;
        const midHidden = ov.hidden;
        await window.__waitAnims(ov);
        return {
          focusId, midInert, midHidden,
          exitDur: info?.duration ?? 0,
          settledHidden: ov.hidden,
          scrims: document.querySelectorAll('.imp-drawer-scrim').length,
          overflow: document.documentElement.style.overflow,
          cls: window.__cls.read().cls,
        };
      `);
      assert.equal(esc.focusId, 'opener', `${w}/${dir}: Escape restores opener focus immediately`);
      assert.equal(esc.midInert, true);
      assert.equal(esc.midHidden, false);
      assert.ok(esc.exitDur >= 100 && esc.exitDur <= 130, `${w}/${dir}: overlay exitDur=${esc.exitDur}`);
      assert.equal(esc.settledHidden, true);
      assert.equal(esc.scrims, 0);
      assert.equal(esc.overflow, '');
      assert.ok(esc.cls <= 0.01, `${w}/${dir}: CLS ${esc.cls}`);
    }
  });

  it('mobile 443x862 & 375x812: <imp-sheet> vertical/side slide, reopen pointer-events fix, <imp-nav-stack> push/pop + RTL, <imp-split> nav-stack vs tabs 0ms', async () => {
    for (const [w, h, dir] of [[443, 862, 'ltr'], [375, 812, 'rtl']] as const) {
      await setVp(w, h, true);
      await resetStage(dir);
      const sign = dir === 'rtl' ? -1 : 1;
      const r = await ev<{
        shCold: number;
        shEnter: { duration: number; first: number[] } | null;
        shExit: { duration: number; last: number[] } | null;
        shMidPe: string;
        shMidInert: boolean;
        shReopenPe: string;
        shReopenInlinePe: string;
        shAfterClose: { hidden: boolean; scrims: number; overflow: string };
        shSideFirstX: number;
        navInit: number;
        navPush: { duration: number; first: number[] } | null;
        navSwap: number;
        navPop: { duration: number; last: number[] } | null;
        navPopMidPe: string;
        navPopMidInert: boolean;
        navFocusId: string;
        navRev: { depth: number; hidden: boolean; inert: boolean; pe: string };
        spNavEnter: { duration: number; first: number[] } | null;
        spNavExit: { duration: number; last: number[] } | null;
        spTabsAnims: number;
        ov: number;
        cls: number;
      }>(`
        const stage = document.getElementById('stage');
        // Sheet cold mount 0ms.
        const scold = document.createElement('imp-sheet');
        scold.setAttribute('open', '');
        stage.appendChild(scold);
        const shCold = scold.getAnimations().length;
        scold.remove();

        // Bottom sheet enter, exit, full-close -> reopen (no pointer-events: none leak!).
        const sh = document.createElement('imp-sheet');
        sh.side = 'bottom'; sh.title = 'Sheet';
        stage.appendChild(sh);
        sh.show();
        const shEnter = window.__animInfo(sh);
        await window.__waitAnims(sh);
        sh.close();
        const shExit = window.__animInfo(sh);
        const shMidPe = getComputedStyle(sh).pointerEvents;
        const shMidInert = sh.inert;
        await window.__waitAnims(sh);
        sh.show();
        await window.__waitAnims(sh);
        const shReopenPe = getComputedStyle(sh).pointerEvents;
        const shReopenInlinePe = sh.style.pointerEvents;
        // Backdrop click dismiss.
        document.querySelector('.imp-sheet-scrim').click();
        await window.__waitAnims(sh);
        const shAfterClose = {
          hidden: sh.hidden,
          scrims: document.querySelectorAll('.imp-sheet-scrim').length,
          overflow: document.documentElement.style.overflow,
        };
        sh.side = 'start';
        sh.show();
        const shSideFirstX = window.__animInfo(sh)?.first[0] ?? 0;
        sh.remove();

        // Nav stack push/pop, same-depth swap 0ms, rapid pop->push reversal.
        const nav = document.createElement('imp-nav-stack');
        nav.style.blockSize = '50%';
        const v1 = document.createElement('div'); v1.dataset.view = 'root';
        const b1 = document.createElement('button'); b1.id = 'nb1'; b1.textContent = 'Go'; v1.appendChild(b1);
        const v2 = document.createElement('div'); v2.dataset.view = 'd1';
        const b2 = document.createElement('button'); b2.textContent = 'D1'; v2.appendChild(b2);
        const v3 = document.createElement('div'); v3.dataset.view = 'd2';
        nav.append(v1, v2, v3);
        nav.stack = [{ id: 'root' }];
        stage.appendChild(nav);
        const navInit = v1.getAnimations().length + v2.getAnimations().length;
        b1.focus();
        nav.push({ id: 'd1' });
        const navPush = window.__animInfo(v2);
        await window.__waitAnims(v2);
        nav.stack = [{ id: 'root' }, { id: 'd2' }];
        const navSwap = v2.getAnimations().length + v3.getAnimations().length;
        nav.pop();
        const navPop = window.__animInfo(v3);
        const navPopMidPe = getComputedStyle(v3).pointerEvents;
        const navPopMidInert = v3.inert;
        const navFocusId = document.activeElement?.id ?? '';
        await window.__wait(30);
        nav.push({ id: 'd2' });
        await window.__waitAnims(v3);
        const navRev = { depth: nav.stack.length, hidden: v3.hidden, inert: v3.inert, pe: getComputedStyle(v3).pointerEvents };

        // Split nav-stack mode slides horizontally; tabs mode stays 0ms.
        const sp = document.createElement('imp-split');
        sp.style.blockSize = '50%';
        sp.setAttribute('breakpoints', '700:nav-stack');
        const a = document.createElement('imp-pane'); a.chrome = 'none';
        const b = document.createElement('imp-pane'); b.chrome = 'none';
        sp.append(a, b);
        stage.appendChild(sp);
        await new Promise((r) => requestAnimationFrame(r));
        sp.activePane = 1;
        const spNavEnter = window.__animInfo(b);
        await window.__waitAnims(b);
        sp.activePane = 0;
        const spNavExit = window.__animInfo(b);
        await window.__waitAnims(b);
        sp.setAttribute('breakpoints', '700:tabs');
        sp.activePane = 1;
        const spTabsAnims = a.getAnimations().length + b.getAnimations().length;

        return {
          shCold, shEnter, shExit, shMidPe, shMidInert, shReopenPe, shReopenInlinePe, shAfterClose, shSideFirstX,
          navInit, navPush, navSwap, navPop, navPopMidPe, navPopMidInert, navFocusId, navRev,
          spNavEnter, spNavExit, spTabsAnims, ov: window.__ov(), cls: window.__cls.read().cls,
        };
      `);
      assert.equal(r.shCold, 0, `${w}/${dir}: cold sheet 0ms`);
      assert.ok(r.shEnter && r.shEnter.duration >= 140 && r.shEnter.duration <= 180 && r.shEnter.first[1]! > 0, `${w}/${dir}: shEnter=${JSON.stringify(r.shEnter)}`);
      assert.ok(r.shExit && r.shExit.duration >= 100 && r.shExit.duration <= 130 && r.shExit.last[1]! > 0, `${w}/${dir}: shExit=${JSON.stringify(r.shExit)}`);
      assert.equal(r.shMidPe, 'none');
      assert.equal(r.shMidInert, true);
      assert.equal(r.shReopenPe, 'auto', `${w}/${dir}: sheet must not stay pointer-events: none after reopen`);
      assert.equal(r.shReopenInlinePe, '');
      assert.deepEqual(r.shAfterClose, { hidden: true, scrims: 0, overflow: '' });
      assert.ok(r.shSideFirstX * sign < 0, `${w}/${dir}: start sheet sign ${r.shSideFirstX}`);
      assert.equal(r.navInit, 0);
      assert.ok(r.navPush && r.navPush.duration >= 140 && r.navPush.duration <= 180 && r.navPush.first[0]! * sign > 0, `${w}/${dir}: navPush=${JSON.stringify(r.navPush)}`);
      assert.equal(r.navSwap, 0, `${w}/${dir}: same-depth nav-stack swap 0ms`);
      assert.ok(r.navPop && r.navPop.duration >= 100 && r.navPop.duration <= 130 && r.navPop.last[0]! * sign > 0, `${w}/${dir}: navPop=${JSON.stringify(r.navPop)}`);
      assert.equal(r.navPopMidPe, 'none', `${w}/${dir}: exiting nav-stack view must be non-hit-testable`);
      assert.equal(r.navPopMidInert, true);
      assert.equal(r.navFocusId, 'nb1');
      assert.deepEqual(r.navRev, { depth: 2, hidden: false, inert: false, pe: 'auto' });
      assert.ok(r.spNavEnter && r.spNavEnter.duration >= 140 && r.spNavEnter.duration <= 180 && r.spNavEnter.first[0]! * sign > 0, `${w}/${dir}: spNavEnter=${JSON.stringify(r.spNavEnter)}`);
      assert.ok(r.spNavExit && r.spNavExit.duration >= 100 && r.spNavExit.duration <= 130 && r.spNavExit.last[0]! * sign > 0, `${w}/${dir}: spNavExit=${JSON.stringify(r.spNavExit)}`);
      assert.equal(r.spTabsAnims, 0, `${w}/${dir}: lateral tabs switch 0ms`);
      assert.ok(r.ov <= 0);
      assert.ok(r.cls <= 0.01, `${w}/${dir}: CLS ${r.cls}`);
    }
  });

  it('settles all 5 primitives synchronously in 0ms under prefers-reduced-motion: reduce, data-motion="none", and --imp-motion-scale: 0', async () => {
    await setVp(1440, 900, false);
    for (const mode of ['os-reduce', 'attr-none', 'scale-zero'] as const) {
      await resetStage('ltr');
      if (mode === 'os-reduce') {
        await ev(`document.documentElement.removeAttribute('data-motion');`);
        await harness.cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
      } else if (mode === 'attr-none') {
        await ev(`document.documentElement.setAttribute('data-motion', 'none');`);
      } else {
        await ev(`document.documentElement.style.setProperty('--imp-motion-scale', '0');`);
      }
      const r = await ev<{
        anims: number;
        drwHidden: boolean;
        shHidden: boolean;
        navHidden: boolean;
        spVis: string;
        paneDone: boolean;
        cssScale: string;
      }>(`
        const stage = document.getElementById('stage');
        let anims = 0;
        const sp = document.createElement('imp-split'); sp.setAttribute('collapsible', 'true true');
        const p0 = document.createElement('imp-pane'); const p1 = document.createElement('imp-pane');
        sp.append(p0, p1); stage.appendChild(sp);
        sp.setCollapsed(1, true); anims += p1.getAnimations().length;
        const spVis = getComputedStyle(p1).visibility;
        let paneDone = false;
        p0.slide(false, { side: 'start', onSettled: () => { paneDone = true; } });
        anims += p0.getAnimations().length;

        const drw = document.createElement('imp-drawer'); drw.pin = 'docked'; stage.appendChild(drw);
        drw.show(); anims += drw.getAnimations().length;
        drw.close(); anims += drw.getAnimations().length;

        const sh = document.createElement('imp-sheet'); stage.appendChild(sh);
        sh.show(); anims += sh.getAnimations().length;
        sh.close(); anims += sh.getAnimations().length;

        const nav = document.createElement('imp-nav-stack');
        const v1 = document.createElement('div'); v1.dataset.view = 'a';
        const v2 = document.createElement('div'); v2.dataset.view = 'b';
        nav.append(v1, v2); nav.stack = [{ id: 'a' }]; stage.appendChild(nav);
        nav.push({ id: 'b' }); anims += v2.getAnimations().length;
        nav.pop(); anims += v2.getAnimations().length;

        return {
          anims,
          drwHidden: drw.hidden,
          shHidden: sh.hidden,
          navHidden: v2.hidden,
          spVis,
          paneDone,
          cssScale: getComputedStyle(document.documentElement).getPropertyValue('--imp-motion-scale').trim(),
        };
      `);
      assert.deepEqual(r, { anims: 0, drwHidden: true, shHidden: true, navHidden: true, spVis: 'hidden', paneDone: true, cssScale: '0' }, mode);
    }
  });
});
