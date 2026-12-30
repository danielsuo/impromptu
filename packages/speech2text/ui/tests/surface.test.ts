// Unit tests for the shared DictationTarget registry, syncSendActionButton,
// attachSpeech2TextSurface, and mountSpeech2Text / registerWorkbenchPlugin.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') {
  g['HTMLElement'] = class HTMLElement {};
}
if (typeof g['Element'] === 'undefined') {
  g['Element'] = g['HTMLElement'];
}

const [{ signal }, helpers, s2t] = await Promise.all([
  import('@imp/core/reactive'),
  import('@imp/components/omnibox_helpers'),
  import('../index.ts'),
]);

interface ListenerEntry {
  readonly fn: (ev: Record<string, unknown>) => void;
  readonly capture: boolean;
  readonly once: boolean;
}

class FakeTarget {
  private readonly listeners = new Map<string, ListenerEntry[]>();

  addEventListener(
    type: string,
    fn: (ev: Record<string, unknown>) => void,
    opts?: boolean | { readonly capture?: boolean; readonly once?: boolean; readonly signal?: AbortSignal },
  ): void {
    const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
    const once = typeof opts === 'object' && Boolean(opts?.once);
    const sig = typeof opts === 'object' ? opts?.signal : undefined;
    if (sig?.aborted) return;
    const entry: ListenerEntry = { fn, capture, once };
    const list = this.listeners.get(type) ?? [];
    list.push(entry);
    this.listeners.set(type, list);
    sig?.addEventListener('abort', () => this.removeEntry(type, entry), { once: true });
  }

  removeEventListener(type: string, fn: (ev: Record<string, unknown>) => void): void {
    const list = this.listeners.get(type);
    if (!list) return;
    this.listeners.set(type, list.filter((e) => e.fn !== fn));
  }

  private removeEntry(type: string, entry: ListenerEntry): void {
    const list = this.listeners.get(type);
    if (!list) return;
    const idx = list.indexOf(entry);
    if (idx >= 0) list.splice(idx, 1);
  }

  listenerCount(type: string): number {
    return this.listeners.get(type)?.length ?? 0;
  }

  emit(type: string, init: Record<string, unknown> = {}): Record<string, unknown> {
    let stopped = false;
    const ev: Record<string, unknown> = {
      type,
      target: this,
      defaultPrevented: false,
      detail: 0,
      shiftKey: false,
      metaKey: false,
      ctrlKey: false,
      altKey: false,
      preventDefault() { ev['defaultPrevented'] = true; },
      stopPropagation() { ev['stoppedPropagation'] = true; },
      stopImmediatePropagation() { stopped = true; },
      ...init,
    };
    const list = [...(this.listeners.get(type) ?? [])];
    for (const entry of list) {
      if (stopped) break;
      if (entry.once) this.removeEntry(type, entry);
      entry.fn(ev);
    }
    return ev;
  }

  dispatchEvent(ev: Event): boolean {
    const rec = this.emit(ev.type, {
      detail: 'detail' in ev ? (ev as CustomEvent).detail : 0,
    });
    return !rec['defaultPrevented'];
  }
}

class FakeEl extends FakeTarget {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly children: FakeEl[] = [];
  readonly dataset: Record<string, string> = {};
  private readonly attrs = new Map<string, string>();
  parentElement: FakeEl | null = null;
  className = '';
  type = '';
  title = '';
  textContent = '';
  hidden = false;
  inert = false;
  name = '';
  size = '';
  value = '';
  selectionStart: number | null = 0;
  selectionEnd: number | null = 0;
  focusCalls = 0;
  blurCalls = 0;
  scrollHeight = 0;
  clientHeight = 0;
  scrollTop = 0;

  constructor(tag: string, doc: FakeDoc) {
    super();
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }

  get disabled(): boolean {
    return this.attrs.has('disabled');
  }
  set disabled(v: boolean) {
    if (v) this.attrs.set('disabled', '');
    else this.attrs.delete('disabled');
  }

  getAttribute(k: string): string | null {
    return this.attrs.get(k) ?? null;
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
  }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
  }
  hasAttribute(k: string): boolean {
    return this.attrs.has(k);
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.attrs.has(k);
    if (next) this.attrs.set(k, '');
    else this.attrs.delete(k);
    return next;
  }

  appendChild(child: FakeEl): FakeEl {
    child.remove();
    child.parentElement = this;
    this.children.push(child);
    return child;
  }

  insertBefore(child: FakeEl, ref: FakeEl | null): FakeEl {
    child.remove();
    child.parentElement = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx < 0) this.children.push(child);
    else this.children.splice(idx, 0, child);
    return child;
  }

  remove(): void {
    if (!this.parentElement) return;
    const idx = this.parentElement.children.indexOf(this);
    if (idx >= 0) this.parentElement.children.splice(idx, 1);
    this.parentElement = null;
  }

  contains(node: unknown): boolean {
    if (node === this) return true;
    return this.children.some((c) => c.contains(node));
  }

  closest(sel: string): FakeEl | null {
    if (sel.startsWith('.')) {
      const cls = sel.slice(1);
      for (let cur: FakeEl | null = this; cur; cur = cur.parentElement) {
        if (cur.className.split(/\s+/).includes(cls)) return cur;
      }
    }
    return null;
  }

  querySelector(sel: string): FakeEl | null {
    const partMatch = /^\[data-part="([^"]+)"\]$/.exec(sel);
    const match = (el: FakeEl): boolean => {
      if (partMatch) return el.dataset['part'] === partMatch[1];
      if (sel.startsWith('.')) return el.className.split(/\s+/).includes(sel.slice(1));
      return el.tagName === sel.toUpperCase();
    };
    for (const c of this.children) {
      if (match(c)) return c;
      const hit = c.querySelector(sel);
      if (hit) return hit;
    }
    return null;
  }

  setSelectionRange(start: number, end: number): void {
    this.selectionStart = start;
    this.selectionEnd = end;
  }

  focus(): void {
    this.focusCalls += 1;
    this.ownerDocument.activeElement = this;
    this.emit('focus');
  }

  blur(): void {
    this.blurCalls += 1;
    if (this.ownerDocument.activeElement === this) {
      this.ownerDocument.activeElement = this.ownerDocument.body;
    }
    this.emit('blur');
  }

  click(): void {
    this.emit('click', { detail: 0 });
  }

  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number } {
    return { left: 0, top: 0, right: 44, bottom: 44, width: 44, height: 44 };
  }
}

class FakeDoc extends FakeTarget {
  readonly defaultView = new FakeTarget();
  readonly body: FakeEl;
  readonly documentElement: FakeEl;
  activeElement: FakeEl | null = null;

  constructor() {
    super();
    this.documentElement = new FakeEl('html', this);
    this.body = new FakeEl('body', this);
    this.activeElement = this.body;
  }

  createElement(tag: string): FakeEl {
    return new FakeEl(tag, this);
  }
}

class FakeSpeechRec {
  lang = '';
  continuous = false;
  interimResults = false;
  onresult: ((ev: { resultIndex: number; results: Array<{ isFinal: boolean; length: number; 0: { transcript: string } }> }) => void) | null = null;
  onerror: ((ev: { error: string }) => void) | null = null;
  onend: (() => void) | null = null;
  started = false;
  stopped = false;
  aborted = false;
  start(): void { this.started = true; }
  stop(): void { this.stopped = true; }
  abort(): void { this.aborted = true; }
  emitResult(items: Array<{ isFinal: boolean; transcript: string }>): void {
    this.onresult?.({
      resultIndex: 0,
      results: items.map((it) => ({ isFinal: it.isFinal, length: 1, 0: { transcript: it.transcript } })),
    });
  }
}

function makeComposer(doc: FakeDoc) {
  const root = doc.createElement('div');
  const actions = doc.createElement('div');
  actions.dataset['part'] = 'actions';
  const cancel = doc.createElement('imp-button');
  cancel.dataset['part'] = 'cancel';
  const send = doc.createElement('imp-button');
  send.dataset['part'] = 'send';
  const sendIcon = doc.createElement('imp-icon');
  sendIcon.name = helpers.OMNIBOX_SEND_ICON;
  send.appendChild(sendIcon);
  actions.appendChild(cancel);
  actions.appendChild(send);
  const meta = doc.createElement('div');
  meta.hidden = true;
  const summary = doc.createElement('input');
  const details = doc.createElement('textarea');
  root.appendChild(summary);
  root.appendChild(details);
  root.appendChild(meta);
  root.appendChild(actions);
  return { root, actions, cancel, send, sendIcon, meta, summary, details };
}

function makeOmnibox(doc: FakeDoc) {
  const wrap = doc.createElement('div');
  wrap.className = 'imp-wb-omnibox';
  const box = doc.createElement('imp-omnibox') as FakeEl & { inputElement: FakeEl };
  const bar = doc.createElement('div');
  bar.dataset['part'] = 'bar';
  const inp = doc.createElement('div');
  inp.dataset['part'] = 'input';
  const actions = doc.createElement('div');
  actions.dataset['part'] = 'actions';
  const send = doc.createElement('button');
  send.dataset['part'] = 'send';
  actions.appendChild(send);
  bar.appendChild(inp);
  bar.appendChild(actions);
  box.appendChild(bar);
  box.inputElement = inp;
  const meta = doc.createElement('div');
  meta.className = 'imp-wb-omnibox-meta';
  meta.hidden = true;
  wrap.appendChild(box);
  wrap.appendChild(meta);
  return { wrap, box, inp, actions, send, meta };
}

describe('shared dictation target hook & speech2text surface', () => {
  it('syncSendActionButton and syncOmniboxActionButton share canonical arrow-up/x icons and data-ready', () => {
    const doc = new FakeDoc();
    const btn = doc.createElement('button');
    const icon = doc.createElement('imp-icon');
    icon.name = 'send';
    btn.appendChild(icon);

    assert.equal(helpers.OMNIBOX_SEND_ICON, 'arrow-up');
    assert.equal(helpers.OMNIBOX_CANCEL_ICON, 'x');

    helpers.syncSendActionButton(btn as unknown as HTMLButtonElement, true);
    assert.equal(icon.name, 'arrow-up');
    assert.equal(btn.disabled, true);
    assert.equal(btn.hasAttribute('data-ready'), false);

    helpers.syncSendActionButton(btn as unknown as HTMLButtonElement, false);
    assert.equal(btn.disabled, false);
    assert.equal(btn.hasAttribute('data-ready'), true);

    helpers.syncOmniboxActionButton(btn as unknown as HTMLButtonElement, true, true, true);
    assert.equal(icon.name, 'x');
    assert.equal(btn.disabled, false);
    assert.equal(btn.hasAttribute('data-ready'), false);
    assert.equal(btn.getAttribute('aria-label'), 'Clear search');

    helpers.syncOmniboxActionButton(btn as unknown as HTMLButtonElement, false, false, true);
    assert.equal(icon.name, 'arrow-up');
    assert.equal(btn.disabled, true);
    assert.equal(btn.hasAttribute('data-ready'), false);
    assert.equal(btn.getAttribute('aria-label'), 'Send');
  });

  it('registerDictationTarget and observeDictationTargets bind once in either order and clean up on abort', () => {
    const doc = new FakeDoc() as unknown as Document;
    const targetA = { root: {} as HTMLElement, insertBefore: {} as HTMLElement, inputs: [] };
    const targetB = { root: {} as HTMLElement, insertBefore: {} as HTMLElement, inputs: [] };
    const acA = new AbortController();
    const acB = new AbortController();
    const acObs = new AbortController();

    const regA = helpers.registerDictationTarget(doc, targetA, acA.signal);
    assert.equal(regA.cancelActive(), false, 'no observer returns false');

    const events: string[] = [];
    let activeA = true;
    const stopObs = helpers.observeDictationTargets(
      doc,
      (t) => {
        const tag = t === targetA ? 'A' : 'B';
        events.push(`bind:${tag}`);
        return {
          cancelActive: () => {
            if (tag === 'A' && activeA) {
              activeA = false;
              events.push('cancel:A');
              return true;
            }
            return false;
          },
          destroy: () => { events.push(`destroy:${tag}`); },
        };
      },
      acObs.signal,
    );
    const regB = helpers.registerDictationTarget(doc, targetB, acB.signal);
    assert.deepEqual(events, ['bind:A', 'bind:B']);
    assert.equal(regA.cancelActive(), true);
    assert.equal(regA.cancelActive(), false);
    assert.equal(regB.cancelActive(), false);

    acA.abort();
    regA.dispose();
    assert.deepEqual(events, ['bind:A', 'bind:B', 'cancel:A', 'destroy:A']);

    acObs.abort();
    stopObs();
    assert.deepEqual(events, ['bind:A', 'bind:B', 'cancel:A', 'destroy:A', 'destroy:B']);

    // Pre-aborted registration is a no-op.
    const pre = new AbortController();
    pre.abort();
    const regPre = helpers.registerDictationTarget(doc, targetA, pre.signal);
    assert.equal(regPre.cancelActive(), false);
    regPre.dispose();
  });

  it('attachSpeech2TextSurface tracks multi-field focus, ignores nested imp-close, cancels cleanly, and tears down', () => {
    const doc = new FakeDoc();
    const fb = makeComposer(doc);
    fb.summary.value = 'Draft';
    fb.summary.setSelectionRange(5, 5);
    fb.details.value = 'Draft';
    fb.details.setSelectionRange(5, 5);

    const recs: FakeSpeechRec[] = [];
    class Rec extends FakeSpeechRec {
      constructor() { super(); recs.push(this); }
    }
    const activeChanges: boolean[] = [];
    const errors: string[] = [];

    const handle = s2t.attachSpeech2TextSurface(
      {
        root: fb.root as unknown as HTMLElement,
        insertBefore: fb.send as unknown as HTMLElement,
        statusContainer: fb.meta as unknown as HTMLElement,
        inputs: [fb.summary, fb.details] as unknown as HTMLInputElement[],
        handleEscape: false,
        onActiveChange: (a) => activeChanges.push(a),
      },
      {
        initialConfig: s2t.DEFAULT_SPEECH2TEXT_CONFIG,
        env: { speechRecognitionCtor: Rec, isCoarsePointer: true },
        onError: (m) => errors.push(m),
      },
    );
    assert.ok(handle);
    assert.deepEqual(
      fb.actions.children.map((c) => c.dataset['part']),
      ['cancel', 'mic', 'send'],
    );
    assert.equal(doc.defaultView.listenerCount('keydown'), 0, 'handleEscape: false delegates Escape to host');

    const mic = handle.micButton as unknown as FakeEl;
    const micIcon = mic.querySelector('imp-icon')!;
    assert.equal(micIcon.name, 'mic');
    assert.equal(micIcon.size, 'md');
    assert.equal(mic.getAttribute('aria-label'), 'Dictate');
    assert.equal(mic.getAttribute('aria-pressed'), 'false');
    assert.equal(fb.meta.hidden, true);

    // Start dictation -> defaults to Summary, preserves existing 'Draft'.
    mic.click();
    assert.equal(recs.length, 1);
    assert.equal(micIcon.name, 'square');
    assert.equal(mic.getAttribute('aria-label'), 'Stop dictation');
    assert.equal(mic.getAttribute('aria-pressed'), 'true');
    assert.equal(fb.root.hasAttribute('data-dictating'), true);
    assert.equal(fb.meta.hidden, false);
    assert.equal(handle.statusEl.textContent, 'Listening…');
    assert.deepEqual(activeChanges, [true]);

    recs[0]!.emitResult([{ isFinal: false, transcript: 'one' }]);
    assert.equal(fb.summary.value, 'Draft one');

    // Nested popover imp-close and nested button imp-action must NOT stop dictation.
    const nested = doc.createElement('imp-popover');
    fb.root.emit('imp-close', { target: nested });
    fb.root.emit('imp-action', { target: fb.send, detail: { id: 'submit' } });
    assert.equal(handle.controller.isActive(), true);

    // Switch focus to Details mid-stream -> detaches interim and appends only new words.
    fb.details.focus();
    recs[0]!.emitResult([{ isFinal: true, transcript: 'one two' }]);
    assert.equal(fb.summary.value, 'Draft one');
    assert.equal(fb.details.value, 'Draft two');

    // Even when document.activeElement moves without a focus event (unfocused window),
    // the next result tracks the newly active field and detaches prior interim spans.
    recs[0]!.emitResult([
      { isFinal: true, transcript: 'one two' },
      { isFinal: false, transcript: 'tail' },
    ]);
    assert.equal(fb.details.value, 'Draft two tail');
    fb.summary.value = 'Draft two tail';
    fb.summary.setSelectionRange(fb.summary.value.length, fb.summary.value.length);
    doc.activeElement = fb.summary;
    recs[0]!.emitResult([
      { isFinal: true, transcript: 'one two' },
      { isFinal: true, transcript: 'tail next' },
    ]);
    assert.equal(fb.details.value, 'Draft two tail');
    assert.equal(fb.summary.value, 'Draft two tail next');
    fb.summary.value = 'Draft one';
    fb.summary.setSelectionRange(fb.summary.value.length, fb.summary.value.length);
    fb.details.value = 'Draft two';
    fb.details.setSelectionRange(fb.details.value.length, fb.details.value.length);
    fb.details.focus();

    // cancelActive() aborts recording without clearing either field and ignores late ghost results.
    assert.equal(handle.cancelActive(), true);
    assert.equal(handle.cancelActive(), false);
    assert.equal(recs[0]!.aborted, true);
    recs[0]!.emitResult([{ isFinal: true, transcript: 'ghost' }]);
    assert.equal(fb.summary.value, 'Draft one');
    assert.equal(fb.details.value, 'Draft two');
    assert.equal(micIcon.name, 'mic');
    assert.equal(fb.root.hasAttribute('data-dictating'), false);
    assert.equal(fb.meta.hidden, true);
    assert.deepEqual(activeChanges, [true, false]);

    // Clicking mic after Details was focused keeps targeting Details WITHOUT re-focusing it.
    const detailsFocusBefore = fb.details.focusCalls;
    doc.activeElement = mic;
    mic.click();
    assert.equal(doc.activeElement, mic);
    assert.equal(fb.details.focusCalls, detailsFocusBefore);
    recs[1]!.emitResult([{ isFinal: true, transcript: 'three' }]);
    assert.equal(fb.details.value, 'Draft two three');
    assert.equal(fb.details.focusCalls, detailsFocusBefore);

    // Root imp-before-submit stops synchronously; root imp-close cancels.
    fb.root.emit('imp-before-submit');
    assert.equal(recs[1]!.stopped, true);
    assert.equal(handle.controller.isActive(), false);

    mic.click();
    fb.root.emit('imp-close');
    assert.equal(recs[2]!.aborted, true);
    assert.equal(handle.controller.isActive(), false);

    // Error triggers onError callback and keeps status container hidden.
    mic.click();
    recs[3]!.onerror?.({ error: 'not-allowed' });
    assert.equal(errors.length, 1);
    assert.match(errors[0]!, /allow microphone access/i);
    assert.equal(fb.meta.hidden, true);

    // destroy() aborts active recording, removes mic/status, and clears listeners.
    mic.click();
    handle.destroy();
    assert.equal(recs[4]!.aborted, true);
    assert.deepEqual(fb.actions.children.map((c) => c.dataset['part']), ['cancel', 'send']);
    assert.equal(fb.meta.children.length, 0);
    assert.equal(fb.meta.hidden, true);
    assert.equal(fb.root.hasAttribute('data-dictating'), false);
    assert.equal(activeChanges.at(-1), false);
    assert.equal(doc.listenerCount('selectionchange'), 0);
    assert.equal(doc.defaultView.listenerCount('pagehide'), 0);
  });

  it('registerWorkbenchPlugin enforces mutual exclusion, hot-disable, command routing, and returns cleanup', () => {
    const prevSr = g['SpeechRecognition'];
    const recs: FakeSpeechRec[] = [];
    class Rec extends FakeSpeechRec {
      constructor() { super(); recs.push(this); }
    }
    g['SpeechRecognition'] = Rec;
    try {
      const doc = new FakeDoc();
      const om = makeOmnibox(doc);
      const fb = makeComposer(doc);
      const settingsSnapshot = signal<unknown>({ plugins: { speech2text: { enabled: true } } });
      const disabledPlugins = signal<readonly string[]>([]);
      const thread = signal('t1');
      let registeredRun: (() => unknown) | null = null;
      let unregistered = false;

      // Register Feedback target BEFORE speech2text mounts to verify late-mount binding.
      const fbAc = new AbortController();
      const fbReg = helpers.registerDictationTarget(
        doc as unknown as Document,
        {
          root: fb.root as unknown as HTMLElement,
          insertBefore: fb.send as unknown as HTMLElement,
          statusContainer: fb.meta as unknown as HTMLElement,
          inputs: [fb.summary, fb.details] as unknown as HTMLInputElement[],
          handleEscape: false,
        },
        fbAc.signal,
      );

      const cleanup = s2t.registerWorkbenchPlugin({
        omnibox: { element: om.box as never, root: om.wrap as unknown as HTMLElement },
        dispatcher: {} as never,
        settingsSnapshot,
        disabledPlugins,
        thread,
        toast: () => {},
        registerPlugin: (c) => {
          registeredRun = c.commands?.[0]?.run as (() => unknown) ?? null;
          return () => { unregistered = true; };
        },
      });
      assert.equal(typeof cleanup, 'function');

      const omMic = om.actions.querySelector('[data-part="mic"]')!;
      const fbMic = fb.actions.querySelector('[data-part="mic"]')!;
      assert.ok(omMic && fbMic);
      assert.deepEqual(fb.actions.children.map((c) => c.dataset['part']), ['cancel', 'mic', 'send']);

      // Start Omnibox dictation, then start Feedback dictation -> Omnibox stops cleanly.
      omMic.click();
      assert.equal(omMic.dataset['recording'], 'true');
      fbMic.click();
      assert.equal(recs[0]!.stopped, true);
      assert.equal(omMic.dataset['recording'], 'false');
      assert.equal(fbMic.dataset['recording'], 'true');

      // Background thread switch stops Omnibox only, not active Feedback dictation.
      thread.value = 't2';
      assert.equal(fbMic.dataset['recording'], 'true');

      // Thread switch while Omnibox is in its post-stop flush window aborts recognizer & blocks late results.
      fbMic.click(); // stop Feedback
      omMic.click(); // start Omnibox
      const flushRec = recs.at(-1)!;
      flushRec.emitResult([{ isFinal: false, transcript: 'thread two draft' }]);
      assert.equal(om.inp.value, 'thread two draft');
      omMic.click(); // enter stop_flush window
      assert.equal(omMic.dataset['recording'], 'false');
      assert.equal(flushRec.aborted, false);
      thread.value = 't3';
      assert.equal(flushRec.aborted, true, 'thread switch during flush must abort flushing recognizer');
      om.inp.value = '';
      flushRec.emitResult([
        { isFinal: true, transcript: 'thread two draft' },
        { isFinal: true, transcript: 'leaked into t3' },
      ]);
      assert.equal(om.inp.value, '', 'thread switch during flush must prevent cross-thread bleed');

      // Re-start Feedback to verify command targeting below.
      fbMic.click();
      assert.equal(fbMic.dataset['recording'], 'true');

      // speech2text.toggle targets the active Feedback surface (stopping it) even without focusing fb.summary.
      assert.notEqual(doc.activeElement, fb.summary);
      assert.notEqual(doc.activeElement, om.inp);
      assert.equal(om.inp.focusCalls, 0);
      assert.equal(fb.summary.focusCalls, 0);
      assert.deepEqual(registeredRun?.(), { value: { ok: true } });
      assert.equal(fbMic.dataset['recording'], 'false');

      // Starting via speech2text.toggle while omnibox input is focused blurs the input and moves focus to mic.
      om.inp.focus();
      const omFocusBeforeCmd = om.inp.focusCalls;
      assert.deepEqual(registeredRun?.(), { value: { ok: true } });
      assert.equal(omMic.dataset['recording'], 'true');
      assert.equal(om.inp.blurCalls, 1);
      assert.equal(doc.activeElement, omMic);
      assert.equal(om.inp.focusCalls, omFocusBeforeCmd);
      assert.deepEqual(registeredRun?.(), { value: { ok: true } });
      assert.equal(omMic.dataset['recording'], 'false');
      assert.equal(om.inp.focusCalls, omFocusBeforeCmd);

      // Hot-disable while Feedback is recording aborts and hides both mic buttons.
      fbMic.click();
      assert.equal(fbMic.dataset['recording'], 'true');
      disabledPlugins.value = ['speech2text'];
      assert.equal(recs.at(-1)!.aborted, true);
      assert.equal(fbMic.hidden, true);
      assert.equal(omMic.hidden, true);
      assert.equal(fbReg.cancelActive(), false);

      // Re-enable restores both; cleanup() removes both and unregisters plugin.
      disabledPlugins.value = [];
      assert.equal(fbMic.hidden, false);
      assert.equal(omMic.hidden, false);
      cleanup!();
      assert.equal(unregistered, true);
      assert.equal(om.actions.querySelector('[data-part="mic"]'), null);
      assert.equal(fb.actions.querySelector('[data-part="mic"]'), null);
      fbAc.abort();
    } finally {
      if (prevSr === undefined) delete g['SpeechRecognition'];
      else g['SpeechRecognition'] = prevSr;
    }
  });

  it('never focuses text inputs on mic start/stream/stop/cancel, blurs pre-focused inputs preserving caret, and cancels on unfocused Escape', () => {
    const doc = new FakeDoc();
    const om = makeOmnibox(doc);
    const recs: FakeSpeechRec[] = [];
    class Rec extends FakeSpeechRec {
      constructor() { super(); recs.push(this); }
    }
    const handle = s2t.attachSpeech2TextSurface(
      {
        root: om.box as unknown as HTMLElement,
        insertBefore: om.send as unknown as HTMLElement,
        statusContainer: om.meta as unknown as HTMLElement,
        inputs: [om.inp] as unknown as HTMLInputElement[],
      },
      {
        initialConfig: s2t.DEFAULT_SPEECH2TEXT_CONFIG,
        env: { speechRecognitionCtor: Rec, isCoarsePointer: false },
      },
    );
    assert.ok(handle);
    const mic = handle.micButton as unknown as FakeEl;
    const micIcon = mic.querySelector('imp-icon')!;

    // 1. Unfocused start -> stream -> stop: 0 focus calls, no inputmode/readonly lock, input event emitted.
    let inputEvents = 0;
    om.inp.addEventListener('input', () => { inputEvents += 1; });
    doc.activeElement = doc.body;
    mic.emit('click', { target: micIcon, detail: 1 });
    assert.equal(om.inp.focusCalls, 0);
    assert.equal(om.inp.hasAttribute('inputmode'), false);
    assert.equal(om.inp.hasAttribute('readonly'), false);
    assert.notEqual(doc.activeElement, om.inp);
    recs[0]!.emitResult([{ isFinal: false, transcript: 'voice' }]);
    recs[0]!.emitResult([{ isFinal: true, transcript: 'voice check' }]);
    assert.equal(om.inp.value, 'voice check');
    assert.ok(inputEvents >= 2);
    assert.equal(om.inp.focusCalls, 0);
    mic.click();
    assert.equal(om.inp.focusCalls, 0);
    assert.equal(handle.controller.isActive(), false);

    // 2. Pre-focused mid-draft caret ('hello |world') -> tapping mic blurs input, focuses mic,
    //    splices at exact caret without re-focusing, and re-dictating appends after inserted text.
    om.inp.value = 'hello world';
    om.inp.focus();
    om.inp.setSelectionRange(6, 6);
    const focusAfterManual = om.inp.focusCalls;
    const blurBeforeMic = om.inp.blurCalls;
    mic.emit('pointerdown', { isPrimary: true, pointerId: 1, pointerType: 'touch', button: 0, clientX: 10, clientY: 10 });
    mic.click();
    assert.equal(om.inp.blurCalls, blurBeforeMic + 1, 'pre-focused input must blur on mic start');
    assert.equal(doc.activeElement, mic, 'focus hands off cleanly to mic button');
    assert.equal(om.inp.focusCalls, focusAfterManual, 'mic start must not re-focus input');
    recs[1]!.emitResult([{ isFinal: true, transcript: 'quiet' }]);
    assert.equal(om.inp.value, 'hello quiet world');
    assert.equal(om.inp.focusCalls, focusAfterManual);
    // Stop and re-dictate without focusing input -> appends right after 'quiet'.
    mic.click();
    mic.click();
    recs[2]!.emitResult([{ isFinal: true, transcript: 'mic' }]);
    assert.equal(om.inp.value, 'hello quiet mic world');
    assert.equal(om.inp.focusCalls, focusAfterManual);

    // 3. Escape cancels active dictation when activeElement is mic OR document.body.
    doc.activeElement = mic;
    const escMic = doc.defaultView.emit('keydown', { key: 'Escape', keyCode: 27, isComposing: false });
    assert.equal(escMic['defaultPrevented'], true);
    assert.equal(handle.controller.isActive(), false);
    assert.equal(recs[2]!.aborted, true);

    mic.click();
    assert.equal(handle.controller.isActive(), true);
    doc.activeElement = doc.body;
    const escBody = doc.defaultView.emit('keydown', { key: 'Escape', keyCode: 27, isComposing: false });
    assert.equal(escBody['defaultPrevented'], true);
    assert.equal(handle.controller.isActive(), false);
    assert.equal(recs[3]!.aborted, true);

    // 4. Keyboard Enter/Space on mic keeps focus on mic (0 focus loss to body, 0 input focus).
    mic.focus();
    mic.emit('keydown', { key: 'Enter', isComposing: false, repeat: false });
    mic.emit('click', { detail: 0 });
    mic.emit('keyup', { key: 'Enter' });
    assert.equal(handle.controller.isActive(), true);
    assert.equal(doc.activeElement, mic);
    assert.equal(om.inp.focusCalls, focusAfterManual);
    mic.emit('keydown', { key: ' ', isComposing: false, repeat: false });
    mic.emit('keyup', { key: ' ' });
    mic.emit('click', { detail: 0 });
    assert.equal(handle.controller.isActive(), false);
    assert.equal(doc.activeElement, mic);
    assert.equal(om.inp.focusCalls, focusAfterManual);

    // 5. Clicking mic (or inner icon) stops click propagation so parent click-to-focus never fires.
    const clickEv = mic.emit('click', { target: micIcon, detail: 1 });
    assert.equal(clickEv['stoppedPropagation'], true);
    handle.cancelActive();

    // 6. User deliberately focusing input mid-dictation syncs edits/cursor normally.
    mic.click();
    recs[6]!.emitResult([{ isFinal: false, transcript: 'alpha' }]);
    om.inp.focus();
    om.inp.value = 'manual';
    om.inp.setSelectionRange(6, 6);
    om.inp.emit('input');
    recs[6]!.emitResult([{ isFinal: true, transcript: 'alpha beta' }]);
    assert.equal(om.inp.value, 'manual beta');
    assert.equal(doc.activeElement, om.inp);

    handle.destroy();
  });

  it('task-449: auto-scrolls overflowing unfocused input without focusing, skips duplicate input events, and flushes on manual stop', () => {
    const doc = new FakeDoc();
    const om = makeOmnibox(doc);
    om.inp.clientHeight = 168;
    om.inp.scrollHeight = 360;
    om.inp.scrollTop = 0;

    const recs: FakeSpeechRec[] = [];
    class Rec extends FakeSpeechRec {
      constructor() { super(); recs.push(this); }
    }
    const handle = s2t.attachSpeech2TextSurface(
      {
        root: om.box as unknown as HTMLElement,
        insertBefore: om.send as unknown as HTMLElement,
        statusContainer: om.meta as unknown as HTMLElement,
        inputs: [om.inp] as unknown as HTMLInputElement[],
      },
      {
        initialConfig: s2t.DEFAULT_SPEECH2TEXT_CONFIG,
        env: { speechRecognitionCtor: Rec, isCoarsePointer: false },
      },
    );
    assert.ok(handle);
    const mic = handle.micButton as unknown as FakeEl;

    let inputCount = 0;
    om.inp.addEventListener('input', () => { inputCount += 1; });

    doc.activeElement = doc.body;
    mic.click();
    recs[0]!.emitResult([
      { isFinal: true, transcript: 'line one' },
      { isFinal: false, transcript: 'line two' },
    ]);
    assert.equal(om.inp.value, 'line one line two');
    assert.equal(inputCount, 1, 'simultaneous fin + intm fires one single input event');
    assert.equal(om.inp.scrollTop, 192, 'overflowing unfocused input scrolls live tail into view');
    assert.equal(om.inp.focusCalls, 0, 'overflow auto-scroll never focuses input');

    // Duplicate confidence-only interim fires 0 input events.
    recs[0]!.emitResult([
      { isFinal: true, transcript: 'line one' },
      { isFinal: false, transcript: 'line two' },
    ]);
    assert.equal(inputCount, 1);

    // Deliberate manual stop flushes trailing word through onend, then ignores ghost.
    om.inp.scrollHeight = 420;
    mic.click();
    assert.equal(handle.controller.isActive(), false);
    recs[0]!.emitResult([
      { isFinal: true, transcript: 'line one' },
      { isFinal: true, transcript: 'line two trailing' },
    ]);
    assert.equal(om.inp.value, 'line one line two trailing');
    assert.equal(om.inp.scrollTop, 252);
    assert.equal(om.inp.focusCalls, 0);
    assert.equal(handle.controller.isFlushing(), true);
    recs[0]!.onend?.();
    assert.equal(handle.controller.isFlushing(), false);
    recs[0]!.emitResult([
      { isFinal: true, transcript: 'line one' },
      { isFinal: true, transcript: 'line two trailing' },
      { isFinal: true, transcript: 'ghost' },
    ]);
    assert.equal(om.inp.value, 'line one line two trailing');

    // Escape during flush window aborts pending flush cleanly.
    mic.click();
    recs[1]!.emitResult([{ isFinal: false, transcript: 'more' }]);
    mic.click(); // enters flush window
    doc.defaultView.emit('keydown', { key: 'Escape', keyCode: 27, isComposing: false });
    recs[1]!.emitResult([{ isFinal: true, transcript: 'more leaked' }]);
    assert.equal(om.inp.value, 'line one line two trailing more');

    handle.destroy();
  });
});
