/**
 * Real server-backed headless Chrome CDP regression test for inline Chat
 * permission Decision Cards, sticky above-omnibox approval bar, live waiting
 * status, and end-to-end agent unblock (`imp up` + fake `claude` runtime).
 *
 * Verifies on BOTH mobile (390x844) and desktop (1280x800) with zero manual refresh:
 *  1. Permission-gated shell command surfaces the sticky feed approval bar,
 *     live `@lead waiting for approval…` status, Brief nav badge, and (after
 *     clicking Review) the inline Decision Card + sticky thread approval bar
 *     with >= 44x44 mobile touch targets, zero omnibox overlap, and no duplicate
 *     feed bar on desktop split view.
 *  2. Clicking Allow once (double-clicked for idempotency) resolves the card to
 *     `Allowed`, clears the sticky bar across both tabs via SSE, unblocks the
 *     agent to reply in-thread, and emits zero spurious `human_post` re-wake.
 *  3. Clicking Deny on the sticky bar resolves the card to `Denied`, clears the
 *     sticky bar across both tabs, and unblocks the agent with denial feedback.
 *  4. Letting a permission request expire transitions the card to `Expired`,
 *     clears the sticky bar, and persists across a full page reload.
 */

import assert from 'node:assert/strict';
import { type ChildProcess, spawn, spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(TEST_DIR, '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [
  process.env['IMP_BIN'],
  resolve(REPO_ROOT, 'target/debug/imp'),
  resolve(REPO_ROOT, 'target/release/imp'),
].find((p): p is string => Boolean(p && existsSync(p)));
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : !IMP_BIN && !REQUIRE
    ? 'IMP_BIN unavailable (set IMP_BIN; set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;
const SHOTS_DIR = process.env['IMP_SHOTS_DIR']?.trim() || '';

const CMD_TEXT = "find ~ -maxdepth 3 -name 'impromptu' 2>/dev/null | head -n 20";
const CMD_DESC = 'Locate the Impromptu codebase and docs';

const FAKE_CLAUDE_PY = `#!/usr/bin/env python3
import json, os, sys, time

LOG = os.environ["FAKE_CLAUDE_LOG"]
def log(ev):
    with open(LOG, "a") as f:
        f.write(json.dumps({"ts": time.time(), **ev}) + "\\n")

argv = sys.argv[1:]
if "--version" in argv or "-v" in argv:
    print("2.1.12 (Claude Code)")
    sys.exit(0)
if argv[:2] == ["auth", "status"]:
    print(json.dumps({"loggedIn": True, "authMethod": "claude.ai", "email": "test@example.com"}))
    sys.exit(0)

sid, model = "fake-sess-1", "sonnet"
for i, a in enumerate(argv):
    if a in ("--session-id", "--resume", "-r") and i + 1 < len(argv):
        sid = argv[i + 1]
    elif a == "--model" and i + 1 < len(argv):
        model = argv[i + 1]

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\\n")
    sys.stdout.flush()

send({"type": "system", "subtype": "init", "session_id": sid, "model": model})
turn = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    t = msg.get("type")
    if t == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": msg.get("request_id", ""), "response": {}}})
    elif t == "user":
        turn += 1
        log({"event": "user_turn", "turn": turn})
        send({
            "type": "control_request",
            "request_id": f"perm_{turn}",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "tool_use_id": f"tu_{turn}",
                "input": {
                    "command": ${JSON.stringify(CMD_TEXT)},
                    "description": ${JSON.stringify(CMD_DESC)},
                },
            },
        })
        behavior, detail = "eof", ""
        for rline in sys.stdin:
            rline = rline.strip()
            if not rline:
                continue
            rmsg = json.loads(rline)
            if rmsg.get("type") == "control_response":
                inner = (rmsg.get("response") or {}).get("response") or {}
                behavior = inner.get("behavior", "unknown")
                detail = inner.get("message", "")
                break
            elif rmsg.get("type") == "control_request":
                send({"type": "control_response", "response": {"subtype": "success", "request_id": rmsg.get("request_id", ""), "response": {}}})
        log({"event": "decision", "turn": turn, "behavior": behavior, "detail": detail})
        reply = f"FAKE_REPLY turn={turn} behavior={behavior} detail={detail}"
        send({"type": "assistant", "session_id": sid, "message": {"id": f"msg_{turn}", "role": "assistant", "model": model, "content": [{"type": "text", "text": reply}]}})
        send({"type": "result", "subtype": "success", "is_error": False, "session_id": sid, "result": reply, "usage": {"input_tokens": 10, "output_tokens": 10}})
`;

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function waitFor<T>(label: string, timeoutMs: number, fn: () => Promise<T | null | false | undefined>): Promise<T> {
  const end = Date.now() + timeoutMs;
  let lastErr: unknown;
  while (Date.now() < end) {
    try {
      const v = await fn();
      if (v) return v;
    } catch (e) {
      lastErr = e;
    }
    await sleep(150);
  }
  throw new Error(`timed out waiting for ${label} (${timeoutMs}ms)${lastErr ? `: ${String(lastErr)}` : ''}`);
}

describe('Live imp up inline permission Decision Card & sticky approval bar CDP', { skip: SKIP }, () => {
  it('surfaces approvals on feed + thread (390x844 & 1280x800), unblocks on Allow/Deny without re-wake, and persists Expired', { timeout: 120_000 }, async () => {
    assert.ok(CHROME, 'Chrome required when IMP_REQUIRE_CDP=1');
    assert.ok(IMP_BIN, 'IMP_BIN required when IMP_REQUIRE_CDP=1');
    if (SHOTS_DIR) mkdirSync(SHOTS_DIR, { recursive: true });

    const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-live-approvals-'));
    const dataDir = join(tmp, 'data');
    const cfgHome = join(tmp, 'cfg');
    const stateHome = join(tmp, 'state');
    const cacheHome = join(tmp, 'cache');
    const cfgDir = join(cfgHome, 'impromptu');
    const fakeBin = join(tmp, 'fake-claude');
    const fakeLog = join(tmp, 'fake-claude.jsonl');
    const cfgPath = join(cfgDir, 'config.toml');
    mkdirSync(cfgDir, { recursive: true });
    mkdirSync(dataDir, { recursive: true });
    mkdirSync(stateHome, { recursive: true });
    mkdirSync(cacheHome, { recursive: true });
    writeFileSync(fakeBin, FAKE_CLAUDE_PY.replace('os.environ["FAKE_CLAUDE_LOG"]', JSON.stringify(fakeLog)), 'utf8');
    chmodSync(fakeBin, 0o755);
    writeFileSync(fakeLog, '', 'utf8');
    writeFileSync(cfgPath, [
      'model = "claude:sonnet"',
      '',
      '[plugins.agents]',
      'default_interaction_timeout_ms = 15000',
      '',
      '[plugins.claude]',
      'enabled = true',
      `binary_path = ${JSON.stringify(fakeBin)}`,
      'credential_mode = "cli_login"',
      '',
    ].join('\n'), 'utf8');

    const impEnv: NodeJS.ProcessEnv = {
      ...process.env,
      XDG_CONFIG_HOME: cfgHome,
      XDG_STATE_HOME: stateHome,
      XDG_CACHE_HOME: cacheHome,
      FAKE_CLAUDE_LOG: fakeLog,
    };
    const readFakeLog = (): Array<Record<string, unknown>> =>
      readFileSync(fakeLog, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l) as Record<string, unknown>);

    let chrome: ChildProcess | null = null;
    let profileDir = '';
    let ws: WebSocket | null = null;
    let startedImp = false;

    try {
      const up = spawnSync(IMP_BIN, [
        'up', '--detach', '--json', '--port', '0',
        '--localhost-only', '--no-tailscale', '--no-setup', '--non-interactive',
        '--config', cfgPath, '--data-dir', dataDir,
      ], { env: impEnv, encoding: 'utf8', timeout: 45_000 });
      assert.equal(up.status, 0, `imp up failed (rc=${up.status}): stdout=${up.stdout} stderr=${up.stderr}`);
      startedImp = true;
      const readyLine = up.stdout.trim().split('\n').reverse().find((l) => l.includes('"ui_url"'));
      assert.ok(readyLine, `missing triad_ready JSON in: ${up.stdout}`);
      const ready = JSON.parse(readyLine) as { ui_url: string; lead?: { state?: string } };
      assert.equal(ready.lead?.state, 'ready', `expected lead ready, got ${readyLine}`);
      const uiUrl = ready.ui_url;

      profileDir = mkdtempSync(join(resolveTmpParent(), 'imp-live-approvals-chrome-'));
      chrome = spawn(CHROME, [
        '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
        '--disable-background-networking', '--disable-background-timer-throttling',
        '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows',
        '--remote-debugging-port=0', `--user-data-dir=${profileDir}`, 'about:blank',
      ], { stdio: ['ignore', 'pipe', 'pipe'] });
      const wsUrl = await new Promise<string>((res, rej) => {
        const t = setTimeout(() => rej(new Error('chrome startup timeout')), 15_000);
        chrome!.stderr!.on('data', (d: Buffer) => {
          const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(d.toString());
          if (m?.[1]) { clearTimeout(t); res(m[1]); }
        });
        chrome!.on('exit', (c) => { clearTimeout(t); rej(new Error(`chrome exited ${c}`)); });
      });
      ws = new WebSocket(wsUrl);
      await new Promise((r) => ws!.addEventListener('open', r, { once: true }));
      let nextId = 1;
      const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
      const pageErrors: string[] = [];
      ws.addEventListener('message', (ev) => {
        const m = JSON.parse(String(ev.data)) as { id?: number; result?: unknown; error?: unknown; method?: string; params?: Record<string, unknown> };
        if (m.id && pending.has(m.id)) {
          const p = pending.get(m.id)!;
          pending.delete(m.id);
          if (m.error) p.rej(new Error(JSON.stringify(m.error)));
          else p.res(m.result);
        } else if (m.method === 'Runtime.exceptionThrown') {
          pageErrors.push(JSON.stringify(m.params?.['exceptionDetails']).slice(0, 400));
        }
      });
      const cdp = (method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> =>
        new Promise((res, rej) => {
          const id = nextId++;
          pending.set(id, { res: res as (v: unknown) => void, rej });
          ws!.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
        });

      const openTab = async (width: number, height: number, mobile: boolean) => {
        const { browserContextId } = await cdp('Target.createBrowserContext') as { browserContextId: string };
        const { targetId } = await cdp('Target.createTarget', { url: 'about:blank', browserContextId, newWindow: true }) as { targetId: string };
        const { sessionId } = await cdp('Target.attachToTarget', { targetId, flatten: true }) as { sessionId: string };
        await cdp('Page.enable', {}, sessionId);
        await cdp('Runtime.enable', {}, sessionId);
        await cdp('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile }, sessionId);
        if (mobile) await cdp('Emulation.setTouchEmulationEnabled', { enabled: true }, sessionId);
        const ev = async <T>(expr: string): Promise<T> => {
          const r = await cdp('Runtime.evaluate', { expression: `(() => { ${expr} })()`, returnByValue: true, awaitPromise: true }, sessionId) as {
            result?: { value?: T }; exceptionDetails?: unknown;
          };
          if (r.exceptionDetails) throw new Error(JSON.stringify(r.exceptionDetails));
          return r.result?.value as T;
        };
        const shot = async (name: string): Promise<void> => {
          if (!SHOTS_DIR) return;
          await cdp('Page.bringToFront', {}, sessionId);
          const r = await cdp('Page.captureScreenshot', { format: 'png' }, sessionId) as { data: string };
          writeFileSync(join(SHOTS_DIR, name), Buffer.from(r.data, 'base64'));
        };
        const click = async (sel: string, times = 1): Promise<void> => {
          await cdp('Page.bringToFront', {}, sessionId);
          const pt = await ev<{ x: number; y: number } | null>(`
            const el = document.querySelector(${JSON.stringify(sel)});
            if (!el) return null;
            el.scrollIntoView({ block: 'nearest' });
            const r = el.getBoundingClientRect();
            return r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
          `);
          assert.ok(pt, `clickable element not found: ${sel}`);
          for (let i = 0; i < times; i++) {
            await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 }, sessionId);
            await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 }, sessionId);
          }
        };
        const sendMsg = async (text: string): Promise<void> => {
          await cdp('Page.bringToFront', {}, sessionId);
          await waitFor('omnibox input', 10_000, () => ev<boolean>(`
            const ta = document.querySelector('imp-omnibox')?.querySelector('textarea, input, [contenteditable="true"]');
            if (!ta) return false;
            ta.focus();
            return true;
          `));
          await cdp('Input.insertText', { text }, sessionId);
          await sleep(200);
          const pt = await ev<{ x: number; y: number } | null>(`
            const ob = document.querySelector('imp-omnibox');
            const btns = [...(ob?.querySelectorAll('button, imp-button') || [])];
            const b = btns.find((x) => {
              const r = x.getBoundingClientRect();
              return r.width > 0 && !x.disabled && /send|submit/i.test((x.getAttribute('aria-label') || '') + ' ' + (x.dataset.part || '') + ' ' + x.className);
            });
            if (!b) return null;
            const r = b.getBoundingClientRect();
            return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
          `);
          assert.ok(pt, 'omnibox send button not found');
          await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 }, sessionId);
          await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 }, sessionId);
        };
        await cdp('Page.navigate', { url: `${uiUrl}/?view=chat` }, sessionId);
        await waitFor('chat feed mounted', 15_000, () => ev<boolean>(`return Boolean(document.querySelector('.swarm-feed') && document.querySelector('imp-omnibox'));`));
        return { sessionId, ev, shot, click, sendMsg };
      };

      const mob = await openTab(390, 844, true);
      const dsk = await openTab(1280, 800, false);

      // 1. Send message 1 from mobile Chat feed -> verify sticky feed bar + waiting status on BOTH tabs (zero reload).
      await mob.sendMsg('Find the impromptu docs');
      const readFeedBar = `
        const wrap = document.querySelector('.swarm-feed-approvals');
        const bar = wrap?.querySelector('[data-part="approval-bar"]');
        if (!wrap || wrap.hidden || !bar || bar.hidden) return null;
        const ob = document.querySelector('#workbench-omnibox [data-part="bar"]') || document.querySelector('imp-omnibox');
        const br = bar.getBoundingClientRect(), or = ob ? ob.getBoundingClientRect() : null;
        const st = document.querySelector('.swarm-entry-status[data-phase="waiting"]');
        const small = [...bar.querySelectorAll('imp-button:not([hidden])')].map((b) => {
          const r = b.getBoundingClientRect();
          return { a: b.dataset.action, w: Math.round(r.width), h: Math.round(r.height) };
        }).filter((x) => x.w < 44 || x.h < 44);
        const brief = document.querySelector('[data-slot-id="brief"]')?.getAttribute('aria-label')
          || document.querySelector('[aria-label*="to decide"]')?.getAttribute('aria-label') || '';
        return {
          title: bar.querySelector('[data-part="approval-bar-title"]')?.textContent?.trim() || '',
          cmd: bar.querySelector('[data-part="approval-bar-command"]')?.textContent?.trim() || '',
          status: st?.textContent?.trim() || '',
          overlapsOmni: Boolean(or && br.bottom > or.top + 1),
          overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          small,
          brief,
        };
      `;
      const mobFeed = await waitFor('mobile feed approval bar + waiting status + Brief badge', 15_000, async () => {
        const r = await mob.ev<Record<string, unknown> | null>(readFeedBar);
        return r && r['status'] && r['brief'] === 'Brief · 1 to decide' ? r : null;
      });
      const dskFeed = await waitFor('desktop feed approval bar + waiting status + Brief badge', 15_000, async () => {
        const r = await dsk.ev<Record<string, unknown> | null>(readFeedBar);
        return r && r['status'] && r['brief'] === 'Brief · 1 to decide' ? r : null;
      });
      assert.equal(mobFeed['title'], '@lead needs permission to run shell');
      assert.equal(mobFeed['cmd'], CMD_TEXT);
      assert.equal(mobFeed['status'], '@lead waiting for approval…');
      assert.equal(mobFeed['overlapsOmni'], false, `mobile feed bar overlaps omnibox: ${JSON.stringify(mobFeed)}`);
      assert.equal(mobFeed['overflowX'], 0);
      assert.deepEqual(mobFeed['small'], [], 'mobile feed bar buttons must be >= 44x44');
      assert.equal(mobFeed['brief'], 'Brief · 1 to decide');
      assert.equal(dskFeed['title'], '@lead needs permission to run shell');
      assert.equal(dskFeed['brief'], 'Brief · 1 to decide');
      assert.equal(dskFeed['overlapsOmni'], false, `desktop feed bar overlaps omnibox: ${JSON.stringify(dskFeed)}`);
      assert.equal(dskFeed['overflowX'], 0);
      await mob.shot('01_mobile_feed_pending.png');
      await dsk.shot('01_desktop_feed_pending.png');

      // Click Review on both tabs -> verify inline Decision Card + sticky thread bar (and hidden duplicate feed bar on desktop).
      await mob.click('.swarm-feed-approvals [data-action="review-approval"]');
      await dsk.click('.swarm-feed-approvals [data-action="review-approval"]');
      const readThreadPending = `
        const card = document.querySelector('.swarm-thread [data-part="thread-permission-card"]');
        const bar = document.querySelector('.swarm-thread-prompts [data-part="approval-bar"]');
        if (!card || !bar || bar.hidden) return null;
        const ob = document.querySelector('#workbench-omnibox [data-part="bar"]') || document.querySelector('imp-omnibox');
        const br = bar.getBoundingClientRect(), or = ob ? ob.getBoundingClientRect() : null;
        const feedWrap = document.querySelector('.swarm-feed-approvals');
        const small = [...card.querySelectorAll('imp-button:not([hidden])'), ...bar.querySelectorAll('imp-button:not([hidden])')].map((b) => {
          const r = b.getBoundingClientRect();
          return { a: b.dataset.action, w: Math.round(r.width), h: Math.round(r.height) };
        }).filter((x) => x.w < 44 || x.h < 44);
        return {
          title: card.querySelector('[data-part="thread-permission-title"]')?.textContent?.trim() || '',
          cmd: card.querySelector('[data-part="thread-permission-command"]')?.textContent?.trim() || '',
          meta: card.querySelector('.stp-m')?.textContent?.trim() || '',
          inLog: Boolean(card.closest('.imp-feed-log')),
          barTitle: bar.querySelector('[data-part="approval-bar-title"]')?.textContent?.trim() || '',
          barOverlapsOmni: Boolean(or && br.bottom > or.top + 1),
          feedBarHidden: !feedWrap || Boolean(feedWrap.hidden),
          overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          small,
          actText: document.querySelector('.swarm-thread-activity .swarm-activity-label')?.textContent?.trim() || '',
        };
      `;
      const mobTh = await waitFor('mobile thread inline card + sticky bar', 10_000, () => mob.ev<Record<string, unknown> | null>(readThreadPending));
      const dskTh = await waitFor('desktop thread inline card + sticky bar', 10_000, async () => {
        const r = await dsk.ev<Record<string, unknown> | null>(readThreadPending);
        return r && r['feedBarHidden'] ? r : null;
      });
      assert.equal(mobTh['title'], 'lead wants to run:');
      assert.equal(mobTh['cmd'], CMD_TEXT);
      assert.equal(mobTh['meta'], `Tool: Bash · ${CMD_DESC}`);
      assert.equal(mobTh['inLog'], true);
      assert.equal(mobTh['barTitle'], '@lead needs permission to run shell');
      assert.equal(mobTh['barOverlapsOmni'], false);
      assert.equal(mobTh['overflowX'], 0);
      assert.deepEqual(mobTh['small'], [], 'mobile thread card/bar buttons must be >= 44x44');
      assert.equal(dskTh['barOverlapsOmni'], false);
      assert.equal(dskTh['feedBarHidden'], true);
      assert.equal(dskTh['overflowX'], 0);
      await mob.shot('02_mobile_thread_pending.png');
      await dsk.shot('02_desktop_thread_pending.png');

      // 2. Double-click Allow once on mobile -> unblocks agent, resolves to Allowed, clears bar on BOTH tabs, 0 re-wake.
      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="allow-once"]', 2);
      await waitFor('fake claude turn 1 allow', 10_000, async () =>
        readFakeLog().some((e) => e['event'] === 'decision' && e['turn'] === 1 && e['behavior'] === 'allow'));
      const waitResolved = (tab: typeof mob, state: string, replyNeedle: string) =>
        waitFor(`resolved ${state} + ${replyNeedle}`, 25_000, () => tab.ev<boolean>(`
          const pending = document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length;
          const bar = document.querySelector('.swarm-thread-prompts [data-part="approval-bar"]');
          const res = document.querySelector('.swarm-thread [data-part="thread-permission-resolved"][data-state="${state}"]');
          const hasReply = (document.querySelector('.swarm-thread')?.textContent || '').includes(${JSON.stringify(replyNeedle)});
          return pending === 0 && (!bar || bar.hidden) && Boolean(res) && hasReply;
        `));
      await Promise.all([
        waitResolved(mob, 'allowed', 'FAKE_REPLY turn=1 behavior=allow'),
        waitResolved(dsk, 'allowed', 'FAKE_REPLY turn=1 behavior=allow'),
      ]);
      await sleep(2_000);
      const turnsAfterAllow = readFakeLog().filter((e) => e['event'] === 'user_turn').length;
      assert.equal(turnsAfterAllow, 1, `expected 0 spurious re-wake after Allow, got ${turnsAfterAllow} turns`);
      await mob.shot('03_mobile_thread_allowed.png');

      // 3. Send reply 2 in-thread on desktop -> appears live via SSE -> click Deny on sticky bar.
      await dsk.sendMsg('Try again so I can deny');
      await Promise.all([
        waitFor('mobile turn 2 pending', 10_000, () => mob.ev<Record<string, unknown> | null>(readThreadPending)),
        waitFor('desktop turn 2 pending', 10_000, () => dsk.ev<Record<string, unknown> | null>(readThreadPending)),
      ]);
      await dsk.click('.swarm-thread-prompts [data-action="bar-deny"]');
      await waitFor('fake claude turn 2 deny', 10_000, async () =>
        readFakeLog().some((e) => e['event'] === 'decision' && e['turn'] === 2 && e['behavior'] === 'deny'));
      await Promise.all([
        waitResolved(mob, 'denied', 'FAKE_REPLY turn=2 behavior=deny'),
        waitResolved(dsk, 'denied', 'FAKE_REPLY turn=2 behavior=deny'),
      ]);
      await dsk.shot('04_desktop_thread_denied.png');

      // 4. Send reply 3 in-thread -> let 15s timeout expire -> verify Expired persists across reload.
      await mob.sendMsg('Try once more and let it expire');
      await waitFor('mobile turn 3 pending', 10_000, () => mob.ev<Record<string, unknown> | null>(readThreadPending));
      await Promise.all([
        waitResolved(mob, 'expired', 'FAKE_REPLY turn=3 behavior=deny'),
        waitResolved(dsk, 'expired', 'FAKE_REPLY turn=3 behavior=deny'),
      ]);
      await cdp('Page.reload', {}, mob.sessionId);
      const statesAfterReload = await waitFor('expired persisted after reload', 15_000, async () => {
        const s = await mob.ev<string[]>(`
          return [...document.querySelectorAll('.swarm-thread [data-part="thread-permission-resolved"]')].map((e) => e.dataset.state || '');
        `);
        return s.includes('expired') ? s : null;
      });
      assert.deepEqual(statesAfterReload, ['allowed', 'denied', 'expired']);
      await mob.shot('05_mobile_thread_expired.png');

      assert.deepEqual(pageErrors, []);
    } finally {
      try { ws?.close(); } catch { /* ignore */ }
      if (chrome && profileDir) await stopChromeAndCleanProfile(chrome, profileDir);
      if (startedImp) {
        spawnSync(IMP_BIN, ['down', '--data-dir', dataDir], { env: impEnv, encoding: 'utf8', timeout: 20_000 });
      }
      rmSync(tmp, { recursive: true, force: true });
    }
  });
});
