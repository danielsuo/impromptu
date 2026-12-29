import assert from 'node:assert/strict';
import {
  createSpeech2TextController,
  readSpeech2TextConfig,
  spliceAtSpan,
  stripSuppressedPrefix,
} from '../dist/dictation.js';

function makeSurface(initial = '', cursor = initial.length) {
  let value = initial;
  let selStart = cursor;
  let selEnd = cursor;
  let focusCalls = 0;
  return {
    getValue: () => value,
    setValue: (next, pos) => {
      value = next;
      selStart = pos;
      selEnd = pos;
    },
    getSelection: () => ({ start: selStart, end: selEnd }),
    focus: () => {
      focusCalls += 1;
    },
    // Test helpers simulating user editing & cursor movement
    userEdit: (next, pos) => {
      value = next;
      selStart = pos;
      selEnd = pos;
    },
    userMoveCursor: (pos) => {
      selStart = pos;
      selEnd = pos;
    },
    userSelect: (start, end) => {
      selStart = start;
      selEnd = end;
    },
    getFocusCalls: () => focusCalls,
  };
}

function makeFakeSpeechRecognitionClass() {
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
    start() {
      this.started = true;
    }
    stop() {
      this.stopped = true;
    }
    abort() {
      this.aborted = true;
    }
    emitResult(results, resultIndex = 0) {
      this.onresult?.({ resultIndex, results });
    }
    emitError(error) {
      this.onerror?.({ error });
    }
    emitEnd() {
      this.onend?.();
    }
  }
  return { FakeSpeechRecognition, instances };
}

function runTest(name, fn) {
  return Promise.resolve()
    .then(fn)
    .then(() => {
      console.log(`PASS ${name}`);
    });
}

await runTest('spliceAtSpan preserves clean spacing at caret', () => {
  assert.deepEqual(spliceAtSpan('', 0, 0, 'hello'), {
    next: 'hello',
    pos: 5,
    spanStart: 0,
    spanEnd: 5,
  });
  assert.deepEqual(spliceAtSpan('hello world', 5, 5, 'there'), {
    next: 'hello there world',
    pos: 11,
    spanStart: 5,
    spanEnd: 11,
  });
  assert.deepEqual(spliceAtSpan('hello', 5, 5, ', world'), {
    next: 'hello, world',
    pos: 12,
    spanStart: 5,
    spanEnd: 12,
  });
});

await runTest('stripSuppressedPrefix prevents resurrecting deleted interim words', () => {
  const sup = new Map([[0, 'one two']]);
  assert.equal(stripSuppressedPrefix(sup, 0, 'one two'), '');
  assert.equal(stripSuppressedPrefix(sup, 0, 'one'), '');
  assert.equal(stripSuppressedPrefix(sup, 0, 'one two three'), 'three');
  assert.equal(stripSuppressedPrefix(sup, 0, 'one two, four'), 'four');
});

await runTest('non-clobbering streaming allows mid-dictation backspace and earlier edits', () => {
  const surface = makeSurface('note: ', 6);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const states = [];
  const ctrl = createSpeech2TextController({
    surface,
    env: { speechRecognitionCtor: FakeSpeechRecognition, navigatorLanguage: 'en-US' },
    onStateChange: (s) => states.push(s),
  });

  ctrl.toggle();
  assert.equal(instances.length, 1);
  const rec = instances[0];
  assert.equal(ctrl.isActive(), true);
  assert.equal(states.at(-1).phase, 'recording');

  // Interim hypothesis arrives
  rec.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'alpha beta' } }], 0);
  assert.equal(surface.getValue(), 'note: alpha beta');

  // User manually edits earlier text ("note:" -> "todo:") AND deletes "beta"
  surface.userEdit('todo: alpha', 11);
  ctrl.syncExternalChange();

  // Recognizer continues streaming on same result index -> MUST NOT clobber "todo:" or resurrect "beta"!
  rec.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'alpha beta gamma' } }], 0);
  assert.equal(surface.getValue(), 'todo: alpha gamma');

  // User backspaces "gamma" completely while still dictating
  surface.userEdit('todo: alpha ', 12);
  ctrl.syncExternalChange();

  // Finalization includes "alpha beta gamma delta" -> only "delta" should appear!
  rec.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'alpha beta gamma delta' } }], 0);
  assert.equal(surface.getValue(), 'todo: alpha delta');
  ctrl.destroy();
});

await runTest('cursor repositioning detaches active interim span and streams at new cursor', () => {
  const surface = makeSurface('prefix suffix', 13);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl = createSpeech2TextController({
    surface,
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: () => {},
  });

  ctrl.start();
  const rec = instances[0];
  rec.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'tail' } }], 0);
  assert.equal(surface.getValue(), 'prefix suffix tail');

  // User moves cursor between "prefix" and "suffix" (index 6) without editing text
  surface.userMoveCursor(6);
  ctrl.syncExternalChange();

  rec.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'tail middle' } }], 0);
  assert.equal(surface.getValue(), 'prefix middle suffix tail');
  ctrl.destroy();
});

await runTest('stopOnSend keeps dictated text, ignores late onresult/onend, and starts fresh on next click', () => {
  const surface = makeSurface('', 0);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const states = [];
  const ctrl = createSpeech2TextController({
    surface,
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: (s) => states.push(s),
  });

  ctrl.toggle();
  const rec1 = instances[0];
  rec1.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'ship it' } }], 0);
  assert.equal(surface.getValue(), 'ship it');

  // User hits Send while still dictating -> surface keeps "ship it" for submit handler, then clears
  ctrl.stopOnSend();
  assert.equal(ctrl.isActive(), false);
  assert.equal(rec1.stopped || rec1.aborted, true);
  assert.equal(states.at(-1).phase, 'idle');

  // Send clears the omnibox
  surface.userEdit('', 0);

  // Trailing Web Speech callbacks from rec1 must NEVER leak back into cleared omnibox
  rec1.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'ship it please' } }], 0);
  rec1.emitEnd();
  assert.equal(surface.getValue(), '');

  // Next mic click starts a clean fresh recognition session
  ctrl.toggle();
  assert.equal(instances.length, 2);
  instances[1].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'next message' } }], 0);
  assert.equal(surface.getValue(), 'next message');
  ctrl.destroy();
});

await runTest('cumulative Web Speech results with resultIndex=0 never duplicate finalized segments', async () => {
  const surface = makeSurface('', 0);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl = createSpeech2TextController({
    surface,
    onStateChange: () => {},
    env: { speechRecognitionCtor: FakeSpeechRecognition },
  });
  ctrl.toggle();
  const rec = instances[0];
  rec.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'hello' } }], 0);
  rec.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'hello world' } }], 0);
  // Even when a browser re-emits cumulative results with resultIndex=0, index 0 stays committed.
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'hello world' } },
      { isFinal: false, length: 1, 0: { transcript: 'dictating live now' } },
    ],
    0,
  );
  assert.equal(surface.getValue(), 'hello world dictating live now');
  ctrl.destroy();
});

await runTest('pre-result network error in auto mode falls back to MediaRecorder + /api/transcribe', async () => {
  const surface = makeSurface('hi ', 3);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  let stoppedTracks = 0;
  let recorder = null;
  const fetchCalls = [];
  const ctrl = createSpeech2TextController({
    surface,
    env: {
      speechRecognitionCtor: FakeSpeechRecognition,
      hasMediaRecorder: true,
      getUserMedia: async () => ({
        getTracks: () => [{ stop: () => { stoppedTracks += 1; } }],
      }),
      createMediaRecorder: () => {
        recorder = {
          mimeType: 'audio/webm',
          state: 'recording',
          ondataavailable: null,
          onstop: null,
          onerror: null,
          start() {},
          stop() {
            this.state = 'inactive';
            this.ondataavailable?.({ data: new Blob(['abc'], { type: 'audio/webm' }) });
            this.onstop?.();
          },
        };
        return recorder;
      },
      fetch: async (url, init) => {
        fetchCalls.push({ url, init });
        if (url === '/api/transcribe/status') {
          return new Response(
            JSON.stringify({ enabled: true, provider: 'server', max_duration_secs: 60 }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify({ text: 'from fallback' }), { status: 200 });
      },
    },
    onStateChange: () => {},
  });

  ctrl.start();
  instances[0].emitError('network');
  await new Promise((r) => setTimeout(r, 20));
  assert.ok(recorder, 'fallback MediaRecorder should have started');

  // Stop recording to trigger transcription POST
  ctrl.toggle();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(stoppedTracks, 1);
  assert.equal(fetchCalls.length, 2);
  assert.equal(fetchCalls[1].url, '/api/transcribe');
  assert.equal(surface.getValue(), 'hi from fallback');
  assert.equal(surface.getFocusCalls(), 0, 'MediaRecorder /api/transcribe completion must not focus input');
});

await runTest('readSpeech2TextConfig reads plugins.speech2text hot-reload settings', () => {
  const cfg = readSpeech2TextConfig({
    plugins: {
      speech2text: {
        enabled: false,
        provider: 'gemini',
        language: 'es-ES',
        continuous: false,
        interim_results: false,
        max_duration_secs: 120,
      },
    },
  });
  assert.deepEqual(cfg, {
    enabled: false,
    provider: 'gemini',
    language: 'es-ES',
    continuous: false,
    interim_results: false,
    max_duration_secs: 120,
  });
});

await runTest('MediaRecorder fallback extracts JSON error messages cleanly and enforces max_bytes', async () => {
  const surface = makeSurface('', 0);
  const states = [];
  let blobSize = 3;
  const ctrl = createSpeech2TextController({
    surface,
    initialConfig: {
      enabled: true,
      provider: 'server',
      language: 'en-US',
      continuous: true,
      interim_results: true,
      max_duration_secs: 60,
    },
    env: {
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => ({
        mimeType: 'audio/webm',
        state: 'recording',
        ondataavailable: null,
        onstop: null,
        onerror: null,
        start() {},
        stop() {
          this.state = 'inactive';
          this.ondataavailable?.({ data: new Blob(['x'.repeat(blobSize)], { type: 'audio/webm' }) });
          this.onstop?.();
        },
      }),
      fetch: async (url) => {
        if (url === '/api/transcribe/status') {
          return new Response(
            JSON.stringify({ enabled: true, provider: 'server', max_bytes: 16, max_duration_secs: 60 }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify({ error: 'transcription rate limit exceeded' }), {
          status: 429,
        });
      },
    },
    onStateChange: (st) => states.push(st),
  });

  ctrl.start();
  await new Promise((r) => setTimeout(r, 20));
  ctrl.toggle();
  await new Promise((r) => setTimeout(r, 20));
  const err1 = ctrl.getState();
  assert.equal(err1.phase, 'error');
  assert.equal(err1.message, 'transcription rate limit exceeded');

  // Exceeding status.max_bytes (16) fails locally before POST /api/transcribe.
  blobSize = 32;
  ctrl.start();
  await new Promise((r) => setTimeout(r, 20));
  ctrl.toggle();
  await new Promise((r) => setTimeout(r, 20));
  const err2 = ctrl.getState();
  assert.equal(err2.phase, 'error');
  assert.match(err2.message, /exceeds/i);
  ctrl.destroy();
});

await runTest('readSpeech2TextConfig parses live SettingsSnapshot sections[] and disabledPlugins', () => {
  const cfg = readSpeech2TextConfig({
    sections: [
      {
        id: 'speech2text',
        enabledField: { path: 'plugins.speech2text.enabled', value: true, effectiveValue: true },
        fields: [
          { path: 'plugins.speech2text.provider', value: 'auto', effectiveValue: 'gemini' },
          { path: 'plugins.speech2text.language', value: 'en-US', effectiveValue: 'fr-FR' },
          { path: 'plugins.speech2text.continuous', value: false, effectiveValue: false },
          { path: 'plugins.speech2text.interim_results', value: true, effectiveValue: false },
          { path: 'plugins.speech2text.max_duration_secs', value: 60, effectiveValue: 90 },
        ],
      },
    ],
  });
  assert.deepEqual(cfg, {
    enabled: true,
    provider: 'gemini',
    language: 'fr-FR',
    continuous: false,
    interim_results: false,
    max_duration_secs: 90,
  });

  const disabledCfg = readSpeech2TextConfig(
    { sections: [{ id: 'speech2text', enabledField: { path: 'plugins.speech2text.enabled', effectiveValue: true } }] },
    ['speech2text'],
  );
  assert.equal(disabledCfg.enabled, false);
});

await runTest('multi-slot interim + cursor move inside interimSpan + monotonic suppression + retraction', () => {
  const surface = makeSurface('', 0);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl = createSpeech2TextController({
    surface,
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: () => {},
  });

  ctrl.start();
  const rec = instances[0];

  // Two non-final slots aggregate cleanly into one interim span
  rec.emitResult(
    [
      { isFinal: false, length: 1, 0: { transcript: 'first' } },
      { isFinal: false, length: 1, 0: { transcript: 'second' } },
    ],
    0,
  );
  assert.equal(surface.getValue(), 'first second');

  // Cursor moved INSIDE interimSpan (e.g. between 'first' and 'second' at pos 5) must detach!
  surface.userMoveCursor(5);
  ctrl.syncExternalChange();
  rec.emitResult(
    [
      { isFinal: false, length: 1, 0: { transcript: 'first' } },
      { isFinal: false, length: 1, 0: { transcript: 'second third' } },
    ],
    0,
  );
  assert.equal(surface.getValue(), 'first third second');

  // Hypothesis retraction on fresh slot clears interimSpan cleanly
  const rec2Surface = makeSurface('base', 4);
  const f2 = makeFakeSpeechRecognitionClass();
  const c2 = createSpeech2TextController({
    surface: rec2Surface,
    env: { speechRecognitionCtor: f2.FakeSpeechRecognition },
    onStateChange: () => {},
  });
  c2.start();
  f2.instances[0].emitResult([{ isFinal: false, length: 1, 0: { transcript: 'um' } }], 0);
  assert.equal(rec2Surface.getValue(), 'base um');
  f2.instances[0].emitResult([{ isFinal: false, length: 1, 0: { transcript: '' } }], 0);
  assert.equal(rec2Surface.getValue(), 'base');

  ctrl.destroy();
  c2.destroy();
});

await runTest('onerror aborted/no-speech ignored, not-allowed actionable, language-not-supported & ctor throw fall back + sticky speechBlocked', async () => {
  const surface = makeSurface('', 0);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  let mrCount = 0;
  const ctrl = createSpeech2TextController({
    surface,
    env: {
      speechRecognitionCtor: FakeSpeechRecognition,
      hasMediaRecorder: true,
      isTypeSupported: (m) => m === 'audio/ogg;codecs=opus',
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: (_s, opts) => {
        mrCount += 1;
        assert.equal(opts?.mimeType, 'audio/ogg;codecs=opus');
        return {
          mimeType: 'audio/ogg;codecs=opus',
          state: 'recording',
          ondataavailable: null,
          onstop: null,
          onerror: null,
          start() {},
          stop() {
            this.state = 'inactive';
            this.onstop?.();
          },
        };
      },
      fetch: async () =>
        new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 }),
    },
    onStateChange: () => {},
  });

  ctrl.start();
  instances[0].emitError('no-speech');
  assert.equal(ctrl.isActive(), true);
  assert.equal(ctrl.getState().phase, 'recording');

  instances[0].emitError('language-not-supported');
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(mrCount, 1);
  ctrl.cancel();

  // Sticky speechBlocked: next start() in 'auto' skips Web Speech and uses MediaRecorder directly
  ctrl.start();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(instances.length, 1);
  assert.equal(mrCount, 2);
  ctrl.destroy();

  // Constructor throw in 'auto' also falls back to MediaRecorder; 'not-allowed' yields actionable error
  let fallbackUsed = false;
  class ThrowingCtor {
    constructor() {
      throw new Error('blocked');
    }
  }
  const cThrow = createSpeech2TextController({
    surface: makeSurface('', 0),
    env: {
      speechRecognitionCtor: ThrowingCtor,
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => {
        fallbackUsed = true;
        return {
          mimeType: 'audio/webm',
          state: 'recording',
          ondataavailable: null,
          onstop: null,
          onerror: null,
          start() {},
          stop() {},
        };
      },
      fetch: async () =>
        new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 }),
    },
    onStateChange: () => {},
  });
  cThrow.start();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(fallbackUsed, true);
  cThrow.destroy();

  const fDenied = makeFakeSpeechRecognitionClass();
  const cDenied = createSpeech2TextController({
    surface: makeSurface('', 0),
    env: { speechRecognitionCtor: fDenied.FakeSpeechRecognition },
    onStateChange: () => {},
  });
  cDenied.start();
  fDenied.instances[0].emitError('not-allowed');
  assert.equal(cDenied.getState().phase, 'error');
  assert.match(cDenied.getState().message, /allow microphone access/i);
  // Typing / syncExternalChange clears error cleanly
  cDenied.syncExternalChange();
  assert.equal(cDenied.getState().phase, 'idle');
  cDenied.destroy();
});

await runTest('insecure context, coarse pointer hint, and cancel() aborting in-flight upload', async () => {
  const cInsecure = createSpeech2TextController({
    surface: makeSurface('', 0),
    env: { isSecureContext: false },
    onStateChange: () => {},
  });
  cInsecure.start();
  assert.equal(cInsecure.getState().phase, 'error');
  assert.match(cInsecure.getState().message, /HTTPS or localhost/i);
  cInsecure.destroy();

  const fCoarse = makeFakeSpeechRecognitionClass();
  const cCoarse = createSpeech2TextController({
    surface: makeSurface('', 0),
    env: { speechRecognitionCtor: fCoarse.FakeSpeechRecognition, isCoarsePointer: true },
    onStateChange: () => {},
  });
  cCoarse.start();
  assert.equal(cCoarse.getState().message, 'Listening…');
  cCoarse.destroy();

  let abortedSignal = false;
  let resolveUpload;
  const surface = makeSurface('', 0);
  const cAbort = createSpeech2TextController({
    surface,
    initialConfig: {
      enabled: true,
      provider: 'server',
      language: 'en-US',
      continuous: true,
      interim_results: true,
      max_duration_secs: 60,
    },
    env: {
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => ({
        mimeType: 'audio/webm',
        state: 'recording',
        ondataavailable: null,
        onstop: null,
        onerror: null,
        start() {},
        stop() {
          this.state = 'inactive';
          this.ondataavailable?.({ data: new Blob(['audio'], { type: 'audio/webm' }) });
          this.onstop?.();
        },
      }),
      fetch: async (url, init) => {
        if (url === '/api/transcribe/status') {
          return new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 });
        }
        init?.signal?.addEventListener('abort', () => {
          abortedSignal = true;
        });
        return new Promise((res) => {
          resolveUpload = res;
        });
      },
    },
    onStateChange: () => {},
  });
  cAbort.start();
  await new Promise((r) => setTimeout(r, 20));
  cAbort.toggle();
  assert.equal(cAbort.getState().phase, 'transcribing');
  cAbort.cancel();
  assert.equal(abortedSignal, true);
  assert.equal(cAbort.getState().phase, 'idle');
  resolveUpload(new Response(JSON.stringify({ text: 'stale late text' }), { status: 200 }));
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(surface.getValue(), '');
  cAbort.destroy();
});

await runTest('syncExternalChange(true) detaches interim across fields with identical text and caret', () => {
  const summary = makeSurface('', 0);
  const details = makeSurface('hello', 5);
  let current = summary;
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl = createSpeech2TextController({
    surface: {
      getValue: () => current.getValue(),
      setValue: (next, pos) => current.setValue(next, pos),
      getSelection: () => current.getSelection(),
      focus: () => current.focus(),
    },
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: () => {},
  });
  ctrl.start();
  instances[0].emitResult([{ isFinal: false, length: 1, 0: { transcript: 'hello' } }], 0);
  assert.equal(summary.getValue(), 'hello');

  // Switch to Details, which happens to hold the exact same 'hello' string and caret 5.
  current = details;
  ctrl.syncExternalChange(true);
  // Retraction of the prior interim must NOT wipe Details' pre-existing 'hello'.
  instances[0].emitResult([{ isFinal: false, length: 1, 0: { transcript: '' } }], 0);
  assert.equal(details.getValue(), 'hello');
  // Continued speech appends only the unsuppressed suffix into Details, leaving Summary intact.
  instances[0].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'hello world' } }], 0);
  assert.equal(summary.getValue(), 'hello');
  assert.equal(details.getValue(), 'hello world');
  ctrl.destroy();
});

await runTest('cancel() and destroy() stop async-stopping MediaRecorder tracks immediately without uploading', async () => {
  for (const mode of ['cancel', 'destroy'] as const) {
    let stoppedTracks = 0;
    let uploads = 0;
    let pendingOnStop = null;
    const surface = makeSurface('keep me', 7);
    const ctrl = createSpeech2TextController({
      surface,
      initialConfig: {
        enabled: true,
        provider: 'server',
        language: 'en-US',
        continuous: true,
        interim_results: true,
        max_duration_secs: 60,
      },
      env: {
        hasMediaRecorder: true,
        getUserMedia: async () => ({ getTracks: () => [{ stop: () => { stoppedTracks += 1; } }] }),
        createMediaRecorder: () => ({
          mimeType: 'audio/webm',
          state: 'recording',
          ondataavailable: null,
          onstop: null,
          onerror: null,
          start() {},
          stop() {
            this.state = 'inactive';
            const dataCb = this.ondataavailable;
            const stopCb = this.onstop;
            pendingOnStop = () => {
              dataCb?.({ data: new Blob(['audio'], { type: 'audio/webm' }) });
              stopCb?.();
            };
          },
        }),
        fetch: async (url) => {
          if (url === '/api/transcribe/status') {
            return new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 });
          }
          uploads += 1;
          return new Response(JSON.stringify({ text: 'ghost' }), { status: 200 });
        },
      },
      onStateChange: () => {},
    });
    ctrl.start();
    await new Promise((r) => setTimeout(r, 20));
    // Initiate stop; real MediaRecorder fires onstop asynchronously.
    ctrl.toggle();
    assert.equal(ctrl.isActive(), true, `${mode}: remains active while awaiting async onstop`);
    assert.equal(ctrl.getState().phase, 'transcribing', `${mode}: phase is transcribing`);
    assert.equal(stoppedTracks, 0);

    if (mode === 'cancel') {
      ctrl.cancel();
      assert.equal(ctrl.isActive(), false);
      assert.equal(ctrl.getState().phase, 'idle');
    } else {
      ctrl.destroy();
    }
    assert.equal(stoppedTracks, 1, `${mode}: stops tracks synchronously`);
    // Even if a captured late onstop callback fires, it must not upload, double-stop, or mutate text.
    pendingOnStop?.();
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(stoppedTracks, 1);
    assert.equal(uploads, 0);
    assert.equal(surface.getValue(), 'keep me');
    assert.equal(surface.getFocusCalls(), 0);
    ctrl.destroy();
  }
});

await runTest('Web Speech and MediaRecorder lifecycles never call surface.focus() and splice at mid-draft caret/selection', async () => {
  // 1. Web Speech: start -> interim -> final -> stop -> re-dictate -> cancel (0 focus calls).
  const wsSurface = makeSurface('hello world', 6);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const wsCtrl = createSpeech2TextController({
    surface: wsSurface,
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: () => {},
  });
  wsCtrl.start();
  instances[0].emitResult([{ isFinal: false, length: 1, 0: { transcript: 'brave' } }], 0);
  instances[0].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'brave new' } }], 0);
  assert.equal(wsSurface.getValue(), 'hello brave new world');
  wsCtrl.toggle();
  wsCtrl.start();
  instances[1].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'today' } }], 0);
  assert.equal(wsSurface.getValue(), 'hello brave new today world');
  wsCtrl.cancel();
  assert.equal(wsSurface.getFocusCalls(), 0, 'Web Speech dictation must never focus input');
  wsCtrl.destroy();

  // 2. MediaRecorder /api/transcribe: selection replacement at (6, 11) with 0 focus calls.
  let value = 'hello world';
  let selStart = 6;
  let selEnd = 11;
  let mrFocusCalls = 0;
  const mrSurface = {
    getValue: () => value,
    setValue: (next: string, pos: number) => {
      value = next;
      selStart = pos;
      selEnd = pos;
    },
    getSelection: () => ({ start: selStart, end: selEnd }),
    focus: () => {
      mrFocusCalls += 1;
    },
  };
  const mrCtrl = createSpeech2TextController({
    surface: mrSurface,
    initialConfig: {
      enabled: true,
      provider: 'server',
      language: 'en-US',
      continuous: true,
      interim_results: true,
      max_duration_secs: 60,
    },
    env: {
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => ({
        mimeType: 'audio/webm',
        state: 'recording',
        ondataavailable: null,
        onstop: null,
        onerror: null,
        start() {},
        stop() {
          this.state = 'inactive';
          this.ondataavailable?.({ data: new Blob(['audio'], { type: 'audio/webm' }) });
          this.onstop?.();
        },
      }),
      fetch: async (url) => {
        if (url === '/api/transcribe/status') {
          return new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 });
        }
        return new Response(JSON.stringify({ text: 'everyone' }), { status: 200 });
      },
    },
    onStateChange: () => {},
  });
  mrCtrl.start();
  await new Promise((r) => setTimeout(r, 20));
  mrCtrl.toggle();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(value, 'hello everyone');
  assert.equal(selStart, 'hello everyone'.length);
  assert.equal(mrFocusCalls, 0, 'MediaRecorder transcription settle must never focus input');
  mrCtrl.destroy();
});

await runTest('task-449: skips no-op setValue on duplicate confidence-only interim/final results', () => {
  let value = 'note: ';
  let selStart = 6;
  let selEnd = 6;
  let setValueCalls = 0;
  const surface = {
    getValue: () => value,
    setValue: (next: string, pos: number) => {
      setValueCalls += 1;
      value = next;
      selStart = pos;
      selEnd = pos;
    },
    getSelection: () => ({ start: selStart, end: selEnd }),
  };
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl = createSpeech2TextController({
    surface,
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: () => {},
  });
  ctrl.start();
  const rec = instances[0];

  rec.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'hello world' } }], 0);
  assert.equal(value, 'note: hello world');
  assert.equal(setValueCalls, 1);

  // Duplicate confidence-only interim update produces identical (next, pos) -> 0 DOM writes.
  rec.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'hello world' } }], 0);
  assert.equal(value, 'note: hello world');
  assert.equal(setValueCalls, 1);

  // Finalizing with identical text also skips redundant setValue, while clearing interimSpan.
  rec.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'hello world' } }], 0);
  assert.equal(value, 'note: hello world');
  assert.equal(setValueCalls, 1);

  // Next slot still appends cleanly after the finalized text.
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'hello world' } },
      { isFinal: false, length: 1, 0: { transcript: 'next' } },
    ],
    0,
  );
  assert.equal(value, 'note: hello world next');
  assert.equal(setValueCalls, 2);
  ctrl.destroy();
});

await runTest('task-449: merges simultaneous finText + intmText into one setValue and preserves interimSpan & user edits', () => {
  let value = 'prefix suffix';
  let selStart = 6;
  let selEnd = 6;
  let setValueCalls = 0;
  const surface = {
    getValue: () => value,
    setValue: (next: string, pos: number) => {
      setValueCalls += 1;
      value = next;
      selStart = pos;
      selEnd = pos;
    },
    getSelection: () => ({ start: selStart, end: selEnd }),
    userEdit: (next: string, pos: number) => {
      value = next;
      selStart = pos;
      selEnd = pos;
    },
  };
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl = createSpeech2TextController({
    surface,
    env: { speechRecognitionCtor: FakeSpeechRecognition },
    onStateChange: () => {},
  });
  ctrl.start();
  const rec = instances[0];

  // Simultaneous final + interim in a single onresult -> exactly ONE setValue call.
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'one' } },
      { isFinal: false, length: 1, 0: { transcript: 'two' } },
    ],
    0,
  );
  assert.equal(value, 'prefix one two suffix');
  assert.equal(setValueCalls, 1, 'simultaneous finText + intmText must dispatch one single setValue');

  // Interim revision replaces ONLY the interim tail, leaving finalized "one" intact.
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'one' } },
      { isFinal: false, length: 1, 0: { transcript: 'three' } },
    ],
    0,
  );
  assert.equal(value, 'prefix one three suffix');
  assert.equal(setValueCalls, 2);

  // Interim retraction erases ONLY the interim tail (and its separator space).
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'one' } },
      { isFinal: false, length: 1, 0: { transcript: '' } },
    ],
    0,
  );
  assert.equal(value, 'prefix one suffix');
  assert.equal(setValueCalls, 3);

  // Re-emit combined fin + intm, then user edits mid-stream -> suppressedByIndex protects edit.
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'one' } },
      { isFinal: true, length: 1, 0: { transcript: 'alpha' } },
      { isFinal: false, length: 1, 0: { transcript: 'beta gamma' } },
    ],
    0,
  );
  assert.equal(value, 'prefix one alpha beta gamma suffix');
  assert.equal(setValueCalls, 4);

  surface.userEdit('prefix one alpha beta suffix', 21);
  ctrl.syncExternalChange();
  rec.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'one' } },
      { isFinal: true, length: 1, 0: { transcript: 'alpha' } },
      { isFinal: true, length: 1, 0: { transcript: 'beta gamma delta' } },
      { isFinal: false, length: 1, 0: { transcript: 'omega' } },
    ],
    0,
  );
  assert.equal(value, 'prefix one alpha beta delta omega suffix');
  assert.equal(setValueCalls, 5);
  ctrl.destroy();
});

await runTest('task-449: manual stop & max-duration flush trailing words until onend (<= 600ms), while stopOnSend/cancel/edit/restart cut off immediately', () => {
  const timers = new Map<number, { fn: () => void; ms: number }>();
  let nextTimerId = 1;
  const setTimer = (fn: () => void, ms: number) => {
    const id = nextTimerId++;
    timers.set(id, { fn, ms });
    return id as unknown as ReturnType<typeof setTimeout>;
  };
  const clearTimer = (id: ReturnType<typeof setTimeout>) => {
    timers.delete(id as unknown as number);
  };

  // 1. Deliberate toggle() stop accepts trailing flushed onresult through onend, then ignores ghosts.
  const s1 = makeSurface('', 0);
  const f1 = makeFakeSpeechRecognitionClass();
  const c1 = createSpeech2TextController({
    surface: s1,
    env: { speechRecognitionCtor: f1.FakeSpeechRecognition, setTimer, clearTimer },
    onStateChange: () => {},
  });
  c1.toggle();
  const r1 = f1.instances[0];
  r1.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'hello' } }], 0);
  assert.equal(s1.getValue(), 'hello');
  c1.toggle(); // deliberate manual stop
  assert.equal(c1.isActive(), false);
  assert.equal(c1.getState().phase, 'idle');
  assert.equal(r1.stopped, true);
  assert.equal(r1.aborted, false);
  const flushTimers1 = [...timers.values()].filter((t) => t.ms <= 600);
  assert.equal(flushTimers1.length, 1, 'deliberate stop schedules bounded <= 600ms flush timer');

  r1.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'hello trailing words' } }], 0);
  assert.equal(s1.getValue(), 'hello trailing words');
  assert.equal(c1.isFlushing(), true);
  r1.emitEnd();
  assert.equal(c1.isFlushing(), false, 'onend ends flush window');
  assert.equal(timers.size, 0, 'onend clears flush timer');
  r1.emitResult(
    [
      { isFinal: true, length: 1, 0: { transcript: 'hello trailing words' } },
      { isFinal: true, length: 1, 0: { transcript: 'ghost' } },
    ],
    1,
  );
  assert.equal(s1.getValue(), 'hello trailing words');
  assert.equal(s1.getFocusCalls(), 0);
  c1.destroy();

  // 2. Bounded timeout (<= 600ms) aborts flush when onend never fires.
  const s2 = makeSurface('', 0);
  const f2 = makeFakeSpeechRecognitionClass();
  const c2 = createSpeech2TextController({
    surface: s2,
    env: { speechRecognitionCtor: f2.FakeSpeechRecognition, setTimer, clearTimer },
    onStateChange: () => {},
  });
  c2.toggle();
  const r2 = f2.instances[0];
  r2.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'first' } }], 0);
  c2.toggle();
  const flushEntry = [...timers.entries()].find(([, v]) => v.ms <= 600);
  assert.ok(flushEntry && flushEntry[1].ms > 0 && flushEntry[1].ms <= 600);
  flushEntry[1].fn();
  assert.equal(r2.aborted, true, 'flush timeout aborts recognizer');
  r2.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'first late' } }], 0);
  assert.equal(s2.getValue(), 'first');
  c2.destroy();

  // 3. Max-duration timer also enters flush window and accepts trailing words.
  const s3 = makeSurface('', 0);
  const f3 = makeFakeSpeechRecognitionClass();
  const c3 = createSpeech2TextController({
    surface: s3,
    initialConfig: {
      enabled: true,
      provider: 'web_speech',
      language: 'en-US',
      continuous: true,
      interim_results: true,
      max_duration_secs: 10,
    },
    env: { speechRecognitionCtor: f3.FakeSpeechRecognition, setTimer, clearTimer },
    onStateChange: () => {},
  });
  c3.toggle();
  const r3 = f3.instances[0];
  r3.emitResult([{ isFinal: false, length: 1, 0: { transcript: 'almost' } }], 0);
  const maxDurEntry = [...timers.entries()].find(([, v]) => v.ms === 10_000);
  assert.ok(maxDurEntry);
  maxDurEntry[1].fn();
  assert.equal(r3.stopped, true);
  r3.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'almost done' } }], 0);
  assert.equal(s3.getValue(), 'almost done');
  r3.emitEnd();
  c3.destroy();

  // 4. stopOnSend(), cancel(), edit, caret move, restart, config disable, provider change, and destroy during flush all abort cleanly.
  for (const action of ['send', 'cancel', 'edit', 'move', 'restart', 'disable', 'provider', 'destroy'] as const) {
    const s = makeSurface('', 0);
    const f = makeFakeSpeechRecognitionClass();
    const c = createSpeech2TextController({
      surface: s,
      env: { speechRecognitionCtor: f.FakeSpeechRecognition, setTimer, clearTimer },
      onStateChange: () => {},
    });
    c.toggle();
    const recA = f.instances[0];
    recA.emitResult([{ isFinal: action === 'move', length: 1, 0: { transcript: 'draft' } }], 0);
    c.toggle(); // enter flush window
    assert.equal(c.isFlushing(), true);

    if (action === 'send') {
      c.stopOnSend();
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      s.userEdit('', 0);
      recA.emitResult(
        [
          { isFinal: true, length: 1, 0: { transcript: 'draft' } },
          { isFinal: true, length: 1, 0: { transcript: 'leaked' } },
        ],
        0,
      );
      assert.equal(s.getValue(), '', 'stopOnSend during flush must block late results');
    } else if (action === 'cancel') {
      c.cancel();
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      recA.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'draft leaked' } }], 0);
      assert.equal(s.getValue(), 'draft', 'cancel during flush must block late results');
    } else if (action === 'edit') {
      s.userEdit('manual', 6);
      c.syncExternalChange();
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      recA.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'draft leaked' } }], 0);
      assert.equal(s.getValue(), 'manual', 'conflicting user edit during flush must block late results');
    } else if (action === 'move') {
      s.userMoveCursor(0);
      c.syncExternalChange();
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      recA.emitResult(
        [
          { isFinal: true, length: 1, 0: { transcript: 'draft' } },
          { isFinal: true, length: 1, 0: { transcript: 'leaked' } },
        ],
        0,
      );
      assert.equal(s.getValue(), 'draft', 'caret move during post-final flush must abort flush');
    } else if (action === 'disable') {
      c.updateConfig({
        enabled: false,
        provider: 'auto',
        language: 'en-US',
        continuous: true,
        interim_results: true,
        max_duration_secs: 60,
      });
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      recA.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'draft leaked' } }], 0);
      assert.equal(s.getValue(), 'draft', 'config disable during flush must block late results');
    } else if (action === 'provider') {
      c.updateConfig({
        enabled: true,
        provider: 'server',
        language: 'en-US',
        continuous: true,
        interim_results: true,
        max_duration_secs: 60,
      });
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      recA.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'draft leaked' } }], 0);
      assert.equal(s.getValue(), 'draft', 'provider change during flush must block late results');
    } else if (action === 'destroy') {
      c.destroy();
      assert.equal(c.isFlushing(), false);
      assert.equal(recA.aborted, true);
      recA.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'draft leaked' } }], 0);
      assert.equal(s.getValue(), 'draft', 'destroy during flush must block late results');
    } else {
      c.toggle(); // restart new session immediately during flush window
      assert.equal(f.instances.length, 2);
      assert.equal(recA.aborted, true);
      recA.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'draft duplicate' } }], 0);
      assert.equal(s.getValue(), 'draft', 'old flushing rec must not duplicate into restarted session');
      f.instances[1].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'fresh' } }], 0);
      assert.equal(s.getValue(), 'draft fresh');
    }
    assert.equal(s.getFocusCalls(), 0);
    c.destroy();
  }

  // 5. Selection-snapshot flush conflict invariants (regression for P1-1):
  // (a) Post-stop selection change BEFORE any result arrives must abort flush instead of wiping draft.
  for (const syncFirst of [true, false]) {
    const s = makeSurface('hello world', 11);
    const f = makeFakeSpeechRecognitionClass();
    const c = createSpeech2TextController({
      surface: s,
      env: { speechRecognitionCtor: f.FakeSpeechRecognition, setTimer, clearTimer },
      onStateChange: () => {},
    });
    c.toggle(); // start (no results yet)
    const r = f.instances[0];
    c.toggle(); // enter stop_flush with flushSel={11,11}
    assert.equal(c.isFlushing(), true);
    s.userSelect(0, 11);
    if (syncFirst) c.syncExternalChange();
    r.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'hi' } }], 0);
    assert.equal(s.getValue(), 'hello world', 'post-stop selection before first result must not overwrite draft');
    assert.equal(r.aborted, true);
    assert.equal(c.isFlushing(), false);
    c.destroy();
  }

  // (b) Mid-recording caret move before stop MUST still accept trailing flush at the moved caret.
  {
    const s = makeSurface('', 0);
    const f = makeFakeSpeechRecognitionClass();
    const c = createSpeech2TextController({
      surface: s,
      env: { speechRecognitionCtor: f.FakeSpeechRecognition, setTimer, clearTimer },
      onStateChange: () => {},
    });
    c.toggle();
    const r = f.instances[0];
    r.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'world' } }], 0);
    assert.equal(s.getValue(), 'world');
    s.userMoveCursor(0);
    c.syncExternalChange();
    c.toggle(); // deliberate stop after caret moved to 0; no edit/move after stop
    assert.equal(c.isFlushing(), true);
    r.emitResult(
      [
        { isFinal: true, length: 1, 0: { transcript: 'world' } },
        { isFinal: true, length: 1, 0: { transcript: 'hello' } },
      ],
      1,
    );
    assert.equal(s.getValue(), 'hello world', 'trailing flush after mid-recording caret move must succeed');
    assert.equal(r.aborted, false);
    r.emitEnd();
    assert.equal(c.isFlushing(), false);
    c.destroy();
  }

  // (c) Intentional pre-stop selection range when !gotAnyResult is preserved and replaced by flushed final.
  {
    const s = makeSurface('hello world', 11);
    s.userSelect(6, 11);
    const f = makeFakeSpeechRecognitionClass();
    const c = createSpeech2TextController({
      surface: s,
      env: { speechRecognitionCtor: f.FakeSpeechRecognition, setTimer, clearTimer },
      onStateChange: () => {},
    });
    c.toggle();
    const r = f.instances[0];
    c.toggle(); // enter stop_flush with flushSel={6,11}
    r.emitResult([{ isFinal: true, length: 1, 0: { transcript: 'earth' } }], 0);
    assert.equal(s.getValue(), 'hello earth', 'intentional pre-stop range must still be replaced on flush');
    assert.equal(r.aborted, false);
    r.emitEnd();
    assert.equal(c.isFlushing(), false);
    c.destroy();
  }
});

await runTest('task-449: transient network/audio-capture errors retry Web Speech next session; service-not-allowed stays sticky', async () => {
  for (const transientErr of ['network', 'audio-capture'] as const) {
    const surface = makeSurface('', 0);
    const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
    let mrCount = 0;
    const ctrl = createSpeech2TextController({
      surface,
      env: {
        speechRecognitionCtor: FakeSpeechRecognition,
        hasMediaRecorder: true,
        getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
        createMediaRecorder: () => {
          mrCount += 1;
          return {
            mimeType: 'audio/webm',
            state: 'recording',
            ondataavailable: null,
            onstop: null,
            onerror: null,
            start() {},
            stop() {
              this.state = 'inactive';
              this.onstop?.();
            },
          };
        },
        fetch: async () =>
          new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 }),
      },
      onStateChange: () => {},
    });

    ctrl.start();
    assert.equal(instances.length, 1);
    instances[0].emitError(transientErr);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(mrCount, 1, `${transientErr} falls back to MediaRecorder for current attempt`);
    ctrl.cancel();

    // Subsequent mic tap MUST retry streaming Web Speech instead of staying locked in batch mode.
    ctrl.start();
    assert.equal(instances.length, 2, `${transientErr} must NOT set sticky speechBlocked`);
    assert.equal(mrCount, 1);
    instances[1].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'live again' } }], 0);
    assert.equal(surface.getValue(), 'live again');
    ctrl.destroy();
  }

  // Permanent service-not-allowed keeps speechBlocked sticky until config changes.
  const permSurface = makeSurface('', 0);
  const permF = makeFakeSpeechRecognitionClass();
  let permMr = 0;
  const permCtrl = createSpeech2TextController({
    surface: permSurface,
    env: {
      speechRecognitionCtor: permF.FakeSpeechRecognition,
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => {
        permMr += 1;
        return {
          mimeType: 'audio/webm',
          state: 'recording',
          ondataavailable: null,
          onstop: null,
          onerror: null,
          start() {},
          stop() {
            this.state = 'inactive';
            this.onstop?.();
          },
        };
      },
      fetch: async () =>
        new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 }),
    },
    onStateChange: () => {},
  });
  permCtrl.start();
  permF.instances[0].emitError('service-not-allowed');
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(permMr, 1);
  permCtrl.cancel();

  permCtrl.start();
  await new Promise((r) => setTimeout(r, 20));
  assert.equal(permF.instances.length, 1, 'service-not-allowed stays sticky in auto mode');
  assert.equal(permMr, 2);
  permCtrl.cancel();

  // Changing language/provider resets sticky speechBlocked.
  permCtrl.updateConfig({
    enabled: true,
    provider: 'auto',
    language: 'en-GB',
    continuous: true,
    interim_results: true,
    max_duration_secs: 60,
  });
  permCtrl.start();
  assert.equal(permF.instances.length, 2, 'config change clears sticky speechBlocked');
  permCtrl.destroy();
});

await runTest('discovers service:speech2text via Store POST /api/v1/read + /api/auth/exchange without forwarding Store creds cross-origin', async () => {
  const surface = makeSurface('note: ', 6);
  const storeCalls = [];
  const serviceCalls = [];
  const fakeClient = {
    baseUrl: 'https://store.example.com',
    instanceId: 'store-1',
    authKind: 'bearer',
    resolveUrl: (p) => `https://store.example.com${p}`,
    isPluginAssetUrl: () => false,
    fetch: async (path, init) => {
      storeCalls.push({ path, init });
      if (path === '/api/v1/read') {
        return new Response(
          JSON.stringify({
            result: {
              Node: {
                id: 'service:speech2text',
                tags: ['service_descriptor'],
                body: {
                  slug: 'speech2text',
                  capability: 'speech.transcribe@1',
                  endpoint_url: 'https://speech.example.com/v1',
                  exposure: 'client_accessible',
                  auth_mode: 'store_token_exchange',
                  required_scopes: ['speech:transcribe'],
                },
              },
            },
          }),
          { status: 200 },
        );
      }
      if (path === '/api/auth/exchange') {
        return new Response(
          JSON.stringify({ token: 'exchanged-cap-tok', expires_in_secs: 60 }),
          { status: 200 },
        );
      }
      throw new Error(`unexpected Store path: ${path}`);
    },
    json: async () => ({}),
    openSse: () => { throw new Error('unused'); },
    fetchBlobObjectUrl: async () => '',
  };

  const ctrl = createSpeech2TextController({
    surface,
    client: fakeClient,
    initialConfig: {
      enabled: true,
      provider: 'server',
      language: 'en-US',
      continuous: true,
      interim_results: true,
      max_duration_secs: 60,
    },
    env: {
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => ({
        mimeType: 'audio/webm',
        state: 'recording',
        ondataavailable: null,
        onstop: null,
        onerror: null,
        start() {},
        stop() {
          this.state = 'inactive';
          this.ondataavailable?.({ data: new Blob(['audio'], { type: 'audio/webm' }) });
          this.onstop?.();
        },
      }),
      fetch: async (url, init) => {
        serviceCalls.push({ url, init });
        if (url === 'https://speech.example.com/v1/transcribe/status') {
          return new Response(
            JSON.stringify({ enabled: true, provider: 'server', max_bytes: 2097152, max_duration_secs: 60 }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify({ text: 'from capability server' }), { status: 200 });
      },
    },
    onStateChange: () => {},
  });

  ctrl.start();
  await new Promise((r) => setTimeout(r, 25));
  ctrl.toggle();
  await new Promise((r) => setTimeout(r, 25));

  assert.equal(surface.getValue(), 'note: from capability server');
  assert.deepEqual(storeCalls.map((c) => c.path), ['/api/v1/read', '/api/auth/exchange']);
  assert.equal(serviceCalls.length, 2);
  assert.equal(serviceCalls[0].url, 'https://speech.example.com/v1/transcribe/status');
  assert.equal(serviceCalls[1].url, 'https://speech.example.com/v1/transcribe');
  for (const c of serviceCalls) {
    assert.equal(c.init.credentials, 'omit');
    assert.equal(new Headers(c.init.headers).get('authorization'), 'Bearer exchanged-cap-tok');
  }
  ctrl.destroy();
});

await runTest('supports explicit env.serviceUrl and falls back cleanly when service:speech2text is absent/unreachable', async () => {
  // 1. Explicit serviceUrl works with zero Store /api/v1/read and zero legacy /api/transcribe calls.
  const s1 = makeSurface('', 0);
  const calls1 = [];
  const ctrl1 = createSpeech2TextController({
    surface: s1,
    initialConfig: {
      enabled: true,
      provider: 'server',
      language: '',
      continuous: true,
      interim_results: true,
      max_duration_secs: 60,
    },
    env: {
      serviceUrl: 'http://127.0.0.1:7730',
      serviceToken: 'explicit-tok',
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => ({
        mimeType: 'audio/webm',
        state: 'recording',
        ondataavailable: null,
        onstop: null,
        onerror: null,
        start() {},
        stop() {
          this.state = 'inactive';
          this.ondataavailable?.({ data: new Blob(['ok'], { type: 'audio/webm' }) });
          this.onstop?.();
        },
      }),
      fetch: async (url, init) => {
        calls1.push({ url, init });
        if (url === 'http://127.0.0.1:7730/v1/transcribe/status') {
          return new Response(JSON.stringify({ enabled: true, provider: 'server' }), { status: 200 });
        }
        return new Response(JSON.stringify({ text: 'explicit url ok' }), { status: 200 });
      },
    },
    onStateChange: () => {},
  });
  ctrl1.start();
  await new Promise((r) => setTimeout(r, 25));
  ctrl1.toggle();
  await new Promise((r) => setTimeout(r, 25));
  assert.equal(s1.getValue(), 'explicit url ok');
  assert.equal(calls1[0].url, 'http://127.0.0.1:7730/v1/transcribe/status');
  assert.equal(calls1[1].url, 'http://127.0.0.1:7730/v1/transcribe');
  ctrl1.destroy();

  // 2. Absent service:speech2text in auto mode uses Web Speech cleanly; unreachable in server mode fails cleanly.
  const s2 = makeSurface('', 0);
  const { FakeSpeechRecognition, instances } = makeFakeSpeechRecognitionClass();
  const ctrl2 = createSpeech2TextController({
    surface: s2,
    env: {
      speechRecognitionCtor: FakeSpeechRecognition,
      discoverService: true,
      fetch: async () => new Response(JSON.stringify({ result: { Node: null } }), { status: 200 }),
    },
    onStateChange: () => {},
  });
  ctrl2.start();
  assert.equal(instances.length, 1);
  instances[0].emitResult([{ isFinal: true, length: 1, 0: { transcript: 'web speech fallback' } }], 0);
  assert.equal(s2.getValue(), 'web speech fallback');
  ctrl2.destroy();

  // 3. Unreachable / absent service:speech2text during MediaRecorder fallback fails cleanly with 0 console errors/rejections.
  const s2b = makeSurface('', 0);
  const f2b = makeFakeSpeechRecognitionClass();
  const consoleErrs = [];
  const origConsoleErr = console.error;
  console.error = (...args) => consoleErrs.push(args.join(' '));
  try {
    const ctrl2b = createSpeech2TextController({
      surface: s2b,
      env: {
        speechRecognitionCtor: f2b.FakeSpeechRecognition,
        discoverService: true,
        hasMediaRecorder: true,
        getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
        createMediaRecorder: () => {
          throw new Error('must not start recorder when capability server is absent');
        },
        fetch: async () => new Response(JSON.stringify({ result: { Node: null } }), { status: 200 }),
      },
      onStateChange: () => {},
    });
    ctrl2b.start();
    f2b.instances[0].emitError('network');
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(ctrl2b.getState().phase, 'error');
    assert.equal(consoleErrs.length, 0);
    ctrl2b.destroy();
  } finally {
    console.error = origConsoleErr;
  }

  // 4. agent_only / insecure serviceDescriptor is rejected fail-closed without network calls.
  const s3 = makeSurface('', 0);
  let netCalls = 0;
  const ctrl3 = createSpeech2TextController({
    surface: s3,
    initialConfig: {
      enabled: true,
      provider: 'server',
      language: '',
      continuous: true,
      interim_results: true,
      max_duration_secs: 60,
    },
    env: {
      serviceDescriptor: {
        endpoint_url: 'http://remote.example.com/v1',
        exposure: 'client_accessible',
      },
      hasMediaRecorder: true,
      getUserMedia: async () => ({ getTracks: () => [{ stop() {} }] }),
      createMediaRecorder: () => {
        throw new Error('must not start recorder for invalid descriptor');
      },
      fetch: async () => {
        netCalls += 1;
        throw new Error('must not fetch');
      },
    },
    onStateChange: () => {},
  });
  ctrl3.start();
  await new Promise((r) => setTimeout(r, 25));
  assert.equal(netCalls, 0);
  assert.equal(ctrl3.getState().phase, 'error');
  ctrl3.destroy();
});
