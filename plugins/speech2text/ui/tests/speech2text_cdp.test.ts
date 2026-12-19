// Fail-closed CDP regression test for configurable Speech-to-Text Omnibox dictation (task-6244).
// Verifies live DOM mount, Permissions-Policy, multi-slot interim -> final streaming, non-clobbering
// mid-stream user edits/backspaces/cursor moves, Escape cancellation after focus scope without
// wiping text, Send-mid-stream commit + anti-ghosting, error toast surfacing, live PATCH /api/settings
// hot-disable/re-enable, and mobile 443x862 dark-mode >=44px touch target sizing.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdpSession(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(method, fn) {
      let set = listeners.get(method);
      if (!set) {
        set = new Set();
        listeners.set(method, set);
      }
      set.add(fn);
      return () => set.delete(fn);
    },
    close() {
      ws.close();
    },
  };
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
  ];
  for (const c of candidates) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const IMP_BIN = findImpBin();

async function pickFreePort(): Promise<number> {
  return await new Promise<number>((res, rej) => {
    const srv = createServer();
    srv.once('error', rej);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close((err) => (err ? rej(err) : res(port)));
    });
  });
}

async function waitForHttpReady(url: string, proc: ChildProcess, getLog: () => string): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) throw new Error(`imp ui exited early (${proc.exitCode}): ${getLog()}`);
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(1500) });
      if (r.status === 200) return;
    } catch {
      // still starting
    }
    await new Promise<void>((r) => setTimeout(r, 60));
  }
  throw new Error(`Timed out waiting for ${url}: ${getLog()}`);
}

interface LiveHarness {
  readonly baseUrl: string;
  readonly tmpDir: string;
  readonly cdp: CdpSession;
  readonly pageErrors: string[];
  readonly evalJs: <T>(expr: string) => Promise<T>;
  readonly waitMicReady: () => Promise<void>;
  readonly stop: () => Promise<void>;
}

const FAKE_SPEECH_INIT_SCRIPT = `(() => {
  const instances = [];
  class FakeSpeechRecognition {
    constructor() {
      this.lang = '';
      this.continuous = false;
      this.interimResults = false;
      this.onresult = null;
      this.onerror = null;
      this.onend = null;
      this.started = false;
      this.stopped = false;
      this.aborted = false;
      instances.push(this);
    }
    start() { this.started = true; }
    stop() { this.stopped = true; }
    abort() { this.aborted = true; }
  }
  window.SpeechRecognition = FakeSpeechRecognition;
  window.webkitSpeechRecognition = FakeSpeechRecognition;
  window.__fakeSpeechInstances = instances;
  window.__emitSpeechResult = (idx, items, resultIndex = 0) => {
    const rec = instances[idx];
    if (!rec || !rec.onresult) return;
    const results = items.map((it) => ({
      isFinal: Boolean(it.isFinal),
      length: 1,
      0: { transcript: String(it.transcript || '') },
    }));
    rec.onresult({ resultIndex, results });
  };
  window.__emitSpeechError = (idx, error) => {
    const rec = instances[idx];
    if (rec && rec.onerror) rec.onerror({ error });
  };
})();`;

async function startHarness(): Promise<LiveHarness> {
  assert.ok(IMP_BIN, 'IMP_BIN must exist');
  assert.ok(CHROME, 'Chrome binary must exist');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-6244-cdp-'));
  const configPath = join(tmpDir, 'config.toml');
  const storePath = join(tmpDir, 'store.db');
  writeFileSync(
    configPath,
    `[plugins.speech2text]\nenabled = true\nprovider = "auto"\nlanguage = "en-US"\n`,
    { encoding: 'utf8', mode: 0o600 },
  );

  const port = await pickFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  let srvLog = '';
  let srv: ChildProcess | null = null;
  let chrome: ChildProcess | null = null;
  let cdp: CdpSession | null = null;

  try {
    srv = spawn(
      IMP_BIN,
      ['ui', '--config', configPath, '--store', storePath, '--bind', '127.0.0.1', '--port', String(port)],
      {
        cwd: REPO_ROOT,
        env: {
          ...process.env,
          HOME: join(tmpDir, 'home'),
          XDG_CONFIG_HOME: join(tmpDir, 'xdg'),
          IMP_STORE_NO_DAEMON: '1',
        },
        stdio: ['ignore', 'pipe', 'pipe'],
      },
    );
    srv.stdout?.on('data', (c) => { srvLog += String(c); });
    srv.stderr?.on('data', (c) => { srvLog += String(c); });
    await waitForHttpReady(`${baseUrl}/`, srv, () => srvLog);

    let chromeErr = '';
    chrome = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--window-size=1440,900',
        `--user-data-dir=${join(tmpDir, 'chrome')}`,
        '--remote-debugging-port=0',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const chromeProc = chrome;
    const wsUrl = await new Promise<string>((res, rej) => {
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${chromeErr}`)), 15_000);
      chromeProc.stderr?.on('data', (c) => {
        chromeErr += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(chromeErr);
        if (m) {
          clearTimeout(t);
          res(m[1]!);
        }
      });
    });
    const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'Chrome must expose a page target');
    cdp = await openCdpSession(page.webSocketDebuggerUrl);

    const pageErrors: string[] = [];
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: FAKE_SPEECH_INIT_SCRIPT });
    cdp.on('Runtime.exceptionThrown', (p) => {
      const det = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(det?.exception?.description ?? det?.text ?? 'runtime exception');
    });

    const evalJs = async <T>(expression: string): Promise<T> => {
      const r = await cdp!.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      if (ex) throw new Error(`evalJs threw: ${ex.exception?.description ?? ex.text ?? 'error'}`);
      return ((r['result'] as { value?: T } | undefined)?.value) as T;
    };

    const waitMicReady = async (): Promise<void> => {
      await evalJs(`(async () => {
        for (let i = 0; i < 120; i++) {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          if (mic && inp) return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error('Timed out waiting for speech2text mic button');
      })()`);
    };

    return {
      baseUrl,
      tmpDir,
      cdp,
      pageErrors,
      evalJs,
      waitMicReady,
      stop: async () => {
        cdp?.close();
        chrome?.kill('SIGKILL');
        srv?.kill('SIGTERM');
        await new Promise<void>((r) => setTimeout(r, 150));
        rmSync(tmpDir, { recursive: true, force: true });
      },
    };
  } catch (err) {
    cdp?.close();
    chrome?.kill('SIGKILL');
    srv?.kill('SIGTERM');
    await new Promise<void>((r) => setTimeout(r, 100));
    rmSync(tmpDir, { recursive: true, force: true });
    throw err;
  }
}

describe('Speech-to-Text Omnibox Dictation (CDP, task-6244)', () => {
  if (!CHROME || !IMP_BIN) {
    if (REQUIRE_CDP) {
      it('fail-closed prerequisite check', () => {
        assert.fail(`IMP_REQUIRE_CDP=1 requires Chrome (${CHROME}) and IMP_BIN (${IMP_BIN})`);
      });
    } else {
      it.skip(`Skipping live CDP test (CHROME=${CHROME ?? 'none'}, IMP_BIN=${IMP_BIN ?? 'none'})`, () => {});
    }
    return;
  }

  let h: LiveHarness;

  before(async () => {
    h = await startHarness();
  });

  after(async () => {
    if (h) await h.stop();
  });

  it('streams non-clobbering dictation, preserves text on Esc after focus scope, stops on Send, toasts errors, and hot-disables via SettingsSnapshot', async () => {
    const rootResp = await fetch(`${h.baseUrl}/`);
    assert.equal(rootResp.status, 200);
    assert.match(rootResp.headers.get('permissions-policy') ?? '', /microphone=\(self\)/i);

    await h.cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/` });
    await h.waitMicReady();

    // 1. Click mic -> multi-slot interim -> user edit/backspace -> continued interim & final.
    await h.evalJs(`(() => {
      const mic = document.querySelector('imp-omnibox [data-part="mic"]');
      mic.click();
    })()`);
    const recState1 = await h.evalJs<{ recording: string | null; pressed: string | null; count: number }>(`(() => {
      const mic = document.querySelector('imp-omnibox [data-part="mic"]');
      return {
        recording: mic.getAttribute('data-recording'),
        pressed: mic.getAttribute('aria-pressed'),
        count: window.__fakeSpeechInstances.length,
      };
    })()`);
    assert.equal(recState1.recording, 'true');
    assert.equal(recState1.pressed, 'true');
    assert.equal(recState1.count, 1);

    const streamed = await h.evalJs<string>(`(() => {
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      window.__emitSpeechResult(0, [
        { isFinal: false, transcript: 'alpha' },
        { isFinal: false, transcript: 'beta' },
      ], 0);
      if (inp.value !== 'alpha beta') throw new Error('expected alpha beta, got ' + inp.value);
      // User replaces 'alpha' with 'todo' and deletes 'beta'
      inp.value = 'todo';
      inp.setSelectionRange(4, 4);
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      window.__emitSpeechResult(0, [
        { isFinal: false, transcript: 'alpha' },
        { isFinal: false, transcript: 'beta gamma' },
      ], 0);
      if (inp.value !== 'todo gamma') throw new Error('expected todo gamma, got ' + inp.value);
      // Reposition caret to start and finalize with 'delta'
      inp.setSelectionRange(0, 0);
      inp.dispatchEvent(new Event('pointerup', { bubbles: true }));
      window.__emitSpeechResult(0, [
        { isFinal: false, transcript: 'alpha' },
        { isFinal: true, transcript: 'beta gamma delta' },
      ], 0);
      return inp.value;
    })()`);
    assert.equal(streamed, 'delta todo gamma');

    // 2. Open and Escape-dismiss a real focus-scoped overlay (<imp-popover>) so focus.ts's
    //    document-level Escape preemptor stack has been activated, then re-focus inp while
    //    still recording and press Escape ONCE -> MUST cancel dictation WITHOUT wiping text!
    const popOpened = await h.evalJs<boolean>(`(async () => {
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      const pop = document.createElement('imp-popover');
      pop.id = 's2t-test-pop';
      pop.trigger = 'manual';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.textContent = 'Scope trap';
      pop.appendChild(btn);
      document.body.appendChild(pop);
      if (typeof pop.show === 'function') {
        pop.show(inp);
        btn.focus();
      }
      await new Promise((r) => setTimeout(r, 60));
      return Boolean(pop.open);
    })()`);
    assert.equal(popOpened, true, 'expected <imp-popover> focus scope to open');
    await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await new Promise((r) => setTimeout(r, 60));
    await h.evalJs(`(() => {
      document.getElementById('s2t-test-pop')?.remove();
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      inp.focus();
    })()`);
    await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await new Promise((r) => setTimeout(r, 50));
    const afterEsc = await h.evalJs<{ value: string; recording: string | null; iconName: string | null; sendVisible: boolean; sendDisabled: boolean; micVisible: boolean }>(`(() => {
      const mic = document.querySelector('imp-omnibox [data-part="mic"]');
      const send = document.querySelector('imp-omnibox [data-part="send"]');
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      const icon = mic.querySelector('imp-icon');
      return {
        value: inp.value,
        recording: mic.getAttribute('data-recording'),
        iconName: icon ? icon.getAttribute('name') : null,
        sendVisible: getComputedStyle(send).display !== 'none',
        sendDisabled: Boolean(send.disabled),
        micVisible: getComputedStyle(mic).display !== 'none',
      };
    })()`);
    assert.equal(afterEsc.recording, 'false');
    assert.equal(afterEsc.iconName, 'mic', 'idle mic after Escape must restore mic icon');
    assert.equal(afterEsc.value, 'delta todo gamma');
    assert.equal(afterEsc.sendVisible, true, 'preserved text after Escape must show Send');
    assert.equal(afterEsc.sendDisabled, false, 'preserved text after Escape must enable Send');
    assert.equal(afterEsc.micVisible, true, 'preserved text after Escape must keep Mic visible');

    // 3. Fixed two-button [Mic] [Send]: 0px X shift across all 4 states, Stop keeps text without sending,
    //    Mic appends cleanly with separating space when text exists, and Send while listening stops/flushes once.
    const dictFlow = await h.evalJs<{
      states: Array<{ tag: string; micLeft: number; sendLeft: number; micDisplay: string; sendDisplay: string; sendDisabled: boolean; rec: string | null; icon: string | null; val: string }>;
      submits: number;
      appendedValue: string;
      afterStopValue: string;
      afterSendValue: string;
      afterSendRec: string | null;
      afterSendIcon: string | null;
    }>(`(async () => {
      const box = document.querySelector('imp-omnibox');
      const mic = box.querySelector('[data-part="mic"]');
      const send = box.querySelector('[data-part="send"]');
      const inp = box.querySelector('[data-part="input"]');
      let submits = 0;
      const onAct = (e) => { if (e.detail && e.detail.id === 'submit') submits += 1; };
      box.addEventListener('imp-action', onAct);
      const snap = (tag) => {
        const mR = mic.getBoundingClientRect();
        const sR = send.getBoundingClientRect();
        const icon = mic.querySelector('imp-icon');
        return {
          tag,
          micLeft: mR.left,
          sendLeft: sR.left,
          micDisplay: getComputedStyle(mic).display,
          sendDisplay: getComputedStyle(send).display,
          sendDisabled: Boolean(send.disabled),
          rec: mic.getAttribute('data-recording'),
          icon: icon ? icon.getAttribute('name') : null,
          val: inp.value,
        };
      };
      const states = [];
      inp.value = '';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      states.push(snap('empty+idle'));

      // Tap Send while empty must be a no-op.
      send.click();
      await new Promise((r) => requestAnimationFrame(r));

      // empty+listening
      mic.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      states.push(snap('empty+listening'));

      // text+listening
      window.__emitSpeechResult(1, [{ isFinal: false, transcript: 'ship it' }], 0);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      states.push(snap('text+listening'));

      // Tap Stop (mic) while listening with text -> keeps text, does NOT submit!
      mic.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const afterStopValue = inp.value;
      states.push(snap('text+idle'));

      // Tap Mic while text already exists -> appends cleanly with separating space!
      mic.click();
      window.__emitSpeechResult(2, [{ isFinal: true, transcript: 'now' }], 0);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const appendedValue = inp.value;

      // Tap Send while listening with text -> stops/flushes synchronously, submits once, ignores ghost!
      send.click();
      await new Promise((r) => setTimeout(r, 80));
      window.__emitSpeechResult(2, [{ isFinal: true, transcript: 'now late ghost' }], 0);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      states.push(snap('after-send'));
      box.removeEventListener('imp-action', onAct);

      return {
        states,
        submits,
        appendedValue,
        afterStopValue,
        afterSendValue: inp.value,
        afterSendRec: mic.getAttribute('data-recording'),
        afterSendIcon: mic.querySelector('imp-icon')?.getAttribute('name') ?? null,
      };
    })()`);
    assert.equal(dictFlow.states[0]!.micDisplay !== 'none', true, 'empty+idle shows Mic');
    assert.equal(dictFlow.states[0]!.sendDisplay !== 'none', true, 'empty+idle shows Send');
    assert.equal(dictFlow.states[0]!.sendDisabled, true, 'empty+idle disables Send');
    assert.equal(dictFlow.states[0]!.icon, 'mic');
    assert.equal(dictFlow.states[1]!.rec, 'true', 'empty+listening sets recording');
    assert.equal(dictFlow.states[1]!.icon, 'square', 'empty+listening switches icon to square');
    assert.equal(dictFlow.states[1]!.sendDisabled, true, 'empty+listening disables Send');
    assert.equal(dictFlow.states[2]!.rec, 'true', 'text+listening stays recording');
    assert.equal(dictFlow.states[2]!.icon, 'square', 'text+listening shows square');
    assert.equal(dictFlow.states[2]!.sendDisabled, false, 'text+listening enables Send');
    assert.equal(dictFlow.states[3]!.rec, 'false', 'text+idle stops recording');
    assert.equal(dictFlow.states[3]!.icon, 'mic', 'text+idle restores mic icon');
    assert.equal(dictFlow.states[3]!.sendDisabled, false, 'text+idle keeps Send enabled');
    assert.equal(dictFlow.afterStopValue, 'ship it', 'tapping Stop keeps accumulated text without submitting');
    assert.equal(dictFlow.appendedValue, 'ship it now', 'tapping Mic with existing text appends with single space');
    assert.equal(dictFlow.submits, 1, 'empty Send is no-op, Stop is no-op, Send-while-listening submits once');
    assert.equal(dictFlow.afterSendRec, 'false');
    assert.equal(dictFlow.afterSendIcon, 'mic');
    assert.equal(dictFlow.afterSendValue, '');
    const baseMicX = dictFlow.states[0]!.micLeft;
    const baseSendX = dictFlow.states[0]!.sendLeft;
    for (const s of dictFlow.states) {
      assert.ok(Math.abs(s.micLeft - baseMicX) < 0.5, `${s.tag}: Mic X shifted (${s.micLeft} vs ${baseMicX})`);
      assert.ok(Math.abs(s.sendLeft - baseSendX) < 0.5, `${s.tag}: Send X shifted (${s.sendLeft} vs ${baseSendX})`);
    }

    // 4. Error toast on not-allowed + statusEl stays hidden (not truncated).
    await h.evalJs(`(async () => {
      const mic = document.querySelector('imp-omnibox [data-part="mic"]');
      mic.click();
      window.__emitSpeechError(3, 'not-allowed');
      await new Promise((r) => setTimeout(r, 60));
    })()`);
    const errUi = await h.evalJs<{ toastText: string; statusHidden: boolean }>(`(() => {
      const toast = document.querySelector('imp-toast');
      const status = document.querySelector('[data-part="speech-status"]');
      return {
        toastText: toast ? (toast.textContent || '') : '',
        statusHidden: status ? Boolean(status.hidden) : true,
      };
    })()`);
    assert.match(errUi.toastText, /allow microphone access/i);
    assert.equal(errUi.statusHidden, true);

    // 5. Real SettingsSnapshot PATCH /api/settings hot-disables and re-enables mic in live UI.
    const snap = (await (await fetch(`${h.baseUrl}/api/settings`)).json()) as { file: { baseHash: string } };
    const patchOff = await fetch(`${h.baseUrl}/api/settings`, {
      method: 'PATCH',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        baseHash: snap.file.baseHash,
        ops: [{ op: 'set', path: 'plugins.speech2text.enabled', value: false }],
      }),
    });
    assert.equal(patchOff.status, 200);
    await h.evalJs(`(async () => {
      for (let i = 0; i < 60; i++) {
        const mic = document.querySelector('imp-omnibox [data-part="mic"]');
        const send = document.querySelector('imp-omnibox [data-part="send"]');
        if (mic && mic.hidden && send && getComputedStyle(send).display !== 'none' && send.disabled) return true;
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error('mic did not hide / Send fallback did not appear after PATCH plugins.speech2text.enabled = false');
    })()`);

    const snap2 = (await (await fetch(`${h.baseUrl}/api/settings`)).json()) as { file: { baseHash: string } };
    const patchOn = await fetch(`${h.baseUrl}/api/settings`, {
      method: 'PATCH',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        baseHash: snap2.file.baseHash,
        ops: [{ op: 'set', path: 'plugins.speech2text.enabled', value: true }],
      }),
    });
    assert.equal(patchOn.status, 200);
    await h.evalJs(`(async () => {
      for (let i = 0; i < 60; i++) {
        const mic = document.querySelector('imp-omnibox [data-part="mic"]');
        const send = document.querySelector('imp-omnibox [data-part="send"]');
        if (mic && !mic.hidden && send && getComputedStyle(send).display !== 'none' && send.disabled) return true;
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error('mic did not unhide / disabled Send did not remain visible after PATCH plugins.speech2text.enabled = true');
    })()`);

    // 6. task-6290 / post-126828: verify 1-line compact omnibox (<= 52px), zero Aa/palette, fixed two-button
    //    [Mic] [Send] cluster with clean gap, zero overlap with placeholder, >= 44x44 mobile touch targets
    //    across 360/390/443 phone, 851x488/851x785 tablet/fold, and 1440 desktop, Default & Terminal, light & dark.
    const measureOmnibox = async () =>
      h.evalJs<{
        barH: number;
        barW: number;
        inpW: number;
        inpH: number;
        inpRight: number;
        placeholder: string;
        hasFmtChrome: boolean;
        mic: { w: number; h: number; left: number; right: number; cy: number; hidden: boolean; display: string; borderW: number; icon: string | null };
        send: { w: number; h: number; left: number; right: number; cy: number; display: string; disabled: boolean };
        gap: number;
        docOverflow: number;
        coarse: boolean;
      }>(`(() => {
        const box = document.querySelector('imp-omnibox');
        const bar = box.querySelector('[data-part="bar"]');
        const inp = box.querySelector('[data-part="input"]');
        const mic = box.querySelector('[data-part="mic"]');
        const send = box.querySelector('[data-part="send"]');
        const bR = bar.getBoundingClientRect();
        const iR = inp.getBoundingClientRect();
        const mR = mic.getBoundingClientRect();
        const sR = send.getBoundingClientRect();
        const mCs = getComputedStyle(mic);
        const sCs = getComputedStyle(send);
        const icon = mic.querySelector('imp-icon');
        return {
          barH: bR.height,
          barW: bR.width,
          inpW: iR.width,
          inpH: iR.height,
          inpRight: iR.right,
          placeholder: inp.placeholder,
          hasFmtChrome: Boolean(box.querySelector('[data-part="fmt-toggle"], [data-part="fmt-bar"]')),
          mic: { w: mR.width, h: mR.height, left: mR.left, right: mR.right, cy: mR.top + mR.height / 2, hidden: mic.hidden, display: mCs.display, borderW: parseFloat(mCs.borderTopWidth) || 0, icon: icon ? icon.getAttribute('name') : null },
          send: { w: sR.width, h: sR.height, left: sR.left, right: sR.right, cy: sR.top + sR.height / 2, display: sCs.display, disabled: send.disabled },
          gap: sR.left - mR.right,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          coarse: matchMedia('(any-pointer: coarse)').matches,
        };
      })()`);

    for (const vp of [
      { w: 360, h: 800, mobile: true },
      { w: 390, h: 844, mobile: true },
      { w: 443, h: 862, mobile: true },
      { w: 851, h: 488, mobile: false },
      { w: 851, h: 785, mobile: false },
      { w: 1440, h: 900, mobile: false },
    ] as const) {
      await h.cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.w,
        height: vp.h,
        deviceScaleFactor: vp.mobile ? 2 : 1,
        mobile: vp.mobile,
      });
      await h.cdp.send(
        'Emulation.setTouchEmulationEnabled',
        vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false },
      );
      for (const theme of ['default', 'terminal'] as const) {
        for (const scheme of ['dark', 'light'] as const) {
          await h.cdp.send('Emulation.setEmulatedMedia', {
            features: [
              { name: 'prefers-color-scheme', value: scheme },
              { name: 'any-pointer', value: vp.mobile ? 'coarse' : 'fine' },
            ],
          });
          await h.evalJs(`(async () => {
            document.documentElement.dataset.theme = ${JSON.stringify(theme)};
            document.documentElement.dataset.mode = ${JSON.stringify(scheme)};
            const inp = document.querySelector('imp-omnibox [data-part="input"]');
            if (inp && inp.value !== '') {
              inp.value = '';
              inp.dispatchEvent(new Event('input', { bubbles: true }));
            }
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          })()`);
          const m = await measureOmnibox();
          const tag = `${vp.w}x${vp.h} ${theme} ${scheme}`;
          assert.equal(m.coarse, vp.mobile, `${tag}: pointer media`);
          assert.ok(m.barH <= 52, `${tag}: resting omnibox height must be <= 52px, got ${m.barH}`);
          assert.equal(m.hasFmtChrome, false, `${tag}: zero formatting button/palette`);
          assert.equal(m.placeholder, 'Message \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump', `${tag}: succinct trigger placeholder with zero >`);
          assert.equal(m.placeholder.includes('>'), false, `${tag}: zero > in placeholder`);
          assert.ok(m.docOverflow <= 1, `${tag}: zero horizontal overflow, got ${m.docOverflow}`);
          assert.ok(m.inpW >= (vp.w === 360 ? 200 : vp.w === 390 ? 230 : 270), `${tag}: input width, got ${m.inpW}`);
          assert.ok(m.inpRight <= m.mic.left + 0.5, `${tag}: input/placeholder must terminate left of Mic (${m.inpRight} <= ${m.mic.left})`);
          assert.ok(m.gap >= 3.5, `${tag}: clean separation between Mic and Send, got ${m.gap}px`);
          assert.notEqual(m.mic.display, 'none', `${tag}: empty state must show Mic`);
          assert.notEqual(m.send.display, 'none', `${tag}: empty state must keep Send visible`);
          assert.equal(m.send.disabled, true, `${tag}: empty state must disable Send`);
          assert.equal(m.mic.borderW, 0, `${tag}: idle mic button must be borderless ghost`);
          assert.equal(m.mic.icon, 'mic', `${tag}: idle mic icon`);
          if (vp.mobile) {
            assert.ok(m.mic.w >= 44 && m.mic.h >= 44, `${tag}: >=44x44 mobile mic target, got ${m.mic.w}x${m.mic.h}`);
            assert.ok(m.send.w >= 44 && m.send.h >= 44, `${tag}: >=44x44 mobile send target, got ${m.send.w}x${m.send.h}`);
          }
        }
      }
    }

    // 7. Mobile 443x862 Terminal dark: verify 0px X shift across empty/listening/text, live markdown,
    //    Backspace unformat, thread reply mode (?thread=<id>), and capture 443x862 + 851x488 screenshots.
    await h.cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await h.cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await h.cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'dark' },
        { name: 'any-pointer', value: 'coarse' },
      ],
    });
    await h.evalJs(`(async () => {
      document.documentElement.dataset.theme = 'terminal';
      document.documentElement.dataset.mode = 'dark';
      for (const t of document.querySelectorAll('imp-toast')) t.remove();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    const shotDir = process.env['S2T_SCREENSHOT_DIR'];
    const m443Base = await measureOmnibox();
    if (shotDir) {
      const restShot = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_443_terminal_dark_empty.png'), Buffer.from(restShot, 'base64'));
    }

    // Recording on empty stays <= 52px with [square] [Send disabled] and 0px shift.
    await h.evalJs(`(async () => {
      document.querySelector('imp-omnibox [data-part="mic"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    const recEmpty = await measureOmnibox();
    assert.ok(recEmpty.barH <= 52, `recording omnibox must stay <= 52px, got ${recEmpty.barH}`);
    assert.ok(recEmpty.send.right <= 443);
    assert.equal(recEmpty.mic.icon, 'square');
    assert.equal(recEmpty.send.disabled, true);
    assert.ok(Math.abs(recEmpty.mic.left - m443Base.mic.left) < 0.5, '443 empty->listening Mic X shift');
    assert.ok(Math.abs(recEmpty.send.left - m443Base.send.left) < 0.5, '443 empty->listening Send X shift');
    if (shotDir) {
      const recEmptyShot = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_443_terminal_dark_listening_empty.png'), Buffer.from(recEmptyShot, 'base64'));
    }
    await h.evalJs(`(async () => {
      document.querySelector('imp-omnibox [data-part="mic"]').click();
      await new Promise((r) => requestAnimationFrame(r));
    })()`);

    // Live typing on 443x862 Terminal dark: markdown auto-formats & BOTH buttons stay visible with 0px shift!
    await h.evalJs(`document.querySelector('imp-omnibox [data-part="input"]').focus()`);
    for (const ch of 'Ship **bold** *italic* `code` now') {
      await h.cdp.send('Input.insertText', { text: ch });
    }
    await h.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const fmtLive = await h.evalJs<{
      val: string; strong: string | null; em: string | null; code: string | null;
      micVisible: boolean; sendVisible: boolean; micLeft: number; sendLeft: number; sendW: number; sendH: number; overflow: number;
    }>(`(() => {
      const box = document.querySelector('imp-omnibox');
      const inp = box.querySelector('[data-part="input"]');
      const mic = box.querySelector('[data-part="mic"]');
      const send = box.querySelector('[data-part="send"]');
      const mR = mic.getBoundingClientRect();
      const sR = send.getBoundingClientRect();
      return {
        val: inp.value,
        strong: inp.querySelector('strong')?.textContent ?? null,
        em: inp.querySelector('em')?.textContent ?? null,
        code: inp.querySelector('code')?.textContent ?? null,
        micVisible: getComputedStyle(mic).display !== 'none',
        sendVisible: getComputedStyle(send).display !== 'none' && !send.disabled,
        micLeft: mR.left,
        sendLeft: sR.left,
        sendW: sR.width,
        sendH: sR.height,
        overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    })()`);
    assert.equal(fmtLive.val, 'Ship **bold** *italic* `code` now');
    assert.equal(fmtLive.strong, 'bold');
    assert.equal(fmtLive.em, 'italic');
    assert.equal(fmtLive.code, 'code');
    assert.equal(fmtLive.micVisible, true);
    assert.equal(fmtLive.sendVisible, true);
    assert.ok(Math.abs(fmtLive.micLeft - m443Base.mic.left) < 0.5, '443 text Mic X shift');
    assert.ok(Math.abs(fmtLive.sendLeft - m443Base.send.left) < 0.5, '443 text Send X shift');
    assert.ok(fmtLive.sendW >= 44 && fmtLive.sendH >= 44, `>=44x44 mobile Send target, got ${fmtLive.sendW}x${fmtLive.sendH}`);
    assert.ok(fmtLive.overflow <= 1);
    if (shotDir) {
      const fmtShot = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_443_terminal_dark_text.png'), Buffer.from(fmtShot, 'base64'));
    }

    // Listening WITH text on 443x862: [square] [Send enabled], 0px shift!
    await h.evalJs(`(async () => {
      document.querySelector('imp-omnibox [data-part="mic"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    const recText443 = await measureOmnibox();
    assert.equal(recText443.mic.icon, 'square');
    assert.equal(recText443.send.disabled, false);
    assert.ok(Math.abs(recText443.mic.left - m443Base.mic.left) < 0.5, '443 text+listening Mic X shift');
    assert.ok(Math.abs(recText443.send.left - m443Base.send.left) < 0.5, '443 text+listening Send X shift');
    if (shotDir) {
      const recTextShot = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_443_terminal_dark_listening_text.png'), Buffer.from(recTextShot, 'base64'));
    }
    await h.evalJs(`(async () => {
      document.querySelector('imp-omnibox [data-part="mic"]').click();
      document.querySelector('imp-omnibox [data-part="input"]').focus();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    // Backspace deletes ' now' (4 chars) then unwraps `code` back to plain 'code' without losing characters!
    for (let i = 0; i < 5; i++) {
      await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });
      await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Backspace', code: 'Backspace', windowsVirtualKeyCode: 8 });
    }
    await h.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    const afterBs = await h.evalJs<{ val: string; codeCount: number }>(`(() => {
      const inp = document.querySelector('imp-omnibox [data-part="input"]');
      return { val: inp.value, codeCount: inp.querySelectorAll('code').length };
    })()`);
    assert.equal(afterBs.val, 'Ship **bold** *italic* code');
    assert.equal(afterBs.codeCount, 0, 'Backspace at inline code boundary must strip code formatting preserving chars');

    // Tablet/fold 851x488 Terminal dark screenshots (empty, text+listening, text+idle).
    if (shotDir) {
      await h.cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await h.cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 851,
        height: 488,
        deviceScaleFactor: 2,
        mobile: false,
      });
      await h.cdp.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'prefers-color-scheme', value: 'dark' },
          { name: 'any-pointer', value: 'fine' },
        ],
      });
      await h.evalJs(`(async () => {
        document.documentElement.dataset.theme = 'terminal';
        document.documentElement.dataset.mode = 'dark';
        const inp = document.querySelector('imp-omnibox [data-part="input"]');
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const s851Empty = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_851_terminal_dark_empty.png'), Buffer.from(s851Empty, 'base64'));
      await h.evalJs(`(async () => {
        const inp = document.querySelector('imp-omnibox [data-part="input"]');
        inp.value = 'Draft note with **bold**';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const s851Text = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_851_terminal_dark_text.png'), Buffer.from(s851Text, 'base64'));
      await h.evalJs(`(async () => {
        document.querySelector('imp-omnibox [data-part="mic"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const s851Rec = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, 'omnibox_851_terminal_dark_listening_text.png'), Buffer.from(s851Rec, 'base64'));
      await h.evalJs(`document.querySelector('imp-omnibox [data-part="mic"]').click()`);
    }

    // Thread reply mode (?thread=<id>) resting height <= 52px, [Mic] [Send disabled], & 'Reply · / commands · @ mention · # items · : jump' placeholder.
    await h.cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await h.cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await h.cdp.send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'dark' },
        { name: 'any-pointer', value: 'coarse' },
      ],
    });
    await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/?thread=thread-demo` });
    await h.waitMicReady();
    await h.evalJs(`(async () => {
      document.documentElement.dataset.theme = 'terminal';
      document.documentElement.dataset.mode = 'dark';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    const threadM = await measureOmnibox();
    assert.ok(threadM.barH <= 52, `thread resting omnibox must be <= 52px, got ${threadM.barH}`);
    assert.equal(threadM.placeholder, 'Reply \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump');
    assert.notEqual(threadM.mic.display, 'none');
    assert.notEqual(threadM.send.display, 'none');
    assert.equal(threadM.send.disabled, true);

    assert.deepEqual(h.pageErrors, [], `unexpected page errors: ${h.pageErrors.join('; ')}`);
  });
});
