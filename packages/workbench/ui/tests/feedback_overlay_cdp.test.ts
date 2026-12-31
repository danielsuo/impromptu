// Focused CDP regression suite verifying tapping/clicking the fixed topbar Feedback trigger
// preserves and captures open drawers, sheets, dialogs, scrims, menus, native popover="auto",
// filter boxes, tooltips, and the omnibox attachment picker without dismissing them (task-187).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsParseFeedbackCommit, type ParsedFeedbackAttachment } from '../../../../clients/web/tests/direct_store_seed.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const EXT_URL = process.env['IMP_BASE_URL']?.trim() || '';
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_FB_SHOT_DIR']?.trim() || '';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !EXT_URL && !IMP_BIN && !REQUIRE ? 'IMP_BIN/IMP_BASE_URL unavailable' : false;

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
});

interface Cdp {
  send(m: string, p?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(m: string, fn: (p: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
  await new Promise<void>((res, rej) => { ws.addEventListener('open', () => res(), { once: true }); ws.addEventListener('error', rej, { once: true }); });
  let seq = 0;
  const pend = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as { id?: number; method?: string; params?: Record<string, unknown>; result?: Record<string, unknown>; error?: { message?: string } };
    if (typeof m.id === 'number') {
      const p = pend.get(m.id); pend.delete(m.id);
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => { const id = ++seq; pend.set(id, { res, rej }); ws.send(JSON.stringify({ id, method, params })); }),
    on: (m, fn) => { subs.set(m, [...(subs.get(m) ?? []), fn]); },
    close: () => ws.close(),
  };
}

describe('Feedback tap preserves and captures open overlays (task-187)', { skip: SKIP }, () => {
  let baseUrl = EXT_URL, srvTmp = '', chrTmp = '';
  let srv: ChildProcess | null = null, chr: ChildProcess | null = null, cdp!: Cdp;
  const errors: string[] = [];

  const ev = async <T = unknown>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };
  const tap = async (x: number, y: number): Promise<void> => {
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y, id: 1 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  };
  const click = async (x: number, y: number): Promise<void> => {
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, button: 'none' });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', buttons: 1, clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', buttons: 0, clickCount: 1 });
  };
  const esc = async (): Promise<void> => {
    await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  };
  const fbCenter = () => ev<{ x: number; y: number; hasPop: boolean; parent: string }>(
    `const b=document.querySelector('#imp-wb-feedback-btn'),r=b.getBoundingClientRect();return{x:r.left+r.width/2,y:r.top+r.height/2,hasPop:b.hasAttribute('popover'),parent:b.parentElement?.className||''};`,
  );
  const waitFb = async (expand = true): Promise<void> => {
    const ok = await ev<boolean>(`
      let d=null;for(let i=0;i<120;i++){d=document.querySelector('#workbench-feedback-dialog');if(d?.open&&d.dialogElement?.open)break;await new Promise(r=>setTimeout(r,30));}
      if(!d?.open)return false;
      if(${expand}){const t=d.querySelector('[data-action="toggle-screenshot"]');if(t?.getAttribute('aria-expanded')!=='true')t.click();
        for(let i=0;i<120;i++){const a=d.querySelector('imp-canvas-annotator');if(a?.naturalWidth>0)break;await new Promise(r=>setTimeout(r,30));}}
      await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));
      return !${expand}||Boolean(d.querySelector('imp-canvas-annotator')?.naturalWidth>0);
    `);
    assert.equal(ok, true, 'feedback modal should open');
  };
  const waitFbClosed = async (): Promise<void> => {
    const ok = await ev<boolean>(`for(let i=0;i<100;i++){if(!document.querySelector('imp-dialog[data-widget="workbench.feedback"]'))break;await new Promise(r=>setTimeout(r,25));}await new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)));return !document.querySelector('imp-dialog[data-widget="workbench.feedback"]');`);
    assert.equal(ok, true, 'feedback modal should close');
  };
  const sampleBoth = (x: number, y: number) => ev<{ raw: number[]; preview: number[] }>(`
    const toBlob = (src) => {
      if (src instanceof Blob) return src;
      const bin = atob(src.slice(src.indexOf(',') + 1));
      const buf = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) buf[i] = bin.charCodeAt(i);
      return new Blob([buf], { type: 'image/png' });
    };
    const read = async (src) => {
      const bmp = await createImageBitmap(toBlob(src));
      const cv = document.createElement('canvas'); cv.width = bmp.width; cv.height = bmp.height;
      const ctx = cv.getContext('2d'); ctx.drawImage(bmp, 0, 0);
      const d = ctx.getImageData(Math.round(${x}*bmp.width/innerWidth), Math.round(${y}*bmp.height/innerHeight), 1, 1).data;
      return [d[0], d[1], d[2]];
    };
    const cap = window.__impWorkbench.feedback.lastCapture.peek();
    const annot = document.querySelector('#workbench-feedback-dialog imp-canvas-annotator');
    return { raw: await read(cap.dataUrl), preview: await read(await annot.exportBlob('image/png')) };
  `);
  const saveShot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    mkdirSync(SHOT_DIR, { recursive: true });
    const r = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, name), Buffer.from(String(r['data'] ?? ''), 'base64'));
  };
  const load = async (width: number, height: number, dpr: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    const ok = await ev<boolean>(`for(let i=0;i<150;i++){if(document.querySelector('#imp-wb-feedback-btn')&&window.__impWorkbench)return true;await new Promise(r=>setTimeout(r,40));}return false;`);
    assert.equal(ok, true, 'workbench mounted');
  };

  before(async () => {
    assert.ok(CHROME);
    if (!baseUrl) {
      assert.ok(IMP_BIN);
      const port = await allocPort(); baseUrl = `http://127.0.0.1:${port}`;
      srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fb-ov-s-'));
      const cfg = join(srvTmp, 'config.toml');
      // IMP_UI_ASSETS_ROOT serves workspace packages/workbench/ while keeping first-party trust (no [plugins].paths).
      writeFileSync(cfg, `[ui]\nfrontend_dir = ${JSON.stringify(join(REPO_ROOT, 'clients', 'web'))}\n`);
      const env: NodeJS.ProcessEnv = { ...process.env };
      for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
      Object.assign(env, { HOME: join(srvTmp, 'home'), XDG_CONFIG_HOME: join(srvTmp, 'home/.config'), IMP_REPO_ROOT: REPO_ROOT, IMP_UI_ASSETS_ROOT: REPO_ROOT, IMP_STORE_NO_DAEMON: '1' });
      const dataDir = join(srvTmp, 'data');
      mkdirSync(dataDir, { recursive: true });
      srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', join(dataDir, 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-hot-reload'], { cwd: REPO_ROOT, env, stdio: 'ignore' });
      for (let i = 0; i < 120; i++) { try { if ((await fetch(`${baseUrl}/`)).ok) break; } catch {} await new Promise((r) => setTimeout(r, 100)); }
    }
    const cPort = await allocPort(); chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-fb-ov-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
    let wsUrl = '';
    for (let i = 0; i < 120 && !wsUrl; i++) {
      try { const l = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>; wsUrl = l.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? ''; } catch {}
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    cdp = await openCdp(wsUrl);
    await cdp.send('Page.enable'); await cdp.send('Runtime.enable'); await cdp.send('Network.enable');
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: `window.__winErrs=[];window.addEventListener('error',e=>window.__winErrs.push(String(e.message||e)));` });
    cdp.on('Runtime.exceptionThrown', (p) => errors.push(`exc:${JSON.stringify(p)}`));
    cdp.on('Runtime.consoleAPICalled', (p) => { if (p['type'] === 'error') errors.push(`con:${JSON.stringify(p['args'])}`); });
    cdp.on('Network.responseReceived', (p) => { const r = p['response'] as { status?: number; url?: string } | undefined; if (r && (r.status ?? 0) >= 400) errors.push(`http:${r.status}:${r.url}`); });
  });

  after(async () => {
    try { cdp?.close(); } catch {}
    await Promise.all([chr, srv].map((p) => {
      if (!p || p.exitCode !== null || p.signalCode !== null) return Promise.resolve();
      const exited = new Promise<void>((r) => p.once('exit', () => r()));
      p.kill('SIGKILL');
      return exited;
    }));
    if (srvTmp) rmSync(srvTmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    if (chrTmp) rmSync(chrTmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  it('mobile 443x862 touch tap preserves & captures drawer+menu, sheet, generic scrim, dialog, and respects end drawer', async () => {
    await load(443, 862, 2.44, true);

    // 1. Start modal <imp-drawer> + nested <imp-menu> (mirrors mobile Channels drawer + row menu).
    const pts = await ev<{ dx: number; dy: number; mx: number; my: number }>(`
      await Promise.all([import('@imp/components/drawer.js'), import('@imp/components/menu.js')]);
      const d = document.createElement('imp-drawer'); d.id='t-drw'; d.side='start'; d.size='sm'; d.modal=true; d.title='Channels';
      const box = document.createElement('div'); box.style.cssText='width:120px;height:80px;background:rgb(255,140,0)';
      const more = document.createElement('button'); more.id='t-more'; more.textContent='More';
      d.append(box, more); document.body.append(d); d.show();
      await new Promise(r=>setTimeout(r,450));
      const m = document.createElement('imp-menu'); m.id='t-menu'; m.items=[{id:'mute',label:'Mute channel'}];
      m.style.backgroundColor='rgb(0,200,120)'; document.body.append(m); m.show(more);
      await new Promise(r=>setTimeout(r,200));
      const br=box.getBoundingClientRect(), mr=m.getBoundingClientRect();
      return { dx:br.left+br.width/2, dy:br.top+br.height/2, mx:mr.left+8, my:mr.top+8 };
    `);
    const fb = await fbCenter();
    assert.deepEqual({ hasPop: fb.hasPop, parent: fb.parent }, { hasPop: false, parent: 'imp-wb-topbar-right' });

    // Drag-off from scrim over feedback button neither opens feedback nor dismisses drawer/menu.
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: fb.x, y: fb.y, id: 1 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 320, y: 200, id: 1 }] });
    await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await new Promise((r) => setTimeout(r, 80));
    assert.deepEqual(await ev(`return [Boolean(document.querySelector('#t-drw')?.open), Boolean(document.querySelector('#t-menu')?.open), Boolean(document.querySelector('#workbench-feedback-dialog'))];`), [true, true, false]);

    // Real touch tap on feedback through drawer scrim keeps BOTH drawer and menu open & captures them.
    await tap(fb.x, fb.y);
    await waitFb(true);
    const drwPx = await sampleBoth(pts.dx, pts.dy);
    const menuPx = await sampleBoth(pts.mx, pts.my);
    for (const px of [drwPx.raw, drwPx.preview]) assert.ok(px[0]! > 200 && px[1]! > 90 && px[2]! < 60, `drawer px ${px}`);
    for (const px of [menuPx.raw, menuPx.preview]) assert.ok(px[0]! < 60 && px[1]! > 150 && px[2]! > 70, `menu px ${px}`);
    await saveShot('mobile-443x862-drawer-menu-captured.png');

    await esc(); await waitFbClosed();
    const afterDrw = await ev<{ drw: boolean; menu: boolean; inert: boolean; focusIn: boolean }>(`
      const { isElementInert } = await import('@imp/core/focus.js');
      const d=document.querySelector('#t-drw'), m=document.querySelector('#t-menu'), ae=document.activeElement;
      return { drw:Boolean(d?.open), menu:Boolean(m?.open), inert:isElementInert(d)||isElementInert(m), focusIn:Boolean(m?.contains(ae)||d?.contains(ae)) };
    `);
    assert.deepEqual(afterDrw, { drw: true, menu: true, inert: false, focusIn: true });

    // Normal outside tap on scrim still dismisses menu first, then drawer.
    await tap(360, 400); await new Promise((r) => setTimeout(r, 120));
    assert.deepEqual(await ev(`return [Boolean(document.querySelector('#t-drw')?.open), Boolean(document.querySelector('#t-menu')?.open)];`), [true, false]);
    await tap(360, 400); await new Promise((r) => setTimeout(r, 120));
    assert.equal(await ev(`const ok=!document.querySelector('#t-drw')?.open;document.querySelector('#t-drw')?.remove();document.querySelector('#t-menu')?.remove();return ok;`), true);

    // 2. End-side drawer covers top-right feedback button: tapping its rect must NOT open feedback.
    await ev(`const d=document.createElement('imp-drawer');d.id='t-end';d.side='end';d.size='md';d.title='End';document.body.append(d);d.show();await new Promise(r=>setTimeout(r,450));`);
    await tap(fb.x, fb.y); await new Promise((r) => setTimeout(r, 150));
    assert.equal(await ev(`const open=Boolean(document.querySelector('#workbench-feedback-dialog'));document.querySelector('#t-end')?.remove();return open;`), false);

    // 3. Modal <imp-sheet> + mid-spring WAAPI capture + modal <imp-dialog> ::backdrop + generic scrim with doc-capture Escape.
    const shPt = await ev<{ x: number; y: number }>(`
      await import('@imp/components/sheet.js');
      const s=document.createElement('imp-sheet');s.id='t-sh';s.modal=true;s.title='Sheet';
      const b=document.createElement('div');b.style.cssText='width:120px;height:80px;background:rgb(120,40,240)';
      s.append(b);document.body.append(s);s.show();await new Promise(r=>setTimeout(r,450));
      // Simulate an active WAAPI transform overriding a stale off-screen inline CSS variable.
      s.style.setProperty('--_sheet-y','900px');
      s.animate([{transform:'translate3d(0,0,0)'},{transform:'translate3d(0,0,0)'}],{duration:5000,fill:'forwards'});
      await new Promise(r=>requestAnimationFrame(r));
      const r=b.getBoundingClientRect();return{x:r.left+r.width/2,y:r.top+r.height/2};
    `);
    await tap(fb.x, fb.y); await waitFb(true);
    const shPx = await sampleBoth(shPt.x, shPt.y);
    assert.ok(shPx.raw[2]! > 190 && shPx.raw[0]! > 70 && shPx.raw[1]! < 90, `WAAPI sheet px ${shPx.raw}`);
    await esc(); await waitFbClosed();
    assert.equal(await ev(`const ok=Boolean(document.querySelector('#t-sh')?.open);document.querySelector('#t-sh')?.remove();return ok;`), true);

    const dlgPt = await ev<{ x: number; y: number }>(`
      await import('@imp/components/dialog.js');
      const d=document.createElement('imp-dialog');d.id='t-dlg';d.title='Edit';
      const b=document.createElement('div');b.style.cssText='width:120px;height:80px;background:rgb(255,0,200)';
      const inp=document.createElement('input');inp.id='t-di';d.append(b,inp);document.body.append(d);d.show();inp.focus();
      await new Promise(r=>setTimeout(r,260));const r=b.getBoundingClientRect();return{x:r.left+r.width/2,y:r.top+r.height/2};
    `);
    await tap(fb.x, fb.y); await waitFb(true);
    const dlgPx = await sampleBoth(dlgPt.x, dlgPt.y);
    assert.ok(dlgPx.raw[0]! > 200 && dlgPx.raw[1]! < 60 && dlgPx.raw[2]! > 150, `dialog px ${dlgPx.raw}`);
    await esc(); await waitFbClosed();
    assert.deepEqual(await ev(`const d=document.querySelector('#t-dlg');const r=[Boolean(d?.open),Boolean(d?.contains(document.activeElement))];d?.remove();return r;`), [true, true]);

    // Generic translucent scrim (no data-focus-live) + doc-capture pointerdown/Escape + native popover="auto" touch tap.
    await ev(`
      window.__rxOpen=true; window.__rxAc=new AbortController(); const sig=window.__rxAc.signal;
      const sc=document.createElement('div');sc.id='t-sc';sc.style.cssText='position:fixed;inset:0;z-index:30;background:rgba(0,0,0,0.5)';
      sc.addEventListener('click',()=>{window.__rxOpen=false;},{signal:sig});
      document.addEventListener('pointerdown',()=>{window.__rxOpen=false;},{capture:true,signal:sig});
      document.addEventListener('keydown',e=>{if(e.key==='Escape'){window.__rxOpen=false;e.stopImmediatePropagation();}},{capture:true,signal:sig});
      const ap=document.createElement('div');ap.id='t-map';ap.setAttribute('popover','auto');ap.style.cssText='position:fixed;left:40px;top:300px;width:90px;height:60px;margin:0';
      document.body.append(sc,ap); ap.showPopover();
    `);
    await tap(fb.x, fb.y); await waitFb(false);
    assert.deepEqual(await ev(`return [window.__rxOpen, document.querySelector('#t-map')?.matches(':popover-open')];`), [true, true], 'generic scrim + auto popover touch tap must not dismiss');
    await esc(); await waitFbClosed();
    assert.deepEqual(await ev(`const r=[window.__rxOpen, document.querySelector('#t-map')?.matches(':popover-open'), document.querySelector('#t-map')?.getAttribute('popover')];window.__rxAc.abort();document.querySelector('#t-sc')?.remove();document.querySelector('#t-map')?.remove();return r;`), [true, true, 'auto'], 'Escape closes feedback, not background capture listener');

    assert.deepEqual(await ev(`return window.__winErrs;`), [], 'zero window/ResizeObserver errors on mobile');
    assert.deepEqual(errors, []);
  });

  it('desktop 1440x900 click preserves native popover="auto", filter box, focus popover, tooltip, and attachment picker', async () => {
    await load(1440, 900, 1, false);
    const pts = await ev<{ p1: [number, number]; p2: [number, number]; ap: [number, number]; flt: [number, number]; tip: [number, number]; bm: [number, number] }>(`
      await Promise.all([import('@imp/components/filter_box.js'), import('@imp/components/tooltip.js')]);
      const sheet=new CSSStyleSheet();
      sheet.replaceSync('#t-p1:popover-open > .t-sw{background:rgb(0,210,240);}#t-p2:popover-open{background:rgb(240,210,0);}');
      window.__prevSheets=[...document.adoptedStyleSheets]; document.adoptedStyleSheets=[...window.__prevSheets,sheet];
      const p1=document.createElement('div');p1.id='t-p1';p1.setAttribute('popover','auto');p1.style.cssText='position:fixed;left:140px;top:140px;width:140px;height:100px;margin:0;border:0;padding:0';
      const sw=document.createElement('div');sw.className='t-sw';sw.style.cssText='width:100%;height:100%';
      const p2=document.createElement('div');p2.id='t-p2';p2.setAttribute('popover','auto');p2.style.cssText='position:fixed;left:300px;top:140px;width:120px;height:100px;margin:0;border:0;padding:0';
      p1.append(sw,p2);
      const flt=document.createElement('imp-filter-box');flt.id='t-flt';flt.open=true;flt.style.cssText='position:fixed;left:140px;top:280px;width:280px;z-index:15;background:rgb(220,60,60);padding:20px';
      const tipAnc=document.createElement('button');tipAnc.id='t-ta';tipAnc.textContent='Tip';tipAnc.style.cssText='position:fixed;left:520px;top:200px';
      const tip=document.createElement('imp-tooltip');tip.id='t-tip';tip.setAttribute('anchor','t-ta');tip.text='Open hint';tip.style.backgroundColor='rgb(40,120,250)';
      document.body.append(p1,flt,tipAnc,tip);
      p1.showPopover(); p2.showPopover(); tip.open=true;
      window.__unreg=window.__impWorkbench.registerPlugin({plugin:'tclip',attachmentSources:[
        {id:'a',label:'Source A',icon:'file',order:1,pick:async()=>[]},
        {id:'b',label:'Source B',icon:'plus',order:2,pick:async()=>[]},
      ]});
      for (let i=0;i<60&&!document.querySelector('[data-part="attach"]:not([hidden])');i++) await new Promise(r=>setTimeout(r,40));
      document.querySelector('[data-part="attach"]').click();
      let ap=null;
      for (let i=0;i<60;i++){ap=document.querySelector('[data-part="attach-picker"]');if(ap)break;await new Promise(r=>setTimeout(r,40));}
      ap.style.backgroundColor='rgb(20,190,170)';
      const bm=document.createElement('div');bm.id='t-blur-mark';bm.style.cssText='position:fixed;left:640px;top:140px;width:60px;height:60px;z-index:15;background:rgb(250,40,180)';
      document.body.append(bm);
      window.__blursBeforeOpen=0;
      const fi=flt.inputElement; fi.focus();
      fi.addEventListener('blur',()=>{
        bm.style.background='rgb(0,0,0)';
        if(!document.querySelector('#workbench-feedback-dialog')?.open)window.__blursBeforeOpen++;
      });
      await new Promise(r=>setTimeout(r,120));
      const c=el=>{const r=el.getBoundingClientRect();return[r.left+r.width/2,r.top+r.height/2];};
      const fr=flt.getBoundingClientRect(), ar=ap.getBoundingClientRect(), tr=tip.getBoundingClientRect();
      return { p1:c(p1), p2:c(p2), ap:[ar.left+6,ar.top+6], flt:[fr.left+8,fr.top+8], tip:[tr.left+4,tr.top+4], bm:c(bm) };
    `);

    const fb = await fbCenter();
    await click(fb.x, fb.y);
    await waitFb(true);
    // Click inside Feedback summary input to confirm attachment picker stays open during modal interaction.
    const sum = await ev<[number, number]>(`const r=document.querySelector('#workbench-feedback-dialog imp-input input').getBoundingClientRect();return[r.left+20,r.top+r.height/2];`);
    await click(sum[0], sum[1]);

    assert.equal(await ev(`return window.__blursBeforeOpen;`), 0, 'no premature blur before feedback snapshot & open');
    const [p1Px, p2Px, apPx, fltPx, tipPx, bmPx] = await Promise.all([
      sampleBoth(...pts.p1), sampleBoth(...pts.p2), sampleBoth(...pts.ap), sampleBoth(...pts.flt), sampleBoth(...pts.tip), sampleBoth(...pts.bm),
    ]);
    assert.ok(bmPx.raw[0]! > 200 && bmPx.raw[1]! < 90 && bmPx.raw[2]! > 130, `pre-blur marker px ${bmPx.raw}`);
    assert.ok(p1Px.raw[0]! < 60 && p1Px.raw[1]! > 160 && p1Px.raw[2]! > 190, `p1 :popover-open px ${p1Px.raw}`);
    assert.ok(p2Px.raw[0]! > 190 && p2Px.raw[1]! > 160 && p2Px.raw[2]! < 60, `p2 nested px ${p2Px.raw}`);
    assert.ok(apPx.raw[0]! < 60 && apPx.raw[1]! > 140 && apPx.raw[2]! > 120, `attach picker px ${apPx.raw}`);
    assert.ok(fltPx.raw[0]! > 170 && fltPx.raw[1]! < 100 && fltPx.raw[2]! < 100, `filter box px ${fltPx.raw}`);
    assert.ok(tipPx.raw[0]! < 90 && tipPx.raw[2]! > 200, `tooltip px ${tipPx.raw}`);
    await saveShot('desktop-1440x900-overlays-captured.png');

    // Submit-free Cancel via button restores popover="auto" and keeps every overlay open.
    await ev(`document.querySelector('#workbench-feedback-dialog [data-action="cancel"]')?.click();`);
    await waitFbClosed();
    assert.deepEqual(await ev(`return [
      document.querySelector('#t-p1')?.matches(':popover-open'),
      document.querySelector('#t-p1')?.getAttribute('popover'),
      document.querySelector('#t-p2')?.matches(':popover-open'),
      document.querySelector('#t-p2')?.getAttribute('popover'),
      document.querySelector('#t-flt')?.open,
      document.querySelector('[data-part="attach-picker"]')?.matches(':popover-open'),
      document.querySelector('#t-tip')?.open,
    ];`), [true, 'auto', true, 'auto', true, true, true]);

    // Subsequent outside click dismisses native popover="auto" and attachment picker normally (after 100ms exit transition).
    await click(700, 500); await new Promise((r) => setTimeout(r, 220));
    assert.deepEqual(await ev(`const r=[
      document.querySelector('#t-p1')?.matches(':popover-open'),
      document.querySelector('#t-p2')?.matches(':popover-open'),
      document.querySelector('[data-part="attach-picker"]')?.matches(':popover-open'),
    ];window.__unreg?.();document.adoptedStyleSheets=window.__prevSheets||[];for(const id of ['#t-p1','#t-flt','#t-ta','#t-tip','#t-blur-mark'])document.querySelector(id)?.remove();return r;`), [false, false, false]);

    // Focus-triggered hover <imp-popover> + scrimless inert modal <imp-popover> + submitted viewport.png parity.
    const hpPt = await ev<[number, number]>(`
      await import('@imp/components/popover.js');
      const a=document.createElement('button');a.id='t-ha';a.textContent='Hover';a.style.cssText='position:fixed;left:200px;top:200px';
      const p=document.createElement('imp-popover');p.id='t-hp';p.trigger='hover';p.setAttribute('anchor','t-ha');
      const b=document.createElement('div');b.style.cssText='width:100px;height:80px;background:rgb(60,210,90)';
      p.append(b);document.body.append(a,p);a.focus();await new Promise(r=>setTimeout(r,220));
      const r=b.getBoundingClientRect();return[r.left+r.width/2,r.top+r.height/2];
    `);
    await click(fb.x, fb.y); await waitFb(true);
    const hpPx = await sampleBoth(...hpPt);
    assert.ok(hpPx.raw[0]! < 100 && hpPx.raw[1]! > 160 && hpPx.raw[2]! < 130, `focus/hover popover px ${hpPx.raw}`);
    await esc(); await waitFbClosed();
    assert.equal(await ev(`const ok=Boolean(document.querySelector('#t-hp')?.open);document.querySelector('#t-hp')?.remove();document.querySelector('#t-ha')?.remove();return ok;`), true);

    const mpPt = await ev<[number, number]>(`
      const a=document.createElement('button');a.id='t-ma';a.style.cssText='position:fixed;left:200px;top:200px';
      const p=document.createElement('imp-popover');p.id='t-mp';p.modal=true;p.setAttribute('anchor','t-ma');
      const b=document.createElement('div');b.style.cssText='width:100px;height:80px;background:rgb(180,30,220)';
      p.append(b);document.body.append(a,p);p.show();await new Promise(r=>setTimeout(r,220));
      const r=b.getBoundingClientRect();return[r.left+r.width/2,r.top+r.height/2];
    `);
    const posted: ParsedFeedbackAttachment[] = [];
    let heldFbReqId: unknown = null;
    let heldFbId = '';
    let intercept = true;
    cdp.on('Fetch.requestPaused', (params) => {
      if (!intercept) return;
      const req = (params['request'] ?? {}) as { method?: string; postData?: string };
      const fbCommit = (req.method ?? '').toUpperCase() === 'POST' ? dsParseFeedbackCommit(req.postData) : null;
      if (!fbCommit) {
        void cdp.send('Fetch.continueRequest', { requestId: params['requestId'] }).catch(() => {});
        return;
      }
      posted.push(...fbCommit.attachments);
      heldFbId = fbCommit.id;
      heldFbReqId = params['requestId'];
    });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/v1/commit', requestStage: 'Request' }] });
    try {
      await click(fb.x, fb.y); await waitFb(true);
      const mpPx = await sampleBoth(...mpPt);
      const expectedUrl = await ev<string>(`return window.__impWorkbench.feedback.lastCapture.peek().dataUrl;`);
      for (const px of [mpPx.raw, mpPx.preview]) assert.ok(px[0]! > 130 && px[1]! < 70 && px[2]! > 170, `modal popover px ${px}`);
      const fbToast0 = await ev<{ tone: string; msg: string; dur: number }>(`const d=document.querySelector('#workbench-feedback-dialog'),i=d.querySelector('imp-input input');d.querySelector('[data-destination="impromptu"]')?.click();i.value='overlay check';i.dispatchEvent(new Event('input',{bubbles:true}));d.querySelector('[data-action="submit"]')?.click();const t=[...document.querySelectorAll('imp-toast')].filter(e=>!e.dismissed).at(-1);window.__fbWt=t;return{tone:t?.tone??'',msg:t?.message??'',dur:t?.duration??-1};`);
      assert.deepEqual(fbToast0, { tone: 'info', msg: 'Sending feedback\u2026', dur: 0 });
      await waitFbClosed();
      for (let i = 0; i < 80 && !heldFbReqId; i++) await new Promise((r) => setTimeout(r, 25));
      assert.ok(heldFbReqId, 'feedback POST reached Fetch interceptor');
      await cdp.send('Fetch.fulfillRequest', {
        requestId: heldFbReqId, responseCode: 200,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify({ ok: true, head_seq: 1, nodes: [] })).toString('base64'),
      });
      for (let i = 0; i < 40 && !(await ev<boolean>(`return window.__fbWt?.tone === 'ok';`)); i++) await new Promise((r) => setTimeout(r, 25));
      assert.equal(await ev<string>(`return window.__fbWt?.message ?? '';`), `Feedback submitted \u00b7 ${heldFbId}`);
      assert.equal(posted[0]?.name, 'viewport.png');
      assert.ok(posted[0]?.sha256, 'submitted viewport.png uploaded as store blob');
      const blobRes = await fetch(`${baseUrl}/stores/default/api/v1/blobs/${posted[0]!.sha256}`);
      assert.equal(blobRes.status, 200, 'uploaded feedback screenshot blob readable');
      const actualUrl = `data:${posted[0]!.mime_type};base64,${Buffer.from(await blobRes.arrayBuffer()).toString('base64')}`;
      assert.equal(actualUrl, expectedUrl, 'submitted viewport.png matches captured overlay PNG');
    } finally {
      intercept = false;
      await cdp.send('Fetch.disable').catch(() => {});
    }
    assert.deepEqual(await ev(`const {isElementInert}=await import('@imp/core/focus.js');const p=document.querySelector('#t-mp');const r=[Boolean(p?.open),isElementInert(p)];p?.remove();document.querySelector('#t-ma')?.remove();return r;`), [true, false]);

    assert.deepEqual(await ev(`return window.__winErrs;`), [], 'zero window/ResizeObserver errors on desktop');
    assert.deepEqual(errors, []);
  });

  it('opens immediately before async capture completes, skips hidden/offscreen work, and handles in-flight submit/remove/expand/cancel', async () => {
    await load(443, 862, 2.44, true);
    const posted: Array<{ title?: string; images?: readonly ParsedFeedbackAttachment[] }> = [];
    let intercept = true;
    cdp.on('Fetch.requestPaused', (params) => {
      if (!intercept) return;
      const req = (params['request'] ?? {}) as { method?: string; postData?: string };
      const fbCommit = (req.method ?? '').toUpperCase() === 'POST' ? dsParseFeedbackCommit(req.postData) : null;
      if (!fbCommit) {
        void cdp.send('Fetch.continueRequest', { requestId: params['requestId'] }).catch(() => {});
        return;
      }
      posted.push({ title: fbCommit.title, images: fbCommit.attachments });
      void cdp.send('Fetch.fulfillRequest', {
        requestId: params['requestId'], responseCode: 200,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify({ ok: true, head_seq: posted.length, nodes: [] })).toString('base64'),
      });
    });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/v1/commit', requestStage: 'Request' }] });
    try {
      const probe = await ev<{
        openSync: boolean;
        serDuringClick: number;
        toDataDuringClick: number;
        elAnimCalls: number;
        shotBodyKidsCollapsed: number;
        capturingAttr: string;
        capturingLabel: string;
        removeVisibleWhileCapturing: boolean;
        hiddenSentinelInSvg: boolean;
        unusedScopeInSvg: boolean;
        siblingGreen: boolean;
        offscreenToBlobCalls: number;
        annotLoadedAfterExpand: boolean;
        settledLabel: string;
        openBeforeToBlob: boolean;
        dismissedWhilePending: boolean;
      }>(`
        const hiddenPane = document.createElement('div');
        hiddenPane.id = 't-hidden-pane';
        hiddenPane.style.display = 'none';
        const hiddenKid = document.createElement('span');
        hiddenKid.textContent = 'HIDDEN_SUBTREE_SENTINEL_9917';
        hiddenPane.append(hiddenKid);
        const hiddenSec = document.createElement('div');
        hiddenSec.style.display = 'none';
        hiddenSec.dataset.impSecret = '1';
        hiddenSec.dataset.rawToken = 'HIDDEN_SECRET_ATTR_9917';
        const sibWrap = document.createElement('div');
        sibWrap.id = 't-sib-wrap';
        const sib = document.createElement('div');
        sib.id = 't-sib-after';
        sib.style.cssText = 'position:fixed;left:40px;top:220px;width:60px;height:60px;z-index:20';
        sibWrap.append(hiddenPane, sib, hiddenSec);
        const offCv = document.createElement('canvas');
        offCv.width = 400; offCv.height = 400;
        offCv.style.cssText = 'position:fixed;left:0;top:2000px;width:200px;height:200px';
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('#t-hidden-pane + #t-sib-after{background:rgb(10,205,90);} @scope (.t-never-mounted-scope-9917){ .x{color:red;} }');
        const prevSheets = [...document.adoptedStyleSheets];
        document.adoptedStyleSheets = [...prevSheets, sheet];
        document.body.append(sibWrap, offCv);

        const oSer = XMLSerializer.prototype.serializeToString;
        const oToData = HTMLCanvasElement.prototype.toDataURL;
        const oToBlob = HTMLCanvasElement.prototype.toBlob;
        const oElAnim = Element.prototype.getAnimations;
        let serCount = 0, lastXml = '', toDataCount = 0, elAnimCount = 0, toBlobCount = 0;
        let holdBlob = null;
        XMLSerializer.prototype.serializeToString = function(n) { serCount++; const s = oSer.call(this, n); lastXml = s; return s; };
        HTMLCanvasElement.prototype.toDataURL = function(...a) { toDataCount++; return oToData.apply(this, a); };
        Element.prototype.getAnimations = function(...a) { elAnimCount++; return oElAnim.apply(this, a); };
        HTMLCanvasElement.prototype.toBlob = function(cb, ...a) {
          toBlobCount++;
          if (holdBlob) {
            return oToBlob.call(this, (b) => holdBlob.push(() => cb(b)), ...a);
          }
          return oToBlob.call(this, cb, ...a);
        };
        try {
          // (1) Open with stalled PNG encode: lazy feedback.js opens modal before XMLSerializer/toBlob
          //     (and synchronously once warmed on tap #2), collapsed shotBody stays unmounted, expanding early auto-mounts annotator on resolve.
          holdBlob = [];
          document.querySelector('#imp-wb-feedback-btn').click();
          const serDuringClick = serCount;
          const toDataDuringClick = toDataCount;
          const elAnimCalls = elAnimCount;
          let d1 = document.querySelector('#workbench-feedback-dialog');
          if (!d1) {
            for (let i = 0; i < 100 && !d1; i++) {
              await new Promise(r => setTimeout(r, 10));
              d1 = document.querySelector('#workbench-feedback-dialog');
            }
          }
          const openBeforeCapture = Boolean(d1?.open && d1.dialogElement?.open);
          const shotBodyKidsCollapsed = d1?.querySelector('[data-part="screenshot-body"]')?.childElementCount ?? -1;
          const card1 = d1?.querySelector('[data-part="screenshot-card"]');
          const capturingAttr = card1?.dataset.capturing ?? '';
          const capturingLabel = d1?.querySelector('[data-part="shot-label"]')?.textContent ?? '';
          const removeVisibleWhileCapturing = Boolean(d1 && !d1.querySelector('[data-action="remove-screenshot"]')?.hidden);
          const openBeforeToBlob = openBeforeCapture && toBlobCount === 0;
          d1?.querySelector('[data-action="toggle-screenshot"]')?.click();
          for (let i = 0; i < 100 && holdBlob.length === 0; i++) await new Promise(r => setTimeout(r, 20));
          const offscreenToBlobCalls = toBlobCount;
          const rel1 = holdBlob.splice(0); holdBlob = null;
          for (const fn of rel1) fn();
          for (let i = 0; i < 120; i++) {
            if (d1?.querySelector('imp-canvas-annotator')?.naturalWidth > 0) break;
            await new Promise(r => setTimeout(r, 25));
          }
          const annotLoadedAfterExpand = Boolean(d1?.querySelector('imp-canvas-annotator')?.naturalWidth > 0);
          const settledLabel = d1?.querySelector('[data-part="shot-label"]')?.textContent ?? '';
          const hiddenSentinelInSvg = lastXml.includes('HIDDEN_SUBTREE_SENTINEL_9917') || lastXml.includes('HIDDEN_SECRET_ATTR_9917');
          const unusedScopeInSvg = lastXml.includes('t-never-mounted-scope-9917');
          const cap = window.__impWorkbench.feedback.lastCapture.peek();
          let siblingGreen = false;
          if (cap?.dataUrl) {
            const bin = atob(cap.dataUrl.slice(cap.dataUrl.indexOf(',') + 1));
            const buf = new Uint8Array(bin.length);
            for (let i = 0; i < bin.length; i++) buf[i] = bin.charCodeAt(i);
            const bmp = await createImageBitmap(new Blob([buf], { type: 'image/png' }));
            const cv = document.createElement('canvas'); cv.width = bmp.width; cv.height = bmp.height;
            const ctx = cv.getContext('2d'); ctx.drawImage(bmp, 0, 0);
            const px = ctx.getImageData(Math.round(70 * bmp.width / innerWidth), Math.round(250 * bmp.height / innerHeight), 1, 1).data;
            siblingGreen = px[0] < 60 && px[1] > 160 && px[2] < 130;
          }
          d1?.querySelector('[data-action="cancel"]')?.click();
          for (let i = 0; i < 80 && document.querySelector('imp-dialog[data-widget="workbench.feedback"]'); i++) await new Promise(r => setTimeout(r, 20));

          // (2) Submit while capture is still in flight -> warmed chunk opens synchronously and dismisses immediately, still attaches viewport.png.
          holdBlob = [];
          document.querySelector('#imp-wb-feedback-btn').click();
          const d2 = document.querySelector('#workbench-feedback-dialog');
          const openSync = Boolean(d2?.open && d2.dialogElement?.open);
          const i2 = d2?.querySelector('imp-input input');
          if (i2) { i2.value = 'fast-submit'; i2.dispatchEvent(new Event('input', { bubbles: true })); }
          d2?.querySelector('[data-destination="impromptu"]')?.click();
          d2?.querySelector('[data-action="submit"]')?.click();
          const dismissedWhilePending = Boolean(d2 && !d2.open && holdBlob.length === 0);
          for (let i = 0; i < 100 && holdBlob.length === 0; i++) await new Promise(r => setTimeout(r, 20));
          const rel2 = holdBlob.splice(0); holdBlob = null;
          for (const fn of rel2) fn();
          for (let i = 0; i < 80 && document.querySelector('imp-dialog[data-widget="workbench.feedback"]'); i++) await new Promise(r => setTimeout(r, 20));

          // (3) Remove while capture is still in flight -> cancels capture and submits 0 images.
          document.querySelector('#imp-wb-feedback-btn').click();
          const d3 = document.querySelector('#workbench-feedback-dialog');
          d3?.querySelector('[data-action="remove-screenshot"]')?.click();
          const i3 = d3?.querySelector('imp-input input');
          if (i3) { i3.value = 'removed-submit'; i3.dispatchEvent(new Event('input', { bubbles: true })); }
          d3?.querySelector('[data-destination="impromptu"]')?.click();
          d3?.querySelector('[data-action="submit"]')?.click();
          for (let i = 0; i < 80 && document.querySelector('imp-dialog[data-widget="workbench.feedback"]'); i++) await new Promise(r => setTimeout(r, 20));

          return {
            openSync, serDuringClick, toDataDuringClick, elAnimCalls, shotBodyKidsCollapsed,
            capturingAttr, capturingLabel, removeVisibleWhileCapturing,
            hiddenSentinelInSvg, unusedScopeInSvg, siblingGreen, offscreenToBlobCalls,
            annotLoadedAfterExpand, settledLabel, openBeforeToBlob, dismissedWhilePending,
          };
        } finally {
          XMLSerializer.prototype.serializeToString = oSer;
          HTMLCanvasElement.prototype.toDataURL = oToData;
          HTMLCanvasElement.prototype.toBlob = oToBlob;
          Element.prototype.getAnimations = oElAnim;
          document.adoptedStyleSheets = prevSheets;
          sibWrap.remove(); offCv.remove();
        }
      `);
      assert.equal(probe.openSync, true, 'feedback modal must open synchronously on tap');
      assert.equal(probe.openBeforeToBlob, true, 'modal must open before PNG encode starts');
      assert.equal(probe.serDuringClick, 0, 'XMLSerializer must not run inside click handler');
      assert.equal(probe.toDataDuringClick, 0, 'sync toDataURL must not run inside click handler');
      assert.ok(probe.elAnimCalls <= 2, `must not call Element.getAnimations per DOM node (got ${probe.elAnimCalls})`);
      assert.equal(probe.shotBodyKidsCollapsed, 0, 'collapsed screenshot toolbar must defer mount until expand');
      assert.equal(probe.capturingAttr, 'true');
      assert.equal(probe.capturingLabel, 'Capturing screenshot\u2026');
      assert.equal(probe.removeVisibleWhileCapturing, true);
      assert.equal(probe.offscreenToBlobCalls, 1, 'offscreen canvas must not be encoded (only main viewport PNG)');
      assert.equal(probe.hiddenSentinelInSvg, false, 'hidden subtree text & secret attrs must be omitted');
      assert.equal(probe.unusedScopeInSvg, false, 'unmatched @scope CSS must be pruned');
      assert.equal(probe.siblingGreen, true, 'display:none shell must preserve adjacent sibling selector');
      assert.equal(probe.annotLoadedAfterExpand, true, 'early expand must auto-mount annotator once capture resolves');
      assert.equal(probe.settledLabel, 'Screenshot attached');
      assert.equal(probe.dismissedWhilePending, true, 'submit while capturing must dismiss immediately');

      for (let i = 0; i < 80 && posted.length < 2; i++) await new Promise((r) => setTimeout(r, 30));
      const fast = posted.find((p) => p.title === 'fast-submit');
      const removed = posted.find((p) => p.title === 'removed-submit');
      assert.equal(fast?.images?.length, 1, 'in-flight submit must attach captured viewport.png');
      assert.equal(fast?.images?.[0]?.name, 'viewport.png');
      assert.equal(removed?.images?.length, 0, 'remove-while-capturing must submit 0 images');
      assert.deepEqual(await ev(`return window.__winErrs;`), []);
      assert.deepEqual(errors, []);
    } finally {
      intercept = false;
      await cdp.send('Fetch.disable').catch(() => {});
    }
  });
});
