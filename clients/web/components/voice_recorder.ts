// Shared lazy Live Audio Recording dialog (composing <imp-dialog>, <imp-badge>,
// <imp-button>, <imp-icon>, <imp-state-card>, <imp-callout>).
// Zero paired CSS (lazy adoptedStyleSheets strictly in @layer widgets), zero /api/ calls.

import { formatBytes } from '../core/format';
import { type BadgeTone, type ImpBadge, defineBadge } from './badge';
import { type ButtonVariant, type ImpButton, defineButton } from './button';
import { type CalloutTone, type ImpCallout, defineCallout } from './callout';
import './dialog.js';
import type { ImpDialog } from './dialog';
import { type IconName, type ImpIcon, defineIcon } from './icon';
import {
  type ImpNativeIntakeBridge,
  NATIVE_INTAKE_LIMITS,
  normalizeMicPermissionStatus,
} from './native_intake';
import { type ImpStateCard, defineStateCard } from './state_card';

export const RECORDER_BAR_COUNT = 16;
export const DEFAULT_RECORDING_MAX_BYTES = 8 * 1024 * 1024;
export const PREFERRED_AUDIO_MIMES: readonly string[] = Object.freeze([
  'audio/webm;codecs=opus',
  'audio/webm',
  'audio/mp4',
  'audio/ogg;codecs=opus',
  'audio/aac',
]);

export type VoiceRecorderPhase =
  | 'requesting'
  | 'recording'
  | 'paused'
  | 'ready'
  | 'sending'
  | 'denied'
  | 'unsupported'
  | 'error'
  | 'closed';

export interface IntakeDestination {
  readonly id: string;
  readonly label: string;
  readonly submitLabel: string;
  readonly icon?: IconName;
}

export interface RecorderTrackLike {
  stop(): void;
}

export interface RecorderStreamLike {
  getTracks(): readonly RecorderTrackLike[];
}

export interface RecorderInstanceLike {
  readonly mimeType?: string;
  readonly state?: string;
  ondataavailable: ((ev: { readonly data?: Blob }) => void) | null;
  onstop: (() => void) | null;
  onerror: ((ev?: unknown) => void) | null;
  start(timeslice?: number): void;
  stop(): void;
  pause?(): void;
  resume?(): void;
}

export interface RecorderLevelMeterLike {
  /** Fills `out` with normalized `[0, 1]` band amplitudes; returns false when silent/unavailable. */
  sample(out: Float32Array): boolean;
  close(): void;
}

export interface VoiceRecorderEnv {
  readonly isSecureContext?: boolean;
  readonly policyAllowsMic?: boolean;
  readonly hasMediaRecorder?: boolean;
  readonly isTypeSupported?: (mime: string) => boolean;
  readonly getUserMedia?: (() => Promise<RecorderStreamLike>) | null;
  readonly createMediaRecorder?:
    | ((stream: RecorderStreamLike, opts?: { readonly mimeType?: string }) => RecorderInstanceLike)
    | null;
  readonly createLevelMeter?: ((stream: RecorderStreamLike) => RecorderLevelMeterLike | null) | null;
  readonly createObjectUrl?: (blob: Blob) => string;
  readonly revokeObjectUrl?: (url: string) => void;
  readonly now?: () => number;
  readonly timesliceMs?: number;
}

export interface VoiceRecordingSubmission {
  readonly destination: string;
  readonly file: File;
  readonly blob: Blob;
  readonly mime: string;
  readonly durationMs: number;
  readonly size: number;
}

export interface IntakeSubmitResult {
  readonly ok: boolean;
  readonly error?: string;
}

export interface VoiceRecorderDialogOptions {
  readonly host: HTMLElement;
  readonly bridge?: Pick<ImpNativeIntakeBridge, 'checkMicrophonePermission' | 'requestMicrophonePermission'> | null;
  readonly destinations: readonly IntakeDestination[];
  readonly defaultDestination?: string;
  readonly maxBytes?: number;
  readonly notice?: string;
  readonly noticeTone?: CalloutTone;
  readonly env?: VoiceRecorderEnv;
  readonly onSubmit: (payload: VoiceRecordingSubmission) => Promise<IntakeSubmitResult | void>;
  readonly onSwitchToCapture?: () => void;
  readonly onClose?: (outcome: 'sent' | 'cancelled' | 'switched') => void;
  readonly signal?: AbortSignal;
}

export interface VoiceRecorderHandle {
  readonly dialog: ImpDialog;
  readonly phase: () => VoiceRecorderPhase;
  close(outcome?: 'cancelled'): void;
}

const RECORDER_CSS = `@layer widgets {
  .imp-vr-dialog .imp-dialog-surface {
    inline-size: min(26rem, calc(100vi - 2 * (var(--imp-space-3) + max(var(--imp-inset-left), var(--imp-inset-right)))));
  }
  .imp-vr-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3);
    min-inline-size: 0;
  }
  .imp-vr-stage {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--imp-space-3);
    padding-block: var(--imp-space-4);
    padding-inline: var(--imp-space-3);
    border: var(--imp-border-width) solid var(--imp-border-subtle);
    border-radius: var(--imp-radius-lg);
    background-color: var(--imp-surface-1);
  }
  .imp-vr-status-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
    inline-size: 100%;
    min-inline-size: 0;
  }
  .imp-vr-meta {
    color: var(--imp-fg-muted);
    font-size: var(--imp-fs-xs);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .imp-vr-timer {
    color: var(--imp-fg);
    font-family: var(--imp-font-mono);
    font-size: calc(var(--imp-fs-xl) * 1.65);
    font-weight: var(--imp-fw-semibold);
    font-variant-numeric: tabular-nums;
    line-height: 1.1;
    letter-spacing: 0.02em;
    white-space: nowrap;
  }
  .imp-vr-meter {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--imp-space-1);
    inline-size: 100%;
    max-inline-size: 16rem;
    block-size: 2.75rem;
    padding-inline: var(--imp-space-2);
  }
  .imp-vr-bar {
    flex: 1 1 0;
    max-inline-size: 0.375rem;
    block-size: 100%;
    border-radius: var(--imp-radius-full);
    background-color: var(--imp-border-strong);
    transform: scaleY(0.14);
    transform-origin: center;
    transition: transform var(--imp-duration-fast) var(--imp-ease-standard),
      opacity var(--imp-duration-fast) var(--imp-ease-standard);
    opacity: 0.55;
  }
  .imp-vr-stage[data-phase='recording'] .imp-vr-bar {
    background-color: var(--imp-danger);
    opacity: 0.9;
  }
  .imp-vr-stage[data-phase='paused'] .imp-vr-bar {
    background-color: var(--imp-warn);
    opacity: 0.65;
  }
  .imp-vr-stage[data-phase='ready'] .imp-vr-bar {
    background-color: var(--imp-ok);
    opacity: 0.75;
  }
  .imp-vr-stage[data-busy='true'] .imp-vr-pulse {
    animation: imp-vr-pulse 1.2s ease-in-out infinite;
  }
  @keyframes imp-vr-pulse {
    0%, 100% { opacity: 1; }
    50% { opacity: 0.45; }
  }
  .imp-vr-pulse {
    display: inline-block;
    inline-size: 0.5rem;
    block-size: 0.5rem;
    border-radius: var(--imp-radius-full);
    background-color: var(--imp-danger);
    flex-shrink: 0;
  }
  .imp-vr-status-left {
    display: inline-flex;
    align-items: center;
    gap: var(--imp-space-2);
    min-inline-size: 0;
  }
  .imp-vr-hint {
    margin: 0;
    color: var(--imp-fg-subtle);
    font-size: var(--imp-fs-2xs);
    text-align: center;
  }
  .imp-vr-dest-wrap {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
  }
  .imp-vr-dest-label {
    color: var(--imp-fg-muted);
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-medium);
  }
  .imp-vr-dest {
    display: grid;
    grid-auto-flow: column;
    grid-auto-columns: minmax(0, 1fr);
    gap: var(--imp-space-1);
    padding: var(--imp-space-0h);
    border: var(--imp-border-width) solid var(--imp-border);
    border-radius: var(--imp-radius-md);
    background-color: var(--imp-surface-1);
  }
  .imp-vr-dest-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--imp-space-1);
    min-inline-size: var(--imp-touch-min);
    min-block-size: var(--imp-touch-min);
    padding-inline: var(--imp-space-2);
    border: var(--imp-border-width) solid transparent;
    border-radius: var(--imp-radius-sm);
    background-color: transparent;
    color: var(--imp-fg-muted);
    font: inherit;
    font-size: var(--imp-fs-sm);
    font-weight: var(--imp-fw-medium);
    cursor: pointer;
    touch-action: manipulation;
    white-space: nowrap;
  }
  .imp-vr-dest-btn[aria-checked='true'] {
    background-color: var(--imp-accent-soft);
    border-color: var(--imp-accent);
    color: var(--imp-fg);
    font-weight: var(--imp-fw-semibold);
  }
  .imp-vr-dest-btn:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: 1px;
  }
  .imp-vr-dest-btn:disabled {
    color: var(--imp-fg-disabled);
    cursor: not-allowed;
  }
  @media (hover: hover) and (pointer: fine) {
    .imp-vr-dest-btn:not(:disabled):not([aria-checked='true']):hover {
      background-color: var(--imp-state-hover);
      color: var(--imp-fg);
    }
  }
  .imp-vr-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--imp-space-2);
  }
  .imp-vr-actions > imp-button,
  .imp-vr-state-actions > imp-button {
    min-inline-size: var(--imp-touch-min);
    min-block-size: var(--imp-touch-min);
  }
  .imp-vr-actions > .imp-vr-cancel {
    margin-inline-end: auto;
  }
  .imp-vr-dialog:is([data-phase='denied'], [data-phase='unsupported'], [data-phase='error']) .imp-vr-actions > .imp-vr-cancel {
    margin-inline-end: 0;
  }
  .imp-vr-state-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: var(--imp-space-2);
    margin-block-start: var(--imp-space-2);
  }
  .imp-vr-preview {
    inline-size: 100%;
    min-block-size: var(--imp-touch-min);
  }
  @media (max-width: 480px) {
    .imp-vr-dialog .imp-dialog-surface {
      margin-block-start: auto;
      margin-block-end: var(--imp-space-2);
      padding-inline: var(--imp-space-4);
      inline-size: calc(100vi - 2 * (var(--imp-space-2) + max(var(--imp-inset-left), var(--imp-inset-right))));
    }
    .imp-vr-actions {
      gap: var(--imp-space-1);
    }
    .imp-vr-actions > imp-button {
      padding-inline: var(--imp-space-2);
      font-size: var(--imp-fs-sm);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    :root:not([data-motion='full']) .imp-vr-stage[data-busy='true'] .imp-vr-pulse {
      animation: none;
    }
    :root:not([data-motion='full']) .imp-vr-bar {
      transition: none;
    }
  }
  :root:is([data-motion='reduce'], [data-motion='reduced']) .imp-vr-stage[data-busy='true'] .imp-vr-pulse {
    animation: none;
  }
  @media (forced-colors: active) {
    .imp-vr-stage,
    .imp-vr-dest {
      border-color: CanvasText;
    }
    .imp-vr-dest-btn[aria-checked='true'] {
      border-color: Highlight;
      background-color: Highlight;
      color: HighlightText;
    }
    .imp-vr-bar {
      background-color: CanvasText;
    }
    .imp-vr-stage[data-phase='recording'] .imp-vr-bar,
    .imp-vr-pulse {
      background-color: Highlight;
    }
  }
}`;

const styledDocs = new WeakSet<Document>();

export function ensureVoiceRecorderStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new Ctor();
    sheet.replaceSync(RECORDER_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    styledDocs.add(doc);
  } catch {
    /* non-browser shim */
  }
}

export function formatRecordingClock(ms: number): string {
  const totalSec = Math.max(0, Math.floor((Number.isFinite(ms) ? ms : 0) / 1000));
  const hrs = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  const mm = String(mins).padStart(2, '0');
  const ss = String(secs).padStart(2, '0');
  return hrs > 0 ? `${hrs}:${mm}:${ss}` : `${mm}:${ss}`;
}

export function pickRecordingMime(isTypeSupported?: (mime: string) => boolean): string {
  if (typeof isTypeSupported !== 'function') return '';
  for (const mime of PREFERRED_AUDIO_MIMES) {
    try {
      if (isTypeSupported(mime)) return mime;
    } catch {
      /* ignore unsupported probe */
    }
  }
  return '';
}

export function audioExtensionForMime(mime: string): string {
  const base = (mime.split(';', 1)[0] ?? '').trim().toLowerCase();
  if (base === 'audio/mp4' || base === 'audio/x-m4a' || base === 'audio/m4a') return 'm4a';
  if (base === 'audio/ogg' || base === 'audio/opus') return 'ogg';
  if (base === 'audio/aac') return 'aac';
  if (base === 'audio/mpeg' || base === 'audio/mp3') return 'mp3';
  if (base === 'audio/wav' || base === 'audio/x-wav') return 'wav';
  return 'webm';
}

export function buildRecordingFilename(mime: string, atMs = Date.now()): string {
  const iso = new Date(atMs).toISOString().replace(/[-:]/g, '').replace(/\.\d{3}Z$/, 'Z');
  return `recording-${iso}.${audioExtensionForMime(mime)}`;
}

function createWebAudioMeter(win: Window | null, stream: RecorderStreamLike): RecorderLevelMeterLike | null {
  if (!win) return null;
  const w = win as unknown as {
    readonly AudioContext?: typeof AudioContext;
    readonly webkitAudioContext?: typeof AudioContext;
  };
  const Ctor = w.AudioContext ?? w.webkitAudioContext;
  if (typeof Ctor !== 'function') return null;
  let ctx: AudioContext | null = null;
  try {
    const audioCtx = new Ctor();
    ctx = audioCtx;
    const src = audioCtx.createMediaStreamSource(stream as unknown as MediaStream);
    const analyser = audioCtx.createAnalyser();
    analyser.fftSize = 64;
    analyser.smoothingTimeConstant = 0.72;
    src.connect(analyser);
    const bins = new Uint8Array(analyser.frequencyBinCount);
    let closed = false;
    if (audioCtx.state === 'suspended' && typeof audioCtx.resume === 'function') {
      void audioCtx.resume().catch(() => {});
    }
    return {
      sample(out: Float32Array): boolean {
        if (closed) return false;
        try {
          analyser.getByteFrequencyData(bins);
        } catch {
          return false;
        }
        const n = out.length;
        const step = Math.max(1, Math.floor(bins.length / n));
        for (let i = 0; i < n; i += 1) {
          let sum = 0;
          let count = 0;
          const start = i * step;
          for (let j = start; j < Math.min(bins.length, start + step); j += 1) {
            sum += bins[j] ?? 0;
            count += 1;
          }
          out[i] = count > 0 ? Math.min(1, Math.max(0, sum / (count * 255))) : 0;
        }
        return true;
      },
      close(): void {
        if (closed) return;
        closed = true;
        try { src.disconnect(); } catch { /* ignore */ }
        try { analyser.disconnect(); } catch { /* ignore */ }
        try { void audioCtx.close().catch(() => {}); } catch { /* ignore */ }
      },
    };
  } catch {
    if (ctx) {
      try { void ctx.close().catch(() => {}); } catch { /* ignore */ }
    }
    return null;
  }
}

function mkIcon(doc: Document, name: IconName, size: 'sm' | 'md' = 'sm'): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('size', size);
  ic.setAttribute('aria-hidden', 'true');
  return ic;
}

function mkButton(
  doc: Document,
  label: string,
  variant: ButtonVariant,
  testId: string,
  onPress: () => void,
  iconName?: IconName,
): { readonly btn: ImpButton; readonly labelEl: HTMLSpanElement; readonly iconEl: ImpIcon | null } {
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.setAttribute('variant', variant);
  btn.setAttribute('size', 'md');
  btn.dataset['testid'] = testId;
  let iconEl: ImpIcon | null = null;
  if (iconName) {
    iconEl = mkIcon(doc, iconName, 'sm');
    iconEl.dataset['slot'] = 'leading';
    btn.appendChild(iconEl);
  }
  const labelEl = doc.createElement('span');
  labelEl.textContent = label;
  btn.appendChild(labelEl);
  btn.addEventListener('imp-action', () => onPress());
  return { btn, labelEl, iconEl };
}

function classifyMicError(err: unknown): { readonly phase: 'denied' | 'error'; readonly title: string; readonly desc: string } {
  const name = err && typeof err === 'object' && 'name' in err ? String((err as { name?: unknown }).name ?? '') : '';
  if (name === 'NotAllowedError' || name === 'PermissionDeniedError' || name === 'SecurityError') {
    return {
      phase: 'denied',
      title: 'Microphone access blocked',
      desc: 'Allow microphone access for Impromptu in your device or browser settings, then try again.',
    };
  }
  if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
    return {
      phase: 'error',
      title: 'No microphone found',
      desc: 'Connect an audio input device and try again, or switch to a text note.',
    };
  }
  if (name === 'NotReadableError' || name === 'TrackStartError') {
    return {
      phase: 'error',
      title: 'Microphone is busy',
      desc: 'Another app is using the microphone. Close it and try again.',
    };
  }
  const msg = err instanceof Error && err.message.trim() ? err.message.trim() : 'Could not start audio capture.';
  return { phase: 'error', title: 'Recording unavailable', desc: msg };
}

function stopStreamTracks(stream: RecorderStreamLike | null): void {
  if (!stream) return;
  try {
    for (const track of stream.getTracks()) {
      try { track.stop(); } catch { /* ignore */ }
    }
  } catch {
    /* ignore */
  }
}

/** Opens the live audio recording modal/sheet and immediately initiates mic permission + capture. */
export function openVoiceRecorderDialog(opts: VoiceRecorderDialogOptions): VoiceRecorderHandle {
  defineBadge();
  defineButton();
  defineCallout();
  defineIcon();
  defineStateCard();

  const doc = opts.host.ownerDocument;
  const win = doc.defaultView;
  ensureVoiceRecorderStyles(doc);

  const env = opts.env ?? {};
  const now = env.now ?? (() => Date.now());
  const maxBytes = Math.min(
    NATIVE_INTAKE_LIMITS.maxShareItemBytes,
    Math.max(1024, Math.trunc(opts.maxBytes ?? DEFAULT_RECORDING_MAX_BYTES)),
  );
  const createUrl = env.createObjectUrl ?? ((b: Blob) => URL.createObjectURL(b));
  const revokeUrl = env.revokeObjectUrl ?? ((u: string) => URL.revokeObjectURL(u));
  const destinations: readonly IntakeDestination[] = opts.destinations.length > 0
    ? opts.destinations
    : [{ id: 'default', label: 'Send', submitLabel: 'Stop & Send', icon: 'send' }];
  let selectedDest =
    destinations.find((d) => d.id === opts.defaultDestination)?.id ?? destinations[0]!.id;

  const blobUrls = new Set<string>();
  const trackUrl = (blob: Blob): string => {
    const u = createUrl(blob);
    blobUrls.add(u);
    return u;
  };
  const revokeAllUrls = (): void => {
    for (const u of blobUrls) {
      try { revokeUrl(u); } catch { /* ignore */ }
    }
    blobUrls.clear();
  };

  let phase: VoiceRecorderPhase = 'requesting';
  let attempt = 0;
  let stream: RecorderStreamLike | null = null;
  let recorder: RecorderInstanceLike | null = null;
  let meter: RecorderLevelMeterLike | null = null;
  let hasLiveMeter = false;
  let timerId: ReturnType<typeof setTimeout> | null = null;
  let rafId: number | null = null;
  let elapsedBaseMs = 0;
  let runningSinceMs: number | null = null;
  let chunks: Blob[] = [];
  let recordedBytes = 0;
  let activeMime = '';
  interface CapturedClip { readonly file: File; readonly blob: Blob; readonly mime: string; readonly durationMs: number }
  let captured: CapturedClip | null = null;
  let finalizePromise: Promise<CapturedClip | null> | null = null;
  let pendingStopResolve: (() => void) | null = null;
  let limitReached = false;
  let closed = false;
  const levels = new Float32Array(RECORDER_BAR_COUNT);

  const dlg = doc.createElement('imp-dialog') as ImpDialog;
  dlg.className = 'imp-vr-dialog';
  dlg.dataset['widget'] = 'imp.voice-recorder';
  dlg.dataset['testid'] = 'voice-recorder-dialog';
  dlg.setAttribute('size', 'sm');
  dlg.setAttribute('title', 'Record audio');

  const body = doc.createElement('div');
  body.className = 'imp-vr-body';

  if (opts.notice) {
    const noticeEl = doc.createElement('imp-callout') as ImpCallout;
    noticeEl.setAttribute('tone', opts.noticeTone ?? 'info');
    noticeEl.dataset['testid'] = 'voice-recorder-notice';
    const sp = doc.createElement('span');
    sp.textContent = opts.notice;
    noticeEl.appendChild(sp);
    body.appendChild(noticeEl);
  }

  const errCallout = doc.createElement('imp-callout') as ImpCallout;
  errCallout.setAttribute('tone', 'danger');
  errCallout.dataset['testid'] = 'voice-recorder-error';
  errCallout.hidden = true;
  const errText = doc.createElement('span');
  errCallout.appendChild(errText);
  body.appendChild(errCallout);

  const stage = doc.createElement('div');
  stage.className = 'imp-vr-stage';
  stage.dataset['testid'] = 'voice-recorder-stage';

  const statusRow = doc.createElement('div');
  statusRow.className = 'imp-vr-status-row';
  const statusLeft = doc.createElement('div');
  statusLeft.className = 'imp-vr-status-left';
  const pulse = doc.createElement('span');
  pulse.className = 'imp-vr-pulse';
  pulse.setAttribute('aria-hidden', 'true');
  pulse.hidden = true;
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.setAttribute('variant', 'soft');
  badge.setAttribute('size', 'sm');
  badge.setAttribute('dot', '');
  badge.setAttribute('role', 'status');
  badge.setAttribute('aria-live', 'polite');
  badge.dataset['testid'] = 'voice-recorder-status';
  statusLeft.append(pulse, badge);

  const metaEl = doc.createElement('span');
  metaEl.className = 'imp-vr-meta';
  metaEl.dataset['testid'] = 'voice-recorder-meta';
  statusRow.append(statusLeft, metaEl);

  const timerEl = doc.createElement('div');
  timerEl.className = 'imp-vr-timer';
  timerEl.dataset['testid'] = 'voice-recorder-timer';
  timerEl.setAttribute('aria-label', 'Elapsed recording time');
  timerEl.textContent = '00:00';

  const meterEl = doc.createElement('div');
  meterEl.className = 'imp-vr-meter';
  meterEl.dataset['testid'] = 'voice-recorder-meter';
  meterEl.setAttribute('aria-hidden', 'true');
  const bars: HTMLSpanElement[] = [];
  for (let i = 0; i < RECORDER_BAR_COUNT; i += 1) {
    const bar = doc.createElement('span');
    bar.className = 'imp-vr-bar';
    bars.push(bar);
    meterEl.appendChild(bar);
  }

  const hintEl = doc.createElement('p');
  hintEl.className = 'imp-vr-hint';
  hintEl.dataset['testid'] = 'voice-recorder-hint';

  const previewEl = doc.createElement('audio');
  previewEl.className = 'imp-vr-preview';
  previewEl.controls = true;
  previewEl.preload = 'metadata';
  previewEl.hidden = true;
  previewEl.dataset['testid'] = 'voice-recorder-preview';

  stage.append(statusRow, timerEl, meterEl, previewEl, hintEl);
  body.appendChild(stage);

  const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
  stateCard.dataset['testid'] = 'voice-recorder-state-card';
  stateCard.hidden = true;
  const stateActions = doc.createElement('div');
  stateActions.className = 'imp-vr-state-actions';
  const retryBtn = mkButton(doc, 'Try again', 'secondary', 'voice-recorder-retry', () => {
    if (!closed) void startCapture();
  }, 'refresh-cw');
  stateActions.appendChild(retryBtn.btn);
  if (opts.onSwitchToCapture) {
    const switchBtn = mkButton(doc, 'Write a note', 'ghost', 'voice-recorder-switch-text', () => {
      finishClose('switched');
      opts.onSwitchToCapture?.();
    }, 'edit');
    stateActions.appendChild(switchBtn.btn);
  }
  stateCard.appendChild(stateActions);
  body.appendChild(stateCard);

  const destBtns: HTMLButtonElement[] = [];
  const destWrap = doc.createElement('div');
  destWrap.className = 'imp-vr-dest-wrap';
  if (destinations.length > 1) {
    const destLbl = doc.createElement('span');
    destLbl.className = 'imp-vr-dest-label';
    destLbl.textContent = 'Destination';
    const destGroup = doc.createElement('div');
    destGroup.className = 'imp-vr-dest';
    destGroup.setAttribute('role', 'radiogroup');
    destGroup.setAttribute('aria-label', 'Recording destination');
    const selectDest = (id: string, focusBtn = false): void => {
      selectedDest = id;
      for (const b of destBtns) {
        const active = b.dataset['dest'] === id;
        b.setAttribute('aria-checked', active ? 'true' : 'false');
        b.tabIndex = active ? 0 : -1;
        if (active && focusBtn) b.focus({ preventScroll: true });
      }
      syncUi();
    };
    destinations.forEach((d, idx) => {
      const b = doc.createElement('button');
      b.type = 'button';
      b.className = 'imp-vr-dest-btn';
      b.setAttribute('role', 'radio');
      b.dataset['dest'] = d.id;
      b.dataset['testid'] = `voice-recorder-dest-${d.id}`;
      const active = d.id === selectedDest;
      b.setAttribute('aria-checked', active ? 'true' : 'false');
      b.tabIndex = active ? 0 : -1;
      if (d.icon) b.appendChild(mkIcon(doc, d.icon, 'sm'));
      const sp = doc.createElement('span');
      sp.textContent = d.label;
      b.appendChild(sp);
      b.addEventListener('click', () => { if (!b.disabled) selectDest(d.id); });
      b.addEventListener('keydown', (ev) => {
        if (ev.key !== 'ArrowRight' && ev.key !== 'ArrowLeft' && ev.key !== 'ArrowDown' && ev.key !== 'ArrowUp') return;
        ev.preventDefault();
        const rtl = doc.documentElement?.dir === 'rtl';
        const fwd = ev.key === 'ArrowDown' || (ev.key === 'ArrowRight' ? !rtl : ev.key === 'ArrowLeft' && rtl);
        const nextIdx = (idx + (fwd ? 1 : -1) + destinations.length) % destinations.length;
        const next = destinations[nextIdx];
        if (next) selectDest(next.id, true);
      });
      destBtns.push(b);
      destGroup.appendChild(b);
    });
    destWrap.append(destLbl, destGroup);
    body.appendChild(destWrap);
  }

  const actions = doc.createElement('div');
  actions.className = 'imp-vr-actions';
  actions.dataset['slot'] = 'actions';

  const cancelCtl = mkButton(doc, 'Cancel', 'ghost', 'voice-recorder-cancel', () => finishClose('cancelled'));
  cancelCtl.btn.classList.add('imp-vr-cancel');
  const pauseCtl = mkButton(doc, 'Pause', 'secondary', 'voice-recorder-pause', () => togglePause(), 'pause');
  const sendCtl = mkButton(doc, 'Stop & Send', 'primary', 'voice-recorder-send', () => { void handleStopAndSend(); }, 'send');
  actions.append(cancelCtl.btn, pauseCtl.btn, sendCtl.btn);

  dlg.append(body, actions);

  const currentElapsedMs = (): number =>
    elapsedBaseMs + (runningSinceMs !== null ? Math.max(0, now() - runningSinceMs) : 0);

  const stopLoops = (): void => {
    if (timerId !== null) {
      clearTimeout(timerId);
      timerId = null;
    }
    if (rafId !== null && win && typeof win.cancelAnimationFrame === 'function') {
      win.cancelAnimationFrame(rafId);
      rafId = null;
    }
  };

  const resetBars = (scale = 0.14): void => {
    const val = `scaleY(${scale.toFixed(3)})`;
    for (const bar of bars) bar.style.transform = val;
  };

  const releaseCapture = (): void => {
    stopLoops();
    if (meter) {
      try { meter.close(); } catch { /* ignore */ }
      meter = null;
    }
    hasLiveMeter = false;
    const rec = recorder;
    recorder = null;
    if (rec) {
      rec.ondataavailable = null;
      rec.onstop = null;
      rec.onerror = null;
      if (rec.state && rec.state !== 'inactive') {
        try { rec.stop(); } catch { /* ignore */ }
      }
    }
    const resolve = pendingStopResolve;
    pendingStopResolve = null;
    if (resolve) resolve();
    stopStreamTracks(stream);
    stream = null;
  };

  const setErrorBanner = (msg: string | null, tone: CalloutTone = 'danger'): void => {
    if (!msg) {
      errCallout.hidden = true;
      errText.textContent = '';
      return;
    }
    errCallout.setAttribute('tone', tone);
    errText.textContent = msg;
    errCallout.hidden = false;
  };

  const syncUi = (): void => {
    const isFail = phase === 'denied' || phase === 'unsupported' || phase === 'error';
    stage.hidden = isFail;
    stateCard.hidden = !isFail;
    destWrap.hidden = isFail || destinations.length <= 1;
    stage.dataset['phase'] = phase;
    dlg.dataset['phase'] = phase;
    if (phase === 'recording') stage.dataset['busy'] = 'true';
    else delete stage.dataset['busy'];
    pulse.hidden = phase !== 'recording';

    let badgeText = 'Requesting mic…';
    let badgeTone: BadgeTone = 'neutral';
    if (phase === 'recording') { badgeText = 'Recording'; badgeTone = 'danger'; }
    else if (phase === 'paused') { badgeText = 'Paused'; badgeTone = 'warn'; }
    else if (phase === 'ready') { badgeText = 'Ready'; badgeTone = 'ok'; }
    else if (phase === 'sending') { badgeText = 'Sending…'; badgeTone = 'info'; }
    badge.setAttribute('tone', badgeTone);
    badge.toggleAttribute('dot', phase !== 'recording');
    badge.textContent = badgeText;

    const ext = activeMime ? audioExtensionForMime(activeMime).toUpperCase() : 'AUDIO';
    const shownBytes = captured ? captured.blob.size : recordedBytes;
    metaEl.textContent = shownBytes > 0
      ? `${ext} · ${formatBytes(shownBytes, { base: 'iec' })}`
      : `Max ${formatBytes(maxBytes, { base: 'iec' })}`;

    timerEl.textContent = formatRecordingClock(captured ? captured.durationMs : currentElapsedMs());
    if (phase === 'recording') {
      hintEl.textContent = hasLiveMeter ? 'Live microphone input' : 'Recording active · level meter unavailable';
    } else if (phase === 'paused') {
      hintEl.textContent = 'Paused — resume to continue or stop to send.';
    } else if (phase === 'ready') {
      hintEl.textContent = limitReached
        ? `Reached ${formatBytes(maxBytes, { base: 'iec' })} limit. Ready to send.`
        : 'Microphone released. Review or send your clip.';
    } else if (phase === 'sending') {
      hintEl.textContent = 'Uploading audio clip…';
    } else {
      hintEl.textContent = 'Waiting for microphone permission…';
    }

    const canPause = (phase === 'recording' && typeof recorder?.pause === 'function')
      || (phase === 'paused' && typeof recorder?.resume === 'function');
    pauseCtl.btn.hidden = isFail || phase === 'ready' || phase === 'sending';
    pauseCtl.btn.disabled = !canPause;
    pauseCtl.labelEl.textContent = phase === 'paused' ? 'Resume' : 'Pause';
    pauseCtl.iconEl?.setAttribute('name', phase === 'paused' ? 'play' : 'pause');

    const dest = destinations.find((d) => d.id === selectedDest) ?? destinations[0]!;
    sendCtl.btn.hidden = isFail;
    sendCtl.btn.disabled = phase !== 'recording' && phase !== 'paused' && phase !== 'ready';
    sendCtl.btn.loading = phase === 'sending';
    const hasSendErr = !errCallout.hidden && errCallout.getAttribute('tone') === 'danger';
    sendCtl.labelEl.textContent = phase === 'ready'
      ? (hasSendErr ? 'Retry send' : dest.submitLabel.replace(/^Stop & /, ''))
      : dest.submitLabel;
    cancelCtl.labelEl.textContent = isFail ? 'Close' : 'Cancel';
    cancelCtl.btn.disabled = false;
    retryBtn.btn.hidden = phase === 'unsupported';
    for (const b of destBtns) b.disabled = phase === 'sending';
  };

  const showFailure = (next: 'denied' | 'unsupported' | 'error', title: string, desc: string, icon: IconName): void => {
    releaseCapture();
    phase = next;
    stateCard.kind = 'error';
    stateCard.icon = icon;
    stateCard.title = title;
    stateCard.description = desc;
    setErrorBanner(null);
    syncUi();
  };

  const tickTimer = (): void => {
    if (closed || phase !== 'recording') return;
    timerEl.textContent = formatRecordingClock(currentElapsedMs());
    timerId = setTimeout(tickTimer, 200);
  };

  const tickMeter = (): void => {
    if (closed || phase !== 'recording' || !meter) return;
    if (meter.sample(levels)) {
      for (let i = 0; i < bars.length; i += 1) {
        const v = levels[i] ?? 0;
        const scale = 0.14 + Math.min(1, Math.max(0, v)) * 0.86;
        bars[i]!.style.transform = `scaleY(${scale.toFixed(3)})`;
      }
    }
    if (win && typeof win.requestAnimationFrame === 'function') {
      rafId = win.requestAnimationFrame(tickMeter);
    }
  };

  const finalizeRecording = (): Promise<CapturedClip | null> => {
    if (captured) return Promise.resolve(captured);
    if (finalizePromise) return finalizePromise;
    const job = (async (): Promise<CapturedClip | null> => {
      if (runningSinceMs !== null) {
        elapsedBaseMs += Math.max(0, now() - runningSinceMs);
        runningSinceMs = null;
      }
      const durationMs = elapsedBaseMs;
      const rec = recorder;
      if (rec && rec.state && rec.state !== 'inactive') {
        await new Promise<void>((resolve) => {
          let done = false;
          const finish = (): void => {
            if (done) return;
            done = true;
            clearTimeout(guard);
            if (pendingStopResolve === finish) pendingStopResolve = null;
            resolve();
          };
          const guard = setTimeout(finish, 1500);
          pendingStopResolve = finish;
          rec.onstop = finish;
          rec.onerror = finish;
          try {
            rec.stop();
          } catch {
            finish();
          }
        });
      }
      const mime = (rec?.mimeType || activeMime || 'audio/webm').trim();
      releaseCapture();
      if (closed) return null;
      const blob = new Blob(chunks, { type: mime });
      const file = new File([blob], buildRecordingFilename(mime, now()), { type: mime });
      captured = Object.freeze({ file, blob, mime, durationMs });
      if (blob.size > 0) {
        try {
          previewEl.src = trackUrl(blob);
          previewEl.hidden = false;
        } catch {
          previewEl.hidden = true;
        }
      } else {
        previewEl.hidden = true;
      }
      return captured;
    })().finally(() => {
      if (finalizePromise === job) finalizePromise = null;
    });
    finalizePromise = job;
    return job;
  };

  const startCapture = async (): Promise<void> => {
    if (closed) return;
    const myAttempt = ++attempt;
    releaseCapture();
    revokeAllUrls();
    previewEl.removeAttribute('src');
    previewEl.hidden = true;
    captured = null;
    finalizePromise = null;
    chunks = [];
    recordedBytes = 0;
    elapsedBaseMs = 0;
    runningSinceMs = null;
    limitReached = false;
    activeMime = '';
    resetBars(0.14);
    setErrorBanner(null);
    phase = 'requesting';
    syncUi();

    const secure = env.isSecureContext ?? (win ? win.isSecureContext !== false : true);
    const hasRec = env.hasMediaRecorder ?? (typeof MediaRecorder === 'function');
    const getMedia = env.getUserMedia !== undefined
      ? env.getUserMedia
      : (win?.navigator?.mediaDevices && typeof win.navigator.mediaDevices.getUserMedia === 'function'
        ? () => win.navigator.mediaDevices.getUserMedia({ audio: true })
        : null);
    const makeRec = env.createMediaRecorder !== undefined
      ? env.createMediaRecorder
      : (hasRec
        ? (s: RecorderStreamLike, o?: { readonly mimeType?: string }): RecorderInstanceLike =>
          new MediaRecorder(s as unknown as MediaStream, o) as unknown as RecorderInstanceLike
        : null);

    if (!hasRec || !getMedia || !makeRec) {
      showFailure(
        'unsupported',
        'Audio recording not supported',
        secure
          ? 'This browser or WebView does not support live microphone recording.'
          : 'Live microphone recording requires a secure HTTPS connection.',
        'mic-off',
      );
      return;
    }

    const docPolicy = (doc as unknown as { readonly permissionsPolicy?: { allowsFeature?: (f: string) => boolean } }).permissionsPolicy;
    const policyOk = env.policyAllowsMic ?? (typeof docPolicy?.allowsFeature === 'function' ? docPolicy.allowsFeature('microphone') : true);
    if (!policyOk) {
      showFailure(
        'denied',
        'Microphone disabled by policy',
        'This server does not currently allow microphone capture. Enable a microphone-capable plugin or write a note instead.',
        'mic-off',
      );
      return;
    }

    const bridge = opts.bridge;
    if (bridge && typeof bridge.checkMicrophonePermission === 'function') {
      try {
        const res = await bridge.checkMicrophonePermission();
        if (closed || myAttempt !== attempt) return;
        let status = normalizeMicPermissionStatus(res?.status);
        if (status === 'prompt' && typeof bridge.requestMicrophonePermission === 'function') {
          const req = await bridge.requestMicrophonePermission();
          if (closed || myAttempt !== attempt) return;
          status = normalizeMicPermissionStatus(req?.status);
          if (status !== 'granted') {
            showFailure(
              'denied',
              'Microphone permission needed',
              'Grant microphone access to record audio, then tap Try again.',
              'mic-off',
            );
            return;
          }
        } else if (status === 'denied') {
          showFailure(
            'denied',
            'Microphone access blocked',
            'Allow microphone access for Impromptu in system settings, then tap Try again.',
            'mic-off',
          );
          return;
        }
      } catch {
        // Fall through to standard getUserMedia when the native permission probe fails.
        if (closed || myAttempt !== attempt) return;
      }
    }

    let nextStream: RecorderStreamLike;
    try {
      nextStream = await getMedia();
    } catch (err) {
      if (closed || myAttempt !== attempt) return;
      const info = classifyMicError(err);
      showFailure(info.phase, info.title, info.desc, info.phase === 'denied' ? 'mic-off' : 'alert-circle');
      return;
    }
    if (closed || myAttempt !== attempt) {
      stopStreamTracks(nextStream);
      return;
    }
    stream = nextStream;

    const isSupported = env.isTypeSupported
      ?? (typeof MediaRecorder === 'function' && typeof MediaRecorder.isTypeSupported === 'function'
        ? (m: string) => MediaRecorder.isTypeSupported(m)
        : undefined);
    const chosenMime = pickRecordingMime(isSupported);
    let nextRec: RecorderInstanceLike;
    try {
      nextRec = makeRec(nextStream, chosenMime ? { mimeType: chosenMime } : undefined);
    } catch (err) {
      const info = classifyMicError(err);
      showFailure('error', 'Could not start recorder', info.desc, 'alert-circle');
      return;
    }
    recorder = nextRec;
    activeMime = nextRec.mimeType || chosenMime || 'audio/webm';

    nextRec.ondataavailable = (ev) => {
      if (closed || myAttempt !== attempt || limitReached) return;
      const data = ev.data;
      if (!data || data.size <= 0) return;
      if (recordedBytes + data.size > maxBytes) {
        limitReached = true;
        void finalizeRecording().then((clip) => {
          if (closed || myAttempt !== attempt || !clip || phase === 'sending') return;
          if (clip.blob.size === 0) {
            showFailure(
              'error',
              'Recording too large',
              `The first audio chunk exceeded the ${formatBytes(maxBytes, { base: 'iec' })} limit. Tap Try again.`,
              'alert-circle',
            );
            return;
          }
          phase = 'ready';
          setErrorBanner(`Stopped at ${formatBytes(maxBytes, { base: 'iec' })} recording limit.`, 'warning');
          syncUi();
        });
        return;
      }
      chunks.push(data);
      recordedBytes += data.size;
      const ext = audioExtensionForMime(activeMime).toUpperCase();
      metaEl.textContent = `${ext} · ${formatBytes(recordedBytes, { base: 'iec' })}`;
    };
    nextRec.onerror = () => {
      if (closed || myAttempt !== attempt) return;
      showFailure('error', 'Recording interrupted', 'Audio capture stopped unexpectedly. Tap Try again to record a new clip.', 'alert-circle');
    };

    try {
      nextRec.start(env.timesliceMs ?? 250);
    } catch (err) {
      const info = classifyMicError(err);
      showFailure('error', 'Could not start recorder', info.desc, 'alert-circle');
      return;
    }

    meter = env.createLevelMeter !== undefined
      ? (env.createLevelMeter ? env.createLevelMeter(nextStream) : null)
      : createWebAudioMeter(win, nextStream);
    hasLiveMeter = meter !== null;
    runningSinceMs = now();
    phase = 'recording';
    syncUi();
    tickTimer();
    if (meter) tickMeter();
    else resetBars(0.28);
  };

  const togglePause = (): void => {
    if (closed || !recorder) return;
    if (phase === 'recording' && typeof recorder.pause === 'function') {
      try {
        recorder.pause();
        if (runningSinceMs !== null) {
          elapsedBaseMs += Math.max(0, now() - runningSinceMs);
          runningSinceMs = null;
        }
        stopLoops();
        phase = 'paused';
        syncUi();
      } catch (err) {
        setErrorBanner(err instanceof Error ? err.message : 'Could not pause recording.');
      }
    } else if (phase === 'paused' && typeof recorder.resume === 'function') {
      try {
        recorder.resume();
        runningSinceMs = now();
        phase = 'recording';
        setErrorBanner(null);
        syncUi();
        tickTimer();
        if (meter) tickMeter();
      } catch (err) {
        setErrorBanner(err instanceof Error ? err.message : 'Could not resume recording.');
      }
    }
  };

  const handleStopAndSend = async (): Promise<void> => {
    if (closed || (phase !== 'recording' && phase !== 'paused' && phase !== 'ready')) return;
    setErrorBanner(null);
    phase = 'sending';
    syncUi();
    const clip = await finalizeRecording();
    if (closed || !clip) return;
    if (clip.blob.size === 0) {
      showFailure('error', 'No audio captured', 'The recording was empty. Tap Try again and speak into your microphone.', 'mic-off');
      return;
    }
    try {
      const res = await opts.onSubmit({
        destination: selectedDest,
        file: clip.file,
        blob: clip.blob,
        mime: clip.mime,
        durationMs: clip.durationMs,
        size: clip.blob.size,
      });
      if (closed) return;
      if (res && res.ok === false) {
        phase = 'ready';
        setErrorBanner(res.error || 'Could not send recording. Your clip is kept — try again.');
        syncUi();
        return;
      }
      finishClose('sent');
    } catch (err) {
      if (closed) return;
      phase = 'ready';
      setErrorBanner(err instanceof Error && err.message ? err.message : 'Could not send recording. Your clip is kept — try again.');
      syncUi();
    }
  };

  const onAbort = (): void => finishClose('cancelled');

  const finishClose = (outcome: 'sent' | 'cancelled' | 'switched'): void => {
    if (closed) return;
    closed = true;
    attempt += 1;
    phase = 'closed';
    releaseCapture();
    previewEl.pause?.();
    previewEl.removeAttribute('src');
    revokeAllUrls();
    opts.signal?.removeEventListener('abort', onAbort);
    if (dlg.open) dlg.open = false;
    dlg.remove();
    opts.onClose?.(outcome);
  };

  dlg.addEventListener('imp-close', (ev) => {
    if (ev.target !== dlg) return;
    finishClose('cancelled');
  });

  if (opts.signal?.aborted) {
    closed = true;
    phase = 'closed';
    return Object.freeze({ dialog: dlg, phase: () => phase, close: () => {} });
  }
  opts.signal?.addEventListener('abort', onAbort, { once: true });

  syncUi();
  opts.host.appendChild(dlg);
  dlg.open = true;
  void startCapture();

  return Object.freeze({
    dialog: dlg,
    phase: () => phase,
    close: () => finishClose('cancelled'),
  });
}
