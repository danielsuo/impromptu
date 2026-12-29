// Shared lazy Share-Sheet Intake & Quick Capture composer dialog (composing
// <imp-dialog>, <imp-badge>, <imp-button>, <imp-icon>, <imp-callout>,
// <imp-field>, <imp-textarea>).
// Zero paired CSS (lazy adoptedStyleSheets strictly in @layer widgets), zero /api/ calls.

import { formatBytes } from '../core/format';
import { type BadgeTone, type ImpBadge, defineBadge } from './badge';
import { type ButtonVariant, type ImpButton, defineButton } from './button';
import { type CalloutTone, type ImpCallout, defineCallout } from './callout';
import './dialog.js';
import type { ImpDialog } from './dialog';
import { type ImpField, defineField } from './field';
import { type IconName, type ImpIcon, defineIcon } from './icon';
import {
  type ImpNativeIntakeBridge,
  type LoadedShareItem,
  NATIVE_INTAKE_LIMITS,
  type NativeActionSource,
  type NativeShareAction,
  type NativeShareItem,
  SAFE_PREVIEW_IMAGE_MIMES,
  clearNativeShare,
  readShareItemBlob,
  sanitizeShareHttpUrl,
} from './native_intake';
import { shouldSuppressAutoFocus } from './omnibox_helpers';
import { type ImpTextarea, type TextareaValueDetail, defineTextarea } from './textarea';
import type { IntakeDestination, IntakeSubmitResult } from './voice_recorder';

export type ShareIntakeMode = 'share' | 'capture';

export interface ShareIntakeSubmission {
  readonly mode: ShareIntakeMode;
  readonly destination: string;
  readonly shareId?: string;
  readonly title?: string;
  readonly url?: string;
  readonly text?: string;
  readonly note: string;
  readonly files: readonly File[];
  readonly skippedCount: number;
}

export interface ShareIntakeDialogOptions {
  readonly host: HTMLElement;
  readonly mode: ShareIntakeMode;
  readonly share?: NativeShareAction;
  readonly source?: NativeActionSource;
  readonly bridge?: Pick<ImpNativeIntakeBridge, 'readShareItem' | 'clearShare'> | null;
  readonly destinations: readonly IntakeDestination[];
  readonly defaultDestination?: string;
  readonly maxAttachBytes?: number;
  readonly maxPreviewBytes?: number;
  readonly chunkBytes?: number;
  readonly notice?: string;
  readonly noticeTone?: CalloutTone;
  readonly createObjectUrl?: (blob: Blob) => string;
  readonly revokeObjectUrl?: (url: string) => void;
  readonly onSubmit: (payload: ShareIntakeSubmission) => Promise<IntakeSubmitResult | void>;
  readonly onClose?: (outcome: 'sent' | 'cancelled') => void;
  readonly signal?: AbortSignal;
}

export interface ShareIntakeHandle {
  readonly dialog: ImpDialog;
  close(): void;
}

type ItemLoadState = 'idle' | 'loading' | 'ready' | 'oversized' | 'error';

interface ItemEntry {
  readonly item: NativeShareItem;
  state: ItemLoadState;
  removed: boolean;
  loaded: LoadedShareItem | null;
  previewUrl: string | null;
  error: string;
  inflight: Promise<LoadedShareItem | null> | null;
  readonly row: HTMLElement;
  readonly thumbWrap: HTMLElement;
  readonly statusBadge: ImpBadge;
  readonly metaEl: HTMLSpanElement;
  readonly retryBtn: HTMLButtonElement;
  readonly removeBtn: HTMLButtonElement;
}

const SHARE_CSS = `@layer widgets {
  .imp-si-dialog .imp-dialog-surface {
    inline-size: min(30rem, calc(100vi - 2 * (var(--imp-space-3) + max(var(--imp-inset-left), var(--imp-inset-right)))));
  }
  .imp-si-body {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-3);
    min-inline-size: 0;
  }
  .imp-si-preview {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    padding: var(--imp-space-3);
    border: var(--imp-border-width) solid var(--imp-border-subtle);
    border-radius: var(--imp-radius-md);
    background-color: var(--imp-surface-1);
    min-inline-size: 0;
  }
  .imp-si-title {
    margin: 0;
    color: var(--imp-fg);
    font-size: var(--imp-fs-base);
    font-weight: var(--imp-fw-semibold);
    line-height: var(--imp-lh-heading);
    overflow-wrap: anywhere;
  }
  .imp-si-url {
    display: inline-flex;
    align-items: center;
    gap: var(--imp-space-1);
    color: var(--imp-accent-text);
    font-size: var(--imp-fs-xs);
    text-decoration: none;
    min-inline-size: 0;
    max-inline-size: 100%;
  }
  .imp-si-url > span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-inline-size: 0;
  }
  .imp-si-url:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: 2px;
    border-radius: var(--imp-radius-xs);
  }
  .imp-si-text {
    margin: 0;
    color: var(--imp-fg-muted);
    font-size: var(--imp-fs-sm);
    line-height: var(--imp-lh-prose);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .imp-si-text[data-clamped='true'] {
    display: -webkit-box;
    -webkit-line-clamp: 4;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .imp-si-expand {
    align-self: flex-start;
    min-block-size: var(--imp-control-sm);
    padding-inline: var(--imp-space-1);
    border: 0;
    border-radius: var(--imp-radius-xs);
    background-color: transparent;
    color: var(--imp-accent-text);
    font: inherit;
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-medium);
    cursor: pointer;
  }
  .imp-si-expand:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: 2px;
  }
  .imp-si-items-wrap {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    min-inline-size: 0;
  }
  .imp-si-section-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
    color: var(--imp-fg-muted);
    font-size: var(--imp-fs-xs);
    font-weight: var(--imp-fw-medium);
    font-variant-numeric: tabular-nums;
  }
  .imp-si-items {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .imp-si-item {
    display: flex;
    align-items: center;
    gap: var(--imp-space-2);
    min-block-size: 3rem;
    max-block-size: 3.5rem;
    padding-block: var(--imp-space-1);
    padding-inline: var(--imp-space-2);
    border: var(--imp-border-width) solid var(--imp-border-subtle);
    border-radius: var(--imp-radius-md);
    background-color: var(--imp-surface-1);
    min-inline-size: 0;
  }
  .imp-si-thumb {
    flex: 0 0 2.25rem;
    inline-size: 2.25rem;
    block-size: 2.25rem;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border-radius: var(--imp-radius-sm);
    background-color: var(--imp-surface-3);
    color: var(--imp-fg-muted);
    overflow: hidden;
  }
  .imp-si-thumb > img {
    inline-size: 100%;
    block-size: 100%;
    object-fit: cover;
    display: block;
  }
  .imp-si-item-main {
    flex: 1 1 auto;
    display: flex;
    flex-direction: column;
    gap: 0.125rem;
    min-inline-size: 0;
  }
  .imp-si-item-name {
    color: var(--imp-fg);
    font-size: var(--imp-fs-sm);
    font-weight: var(--imp-fw-medium);
    line-height: 1.25;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .imp-si-item-meta {
    display: flex;
    align-items: center;
    gap: var(--imp-space-1);
    color: var(--imp-fg-muted);
    font-size: var(--imp-fs-2xs);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .imp-si-icon-btn {
    position: relative;
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    inline-size: var(--imp-control-sm);
    block-size: var(--imp-control-sm);
    padding: 0;
    border: var(--imp-border-width) solid transparent;
    border-radius: var(--imp-radius-sm);
    background-color: transparent;
    color: var(--imp-fg-muted);
    cursor: pointer;
    touch-action: manipulation;
  }
  .imp-si-icon-btn[hidden] {
    display: none;
  }
  .imp-si-icon-btn:not([hidden]) + .imp-si-icon-btn {
    margin-inline-start: 1rem;
  }
  .imp-si-icon-btn::after {
    content: '';
    position: absolute;
    inset: -0.5rem;
    min-inline-size: var(--imp-touch-min);
    min-block-size: var(--imp-touch-min);
  }
  .imp-si-icon-btn:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: 1px;
  }
  .imp-si-icon-btn:disabled {
    color: var(--imp-fg-disabled);
    cursor: not-allowed;
  }
  .imp-si-dest-wrap {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-1);
  }
  .imp-si-dest {
    display: grid;
    grid-auto-flow: column;
    grid-auto-columns: minmax(0, 1fr);
    gap: var(--imp-space-1);
    padding: var(--imp-space-0h);
    border: var(--imp-border-width) solid var(--imp-border);
    border-radius: var(--imp-radius-md);
    background-color: var(--imp-surface-1);
  }
  .imp-si-dest-btn {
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
  .imp-si-dest-btn[aria-checked='true'] {
    background-color: var(--imp-accent-soft);
    border-color: var(--imp-accent);
    color: var(--imp-fg);
    font-weight: var(--imp-fw-semibold);
  }
  .imp-si-dest-btn:focus-visible {
    outline: 2px solid var(--imp-focus-ring);
    outline-offset: 1px;
  }
  .imp-si-dest-btn:disabled {
    color: var(--imp-fg-disabled);
    cursor: not-allowed;
  }
  @media (hover: hover) and (pointer: fine) {
    .imp-si-url:hover {
      text-decoration: underline;
    }
    .imp-si-icon-btn:not(:disabled):hover,
    .imp-si-dest-btn:not(:disabled):not([aria-checked='true']):hover {
      background-color: var(--imp-state-hover);
      color: var(--imp-fg);
    }
  }
  .imp-si-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--imp-space-2);
  }
  .imp-si-actions > imp-button {
    min-inline-size: var(--imp-touch-min);
    min-block-size: var(--imp-touch-min);
  }
  .imp-si-actions > .imp-si-cancel {
    margin-inline-end: auto;
  }
  @media (max-width: 480px) {
    .imp-si-dialog .imp-dialog-surface {
      margin-block-start: auto;
      margin-block-end: var(--imp-space-2);
      inline-size: calc(100vi - 2 * (var(--imp-space-2) + max(var(--imp-inset-left), var(--imp-inset-right))));
    }
  }
  @media (forced-colors: active) {
    .imp-si-preview,
    .imp-si-item,
    .imp-si-dest {
      border-color: CanvasText;
    }
    .imp-si-dest-btn[aria-checked='true'] {
      border-color: Highlight;
      background-color: Highlight;
      color: HighlightText;
    }
  }
}`;

const styledDocs = new WeakSet<Document>();

export function ensureShareIntakeStyles(doc: Document): void {
  if (styledDocs.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new Ctor();
    sheet.replaceSync(SHARE_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    styledDocs.add(doc);
  } catch {
    /* non-browser shim */
  }
}

export function formatMimeBadge(mime: string): string {
  const base = (mime.split(';', 1)[0] ?? '').trim().toLowerCase();
  const [top, subRaw] = base.split('/');
  const sub = (subRaw ?? '').replace(/^x-/, '');
  if (base === 'text/plain') return 'TXT';
  if (base === 'text/markdown') return 'MD';
  if (base === 'application/pdf') return 'PDF';
  if (base === 'application/json') return 'JSON';
  if (base === 'application/zip') return 'ZIP';
  if (base === 'application/octet-stream') return 'FILE';
  if (base === 'image/jpeg') return 'JPG';
  if (sub && sub.length <= 5 && /^[a-z0-9]+$/.test(sub)) return sub.toUpperCase();
  if (top === 'image') return 'IMG';
  if (top === 'audio') return 'AUDIO';
  if (top === 'video') return 'VIDEO';
  if (top === 'text') return 'TEXT';
  return 'FILE';
}

export function iconForMime(mime: string): IconName {
  const base = mime.toLowerCase();
  if (base.startsWith('image/')) return 'image';
  if (base.startsWith('video/')) return 'video';
  if (base.startsWith('audio/')) return 'mic';
  return 'file';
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
): { readonly btn: ImpButton; readonly labelEl: HTMLSpanElement } {
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.setAttribute('variant', variant);
  btn.setAttribute('size', 'md');
  btn.dataset['testid'] = testId;
  if (iconName) {
    const ic = mkIcon(doc, iconName, 'sm');
    ic.dataset['slot'] = 'leading';
    btn.appendChild(ic);
  }
  const labelEl = doc.createElement('span');
  labelEl.textContent = label;
  btn.appendChild(labelEl);
  btn.addEventListener('imp-action', () => onPress());
  return { btn, labelEl };
}

/** Opens the Share-Sheet Intake or Quick Capture composer dialog. */
export function openShareIntakeDialog(opts: ShareIntakeDialogOptions): ShareIntakeHandle {
  defineBadge();
  defineButton();
  defineCallout();
  defineField();
  defineIcon();
  defineTextarea();

  const doc = opts.host.ownerDocument;
  const win = doc.defaultView;
  ensureShareIntakeStyles(doc);

  const share = opts.mode === 'share' ? opts.share : undefined;
  const isNativeShare = Boolean(share && opts.source === 'native');
  const maxAttachBytes = Math.min(
    NATIVE_INTAKE_LIMITS.maxShareItemBytes,
    Math.max(0, Math.trunc(opts.maxAttachBytes ?? NATIVE_INTAKE_LIMITS.maxShareItemBytes)),
  );
  const maxPreviewBytes = Math.min(
    maxAttachBytes,
    Math.max(0, Math.trunc(opts.maxPreviewBytes ?? NATIVE_INTAKE_LIMITS.maxPreviewImageBytes)),
  );
  const createUrl = opts.createObjectUrl ?? ((b: Blob) => URL.createObjectURL(b));
  const revokeUrl = opts.revokeObjectUrl ?? ((u: string) => URL.revokeObjectURL(u));
  const destinations: readonly IntakeDestination[] = opts.destinations.length > 0
    ? opts.destinations
    : [{ id: 'default', label: 'Send', submitLabel: 'Send', icon: 'send' }];
  let selectedDest =
    destinations.find((d) => d.id === opts.defaultDestination)?.id ?? destinations[0]!.id;

  const readAc = new AbortController();
  const blobUrls = new Set<string>();
  let shareCleared = false;
  let submitting = false;
  let closed = false;
  let note = '';

  const revokeOne = (url: string | null): void => {
    if (!url) return;
    blobUrls.delete(url);
    try { revokeUrl(url); } catch { /* ignore */ }
  };
  const revokeAll = (): void => {
    for (const u of blobUrls) {
      try { revokeUrl(u); } catch { /* ignore */ }
    }
    blobUrls.clear();
  };
  const clearStagedOnce = (): Promise<boolean> => {
    if (shareCleared || !isNativeShare || !share) return Promise.resolve(false);
    shareCleared = true;
    return clearNativeShare(opts.bridge, share.id);
  };

  const dlg = doc.createElement('imp-dialog') as ImpDialog;
  dlg.className = 'imp-si-dialog';
  dlg.dataset['widget'] = opts.mode === 'share' ? 'imp.share-intake' : 'imp.quick-capture';
  dlg.dataset['testid'] = opts.mode === 'share' ? 'share-intake-dialog' : 'quick-capture-dialog';
  dlg.setAttribute('size', 'md');
  dlg.setAttribute('title', opts.mode === 'share' ? 'Share to Impromptu' : 'Quick capture');

  const body = doc.createElement('div');
  body.className = 'imp-si-body';

  if (opts.notice) {
    const noticeEl = doc.createElement('imp-callout') as ImpCallout;
    noticeEl.setAttribute('tone', opts.noticeTone ?? 'info');
    noticeEl.dataset['testid'] = 'share-intake-notice';
    const sp = doc.createElement('span');
    sp.textContent = opts.notice;
    noticeEl.appendChild(sp);
    body.appendChild(noticeEl);
  }

  const errCallout = doc.createElement('imp-callout') as ImpCallout;
  errCallout.setAttribute('tone', 'danger');
  errCallout.dataset['testid'] = 'share-intake-error';
  errCallout.hidden = true;
  const errText = doc.createElement('span');
  errCallout.appendChild(errText);
  body.appendChild(errCallout);

  const safeUrl = share?.url ? sanitizeShareHttpUrl(share.url) : null;
  const shareTitle = share?.title?.trim() || undefined;
  const shareText = share?.text?.trim() ? share.text : undefined;

  if (shareTitle || safeUrl || shareText) {
    const card = doc.createElement('div');
    card.className = 'imp-si-preview';
    card.dataset['testid'] = 'share-intake-preview';
    if (shareTitle) {
      const h = doc.createElement('p');
      h.className = 'imp-si-title';
      h.dataset['testid'] = 'share-intake-title';
      h.textContent = shareTitle;
      card.appendChild(h);
    }
    if (safeUrl) {
      const a = doc.createElement('a');
      a.className = 'imp-si-url';
      a.href = safeUrl;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.title = safeUrl;
      a.dataset['testid'] = 'share-intake-url';
      a.appendChild(mkIcon(doc, 'link', 'sm'));
      const sp = doc.createElement('span');
      sp.textContent = safeUrl;
      a.appendChild(sp);
      card.appendChild(a);
    }
    if (shareText) {
      const p = doc.createElement('p');
      p.className = 'imp-si-text';
      p.dataset['testid'] = 'share-intake-text';
      p.textContent = shareText;
      const isLong = shareText.length > 280 || shareText.split('\n').length > 4;
      if (isLong) p.dataset['clamped'] = 'true';
      card.appendChild(p);
      if (isLong) {
        const exp = doc.createElement('button');
        exp.type = 'button';
        exp.className = 'imp-si-expand';
        exp.setAttribute('aria-expanded', 'false');
        exp.textContent = 'Show more';
        exp.addEventListener('click', () => {
          const clamped = p.dataset['clamped'] === 'true';
          if (clamped) delete p.dataset['clamped'];
          else p.dataset['clamped'] = 'true';
          exp.setAttribute('aria-expanded', clamped ? 'true' : 'false');
          exp.textContent = clamped ? 'Show less' : 'Show more';
        });
        card.appendChild(exp);
      }
    }
    body.appendChild(card);
  }

  const entries: ItemEntry[] = [];
  const itemsWrap = doc.createElement('div');
  itemsWrap.className = 'imp-si-items-wrap';
  const itemsHead = doc.createElement('div');
  itemsHead.className = 'imp-si-section-head';
  const itemsCountEl = doc.createElement('span');
  const itemsSizeEl = doc.createElement('span');
  itemsHead.append(itemsCountEl, itemsSizeEl);
  const itemsList = doc.createElement('ul');
  itemsList.className = 'imp-si-items';
  itemsList.dataset['testid'] = 'share-intake-items';
  itemsWrap.append(itemsHead, itemsList);

  const warnCallout = doc.createElement('imp-callout') as ImpCallout;
  warnCallout.setAttribute('tone', 'warning');
  warnCallout.dataset['testid'] = 'share-intake-warn';
  warnCallout.hidden = true;
  const warnText = doc.createElement('span');
  warnCallout.appendChild(warnText);

  const setError = (msg: string | null): void => {
    errCallout.hidden = !msg;
    errText.textContent = msg ?? '';
  };

  const syncItemRow = (entry: ItemEntry): void => {
    entry.row.hidden = entry.removed;
    entry.row.dataset['state'] = entry.state;
    const sizeTxt = formatBytes(entry.item.size, { base: 'iec' });
    let badgeText = formatMimeBadge(entry.item.mime);
    let badgeTone: BadgeTone = 'neutral';
    if (entry.state === 'loading') {
      badgeText = 'Loading…';
      badgeTone = 'info';
    } else if (entry.state === 'oversized') {
      badgeText = 'Too large';
      badgeTone = 'warn';
    } else if (entry.state === 'error') {
      badgeText = 'Failed';
      badgeTone = 'danger';
    }
    entry.statusBadge.setAttribute('tone', badgeTone);
    entry.statusBadge.textContent = badgeText;
    entry.metaEl.textContent = entry.state === 'oversized'
      ? `${sizeTxt} · max ${formatBytes(maxAttachBytes, { base: 'iec' })}`
      : sizeTxt;
    entry.retryBtn.hidden = entry.state !== 'error';
    entry.retryBtn.disabled = submitting;
    entry.removeBtn.disabled = submitting;
  };

  const loadItem = (entry: ItemEntry, makePreview: boolean): Promise<LoadedShareItem | null> => {
    if (closed || entry.removed || entry.state === 'oversized') return Promise.resolve(null);
    if (entry.loaded) return Promise.resolve(entry.loaded);
    if (entry.inflight) return entry.inflight;
    if (!isNativeShare || !share || !opts.bridge || typeof opts.bridge.readShareItem !== 'function') {
      entry.state = 'error';
      entry.error = 'Native share bridge unavailable.';
      syncItemRow(entry);
      return Promise.resolve(null);
    }
    entry.state = 'loading';
    entry.error = '';
    syncItemRow(entry);
    const job = readShareItemBlob(opts.bridge, {
      id: share.id,
      path: entry.item.path,
      expectedMime: entry.item.mime,
      expectedName: entry.item.name,
      maxBytes: maxAttachBytes,
      ...(opts.chunkBytes !== undefined ? { chunkBytes: opts.chunkBytes } : {}),
      signal: readAc.signal,
    })
      .then((loaded) => {
        if (closed || entry.removed) return null;
        entry.loaded = loaded;
        entry.state = 'ready';
        if (makePreview && SAFE_PREVIEW_IMAGE_MIMES.has(loaded.mime) && loaded.size <= maxPreviewBytes) {
          try {
            const url = createUrl(loaded.blob);
            blobUrls.add(url);
            entry.previewUrl = url;
            const img = doc.createElement('img');
            img.width = 36;
            img.height = 36;
            img.loading = 'lazy';
            img.decoding = 'async';
            img.alt = loaded.name;
            img.onerror = () => {
              if (entry.previewUrl === url) {
                revokeOne(url);
                entry.previewUrl = null;
              }
              if (!closed && !entry.removed) {
                entry.thumbWrap.replaceChildren(mkIcon(doc, iconForMime(loaded.mime), 'md'));
              }
            };
            img.src = url;
            entry.thumbWrap.replaceChildren(img);
          } catch {
            /* keep fallback icon */
          }
        }
        syncItemRow(entry);
        return loaded;
      })
      .catch((err: unknown) => {
        if (closed || entry.removed) return null;
        entry.state = 'error';
        entry.error = err instanceof Error && err.message ? err.message : 'Could not read attachment.';
        syncItemRow(entry);
        return null;
      })
      .finally(() => {
        entry.inflight = null;
      });
    entry.inflight = job;
    return job;
  };

  if (share && share.items.length > 0) {
    share.items.forEach((item, idx) => {
      const row = doc.createElement('li');
      row.className = 'imp-si-item';
      row.dataset['testid'] = `share-intake-item-${idx}`;

      const thumbWrap = doc.createElement('span');
      thumbWrap.className = 'imp-si-thumb';
      thumbWrap.appendChild(mkIcon(doc, iconForMime(item.mime), 'md'));

      const main = doc.createElement('div');
      main.className = 'imp-si-item-main';
      const nameEl = doc.createElement('span');
      nameEl.className = 'imp-si-item-name';
      nameEl.textContent = item.name;
      nameEl.title = item.name;
      const metaRow = doc.createElement('div');
      metaRow.className = 'imp-si-item-meta';
      const statusBadge = doc.createElement('imp-badge') as ImpBadge;
      statusBadge.setAttribute('variant', 'soft');
      statusBadge.setAttribute('size', 'sm');
      const metaEl = doc.createElement('span');
      metaRow.append(statusBadge, metaEl);
      main.append(nameEl, metaRow);

      const retryBtn = doc.createElement('button');
      retryBtn.type = 'button';
      retryBtn.className = 'imp-si-icon-btn';
      retryBtn.setAttribute('aria-label', `Retry loading ${item.name}`);
      retryBtn.title = `Retry ${item.name}`;
      retryBtn.appendChild(mkIcon(doc, 'refresh-cw', 'sm'));

      const removeBtn = doc.createElement('button');
      removeBtn.type = 'button';
      removeBtn.className = 'imp-si-icon-btn';
      removeBtn.setAttribute('aria-label', `Remove ${item.name}`);
      removeBtn.title = `Remove ${item.name}`;
      removeBtn.dataset['testid'] = `share-intake-remove-${idx}`;
      removeBtn.appendChild(mkIcon(doc, 'x', 'sm'));

      row.append(thumbWrap, main, retryBtn, removeBtn);
      itemsList.appendChild(row);

      const entry: ItemEntry = {
        item,
        state: item.size > maxAttachBytes ? 'oversized' : 'idle',
        removed: false,
        loaded: null,
        previewUrl: null,
        error: '',
        inflight: null,
        row,
        thumbWrap,
        statusBadge,
        metaEl,
        retryBtn,
        removeBtn,
      };
      retryBtn.addEventListener('click', () => {
        if (!submitting) void loadItem(entry, SAFE_PREVIEW_IMAGE_MIMES.has(item.mime));
      });
      removeBtn.addEventListener('click', () => {
        if (submitting) return;
        entry.removed = true;
        revokeOne(entry.previewUrl);
        entry.previewUrl = null;
        entry.loaded = null;
        syncItemRow(entry);
        syncUi();
      });
      entries.push(entry);
      syncItemRow(entry);
    });
    body.appendChild(itemsWrap);
  }
  body.appendChild(warnCallout);

  const destBtns: HTMLButtonElement[] = [];
  if (destinations.length > 1) {
    const destWrap = doc.createElement('div');
    destWrap.className = 'imp-si-dest-wrap';
    const destLbl = doc.createElement('span');
    destLbl.className = 'imp-si-section-head';
    destLbl.textContent = 'Destination';
    const destGroup = doc.createElement('div');
    destGroup.className = 'imp-si-dest';
    destGroup.setAttribute('role', 'radiogroup');
    destGroup.setAttribute('aria-label', 'Destination');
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
      b.className = 'imp-si-dest-btn';
      b.setAttribute('role', 'radio');
      b.dataset['dest'] = d.id;
      b.dataset['testid'] = `share-intake-dest-${d.id}`;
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
        const next = destinations[(idx + (fwd ? 1 : -1) + destinations.length) % destinations.length];
        if (next) selectDest(next.id, true);
      });
      destBtns.push(b);
      destGroup.appendChild(b);
    });
    destWrap.append(destLbl, destGroup);
    body.appendChild(destWrap);
  }

  const ta = doc.createElement('imp-textarea') as ImpTextarea;
  ta.setAttribute('rows', opts.mode === 'capture' ? '4' : '2');
  ta.setAttribute('max-rows', '6');
  ta.setAttribute('maxlength', '8000');
  ta.setAttribute('placeholder', opts.mode === 'capture' ? 'Capture a thought, task, or note…' : 'Add an optional note…');
  ta.dataset['testid'] = 'share-intake-note';
  ta.addEventListener('imp-input', (ev) => {
    note = (ev as CustomEvent<TextareaValueDetail>).detail?.value ?? ta.value;
    syncUi();
  });
  ta.addEventListener('keydown', (ev) => {
    if (ev.isComposing || ev.keyCode === 229) return;
    if (ev.key === 'Enter' && (ev.metaKey || ev.ctrlKey)) {
      ev.preventDefault();
      void handleSubmit();
    }
  });
  const fld = doc.createElement('imp-field') as ImpField;
  fld.setAttribute('label', opts.mode === 'capture' ? 'Note' : 'Note (optional)');
  if (opts.mode === 'capture') fld.setAttribute('required', '');
  fld.appendChild(ta);
  body.appendChild(fld);

  const actions = doc.createElement('div');
  actions.className = 'imp-si-actions';
  actions.dataset['slot'] = 'actions';
  const cancelCtl = mkButton(doc, 'Cancel', 'ghost', 'share-intake-cancel', () => finishClose('cancelled'));
  cancelCtl.btn.classList.add('imp-si-cancel');
  const submitCtl = mkButton(doc, destinations[0]!.submitLabel, 'primary', 'share-intake-submit', () => {
    void handleSubmit();
  }, 'send');
  actions.append(cancelCtl.btn, submitCtl.btn);
  dlg.append(body, actions);

  const syncUi = (): void => {
    const active = entries.filter((e) => !e.removed);
    const sendable = active.filter((e) => e.state !== 'oversized');
    const oversized = active.length - sendable.length;
    const totalBytes = sendable.reduce((acc, e) => acc + e.item.size, 0);
    itemsWrap.hidden = active.length === 0;
    itemsCountEl.textContent = `Attachments (${active.length})`;
    itemsSizeEl.textContent = formatBytes(totalBytes, { base: 'iec' });

    const skippedBase = share?.skippedItems ?? 0;
    const warns: string[] = [];
    if (oversized > 0) {
      warns.push(
        `${oversized} ${oversized === 1 ? 'file exceeds' : 'files exceed'} the ${formatBytes(maxAttachBytes, { base: 'iec' })} limit and will be skipped.`,
      );
    }
    if (skippedBase > 0) {
      warns.push(`${skippedBase} unsupported or oversized ${skippedBase === 1 ? 'item was' : 'items were'} skipped.`);
    }
    warnCallout.hidden = warns.length === 0;
    warnText.textContent = warns.join(' ');

    const hasContent = Boolean(note.trim() || shareTitle || safeUrl || shareText || sendable.length > 0);
    const dest = destinations.find((d) => d.id === selectedDest) ?? destinations[0]!;
    submitCtl.labelEl.textContent = dest.submitLabel;
    submitCtl.btn.disabled = submitting || !hasContent;
    submitCtl.btn.loading = submitting;
    for (const b of destBtns) b.disabled = submitting;
    for (const e of entries) {
      e.retryBtn.disabled = submitting;
      e.removeBtn.disabled = submitting;
    }
  };

  const handleSubmit = async (): Promise<void> => {
    if (closed || submitting) return;
    const sendable = entries.filter((e) => !e.removed && e.state !== 'oversized');
    const hasContent = Boolean(note.trim() || shareTitle || safeUrl || shareText || sendable.length > 0);
    if (!hasContent) return;

    setError(null);
    submitting = true;
    syncUi();

    const files: File[] = [];
    for (const entry of sendable) {
      const loaded = await loadItem(entry, false);
      if (closed) return;
      if (!loaded) {
        submitting = false;
        setError(entry.error || `Could not read ${entry.item.name}. Retry or remove it to continue.`);
        syncUi();
        return;
      }
      files.push(loaded.file);
    }

    const oversized = entries.filter((e) => !e.removed && e.state === 'oversized').length;
    try {
      const res = await opts.onSubmit({
        mode: opts.mode,
        destination: selectedDest,
        ...(share ? { shareId: share.id } : {}),
        ...(shareTitle ? { title: shareTitle } : {}),
        ...(safeUrl ? { url: safeUrl } : {}),
        ...(shareText ? { text: shareText } : {}),
        note: note.trim(),
        files: Object.freeze(files),
        skippedCount: (share?.skippedItems ?? 0) + oversized,
      });
      if (closed) return;
      if (res && res.ok === false) {
        submitting = false;
        setError(res.error || 'Could not send. Your draft is kept — try again.');
        syncUi();
        return;
      }
      await clearStagedOnce();
      finishClose('sent');
    } catch (err) {
      if (closed) return;
      submitting = false;
      setError(err instanceof Error && err.message ? err.message : 'Could not send. Your draft is kept — try again.');
      syncUi();
    }
  };

  const onAbort = (): void => finishClose('cancelled');

  const finishClose = (outcome: 'sent' | 'cancelled'): void => {
    if (closed) return;
    closed = true;
    readAc.abort();
    revokeAll();
    void clearStagedOnce();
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
    void clearStagedOnce();
    return Object.freeze({ dialog: dlg, close: () => {} });
  }
  opts.signal?.addEventListener('abort', onAbort, { once: true });

  const suppressFocus = shouldSuppressAutoFocus(win);
  syncUi();
  opts.host.appendChild(dlg);
  const innerTa = ta.querySelector<HTMLTextAreaElement>('textarea');
  if (suppressFocus && innerTa) innerTa.tabIndex = -1;
  dlg.open = true;
  if (suppressFocus && innerTa) innerTa.removeAttribute('tabindex');

  // On desktop capture mode, focus the textarea; on mobile/coarse pointer, keep focus off
  // the editable so the soft keyboard does not immediately cover the sheet (INV-FOCUS-02).
  if (opts.mode === 'capture' && !suppressFocus) {
    innerTa?.focus({ preventScroll: true });
  }

  // Lazily hydrate inline thumbnails for safe raster images sequentially (respects bridge rate limit).
  if (isNativeShare && entries.length > 0) {
    void (async () => {
      for (const entry of entries) {
        if (closed) break;
        if (
          !entry.removed
          && entry.state === 'idle'
          && SAFE_PREVIEW_IMAGE_MIMES.has(entry.item.mime)
          && entry.item.size <= maxPreviewBytes
        ) {
          await loadItem(entry, true);
        }
      }
    })();
  }

  return Object.freeze({
    dialog: dlg,
    close: () => finishClose('cancelled'),
  });
}
