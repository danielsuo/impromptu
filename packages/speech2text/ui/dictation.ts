import type { ImpClient } from '@imp/core/host/client';
import type { SpeechTarget, TokenCacheEntry } from './service.js';

export type DictationProvider = 'auto' | 'web_speech' | 'gemini' | 'openai' | 'server';

export interface Speech2TextConfig {
  readonly enabled: boolean;
  readonly provider: DictationProvider;
  readonly language: string;
  readonly endpoint?: string;
  readonly continuous: boolean;
  readonly interim_results: boolean;
  readonly max_duration_secs: number;
}

export const DEFAULT_SPEECH2TEXT_CONFIG: Speech2TextConfig = {
  enabled: true,
  provider: 'auto',
  language: '',
  continuous: true,
  interim_results: true,
  max_duration_secs: 60,
};

export interface TranscribeStatusResponse {
  readonly enabled: boolean;
  readonly provider: string;
  readonly model?: string | null;
  readonly max_bytes?: number;
  readonly max_duration_secs?: number;
}

export interface SpeechServiceDescriptor {
  readonly slug?: string;
  readonly capability?: string;
  readonly endpoint_url: string;
  readonly exposure?: 'client_accessible' | 'agent_only' | string;
  readonly auth_mode?: 'store_token_exchange' | 'bearer' | string;
  readonly audience?: string;
  readonly required_scopes?: readonly string[];
}

export type DictationPhase = 'idle' | 'recording' | 'transcribing' | 'error';

export interface DictationUiState {
  readonly phase: DictationPhase;
  readonly enabled: boolean;
  readonly supported: boolean;
  readonly offline?: boolean;
  readonly message: string;
  readonly errorId: number;
}

export interface TextInputSurface {
  getValue(): string;
  setValue(next: string, cursorPos: number): void;
  getSelection(): { readonly start: number; readonly end: number };
  focus?(): void;
}

export interface SpeechRecognitionAlternativeLike {
  readonly transcript?: string;
}

export interface SpeechRecognitionResultLike {
  readonly isFinal?: boolean;
  readonly length: number;
  [index: number]: SpeechRecognitionAlternativeLike | undefined;
}

export interface SpeechRecognitionResultListLike {
  readonly length: number;
  [index: number]: SpeechRecognitionResultLike | undefined;
}

export interface SpeechRecognitionEventLike {
  readonly resultIndex?: number;
  readonly results?: SpeechRecognitionResultListLike;
}

export interface SpeechRecognitionErrorEventLike {
  readonly error?: string;
  readonly message?: string;
}

export interface SpeechRecognitionLike {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((ev: SpeechRecognitionEventLike) => void) | null;
  onerror: ((ev: SpeechRecognitionErrorEventLike) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort?(): void;
}

export type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

export interface MediaTrackLike {
  stop(): void;
}

export interface MediaStreamLike {
  getTracks(): readonly MediaTrackLike[];
}

export interface MediaRecorderLike {
  readonly mimeType?: string;
  readonly state?: string;
  ondataavailable: ((ev: { readonly data?: Blob }) => void) | null;
  onstop: (() => void) | null;
  onerror: (() => void) | null;
  start(timeslice?: number): void;
  stop(): void;
}

export interface DictationEnv {
  readonly speechRecognitionCtor?: SpeechRecognitionCtor | null;
  readonly navigatorLanguage?: string;
  readonly isSecureContext?: boolean;
  readonly isCoarsePointer?: boolean;
  readonly hasMediaRecorder?: boolean;
  readonly isTypeSupported?: (mime: string) => boolean;
  readonly getUserMedia?: (() => Promise<MediaStreamLike>) | null;
  readonly createMediaRecorder?:
    | ((stream: MediaStreamLike, opts?: { readonly mimeType?: string }) => MediaRecorderLike)
    | null;
  readonly client?: ImpClient | undefined;
  readonly fetch?: typeof globalThis.fetch | undefined;
  readonly serviceUrl?: string | undefined;
  readonly serviceDescriptor?: SpeechServiceDescriptor | null | undefined;
  readonly serviceToken?: string | undefined;
  readonly getServiceToken?: ((desc: SpeechServiceDescriptor | null) => Promise<string | null>) | undefined;
  readonly discoverService?: boolean | undefined;
  readonly legacyFallback?: boolean | undefined;
  readonly isOffline?: () => boolean;
  readonly setTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  readonly clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
}

export interface DictationSessionState {
  readonly epoch: number;
  committedCount: number;
  interimSpan: { start: number; end: number } | null;
  readonly lastInterimByIndex: Map<number, string>;
  readonly suppressedByIndex: Map<number, string>;
  lastAppliedValue: string;
  lastAppliedPos: number;
  gotAnyResult: boolean;
  applying: boolean;
  stopped: boolean;
  cancelled: boolean;
  rec: SpeechRecognitionLike | null;
  mediaRecorder: MediaRecorderLike | null;
  mediaStream: MediaStreamLike | null;
  timerId: ReturnType<typeof setTimeout> | null;
}

export function normalizeSpeech2TextConfig(raw: unknown): Speech2TextConfig {
  const rec = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {};
  const enabled = typeof rec['enabled'] === 'boolean' ? rec['enabled'] : true;
  const provRaw = typeof rec['provider'] === 'string' ? rec['provider'].trim().toLowerCase() : 'auto';
  const provider: DictationProvider =
    provRaw === 'web_speech' ||
    provRaw === 'gemini' ||
    provRaw === 'openai' ||
    provRaw === 'server'
      ? provRaw
      : 'auto';
  const language = typeof rec['language'] === 'string' ? rec['language'].trim() : '';
  const endpoint = typeof rec['endpoint'] === 'string' ? rec['endpoint'].trim() : '';
  const continuous = typeof rec['continuous'] === 'boolean' ? rec['continuous'] : true;
  const interim_results =
    typeof rec['interim_results'] === 'boolean' ? rec['interim_results'] : true;
  const durRaw = typeof rec['max_duration_secs'] === 'number' ? rec['max_duration_secs'] : 60;
  const max_duration_secs = Number.isFinite(durRaw)
    ? Math.max(5, Math.min(300, Math.round(durRaw)))
    : 60;
  return {
    enabled,
    provider,
    language,
    ...(endpoint ? { endpoint } : {}),
    continuous,
    interim_results,
    max_duration_secs,
  };
}

export function readSpeech2TextConfig(
  settingsSnapshot: unknown,
  disabledPlugins?: readonly string[],
): Speech2TextConfig {
  const disabledByList = Boolean(disabledPlugins?.includes('speech2text'));
  if (!settingsSnapshot || typeof settingsSnapshot !== 'object') {
    return disabledByList
      ? { ...DEFAULT_SPEECH2TEXT_CONFIG, enabled: false }
      : DEFAULT_SPEECH2TEXT_CONFIG;
  }
  const snap = settingsSnapshot as Record<string, unknown>;
  let parsed: Speech2TextConfig | null = null;

  if (Array.isArray(snap['sections'])) {
    const collected: Record<string, unknown> = {};
    let found = false;
    const absorbField = (field: unknown): void => {
      if (!field || typeof field !== 'object') return;
      const f = field as Record<string, unknown>;
      const path = typeof f['path'] === 'string' ? f['path'] : '';
      let key = '';
      if (path.startsWith('plugins.speech2text.')) {
        key = path.slice('plugins.speech2text.'.length);
      } else if (path.startsWith('speech2text.')) {
        key = path.slice('speech2text.'.length);
      }
      if (!key) return;
      found = true;
      if (f['effectiveValue'] !== undefined) {
        collected[key] = f['effectiveValue'];
      } else if (f['value'] !== undefined) {
        collected[key] = f['value'];
      }
    };
    for (const sec of snap['sections']) {
      if (!sec || typeof sec !== 'object') continue;
      const s = sec as Record<string, unknown>;
      absorbField(s['enabledField']);
      if (Array.isArray(s['fields'])) {
        for (const f of s['fields']) absorbField(f);
      }
    }
    if (found) {
      parsed = normalizeSpeech2TextConfig(collected);
    }
  }

  if (!parsed) {
    const plugins =
      snap['plugins'] && typeof snap['plugins'] === 'object'
        ? (snap['plugins'] as Record<string, unknown>)
        : null;
    const fromPlugin = plugins?.['speech2text'];
    if (fromPlugin && typeof fromPlugin === 'object') {
      parsed = normalizeSpeech2TextConfig(fromPlugin);
    } else if (snap['speech2text'] && typeof snap['speech2text'] === 'object') {
      parsed = normalizeSpeech2TextConfig(snap['speech2text']);
    }
  }

  const base = parsed ?? DEFAULT_SPEECH2TEXT_CONFIG;
  return disabledByList ? { ...base, enabled: false } : base;
}

export function spliceAtSpan(
  cur: string,
  spanStart: number,
  spanEnd: number,
  rawText: string,
): {
  readonly next: string;
  readonly pos: number;
  readonly spanStart: number;
  readonly spanEnd: number;
} {
  const s = Math.max(0, Math.min(cur.length, spanStart));
  const e = Math.max(s, Math.min(cur.length, spanEnd));
  const text = rawText.trim();
  const before = cur.slice(0, s);
  const after = cur.slice(e);
  if (!text) {
    return { next: before + after, pos: s, spanStart: s, spanEnd: s };
  }
  const needPre =
    before.length > 0 &&
    !/[\s\n(\[{"']$/.test(before) &&
    !/^[,.;:!?)\]}"'\n]/.test(text);
  const needPost =
    after.length > 0 &&
    !/^[\s\n,.;:!?)\]}"']/.test(after) &&
    !/\s$/.test(text);
  const insert = (needPre ? ' ' : '') + text + (needPost ? ' ' : '');
  const next = before + insert + after;
  const pos = s + (needPre ? 1 : 0) + text.length;
  return { next, pos, spanStart: s, spanEnd: s + insert.length };
}

export function stripSuppressedPrefix(
  suppressed: ReadonlyMap<number, string>,
  idx: number,
  rawText: string,
): string {
  const text = rawText.trim();
  if (!text) return '';
  const supp = suppressed.get(idx);
  if (!supp) return text;
  const lowText = text.toLowerCase();
  const lowSupp = supp.toLowerCase();
  if (lowText === lowSupp) return '';
  if (lowText.startsWith(lowSupp)) {
    const ch = text.charAt(supp.length);
    if (ch === '' || /[\s,.;:!?)]/.test(ch)) {
      return text.slice(supp.length).replace(/^[\s,.;:!?]+/, '').trim();
    }
  }
  const textWords = text.split(/\s+/).filter(Boolean);
  const suppWords = supp.split(/\s+/).filter(Boolean);
  if (textWords.length <= suppWords.length) {
    return '';
  }
  return textWords.slice(suppWords.length).join(' ');
}

function wordCount(s: string): number {
  return s.trim().split(/\s+/).filter(Boolean).length;
}

export function detachInterimToSuppressed(session: DictationSessionState, curValue: string, curPos?: number): void {
  if (session.interimSpan !== null || session.lastInterimByIndex.size > 0) {
    for (const [idx, txt] of session.lastInterimByIndex.entries()) {
      const prev = session.suppressedByIndex.get(idx);
      if (!prev || wordCount(txt) >= wordCount(prev)) {
        session.suppressedByIndex.set(idx, txt);
      }
    }
    session.lastInterimByIndex.clear();
    session.interimSpan = null;
  }
  session.lastAppliedValue = curValue;
  if (typeof curPos === 'number') {
    session.lastAppliedPos = curPos;
  }
}

export function detectExternalChange(
  session: DictationSessionState,
  surface: Pick<TextInputSurface, 'getValue' | 'getSelection'>,
): boolean {
  if (session.applying) return false;
  const cur = surface.getValue();
  const sel = surface.getSelection();
  if (cur !== session.lastAppliedValue) {
    detachInterimToSuppressed(session, cur, sel.start);
    return true;
  }
  if (
    session.interimSpan !== null &&
    (sel.start !== sel.end || sel.start !== session.lastAppliedPos)
  ) {
    detachInterimToSuppressed(session, cur, sel.start);
    return true;
  }
  return false;
}

export interface Speech2TextController {
  readonly isActive: () => boolean;
  readonly isFlushing: () => boolean;
  readonly getState: () => DictationUiState;
  updateConfig: (cfg: Speech2TextConfig) => void;
  setOffline: (offline: boolean) => void;
  toggle: () => void;
  start: () => void;
  cancel: () => void;
  stopOnSend: () => void;
  syncExternalChange: (force?: boolean) => void;
  destroy: () => void;
}

const MEDIA_MIME_CANDIDATES = [
  'audio/webm;codecs=opus',
  'audio/webm',
  'audio/ogg;codecs=opus',
  'audio/mp4',
] as const;

const WEB_SPEECH_FLUSH_TIMEOUT_MS = 500;
const NO_SVC: TranscribeStatusResponse = { enabled: false, provider: 'none' };

type ReleaseMode = 'cancel' | 'stop_immediate' | 'stop_flush';

function defaultEnv(): DictationEnv {
  const g = globalThis as unknown as Record<string, unknown>;
  const ctor = (g['SpeechRecognition'] ?? g['webkitSpeechRecognition'] ?? null) as
    | SpeechRecognitionCtor
    | null;
  const nav = typeof navigator !== 'undefined' ? navigator : undefined;
  const win = typeof window !== 'undefined' ? window : undefined;
  const getUserMedia = nav?.mediaDevices?.getUserMedia
    ? () => nav.mediaDevices.getUserMedia({ audio: true }) as Promise<MediaStreamLike>
    : null;
  const mrCtor = g['MediaRecorder'] as
    | ((new (s: MediaStreamLike, opts?: { readonly mimeType?: string }) => MediaRecorderLike) & {
        isTypeSupported?: (mime: string) => boolean;
      })
    | undefined;
  const isCoarsePointer = Boolean(win?.matchMedia?.('(any-pointer: coarse)').matches);
  return {
    speechRecognitionCtor: ctor,
    navigatorLanguage: nav?.language || 'en-US',
    isSecureContext: win ? Boolean(win.isSecureContext) : true,
    isCoarsePointer,
    hasMediaRecorder: typeof mrCtor === 'function' && Boolean(getUserMedia),
    isTypeSupported: (m: string) =>
      typeof mrCtor?.isTypeSupported === 'function' ? mrCtor.isTypeSupported(m) : false,
    getUserMedia,
    createMediaRecorder: mrCtor ? (s, opts) => (opts ? new mrCtor(s, opts) : new mrCtor(s)) : null,
    fetch: undefined,
    setTimer: (fn, ms) => globalThis.setTimeout(fn, ms),
    clearTimer: (id) => globalThis.clearTimeout(id),
  };
}

export function createSpeech2TextController(opts: {
  readonly surface: TextInputSurface;
  readonly client?: ImpClient;
  readonly initialConfig?: Speech2TextConfig;
  readonly env?: DictationEnv;
  readonly onStateChange: (state: DictationUiState) => void;
}): Speech2TextController {
  const env = opts.env ? { ...defaultEnv(), ...opts.env } : defaultEnv();
  const client = opts.client ?? env.client;
  const doFetch: ((path: string, init?: RequestInit) => Promise<Response>) | undefined = client
    ? (path, init) => client.fetch(path, init)
    : env.fetch;
  let config = opts.initialConfig ?? DEFAULT_SPEECH2TEXT_CONFIG;
  let epoch = 0;
  let active: DictationSessionState | null = null;
  let stoppingSession: DictationSessionState | null = null;
  let flushingSession: DictationSessionState | null = null;
  let flushSel: { readonly start: number; readonly end: number } | null = null;
  let startingMedia = false;
  let statusCache: TranscribeStatusResponse | null = null;
  const targetCache: { current: SpeechTarget | null } = { current: null };
  const tokenCache: { current: TokenCacheEntry | null } = { current: null };
  let serviceMod: typeof import('./service.js') | null = null;
  let speechBlocked = false;
  let lastError = '';
  let errorId = 0;
  let uploadAbort: AbortController | null = null;
  let transcribing = false;
  let destroyed = false;
  let offlineFlag = false;

  const isOfflineNow = (): boolean => offlineFlag || Boolean(env.isOffline?.());

  const setError = (msg: string): void => {
    lastError = msg;
    errorId += 1;
  };

  const clearError = (): void => {
    lastError = '';
  };

  const isSupported = (): boolean => {
    const hasWebSpeech = typeof env.speechRecognitionCtor === 'function';
    const hasMedia = Boolean(env.hasMediaRecorder && env.getUserMedia && env.createMediaRecorder);
    if (config.provider === 'web_speech') return hasWebSpeech;
    if (config.provider === 'gemini' || config.provider === 'openai' || config.provider === 'server') {
      return hasMedia;
    }
    return hasWebSpeech || hasMedia;
  };

  const buildState = (): DictationUiState => {
    const supported = isSupported();
    const offline = isOfflineNow();
    if (!config.enabled) {
      return { phase: 'idle', enabled: false, supported, offline, message: '', errorId };
    }
    if (transcribing || stoppingSession) {
      return { phase: 'transcribing', enabled: true, supported, offline, message: 'Transcribing…', errorId };
    }
    if (active || startingMedia) {
      return {
        phase: 'recording',
        enabled: true,
        supported,
        offline,
        message: env.isCoarsePointer ? 'Listening…' : 'Listening… · Esc to cancel',
        errorId,
      };
    }
    if (lastError) {
      return { phase: 'error', enabled: true, supported, offline, message: lastError, errorId };
    }
    return { phase: 'idle', enabled: true, supported, offline, message: '', errorId };
  };

  const emitState = (): void => {
    if (!destroyed) {
      opts.onStateChange(buildState());
    }
  };

  const clearSessionTimer = (s: DictationSessionState | null): void => {
    if (s && s.timerId !== null && env.clearTimer) {
      env.clearTimer(s.timerId);
      s.timerId = null;
    }
  };

  const stopMediaTracks = (stream: MediaStreamLike | null): void => {
    if (!stream) return;
    try {
      for (const t of stream.getTracks()) {
        try {
          t.stop();
        } catch {}
      }
    } catch {}
  };

  const hasFlushConflict = (s: DictationSessionState): boolean => {
    if (detectExternalChange(s, opts.surface)) return true;
    const sel = opts.surface.getSelection();
    if (flushSel) {
      return sel.start !== flushSel.start || sel.end !== flushSel.end;
    }
    return sel.start !== sel.end || sel.start !== s.lastAppliedPos;
  };

  const abortFlushing = (): void => {
    const f = flushingSession;
    if (!f) return;
    flushingSession = null;
    flushSel = null;
    epoch += 1;
    f.stopped = true;
    f.cancelled = true;
    clearSessionTimer(f);
    if (f.rec) {
      f.rec.onresult = null;
      f.rec.onerror = null;
      f.rec.onend = null;
      try {
        if (typeof f.rec.abort === 'function') {
          f.rec.abort();
        } else {
          f.rec.stop();
        }
      } catch {}
      f.rec = null;
    }
  };

  const releaseActive = (mode: ReleaseMode): void => {
    const cancel = mode === 'cancel';
    const flushWebSpeech = mode === 'stop_flush';
    abortFlushing();
    const s = active;
    active = null;
    const keepMediaTranscribe =
      mode === 'stop_flush' && Boolean(s?.mediaRecorder && s.mediaRecorder.state !== 'inactive');
    const keepWebSpeechFlush = flushWebSpeech && Boolean(s?.rec);
    if (!keepMediaTranscribe && !keepWebSpeechFlush) {
      epoch += 1;
      transcribing = false;
      if (uploadAbort) {
        uploadAbort.abort();
        uploadAbort = null;
      }
      if (stoppingSession) {
        const pending = stoppingSession;
        stoppingSession = null;
        pending.cancelled = true;
        clearSessionTimer(pending);
        if (pending.mediaRecorder) {
          pending.mediaRecorder.ondataavailable = null;
          pending.mediaRecorder.onstop = null;
          pending.mediaRecorder.onerror = null;
          pending.mediaRecorder = null;
        }
        stopMediaTracks(pending.mediaStream);
        pending.mediaStream = null;
      }
    }
    startingMedia = false;
    if (!s) {
      emitState();
      return;
    }
    clearSessionTimer(s);
    if (s.rec) {
      if (keepWebSpeechFlush) {
        detectExternalChange(s, opts.surface);
        flushingSession = s;
        const sel = opts.surface.getSelection();
        flushSel = { start: sel.start, end: sel.end };
        if (env.setTimer) {
          s.timerId = env.setTimer(() => {
            if (flushingSession === s) {
              abortFlushing();
            }
          }, WEB_SPEECH_FLUSH_TIMEOUT_MS);
        }
        try {
          s.rec.stop();
        } catch {
          abortFlushing();
        }
        emitState();
        return;
      }
      s.stopped = true;
      s.cancelled = cancel;
      s.rec.onresult = null;
      s.rec.onerror = null;
      s.rec.onend = null;
      try {
        if (cancel && typeof s.rec.abort === 'function') {
          s.rec.abort();
        } else {
          s.rec.stop();
        }
      } catch {
        try {
          s.rec.abort?.();
        } catch {}
      }
      s.rec = null;
    } else {
      s.stopped = true;
      s.cancelled = cancel;
    }
    if (s.mediaRecorder) {
      if (cancel || !keepMediaTranscribe) {
        s.mediaRecorder.ondataavailable = null;
        s.mediaRecorder.onstop = null;
        s.mediaRecorder.onerror = null;
      } else {
        stoppingSession = s;
      }
      let stopThrew = false;
      try {
        if (s.mediaRecorder.state !== 'inactive') {
          s.mediaRecorder.stop();
        }
      } catch {
        stopThrew = true;
      }
      if (cancel || stopThrew || !keepMediaTranscribe) {
        if (stoppingSession === s) stoppingSession = null;
        if (s.mediaRecorder) {
          s.mediaRecorder.ondataavailable = null;
          s.mediaRecorder.onstop = null;
          s.mediaRecorder.onerror = null;
          s.mediaRecorder = null;
        }
        stopMediaTracks(s.mediaStream);
        s.mediaStream = null;
      }
    } else if (s.mediaStream) {
      stopMediaTracks(s.mediaStream);
      s.mediaStream = null;
    }
    emitState();
  };

  const loadServiceMod = async (): Promise<typeof import('./service.js')> =>
    (serviceMod ??= await import('./service.js'));

  const fetchTranscribeStatus = async (): Promise<TranscribeStatusResponse> => {
    if (statusCache) return statusCache;
    if (isOfflineNow()) return NO_SVC;
    const mod = await loadServiceMod();
    const parsed = await mod.resolveAndFetchStatus({
      env,
      client,
      provider: config.provider,
      endpoint: config.endpoint,
      doFetch,
      targetCache,
      tokenCache,
    });
    if (parsed.enabled) statusCache = parsed;
    return parsed;
  };

  const commitSplice = (
    s: DictationSessionState,
    cur: string,
    next: string,
    pos: number,
  ): void => {
    if (next === cur && pos === s.lastAppliedPos) {
      const sel = opts.surface.getSelection();
      if (sel.start === pos && sel.end === pos) {
        s.lastAppliedValue = cur;
        s.lastAppliedPos = pos;
        if (flushingSession === s) {
          flushSel = { start: pos, end: pos };
        }
        return;
      }
    }
    s.applying = true;
    try {
      opts.surface.setValue(next, pos);
    } finally {
      s.applying = false;
    }
    s.lastAppliedValue = opts.surface.getValue();
    s.lastAppliedPos = pos;
    if (flushingSession === s) {
      const sel = opts.surface.getSelection();
      flushSel = { start: sel.start, end: sel.end };
    }
  };

  const applySplice = (
    s: DictationSessionState,
    spanStart: number,
    spanEnd: number,
    text: string,
  ): {
    readonly next: string;
    readonly pos: number;
    readonly spanStart: number;
    readonly spanEnd: number;
  } => {
    const cur = opts.surface.getValue();
    const res = spliceAtSpan(cur, spanStart, spanEnd, text);
    commitSplice(s, cur, res.next, res.pos);
    return res;
  };

  const startMediaRecorderFallback = async (): Promise<void> => {
    if (destroyed || !config.enabled) return;
    if (isOfflineNow()) {
      setError('Unavailable offline');
      emitState();
      return;
    }
    if (env.isSecureContext === false) {
      setError('Dictation requires HTTPS or localhost.');
      emitState();
      return;
    }
    if (!env.hasMediaRecorder || !env.getUserMedia || !env.createMediaRecorder) {
      setError('Microphone recording unavailable in this browser.');
      emitState();
      return;
    }
    const myEpoch = ++epoch;
    startingMedia = true;
    clearError();
    emitState();

    const status = await fetchTranscribeStatus();
    if (myEpoch !== epoch || destroyed || !config.enabled) {
      if (myEpoch === epoch) startingMedia = false;
      emitState();
      return;
    }
    if (!status.enabled) {
      startingMedia = false;
      setError('Speech-to-text server fallback is not configured.');
      emitState();
      return;
    }

    let stream: MediaStreamLike;
    try {
      stream = await env.getUserMedia();
    } catch {
      if (myEpoch === epoch) {
        startingMedia = false;
        setError('Microphone permission denied. Allow microphone access and retry.');
        emitState();
      }
      return;
    }
    if (myEpoch !== epoch || destroyed || !config.enabled) {
      stopMediaTracks(stream);
      return;
    }

    const chosenMime = MEDIA_MIME_CANDIDATES.find((m) => env.isTypeSupported?.(m));
    let mr: MediaRecorderLike;
    try {
      mr = env.createMediaRecorder(stream, chosenMime ? { mimeType: chosenMime } : undefined);
    } catch {
      stopMediaTracks(stream);
      if (myEpoch === epoch) {
        startingMedia = false;
        setError('Unable to start audio recorder.');
        emitState();
      }
      return;
    }
    const chunks: Blob[] = [];
    const initSel = opts.surface.getSelection();
    const s: DictationSessionState = {
      epoch: myEpoch,
      committedCount: 0,
      interimSpan: null,
      lastInterimByIndex: new Map(),
      suppressedByIndex: new Map(),
      lastAppliedValue: opts.surface.getValue(),
      lastAppliedPos: initSel.start,
      gotAnyResult: false,
      applying: false,
      stopped: false,
      cancelled: false,
      rec: null,
      mediaRecorder: mr,
      mediaStream: stream,
      timerId: null,
    };
    active = s;
    startingMedia = false;

    const maxMs = Math.max(
      5000,
      Math.min(300_000, (status.max_duration_secs ?? config.max_duration_secs) * 1000),
    );
    if (env.setTimer) {
      s.timerId = env.setTimer(() => {
        if (active === s && !s.stopped) {
          releaseActive('stop_flush');
        }
      }, maxMs);
    }

    mr.ondataavailable = (ev) => {
      if (s.cancelled) return;
      if (ev.data && ev.data.size > 0) {
        chunks.push(ev.data);
      }
    };
    mr.onerror = () => {
      if (s.cancelled) return;
      stopMediaTracks(s.mediaStream);
      s.mediaStream = null;
      s.mediaRecorder = null;
      clearSessionTimer(s);
      if (active === s) active = null;
      if (stoppingSession === s) stoppingSession = null;
      setError('Audio recording failed.');
      emitState();
    };
    mr.onstop = () => {
      clearSessionTimer(s);
      stopMediaTracks(s.mediaStream);
      s.mediaStream = null;
      const mimeType = mr.mimeType || chosenMime || 'audio/webm';
      s.mediaRecorder = null;
      if (active === s) active = null;
      if (stoppingSession === s) stoppingSession = null;
      if (s.cancelled || myEpoch !== epoch || destroyed) {
        emitState();
        return;
      }
      const blob = new Blob(chunks, { type: mimeType });
      const activeTarget = targetCache.current;
      const canSend = activeTarget?.kind === 'service' || Boolean(doFetch);
      if (!blob.size || !canSend) {
        emitState();
        return;
      }
      if (isOfflineNow()) {
        setError('Unavailable offline');
        emitState();
        return;
      }
      const maxBytes = status.max_bytes ?? 2 * 1024 * 1024;
      if (blob.size > maxBytes) {
        const limitLabel =
          maxBytes >= 1024 * 1024
            ? `${Math.round(maxBytes / (1024 * 1024))} MB`
            : `${maxBytes} bytes`;
        setError(`Recording exceeds ${limitLabel} limit.`);
        emitState();
        return;
      }
      transcribing = true;
      const ac = typeof AbortController === 'function' ? new AbortController() : null;
      uploadAbort = ac;
      emitState();
      const uploadReq: RequestInit = {
        method: 'POST',
        headers: { 'content-type': mimeType },
        body: blob,
        ...(ac ? { signal: ac.signal } : {}),
      };
      const sendUpload =
        activeTarget?.kind === 'service'
          ? loadServiceMod().then((m) =>
              m.serviceFetch(env, doFetch, activeTarget.v1Base, '/transcribe', activeTarget.desc, tokenCache, uploadReq),
            )
          : doFetch!('/api/transcribe', uploadReq);
      void sendUpload
        .then(async (resp) => {
          if (myEpoch !== epoch || s.cancelled || destroyed) return;
          if (!resp.ok) {
            if (resp.status === 401) tokenCache.current = null;
            const raw = await resp.text().catch(() => '');
            if (myEpoch !== epoch || s.cancelled || destroyed) return;
            let msg = raw;
            try {
              const parsed = JSON.parse(raw) as { readonly error?: unknown };
              if (typeof parsed.error === 'string' && parsed.error.trim()) {
                msg = parsed.error.trim();
              }
            } catch {}
            setError(msg || `Transcription failed (${resp.status})`);
            return;
          }
          const body = (await resp.json()) as { readonly text?: unknown };
          if (myEpoch !== epoch || s.cancelled || destroyed) return;
          const text = typeof body.text === 'string' ? body.text.trim() : '';
          if (text) {
            const sel = opts.surface.getSelection();
            applySplice(s, sel.start, sel.end, text);
          }
        })
        .catch(() => {
          if (myEpoch === epoch && !s.cancelled && !destroyed) {
            setError('Transcription request failed.');
          }
        })
        .finally(() => {
          if (uploadAbort === ac) uploadAbort = null;
          if (myEpoch === epoch) {
            transcribing = false;
            emitState();
          }
        });
    };

    try {
      mr.start();
      emitState();
    } catch {
      stopMediaTracks(stream);
      s.mediaStream = null;
      s.mediaRecorder = null;
      clearSessionTimer(s);
      active = null;
      setError('Unable to start audio recorder.');
      emitState();
    }
  };

  const startWebSpeech = (): boolean => {
    if (env.isSecureContext === false) {
      setError('Dictation requires HTTPS or localhost.');
      emitState();
      return false;
    }
    const Ctor = env.speechRecognitionCtor;
    if (typeof Ctor !== 'function') return false;
    const myEpoch = ++epoch;
    let rec: SpeechRecognitionLike;
    try {
      rec = new Ctor();
    } catch {
      if (config.provider === 'auto') {
        speechBlocked = true;
        void startMediaRecorderFallback();
        return true;
      }
      setError('Unable to start speech recognition.');
      emitState();
      return false;
    }
    rec.lang = config.language || env.navigatorLanguage || 'en-US';
    rec.continuous = config.continuous;
    rec.interimResults = config.interim_results;

    const initSel = opts.surface.getSelection();
    const s: DictationSessionState = {
      epoch: myEpoch,
      committedCount: 0,
      interimSpan: null,
      lastInterimByIndex: new Map(),
      suppressedByIndex: new Map(),
      lastAppliedValue: opts.surface.getValue(),
      lastAppliedPos: initSel.start,
      gotAnyResult: false,
      applying: false,
      stopped: false,
      cancelled: false,
      rec,
      mediaRecorder: null,
      mediaStream: null,
      timerId: null,
    };
    active = s;
    clearError();

    if (env.setTimer) {
      s.timerId = env.setTimer(() => {
        if (active === s && !s.stopped) {
          releaseActive('stop_flush');
        }
      }, config.max_duration_secs * 1000);
    }

    rec.onresult = (ev) => {
      if (s.stopped || s.cancelled || myEpoch !== epoch || destroyed) return;
      const isFlushing = flushingSession === s;
      if (!isFlushing && active !== s) return;
      const results = ev.results;
      if (!results) return;

      // Sync any user edits or cursor moves before applying incoming results.
      // During a post-stop flush window, any conflicting edit/move cancels the flush immediately.
      if (isFlushing ? hasFlushConflict(s) : (detectExternalChange(s, opts.surface), false)) {
        abortFlushing();
        return;
      }

      const total = results.length;
      if (s.committedCount > total) {
        s.committedCount = 0;
        s.suppressedByIndex.clear();
        s.lastInterimByIndex.clear();
        s.interimSpan = null;
      }

      // 1. Advance contiguous finalized slots starting from committedCount.
      const finParts: string[] = [];
      let finIdx = s.committedCount;
      while (finIdx < total) {
        const res = results[finIdx];
        if (!res || !res.isFinal) break;
        const alt = res[0];
        const rawT = typeof alt?.transcript === 'string' ? alt.transcript.trim() : '';
        const t = stripSuppressedPrefix(s.suppressedByIndex, finIdx, rawT);
        s.suppressedByIndex.delete(finIdx);
        s.lastInterimByIndex.delete(finIdx);
        if (t) finParts.push(t);
        finIdx += 1;
      }
      s.committedCount = finIdx;

      // 2. Collect all remaining non-final / trailing slots into one combined interim tail.
      const intmParts: string[] = [];
      if (config.interim_results) {
        for (let j = s.committedCount; j < total; j += 1) {
          const res = results[j];
          if (!res) continue;
          const alt = res[0];
          const rawT = typeof alt?.transcript === 'string' ? alt.transcript.trim() : '';
          const t = stripSuppressedPrefix(s.suppressedByIndex, j, rawT);
          if (t) intmParts.push(t);
          if (rawT) {
            const supp = s.suppressedByIndex.get(j);
            if (!supp || wordCount(rawT) >= wordCount(supp)) {
              s.lastInterimByIndex.set(j, rawT);
            }
          }
        }
      }

      const finText = finParts.join(' ');
      const intmText = intmParts.join(' ');
      if (finText || intmText) {
        s.gotAnyResult = true;
      }

      if (finText && intmText) {
        const span = s.interimSpan ?? opts.surface.getSelection();
        const cur = opts.surface.getValue();
        const finRes = spliceAtSpan(cur, span.start, span.end, finText);
        const intmRes = spliceAtSpan(finRes.next, finRes.pos, finRes.pos, intmText);
        commitSplice(s, cur, intmRes.next, intmRes.pos);
        s.interimSpan = { start: intmRes.spanStart, end: intmRes.spanEnd };
      } else if (finText) {
        const span = s.interimSpan ?? opts.surface.getSelection();
        applySplice(s, span.start, span.end, finText);
        s.interimSpan = null;
      } else if (intmText) {
        const span = s.interimSpan ?? opts.surface.getSelection();
        const intmRes = applySplice(s, span.start, span.end, intmText);
        s.interimSpan = { start: intmRes.spanStart, end: intmRes.spanEnd };
      } else if (s.interimSpan !== null) {
        // Interim hypothesis retracted (or fully suppressed) with no new text: erase stale span.
        applySplice(s, s.interimSpan.start, s.interimSpan.end, '');
        s.interimSpan = null;
      }
    };

    rec.onerror = (ev) => {
      if (s.stopped || s.cancelled || myEpoch !== epoch || destroyed) return;
      if (flushingSession === s) {
        abortFlushing();
        return;
      }
      const errCode = typeof ev.error === 'string' ? ev.error : '';
      if (errCode === 'aborted' || errCode === 'no-speech') {
        return;
      }
      const permanentBlock =
        errCode === 'service-not-allowed' || errCode === 'language-not-supported';
      const transientFallback = errCode === 'network' || errCode === 'audio-capture';
      const preResultFallback =
        !s.gotAnyResult && config.provider === 'auto' && (permanentBlock || transientFallback);
      rec.onresult = null;
      rec.onerror = null;
      rec.onend = null;
      try {
        rec.abort?.();
      } catch {}
      clearSessionTimer(s);
      s.stopped = true;
      s.rec = null;
      if (active === s) active = null;

      if (preResultFallback) {
        if (permanentBlock) {
          speechBlocked = true;
        }
        void startMediaRecorderFallback();
        return;
      }
      if (errCode === 'not-allowed') {
        setError('Microphone permission denied. Allow microphone access and retry.');
      } else {
        setError(errCode ? `Dictation error: ${errCode}` : 'Dictation error.');
      }
      emitState();
    };

    rec.onend = () => {
      if (s.stopped || s.cancelled || myEpoch !== epoch || destroyed) return;
      clearSessionTimer(s);
      rec.onresult = null;
      rec.onerror = null;
      rec.onend = null;
      s.stopped = true;
      s.rec = null;
      if (flushingSession === s) {
        flushingSession = null;
        flushSel = null;
        return;
      }
      if (active === s) active = null;
      emitState();
    };

    try {
      rec.start();
      emitState();
      return true;
    } catch {
      rec.onresult = null;
      rec.onerror = null;
      rec.onend = null;
      clearSessionTimer(s);
      active = null;
      if (config.provider === 'auto') {
        speechBlocked = true;
        void startMediaRecorderFallback();
        return true;
      }
      setError('Unable to start speech recognition.');
      emitState();
      return false;
    }
  };

  const start = (): void => {
    if (destroyed || !config.enabled) return;
    if (active || stoppingSession || startingMedia || transcribing) return;
    abortFlushing();
    if (isOfflineNow()) {
      setError('Unavailable offline');
      emitState();
      return;
    }
    if (env.isSecureContext === false) {
      setError('Dictation requires HTTPS or localhost.');
      emitState();
      return;
    }
    clearError();
    if (config.provider === 'gemini' || config.provider === 'openai' || config.provider === 'server') {
      void startMediaRecorderFallback();
      return;
    }
    if (!speechBlocked && typeof env.speechRecognitionCtor === 'function') {
      startWebSpeech();
      return;
    }
    if (config.provider === 'auto') {
      void startMediaRecorderFallback();
      return;
    }
    setError('Web Speech recognition is not supported in this browser.');
    emitState();
  };

  const toggle = (): void => {
    if (destroyed || !config.enabled) return;
    if (active || startingMedia) {
      releaseActive('stop_flush');
    } else if (!transcribing && !stoppingSession) {
      start();
    }
  };

  const cancel = (): void => {
    if (active || stoppingSession || startingMedia || transcribing) {
      releaseActive('cancel');
    } else if (flushingSession) {
      abortFlushing();
    } else if (lastError) {
      clearError();
      emitState();
    }
  };

  const stopOnSend = (): void => {
    if (active || stoppingSession || startingMedia || transcribing) {
      // Stop synchronously without erasing live text in the surface.
      releaseActive(
        active?.mediaRecorder || stoppingSession || startingMedia || transcribing
          ? 'cancel'
          : 'stop_immediate',
      );
    } else if (flushingSession) {
      abortFlushing();
    }
  };

  const syncExternalChange = (force = false): void => {
    if (flushingSession) {
      if (flushingSession.applying) return;
      if (force || hasFlushConflict(flushingSession)) {
        abortFlushing();
      }
      return;
    }
    if (active && !active.stopped) {
      if (force) {
        if (active.applying) return;
        const sel = opts.surface.getSelection();
        detachInterimToSuppressed(active, opts.surface.getValue(), sel.start);
      } else {
        detectExternalChange(active, opts.surface);
      }
    } else if (lastError) {
      clearError();
      emitState();
    }
  };

  const updateConfig = (next: Speech2TextConfig): void => {
    statusCache = null;
    targetCache.current = null;
    tokenCache.current = null;
    const wasEnabled = config.enabled;
    const providerChanged = config.provider !== next.provider;
    const langChanged = config.language !== next.language;
    if (providerChanged || langChanged) {
      speechBlocked = false;
    }
    config = next;
    if (
      (!next.enabled && wasEnabled) ||
      (providerChanged && (active || stoppingSession || flushingSession || startingMedia || transcribing))
    ) {
      releaseActive('cancel');
      return;
    }
    emitState();
  };

  const setOffline = (next: boolean): void => {
    const flag = Boolean(next);
    if (offlineFlag === flag) return;
    offlineFlag = flag;
    if (flag && (active?.mediaRecorder || stoppingSession || startingMedia || transcribing)) {
      releaseActive('cancel');
      return;
    }
    if (!flag && lastError === 'Unavailable offline') {
      clearError();
    }
    emitState();
  };

  const destroy = (): void => {
    releaseActive('cancel');
    destroyed = true;
  };

  return {
    isActive: () => Boolean(active || stoppingSession || startingMedia || transcribing),
    isFlushing: () => Boolean(flushingSession),
    getState: buildState,
    updateConfig,
    setOffline,
    toggle,
    start,
    cancel,
    stopOnSend,
    syncExternalChange,
    destroy,
  };
}
