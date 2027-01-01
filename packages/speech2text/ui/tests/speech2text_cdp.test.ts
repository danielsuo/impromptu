// Fail-closed CDP regression test for configurable Speech-to-Text Omnibox dictation (task-6244).
// Verifies live DOM mount, Permissions-Policy, multi-slot interim -> final streaming, non-clobbering
// mid-stream user edits/backspaces/cursor moves, Escape cancellation after focus scope without
// wiping text, Send-mid-stream commit + anti-ghosting, error toast surfacing, live PATCH /api/settings
// hot-disable/re-enable, and mobile 443x862 dark-mode >=44px touch target sizing.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsParseFeedbackCommit, dsPatchSettings } from '../../../../clients/web/tests/direct_store_seed.ts';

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
  window.__emitSpeechEnd = (idx) => {
    const rec = instances[idx];
    if (rec && rec.onend) rec.onend();
  };
  const mediaRecorders = [];
  const fakeStream = { getTracks: () => [{ stop() {} }] };
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getUserMedia: async () => fakeStream },
  });
  class FakeMediaRecorder {
    constructor() {
      this.mimeType = 'audio/webm';
      this.state = 'inactive';
      this.ondataavailable = null;
      this.onstop = null;
      this.onerror = null;
      mediaRecorders.push(this);
    }
    static isTypeSupported() { return true; }
    start() { this.state = 'recording'; }
    stop() {
      this.state = 'inactive';
      this.ondataavailable?.({ data: new Blob(['voice-bytes'], { type: 'audio/webm' }) });
      this.onstop?.();
    }
  }
  window.MediaRecorder = FakeMediaRecorder;
  window.__fakeMediaRecorders = mediaRecorders;
})();`;

async function startHarness(): Promise<LiveHarness> {
  assert.ok(IMP_BIN, 'IMP_BIN must exist');
  assert.ok(CHROME, 'Chrome binary must exist');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-6244-cdp-'));
  const configPath = join(tmpDir, 'config.toml');
  const dataDir = join(tmpDir, 'data');
  mkdirSync(dataDir, { recursive: true });
  const storePath = join(dataDir, 'store.db');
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
    const childEnv: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(childEnv)) {
      if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete childEnv[k];
    }
    srv = spawn(
      IMP_BIN,
      ['serve', 'ui', '--config', configPath, '--state', storePath, '--bind', '127.0.0.1', '--port', String(port), '--no-hot-reload'],
      {
        cwd: REPO_ROOT,
        env: {
          ...childEnv,
          HOME: join(tmpDir, 'home'),
          XDG_CONFIG_HOME: join(tmpDir, 'xdg'),
          IMP_REPO_ROOT: REPO_ROOT,
          IMP_UI_ASSETS_ROOT: REPO_ROOT,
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
        for (let i = 0; i < 160; i++) {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          if (mic && !mic.hidden && !mic.disabled && inp) return true;
          await new Promise((r) => setTimeout(r, 50));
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
        await stopChromeAndCleanProfile(chrome, null);
        await stopChromeAndCleanProfile(srv, tmpDir);
      },
    };
  } catch (err) {
    cdp?.close();
    await stopChromeAndCleanProfile(chrome, null);
    await stopChromeAndCleanProfile(srv, tmpDir);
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
      for (let i = 0; i < 160; i++) {
        if ((box.providers ?? []).some((p) => p.id === 'workbench.omnibox.cloud')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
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

    // 5. Real Direct-Store policy:store.settings update hot-disables and re-enables mic in live UI.
    await dsPatchSettings(h.baseUrl, { 'plugins.speech2text.enabled': false });
    await h.evalJs(`(async () => {
      for (let i = 0; i < 200; i++) {
        const mic = document.querySelector('imp-omnibox [data-part="mic"]');
        const send = document.querySelector('imp-omnibox [data-part="send"]');
        if (mic && mic.hidden && send && getComputedStyle(send).display !== 'none' && send.disabled) return true;
        await new Promise((r) => setTimeout(r, 50));
      }
      throw new Error('mic did not hide / Send fallback did not appear after PATCH plugins.speech2text.enabled = false');
    })()`);

    await dsPatchSettings(h.baseUrl, { 'plugins.speech2text.enabled': true });
    await h.evalJs(`(async () => {
      for (let i = 0; i < 200; i++) {
        const mic = document.querySelector('imp-omnibox [data-part="mic"]');
        const send = document.querySelector('imp-omnibox [data-part="send"]');
        if (mic && !mic.hidden && send && getComputedStyle(send).display !== 'none' && send.disabled) return true;
        await new Promise((r) => setTimeout(r, 50));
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
        inpLeft: number;
        inpRight: number;
        placeholder: string;
        phText: string | null;
        phRight: number | null;
        phScrollW: number;
        phClientW: number;
        hasFmtChrome: boolean;
        hasAttach: boolean;
        attach: { w: number; h: number; left: number; right: number } | null;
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
        const attach = box.querySelector('.imp-wb-attach-btn');
        const hasAttach = Boolean(attach && !attach.hidden && getComputedStyle(attach).display !== 'none');
        const aR = hasAttach ? attach.getBoundingClientRect() : null;
        const phEl = box.querySelector('[data-part="placeholder"]');
        const phR = phEl ? phEl.getBoundingClientRect() : null;
        return {
          barH: bR.height,
          barW: bR.width,
          inpW: iR.width,
          inpH: iR.height,
          inpLeft: iR.left,
          inpRight: iR.right,
          placeholder: inp.placeholder,
          phText: phEl ? phEl.textContent : null,
          phRight: phR ? phR.right : null,
          phScrollW: phEl ? phEl.scrollWidth : -1,
          phClientW: phEl ? phEl.clientWidth : -1,
          hasFmtChrome: Boolean(box.querySelector('[data-part="fmt-toggle"], [data-part="fmt-bar"]')),
          hasAttach,
          attach: aR ? { w: aR.width, h: aR.height, left: aR.left, right: aR.right } : null,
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
          assert.equal(m.placeholder, 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @', `${tag}: succinct trigger placeholder`);
          assert.equal(m.phText, m.placeholder, `${tag}: placeholder overlay matches inp.placeholder`);
          assert.ok(m.phRight !== null && m.phRight <= m.inpRight + 0.5, `${tag}: placeholder overlay stays within input (${m.phRight} <= ${m.inpRight})`);
          assert.ok(m.phClientW > 0 && m.phScrollW <= m.phClientW, `${tag}: placeholder overlay visible and unclipped (${m.phScrollW} <= ${m.phClientW})`);
          assert.equal(m.placeholder.startsWith('>'), false, `${tag}: zero leading > prompt in placeholder`);
          assert.ok(m.docOverflow <= 1, `${tag}: zero horizontal overflow, got ${m.docOverflow}`);
          // Account for the optional 44px inline-start attachment button (+ 4px gap) when rendered on mobile.
          const attachReserve = vp.mobile && m.hasAttach ? 48 : 0;
          assert.ok(
            m.inpW >= (vp.w === 360 ? 200 : vp.w === 390 ? 230 : 270) - attachReserve,
            `${tag}: input width, got ${m.inpW} (hasAttach=${m.hasAttach})`,
          );
          if (m.attach !== null) {
            assert.ok(m.attach.right <= m.inpLeft + 0.5, `${tag}: Attach must sit inline-start of input (${m.attach.right} <= ${m.inpLeft})`);
            if (vp.mobile) {
              assert.ok(m.attach.w >= 44 && m.attach.h >= 44, `${tag}: >=44x44 mobile attach target, got ${m.attach.w}x${m.attach.h}`);
            }
          }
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
    if (m443Base.attach && recEmpty.attach) {
      assert.ok(Math.abs(recEmpty.attach.left - m443Base.attach.left) < 0.5, '443 empty->listening Attach X shift');
    }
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

    // Thread reply mode (?thread=<id>) resting height <= 52px, [Mic] [Send disabled], & 'Reply · ? · > · # · / · @' placeholder.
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
    assert.equal(threadM.placeholder, 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @');
    assert.equal(threadM.phText, threadM.placeholder);
    assert.ok(threadM.phClientW > 0 && threadM.phScrollW <= threadM.phClientW, `thread placeholder overlay visible and unclipped (${threadM.phScrollW} <= ${threadM.phClientW})`);
    assert.notEqual(threadM.mic.display, 'none');
    assert.notEqual(threadM.send.display, 'none');
    assert.equal(threadM.send.disabled, true);

    assert.deepEqual(h.pageErrors, [], `unexpected page errors: ${h.pageErrors.join('; ')}`);
  });

  it('mounts shared [Cancel] [Mic] [Send] dictation controls in Feedback across fields, cancel/Escape/close/submit, viewports, and disablement', async () => {
    await h.cdp.send('Page.navigate', { url: 'about:blank' });
    h.pageErrors.length = 0;
    const consoleErrors: string[] = [];
    const badHttp: Array<{ url: string; status: number }> = [];
    await h.cdp.send('Network.enable');
    const offConsole = h.cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') consoleErrors.push(JSON.stringify(p['args']));
    });
    const offNet = h.cdp.on('Network.responseReceived', (p) => {
      const resp = p['response'] as { status?: number; url?: string } | undefined;
      if (resp && typeof resp.status === 'number' && resp.status >= 400) {
        badHttp.push({ url: String(resp.url ?? ''), status: resp.status });
      }
    });

    const fbSubmits: Array<{ title?: string; body?: string; images?: readonly unknown[] }> = [];
    let interceptFb = true;
    const offFetch = h.cdp.on('Fetch.requestPaused', (params) => {
      if (!interceptFb) return;
      const requestId = String(params['requestId'] ?? '');
      const req = (params['request'] ?? {}) as { url?: string; method?: string; postData?: string };
      const fbCommit = (req.method ?? '').toUpperCase() === 'POST' ? dsParseFeedbackCommit(req.postData) : null;
      if (fbCommit) {
        fbSubmits.push({ title: fbCommit.title, body: fbCommit.body, images: fbCommit.attachments });
        const payload = JSON.stringify({ ok: true, head_seq: fbSubmits.length, nodes: [] });
        void h.cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(payload, 'utf8').toString('base64'),
        });
        return;
      }
      void h.cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
    });
    await h.cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/v1/commit', requestStage: 'Request' }] });

    const shotDir = process.env['S2T_SCREENSHOT_DIR'];
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      const data = (await h.cdp.send('Page.captureScreenshot', { format: 'png' }))['data'] as string;
      writeFileSync(join(shotDir, name), Buffer.from(data, 'base64'));
    };

    const setVp = async (w: number, hPx: number, mobile: boolean, dpr = mobile ? 2 : 1): Promise<void> => {
      await h.cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: hPx, deviceScaleFactor: dpr, mobile });
      await h.cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await h.cdp.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'prefers-color-scheme', value: 'dark' },
          { name: 'any-pointer', value: mobile ? 'coarse' : 'fine' },
        ],
      });
      await h.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    };

    const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
      await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk });
      await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
    };

    const openFeedback = async (): Promise<void> => {
      await h.evalJs(`(async () => {
        for (const t of document.querySelectorAll('imp-toast')) t.remove();
        document.querySelector('#imp-wb-feedback-btn').click();
        for (let i = 0; i < 120; i++) {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const surf = dlg?.querySelector('.imp-dialog-surface');
          if (dlg?.open && surf) {
            const anims = surf.getAnimations().filter((a) => a.playState === 'running');
            const cs = getComputedStyle(surf);
            if (anims.length === 0 && parseFloat(cs.opacity) >= 0.999 && (cs.transform === 'none' || cs.transform === 'matrix(1, 0, 0, 1, 0, 0)')) {
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              return;
            }
          }
          await new Promise((r) => setTimeout(r, 25));
        }
        throw new Error('Timed out waiting for settled feedback dialog');
      })()`);
    };

    const waitFeedbackClosed = async (): Promise<void> => {
      await h.evalJs(`(async () => {
        for (let i = 0; i < 100; i++) {
          if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]')) return;
          await new Promise((r) => setTimeout(r, 25));
        }
        throw new Error('Feedback dialog did not close');
      })()`);
    };

    const measureFb = async () =>
      await h.evalJs<{
        parts: string[];
        dictating: boolean;
        statusText: string;
        statusHidden: boolean;
        metaHidden: boolean;
        cancel: { icon: string | null; size: string | null; label: string | null; left: number; right: number; w: number; h: number; kbdVis: boolean; iconVis: boolean; borderW: number };
        mic: { present: boolean; hidden: boolean; display: string; icon: string | null; size: string | null; label: string | null; pressed: string | null; rec: string | null; left: number; right: number; w: number; h: number; borderW: number };
        send: { icon: string | null; size: string | null; label: string | null; disabled: boolean; ready: boolean; left: number; right: number; w: number; h: number; kbdVis: boolean; iconVis: boolean; borderW: number; bottom: number };
        omniIcons: { mic: string | null; send: string | null };
        footerOverflow: number;
        surfaceOverflow: number;
        startRight: number;
        surfaceRight: number;
        surfaceBottom: number;
        docOverflow: number;
        preserveOverlays: boolean;
      }>(`(() => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const surf = dlg.querySelector('.imp-dialog-surface');
        const footer = dlg.querySelector('.imp-wb-fb-footer');
        const actions = dlg.querySelector('.imp-wb-fb-actions');
        const cancel = actions.querySelector('[data-part="cancel"]');
        const mic = actions.querySelector('[data-part="mic"]');
        const send = actions.querySelector('[data-part="send"]');
        const meta = dlg.querySelector('.imp-wb-fb-meta');
        const status = dlg.querySelector('[data-part="speech-status"]');
        const vis = (el) => {
          if (!el) return false;
          const cs = getComputedStyle(el);
          const r = el.getBoundingClientRect();
          return cs.display !== 'none' && cs.visibility !== 'hidden' && r.width > 0 && r.height > 0;
        };
        const readAction = (el) => {
          const ic = el.querySelector('imp-icon');
          const kbd = el.querySelector('kbd');
          const r = el.getBoundingClientRect();
          const cs = getComputedStyle(el);
          return {
            icon: ic?.getAttribute('name') ?? null,
            size: ic?.getAttribute('size') ?? null,
            label: el.getAttribute('aria-label'),
            left: r.left,
            right: r.right,
            w: r.width,
            h: r.height,
            kbdVis: vis(kbd),
            iconVis: vis(ic) && Boolean(ic?.querySelector('svg')),
            borderW: parseFloat(cs.borderTopWidth) || 0,
            bottom: r.bottom,
          };
        };
        const c = readAction(cancel);
        const s = readAction(send);
        const mR = mic ? mic.getBoundingClientRect() : null;
        const mCs = mic ? getComputedStyle(mic) : null;
        const mIc = mic ? mic.querySelector('imp-icon') : null;
        const sR = surf.getBoundingClientRect();
        const om = document.querySelector('imp-omnibox');
        return {
          parts: Array.from(actions.children).map((el) => el.getAttribute('data-part') || ''),
          dictating: dlg.hasAttribute('data-dictating'),
          statusText: status?.textContent ?? '',
          statusHidden: status ? Boolean(status.hidden) : true,
          metaHidden: Boolean(meta?.hidden),
          cancel: c,
          mic: mic ? {
            present: true,
            hidden: Boolean(mic.hidden),
            display: mCs.display,
            icon: mIc?.getAttribute('name') ?? null,
            size: mIc?.getAttribute('size') ?? null,
            label: mic.getAttribute('aria-label'),
            pressed: mic.getAttribute('aria-pressed'),
            rec: mic.getAttribute('data-recording'),
            left: mR.left,
            right: mR.right,
            w: mR.width,
            h: mR.height,
            borderW: parseFloat(mCs.borderTopWidth) || 0,
          } : {
            present: false, hidden: true, display: 'none', icon: null, size: null,
            label: null, pressed: null, rec: null, left: 0, right: 0, w: 0, h: 0, borderW: 0,
          },
          send: { ...s, disabled: Boolean(send.disabled), ready: send.hasAttribute('data-ready') },
          omniIcons: {
            mic: om?.querySelector('[data-part="mic"] imp-icon')?.getAttribute('name') ?? null,
            send: om?.querySelector('[data-part="send"] imp-icon')?.getAttribute('name') ?? null,
          },
          footerOverflow: footer.scrollWidth - footer.clientWidth,
          surfaceOverflow: surf.scrollWidth - surf.clientWidth,
          startRight: footer.querySelector('.imp-wb-fb-footer-start').getBoundingClientRect().right,
          surfaceRight: sR.right,
          surfaceBottom: sR.bottom,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          preserveOverlays: dlg.hasAttribute('data-imp-preserve-overlays'),
        };
      })()`);

    try {
      // 1. Desktop 1440x900 (terminal-one-dark): mutual exclusion, icon parity, 0px X shift,
      //    multi-field dictation, error toast, Cancel dictation vs Cancel feedback, and :focus-visible.
      await setVp(1440, 900, false, 1);
      await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/` });
      await h.waitMicReady();
      await h.evalJs(`(() => {
        document.documentElement.dataset.theme = 'terminal-one-dark';
        document.documentElement.dataset.scheme = 'dark';
        document.documentElement.style.colorScheme = 'dark';
        document.querySelector('imp-omnibox [data-part="mic"]').click();
      })()`);

      await openFeedback();
      const dEmpty = await measureFb();
      assert.deepEqual(dEmpty.parts, ['cancel', 'mic', 'send']);
      assert.equal(dEmpty.preserveOverlays, true);
      assert.equal(dEmpty.cancel.icon, 'x');
      assert.equal(dEmpty.cancel.size, 'md');
      assert.equal(dEmpty.cancel.iconVis, true);
      assert.equal(dEmpty.cancel.kbdVis, true);
      assert.equal(dEmpty.cancel.borderW, 0);
      assert.equal(dEmpty.cancel.label, 'Cancel feedback (Escape)');
      assert.equal(dEmpty.mic.present, true);
      assert.equal(dEmpty.mic.hidden, false);
      assert.equal(dEmpty.mic.icon, 'mic');
      assert.equal(dEmpty.mic.size, 'md');
      assert.equal(dEmpty.mic.borderW, 0);
      assert.equal(dEmpty.mic.label, 'Dictate');
      assert.equal(dEmpty.mic.pressed, 'false');
      assert.equal(dEmpty.send.icon, 'arrow-up');
      assert.equal(dEmpty.send.icon, dEmpty.omniIcons.send);
      assert.equal(dEmpty.send.size, 'md');
      assert.equal(dEmpty.send.iconVis, true);
      assert.equal(dEmpty.send.kbdVis, true);
      assert.equal(dEmpty.send.borderW, 0);
      assert.equal(dEmpty.send.disabled, true);
      assert.equal(dEmpty.send.ready, false);
      assert.equal(dEmpty.metaHidden, true);
      assert.ok(dEmpty.footerOverflow <= 0 && dEmpty.surfaceOverflow <= 0 && dEmpty.docOverflow <= 0);

      // Clicking disabled empty Send is a silent no-op (matching omnibox).
      const emptyClickErr = await h.evalJs<string>(`(() => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        dlg.querySelector('[data-part="send"]').click();
        return dlg.querySelector('[data-part="error"]')?.textContent?.trim() ?? '';
      })()`);
      assert.equal(emptyClickErr, '');
      assert.equal(fbSubmits.length, 0);

      // Starting Feedback mic stops active Omnibox mic (instance 0).
      const omStopped = await h.evalJs<{ omStopped: boolean; omRec: string | null; count: number }>(`(async () => {
        document.querySelector('#workbench-feedback-dialog [data-part="mic"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          omStopped: Boolean(window.__fakeSpeechInstances[0]?.stopped),
          omRec: document.querySelector('imp-omnibox [data-part="mic"]').getAttribute('data-recording'),
          count: window.__fakeSpeechInstances.length,
        };
      })()`);
      assert.equal(omStopped.omStopped, true);
      assert.equal(omStopped.omRec, 'false');
      assert.equal(omStopped.count, 2);

      const dRecEmpty = await measureFb();
      assert.equal(dRecEmpty.dictating, true);
      assert.equal(dRecEmpty.mic.icon, 'square');
      assert.equal(dRecEmpty.mic.rec, 'true');
      assert.equal(dRecEmpty.mic.pressed, 'true');
      assert.equal(dRecEmpty.mic.label, 'Stop dictation');
      assert.equal(dRecEmpty.cancel.label, 'Cancel dictation (Escape)');
      assert.equal(dRecEmpty.send.disabled, true);
      assert.equal(dRecEmpty.metaHidden, false);
      assert.match(dRecEmpty.statusText, /Listening/);

      // Stream into Summary (default) -> enables Send; switch to Details -> preserves both.
      await h.evalJs(`(async () => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
        det.value = 'Existing note';
        det.setSelectionRange(det.value.length, det.value.length);
        det.dispatchEvent(new Event('input', { bubbles: true }));
        window.__emitSpeechResult(1, [{ isFinal: false, transcript: 'Button clips' }], 0);
        det.focus();
        window.__emitSpeechResult(1, [{ isFinal: true, transcript: 'Button clips on scroll' }], 0);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const dRecText = await measureFb();
      assert.equal(dRecText.send.disabled, false);
      assert.equal(dRecText.send.ready, true);
      assert.equal(dRecText.mic.icon, 'square');
      assert.ok(dRecText.footerOverflow <= 0 && dRecText.surfaceOverflow <= 0 && dRecText.docOverflow <= 0);
      await saveShot('feedback_1440_listening_text.png');

      // Stop via mic keeps text without submitting, and verify 0px X shift across all 4 states.
      await h.evalJs(`(async () => {
        document.querySelector('#workbench-feedback-dialog [data-part="mic"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const dIdleText = await measureFb();
      assert.equal(dIdleText.dictating, false);
      assert.equal(dIdleText.mic.icon, 'mic');
      assert.equal(dIdleText.mic.icon, dIdleText.omniIcons.mic);
      assert.equal(dIdleText.cancel.label, 'Cancel feedback (Escape)');
      assert.equal(dIdleText.send.ready, true);
      assert.equal(fbSubmits.length, 0);
      for (const [tag, st] of [['recEmpty', dRecEmpty], ['recText', dRecText], ['idleText', dIdleText]] as const) {
        assert.ok(Math.abs(st.cancel.left - dEmpty.cancel.left) < 0.5, `1440 ${tag} Cancel X shift`);
        assert.ok(Math.abs(st.mic.left - dEmpty.mic.left) < 0.5, `1440 ${tag} Mic X shift`);
        assert.ok(Math.abs(st.send.left - dEmpty.send.left) < 0.5, `1440 ${tag} Send X shift`);
      }

      // Keyboard :focus-visible ring on Cancel, Mic, Send via Tab from context checkbox.
      await h.evalJs(`document.querySelector('#workbench-feedback-dialog .imp-wb-fb-context input').focus()`);
      for (const part of ['cancel', 'mic', 'send'] as const) {
        await pressKey('Tab', 'Tab', 9);
        const fv = await h.evalJs<{ part: string | null; matches: boolean; outlineStyle: string }>(`(() => {
          const ae = document.activeElement;
          return {
            part: ae?.getAttribute('data-part') ?? null,
            matches: Boolean(ae?.matches(':focus-visible')),
            outlineStyle: ae ? getComputedStyle(ae).outlineStyle : 'none',
          };
        })()`);
        assert.equal(fv.part, part);
        assert.equal(fv.matches, true, `${part} must match :focus-visible on Tab`);
        assert.notEqual(fv.outlineStyle, 'none', `${part} must render a visible focus outline`);
      }

      // Start again (targets last-focused Details), then press Cancel (x) -> cancels dictation, keeps modal & text.
      const afterCancelBtn = await h.evalJs<{
        open: boolean; aborted: boolean; sum: string; det: string; rec: string | null; cancelLabel: string | null;
      }>(`(async () => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const idx = window.__fakeSpeechInstances.length;
        dlg.querySelector('[data-part="mic"]').click();
        window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'again' }], 0);
        dlg.querySelector('[data-part="cancel"]').click();
        window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'late ghost' }], 0);
        await new Promise((r) => requestAnimationFrame(r));
        return {
          open: dlg.open,
          aborted: Boolean(window.__fakeSpeechInstances[idx]?.aborted),
          sum: dlg.querySelector('imp-input[aria-label="Summary"]').value,
          det: dlg.querySelector('imp-textarea[aria-label="Details"]').value,
          rec: dlg.querySelector('[data-part="mic"]').getAttribute('data-recording'),
          cancelLabel: dlg.querySelector('[data-part="cancel"]').getAttribute('aria-label'),
        };
      })()`);
      assert.equal(afterCancelBtn.open, true);
      assert.equal(afterCancelBtn.aborted, true);
      assert.equal(afterCancelBtn.sum, 'Button clips');
      assert.equal(afterCancelBtn.det, 'Existing note on scroll again');
      assert.equal(afterCancelBtn.rec, 'false');
      assert.equal(afterCancelBtn.cancelLabel, 'Cancel feedback (Escape)');

      // Error toast surfaces cleanly above Feedback and keeps status hidden.
      const fbErr = await h.evalJs<{ toastText: string; metaHidden: boolean }>(`(async () => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const idx = window.__fakeSpeechInstances.length;
        dlg.querySelector('[data-part="mic"]').click();
        window.__emitSpeechError(idx, 'not-allowed');
        await new Promise((r) => setTimeout(r, 60));
        return {
          toastText: document.querySelector('imp-toast')?.textContent ?? '',
          metaHidden: Boolean(dlg.querySelector('.imp-wb-fb-meta')?.hidden),
        };
      })()`);
      assert.match(fbErr.toastText, /allow microphone access/i);
      assert.equal(fbErr.metaHidden, true);

      // Send while listening: 0ms dismiss, stops synchronously, submits once, ignores late ghost.
      const sendMid = await h.evalJs<{ stopped: boolean; openRightAfter: boolean; dismissKind: string }>(`(() => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        dlg.querySelector('[data-destination="impromptu"]')?.click();
        const idx = window.__fakeSpeechInstances.length;
        dlg.querySelector('[data-part="mic"]').click();
        dlg.querySelector('[data-part="send"]').click();
        const openRightAfter = dlg.open;
        window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'post-send ghost' }], 0);
        return {
          stopped: Boolean(window.__fakeSpeechInstances[idx]?.stopped),
          openRightAfter,
          dismissKind: dlg.dataset.dismissKind || '',
        };
      })()`);
      assert.equal(sendMid.stopped, true);
      assert.equal(sendMid.openRightAfter, false);
      assert.equal(sendMid.dismissKind, 'send');
      await waitFeedbackClosed();
      for (let i = 0; i < 60 && fbSubmits.length < 1; i++) await new Promise((r) => setTimeout(r, 25));
      assert.equal(fbSubmits.length, 1);
      assert.equal(fbSubmits[0]!.title, 'Button clips');
      assert.equal(fbSubmits[0]!.body, 'Existing note on scroll again');

      // Capture clean empty desktop 1440x900, verify retake keeps empty Send disabled,
      // and verify header × and backdrop dismiss abort active dictation immediately.
      await openFeedback();
      await saveShot('feedback_1440_empty.png');
      const retakeKeptDisabled = await h.evalJs<boolean>(`(async () => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const retake = dlg.querySelector('[data-action="retake"]');
        retake.click();
        for (let i = 0; i < 80; i++) {
          if (!retake.disabled) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        return Boolean(dlg.querySelector('[data-part="send"]').disabled);
      })()`);
      assert.equal(retakeKeptDisabled, true, 'retake must not enable Send while summary is empty');
      const closeAborted = await h.evalJs<boolean>(`(() => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const idx = window.__fakeSpeechInstances.length;
        dlg.querySelector('[data-part="mic"]').click();
        dlg.querySelector('.imp-dialog-close').click();
        return Boolean(window.__fakeSpeechInstances[idx]?.aborted);
      })()`);
      assert.equal(closeAborted, true);
      await waitFeedbackClosed();

      await openFeedback();
      const backdropIdx = await h.evalJs<number>(`(() => {
        const idx = window.__fakeSpeechInstances.length;
        document.querySelector('#workbench-feedback-dialog [data-part="mic"]').click();
        return idx;
      })()`);
      await h.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 8, y: 8, button: 'left', buttons: 1, clickCount: 1 });
      await h.cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 8, y: 8, button: 'left', buttons: 0, clickCount: 1 });
      await waitFeedbackClosed();
      assert.equal(
        await h.evalJs<boolean>(`Boolean(window.__fakeSpeechInstances[${backdropIdx}]?.aborted)`),
        true,
        'backdrop dismiss must abort active dictation',
      );

      // 2. Mobile 443x862 (terminal-one-dark): >=44x44 icon-only, 0px shift, soft-keyboard inset,
      //    annotation preservation, nested zoomPopover Escape ordering, and keyboard Enter on Cancel.
      await setVp(443, 862, true, 2);
      await openFeedback();
      const m443Empty = await measureFb();
      assert.deepEqual(m443Empty.parts, ['cancel', 'mic', 'send']);
      for (const [name, b] of [['cancel', m443Empty.cancel], ['mic', m443Empty.mic], ['send', m443Empty.send]] as const) {
        assert.ok(b.w >= 44 && b.h >= 44, `443 ${name} touch target < 44px: ${b.w}x${b.h}`);
      }
      assert.equal(m443Empty.cancel.iconVis, true);
      assert.equal(m443Empty.cancel.kbdVis, false);
      assert.equal(m443Empty.cancel.label, 'Cancel feedback');
      assert.equal(m443Empty.send.iconVis, true);
      assert.equal(m443Empty.send.kbdVis, false);
      assert.equal(m443Empty.send.label, 'Send feedback');
      assert.equal(m443Empty.send.disabled, true);
      assert.ok(m443Empty.footerOverflow <= 0 && m443Empty.surfaceOverflow <= 0 && m443Empty.docOverflow <= 0);
      assert.ok(m443Empty.send.right <= m443Empty.surfaceRight);
      await saveShot('feedback_443_empty.png');

      await h.evalJs(`(async () => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const idx = window.__fakeSpeechInstances.length;
        dlg.querySelector('[data-part="mic"]').click();
        window.__emitSpeechResult(idx, [{ isFinal: false, transcript: 'Mobile voice note' }], 0);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const m443Rec = await measureFb();
      assert.equal(m443Rec.mic.icon, 'square');
      assert.equal(m443Rec.cancel.label, 'Cancel dictation');
      assert.equal(m443Rec.send.disabled, false);
      assert.equal(m443Rec.send.ready, true);
      assert.equal(m443Rec.statusText, 'Listening…');
      assert.ok(Math.abs(m443Rec.cancel.left - m443Empty.cancel.left) < 0.5, '443 Cancel X shift');
      assert.ok(Math.abs(m443Rec.mic.left - m443Empty.mic.left) < 0.5, '443 Mic X shift');
      assert.ok(Math.abs(m443Rec.send.left - m443Empty.send.left) < 0.5, '443 Send X shift');
      assert.ok(m443Rec.footerOverflow <= 0 && m443Rec.surfaceOverflow <= 0 && m443Rec.docOverflow <= 0);
      await saveShot('feedback_443_listening_text.png');

      // Soft-keyboard inset (320px) keeps footer actions visible above keyboard with 0px overflow.
      await h.evalJs(`(async () => {
        document.documentElement.style.setProperty('--imp-inset-kb', '320px');
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const m443Kb = await measureFb();
      assert.ok(m443Kb.footerOverflow <= 0 && m443Kb.surfaceOverflow <= 0 && m443Kb.docOverflow <= 0);
      assert.ok(m443Kb.surfaceBottom <= 862 - 320 + 1, `dialog bottom ${m443Kb.surfaceBottom} exceeded keyboard inset`);
      assert.ok(m443Kb.send.bottom <= m443Kb.surfaceBottom, 'send button clipped below dialog surface');
      await saveShot('feedback_443_kb_listening.png');
      await h.evalJs(`(async () => {
        document.documentElement.style.removeProperty('--imp-inset-kb');
        window.dispatchEvent(new Event('resize'));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);

      // 3. Narrow phone 375x812 while listening with text: >=44x44 targets, no row wrap, 0px X shift, 0px overflow.
      await setVp(375, 812, true, 2);
      const m375Rec = await measureFb();
      for (const [name, b] of [['cancel', m375Rec.cancel], ['mic', m375Rec.mic], ['send', m375Rec.send]] as const) {
        assert.ok(b.w >= 44 && b.h >= 44, `375 ${name} touch target < 44px: ${b.w}x${b.h}`);
      }
      assert.ok(m375Rec.footerOverflow <= 0 && m375Rec.surfaceOverflow <= 0 && m375Rec.docOverflow <= 0);
      assert.ok(
        m375Rec.cancel.left >= m375Rec.startRight - 0.5,
        `375 actions must stay pinned right of footer-start (${m375Rec.cancel.left} < ${m375Rec.startRight})`,
      );
      assert.ok(m375Rec.send.right <= m375Rec.surfaceRight);
      await saveShot('feedback_375_listening_text.png');
      await h.evalJs(`(async () => {
        document.querySelector('#workbench-feedback-dialog [data-part="mic"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const m375Idle = await measureFb();
      assert.equal(m375Idle.metaHidden, true);
      assert.ok(Math.abs(m375Rec.cancel.left - m375Idle.cancel.left) < 0.5, '375 Cancel X shift');
      assert.ok(Math.abs(m375Rec.mic.left - m375Idle.mic.left) < 0.5, '375 Mic X shift');
      assert.ok(Math.abs(m375Rec.send.left - m375Idle.send.left) < 0.5, '375 Send X shift');
      await h.evalJs(`(async () => {
        document.querySelector('#workbench-feedback-dialog [data-part="mic"]').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);

      // Expand screenshot, add annotation, open nested zoomPopover -> 1st Escape closes popover only,
      // 2nd Escape cancels dictation keeping modal + text + annotation intact.
      await setVp(443, 862, true, 2);
      await h.evalJs(`(async () => {
        const dlg = document.querySelector('#workbench-feedback-dialog');
        dlg.querySelector('[data-action="toggle-screenshot"]').click();
        let annot = null;
        for (let i = 0; i < 100; i++) {
          annot = dlg.querySelector('imp-canvas-annotator');
          if (annot && annot.naturalWidth > 0) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        if (!annot || !annot.naturalWidth) throw new Error('annotator failed to load');
        annot.addShape({ kind: 'box', x: 20, y: 20, w: 80, h: 50, color: 'red' });
        dlg.querySelector('.imp-wb-fb-zoom-toggle').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        if (!dlg.querySelector('.imp-wb-fb-zoom-popover')?.open) throw new Error('zoomPopover did not open');
      })()`);
      await pressKey('Escape', 'Escape', 27);
      const afterPopEsc = await h.evalJs<{ popOpen: boolean; dlgOpen: boolean; rec: string | null }>(`(async () => {
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const dlg = document.querySelector('#workbench-feedback-dialog');
        return {
          popOpen: Boolean(dlg.querySelector('.imp-wb-fb-zoom-popover')?.open),
          dlgOpen: Boolean(dlg.open),
          rec: dlg.querySelector('[data-part="mic"]').getAttribute('data-recording'),
        };
      })()`);
      assert.deepEqual(afterPopEsc, { popOpen: false, dlgOpen: true, rec: 'true' });

      await pressKey('Escape', 'Escape', 27);
      const afterDictEsc = await h.evalJs<{ dlgOpen: boolean; rec: string | null; sum: string; shapes: number; aborted: boolean }>(`(async () => {
        await new Promise((r) => requestAnimationFrame(r));
        const dlg = document.querySelector('#workbench-feedback-dialog');
        const last = window.__fakeSpeechInstances.at(-1);
        return {
          dlgOpen: Boolean(dlg.open),
          rec: dlg.querySelector('[data-part="mic"]').getAttribute('data-recording'),
          sum: dlg.querySelector('imp-input[aria-label="Summary"]').value,
          shapes: dlg.querySelector('imp-canvas-annotator')?.annotations?.length ?? 0,
          aborted: Boolean(last?.aborted),
        };
      })()`);
      assert.deepEqual(afterDictEsc, { dlgOpen: true, rec: 'false', sum: 'Mobile voice note', shapes: 1, aborted: true });

      // 4. Hot-disable via Direct-Store policy:store.settings while recording aborts & hides mic; reload omits mic cleanly.
      await h.evalJs(`document.querySelector('#workbench-feedback-dialog [data-part="mic"]').click()`);
      await dsPatchSettings(h.baseUrl, { 'plugins.speech2text.enabled': false });
      const hotOff = await h.evalJs<{ aborted: boolean; cancelLabel: string | null }>(`(async () => {
        for (let i = 0; i < 60; i++) {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const mic = dlg?.querySelector('[data-part="mic"]');
          if (mic && mic.hidden) {
            return {
              aborted: Boolean(window.__fakeSpeechInstances.at(-1)?.aborted),
              cancelLabel: dlg.querySelector('[data-part="cancel"]').getAttribute('aria-label'),
            };
          }
          await new Promise((r) => setTimeout(r, 40));
        }
        throw new Error('Feedback mic did not hide after disabling speech2text');
      })()`);
      assert.deepEqual(hotOff, { aborted: true, cancelLabel: 'Cancel feedback' });

      // Keyboard Enter on idle Cancel closes Feedback modal cleanly.
      await h.evalJs(`document.querySelector('#workbench-feedback-dialog [data-part="cancel"]').focus()`);
      await pressKey('Enter', 'Enter', 13);
      await waitFeedbackClosed();

      // Fresh load with speech2text disabled omits the mic button cleanly.
      await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/` });
      await h.evalJs(`(async () => {
        for (let i = 0; i < 120; i++) {
          if (document.querySelector('#imp-wb-feedback-btn') && document.querySelector('imp-omnibox [data-part="send"]')) break;
          await new Promise((r) => setTimeout(r, 40));
        }
        await new Promise((r) => setTimeout(r, 150));
      })()`);
      await openFeedback();
      const mDisabled = await measureFb();
      assert.equal(mDisabled.mic.display, 'none');
      assert.equal(mDisabled.cancel.icon, 'x');
      assert.equal(mDisabled.send.icon, 'arrow-up');
      assert.ok(mDisabled.footerOverflow <= 0 && mDisabled.surfaceOverflow <= 0);
      await saveShot('feedback_443_s2t_disabled.png');
      await h.evalJs(`document.querySelector('#workbench-feedback-dialog [data-part="cancel"]').click()`);
      await waitFeedbackClosed();

      // Restore speech2text.enabled = true.
      await dsPatchSettings(h.baseUrl, { 'plugins.speech2text.enabled': true });

      assert.deepEqual(h.pageErrors, [], `unexpected page errors: ${h.pageErrors.join('; ')}`);
      assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
      assert.deepEqual(badHttp, [], `unexpected HTTP >= 400: ${JSON.stringify(badHttp)}`);
    } finally {
      interceptFb = false;
      offFetch();
      offConsole();
      offNet();
      await h.cdp.send('Fetch.disable').catch(() => {});
    }
  });

  it('keeps text inputs unfocused across Web Speech, MediaRecorder /api/transcribe, Feedback fields, Escape, Enter/Space, /dictate, and tap-to-edit on 375x812, 443x862, and 1440x900', async () => {
    await h.cdp.send('Page.navigate', { url: 'about:blank' });
    h.pageErrors.length = 0;
    const consoleErrors: string[] = [];
    await h.cdp.send('Network.enable');
    const inflightAssets = new Set<string>();
    const offReqSent = h.cdp.on('Network.requestWillBeSent', (p) => {
      const t = p['type'];
      if (t === 'Script' || t === 'Stylesheet') inflightAssets.add(String(p['requestId'] ?? ''));
    });
    const offReqDone = h.cdp.on('Network.loadingFinished', (p) => {
      inflightAssets.delete(String(p['requestId'] ?? ''));
    });
    const offReqFail = h.cdp.on('Network.loadingFailed', (p) => {
      inflightAssets.delete(String(p['requestId'] ?? ''));
    });
    const offConsole = h.cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') consoleErrors.push(JSON.stringify(p['args']));
    });

    const noSwScript = await h.cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: 'try { delete window.SharedWorker; } catch {}',
    });
    const noSwId = String(noSwScript['identifier'] ?? '');
    let transcribeCalls = 0;
    let transcribePayload = 'transcribed without keyboard';
    const offFetch = h.cdp.on('Fetch.requestPaused', (params) => {
      const requestId = String(params['requestId'] ?? '');
      const req = (params['request'] ?? {}) as { url?: string; method?: string };
      const url = req.url ?? '';
      if (url.includes('/api/transcribe/status')) {
        const body = JSON.stringify({ enabled: true, provider: 'server', max_duration_secs: 60 });
        void h.cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(body, 'utf8').toString('base64'),
        });
        return;
      }
      if ((req.method ?? '').toUpperCase() === 'POST' && url.includes('/api/transcribe')) {
        transcribeCalls += 1;
        const body = JSON.stringify({ text: transcribePayload });
        void h.cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(body, 'utf8').toString('base64'),
        });
        return;
      }
      void h.cdp.send('Fetch.continueRequest', { requestId });
    });
    await h.cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/transcribe*', requestStage: 'Request' }] });

    const setVp = async (w: number, hPx: number, mobile: boolean, dpr = mobile ? 2 : 1): Promise<void> => {
      await h.cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: hPx, deviceScaleFactor: dpr, mobile });
      await h.cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await h.cdp.send('Emulation.setEmulatedMedia', {
        features: [
          { name: 'prefers-color-scheme', value: 'dark' },
          { name: 'any-pointer', value: mobile ? 'coarse' : 'fine' },
        ],
      });
      await h.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    };

    const clickCenter = async (selector: string, mobile: boolean): Promise<void> => {
      const pt = await h.evalJs<{ x: number; y: number }>(`(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el) throw new Error('Missing element: ' + ${JSON.stringify(selector)});
        const r = el.getBoundingClientRect();
        return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
      })()`);
      if (mobile) {
        await h.cdp.send('Input.dispatchTouchEvent', {
          type: 'touchStart',
          touchPoints: [{ x: pt.x, y: pt.y, id: 1 }],
        });
        await h.cdp.send('Input.dispatchTouchEvent', {
          type: 'touchEnd',
          touchPoints: [],
        });
      } else {
        await h.cdp.send('Input.dispatchMouseEvent', {
          type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', buttons: 1, clickCount: 1,
        });
        await h.cdp.send('Input.dispatchMouseEvent', {
          type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', buttons: 0, clickCount: 1,
        });
      }
      await new Promise((r) => setTimeout(r, 30));
      await h.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    };

    const pressKey = async (key: string, code: string, vk: number): Promise<void> => {
      const text = key === 'Enter' ? '\r' : key === ' ' ? ' ' : undefined;
      await h.cdp.send('Input.dispatchKeyEvent', {
        type: 'keyDown',
        key,
        code,
        windowsVirtualKeyCode: vk,
        ...(text !== undefined ? { text, unmodifiedText: text } : {}),
      });
      await h.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
      await h.evalJs(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
    };

    const installFocusSpy = async (): Promise<void> => {
      await h.evalJs(`(() => {
        const inp = document.querySelector('imp-omnibox [data-part="input"]');
        window.__s2tOmniFocusCount = 0;
        if (inp && !inp.__s2tSpyInstalled) {
          inp.__s2tSpyInstalled = true;
          inp.addEventListener('focus', () => { window.__s2tOmniFocusCount += 1; });
        }
      })()`);
    };

    const openFeedback = async (): Promise<void> => {
      await h.evalJs(`(async () => {
        for (const t of document.querySelectorAll('imp-toast')) t.remove();
        document.querySelector('#imp-wb-feedback-btn').click();
        for (let i = 0; i < 120; i++) {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const surf = dlg?.querySelector('.imp-dialog-surface');
          if (dlg?.open && surf) {
            const anims = surf.getAnimations().filter((a) => a.playState === 'running');
            const cs = getComputedStyle(surf);
            if (anims.length === 0 && parseFloat(cs.opacity) >= 0.999) {
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              return;
            }
          }
          await new Promise((r) => setTimeout(r, 25));
        }
        throw new Error('Timed out waiting for feedback dialog');
      })()`);
    };

    const navigateAndWait = async (url: string): Promise<void> => {
      let offLoad: (() => void) | null = null;
      const loaded = new Promise<void>((res, rej) => {
        const t = setTimeout(() => {
          offLoad?.();
          rej(new Error(`Timed out waiting for Page.loadEventFired on ${url}`));
        }, 15_000);
        offLoad = h.cdp.on('Page.loadEventFired', () => {
          clearTimeout(t);
          offLoad?.();
          res();
        });
      });
      await h.cdp.send('Page.navigate', { url });
      await loaded;
    };

    try {
      for (const vp of [
        { width: 375, height: 812, mobile: true, label: '375x812' },
        { width: 443, height: 862, mobile: true, label: '443x862' },
        { width: 1440, height: 900, mobile: false, label: '1440x900' },
      ] as const) {
        await navigateAndWait('about:blank');
        // Clear persisted omnibox drafts from the prior test/viewport after pagehide so
        // async IDB hydration cannot restore a stale draft into the unfocused input.
        await h.cdp.send('Storage.clearDataForOrigin', { origin: h.baseUrl, storageTypes: 'local_storage,indexeddb' });
        inflightAssets.clear();
        await setVp(vp.width, vp.height, vp.mobile);
        await navigateAndWait(`${h.baseUrl}/`);
        await h.waitMicReady();
        await h.evalJs(`(async () => {
          for (let i = 0; i < 80; i++) {
            const w = document.querySelector('[data-widget="workbench.omnibox"]');
            if (window.__impWorkbench?.pluginsSettled?.peek() && w?.dataset.composerMode === 'compose') {
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              return;
            }
            await new Promise((r) => setTimeout(r, 30));
          }
        })()`);
        await installFocusSpy();

        // 1. Unfocused start (tapping inner <imp-icon>) -> stream -> stop -> Send: 0 input focus events.
        await h.evalJs(`(async () => {
          const box = document.querySelector('imp-omnibox');
          const inp = box.querySelector('[data-part="input"]');
          if (document.activeElement === inp) inp.blur();
          inp.value = '';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          for (let i = 0; i < 160; i++) {
            if ((box.providers ?? []).some((p) => p.id === 'workbench.omnibox.cloud')) break;
            await new Promise((r) => setTimeout(r, 25));
          }
          window.__s2tOmniFocusCount = 0;
        })()`);
        await clickCenter('imp-omnibox [data-part="mic"] imp-icon', vp.mobile);
        const startSnap = await h.evalJs<{
          rec: string | null;
          activeIsInput: boolean;
          focusCount: number;
          inputMode: string | null;
          readOnly: boolean;
        }>(`(() => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          return {
            rec: mic.getAttribute('data-recording'),
            activeIsInput: document.activeElement === inp,
            focusCount: window.__s2tOmniFocusCount,
            inputMode: inp.getAttribute('inputmode'),
            readOnly: inp.hasAttribute('readonly'),
          };
        })()`);
        assert.equal(startSnap.rec, 'true', `${vp.label}: tapping mic icon starts recording`);
        assert.equal(startSnap.activeIsInput, false, `${vp.label}: unfocused start must not focus input`);
        assert.equal(startSnap.focusCount, 0, `${vp.label}: 0 focus events on unfocused start`);
        assert.equal(startSnap.inputMode, null, `${vp.label}: must not set inputmode lock`);
        assert.equal(startSnap.readOnly, false, `${vp.label}: must not set readonly lock`);

        await h.evalJs(`(() => {
          const idx = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx, [{ isFinal: false, transcript: 'hands free' }], 0);
          window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'hands free send' }], 0);
        })()`);
        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        const afterStop = await h.evalJs<{
          val: string;
          rec: string | null;
          sendDisabled: boolean;
          activeIsInput: boolean;
          focusCount: number;
        }>(`(() => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const send = document.querySelector('imp-omnibox [data-part="send"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          return {
            val: inp.value,
            rec: mic.getAttribute('data-recording'),
            sendDisabled: Boolean(send.disabled),
            activeIsInput: document.activeElement === inp,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(afterStop.val, 'hands free send', `${vp.label}: dictated text applied`);
        assert.equal(afterStop.rec, 'false', `${vp.label}: mic stopped`);
        assert.equal(afterStop.sendDisabled, false, `${vp.label}: Send enabled after unfocused dictation`);
        assert.equal(afterStop.activeIsInput, false, `${vp.label}: stop must not focus input`);
        assert.equal(afterStop.focusCount, 0, `${vp.label}: 0 focus events across start/stream/stop`);

        await clickCenter('imp-omnibox [data-part="send"]', vp.mobile);
        const afterSend = await h.evalJs<{ val: string; activeIsInput: boolean; focusCount: number }>(`(() => {
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          return {
            val: inp.value,
            activeIsInput: document.activeElement === inp,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(afterSend.val, '', `${vp.label}: 1-tap Send cleared dictated draft`);
        assert.equal(afterSend.activeIsInput, false, `${vp.label}: Send after unfocused dictation must not focus input`);
        assert.equal(afterSend.focusCount, 0, `${vp.label}: 0 focus events through 1-tap Send`);

        // 2. Pre-focused input + mid-draft caret ('hello |world') -> tapping mic blurs input,
        //    splices at exact caret without re-focusing, and re-dictating appends right after.
        await h.evalJs(`(() => {
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          inp.value = 'hello world';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.focus();
          inp.setSelectionRange(6, 6);
          window.__s2tOmniFocusCount = 0;
        })()`);
        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        await h.evalJs(`(() => {
          const idx = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'quiet' }], 0);
        })()`);
        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        await h.evalJs(`(() => {
          const idx = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'mic' }], 0);
        })()`);
        const caretRes = await h.evalJs<{ val: string; activeIsInput: boolean; focusCount: number }>(`(() => {
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          return {
            val: inp.value,
            activeIsInput: document.activeElement === inp,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(caretRes.val, 'hello quiet mic world', `${vp.label}: mid-draft caret splice + re-dictate append`);
        assert.equal(caretRes.activeIsInput, false, `${vp.label}: pre-focused input blurred on mic tap and stayed blurred`);
        assert.equal(caretRes.focusCount, 0, `${vp.label}: 0 re-focus events on input after mic tap`);

        // 3. Escape cancels while input unfocused (activeElement === mic AND activeElement === document.body).
        await h.evalJs(`document.querySelector('imp-omnibox [data-part="mic"]').focus()`);
        await pressKey('Escape', 'Escape', 27);
        const escMicRes = await h.evalJs<{ rec: string | null; val: string; focusCount: number }>(`(() => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          return {
            rec: mic.getAttribute('data-recording'),
            val: inp.value,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(escMicRes.rec, 'false', `${vp.label}: Escape while mic focused cancels dictation`);
        assert.equal(escMicRes.val, 'hello quiet mic world', `${vp.label}: Escape preserves text`);
        assert.equal(escMicRes.focusCount, 0, `${vp.label}: Escape does not focus input`);

        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        await h.evalJs(`(document.activeElement instanceof HTMLElement) && document.activeElement.blur()`);
        await pressKey('Escape', 'Escape', 27);
        const escBodyRes = await h.evalJs<{ rec: string | null; activeTag: string; focusCount: number }>(`(() => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          return {
            rec: mic.getAttribute('data-recording'),
            activeTag: document.activeElement?.tagName ?? '',
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(escBodyRes.rec, 'false', `${vp.label}: Escape while document.body active cancels dictation`);
        assert.equal(escBodyRes.focusCount, 0, `${vp.label}: Escape from body does not focus input`);

        // 4. Keyboard Enter/Space on mic button keeps focus on mic button (0 focus loss to body, 0 input focus).
        await h.evalJs(`document.querySelector('imp-omnibox [data-part="mic"]').focus()`);
        await pressKey('Enter', 'Enter', 13);
        const afterEnter = await h.evalJs<{ rec: string | null; activeIsMic: boolean; focusCount: number }>(`(() => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          return {
            rec: mic.getAttribute('data-recording'),
            activeIsMic: document.activeElement === mic,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(afterEnter.rec, 'true', `${vp.label}: Enter on mic starts recording`);
        assert.equal(afterEnter.activeIsMic, true, `${vp.label}: Enter keeps focus on mic`);
        assert.equal(afterEnter.focusCount, 0);

        await pressKey(' ', 'Space', 32);
        const afterSpace = await h.evalJs<{ rec: string | null; activeIsMic: boolean; focusCount: number }>(`(() => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          return {
            rec: mic.getAttribute('data-recording'),
            activeIsMic: document.activeElement === mic,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(afterSpace.rec, 'false', `${vp.label}: Space on mic stops recording`);
        assert.equal(afterSpace.activeIsMic, true, `${vp.label}: Space keeps focus on mic`);
        assert.equal(afterSpace.focusCount, 0);

        // 5. Subsequent direct user tap on input focuses normally for keyboard editing.
        await clickCenter('imp-omnibox [data-part="input"]', vp.mobile);
        await h.cdp.send('Input.insertText', { text: '!' });
        await h.evalJs(`new Promise((r) => requestAnimationFrame(r))`);
        const manualEdit = await h.evalJs<{ activeIsInput: boolean; focusCount: number; val: string }>(`(() => {
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          return {
            activeIsInput: document.activeElement === inp,
            focusCount: window.__s2tOmniFocusCount,
            val: inp.value,
          };
        })()`);
        assert.equal(manualEdit.activeIsInput, true, `${vp.label}: direct tap on input focuses normally`);
        assert.ok(manualEdit.focusCount >= 1, `${vp.label}: direct tap triggers normal input focus`);
        assert.ok(manualEdit.val.includes('!'), `${vp.label}: keyboard typing works after tapping input`);

        // 6. Triggering speech2text.toggle from the omnibox `/` palette blurs input & keeps keyboard closed.
        await h.evalJs(`(() => {
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          inp.value = '';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.focus();
        })()`);
        await h.cdp.send('Input.insertText', { text: '/dictate' });
        // Non-empty '/' lazily upgrades omnibox.js and promotes deferred [ui.omnibox] plugins,
        // which can grow the top-anchored popup upward between touchEnd and synthesized click.
        // Wait for the enter animation, plugin assets, async providers, and option rect to settle.
        {
          let lastSig = '';
          let stable = 0;
          let lastDiag = '';
          for (let i = 0; i < 120; i++) {
            const snap = await h.evalJs<{ ready: boolean; sig: string; diag: string }>(`(async () => {
              await new Promise((r) => requestAnimationFrame(r));
              const box = document.querySelector('imp-omnibox');
              const pop = box?.querySelector('.imp-omnibox-popup');
              const list = box?.querySelector('[role="listbox"]');
              const opt = box?.querySelector('[role="option"][data-item-id="cmd:speech2text.toggle"]');
              const opts = Array.from(box?.querySelectorAll('[role="option"]') ?? []).map((o) => o.getAttribute('data-item-id'));
              const provs = (box?.providers ?? []).map((p) => p.id);
              const upgraded = provs.includes('workbench.omnibox.cloud');
              const busy = list?.getAttribute('aria-busy') === 'true';
              const r = opt?.getBoundingClientRect();
              const hit = r && r.width > 0 && r.height > 0
                ? document.elementFromPoint(Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2))
                : null;
              const hitOk = Boolean(opt && hit && opt.contains(hit));
              const ready = Boolean(box?.popupOpen && upgraded && pop?.dataset.state === 'open' && !pop.inert && !busy && hitOk);
              const sig = r ? [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height), provs.length, opts.length].join(':') : '';
              return {
                ready,
                sig,
                diag: JSON.stringify({ val: box?.value, open: box?.popupOpen, state: pop?.dataset.state, upgraded, busy, hitOk, opts, provCount: provs.length }),
              };
            })()`);
            lastDiag = `${snap.diag} inflight=${inflightAssets.size}`;
            if (snap.ready && inflightAssets.size === 0) {
              stable = snap.sig === lastSig ? stable + 1 : 1;
              lastSig = snap.sig;
              if (stable >= 4) break;
            } else {
              stable = 0;
              lastSig = '';
            }
            await new Promise((r) => setTimeout(r, 50));
          }
          if (stable < 4) {
            throw new Error(`Timed out waiting for settled /dictate palette option: ${lastDiag}`);
          }
        }
        await h.evalJs(`window.__s2tOmniFocusCount = 0;`);
        await clickCenter('imp-omnibox [role="option"][data-item-id="cmd:speech2text.toggle"]', vp.mobile);
        const cmdRes = await h.evalJs<{ rec: string | null; activeIsInput: boolean; activeIsMic: boolean; focusCount: number }>(`(async () => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          for (let i = 0; i < 40; i++) {
            if (mic.getAttribute('data-recording') === 'true') break;
            await new Promise((r) => setTimeout(r, 20));
          }
          return {
            rec: mic.getAttribute('data-recording'),
            activeIsInput: document.activeElement === inp,
            activeIsMic: document.activeElement === mic,
            focusCount: window.__s2tOmniFocusCount,
          };
        })()`);
        assert.equal(cmdRes.rec, 'true', `${vp.label}: /dictate palette command starts recording`);
        assert.equal(cmdRes.activeIsInput, false, `${vp.label}: /dictate blurs input`);
        assert.equal(cmdRes.activeIsMic, true, `${vp.label}: /dictate hands focus to mic`);
        assert.equal(cmdRes.focusCount, 0, `${vp.label}: /dictate does not re-focus input`);
        await pressKey('Escape', 'Escape', 27);

        // 7. MediaRecorder /api/transcribe fallback completion does not focus input (and preserves caret).
        transcribePayload = `fallback ${vp.label}`;
        transcribeCalls = 0;
        await h.evalJs(`(() => {
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          inp.value = 'prefix suffix';
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.focus();
          inp.setSelectionRange(7, 7);
          window.__s2tOmniFocusCount = 0;
        })()`);
        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        await h.evalJs(`(async () => {
          const idx = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechError(idx, 'network');
          for (let i = 0; i < 60; i++) {
            if (window.__fakeMediaRecorders.length > 0 && window.__fakeMediaRecorders.at(-1).state === 'recording') return;
            await new Promise((r) => setTimeout(r, 25));
          }
          throw new Error('Timed out waiting for MediaRecorder fallback to start');
        })()`);
        await clickCenter('imp-omnibox [data-part="mic"]', vp.mobile);
        const mrRes = await h.evalJs<{ val: string; activeIsInput: boolean; focusCount: number; busy: string | null }>(`(async () => {
          const mic = document.querySelector('imp-omnibox [data-part="mic"]');
          const inp = document.querySelector('imp-omnibox [data-part="input"]');
          for (let i = 0; i < 80; i++) {
            if (inp.value.includes('fallback') && mic.getAttribute('data-busy') === 'false') break;
            await new Promise((r) => setTimeout(r, 25));
          }
          return {
            val: inp.value,
            activeIsInput: document.activeElement === inp,
            focusCount: window.__s2tOmniFocusCount,
            busy: mic.getAttribute('data-busy'),
          };
        })()`);
        assert.equal(transcribeCalls, 1, `${vp.label}: POST /api/transcribe executed`);
        assert.equal(mrRes.val, `prefix fallback ${vp.label} suffix`, `${vp.label}: MediaRecorder spliced at pre-focused caret`);
        assert.equal(mrRes.busy, 'false');
        assert.equal(mrRes.activeIsInput, false, `${vp.label}: MediaRecorder completion must not focus input`);
        assert.equal(mrRes.focusCount, 0, `${vp.label}: 0 input focus events during MediaRecorder fallback`);

        // 8. Feedback modal Summary vs. Details active-field preservation without focusing either input + unfocused Escape.
        await openFeedback();
        await h.evalJs(`(() => {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const sum = dlg.querySelector('imp-input[aria-label="Summary"] input');
          const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
          window.__s2tFbFocus = { sum: 0, det: 0 };
          sum.addEventListener('focus', () => { window.__s2tFbFocus.sum += 1; });
          det.addEventListener('focus', () => { window.__s2tFbFocus.det += 1; });
          det.value = 'alpha omega';
          det.dispatchEvent(new Event('input', { bubbles: true }));
          det.focus();
          det.setSelectionRange(6, 6);
          window.__s2tFbFocus = { sum: 0, det: 0 };
        })()`);
        await clickCenter('#workbench-feedback-dialog [data-part="mic"]', vp.mobile);
        await h.evalJs(`(() => {
          const idx = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx, [{ isFinal: true, transcript: 'middle' }], 0);
        })()`);
        const fbRes1 = await h.evalJs<{
          sumVal: string; detVal: string; activeIsSum: boolean; activeIsDet: boolean;
          sumFocus: number; detFocus: number; rec: string | null;
        }>(`(() => {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const sum = dlg.querySelector('imp-input[aria-label="Summary"] input');
          const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
          const mic = dlg.querySelector('[data-part="mic"]');
          return {
            sumVal: sum.value,
            detVal: det.value,
            activeIsSum: document.activeElement === sum,
            activeIsDet: document.activeElement === det,
            sumFocus: window.__s2tFbFocus.sum,
            detFocus: window.__s2tFbFocus.det,
            rec: mic.getAttribute('data-recording'),
          };
        })()`);
        assert.equal(fbRes1.sumVal, '', `${vp.label}: Feedback Summary untouched when Details was active`);
        assert.equal(fbRes1.detVal, 'alpha middle omega', `${vp.label}: Feedback Details spliced at remembered caret`);
        assert.equal(fbRes1.activeIsSum, false, `${vp.label}: Feedback Summary not focused`);
        assert.equal(fbRes1.activeIsDet, false, `${vp.label}: Feedback Details blurred on mic tap`);
        assert.equal(fbRes1.sumFocus, 0, `${vp.label}: 0 focus events on Feedback Summary`);
        assert.equal(fbRes1.detFocus, 0, `${vp.label}: 0 focus events on Feedback Details`);
        assert.equal(fbRes1.rec, 'true');

        // Unfocused Escape in Feedback cancels dictation without closing modal or focusing either input.
        await pressKey('Escape', 'Escape', 27);
        const fbEsc = await h.evalJs<{ open: boolean; rec: string | null; sumFocus: number; detFocus: number }>(`(() => {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          return {
            open: Boolean(dlg.open),
            rec: dlg.querySelector('[data-part="mic"]').getAttribute('data-recording'),
            sumFocus: window.__s2tFbFocus.sum,
            detFocus: window.__s2tFbFocus.det,
          };
        })()`);
        assert.equal(fbEsc.open, true, `${vp.label}: Escape cancels Feedback dictation without closing modal`);
        assert.equal(fbEsc.rec, 'false', `${vp.label}: Feedback dictation stopped on unfocused Escape`);
        assert.equal(fbEsc.sumFocus, 0);
        assert.equal(fbEsc.detFocus, 0);

        // Close Feedback dialog cleanly.
        await pressKey('Escape', 'Escape', 27);
      }

      assert.deepEqual(h.pageErrors, [], `unexpected page errors: ${h.pageErrors.join('; ')}`);
      assert.deepEqual(consoleErrors, [], `unexpected console errors: ${consoleErrors.join('; ')}`);
    } finally {
      offFetch();
      offConsole();
      offReqSent();
      offReqDone();
      offReqFail();
      await h.cdp.send('Fetch.disable').catch(() => {});
      if (noSwId) {
        await h.cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: noSwId }).catch(() => {});
      }
    }
  });

  it('task-449: live streaming skips duplicate/split dispatches, reuses plain-text DOM, debounces drafts, auto-scrolls overflow unfocused, flushes on stop & recovers from transient network errors', async () => {
    // Clear persisted omnibox drafts from earlier tests after pagehide so async IDB
    // hydration cannot restore a stale draft once Send clears the unfocused input.
    await h.cdp.send('Page.navigate', { url: 'about:blank' });
    for (let i = 0; i < 60; i++) {
      const href = await h.evalJs<string>('location.href').catch(() => '');
      if (href === 'about:blank') break;
      await new Promise((r) => setTimeout(r, 25));
    }
    await h.cdp.send('Storage.clearDataForOrigin', { origin: h.baseUrl, storageTypes: 'local_storage,indexeddb' });
    h.pageErrors.length = 0;
    const noSwScript = await h.cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: 'try { delete window.SharedWorker; } catch {}',
    });
    const noSwId = String(noSwScript['identifier'] ?? '');

    let transcribeCalls = 0;
    const offFetch = h.cdp.on('Fetch.requestPaused', (params) => {
      const requestId = String(params['requestId'] ?? '');
      const req = params['request'] as { url?: string; method?: string } | undefined;
      const url = req?.url ?? '';
      const method = (req?.method ?? 'GET').toUpperCase();
      if (url.includes('/api/transcribe/status') && method === 'GET') {
        const body = Buffer.from(JSON.stringify({ enabled: true, provider: 'server', max_duration_secs: 60 })).toString('base64');
        void h.cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body,
        }).catch(() => {});
        return;
      }
      if (url.includes('/api/transcribe') && method === 'POST') {
        transcribeCalls += 1;
        const body = Buffer.from(JSON.stringify({ text: 'batch once' })).toString('base64');
        void h.cdp.send('Fetch.fulfillRequest', {
          requestId,
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body,
        }).catch(() => {});
        return;
      }
      void h.cdp.send('Fetch.continueRequest', { requestId }).catch(() => {});
    });

    try {
      await h.cdp.send('Fetch.enable', {
        patterns: [{ urlPattern: '*/api/transcribe*', requestStage: 'Request' }],
      });
      await h.cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/` });
      await h.waitMicReady();
      await h.evalJs(`(async () => {
        for (let i = 0; i < 120; i++) {
          const w = document.querySelector('[data-widget="workbench.omnibox"]');
          if (window.__impWorkbench?.pluginsSettled?.peek() && w?.dataset.composerMode === 'compose') {
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return;
          }
          await new Promise((r) => setTimeout(r, 30));
        }
      })()`);

      const res = await h.evalJs<{
        inputAfterCombined: number;
        inputAfterDup: number;
        reusedPlainTextNode: boolean;
        storageWritesDuringBurst: number;
        storageWritesAfterPagehide: number;
        storedDraftAfterPagehide: string;
        overflowScrollHeight: number;
        overflowClientHeight: number;
        overflowScrollTop: number;
        focusCalls: number;
        activeIsInput: boolean;
        valAfterManualFlush: string;
        valAfterGhost: string;
        valAfterSendGhost: string;
        speechCountAfterTransient: number;
        valAfterRecovery: string;
      }>(`(async () => {
        const box = document.querySelector('imp-omnibox');
        const mic = box.querySelector('[data-part="mic"]');
        const send = box.querySelector('[data-part="send"]');
        const inp = box.querySelector('[data-part="input"]');
        inp.value = '';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => requestAnimationFrame(r));

        let focusCalls = 0;
        inp.addEventListener('focus', () => { focusCalls += 1; });
        let inputEvents = 0;
        inp.addEventListener('input', () => { inputEvents += 1; });

        const origSetItem = Storage.prototype.setItem;
        let draftWrites = 0;
        Storage.prototype.setItem = function(k, v) {
          if (k === 'imp.omnibox.drafts.v2') draftWrites += 1;
          return origSetItem.call(this, k, v);
        };
        try {
          // 1. Start unfocused; emit combined finText + intmText -> 1 input event & 0 sync localStorage writes.
          mic.click();
          const idx0 = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx0, [
            { isFinal: true, transcript: 'alpha' },
            { isFinal: false, transcript: 'beta' },
          ], 0);
          const inputAfterCombined = inputEvents;
          const p0 = inp.firstChild;
          const tn0 = p0?.firstChild;

          // 2. Duplicate confidence-only interim -> 0 extra input events & plain text node preserved.
          window.__emitSpeechResult(idx0, [
            { isFinal: true, transcript: 'alpha' },
            { isFinal: false, transcript: 'beta' },
          ], 0);
          const inputAfterDup = inputEvents;

          // 3. Overflowing multi-line dictation keeps live tail scrolled into view without focusing input.
          const longChunk = Array.from({ length: 40 }, (_, i) => 'word' + i + ' streaming voice line').join(' ');
          window.__emitSpeechResult(idx0, [
            { isFinal: true, transcript: 'alpha' },
            { isFinal: false, transcript: longChunk },
          ], 0);
          const reusedPlainTextNode = inp.firstChild === p0 && inp.firstChild?.firstChild === tn0;
          const storageWritesDuringBurst = draftWrites;
          const overflowScrollHeight = inp.scrollHeight;
          const overflowClientHeight = inp.clientHeight;
          const overflowScrollTop = inp.scrollTop;
          const activeIsInput = document.activeElement === inp;

          // 4. Manual stop flushes trailing final word until onend, then blocks ghosts.
          mic.click();
          window.__emitSpeechResult(idx0, [
            { isFinal: true, transcript: 'alpha' },
            { isFinal: true, transcript: longChunk + ' finale' },
          ], 0);
          const valAfterManualFlush = inp.value;
          window.__emitSpeechEnd(idx0);
          window.__emitSpeechResult(idx0, [
            { isFinal: true, transcript: 'alpha' },
            { isFinal: true, transcript: longChunk + ' finale' },
            { isFinal: true, transcript: 'ghost' },
          ], 2);
          const valAfterGhost = inp.value;

          // 5. Send while recording still cuts off synchronously (0 post-send ghost bleed).
          mic.click();
          const idx1 = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx1, [{ isFinal: false, transcript: 'ready' }], 0);
          send.click();
          for (let i = 0; i < 60; i++) {
            if (inp.value === '') break;
            await new Promise((r) => setTimeout(r, 25));
          }
          window.__emitSpeechResult(idx1, [{ isFinal: true, transcript: 'ready post-send-ghost' }], 0);
          const valAfterSendGhost = inp.value;

          // 6. Transient network error falls back to MediaRecorder once, then next tap retries Web Speech.
          const countBeforeTransient = window.__fakeSpeechInstances.length;
          mic.click();
          const idx2 = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechError(idx2, 'network');
          for (let i = 0; i < 60; i++) {
            if (window.__fakeMediaRecorders.length > 0 && window.__fakeMediaRecorders.at(-1).state === 'recording') break;
            await new Promise((r) => setTimeout(r, 20));
          }
          mic.click(); // stop MediaRecorder -> /api/transcribe
          for (let i = 0; i < 60; i++) {
            if (inp.value.includes('batch once') && mic.getAttribute('data-busy') === 'false') break;
            await new Promise((r) => setTimeout(r, 20));
          }
          // Next tap retries streaming Web Speech (new SpeechRecognition instance created).
          mic.click();
          const speechCountAfterTransient = window.__fakeSpeechInstances.length - countBeforeTransient;
          const idx3 = window.__fakeSpeechInstances.length - 1;
          window.__emitSpeechResult(idx3, [{ isFinal: true, transcript: 'live recovered' }], 0);
          const valAfterRecovery = inp.value;
          mic.click();
          window.__emitSpeechEnd(idx3);

          // 7. pagehide flushes debounced draft synchronously to localStorage.
          const writesBeforePagehide = draftWrites;
          window.dispatchEvent(new Event('pagehide'));
          const storageWritesAfterPagehide = draftWrites - writesBeforePagehide;
          const storedMap = JSON.parse(localStorage.getItem('imp.omnibox.drafts.v2') || '{}');
          const storedDraftAfterPagehide = Object.values(storedMap).find((v) => typeof v === 'string' && v.includes('live recovered')) || '';

          return {
            inputAfterCombined,
            inputAfterDup,
            reusedPlainTextNode,
            storageWritesDuringBurst,
            storageWritesAfterPagehide,
            storedDraftAfterPagehide,
            overflowScrollHeight,
            overflowClientHeight,
            overflowScrollTop,
            focusCalls,
            activeIsInput,
            valAfterManualFlush,
            valAfterGhost,
            valAfterSendGhost,
            speechCountAfterTransient,
            valAfterRecovery,
          };
        } finally {
          Storage.prototype.setItem = origSetItem;
        }
      })()`);

      assert.equal(res.inputAfterCombined, 1, 'combined finText + intmText dispatches one input event');
      assert.equal(res.inputAfterDup, 1, 'duplicate confidence-only interim dispatches zero input events');
      assert.equal(res.reusedPlainTextNode, true, 'plain-text fast path reuses <p> and Text node in place');
      assert.equal(res.storageWritesDuringBurst, 0, 'rapid interim streaming performs 0 sync localStorage writes');
      assert.equal(res.storageWritesAfterPagehide, 1, 'pagehide flushes debounced draft synchronously');
      assert.ok(res.storedDraftAfterPagehide.includes('live recovered'), 'flushed draft contains latest streamed text');
      assert.ok(res.overflowScrollHeight > res.overflowClientHeight, 'multi-line dictation overflows input');
      assert.ok(
        res.overflowScrollHeight - res.overflowClientHeight - res.overflowScrollTop <= 2,
        `overflowing unfocused input must auto-scroll tail into view (scrollTop=${res.overflowScrollTop}, max=${res.overflowScrollHeight - res.overflowClientHeight})`,
      );
      assert.equal(res.focusCalls, 0, 'overflow auto-scroll and streaming never focus input');
      assert.equal(res.activeIsInput, false, 'input stays unfocused');
      assert.ok(res.valAfterManualFlush.endsWith('finale'), 'manual stop flushes trailing words before onend');
      assert.equal(res.valAfterGhost, res.valAfterManualFlush, 'results after onend are ignored');
      assert.equal(res.valAfterSendGhost, '', 'Send cuts off Web Speech synchronously with zero ghost bleed');
      assert.equal(transcribeCalls, 1, 'transient network error used MediaRecorder fallback for that attempt');
      assert.equal(res.speechCountAfterTransient, 2, 'next tap after transient network error retries Web Speech');
      assert.equal(res.valAfterRecovery, 'batch once live recovered');
      assert.deepEqual(h.pageErrors, [], `unexpected page errors: ${h.pageErrors.join('; ')}`);
    } finally {
      offFetch();
      await h.cdp.send('Fetch.disable').catch(() => {});
      if (noSwId) {
        await h.cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: noSwId }).catch(() => {});
      }
    }
  });
});
