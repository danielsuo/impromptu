// plugins/diff/ui/diff_media_render.ts — Pure synchronous renderers for the bare /?view=diff
// change picker, coverage meter, callouts/state cards, and safe binary/image/SVG diffs (*_render.ts).

import type { ImpCallout } from '@imp/components/callout';
import type { ImpInput } from '@imp/components/input';
import type { ImpMeter } from '@imp/components/meter';
import type { ImpStateCard } from '@imp/components/state_card';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import { formatBytes, formatRelativeTime } from '@imp/core/format';
import { el, handleListNavKey, mkBadge, mkButton, mkDelta, setAttr, setBoolAttr, setText, syncChildren, syncDelayedSkeleton } from './diff_dom.js';
import {
  PICKER_SCOPES,
  filterPickerItems,
  formatCoverageLabel,
  isCoverageVerified,
  isSafeRaster,
  isSvgPath,
  shortChangeRef,
} from './diff_model.js';
import type {
  ChangeSnapshot,
  DiffCallbacks,
  DiffPickerScope,
  DiffUiState,
  FileDiff,
  FileDiffMeta,
  ImageCompareMode,
} from './diff_types.js';

const IMG_MODES: readonly { id: ImageCompareMode; label: string }[] = [
  { id: 'side', label: 'Side by side' },
  { id: 'wipe', label: 'Wipe' },
  { id: 'toggle', label: 'Toggle' },
  { id: 'overlay', label: 'Overlay' },
];

export function mkStateCard(doc: Document, kind: 'empty' | 'error' | 'offline', title: string, desc: string, action?: HTMLElement): ImpStateCard {
  const sc = doc.createElement('imp-state-card') as ImpStateCard;
  sc.setAttribute('kind', kind);
  sc.title = title;
  sc.setAttribute('description', desc);
  if (action) { action.dataset['slot'] = 'actions'; sc.appendChild(action); }
  return sc;
}

export function mkCallout(doc: Document, tone: 'info' | 'success' | 'warning' | 'danger', title: string, text: string, action?: HTMLElement): ImpCallout {
  const c = doc.createElement('imp-callout') as ImpCallout;
  c.setAttribute('tone', tone);
  c.title = title;
  if (text) c.appendChild(el(doc, 'span', undefined, text));
  if (action) { action.dataset['slot'] = 'actions'; c.appendChild(action); }
  return c;
}

export function syncCoverageMeter(meter: ImpMeter, labelEl: HTMLElement, state: DiffUiState): void {
  const cov = state.tour?.coverage;
  if (!cov) { meter.hidden = true; labelEl.hidden = true; return; }
  meter.hidden = false;
  labelEl.hidden = false;
  const total = cov.total_hunks + cov.total_file_only;
  const covered = cov.covered_hunks + cov.covered_file_only;
  const ok = isCoverageVerified(cov);
  const lbl = formatCoverageLabel(cov);
  setAttr(meter, 'min', '0');
  setAttr(meter, 'max', String(Math.max(1, total)));
  setAttr(meter, 'value', String(total === 0 ? 1 : covered));
  setAttr(meter, 'tone', ok ? 'ok' : 'warn');
  setAttr(meter, 'label', lbl);
  setAttr(meter, 'data-verified', ok ? 'true' : 'false');
  setText(labelEl, ok ? 'Verified 100% coverage' : 'Coverage incomplete');
}

export function renderBinaryOrImage(
  doc: Document,
  file: FileDiffMeta,
  fd: FileDiff | undefined,
  state: DiffUiState,
  cb: DiffCallbacks,
): HTMLElement {
  const box = el(doc, 'div', 'df-media-box');
  box.dataset['part'] = 'binary-diff';
  const bin = fd?.binary;
  const mime = bin?.mime_type || (isSvgPath(file.path) ? 'image/svg+xml' : file.category === 'image' ? 'image/*' : 'application/octet-stream');
  if (isSvgPath(file.path, mime)) {
    box.dataset['kind'] = 'svg';
    box.appendChild(mkCallout(doc, 'info', 'SVG shown as text only', 'Inline SVG rendering is disabled for safety. Inspect the source diff below or open the file directly.'));
    return box;
  }
  const pair = state.fileBlobs.get(file.path);
  const oldSz = bin?.old_size_bytes ?? pair?.oldMeta?.size_bytes ?? null;
  const newSz = bin?.new_size_bytes ?? pair?.newMeta?.size_bytes ?? (file.size_bytes || null);
  const metaParts = [mime];
  if (oldSz !== null && newSz !== null) {
    const d = newSz - oldSz;
    metaParts.push(`${formatBytes(oldSz)} \u2192 ${formatBytes(newSz)} (${d >= 0 ? '+' : '-'}${formatBytes(Math.abs(d))})`);
  } else if (newSz !== null) metaParts.push(formatBytes(newSz));
  else if (oldSz !== null) metaParts.push(formatBytes(oldSz));
  box.appendChild(el(doc, 'div', 'df-media-meta df-mono', metaParts.join(' \u00b7 ')));

  const oldSha = bin?.old_sha256 ?? pair?.oldMeta?.sha256;
  const newSha = bin?.new_sha256 ?? pair?.newMeta?.sha256;
  if (oldSha || newSha) {
    const shas = el(doc, 'div', 'df-muted df-mono');
    shas.textContent = [oldSha ? `old ${oldSha.slice(0, 16)}` : '', newSha ? `new ${newSha.slice(0, 16)}` : ''].filter(Boolean).join(' \u00b7 ');
    box.appendChild(shas);
  }

  const safeOld = isSafeRaster(file.path, pair?.oldMeta?.mime_type ?? mime, pair?.oldMeta?.safe_inline_image ?? bin?.safe_inline_image);
  const safeNew = isSafeRaster(file.path, pair?.newMeta?.mime_type ?? mime, pair?.newMeta?.safe_inline_image ?? bin?.safe_inline_image);
  const canPreview = (safeOld || safeNew) && !isSvgPath(file.path, mime);
  if (!canPreview) {
    box.dataset['kind'] = 'binary';
    if (file.status === 'renamed' && file.old_path) {
      box.appendChild(el(doc, 'p', 'df-muted', `Renamed from ${file.old_path} with no content hunks.`));
    } else if (file.status === 'mode_only') {
      box.appendChild(el(doc, 'p', 'df-muted', `Mode changed: ${file.old_mode ?? '?'} \u2192 ${file.new_mode ?? '?'}.`));
    } else if (file.category !== 'binary' && file.category !== 'image') {
      box.appendChild(el(doc, 'p', 'df-muted', 'No text hunks in this file.'));
    }
    return box;
  }

  box.dataset['kind'] = 'image';
  if (!pair?.oldUrl && !pair?.newUrl) {
    if (pair?.error) box.appendChild(el(doc, 'p', 'df-err-text', pair.error));
    if (state.snapshot?.caps.blobs || bin?.old_blob_ref || bin?.new_blob_ref) {
      const btn = mkButton(doc, pair?.loading ? 'Loading image\u2026' : 'Load image preview', {
        variant: 'outline', action: 'load-image', onAction: () => cb.onLoadBlobs(file.path),
      });
      setBoolAttr(btn, 'disabled', Boolean(pair?.loading));
      box.appendChild(btn);
    }
    return box;
  }

  const mode = state.imageModes.get(file.path) ?? 'side';
  const step = state.imageSteps.get(file.path) ?? 5;
  const showBefore = state.imageShowBefore.has(file.path);
  const hasBoth = Boolean(pair.oldUrl && pair.newUrl);
  if (hasBoth) {
    const bar = el(doc, 'div', 'df-img-bar');
    for (const m of IMG_MODES) {
      const b = mkButton(doc, m.label, {
        variant: mode === m.id ? 'primary' : 'ghost', action: `img-mode-${m.id}`,
        onAction: () => cb.onImageMode(file.path, m.id),
      });
      setAttr(b, 'aria-pressed', mode === m.id ? 'true' : 'false');
      bar.appendChild(b);
    }
    if (mode === 'wipe' || mode === 'overlay') {
      const rng = el(doc, 'input', 'df-img-range');
      rng.type = 'range'; rng.min = '0'; rng.max = '10'; rng.value = String(step);
      rng.setAttribute('aria-label', mode === 'wipe' ? 'Wipe split position' : 'After image opacity');
      rng.addEventListener('input', () => cb.onImageStep(file.path, Number(rng.value)));
      bar.appendChild(rng);
    } else if (mode === 'toggle') {
      bar.appendChild(mkButton(doc, showBefore ? 'Showing: Before' : 'Showing: After', {
        variant: 'outline', action: 'img-toggle-side', onAction: () => cb.onImageToggleSide(file.path),
      }));
    }
    box.appendChild(bar);
  }

  const mkImg = (src: string, alt: string, cls: string): HTMLImageElement => {
    const img = el(doc, 'img', cls);
    img.src = src; img.alt = alt; img.decoding = 'async';
    return img;
  };
  const stage = el(doc, 'div', 'df-img-stage');
  stage.dataset['mode'] = hasBoth ? mode : 'side';
  stage.dataset['step'] = String(step);
  if (!hasBoth || mode === 'side') {
    if (pair.oldUrl) {
      const fig = el(doc, 'figure', 'df-img-fig');
      fig.append(el(doc, 'figcaption', 'df-muted', 'Before'), mkImg(pair.oldUrl, `Before ${file.path}`, 'df-img'));
      stage.appendChild(fig);
    }
    if (pair.newUrl) {
      const fig = el(doc, 'figure', 'df-img-fig');
      fig.append(el(doc, 'figcaption', 'df-muted', 'After'), mkImg(pair.newUrl, `After ${file.path}`, 'df-img'));
      stage.appendChild(fig);
    }
  } else if (mode === 'toggle') {
    stage.appendChild(mkImg(showBefore ? pair.oldUrl! : pair.newUrl!, `${showBefore ? 'Before' : 'After'} ${file.path}`, 'df-img'));
  } else {
    stage.append(
      mkImg(pair.oldUrl!, `Before ${file.path}`, 'df-img df-img-before'),
      mkImg(pair.newUrl!, `After ${file.path}`, 'df-img df-img-after'),
    );
  }
  box.appendChild(stage);
  return box;
}

export function renderVisualChecks(doc: Document, snap: ChangeSnapshot, state: DiffUiState, cb: DiffCallbacks): HTMLElement | null {
  const media = snap.media ?? [];
  if (!media.length) return null;
  const det = el(doc, 'details', 'df-visual-checks');
  det.dataset['part'] = 'visual-checks';
  det.appendChild(el(doc, 'summary', 'df-fix-sum', `Visual checks (${media.length})`));
  const grid = el(doc, 'div', 'df-media-grid');
  for (const m of media) {
    const card = el(doc, 'div', 'df-media-item');
    card.appendChild(el(doc, 'div', 'df-author', m.label));
    const info = [m.mime_type, m.width && m.height ? `${m.width}\u00d7${m.height}` : '', m.size_bytes ? formatBytes(m.size_bytes) : ''].filter(Boolean).join(' \u00b7 ');
    card.appendChild(el(doc, 'div', 'df-muted df-mono', info));
    const safe = isSafeRaster(m.path ?? m.label, m.mime_type, m.safe_inline_image);
    for (const [tag, ref] of [['Before', m.before_blob], ['After', m.after_blob], ['Capture', m.blob_ref]] as const) {
      if (!ref || !safe) continue;
      const url = state.mediaUrls.get(ref);
      if (url) {
        const img = el(doc, 'img', 'df-img');
        img.src = url; img.alt = `${m.label} (${tag})`;
        card.appendChild(img);
      } else {
        card.appendChild(mkButton(doc, `Load ${tag}`, { variant: 'outline', onAction: () => cb.onLoadMedia(ref) }));
      }
    }
    grid.appendChild(card);
  }
  det.appendChild(grid);
  return det;
}

export class DiffPickerDom {
  private built = false;
  private tabs: ImpTabs | null = null;
  private input: ImpInput | null = null;
  private refresh: HTMLElement | null = null;
  private list: HTMLElement | null = null;
  private sig = '';

  sync(host: HTMLElement, state: DiffUiState, cb: DiffCallbacks): void {
    const doc = host.ownerDocument;
    if (!this.built) {
      this.built = true;
      const wrap = el(doc, 'div', 'df-picker-wrap');
      const hd = el(doc, 'div', 'df-picker-head');
      hd.appendChild(el(doc, 'h1', 'df-title', 'Changes & reviews'));
      const form = el(doc, 'form', 'df-picker-form');
      const inp = doc.createElement('imp-input') as ImpInput;
      inp.dataset['part'] = 'picker-ref-input';
      inp.setAttribute('size', 'sm');
      inp.setAttribute('placeholder', 'Open ref (git:HEAD, jj:@, patch:\u2026, review:\u2026)');
      inp.setAttribute('aria-label', 'Change reference');
      inp.addEventListener('imp-input', (ev) => {
        const d = (ev as CustomEvent<{ value?: string }>).detail;
        cb.onPickerInput(typeof d?.value === 'string' ? d.value : inp.value);
      });
      const openBtn = mkButton(doc, 'Open', {
        variant: 'primary', action: 'picker-open',
        onAction: () => { if (inp.value.trim()) cb.onOpenChange(inp.value.trim()); },
      });
      form.addEventListener('submit', (ev) => {
        ev.preventDefault();
        if (inp.value.trim()) cb.onOpenChange(inp.value.trim());
      });
      form.append(inp, openBtn);
      this.refresh = mkButton(doc, 'Refresh', {
        variant: 'ghost', icon: 'refresh-cw', action: 'picker-refresh',
        onAction: () => cb.onRefreshPicker(true),
      });
      hd.append(form, this.refresh);

      const tabs = doc.createElement('imp-tabs') as ImpTabs;
      tabs.dataset['part'] = 'picker-tabs';
      tabs.setAttribute('variant', 'line');
      tabs.setAttribute('aria-label', 'Change buckets');
      tabs.tabs = PICKER_SCOPES.map((s) => ({ id: s.id, label: s.label }));
      tabs.addEventListener('imp-change', (ev) => {
        const v = (ev as CustomEvent<TabsChangeDetail>).detail?.value;
        if (v === 'incoming' || v === 'authored' || v === 'cc' || v === 'recent') cb.onPickerScope(v as DiffPickerScope);
      });
      this.list = el(doc, 'div', 'df-picker-list');
      this.list.addEventListener('keydown', (ev) => { handleListNavKey(ev, this.list!, '.df-picker-row', true); });
      this.tabs = tabs;
      this.input = inp;
      wrap.append(hd, tabs, this.list);
      host.appendChild(wrap);
    }

    if (this.tabs!.value !== state.pickerScope) this.tabs!.value = state.pickerScope;
    if (this.input!.value !== state.pickerInput) this.input!.value = state.pickerInput;
    setBoolAttr(this.refresh!, 'loading', state.pickerLoading);
    setBoolAttr(this.refresh!, 'disabled', state.pickerLoading || state.offline);

    const items = filterPickerItems(state.picker?.page.items ?? [], state.route.q);
    const sig = JSON.stringify([
      Boolean(state.picker), state.pickerLoading, state.pickerLoadingVisible, state.pickerError, state.pickerScope, state.route.q, state.offline,
      items.map((i) => `${i.change_ref}:${i.latest_rev ?? ''}:${i.unresolved_count ?? 0}:${i.updated_at_ms ?? 0}`),
    ]);
    if (this.sig === sig) return;
    this.sig = sig;

    if (!state.picker && state.pickerError) {
      syncChildren(this.list!, [mkStateCard(
        doc, state.offline ? 'offline' : 'error', 'Could not load changes', state.pickerError,
        mkButton(doc, 'Retry', { variant: 'primary', onAction: () => cb.onRefreshPicker(false) }),
      )]);
      return;
    }
    if (!state.picker) {
      syncDelayedSkeleton(this.list!, 4, state.pickerLoading && state.pickerLoadingVisible);
      return;
    }
    if (!items.length) {
      if (state.route.q.trim()) {
        syncChildren(this.list!, [mkStateCard(
          doc, 'empty', 'No matching changes',
          'Clear the active search filter to view all changes in this bucket.',
          mkButton(doc, 'Clear filter', { variant: 'outline', action: 'clear-filter', onAction: () => cb.onQueryChange('') }),
        )]);
        return;
      }
      const bucket = PICKER_SCOPES.find((s) => s.id === state.pickerScope)?.label ?? 'this bucket';
      syncChildren(this.list!, [mkStateCard(
        doc, 'empty', `No changes in ${bucket}`,
        'Enter a change reference above (or run /diff <ref> from the omnibox) to open a diff.',
        state.picker.review_providers?.some((p) => p.caps?.list_changes)
          ? mkButton(doc, 'Check remote reviews', { variant: 'outline', onAction: () => cb.onRefreshPicker(true) })
          : undefined,
      )]);
      return;
    }
    const rows = items.map((it) => {
      const a = el(doc, 'a', 'df-picker-row');
      a.href = `/?view=diff&change=${encodeURIComponent(it.change_ref)}`;
      a.dataset['changeRef'] = it.change_ref;
      a.addEventListener('click', (ev) => {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button !== 0) return;
        ev.preventDefault();
        cb.onOpenChange(it.change_ref);
      });
      const top = el(doc, 'div', 'df-picker-row-top');
      top.appendChild(el(doc, 'span', 'df-picker-title', it.title || it.change_ref));
      if (it.in_attention) top.appendChild(mkBadge(doc, 'Attention', 'accent'));
      top.appendChild(mkBadge(doc, it.state, it.state === 'landed' ? 'ok' : it.state === 'abandoned' ? 'neutral' : 'info', 'outline'));
      if (it.unresolved_count) top.appendChild(mkBadge(doc, `${it.unresolved_count} unresolved`, 'warn'));
      const meta = [
        shortChangeRef(it.change_ref), it.author, it.latest_rev ? `rev ${it.latest_rev}` : '',
        it.updated_at_ms ? formatRelativeTime(it.updated_at_ms, { now: state.nowMs, style: 'short' }) : '',
      ].filter(Boolean).join(' \u00b7 ');
      const sub = el(doc, 'div', 'df-picker-meta');
      sub.appendChild(el(doc, 'span', 'df-muted df-mono', meta));
      if (it.stats) sub.appendChild(mkDelta(doc, it.stats.added, it.stats.deleted));
      a.append(top, sub);
      return a;
    });
    syncChildren(this.list!, rows);
  }
}
