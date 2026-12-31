// Fail-closed headless Chrome CDP regression gate for mobile horizontal touch scrolling
// across closed-fold cover viewports (`320x640`, `360x800`, `412x915`):
//   (a) wrapped & bare 9-column `<html-inline>` tables, wide `<div style="overflow-x:auto">`,
//       wide `<pre>`, tall `>720px` frames, and direct `/api/frame` `srcHtml` (no swarm prelude),
//   (b) wide rendered markdown `<table>` (`.imp-md-table-wrap`),
//   (c) wide fenced code blocks (`.imp-cb-scroll`) & Aux dialog `<pre>` (`.swarm-aux-pre`),
//   (d) mobile `#pane-chat-detail` left-edge swipe-back yielding to horizontal scrollers & `<imp-frame>`,
//   (e) zero root horizontal overflow across Chat, Thread Detail, Agents, Quota, and Settings.

import assert from 'node:assert/strict';
import type {ChildProcess} from 'node:child_process';
import {spawn} from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import {createServer} from 'node:net';
import {dirname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {
  findChromeBin,
  resolveTmpParent,
} from '../../../../clients/web/tests/craft_tier_a.ts';
import {dsCommit} from '../../../../clients/web/tests/direct_store_seed.ts';

interface TargetInfo {
  readonly targetId: string;
  readonly type: string;
  readonly url: string;
}

interface CdpSession {
  send(
    method: string,
    params?: Record<string, unknown>,
    sessionId?: string,
  ): Promise<Record<string, unknown>>;
  on(
    method: string,
    fn: (params: Record<string, unknown>, sessionId?: string) => void,
  ): void;
  close(): void;
}

interface FrameHandle {
  readonly sessionId?: string;
  readonly contextId?: number;
  readonly src: string;
}

interface Rect {
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
}

interface ScrollerMetrics {
  readonly rect: Rect;
  readonly sw: number;
  readonly cw: number;
  readonly sl: number;
  readonly ox: string;
  readonly obx: string;
  readonly oby: string;
  readonly ta: string;
  readonly lastThRight: number | null;
  readonly right: number;
}

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

function findImpBin(): string | null {
  const candidates = [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ].filter((v): v is string => typeof v === 'string' && v.length > 0);
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

const IMP_BIN = findImpBin();
const SKIP_REASON =
  !CHROME && !REQUIRE_CDP
    ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : !IMP_BIN && !REQUIRE_CDP
      ? 'imp binary unavailable (set IMP_BIN; set IMP_REQUIRE_CDP=1 to fail closed)'
      : false;

function sleep(ms: number): Promise<void> {
  return new Promise((r) => setTimeout(r, ms));
}

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createServer();
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address();
      if (!addr || typeof addr === 'string') {
        s.close();
        rej(new Error('failed to allocate port'));
        return;
      }
      const p = addr.port;
      s.close(() => res(p));
    });
    s.on('error', rej);
  });
}

async function waitHttp(
  url: string,
  proc: ChildProcess,
  timeoutMs = 20_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) {
      throw new Error(`imp exited early with code ${proc.exitCode}`);
    }
    try {
      const r = await fetch(url);
      if (r.ok) return;
    } catch {
      // retry
    }
    await sleep(100);
  }
  throw new Error(`timed out waiting for ${url}`);
}

async function openCdp(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), {once: true});
    ws.addEventListener(
      'error',
      () => rej(new Error(`CDP WebSocket error: ${wsUrl}`)),
      {once: true},
    );
  });
  let seq = 0;
  const pending = new Map<
    number,
    {
      res: (v: Record<string, unknown>) => void;
      rej: (e: Error) => void;
      method: string;
    }
  >();
  const listeners = new Map<
    string,
    Array<(p: Record<string, unknown>, sid?: string) => void>
  >();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: {message?: string};
      sessionId?: string;
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      if (!p) return;
      pending.delete(m.id);
      if (m.error) {
        p.rej(new Error(`${p.method}: ${m.error.message ?? 'CDP error'}`));
      } else {
        p.res(m.result ?? {});
      }
    } else if (m.method) {
      for (const fn of listeners.get(m.method) ?? []) {
        fn(m.params ?? {}, m.sessionId);
      }
    }
  });
  return {
    send(method, params = {}, sessionId) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, {res, rej, method});
        const payload = sessionId
          ? {id, method, params, sessionId}
          : {id, method, params};
        ws.send(JSON.stringify(payload));
      });
    },
    on(method, fn) {
      const arr = listeners.get(method) ?? [];
      arr.push(fn);
      listeners.set(method, arr);
    },
    close() {
      ws.close();
    },
  };
}

async function evalJs(
  cdp: CdpSession,
  expression: string,
  handle?: FrameHandle,
): Promise<unknown> {
  const params: Record<string, unknown> = {
    expression,
    returnByValue: true,
    awaitPromise: true,
  };
  if (handle?.contextId !== undefined) params['contextId'] = handle.contextId;
  const out = await cdp.send('Runtime.evaluate', params, handle?.sessionId);
  const exc = out['exceptionDetails'] as
    | {text?: string; exception?: {description?: string}}
    | undefined;
  if (exc) {
    throw new Error(
      exc.exception?.description ?? exc.text ?? 'Runtime.evaluate exception',
    );
  }
  return (out['result'] as {value?: unknown} | undefined)?.value;
}

async function evalBool(cdp: CdpSession, expression: string): Promise<boolean> {
  return Boolean(await evalJs(cdp, expression));
}

async function waitFor(
  fn: () => Promise<boolean>,
  label: string,
  timeoutMs = 15_000,
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      if (await fn()) return;
    } catch {
      // retry while frame/navigation settles
    }
    await sleep(100);
  }
  throw new Error(`timed out waiting for ${label}`);
}

async function touchDrag(
  cdp: CdpSession,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  steps = 10,
): Promise<void> {
  await cdp.send('Input.dispatchTouchEvent', {
    type: 'touchStart',
    touchPoints: [
      {
        x: Math.round(x0),
        y: Math.round(y0),
        id: 1,
        radiusX: 10,
        radiusY: 10,
        force: 1,
      },
    ],
  });
  await sleep(16);
  for (let i = 1; i <= steps; i++) {
    const t = i / steps;
    await cdp.send('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [
        {
          x: Math.round(x0 + (x1 - x0) * t),
          y: Math.round(y0 + (y1 - y0) * t),
          id: 1,
          radiusX: 10,
          radiusY: 10,
          force: 1,
        },
      ],
    });
    await sleep(16);
  }
  await cdp.send('Input.dispatchTouchEvent', {
    type: 'touchEnd',
    touchPoints: [],
  });
  await sleep(160);
}

const NINE_COL_TABLE = `<table style="width:100%;border-collapse:collapse;font-size:11.3px">
<thead><tr style="border-bottom:2px solid var(--sd-bd);text-align:left;color:var(--sd-muted)">
<th style="padding:4px 6px;white-space:nowrap">Option</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">1. Code Lines</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">2. Proof Lines</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">3. Author Time</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">4. Check Time</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">5. Build Size</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">6. Surface</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">7. Runtime (s)</th>
<th style="padding:4px 6px;text-align:right;white-space:nowrap">8. Memory (MiB)</th>
</tr></thead>
<tbody>
<tr style="border-bottom:1px solid var(--sd-bd)"><td style="padding:4px 6px;white-space:nowrap"><code>[0]</code> Baseline</td><td style="padding:4px 6px;text-align:right">1,179 / 420</td><td style="padding:4px 6px;text-align:right">119 / 840</td><td style="padding:4px 6px;text-align:right">14.4m / 0.0m</td><td style="padding:4px 6px;text-align:right">38.4s / 2.1s</td><td style="padding:4px 6px;text-align:right">17.4s / 4.4s</td><td style="padding:4px 6px;text-align:right">9 / 178</td><td style="padding:4px 6px;text-align:right">35.54 / 34.79</td><td style="padding:4px 6px;text-align:right;white-space:nowrap">45.9 (3,728)</td></tr>
<tr style="border-bottom:1px solid var(--sd-bd)"><td style="padding:4px 6px;white-space:nowrap"><code>[1]</code> Compact</td><td style="padding:4px 6px;text-align:right">980 / 310</td><td style="padding:4px 6px;text-align:right">210 / 920</td><td style="padding:4px 6px;text-align:right">12.0m / 0.5m</td><td style="padding:4px 6px;text-align:right">21.2s / 1.3s</td><td style="padding:4px 6px;text-align:right">12.1s / 3.1s</td><td style="padding:4px 6px;text-align:right">0 / 0</td><td style="padding:4px 6px;text-align:right">8.15 / 8.15</td><td style="padding:4px 6px;text-align:right;white-space:nowrap">12.7 (3,578)</td></tr>
</tbody></table>`;

const NINE_COL_WRAPPED_TABLE = NINE_COL_TABLE.replaceAll(
  ';white-space:nowrap',
  '',
);
const PLAIN_BARE_TABLE = `<table><thead><tr>${Array.from(
  {length: 9},
  (_, i) => `<th>Column_${i + 1}_Header_Wide</th>`,
).join('')}</tr></thead><tbody><tr>${Array.from(
  {length: 9},
  (_, i) => `<td>Value_${i + 1}_Sample_Data</td>`,
).join('')}</tr></tbody></table>`;

const MD_TABLE = [
  '| Option | 1. Code Lines | 2. Proof Lines | 3. Author | 4. Check Time | 5. Build Size | 6. Surface | 7. Runtime (s) | 8. Memory |',
  '|---|---:|---:|---:|---:|---:|---:|---:|---:|',
  '| `[0]` Baseline | 1,179 / 420 | 119 / 840 | 14.4m / 0.0m | 38.4s / 2.1s | 17.4s / 4.4s | 9 / 178 | 35.54 / 34.79 | 45.9 (3,728) |',
  '| `[1]` Compact | 980 / 310 | 210 / 920 | 12.0m / 0.5m | 21.2s / 1.3s | 12.1s / 3.1s | 0 / 0 | 8.15 / 8.15 | 12.7 (3,578) |',
].join('\n');

const WIDE_CODE = [
  '```rust',
  'pub fn compute_very_long_horizontal_signature(alpha_param: usize, beta_param: usize, gamma_param: usize, delta_param: usize, epsilon_param: usize, zeta_param: usize) -> Result<Vec<String>, String> { Ok(vec!["RIGHTMOST_TOKEN".into()]) }',
  '```',
].join('\n');

const WRAPPED_HTML = `<html-inline title="wrapped-9col"><div id="card" style="border:1px solid var(--sd-card-bd);background:var(--sd-card);border-radius:10px;padding:12px 14px"><div style="font-weight:700;margin-bottom:6px">1. Standardized 8-Metric Comparison</div><div id="wrap" style="overflow-x:auto">${NINE_COL_WRAPPED_TABLE}</div></div></html-inline>`;
const BARE_CARD_HTML = `<html-inline title="bare-card-9col"><div id="bare-card" style="border:1px solid var(--sd-card-bd);padding:8px">${NINE_COL_TABLE}</div></html-inline>`;
const BARE_BODY_HTML = `<html-inline title="bare-body-9col">${NINE_COL_TABLE}</html-inline>`;
const WIDE_DIV_HTML = `<html-inline title="wide-div"><div id="div-wrap" style="overflow-x:auto"><div id="div-inner" style="width:900px;height:64px;background:var(--sd-soft)">WIDE_BLOCK_START_${'X'.repeat(80)}_END</div></div></html-inline>`;
const WIDE_PRE_HTML = `<html-inline title="wide-pre"><pre id="p">0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ_abcdefghijklmnopqrstuvwxyz_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ_RIGHTMOST_PRE</pre></html-inline>`;
const TALL_HTML = `<html-inline title="tall-card"><div style="height:1050px;padding:8px">Tall card content</div></html-inline>`;
const UNBROKEN_PRE = `UNBROKEN_${'0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ'.repeat(6)}_RIGHTMOST`;
const SPACER_TEXT = Array.from(
  {length: 10},
  (_, i) =>
    `Trailing spacer line ${i + 1} keeps code blocks centered above bottom controls.`,
).join('\n\n');

describe(
  'Workbench mobile (320-412px) horizontal touch scroll & /api/frame CDP gate',
  {skip: SKIP_REASON},
  () => {
    let baseUrl = '';
    let impProc: ChildProcess | null = null;
    let chromeProc: ChildProcess | null = null;
    let cdp: CdpSession | null = null;
    let serverTmp = '';
    let chromeTmp = '';
    const childSessions = new Map<string, TargetInfo>();
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];

    async function setMobileViewport(
      width: number,
      height: number,
    ): Promise<void> {
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width,
        height,
        deviceScaleFactor: 2,
        mobile: true,
      });
      await cdp!.send('Emulation.setTouchEmulationEnabled', {
        enabled: true,
        maxTouchPoints: 5,
      });
      await sleep(200);
    }

    async function assertZeroRootOverflow(label: string): Promise<void> {
      const m = (await evalJs(
        cdp!,
        '({ sw: document.documentElement.scrollWidth, cw: document.documentElement.clientWidth, bsw: document.body.scrollWidth, bcw: document.body.clientWidth })',
      )) as {sw: number; cw: number; bsw: number; bcw: number};
      assert.ok(
        m.sw <= m.cw,
        `${label}: documentElement overflowed (${m.sw} > ${m.cw})`,
      );
      assert.ok(
        m.bsw <= m.bcw,
        `${label}: body overflowed (${m.bsw} > ${m.bcw})`,
      );
    }

    async function resolveFrameHandle(
      containerSel: string,
      title: string,
    ): Promise<FrameHandle> {
      const src = (await evalJs(
        cdp!,
        `(() => {
        const f = [...document.querySelectorAll(${JSON.stringify(`${containerSel} imp-frame`)})].find((x) => x.title === ${JSON.stringify(title)});
        return f?.querySelector('iframe')?.getAttribute('src') ?? null;
      })()`,
      )) as string | null;
      assert.ok(
        src,
        `missing iframe src for ${containerSel} imp-frame[title=${title}]`,
      );
      for (const [sid, info] of childSessions) {
        if (info.url && info.url.endsWith(src)) return {sessionId: sid, src};
      }
      const tree = (await cdp!.send('Page.getFrameTree')) as {
        frameTree: {
          frame: {id: string; url: string};
          childFrames?: Array<{frame: {id: string; url: string}}>;
        };
      };
      const all: Array<{id: string; url: string}> = [];
      const walk = (n: {
        frame: {id: string; url: string};
        childFrames?: typeof all extends never ? never : unknown[];
      }): void => {
        all.push(n.frame);
        for (const c of (n.childFrames ?? []) as Array<typeof n>) walk(c);
      };
      walk(tree.frameTree);
      const fr = all.find((f) => f.url && f.url.endsWith(src));
      assert.ok(fr, `could not locate CDP frame for ${title} (${src})`);
      const world = await cdp!.send('Page.createIsolatedWorld', {
        frameId: fr.id,
        worldName: 'scroll-probe',
      });
      return {contextId: world['executionContextId'] as number, src};
    }

    async function assertHostScroller(
      selector: string,
      label: string,
      checkLastTh = false,
    ): Promise<void> {
      const read = async (center: boolean): Promise<ScrollerMetrics> =>
        (await evalJs(
          cdp!,
          `(() => {
          const el = document.querySelector(${JSON.stringify(selector)});
          if (!el) throw new Error('missing ' + ${JSON.stringify(selector)});
          if (${center}) { el.scrollIntoView({ block: 'center', behavior: 'instant' }); el.scrollLeft = 0; }
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const ths = el.querySelectorAll('th');
          const lastTh = ths.length ? ths[ths.length - 1].getBoundingClientRect().right : null;
          return {
            rect: { x: r.left, y: r.top, w: r.width, h: r.height },
            sw: el.scrollWidth, cw: el.clientWidth, sl: el.scrollLeft,
            ox: cs.overflowX, obx: cs.overscrollBehaviorX, oby: cs.overscrollBehaviorY, ta: cs.touchAction,
            lastThRight: lastTh, right: r.right,
          };
        })()`,
        )) as ScrollerMetrics;
      const before = await read(true);
      await sleep(80);
      assert.equal(before.ox, 'auto', `${label}: overflow-x must be auto`);
      assert.equal(
        before.obx,
        'contain',
        `${label}: overscroll-behavior-x must be contain`,
      );
      assert.equal(
        before.ta,
        'pan-x pan-y',
        `${label}: touch-action must be pan-x pan-y`,
      );
      assert.ok(
        before.sw > before.cw + 20,
        `${label}: expected horizontal overflow (${before.sw} <= ${before.cw})`,
      );

      const y = before.rect.y + before.rect.h / 2;
      const xStart = before.rect.x + before.rect.w - 36;
      const xEnd = before.rect.x + 28;
      const hitOk = await evalBool(
        cdp!,
        `(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        const h = document.elementFromPoint(${Math.round(xStart)}, ${Math.round(y)});
        return Boolean(el && h && el.contains(h));
      })()`,
      );
      assert.equal(
        hitOk,
        true,
        `${label}: touch start point (${Math.round(xStart)}, ${Math.round(y)}) must hit scroller`,
      );
      await touchDrag(cdp!, xStart, y, xEnd, y);
      const afterDrag = await read(false);
      assert.ok(
        afterDrag.sl > 40,
        `${label}: horizontal touch drag must advance scrollLeft (got ${afterDrag.sl})`,
      );

      if (checkLastTh) {
        await evalJs(
          cdp!,
          `document.querySelector(${JSON.stringify(selector)}).scrollLeft = 99999;`,
        );
        const afterMax = await read(false);
        assert.ok(afterMax.lastThRight !== null, `${label}: expected <th>`);
        assert.ok(
          afterMax.lastThRight <= afterMax.right + 1.5,
          `${label}: rightmost <th> clipped at max scrollLeft (${afterMax.lastThRight} > ${afterMax.right})`,
        );
      }
    }

    async function assertFrameScroller(
      containerSel: string,
      title: string,
      innerSel: string,
      label: string,
      opts: {
        readonly minFrameHeight: number;
        readonly checkLastTh?: boolean;
        readonly minScrollWidth?: number;
      },
    ): Promise<void> {
      const hostInfo = (await evalJs(
        cdp!,
        `(() => {
        const f = [...document.querySelectorAll(${JSON.stringify(`${containerSel} imp-frame`)})].find((x) => x.title === ${JSON.stringify(title)});
        if (!f) throw new Error('missing frame ' + ${JSON.stringify(title)});
        f.scrollIntoView({ block: 'center', behavior: 'instant' });
        const ifr = f.querySelector('iframe');
        const r = ifr.getBoundingClientRect();
        return {
          rect: { x: r.left, y: r.top, w: r.width, h: r.height },
          iframeTa: getComputedStyle(ifr).touchAction,
          frameW: f.getBoundingClientRect().width,
        };
      })()`,
      )) as {rect: Rect; iframeTa: string; frameW: number};
      await sleep(80);
      assert.ok(
        hostInfo.rect.h >= opts.minFrameHeight,
        `${label}: frame height stuck too small (${hostInfo.rect.h} < ${opts.minFrameHeight})`,
      );
      assert.equal(
        hostInfo.iframeTa,
        'pan-x pan-y',
        `${label}: iframe touch-action must be pan-x pan-y`,
      );
      assert.ok(
        hostInfo.rect.w <= hostInfo.frameW + 1,
        `${label}: iframe exceeds <imp-frame> width`,
      );

      const handle = await resolveFrameHandle(containerSel, title);
      const readInner = async (
        reset = false,
      ): Promise<{
        docSw: number;
        docCw: number;
        docTa: string;
        docObx: string;
        sc: ScrollerMetrics;
      }> =>
        (await evalJs(
          cdp!,
          `(() => {
          const d = document.documentElement;
          const el = document.querySelector(${JSON.stringify(innerSel)});
          if (!el) throw new Error('missing inner ' + ${JSON.stringify(innerSel)});
          if (${reset}) { d.scrollLeft = 0; document.body.scrollLeft = 0; el.scrollLeft = 0; }
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          const dcs = getComputedStyle(d);
          const ths = el.querySelectorAll('th');
          const lastTh = ths.length ? ths[ths.length - 1].getBoundingClientRect().right : null;
          return {
            docSw: d.scrollWidth, docCw: d.clientWidth, docTa: dcs.touchAction, docObx: dcs.overscrollBehaviorX,
            sc: {
              rect: { x: r.left, y: r.top, w: r.width, h: r.height },
              sw: el.scrollWidth, cw: el.clientWidth, sl: el.scrollLeft,
              ox: cs.overflowX, obx: cs.overscrollBehaviorX, oby: cs.overscrollBehaviorY, ta: cs.touchAction,
              lastThRight: lastTh, right: r.right,
            },
          };
        })()`,
          handle,
        )) as {
          docSw: number;
          docCw: number;
          docTa: string;
          docObx: string;
          sc: ScrollerMetrics;
        };

      const before = await readInner(true);
      assert.ok(
        before.docSw <= before.docCw + 1,
        `${label}: iframe root overflowed (${before.docSw} > ${before.docCw})`,
      );
      assert.equal(
        before.docTa,
        'pan-x pan-y',
        `${label}: iframe html touch-action must be pan-x pan-y`,
      );
      assert.equal(
        before.docObx,
        'contain',
        `${label}: iframe html overscroll-behavior-x must be contain`,
      );
      assert.equal(
        before.sc.ox,
        'auto',
        `${label}: inner overflow-x must be auto`,
      );
      assert.equal(
        before.sc.obx,
        'contain',
        `${label}: inner overscroll-behavior-x must be contain`,
      );
      assert.equal(
        before.sc.ta,
        'pan-x pan-y',
        `${label}: inner touch-action must be pan-x pan-y`,
      );
      assert.ok(
        before.sc.sw > before.sc.cw + 20,
        `${label}: expected inner overflow (${before.sc.sw} <= ${before.sc.cw})`,
      );
      if (opts.minScrollWidth !== undefined) {
        assert.ok(
          before.sc.sw >= opts.minScrollWidth,
          `${label}: wide child clamped (${before.sc.sw} < ${opts.minScrollWidth})`,
        );
      }

      const innerMidY = Math.min(
        hostInfo.rect.h - 10,
        Math.max(10, before.sc.rect.y + before.sc.rect.h / 2),
      );
      const y = hostInfo.rect.y + innerMidY;
      const xStart =
        hostInfo.rect.x +
        Math.min(
          hostInfo.rect.w - 28,
          before.sc.rect.x + before.sc.rect.w - 20,
        );
      const xEnd = hostInfo.rect.x + Math.max(20, before.sc.rect.x + 16);
      await touchDrag(cdp!, xStart, y, xEnd, y);
      const afterDrag = await readInner(false);
      assert.ok(
        afterDrag.sc.sl > 40,
        `${label}: touch drag inside /api/frame must advance scrollLeft (got ${afterDrag.sc.sl})`,
      );

      if (opts.checkLastTh) {
        await evalJs(
          cdp!,
          `document.querySelector(${JSON.stringify(innerSel)}).scrollLeft = 99999;`,
          handle,
        );
        const afterMax = await readInner(false);
        assert.ok(afterMax.sc.lastThRight !== null, `${label}: expected <th>`);
        assert.ok(
          afterMax.sc.lastThRight <= afterMax.sc.right + 1.5,
          `${label}: rightmost <th> clipped at max scrollLeft (${afterMax.sc.lastThRight} > ${afterMax.sc.right})`,
        );
      }
    }

    before(async () => {
      assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
      assert.ok(IMP_BIN, 'IMP_BIN required when IMP_REQUIRE_CDP=1');

      serverTmp = mkdtempSync(join(resolveTmpParent(), 'imp-wb-mscroll-srv-'));
      const home = join(serverTmp, 'home');
      const xdg = join(serverTmp, 'xdg');
      const cwd = join(serverTmp, 'cwd');
      const dataDir = join(serverTmp, 'data');
      for (const d of [home, xdg, cwd, dataDir]) mkdirSync(d, {recursive: true});
      const cfg = join(serverTmp, 'config.toml');
      writeFileSync(cfg, '[custom]\nname = "mobile-scroll-test"\n');

      const port = await allocPort();
      baseUrl = `http://127.0.0.1:${port}`;
      impProc = spawn(
        IMP_BIN,
        [
          'serve', 'ui',
          '--config',
          cfg,
          '--state',
          join(dataDir, 'store.db'),
          '--bind',
          '127.0.0.1',
          '--port',
          String(port),
          '--no-auth',
          '--no-hot-reload',
        ],
        {
          cwd,
          env: {
            ...process.env,
            HOME: home,
            XDG_CONFIG_HOME: xdg,
            XDG_STATE_HOME: join(serverTmp, 'state'),
            IMP_STORE_NO_DAEMON: '1',
          },
          stdio: ['ignore', 'pipe', 'pipe'],
        },
      );
      await waitHttp(`${baseUrl}/healthz`, impProc);

      const now = Date.now();
      const ops = [
        {
          PutNode: {
            id: 'lead',
            tags: ['actor', 'agent'],
            body: {
              name: 'lead',
              role: 'lead',
              status: 'working',
              heartbeat_ms: now,
            },
          },
        },
        {
          PutNode: {
            id: 'kn-wide',
            tags: ['artifact', 'knowledge'],
            body: {
              kind: 'doc',
              title: 'Wide Report',
              format: 'markdown',
              author: 'lead',
              version: 1,
              body: `# Wide\n\n${MD_TABLE}`,
              updated_at: now,
            },
          },
        },
        {
          PutNode: {
            id: 'kn-pre',
            tags: ['artifact', 'knowledge'],
            body: {
              kind: 'doc',
              title: 'Wide Raw',
              format: 'text',
              author: 'lead',
              version: 1,
              body: UNBROKEN_PRE,
              updated_at: now,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-1',
            tags: ['message'],
            body: {
              author: 'lead',
              seq: 1,
              created_at: now - 4000,
              text: `Wrapped (aux://kn-wide aux://kn-pre):\n\n${WRAPPED_HTML}`,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-2',
            tags: ['message'],
            body: {
              author: 'lead',
              seq: 2,
              created_at: now - 3000,
              text: `Embeds:\n\n${BARE_CARD_HTML}\n\n${BARE_BODY_HTML}\n\n${WIDE_DIV_HTML}\n\n${WIDE_PRE_HTML}`,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-3',
            tags: ['message'],
            body: {
              author: 'lead',
              seq: 3,
              created_at: now - 2000,
              text: `Content:\n\n${MD_TABLE}\n\n${WIDE_CODE}`,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-4',
            tags: ['message'],
            body: {
              author: 'lead',
              seq: 4,
              created_at: now - 1000,
              text: `Tall:\n\n${TALL_HTML}\n\n${SPACER_TEXT}`,
            },
          },
        },
        {
          PutNode: {
            id: 'msg-1-r1',
            tags: ['message'],
            body: {
              author: 'lead',
              seq: 10,
              created_at: now - 500,
              text: `Reply:\n\n${BARE_CARD_HTML}\n\n${BARE_BODY_HTML}\n\n${WIDE_PRE_HTML}\n\n${MD_TABLE}\n\n${WIDE_CODE}\n\n${SPACER_TEXT}`,
            },
          },
        },
        {PutEdge: {src: 'msg-1-r1', dst: 'node:msg-1', kind: 'replies_to'}},
      ];
      await dsCommit(baseUrl, ops, {clientOpId: 'mobile-scroll-seed-1'});

      const cPort = await allocPort();
      chromeTmp = mkdtempSync(join(resolveTmpParent(), 'imp-wb-mscroll-chr-'));
      chromeProc = spawn(
        CHROME,
        [
          '--headless=new',
          '--no-sandbox',
          '--disable-gpu',
          '--disable-dev-shm-usage',
          '--no-first-run',
          '--no-default-browser-check',
          '--window-size=360,800',
          '--force-device-scale-factor=2',
          `--remote-debugging-port=${cPort}`,
          `--user-data-dir=${chromeTmp}`,
          'about:blank',
        ],
        {stdio: ['ignore', 'pipe', 'pipe']},
      );

      let wsUrl = '';
      await waitFor(async () => {
        const list = (await (
          await fetch(`http://127.0.0.1:${cPort}/json/list`)
        ).json()) as Array<{
          type?: string;
          webSocketDebuggerUrl?: string;
        }>;
        wsUrl =
          list.find((t) => t.type === 'page' && t.webSocketDebuggerUrl)
            ?.webSocketDebuggerUrl ?? '';
        return Boolean(wsUrl);
      }, 'Chrome CDP page target');

      cdp = await openCdp(wsUrl);
      cdp.on('Target.attachedToTarget', (p) => {
        const sid = p['sessionId'] as string;
        const info = p['targetInfo'] as TargetInfo;
        childSessions.set(sid, info);
        void cdp!.send('Runtime.enable', {}, sid).catch(() => {});
        void cdp!.send('Page.enable', {}, sid).catch(() => {});
      });
      cdp.on('Target.detachedFromTarget', (p) => {
        childSessions.delete(p['sessionId'] as string);
      });
      cdp.on('Target.targetInfoChanged', (p) => {
        const info = p['targetInfo'] as TargetInfo;
        for (const [sid, cur] of childSessions) {
          if (cur.targetId === info.targetId) childSessions.set(sid, info);
        }
      });
      cdp.on('Runtime.consoleAPICalled', (p) => {
        if (p['type'] === 'error') {
          consoleErrors.push(JSON.stringify(p['args']));
        }
      });
      cdp.on('Log.entryAdded', (p) => {
        const entry = p['entry'] as {level?: string; text?: string; url?: string} | undefined;
        if (entry?.level === 'error') {
          consoleErrors.push(entry.url ? `${entry.text ?? 'log error'} (${entry.url})` : (entry.text ?? 'log error'));
        }
      });
      cdp.on('Runtime.exceptionThrown', (p) => {
        pageErrors.push(JSON.stringify(p['exceptionDetails']));
      });

      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      await cdp.send('Log.enable');
      await cdp.send('Target.setAutoAttach', {
        autoAttach: true,
        waitForDebuggerOnStart: false,
        flatten: true,
      });
    });

    after(async () => {
      cdp?.close();
      chromeProc?.kill('SIGTERM');
      impProc?.kill('SIGTERM');
      await sleep(150);
      if (chromeTmp) rmSync(chromeTmp, {recursive: true, force: true});
      if (serverTmp) rmSync(serverTmp, {recursive: true, force: true});
    });

    for (const vp of [
      {width: 360, height: 800, label: '360x800'},
      {width: 412, height: 915, label: '412x915'},
    ] as const) {
      it(`${vp.label}: horizontally touch-scrolls 9-col /api/frame tables, markdown tables & code blocks in Chat and Thread Detail`, async () => {
        await setMobileViewport(vp.width, vp.height);
        await cdp!.send('Page.navigate', {url: `${baseUrl}/`});
        const revealChatKey = async (key: string, readyExpr: string, label: string): Promise<void> => {
          await waitFor(
            () =>
              evalBool(
                cdp!,
                `(() => {
                  const f = document.querySelector('#pane-chat imp-feed');
                  if (!f || !(f.items ?? []).some((i) => i.key === ${JSON.stringify(key)})) return false;
                  if (f.pin !== 'none') f.pin = 'none';
                  const el = document.querySelector('#pane-chat [data-key=${JSON.stringify(key)}]');
                  const r = el?.getBoundingClientRect();
                  if (!r || r.top < 0 || r.top > window.innerHeight * 0.6) {
                    f.scrollToItem(${JSON.stringify(key)}, { align: 'start', focus: true });
                  }
                  return Boolean(${readyExpr});
                })()`,
              ),
            label,
          );
        };
        await waitFor(
          () =>
            evalBool(
              cdp!,
              `(document.querySelector('#pane-chat imp-feed')?.items?.length ?? 0) >= 4
              && Boolean(document.querySelector('#pane-chat .imp-md-table-wrap'))
              && Boolean(document.querySelector('#pane-chat .imp-cb-scroll'))`,
            ),
          `${vp.label} Chat feed ready`,
        );
        // Allow trailing-edge <=10Hz frame resize flush and 240ms settle timer to complete.
        await sleep(450);

        await assertZeroRootOverflow(`${vp.label} Chat`);
        await revealChatKey('msg-1', `document.querySelector('#pane-chat [data-key="msg-1"] imp-frame[data-state="ready"]')`, `${vp.label} wrapped-9col ready`);
        await sleep(250);
        await assertFrameScroller(
          '#pane-chat',
          'wrapped-9col',
          '#wrap',
          `${vp.label} Chat wrapped-9col`,
          {
            minFrameHeight: 110,
            checkLastTh: true,
          },
        );
        await revealChatKey('msg-2', `document.querySelectorAll('#pane-chat [data-key="msg-2"] imp-frame[data-state="ready"]').length >= 4`, `${vp.label} msg-2 frames ready`);
        await sleep(250);
        await assertFrameScroller(
          '#pane-chat',
          'bare-card-9col',
          '#bare-card',
          `${vp.label} Chat bare-card-9col`,
          {
            minFrameHeight: 90,
            checkLastTh: true,
          },
        );
        await assertFrameScroller(
          '#pane-chat',
          'bare-body-9col',
          'body',
          `${vp.label} Chat bare-body-9col`,
          {
            minFrameHeight: 80,
            checkLastTh: true,
          },
        );
        await assertFrameScroller(
          '#pane-chat',
          'wide-div',
          '#div-wrap',
          `${vp.label} Chat wide-div`,
          {
            minFrameHeight: 70,
            minScrollWidth: 900,
          },
        );
        await assertFrameScroller(
          '#pane-chat',
          'wide-pre',
          '#p',
          `${vp.label} Chat wide-pre`,
          {
            minFrameHeight: 55,
          },
        );
        await revealChatKey('msg-3', `document.querySelector('#pane-chat .imp-md-table-wrap') && document.querySelector('#pane-chat .imp-cb-scroll')`, `${vp.label} msg-3 ready`);
        await assertHostScroller(
          '#pane-chat .imp-md-table-wrap',
          `${vp.label} Chat md-table`,
          true,
        );
        await assertHostScroller(
          '#pane-chat .imp-cb-scroll',
          `${vp.label} Chat code-block`,
        );

        // Tall >720px <html-inline> frame remains vertically scrollable.
        await revealChatKey('msg-4', `document.querySelector('#pane-chat [data-key="msg-4"] imp-frame[data-state="ready"]')`, `${vp.label} tall-card ready`);
        await sleep(250);
        const tallHandle = await resolveFrameHandle('#pane-chat', 'tall-card');
        const tall = (await evalJs(
          cdp!,
          `(() => { const d = document.documentElement; return { sh: d.scrollHeight, ch: d.clientHeight, oy: getComputedStyle(d).overflowY }; })()`,
          tallHandle,
        )) as {sh: number; ch: number; oy: string};
        assert.equal(
          tall.oy,
          'auto',
          `${vp.label} tall-card: html overflow-y must be auto when rawH > MAX`,
        );
        assert.ok(
          tall.sh > tall.ch + 100,
          `${vp.label} tall-card: expected vertical scroll (${tall.sh} <= ${tall.ch})`,
        );

        // Open mobile Thread Detail for msg-1.
        await cdp!.send('Page.navigate', {url: `${baseUrl}/?thread=msg-1`});
        await waitFor(
          () =>
            evalBool(
              cdp!,
              `(() => {
                const split = document.querySelector('#chat.imp-wb-page-split');
                if (split?.getAttribute('data-mobile-detail') !== 'true') return false;
                const f = document.querySelector('#pane-chat-detail imp-feed');
                if (!f || (f.items?.length ?? 0) < 3) return false;
                if (f.pin !== 'none') f.pin = 'none';
                const root = document.querySelector('#pane-chat-detail [data-key="root:msg-1"]');
                const r = root?.getBoundingClientRect();
                if (!r || r.top < 0 || r.top > window.innerHeight * 0.6) {
                  f.scrollToItem('root:msg-1', { align: 'start', focus: true });
                }
                return document.querySelectorAll('#pane-chat-detail imp-frame[data-state="ready"]').length >= 4
                  && Boolean(document.querySelector('#pane-chat-detail .imp-md-table-wrap'))
                  && Boolean(document.querySelector('#pane-chat-detail .imp-cb-scroll'));
              })()`,
            ),
          `${vp.label} Thread Detail ready`,
        );
        await sleep(450);

        await assertZeroRootOverflow(`${vp.label} Thread Detail`);
        await assertFrameScroller(
          '#pane-chat-detail',
          'wrapped-9col',
          '#wrap',
          `${vp.label} Thread wrapped-9col`,
          {
            minFrameHeight: 110,
            checkLastTh: true,
          },
        );
        await assertFrameScroller(
          '#pane-chat-detail',
          'bare-card-9col',
          '#bare-card',
          `${vp.label} Thread bare-card-9col`,
          {
            minFrameHeight: 90,
            checkLastTh: true,
          },
        );
        await assertFrameScroller(
          '#pane-chat-detail',
          'bare-body-9col',
          'body',
          `${vp.label} Thread bare-body-9col`,
          {
            minFrameHeight: 80,
            checkLastTh: true,
          },
        );
        await assertFrameScroller(
          '#pane-chat-detail',
          'wide-pre',
          '#p',
          `${vp.label} Thread wide-pre`,
          {
            minFrameHeight: 55,
          },
        );
        await assertHostScroller(
          '#pane-chat-detail .imp-md-table-wrap',
          `${vp.label} Thread md-table`,
          true,
        );
        await assertHostScroller(
          '#pane-chat-detail .imp-cb-scroll',
          `${vp.label} Thread code-block`,
        );
      });
    }

    it('360x800: constrains direct /api/frame srcHtml without swarm prelude', async () => {
      await setMobileViewport(360, 800);
      await cdp!.send('Page.navigate', {url: `${baseUrl}/`});
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `(() => {
              const f = document.querySelector('#pane-chat imp-feed');
              if (f && (f.items?.length ?? 0) >= 4) {
                if (f.pin !== 'none') f.pin = 'none';
                if (!document.querySelector('#pane-chat [data-aux-id="kn-wide"]')) f.scrollToItem('msg-1', { align: 'start', focus: true });
              }
              return Boolean(document.querySelector('#pane-chat [data-aux-id="kn-wide"]'));
            })()`,
          ),
        'Aux chips rendered',
      );

      // Direct /api/frame <imp-frame> with raw srcHtml (no swarm tokens.ts prelude).
      await evalJs(
        cdp!,
        `(() => {
        const host = document.createElement('div');
        host.id = 'direct-frame-host';
        host.style.cssText = 'position:fixed;inset:120px 16px auto 16px;z-index:999;background:var(--imp-surface-1);';
        const f = document.createElement('imp-frame');
        f.title = 'direct-bare-9col';
        f.srcHtml = ${JSON.stringify(PLAIN_BARE_TABLE)};
        host.appendChild(f);
        document.body.appendChild(host);
      })()`,
      );
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `document.querySelector('#direct-frame-host imp-frame')?.dataset.state === 'ready'`,
          ),
        'direct /api/frame ready',
      );
      await sleep(200);
      await assertFrameScroller(
        '#direct-frame-host',
        'direct-bare-9col',
        'body',
        '360x800 direct /api/frame bare-9col',
        {
          minFrameHeight: 48,
          checkLastTh: true,
        },
      );
      await evalJs(
        cdp!,
        `document.getElementById('direct-frame-host')?.remove();`,
      );
    });

    it('360x800: touch-scrolls Aux dialog table/<pre> and guards mobile thread left-edge swipe-back', async () => {
      await setMobileViewport(360, 800);
      await cdp!.send('Page.navigate', {url: `${baseUrl}/`});
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `(() => {
              const f = document.querySelector('#pane-chat imp-feed');
              if (f && (f.items?.length ?? 0) >= 4) {
                if (f.pin !== 'none') f.pin = 'none';
                if (!document.querySelector('#pane-chat [data-aux-id="kn-wide"]')) f.scrollToItem('msg-1', { align: 'start', focus: true });
              }
              return Boolean(document.querySelector('#pane-chat [data-aux-id="kn-wide"]'));
            })()`,
          ),
        'Aux chips rendered',
      );

      // Aux dialog wide markdown table.
      await evalJs(
        cdp!,
        `document.querySelector('#pane-chat [data-aux-id="kn-wide"]').click();`,
      );
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `Boolean(document.querySelector('imp-dialog[open] .imp-md-table-wrap, dialog[open] .imp-md-table-wrap'))`,
          ),
        'Aux markdown dialog open',
      );
      await assertZeroRootOverflow('360x800 Aux md dialog');
      await assertHostScroller(
        'imp-dialog[open] .imp-md-table-wrap, dialog[open] .imp-md-table-wrap',
        '360x800 Aux md-table',
        true,
      );
      await cdp!.send('Input.dispatchKeyEvent', {
        type: 'keyDown',
        key: 'Escape',
        code: 'Escape',
      });
      await cdp!.send('Input.dispatchKeyEvent', {
        type: 'keyUp',
        key: 'Escape',
        code: 'Escape',
      });
      await sleep(200);

      // Aux dialog wide raw <pre>: inherits base.css :where(pre) touch-scroll rules and wraps cleanly
      // under white-space: pre-wrap; a bare white-space: pre inside the dialog scrolls horizontally.
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `(() => {
              const f = document.querySelector('#pane-chat imp-feed');
              if (f && (f.items?.length ?? 0) >= 4) {
                if (f.pin !== 'none') f.pin = 'none';
                if (!document.querySelector('#pane-chat [data-aux-id="kn-pre"]')) f.scrollToItem('msg-1', { align: 'start', focus: true });
              }
              return Boolean(document.querySelector('#pane-chat [data-aux-id="kn-pre"]'));
            })()`,
          ),
        'Aux kn-pre chip visible',
      );
      await evalJs(
        cdp!,
        `document.querySelector('#pane-chat [data-aux-id="kn-pre"]').click();`,
      );
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `Boolean(document.querySelector('imp-dialog[open] .swarm-aux-pre, dialog[open] .swarm-aux-pre'))`,
          ),
        'Aux pre dialog open',
      );
      await assertZeroRootOverflow('360x800 Aux pre dialog');
      const auxPreStyle = (await evalJs(
        cdp!,
        `(() => {
        const el = document.querySelector('imp-dialog[open] .swarm-aux-pre, dialog[open] .swarm-aux-pre');
        const cs = getComputedStyle(el);
        const bare = document.createElement('pre');
        bare.id = 'bare-aux-pre';
        bare.style.whiteSpace = 'pre';
        bare.textContent = ${JSON.stringify(UNBROKEN_PRE)};
        el.parentElement.appendChild(bare);
        return { ox: cs.overflowX, obx: cs.overscrollBehaviorX, ta: cs.touchAction, sw: el.scrollWidth, cw: el.clientWidth };
      })()`,
      )) as {ox: string; obx: string; ta: string; sw: number; cw: number};
      assert.equal(auxPreStyle.ox, 'auto', 'Aux pre overflow-x');
      assert.equal(auxPreStyle.obx, 'contain', 'Aux pre overscroll-behavior-x');
      assert.equal(auxPreStyle.ta, 'pan-x pan-y', 'Aux pre touch-action');
      await assertHostScroller('#bare-aux-pre', '360x800 Aux bare <pre>');

      // Mobile thread left-edge swipe-back must yield to horizontal scrollers & <imp-frame>.
      await cdp!.send('Page.navigate', {url: `${baseUrl}/?thread=msg-1`});
      await waitFor(
        () =>
          evalBool(
            cdp!,
            `document.querySelectorAll('#pane-chat-detail imp-frame[data-state="ready"]').length >= 1
            && Boolean(document.querySelector('#pane-chat-detail .imp-md-table-wrap'))
            && Boolean(document.querySelector('#pane-chat-detail .imp-cb-scroll'))`,
          ),
        'Thread ready for edge-swipe guard',
      );
      const swipeResults = (await evalJs(
        cdp!,
        `(async () => {
        const tp = document.querySelector('#pane-chat-detail');
        const r = tp.getBoundingClientRect();
        const wb = window.__impWorkbench;
        const swipe = async (target, id, startOffset) => {
          target.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, pointerId: id, clientX: r.left + startOffset, clientY: r.top + 200 }));
          target.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, pointerId: id, clientX: r.left + 120, clientY: r.top + 202 }));
          await new Promise((res) => setTimeout(res, 80));
          return wb.params.peek().thread;
        };
        const barePre = document.createElement('pre');
        barePre.textContent = ${JSON.stringify(UNBROKEN_PRE)};
        tp.querySelector('.swarm-msg-body').appendChild(barePre);
        const onTable = await swipe(tp.querySelector('.imp-md-table-wrap td'), 11, 12);
        const onCode = await swipe(tp.querySelector('.imp-cb-scroll'), 12, 12);
        const onPre = await swipe(barePre, 15, 12);
        const onFrame = await swipe(tp.querySelector('imp-frame'), 13, 12);
        const onPane = await swipe(tp, 14, 8);
        return { onTable, onCode, onPre, onFrame, onPane };
      })()`,
      )) as {
        onTable: string;
        onCode: string;
        onPre: string;
        onFrame: string;
        onPane: string;
      };
      assert.equal(
        swipeResults.onTable,
        'msg-1',
        'edge swipe inside markdown table must not close thread',
      );
      assert.equal(
        swipeResults.onCode,
        'msg-1',
        'edge swipe inside code block must not close thread',
      );
      assert.equal(
        swipeResults.onPre,
        'msg-1',
        'edge swipe inside wide <pre> must not close thread',
      );
      assert.equal(
        swipeResults.onFrame,
        'msg-1',
        'edge swipe inside <imp-frame> must not close thread',
      );
      assert.equal(
        swipeResults.onPane,
        '',
        'edge swipe on plain #pane-chat-detail must still close thread',
      );
    });

    it('320x640 / 360x800 / 412x915: zero root horizontal overflow across all Workbench views and zero errors', async () => {
      const routes = [
        '/',
        '/?thread=msg-1',
        '/?view=agents',
        '/?view=agents&agent=lead',
        '/?view=quota',
        '/?view=settings',
      ];
      for (const vp of [
        {width: 320, height: 640},
        {width: 360, height: 800},
        {width: 412, height: 915},
      ]) {
        await setMobileViewport(vp.width, vp.height);
        for (const route of routes) {
          await cdp!.send('Page.navigate', {url: `${baseUrl}${route}`});
          await waitFor(
            () =>
              evalBool(
                cdp!,
                `Boolean(document.querySelector('imp-shell')) && document.readyState === 'complete' && window.__impWorkbench?.state?.sync?.peek?.()?.phase === 'live' && [...document.querySelectorAll('link[rel="stylesheet"]')].every((l) => Boolean(l.sheet))`,
              ),
            `${vp.width} ${route}`,
          );
          await sleep(180);
          await assertZeroRootOverflow(`${vp.width}x${vp.height} ${route}`);
        }
      }
      assert.deepEqual(
        pageErrors,
        [],
        `unexpected page errors: ${pageErrors.join('; ')}`,
      );
      assert.deepEqual(
        consoleErrors,
        [],
        `unexpected console/CSP errors: ${consoleErrors.join('; ')}`,
      );
    });
  },
);
