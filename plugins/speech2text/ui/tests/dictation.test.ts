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
