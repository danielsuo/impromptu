/**
 * Real server-backed headless Chrome CDP regression test for inline Chat
 * permission Decision Cards, sticky above-omnibox approval bar, live waiting
 * status, and end-to-end agent unblock (`imp up` + fake `claude` runtime).
 *
 * Verifies on BOTH mobile (390x844) and desktop (1280x800) with zero manual refresh:
 *  1. Permission-gated shell command surfaces the sticky feed approval bar
 *     (hiding 1-tap `Allow once` -> `Review` + `Deny` when `.sab-cmd` is clipped
 *     on mobile), subtle `Live` badge, live `@lead waiting for approval…` status,
 *     Brief nav badge, and (after clicking Review) the inline Decision Card +
 *     sticky thread approval bar with >= 44x44 mobile touch targets, zero omnibox
 *     overlap, and no duplicate feed bar on desktop split view.
 *  2. Live fast path: double-clicking Allow once within the live window resolves
 *     the card to `Allowed`, clears the sticky bar across both tabs via SSE,
 *     unblocks the agent over the SAME open subprocess, and emits zero spurious
 *     second turn (`RC-5`).
 *  3. Paused -> fresh-connection resume (`Allow once`) + one-shot security:
 *     letting the live window elapse releases the subprocess cleanly with zero
 *     `"timed out"` reply and keeps the card actionable with `Paused · will resume`.
 *     Clicking Allow once shows `Resuming…`, spawns a fresh subprocess (`--resume`),
 *     auto-grants exact command A without re-prompting, and STILL prompts for a
 *     different command B (reusing `perm_1`); denying B finishes the reply in-thread.
 *  4. Paused -> fresh-connection resume (`Deny`): letting the live window elapse
 *     then clicking Deny spawns a fresh subprocess with `DENIED` context, posts
 *     the reply in-thread, and flips the card to `Denied`.
 *  5. Cross-restart durability: restarting `imp down` + `imp up` while a card is
 *     `Paused · will resume` and reloading the browser keeps the card open and
 *     actionable (zero duplicate prompt); clicking Allow once resumes on a fresh
 *     subprocess and completes the reply in-thread.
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

const CMD_TEXT = 'cargo test --package impromptu_agents --lib --no-fail-fast --offline --locked --quiet';
const CMD_DESC = 'Run the agent permission policy tests';
const CMD_FIND_RO = "find ~ -maxdepth 3 -name 'impromptu' 2>/dev/null | head -n 20";
const CMD_TW_2 = 'mkdir -p scratch/perm-check';
const CMD_B = 'rm -rf /tmp/unapproved-target';
const CMD_B_DESC = 'Unapproved follow-up command';

const FAKE_CLAUDE_PY = `#!/usr/bin/env python3
import atexit, json, os, signal, sys, time

LOG = os.environ["FAKE_CLAUDE_LOG"]
PID = os.getpid()
def log(ev):
    with open(LOG, "a") as f:
        f.write(json.dumps({"ts": time.time(), "pid": PID, **ev}) + "\\n")

argv = sys.argv[1:]
if "--version" in argv or "-v" in argv:
    print("2.1.12 (Claude Code)")
    sys.exit(0)
if argv[:2] == ["auth", "status"]:
    print(json.dumps({"loggedIn": True, "authMethod": "claude.ai", "email": "test@example.com"}))
    sys.exit(0)

sid, model, resumed = "fake-sess-1", "sonnet", False
for i, a in enumerate(argv):
    if a in ("--session-id", "--resume", "-r") and i + 1 < len(argv):
        sid = argv[i + 1]
        if a in ("--resume", "-r"):
            resumed = True
    elif a == "--model" and i + 1 < len(argv):
        model = argv[i + 1]

exited = False
def mark_exit(sig=None):
    global exited
    if not exited:
        exited = True
        log({"event": "exit", "sig": sig})
atexit.register(mark_exit)
for s in (signal.SIGTERM, signal.SIGINT):
    signal.signal(s, lambda signum, _f: (mark_exit(signum), sys.exit(0)))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\\n")
    sys.stdout.flush()

def ask_perm(req_id, cmd, desc, turn, tool_name="Bash", tool_input=None):
    send({
        "type": "control_request",
        "request_id": req_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": tool_name,
            "tool_use_id": f"tu_{PID}_{req_id}",
            "input": tool_input if tool_input is not None else {"command": cmd, "description": desc},
        },
    })
    for rline in sys.stdin:
        rline = rline.strip()
        if not rline:
            continue
        rmsg = json.loads(rline)
        if rmsg.get("type") == "control_response":
            inner = (rmsg.get("response") or {}).get("response") or {}
            behavior = inner.get("behavior", "unknown")
            detail = inner.get("message", "")
            log({"event": "decision", "turn": turn, "req_id": req_id, "cmd": cmd, "behavior": behavior, "detail": detail})
            return behavior, detail
        elif rmsg.get("type") == "control_request":
            send({"type": "control_response", "response": {"subtype": "success", "request_id": rmsg.get("request_id", ""), "response": {}}})
    log({"event": "eof_during_perm", "turn": turn, "req_id": req_id})
    sys.exit(0)

def finish(turn, reply):
    send({"type": "assistant", "session_id": sid, "message": {"id": f"msg_{PID}_{turn}", "role": "assistant", "model": model, "content": [{"type": "text", "text": reply}]}})
    send({"type": "result", "subtype": "success", "is_error": False, "session_id": sid, "result": reply, "usage": {"input_tokens": 10, "output_tokens": 10}})

log({"event": "spawn", "sid": sid, "resumed": resumed})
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
        raw = json.dumps(msg)
        is_resume = "[store:decision.resume" in raw
        log({"event": "user_turn", "turn": turn, "is_resume": is_resume, "resumed_proc": resumed})
        if is_resume and "verdict=DENIED" in raw:
            finish(turn, f"FAKE_REPLY pid={PID} mode=resumed_deny")
        elif is_resume and "verdict=APPROVED" in raw and "PAUSE_ALLOW_ONESHOT" in raw:
            ba, _ = ask_perm("perm_a", ${JSON.stringify(CMD_TEXT)}, "Rephrased after resume", turn)
            bb, _ = ask_perm("perm_1", ${JSON.stringify(CMD_B)}, ${JSON.stringify(CMD_B_DESC)}, turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=resumed_allow a={ba} b={bb}")
        elif is_resume and "verdict=APPROVED" in raw and "PAUSE_RESTART" in raw:
            ba, _ = ask_perm("perm_1", ${JSON.stringify(CMD_TEXT)}, ${JSON.stringify(CMD_DESC)}, turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=resumed_restart a={ba}")
        elif is_resume and "verdict=APPROVED" in raw and "RULE_SAVE_1" in raw:
            ba, _ = ask_perm("perm_rs", ${JSON.stringify(CMD_TEXT)}, ${JSON.stringify(CMD_DESC)}, turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=rule_save_1 behavior={ba}")
        elif "READ_ONLY_FIND" in raw:
            behavior, _ = ask_perm(f"perm_ro_{turn}", ${JSON.stringify(CMD_FIND_RO)}, "Locate codebase", turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=ro_find behavior={behavior}")
        elif "RULE_SAVE_1" in raw:
            behavior, _ = ask_perm(f"perm_rs_{turn}", ${JSON.stringify(CMD_TEXT)}, ${JSON.stringify(CMD_DESC)}, turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=rule_save_1 behavior={behavior}")
        elif "RULE_AUTO_2" in raw:
            behavior, _ = ask_perm(f"perm_ra_{turn}", ${JSON.stringify(CMD_TW_2)}, "Create scratch dir", turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=rule_auto_2 behavior={behavior}")
        elif "RULE_AFTER_REVOKE" in raw:
            behavior, _ = ask_perm(f"perm_rr_{turn}", ${JSON.stringify(CMD_TW_2)}, "Create scratch dir again", turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=rule_after_revoke behavior={behavior}")
        elif "EDIT_NEEDS_YOU" in raw:
            behavior, _ = ask_perm(f"perm_eny_{turn}", "Edit scratch/a.txt", "Edit file", turn, "Edit", {"file_path": "scratch/a.txt", "old_string": "a", "new_string": "b"})
            finish(turn, f"FAKE_REPLY pid={PID} mode=edit_needs_you behavior={behavior}")
        elif "TURBO_EDIT_AND_BASH" in raw:
            be, _ = ask_perm(f"perm_te_{turn}", "Edit scratch/a.txt", "Edit file in turbo", turn, "Edit", {"file_path": "scratch/a.txt", "old_string": "a", "new_string": "b"})
            bb, _ = ask_perm(f"perm_tb_{turn}", ${JSON.stringify(CMD_TW_2)}, "Run shell in turbo", turn)
            finish(turn, f"FAKE_REPLY pid={PID} mode=turbo_both edit={be} bash={bb}")
        elif "EDIT_AFTER_TURBO" in raw:
            behavior, _ = ask_perm(f"perm_eat_{turn}", "Edit scratch/a.txt", "Edit file after turbo", turn, "Edit", {"file_path": "scratch/a.txt", "old_string": "a", "new_string": "b"})
            finish(turn, f"FAKE_REPLY pid={PID} mode=edit_after_turbo behavior={behavior}")
        else:
            behavior, detail = ask_perm(f"perm_{turn}", ${JSON.stringify(CMD_TEXT)}, ${JSON.stringify(CMD_DESC)}, turn)
            finish(turn, f"FAKE_REPLY pid={PID} turn={turn} behavior={behavior} detail={detail}")
`;

const isPidAlive = (pid: number): boolean => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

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
  it('handles live fast path, paused fresh-connection resume, cross-restart durability, widened Read auto-allow, and calm v2 Allow & save + Settings Revoke', { timeout: 240_000 }, async () => {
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
      'default_interaction_timeout_ms = 8000',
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

    const startImp = (port: string): string => {
      startedImp = true;
      const up = spawnSync(IMP_BIN, [
        'up', '--detach', '--json', '--port', port,
        '--localhost-only', '--no-tailscale', '--no-setup', '--non-interactive',
        '--config', cfgPath, '--data-dir', dataDir,
      ], { env: impEnv, encoding: 'utf8', timeout: 60_000 });
      assert.equal(up.status, 0, `imp up failed (rc=${up.status}): stdout=${up.stdout} stderr=${up.stderr}`);
      const readyLine = up.stdout.trim().split('\n').reverse().find((l) => l.includes('"ui_url"'));
      assert.ok(readyLine, `missing triad_ready JSON in: ${up.stdout}`);
      const ready = JSON.parse(readyLine) as { ui_url: string; lead?: { state?: string } };
      assert.equal(ready.lead?.state, 'ready', `expected lead ready, got ${readyLine}`);
      return ready.ui_url;
    };

    try {
      const uiUrl = startImp('0');
      const uiPort = new URL(uiUrl).port;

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
          for (let attempt = 0; attempt < 5; attempt++) {
            const pt = await waitFor(`clickable element: ${sel}`, 5_000, () => ev<{ x: number; y: number } | null>(`
              return (async () => {
                const el = document.querySelector(${JSON.stringify(sel)});
                if (!el) return null;
                el.scrollIntoView({ block: 'nearest' });
                const r1 = el.getBoundingClientRect();
                if (!(r1.width > 0 && r1.height > 0)) return null;
                await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                if (!el.isConnected) return null;
                const r2 = el.getBoundingClientRect();
                if (!(r2.width > 0 && r2.height > 0)) return null;
                if (Math.abs(r2.left - r1.left) > 1 || Math.abs(r2.top - r1.top) > 1) return null;
                const x = r2.left + r2.width / 2;
                const y = r2.top + r2.height / 2;
                const top = document.elementFromPoint(x, y);
                if (!top || !el.contains(top)) return null;
                // <imp-button> uses attachPress, which suppresses imp-action on a mid-press scroll
                // even when a small shift keeps the pointer inside the button and native click fires.
                const evt = el.tagName === 'IMP-BUTTON' ? 'imp-action' : 'click';
                const st = {
                  el, evt, hit: false, scrolled: false, left: r2.left, top: r2.top,
                  fn: () => { st.hit = true; },
                  sfn: (v) => { if (v.target === document || v.target === window || (v.target instanceof Node && v.target.contains(el))) st.scrolled = true; },
                };
                el.addEventListener(evt, st.fn, { capture: true, once: true });
                window.addEventListener('scroll', st.sfn, { capture: true, passive: true });
                window.__cdpClickGuard = st;
                return { x, y };
              })();
            `));
            for (let i = 0; i < times; i++) {
              await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 }, sessionId);
              await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 }, sessionId);
            }
            const res = await ev<{ hit: boolean; moved: boolean }>(`
              const st = window.__cdpClickGuard;
              delete window.__cdpClickGuard;
              if (!st) return { hit: true, moved: false };
              st.el.removeEventListener(st.evt, st.fn, { capture: true });
              window.removeEventListener('scroll', st.sfn, { capture: true });
              if (st.hit) return { hit: true, moved: false };
              if (!st.el.isConnected) return { hit: false, moved: true };
              const r = st.el.getBoundingClientRect();
              const moved = st.scrolled || !(r.width > 0 && r.height > 0) || Math.abs(r.left - st.left) > 1 || Math.abs(r.top - st.top) > 1;
              return { hit: false, moved };
            `);
            if (res.hit) return;
            if (!res.moved) throw new Error(`click missed stationary element: ${sel}`);
          }
          throw new Error(`click target kept shifting: ${sel}`);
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
        const cmdEl = bar.querySelector('[data-part="approval-bar-command"]');
        return {
          title: bar.querySelector('[data-part="approval-bar-title"]')?.textContent?.trim() || '',
          timer: bar.querySelector('[data-part="approval-bar-timer"]')?.textContent?.trim() || '',
          cmd: cmdEl?.textContent?.trim() || '',
          cmdTruncated: Boolean(cmdEl && cmdEl.scrollWidth > cmdEl.clientWidth),
          allowHidden: Boolean(bar.querySelector('[data-action="bar-allow-once"]')?.hidden),
          denyHidden: Boolean(bar.querySelector('[data-action="bar-deny"]')?.hidden),
          reviewHidden: Boolean(bar.querySelector('[data-action="review-approval"]')?.hidden),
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
      assert.equal(mobFeed['timer'], 'live');
      assert.equal(mobFeed['cmd'], CMD_TEXT);
      assert.equal(mobFeed['cmdTruncated'], true, 'expected long command to clip on 390px mobile feed bar');
      assert.equal(mobFeed['allowHidden'], true, 'clipped mobile feed bar must hide 1-tap Allow once');
      assert.equal(mobFeed['denyHidden'], false);
      assert.equal(mobFeed['reviewHidden'], false);
      assert.equal(mobFeed['status'], '@lead waiting for approval…');
      assert.equal(mobFeed['overlapsOmni'], false, `mobile feed bar overlaps omnibox: ${JSON.stringify(mobFeed)}`);
      assert.equal(mobFeed['overflowX'], 0);
      assert.deepEqual(mobFeed['small'], [], 'mobile feed bar buttons must be >= 44x44');
      assert.equal(mobFeed['brief'], 'Brief · 1 to decide');
      assert.equal(dskFeed['title'], '@lead needs permission to run shell');
      assert.equal(dskFeed['timer'], 'live');
      assert.equal(dskFeed['allowHidden'], dskFeed['cmdTruncated']);
      assert.equal(dskFeed['brief'], 'Brief · 1 to decide');
      assert.equal(dskFeed['overlapsOmni'], false, `desktop feed bar overlaps omnibox: ${JSON.stringify(dskFeed)}`);
      assert.equal(dskFeed['overflowX'], 0);
      await mob.shot('01_mobile_feed_pending.png');
      await dsk.shot('01_desktop_feed_pending.png');

      // Click Review on both tabs -> verify inline Decision Card, auto-hidden duplicate sticky bar while visible,
      // and sticky bar reveal on scroll-away (plus hidden duplicate feed bar on desktop).
      await mob.click('.swarm-feed-approvals [data-action="review-approval"]');
      await dsk.click('.swarm-feed-approvals [data-action="review-approval"]');
      const readThreadPending = `
        const card = document.querySelector('.swarm-thread [data-part="thread-permission-card"]');
        const bar = document.querySelector('.swarm-thread-prompts [data-part="approval-bar"]');
        if (!card || !bar) return null;
        const ob = document.querySelector('#workbench-omnibox [data-part="bar"]') || document.querySelector('imp-omnibox');
        const barVis = !bar.hidden && !bar.closest('[hidden]');
        const br = bar.getBoundingClientRect(), or = ob ? ob.getBoundingClientRect() : null;
        const feedWrap = document.querySelector('.swarm-feed-approvals');
        const small = [
          ...card.querySelectorAll('imp-button:not([hidden]), .stp-sc-tog:not([hidden])'),
          ...(barVis ? bar.querySelectorAll('imp-button:not([hidden])') : []),
        ].map((b) => {
          const r = b.getBoundingClientRect();
          return { a: b.dataset.action, w: Math.round(r.width), h: Math.round(r.height) };
        }).filter((x) => x.w < 44 || x.h < 44);
        const allowBtn = card.querySelector('[data-action="allow-once"]');
        const scopeTog = card.querySelector('[data-action="toggle-scope"]');
        const denyBtn = card.querySelector('[data-action="deny"]');
        const timerEl = card.querySelector('[data-timer-mode]');
        return {
          title: card.querySelector('[data-part="thread-permission-title"]')?.textContent?.trim() || '',
          cmd: card.querySelector('[data-part="thread-permission-command"]')?.textContent?.trim() || '',
          meta: card.querySelector('.stp-m')?.textContent?.trim() || '',
          timer: timerEl?.textContent?.trim() || '',
          timerMode: timerEl?.getAttribute('data-timer-mode') || '',
          barTimer: bar.querySelector('[data-part="approval-bar-timer"]')?.textContent?.trim() || '',
          barHidden: !barVis,
          allowText: allowBtn?.textContent?.trim() || '',
          allowEnabled: Boolean(allowBtn && !allowBtn.disabled && !allowBtn.hidden),
          scopeToggleText: scopeTog?.textContent?.trim() || '',
          scopeToggleEnabled: Boolean(scopeTog && !scopeTog.disabled && !scopeTog.hidden),
          denyEnabled: Boolean(denyBtn && !denyBtn.disabled && !denyBtn.hidden),
          pendingCount: document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length,
          inLog: Boolean(card.closest('.imp-feed-log')),
          barTitle: bar.querySelector('[data-part="approval-bar-title"]')?.textContent?.trim() || '',
          barOverlapsOmni: Boolean(barVis && or && br.bottom > or.top + 1),
          feedBarHidden: !feedWrap || Boolean(feedWrap.hidden),
          overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          small,
          actText: document.querySelector('.swarm-thread-activity .swarm-activity-label')?.textContent?.trim() || '',
        };
      `;
      const scrollCardAway = async (tab: typeof mob, label: string) => {
        await tab.ev<void>(`
          const log = document.querySelector('.swarm-thread .imp-feed-log');
          const sc = document.querySelector('.swarm-thread .imp-feed-scroll');
          let sp = document.getElementById('__ia_scroll_spacer');
          if (!sp) { sp = document.createElement('div'); sp.id = '__ia_scroll_spacer'; sp.style.blockSize = '1400px'; log.prepend(sp); }
          return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => { sc.scrollTop = 0; r(); })));
        `);
        return waitFor(`${label} sticky bar revealed on scroll-away`, 5_000, async () => {
          const r = await tab.ev<Record<string, unknown> | null>(readThreadPending);
          return r && r['barHidden'] === false ? r : null;
        });
      };
      const restoreCardInView = async (tab: typeof mob) => {
        await tab.ev<void>(`
          document.getElementById('__ia_scroll_spacer')?.remove();
          document.querySelector('.swarm-thread [data-part="thread-permission-card"]')?.scrollIntoView({ block: 'nearest' });
        `);
      };
      const mobTh = await waitFor('mobile thread inline card (sticky bar auto-hidden)', 10_000, async () => {
        const r = await mob.ev<Record<string, unknown> | null>(readThreadPending);
        return r && r['barHidden'] === true && r['scopeToggleEnabled'] === true ? r : null;
      });
      const dskTh = await waitFor('desktop thread inline card (sticky bar auto-hidden)', 10_000, async () => {
        const r = await dsk.ev<Record<string, unknown> | null>(readThreadPending);
        return r && r['feedBarHidden'] && r['barHidden'] === true && r['scopeToggleEnabled'] === true ? r : null;
      });
      assert.equal(mobTh['title'], 'lead · shell');
      assert.equal(mobTh['cmd'], CMD_TEXT);
      assert.equal(mobTh['meta'], CMD_DESC);
      assert.equal(mobTh['allowText'], 'Allow');
      assert.equal(mobTh['scopeToggleText'], 'once ▾');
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
      // Verify sticky bar reappears on scroll-away with >= 44x44 mobile buttons and zero omnibox overlap, then re-hides.
      const mobBarShown = await scrollCardAway(mob, 'mobile');
      assert.equal(mobBarShown['barOverlapsOmni'], false);
      assert.deepEqual(mobBarShown['small'], [], 'mobile revealed sticky bar buttons must be >= 44x44');
      await restoreCardInView(mob);
      await waitFor('mobile sticky bar re-hidden', 5_000, async () => (await mob.ev<Record<string, unknown> | null>(readThreadPending))?.['barHidden'] === true);

      // 2. Live fast path: double-click Allow once on mobile -> resolves on SAME pid1, 0 spurious re-wake.
      const userTurns = () => readFakeLog().filter((e) => e['event'] === 'user_turn');
      const pid1 = Number(userTurns()[0]?.['pid']);
      assert.ok(pid1 > 0, 'expected fake-claude pid1');
      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="allow-once"]', 2);
      await waitFor('fake claude turn 1 live allow on pid1', 10_000, async () =>
        readFakeLog().some((e) => e['event'] === 'decision' && e['pid'] === pid1 && e['turn'] === 1 && e['behavior'] === 'allow'));
      const waitResolved = (tab: typeof mob, state: string, replyNeedle: string) =>
        waitFor(`resolved ${state} + ${replyNeedle}`, 25_000, () => tab.ev<boolean>(`
          const pending = document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length;
          const bar = document.querySelector('.swarm-thread-prompts [data-part="approval-bar"]');
          const res = document.querySelector('.swarm-thread [data-part="thread-permission-resolved"][data-state="${state}"]');
          const hasReply = (document.querySelector('.swarm-thread')?.textContent || '').includes(${JSON.stringify(replyNeedle)});
          return pending === 0 && (!bar || bar.hidden) && Boolean(res) && hasReply;
        `));
      const waitPaused = (tab: typeof mob, label: string) =>
        waitFor(label, 20_000, async () => {
          const r = await tab.ev<Record<string, unknown> | null>(readThreadPending);
          return r && r['timer'] === 'paused' && r['timerMode'] === 'paused' && r['scopeToggleEnabled'] === true ? r : null;
        });
      const assertNoTimeoutReply = async (tab: typeof mob) => {
        const txt = await tab.ev<string>(`return document.querySelector('.swarm-thread')?.textContent || '';`);
        assert.equal(/timed out|could not respond/i.test(txt), false, `unexpected timeout/error reply in thread: ${txt}`);
      };
      await Promise.all([
        waitResolved(mob, 'allowed', `FAKE_REPLY pid=${pid1} turn=1 behavior=allow`),
        waitResolved(dsk, 'allowed', `FAKE_REPLY pid=${pid1} turn=1 behavior=allow`),
      ]);
      await sleep(1_500);
      assert.equal(userTurns().length, 1, `expected 0 spurious re-wake after live Allow, got ${userTurns().length} turns`);

      // 3. Paused -> fresh-connection resume (Allow once) + one-shot security invariant (A allowed, B prompts!).
      await mob.sendMsg('PAUSE_ALLOW_ONESHOT');
      const [mobPaused, dskPaused] = await Promise.all([
        waitPaused(mob, 'mobile paused card (allow)'),
        waitPaused(dsk, 'desktop paused card (allow)'),
      ]);
      assert.equal(mobPaused['allowEnabled'], true);
      assert.equal(mobPaused['scopeToggleEnabled'], true);
      assert.equal(mobPaused['denyEnabled'], true);
      assert.equal(mobPaused['barTimer'], 'paused');
      assert.equal(mobPaused['barOverlapsOmni'], false);
      assert.equal(mobPaused['overflowX'], 0);
      assert.equal(dskPaused['allowEnabled'], true);
      assert.equal(dskPaused['denyEnabled'], true);
      await waitFor('pid1 released after suspend', 15_000, async () => !isPidAlive(pid1));
      assert.equal(
        readFakeLog().some((e) => e['event'] === 'decision' && e['pid'] === pid1 && e['turn'] === 2),
        false,
        'must not send timeout denial to pid1 on suspend',
      );
      await assertNoTimeoutReply(mob);
      await mob.shot('03_mobile_thread_paused.png');
      await dsk.shot('03_desktop_thread_paused.png');

      // Record transient Resuming… state synchronously via MutationObserver when clicking Allow once.
      await mob.ev<void>(`
        window.__sawResuming = false;
        const root = document.querySelector('.swarm-thread');
        if (root) {
          const obs = new MutationObserver(() => {
            if ((root.textContent || '').includes('Resuming…')) window.__sawResuming = true;
          });
          obs.observe(root, { subtree: true, childList: true, characterData: true });
          window.__resumingObs = obs;
        }
      `);
      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="allow-once"]', 2);
      const resAllowTurn = await waitFor('fresh-connection resume turn (allow)', 20_000, async () =>
        userTurns().find((e) => e['is_resume'] === true && Number(e['pid']) !== pid1));
      const pid2 = Number(resAllowTurn['pid']);
      assert.equal(resAllowTurn['resumed_proc'], true, 'expected fresh subprocess launched with --resume');
      const sawResuming = await mob.ev<boolean>(`window.__resumingObs?.disconnect(); return Boolean(window.__sawResuming);`);
      assert.equal(sawResuming, true, 'expected Resuming… indicator after tapping paused Allow once');
      // Command A is auto-granted without re-prompting; different command B MUST prompt!
      await waitFor('command A auto-granted on pid2', 15_000, async () =>
        readFakeLog().some((e) => e['event'] === 'decision' && e['pid'] === pid2 && e['cmd'] === CMD_TEXT && e['behavior'] === 'allow'));
      const cmdBCard = await waitFor('command B blocked & prompted on desktop', 15_000, async () => {
        const r = await dsk.ev<Record<string, unknown> | null>(readThreadPending);
        return r && r['cmd'] === CMD_B ? r : null;
      });
      assert.equal(cmdBCard['pendingCount'], 1);
      const dskBarShown = await scrollCardAway(dsk, 'desktop cmdB');
      assert.equal(dskBarShown['barOverlapsOmni'], false);
      await dsk.click('.swarm-thread-prompts [data-action="bar-deny"]');
      await restoreCardInView(dsk);
      await Promise.all([
        waitResolved(mob, 'denied', `FAKE_REPLY pid=${pid2} mode=resumed_allow a=allow b=deny`),
        waitResolved(dsk, 'denied', `FAKE_REPLY pid=${pid2} mode=resumed_allow a=allow b=deny`),
      ]);
      await mob.shot('04_mobile_thread_resumed.png');
      await dsk.shot('04_desktop_thread_resumed.png');

      // 4. Paused -> fresh-connection resume (Deny).
      await dsk.sendMsg('PAUSE_DENY');
      await Promise.all([
        waitPaused(mob, 'mobile paused card (deny)'),
        waitPaused(dsk, 'desktop paused card (deny)'),
      ]);
      await waitFor('pid2 released after suspend', 15_000, async () => !isPidAlive(pid2));
      await assertNoTimeoutReply(dsk);
      await dsk.click('.swarm-thread [data-part="thread-permission-card"] [data-action="deny"]');
      const resDenyTurn = await waitFor('fresh-connection resume turn (deny)', 20_000, async () =>
        userTurns().find((e) => e['is_resume'] === true && Number(e['pid']) !== pid1 && Number(e['pid']) !== pid2));
      const pid3 = Number(resDenyTurn['pid']);
      assert.equal(resDenyTurn['resumed_proc'], true);
      await Promise.all([
        waitResolved(mob, 'denied', `FAKE_REPLY pid=${pid3} mode=resumed_deny`),
        waitResolved(dsk, 'denied', `FAKE_REPLY pid=${pid3} mode=resumed_deny`),
      ]);

      // 5. Cross-restart durability: pause, restart `imp down` + `imp up`, reload browser, click Allow once.
      await mob.sendMsg('PAUSE_RESTART');
      await waitPaused(mob, 'mobile paused card (restart)');
      await waitFor('pid3 released after suspend', 15_000, async () => !isPidAlive(pid3));
      const turnsBeforeRestart = userTurns().length;
      const down = spawnSync(IMP_BIN, ['down', '--data-dir', dataDir], { env: impEnv, encoding: 'utf8', timeout: 20_000 });
      assert.equal(down.status, 0, `imp down failed: ${down.stdout} ${down.stderr}`);
      startedImp = false;
      const restartedUrl = startImp(uiPort);
      assert.equal(new URL(restartedUrl).port, uiPort);
      await cdp('Page.reload', {}, mob.sessionId);
      const afterRestart = await waitPaused(mob, 'mobile paused card persisted after restart + reload');
      assert.equal(afterRestart['cmd'], CMD_TEXT);
      assert.equal(afterRestart['allowEnabled'], true);
      assert.equal(afterRestart['scopeToggleEnabled'], true);
      assert.equal(afterRestart['denyEnabled'], true);
      assert.equal(afterRestart['pendingCount'], 1);
      assert.equal(userTurns().length, turnsBeforeRestart, 'restart must not replay suspended origin wake');
      await mob.shot('05_mobile_paused_after_restart.png');

      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="allow-once"]');
      const seenPids = new Set([pid1, pid2, pid3]);
      const resRestartTurn = await waitFor('fresh-connection resume turn after restart', 20_000, async () =>
        userTurns().find((e) => e['is_resume'] === true && !seenPids.has(Number(e['pid']))));
      const pid4 = Number(resRestartTurn['pid']);
      assert.equal(resRestartTurn['resumed_proc'], true);
      await waitResolved(mob, 'allowed', `FAKE_REPLY pid=${pid4} mode=resumed_restart a=allow`);
      const statesFinal = await mob.ev<string[]>(`
        return [...document.querySelectorAll('.swarm-thread [data-part="thread-permission-resolved"]')].map((e) => e.dataset.state || '');
      `);
      assert.deepEqual(statesFinal, ['allowed', 'allowed', 'denied', 'denied', 'allowed']);
      await assertNoTimeoutReply(mob);
      await mob.shot('06_mobile_resumed_after_restart.png');

      // 6. Widened Read classifier: harmless `find ~ ... 2>/dev/null | head -n 20` auto-allows with ZERO prompt.
      await mob.sendMsg('READ_ONLY_FIND');
      await waitFor('read-only find auto-allowed', 20_000, async () =>
        readFakeLog().some((e) => e['event'] === 'decision' && e['cmd'] === CMD_FIND_RO && e['behavior'] === 'allow'));
      await waitResolved(mob, 'allowed', 'mode=ro_find behavior=allow');
      const countResolved = (tab: typeof mob) => tab.ev<number>(
        `return document.querySelectorAll('.swarm-thread [data-part="thread-permission-resolved"]').length;`,
      );
      assert.equal(await countResolved(mob), 5, 'read-only find must create zero inbox permission prompt');

      // 7. Calm v2 `once ▾` -> `two-way · #<ch> · always` -> `Allow & save` -> auto-allows next TwoWay ->
      //    Settings -> Permissions shows rule -> `Revoke` removes it -> next TwoWay prompts again!
      const threadUrl = await mob.ev<string>('return location.href;');
      await cdp('Page.reload', {}, dsk.sessionId);
      await waitFor('desktop thread reloaded', 15_000, () => dsk.ev<boolean>(
        `return (document.querySelector('.swarm-thread')?.textContent || '').includes('mode=ro_find behavior=allow');`,
      ));
      await mob.sendMsg('RULE_SAVE_1');
      await Promise.all([
        waitFor('mobile rule-save card', 15_000, async () => {
          const r = await mob.ev<Record<string, unknown> | null>(readThreadPending);
          return r && r['scopeToggleEnabled'] === true ? r : null;
        }),
        waitFor('desktop rule-save card', 15_000, async () => {
          const r = await dsk.ev<Record<string, unknown> | null>(readThreadPending);
          return r && r['scopeToggleEnabled'] === true ? r : null;
        }),
      ]);
      const expandAndPick = async (tab: typeof mob) => {
        await tab.click('.swarm-thread [data-part="thread-permission-card"] [data-action="toggle-scope"]');
        await tab.click('.swarm-thread [data-part="thread-permission-card"] [data-scope-axis="what"][data-value="two_way"]');
        await tab.click('.swarm-thread [data-part="thread-permission-card"] [data-scope-axis="where"][data-value="channel"]');
        await tab.click('.swarm-thread [data-part="thread-permission-card"] [data-scope-axis="when"][data-value="always"]');
        // Wait for the base `:active` press-scale transition (`--imp-duration-fast`) to settle before measuring rects.
        await sleep(250);
        return tab.ev<Record<string, unknown>>(`
          const card = document.querySelector('.swarm-thread [data-part="thread-permission-card"]');
          const panel = card.querySelector('[data-part="permission-scope-panel"]');
          card.scrollIntoView({ block: 'nearest' });
          const small = [...card.querySelectorAll('imp-button:not([hidden]), .stp-sc-tog:not([hidden]), .stp-sc-opt')].map((b) => {
            const r = b.getBoundingClientRect();
            return { a: b.dataset.action || b.dataset.value, w: Math.round(r.width), h: Math.round(r.height) };
          }).filter((x) => x.w < 44 || x.h < 44);
          return {
            rows: [...panel.querySelectorAll('.stp-sc-lbl')].map((e) => e.textContent.trim()),
            tog: card.querySelector('[data-action="toggle-scope"]').textContent.trim(),
            chLabel: card.querySelector('[data-scope-axis="where"][data-value="channel"]').textContent.trim(),
            allowText: card.querySelector('[data-action="allow-once"]').textContent.trim(),
            overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            small,
          };
        `);
      };
      const mobExp = await expandAndPick(mob);
      const dskExp = await expandAndPick(dsk);
      const chLabel = String(mobExp['chLabel']);
      assert.match(chLabel, /^#[a-z0-9_-]+$/);
      assert.deepEqual(mobExp['rows'], ['What', 'Where', 'When']);
      assert.equal(mobExp['tog'], `two-way · ${chLabel} · always ▴`);
      assert.equal(mobExp['allowText'], 'Allow & save');
      assert.equal(mobExp['overflowX'], 0);
      assert.deepEqual(mobExp['small'], [], 'mobile expanded scope buttons must be >= 44x44');
      assert.equal(dskExp['tog'], `two-way · ${chLabel} · always ▴`);
      assert.equal(dskExp['allowText'], 'Allow & save');
      assert.equal(dskExp['overflowX'], 0);
      await mob.shot('07_mobile_scope_expanded.png');
      await dsk.shot('07_desktop_scope_expanded.png');

      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="allow-once"]');
      await waitResolved(mob, 'allowed', 'mode=rule_save_1 behavior=allow');
      assert.equal(await countResolved(mob), 6);

      // Next matching TwoWay command in the same channel auto-allows without prompting!
      await mob.sendMsg('RULE_AUTO_2');
      await waitFor('rule auto-allowed mkdir', 20_000, async () =>
        readFakeLog().some((e) => e['event'] === 'decision' && e['cmd'] === CMD_TW_2 && e['behavior'] === 'allow'));
      await waitResolved(mob, 'allowed', 'mode=rule_auto_2 behavior=allow');
      assert.equal(await countResolved(mob), 6, 'saved rule must auto-allow with zero new prompt');

      // Open Settings -> Permissions on mobile & desktop, inspect saved rule + autonomy selector, then Revoke.
      const settingsUrl = `${new URL(uiUrl).origin}/?view=settings`;
      const openSettingsPerms = async (tab: typeof mob, label: string) => {
        await cdp('Page.navigate', { url: settingsUrl }, tab.sessionId);
        await waitFor(`${label} cat:permissions disclosure`, 15_000, () => tab.ev<boolean>(`
          const b = document.querySelector('[data-disc-key="cat:permissions"]');
          if (!b) return false;
          const r = b.getBoundingClientRect();
          return r.width > 0 && r.height > 0;
        `));
        await tab.click('[data-disc-key="cat:permissions"]');
        return waitFor(`${label} saved permission rule row`, 15_000, () => tab.ev<Record<string, unknown> | null>(`
          const sec = document.querySelector('[data-part="permissions"]');
          const rows = [...(sec?.querySelectorAll('[data-part="permission-rule-row"]') || [])];
          if (!rows.length) return null;
          sec.scrollIntoView({ block: 'center' });
          const sel = sec.querySelector('[data-part="permissions-default-select"]');
          const rev = rows[0].querySelector('[data-action="revoke-permission-rule"]');
          const rr = rev.getBoundingClientRect();
          return {
            summaries: rows.map((r) => r.querySelector('[data-part="permission-rule-summary"]')?.textContent?.trim() || ''),
            options: (sel?.options || []).map((o) => o.label),
            value: sel?.value || '',
            revW: Math.round(rr.width),
            revH: Math.round(rr.height),
            overflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
          };
        `));
      };
      const mobPerms = await openSettingsPerms(mob, 'mobile');
      const dskPerms = await openSettingsPerms(dsk, 'desktop');
      assert.deepEqual(mobPerms['summaries'], [`two-way · ${chLabel} · always`]);
      assert.deepEqual(mobPerms['options'], ['Always ask', 'Read-only', 'In workspace', 'Turbo (all)']);
      assert.equal(mobPerms['value'], 'auto_allow_read_only');
      assert.ok(Number(mobPerms['revW']) >= 44 && Number(mobPerms['revH']) >= 44, `mobile Revoke < 44px: ${JSON.stringify(mobPerms)}`);
      assert.equal(mobPerms['overflowX'], 0);
      assert.deepEqual(dskPerms['summaries'], [`two-way · ${chLabel} · always`]);
      assert.equal(dskPerms['overflowX'], 0);
      await mob.shot('08_mobile_settings_permissions.png');
      await dsk.shot('08_desktop_settings_permissions.png');

      await mob.click('[data-part="permissions"] [data-action="revoke-permission-rule"]');
      await waitFor('permission rule revoked empty state', 10_000, () => mob.ev<boolean>(`
        const sec = document.querySelector('[data-part="permissions"]');
        const rows = sec?.querySelectorAll('[data-part="permission-rule-row"]').length ?? -1;
        const empty = sec?.querySelector('[data-part="permissions-empty"]');
        return rows === 0 && Boolean(empty && !empty.hidden && empty.textContent.includes('No saved permission rules'));
      `));

      // Return to thread: same TwoWay command MUST prompt again after Revoke!
      await cdp('Page.navigate', { url: threadUrl }, mob.sessionId);
      await waitFor('mobile thread restored', 15_000, () => mob.ev<boolean>(
        `return (document.querySelector('.swarm-thread')?.textContent || '').includes('mode=rule_auto_2 behavior=allow');`,
      ));
      await mob.sendMsg('RULE_AFTER_REVOKE');
      const postRevoke = await waitFor('prompt restored after revoke', 15_000, async () => {
        const r = await mob.ev<Record<string, unknown> | null>(readThreadPending);
        return r && r['cmd'] === CMD_TW_2 && r['scopeToggleEnabled'] === true ? r : null;
      });
      assert.equal(postRevoke['allowText'], 'Allow');
      assert.equal(postRevoke['scopeToggleText'], 'once ▾');
      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="deny"]');
      await waitFor('post-revoke deny resolved', 20_000, () => mob.ev<boolean>(`
        const pending = document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length;
        const txt = document.querySelector('.swarm-thread')?.textContent || '';
        return pending === 0 && (txt.includes('mode=rule_after_revoke behavior=deny') || document.querySelectorAll('.swarm-thread [data-part="thread-permission-resolved"]').length === 7);
      `));

      // ── Step 8: Pending Edit permission flips `Needs you` (incl. cold reload on feed) & clears on deny ──
      await mob.sendMsg('EDIT_NEEDS_YOU');
      await waitFor('Edit permission pending on mobile thread', 15_000, () => mob.ev<boolean>(
        `return document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length === 1;`,
      ));
      const feedUrl = `${new URL(uiUrl).origin}/?view=chat`;
      await cdp('Page.navigate', { url: feedUrl }, dsk.sessionId);
      const dskNeedsYou = await waitFor('desktop cold-reloaded feed flips Needs you + bar + Brief badge', 20_000, () => dsk.ev<Record<string, unknown> | null>(`
        const pills = [...document.querySelectorAll('.swarm-wait-pill .swarm-wait-label')].map((e) => e.textContent?.trim() || '');
        const bar = document.querySelector('[data-part="approval-bar"]');
        const barVis = Boolean(bar && !bar.hidden && bar.getBoundingClientRect().height > 0);
        const brief = document.querySelector('[data-slot-id="brief"]')?.getAttribute('aria-label')
          || document.querySelector('[aria-label*="to decide"]')?.getAttribute('aria-label') || '';
        if (!pills.includes('Needs you') || !barVis || !brief.includes('to decide')) return null;
        return { pills, barVis, brief };
      `));
      assert.ok((dskNeedsYou['pills'] as string[]).includes('Needs you'));
      await dsk.shot('09_desktop_feed_needs_you.png');

      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="deny"]');
      await waitFor('Edit deny clears Needs you + bar + Brief badge on desktop feed', 20_000, () => dsk.ev<boolean>(`
        const pills = [...document.querySelectorAll('.swarm-wait-pill .swarm-wait-label')].map((e) => e.textContent?.trim() || '');
        const bar = document.querySelector('[data-part="approval-bar"]');
        const barVis = Boolean(bar && !bar.hidden && bar.getBoundingClientRect().height > 0);
        const brief = document.querySelector('[data-slot-id="brief"]')?.getAttribute('aria-label')
          || document.querySelector('[aria-label*="to decide"]')?.getAttribute('aria-label') || '';
        return !pills.includes('Needs you') && !barVis && !brief.includes('to decide');
      `));
      await waitFor('Edit deny resolved on mobile thread', 20_000, () => mob.ev<boolean>(
        `return document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length === 0
          && ((document.querySelector('.swarm-thread')?.textContent || '').includes('mode=edit_needs_you behavior=deny')
            || document.querySelectorAll('.swarm-thread [data-part="thread-permission-resolved"]').length === 8);`,
      ));

      // ── Step 9: Live Turbo (all) toggle auto-allows Edit + mutating Bash with zero restart ──
      const setAutonomy = async (value: string, label: string) => {
        await cdp('Page.navigate', { url: settingsUrl }, dsk.sessionId);
        await waitFor(`${label} cat:permissions`, 15_000, () => dsk.ev<boolean>(`
          const b = document.querySelector('[data-disc-key="cat:permissions"]');
          return Boolean(b && b.getBoundingClientRect().height > 0);
        `));
        await dsk.click('[data-disc-key="cat:permissions"]');
        await waitFor(`${label} autonomy select ready`, 15_000, () => dsk.ev<boolean>(`
          const sel = document.querySelector('[data-part="permissions-default-select"]');
          return Boolean(sel && !sel.disabled);
        `));
        await dsk.ev<void>(`
          const sel = document.querySelector('[data-part="permissions-default-select"]');
          sel.scrollIntoView({ block: 'center' });
          sel.value = ${JSON.stringify(value)};
          sel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { value: ${JSON.stringify(value)} } }));
        `);
        await waitFor(`${label} autonomy saved`, 15_000, () => dsk.ev<boolean>(`
          const sel = document.querySelector('[data-part="permissions-default-select"]');
          const err = document.querySelector('[data-part="permissions-error"]');
          return Boolean(sel && !sel.disabled && sel.value === ${JSON.stringify(value)} && (!err || err.hidden));
        `));
      };
      await setAutonomy('auto_allow_all', 'enable turbo');
      await dsk.shot('10_desktop_settings_turbo.png');
      // Reload Settings to prove policy:tool_access.rules persisted in Store.
      await cdp('Page.navigate', { url: settingsUrl }, dsk.sessionId);
      await waitFor('turbo reload cat:permissions', 15_000, () => dsk.ev<boolean>(`
        const b = document.querySelector('[data-disc-key="cat:permissions"]');
        return Boolean(b && b.getBoundingClientRect().height > 0);
      `));
      await dsk.click('[data-disc-key="cat:permissions"]');
      await waitFor('turbo persisted across reload', 15_000, () => dsk.ev<boolean>(`
        const sel = document.querySelector('[data-part="permissions-default-select"]');
        return Boolean(sel && !sel.disabled && sel.value === 'auto_allow_all');
      `));

      await mob.sendMsg('TURBO_EDIT_AND_BASH');
      await waitFor('Turbo auto-allows Edit + Bash with zero prompt', 20_000, () => mob.ev<boolean>(`
        const pending = document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length;
        const txt = document.querySelector('.swarm-thread')?.textContent || '';
        return pending === 0 && txt.includes('mode=turbo_both edit=allow bash=allow');
      `));

      // Toggle back to Read-only -> Edit immediately prompts again.
      await setAutonomy('auto_allow_read_only', 'disable turbo');
      await mob.sendMsg('EDIT_AFTER_TURBO');
      await waitFor('Edit re-gated after disabling Turbo', 15_000, () => mob.ev<boolean>(
        `return document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length === 1;`,
      ));
      await mob.click('.swarm-thread [data-part="thread-permission-card"] [data-action="deny"]');
      await waitFor('Edit after Turbo denied', 20_000, () => mob.ev<boolean>(
        `return document.querySelectorAll('.swarm-thread [data-part="thread-permission-card"]').length === 0;`,
      ));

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
