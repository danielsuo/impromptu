// Zone A native-intake adapter (iOS WKWebView & Android WebViewAssetLoader).
// Defers actions while Zone B is opening/open so iOS can reclaim them for the
// paired Workbench; when unconnected, stages recordings, shares, and quick
// captures locally in bounded IndexedDB (with in-memory fallback) and clears
// native staged share temp files on save or cancel.

import { type ImpButton, defineButton } from '@imp/components/button';
import '@imp/components/dialog';
import type { ImpDialog } from '@imp/components/dialog';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import {
  type ImpNativeIntakeBridge,
  NATIVE_INTAKE_LIMITS,
  type NativeAction,
  type NativeActionRouter,
  type NativeActionSource,
  type NativeIntakeWindowLike,
  type NativeShareAction,
  clearNativeShare,
  createNativeActionRouter,
} from '@imp/components/native_intake';
import type { ShareIntakeHandle } from '@imp/components/share_intake';
import { createWorkingToasts } from '@imp/components/toast';
import type {
  IntakeDestination,
  VoiceRecorderEnv,
  VoiceRecorderHandle,
} from '@imp/components/voice_recorder';
import { copyText, formatBytes } from '@imp/core/format';
import { getIdbFactory } from '@imp/core/idb';

import type { ZoneAController } from './controller.js';
import type { ZoneAHostBridge } from './host_bridge.js';
import { effectiveDisplayName } from './registry.js';

export const ZONE_A_INTAKE_DB_NAME = 'imp.zone_a.intake.v1' as const;
export const ZONE_A_INTAKE_STORE_NAME = 'captures' as const;
export const ZONE_A_MAX_STAGED_CAPTURES = 16;
export const ZONE_A_MAX_STAGED_BYTES = NATIVE_INTAKE_LIMITS.maxShareTotalBytes;

export interface StagedCaptureFile {
  readonly name: string;
  readonly mime: string;
  readonly size: number;
  readonly blob: Blob;
}

export interface StagedZoneACapture {
  readonly id: string;
  readonly kind: 'recording' | 'share' | 'capture';
  readonly createdAtMs: number;
  readonly title?: string;
  readonly url?: string;
  readonly text?: string;
  readonly note?: string;
  readonly durationMs?: number;
  readonly totalBytes: number;
  readonly files: readonly StagedCaptureFile[];
  /** True when IndexedDB was unavailable or rejected and the item lives only in session memory. */
  readonly ephemeral?: boolean;
}

export interface ZoneAIntakeStore {
  list(): Promise<readonly StagedZoneACapture[]>;
  save(entry: Omit<StagedZoneACapture, 'id' | 'createdAtMs' | 'totalBytes' | 'ephemeral'>): Promise<StagedZoneACapture>;
  remove(id: string): Promise<void>;
}

export interface ZoneANativeIntakeOptions {
  readonly root: HTMLElement;
  readonly controller: Pick<ZoneAController, 'state' | 'subscribe' | 'openInstance' | 'showSwitcher'>;
  readonly bridge?: Pick<ZoneAHostBridge, 'nativeIntake'>;
  readonly intakeBridge?: ImpNativeIntakeBridge | null;
  readonly window?: NativeIntakeWindowLike | null;
  readonly initialSearch?: string;
  readonly store?: ZoneAIntakeStore;
  readonly recorderEnv?: VoiceRecorderEnv;
  readonly chunkBytes?: number;
  readonly signal?: AbortSignal;
}

export interface ZoneANativeIntakeHandle {
  readonly router: NativeActionRouter;
  readonly store: ZoneAIntakeStore;
  openRecorder(): Promise<void>;
  openCapture(): Promise<void>;
  openShare(share: NativeShareAction, source?: NativeActionSource): Promise<void>;
  openSearch(): void;
  openStagedCaptures(): Promise<void>;
  dispose(): void;
}

const ZONE_A_RECORD_DEST: readonly IntakeDestination[] = Object.freeze([
  { id: 'local', label: 'This device', submitLabel: 'Stop & Save', icon: 'inbox' },
]);

const ZONE_A_SHARE_DEST: readonly IntakeDestination[] = Object.freeze([
  { id: 'local', label: 'This device', submitLabel: 'Save locally', icon: 'inbox' },
]);

const ZONE_A_NOTICE =
  'Not connected to a server. Saved locally to export or copy (not uploaded automatically).';

const ZONE_A_STAGED_CSS = `@layer widgets {
  .imp-za-staged-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
    min-block-size: var(--imp-touch-min);
    padding-block: var(--imp-space-1);
    padding-inline: var(--imp-space-4);
    border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
    background-color: var(--imp-accent-soft);
    color: var(--imp-fg);
    box-sizing: border-box;
    min-inline-size: 0;
  }
  .imp-za-staged-bar-info {
    display: flex;
    align-items: center;
    gap: var(--imp-space-2);
    min-inline-size: 0;
    font-size: var(--imp-fs-sm);
  }
  .imp-za-staged-bar-info > imp-icon {
    flex: 0 0 auto;
    color: var(--imp-accent-text);
  }
  .imp-za-staged-bar-label {
    font-weight: var(--imp-fw-medium);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .imp-za-staged-bar-meta {
    font-size: var(--imp-fs-xs);
    color: var(--imp-fg-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-inline-size: 0;
  }
  .imp-za-staged-bar > imp-button {
    flex: 0 0 auto;
    min-inline-size: var(--imp-touch-min);
    min-block-size: var(--imp-touch-min);
  }
  .imp-za-staged-list {
    display: flex;
    flex-direction: column;
    gap: var(--imp-space-2);
  }
  .imp-za-staged-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--imp-space-2);
    padding: var(--imp-space-2);
    border: var(--imp-border-width) solid var(--imp-border-subtle);
    border-radius: var(--imp-radius-md);
    background-color: var(--imp-surface-1);
    min-inline-size: 0;
  }
  .imp-za-staged-row-label {
    flex: 1 1 10rem;
    min-inline-size: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: var(--imp-fs-sm);
  }
  .imp-za-staged-row-actions {
    display: inline-flex;
    flex-wrap: wrap;
    gap: var(--imp-space-1);
  }
  .imp-za-staged-row-actions > imp-button {
    min-inline-size: var(--imp-touch-min);
    min-block-size: var(--imp-touch-min);
  }
}`;

const adoptedStagedDocs = new WeakSet<Document>();

function ensureStagedStyles(doc: Document): void {
  if (adoptedStagedDocs.has(doc)) return;
  const SheetCtor = doc.defaultView?.CSSStyleSheet ?? globalThis.CSSStyleSheet;
  if (typeof SheetCtor !== 'function' || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new SheetCtor();
    sheet.replaceSync(ZONE_A_STAGED_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    adoptedStagedDocs.add(doc);
  } catch {
    /* ignore in environments without constructable stylesheets */
  }
}

let captureSeq = 0;

function mintCaptureId(): string {
  captureSeq += 1;
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().slice(0, 12)
      : `${Date.now().toString(36)}-${captureSeq}`;
  return `za-cap-${rand}`;
}

function openIntakeDb(factory: IDBFactory): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const req = factory.open(ZONE_A_INTAKE_DB_NAME, 1);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(ZONE_A_INTAKE_STORE_NAME)) {
        db.createObjectStore(ZONE_A_INTAKE_STORE_NAME, { keyPath: 'id' });
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('Could not open local capture database.'));
  });
}

function idbReq<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('IndexedDB request failed.'));
  });
}

function idbTxDone(tx: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted.'));
    tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed.'));
  });
}

/** Bounded local staging store for unconnected Zone A recordings/shares (IDB + memory fallback). */
export function createZoneAIntakeStore(opts: {
  readonly idbFactory?: IDBFactory | null;
  readonly maxItems?: number;
  readonly maxBytes?: number;
} = {}): ZoneAIntakeStore {
  const maxItems = Math.max(1, opts.maxItems ?? ZONE_A_MAX_STAGED_CAPTURES);
  const maxBytes = Math.max(1024, opts.maxBytes ?? ZONE_A_MAX_STAGED_BYTES);
  const factory = opts.idbFactory !== undefined ? opts.idbFactory : getIdbFactory();
  const mem = new Map<string, StagedZoneACapture>();
  let dbPromise: Promise<IDBDatabase | null> | null = null;

  const getDb = (): Promise<IDBDatabase | null> => {
    if (!factory) return Promise.resolve(null);
    dbPromise ??= openIntakeDb(factory).catch(() => null);
    return dbPromise;
  };

  const list = async (): Promise<readonly StagedZoneACapture[]> => {
    const merged = new Map<string, StagedZoneACapture>();
    const db = await getDb();
    if (db) {
      try {
        const tx = db.transaction(ZONE_A_INTAKE_STORE_NAME, 'readonly');
        const all = (await idbReq(tx.objectStore(ZONE_A_INTAKE_STORE_NAME).getAll())) as StagedZoneACapture[];
        for (const entry of all) merged.set(entry.id, entry);
      } catch {
        /* still return any session-memory entries below */
      }
    }
    for (const [id, entry] of mem) {
      if (!merged.has(id)) merged.set(id, entry);
    }
    return Array.from(merged.values()).sort((a, b) => b.createdAtMs - a.createdAtMs);
  };

  const remove = async (id: string): Promise<void> => {
    mem.delete(id);
    const db = await getDb();
    if (!db) return;
    try {
      const tx = db.transaction(ZONE_A_INTAKE_STORE_NAME, 'readwrite');
      const req = idbReq(tx.objectStore(ZONE_A_INTAKE_STORE_NAME).delete(id));
      await Promise.all([req, idbTxDone(tx)]);
    } catch {
      /* ignore */
    }
  };

  const save: ZoneAIntakeStore['save'] = async (input) => {
    const totalBytes = input.files.reduce((acc, f) => acc + Math.max(0, f.size), 0);
    if (totalBytes > maxBytes) {
      throw new Error(`Capture exceeds the ${formatBytes(maxBytes, { base: 'iec' })} local staging limit.`);
    }
    const existing = await list();
    const used = existing.reduce((acc, e) => acc + e.totalBytes, 0);
    if (existing.length >= maxItems) {
      throw new Error(
        `Local staging is full (${maxItems} captures). Open Saved captures to export or remove an older item.`,
      );
    }
    if (used + totalBytes > maxBytes) {
      throw new Error(`Not enough local staging space (max ${formatBytes(maxBytes, { base: 'iec' })}).`);
    }
    const base = {
      ...input,
      id: mintCaptureId(),
      createdAtMs: Date.now(),
      totalBytes,
      files: Object.freeze([...input.files]),
    };
    const db = await getDb();
    if (db) {
      try {
        const record: StagedZoneACapture = Object.freeze(base);
        const tx = db.transaction(ZONE_A_INTAKE_STORE_NAME, 'readwrite');
        const req = idbReq(tx.objectStore(ZONE_A_INTAKE_STORE_NAME).put(record));
        await Promise.all([req, idbTxDone(tx)]);
        return record;
      } catch {
        /* fall through to ephemeral session memory (flagged below) */
      }
    }
    const ephemeralRecord: StagedZoneACapture = Object.freeze({ ...base, ephemeral: true });
    mem.set(ephemeralRecord.id, ephemeralRecord);
    return ephemeralRecord;
  };

  return Object.freeze({ list, save, remove });
}

function mkBtn(doc: Document, label: string, variant: 'primary' | 'ghost', testId: string, onPress: () => void): ImpButton {
  const b = doc.createElement('imp-button') as ImpButton;
  b.setAttribute('variant', variant);
  b.setAttribute('size', 'md');
  b.dataset['testid'] = testId;
  b.textContent = label;
  b.addEventListener('imp-action', () => onPress());
  return b;
}

/** Attaches the shared native-action router to Zone A after `controller.boot()`. */
export function attachZoneANativeIntake(opts: ZoneANativeIntakeOptions): ZoneANativeIntakeHandle {
  const doc = opts.root.ownerDocument;
  const ac = new AbortController();
  const toasts = createWorkingToasts(doc, ac.signal);
  const store = opts.store ?? createZoneAIntakeStore();

  let activeKind: 'record' | 'capture' | 'share' | 'search' | null = null;
  let activeRecorder: VoiceRecorderHandle | null = null;
  let activeShare: ShareIntakeHandle | null = null;
  let activeSearchDlg: ImpDialog | null = null;
  let activeStagedDlg: ImpDialog | null = null;
  let opening = false;
  let openGen = 0;
  let disposed = false;
  let stagedCount = 0;
  let stagedHasEphemeral = false;
  let stagedBar: HTMLElement | null = null;
  let stagedBarLabel: HTMLElement | null = null;
  let stagedBarMeta: HTMLElement | null = null;
  let stagedBarBtn: ImpButton | null = null;
  let topbarObserver: MutationObserver | null = null;
  let observedTopbar: Element | null = null;
  const shareQueue: Array<{ readonly share: NativeShareAction; readonly source: NativeActionSource }> = [];

  const hostEl = (): HTMLElement => doc.body ?? opts.root;

  const isZoneBBusy = (): boolean => {
    const st = opts.controller.state;
    return st.openingPairingId !== null || st.openedPairingId !== null;
  };

  const renderStagedBar = (): void => {
    if (disposed || stagedCount <= 0) {
      stagedBar?.remove();
      return;
    }
    ensureStagedStyles(doc);
    defineButton();
    defineIcon();
    if (!stagedBar) {
      const bar = doc.createElement('div');
      bar.className = 'imp-za-staged-bar';
      bar.dataset['testid'] = 'zone-a-staged-bar';
      bar.setAttribute('role', 'region');
      bar.setAttribute('aria-label', 'Saved local captures');
      const info = doc.createElement('div');
      info.className = 'imp-za-staged-bar-info';
      const ic = doc.createElement('imp-icon') as ImpIcon;
      ic.setAttribute('name', 'inbox');
      ic.setAttribute('size', 'sm');
      ic.setAttribute('aria-hidden', 'true');
      const lbl = doc.createElement('span');
      lbl.className = 'imp-za-staged-bar-label';
      const meta = doc.createElement('span');
      meta.className = 'imp-za-staged-bar-meta';
      info.append(ic, lbl, meta);
      const btn = mkBtn(doc, 'View', 'ghost', 'zone-a-staged-trigger', () => {
        void openStagedCaptures();
      });
      btn.setAttribute('size', 'sm');
      bar.append(info, btn);
      stagedBar = bar;
      stagedBarLabel = lbl;
      stagedBarMeta = meta;
      stagedBarBtn = btn;
    }
    const labelText = `Saved captures (${stagedCount})`;
    if (stagedBarLabel) stagedBarLabel.textContent = labelText;
    if (stagedBarMeta) {
      stagedBarMeta.textContent = stagedHasEphemeral ? '· Session only' : '· Local only';
    }
    if (stagedBarBtn) stagedBarBtn.setAttribute('aria-label', `View ${labelText}`);

    const topbarSlot = opts.root.querySelector?.('.imp-za-topbar-slot') ?? null;
    if (topbarSlot) {
      if (observedTopbar !== topbarSlot) {
        topbarObserver?.disconnect();
        observedTopbar = topbarSlot;
        const MoCtor = doc.defaultView?.MutationObserver ?? globalThis.MutationObserver;
        if (typeof MoCtor === 'function') {
          topbarObserver = new MoCtor(() => {
            if (!disposed && stagedCount > 0 && stagedBar && stagedBar.parentNode !== topbarSlot) {
              topbarSlot.appendChild(stagedBar);
            }
          });
          topbarObserver.observe(topbarSlot, { childList: true });
        }
      }
      if (stagedBar.parentNode !== topbarSlot || topbarSlot.lastChild !== stagedBar) {
        topbarSlot.appendChild(stagedBar);
      }
    } else if (stagedBar.parentNode !== opts.root) {
      opts.root.prepend(stagedBar);
    }
  };

  const syncStagedCount = async (): Promise<void> => {
    if (disposed) return;
    const items = await store.list();
    if (disposed) return;
    stagedCount = items.length;
    stagedHasEphemeral = items.some((i) => i.ephemeral === true);
    opts.root.dataset['stagedCaptures'] = String(stagedCount);
    renderStagedBar();
  };

  const emitSavedToast = (rec: StagedZoneACapture, durableTitle: string, detail?: string): void => {
    if (rec.ephemeral) {
      toasts.emit({
        title: 'Saved for this session only',
        description: 'Device storage was unavailable. Export or copy before closing the app.',
        tone: 'warn',
        action: { label: 'View', onAction: () => void openStagedCaptures() },
      });
      return;
    }
    const suffix = 'Saved locally to export or copy (not uploaded automatically).';
    toasts.emit({
      title: durableTitle,
      description: detail ? `${detail} ${suffix}` : suffix,
      tone: 'ok',
      action: { label: 'View', onAction: () => void openStagedCaptures() },
    });
  };

  const clearQueuedShares = (): void => {
    const dropped = shareQueue.splice(0, shareQueue.length);
    for (const entry of dropped) {
      if (entry.source === 'native') void clearNativeShare(router.bridge, entry.share.id);
    }
  };

  const pumpQueue = (): void => {
    if (disposed || activeKind !== null || opening || isZoneBBusy()) return;
    const next = shareQueue.shift();
    if (next) void openShare(next.share, next.source);
  };

  const closeSearch = (): void => {
    const dlg = activeSearchDlg;
    activeSearchDlg = null;
    if (activeKind === 'search') activeKind = null;
    if (dlg) {
      if (dlg.open) dlg.open = false;
      dlg.remove();
    }
  };

  const openRecorder = async (): Promise<void> => {
    if (disposed || activeKind === 'record' || opening) return;
    // Set `opening` before closing active dialogs so synchronous `onClose`
    // cannot re-entrantly pump a queued share and mount an overlapping modal.
    opening = true;
    const myGen = ++openGen;
    try {
      activeShare?.close();
      closeSearch();
      activeKind = 'record';
      const { openVoiceRecorderDialog } = await import('@imp/components/voice_recorder');
      if (disposed || myGen !== openGen) {
        if (myGen === openGen) activeKind = null;
        return;
      }
      activeRecorder = openVoiceRecorderDialog({
        host: hostEl(),
        bridge: router.bridge,
        destinations: ZONE_A_RECORD_DEST,
        defaultDestination: 'local',
        maxBytes: NATIVE_INTAKE_LIMITS.maxShareItemBytes,
        notice: ZONE_A_NOTICE,
        noticeTone: 'info',
        ...(opts.recorderEnv ? { env: opts.recorderEnv } : {}),
        signal: ac.signal,
        onSubmit: async (sub) => {
          const rec = await store.save({
            kind: 'recording',
            title: sub.file.name,
            durationMs: sub.durationMs,
            files: [{ name: sub.file.name, mime: sub.mime, size: sub.size, blob: sub.blob }],
          });
          await syncStagedCount();
          emitSavedToast(
            rec,
            'Recording saved on this device',
            `${rec.title ?? 'Audio clip'} (${formatBytes(rec.totalBytes, { base: 'iec' })}).`,
          );
          return { ok: true };
        },
        onSwitchToCapture: () => {
          void openCapture();
        },
        onClose: (outcome) => {
          activeRecorder = null;
          if (activeKind === 'record') activeKind = null;
          router.releaseShortcut('record');
          if (outcome !== 'switched') pumpQueue();
        },
      });
    } catch (err) {
      if (myGen === openGen) {
        activeKind = null;
        router.releaseShortcut('record');
        toasts.emit({
          title: 'Could not open recorder',
          description: err instanceof Error ? err.message : 'Failed to load audio recorder.',
          tone: 'danger',
        });
      }
    } finally {
      if (myGen === openGen) {
        opening = false;
        if (activeKind === null) pumpQueue();
      }
    }
  };

  const openCapture = async (): Promise<void> => {
    if (disposed || activeKind === 'capture' || opening) return;
    opening = true;
    const myGen = ++openGen;
    try {
      activeRecorder?.close();
      activeShare?.close();
      closeSearch();
      activeKind = 'capture';
      const { openShareIntakeDialog } = await import('@imp/components/share_intake');
      if (disposed || myGen !== openGen) {
        if (myGen === openGen) activeKind = null;
        return;
      }
      activeShare = openShareIntakeDialog({
        host: hostEl(),
        mode: 'capture',
        source: 'web',
        destinations: ZONE_A_SHARE_DEST,
        defaultDestination: 'local',
        notice: ZONE_A_NOTICE,
        noticeTone: 'info',
        signal: ac.signal,
        onSubmit: async (sub) => {
          const rec = await store.save({
            kind: 'capture',
            ...(sub.note ? { note: sub.note } : {}),
            files: [],
          });
          await syncStagedCount();
          emitSavedToast(rec, 'Note saved on this device');
          return { ok: true };
        },
        onClose: () => {
          activeShare = null;
          if (activeKind === 'capture') activeKind = null;
          router.releaseShortcut('capture');
          pumpQueue();
        },
      });
    } catch (err) {
      if (myGen === openGen) {
        activeKind = null;
        router.releaseShortcut('capture');
        toasts.emit({
          title: 'Could not open quick capture',
          description: err instanceof Error ? err.message : 'Failed to load composer.',
          tone: 'danger',
        });
      }
    } finally {
      if (myGen === openGen) {
        opening = false;
        if (activeKind === null) pumpQueue();
      }
    }
  };

  const openShare = async (share: NativeShareAction, source: NativeActionSource = 'native'): Promise<void> => {
    if (disposed) return;
    if (activeKind !== null || opening) {
      if (shareQueue.length < NATIVE_INTAKE_LIMITS.maxPendingActions) {
        shareQueue.push({ share, source });
      } else if (source === 'native') {
        void clearNativeShare(router.bridge, share.id);
      }
      return;
    }
    opening = true;
    const myGen = ++openGen;
    activeKind = 'share';
    try {
      const { openShareIntakeDialog } = await import('@imp/components/share_intake');
      if (disposed || myGen !== openGen) {
        if (source === 'native') void clearNativeShare(router.bridge, share.id);
        if (myGen === openGen) activeKind = null;
        return;
      }
      activeShare = openShareIntakeDialog({
        host: hostEl(),
        mode: 'share',
        share,
        source,
        bridge: router.bridge,
        destinations: ZONE_A_SHARE_DEST,
        defaultDestination: 'local',
        maxAttachBytes: NATIVE_INTAKE_LIMITS.maxShareItemBytes,
        ...(opts.chunkBytes !== undefined ? { chunkBytes: opts.chunkBytes } : {}),
        notice: ZONE_A_NOTICE,
        noticeTone: 'info',
        signal: ac.signal,
        onSubmit: async (sub) => {
          const rec = await store.save({
            kind: 'share',
            ...(sub.title ? { title: sub.title } : {}),
            ...(sub.url ? { url: sub.url } : {}),
            ...(sub.text ? { text: sub.text } : {}),
            ...(sub.note ? { note: sub.note } : {}),
            files: sub.files.map((f) => ({
              name: f.name,
              mime: f.type || NATIVE_INTAKE_LIMITS.defaultMime,
              size: f.size,
              blob: f,
            })),
          });
          await syncStagedCount();
          emitSavedToast(rec, 'Shared item saved on this device');
          return { ok: true };
        },
        onClose: () => {
          activeShare = null;
          if (activeKind === 'share') activeKind = null;
          pumpQueue();
        },
      });
    } catch (err) {
      if (source === 'native') void clearNativeShare(router.bridge, share.id);
      if (myGen === openGen) {
        activeKind = null;
        toasts.emit({
          title: 'Could not open shared item',
          description: err instanceof Error ? err.message : 'Failed to load share composer.',
          tone: 'danger',
        });
      }
    } finally {
      if (myGen === openGen) {
        opening = false;
        if (activeKind === null) pumpQueue();
      }
    }
  };

  const openSearch = (): void => {
    if (disposed || activeKind === 'search') return;
    openGen += 1;
    opening = true;
    try {
      activeRecorder?.close();
      activeShare?.close();
      activeKind = 'search';
      defineButton();
      const st = opts.controller.state;
      const target =
        st.registry.instances.find((i) => i.pairing_id === st.registry.active_pairing_id)
        ?? st.registry.instances[0]
        ?? null;
      if (target) opts.controller.showSwitcher();

      const dlg = doc.createElement('imp-dialog') as ImpDialog;
      dlg.dataset['testid'] = 'zone-a-search-dialog';
      dlg.setAttribute('size', 'sm');
      dlg.setAttribute('title', 'Connect to search');
      dlg.setAttribute(
        'description',
        target
          ? `Open ${effectiveDisplayName(target)} to search messages, tasks, and commands.`
          : 'Pair or connect an Impromptu server first to search messages, tasks, and commands.',
      );
      const actions = doc.createElement('div');
      actions.className = 'imp-za-dialog-actions';
      actions.dataset['slot'] = 'actions';
      const done = (): void => {
        closeSearch();
        router.releaseShortcut('search');
        pumpQueue();
      };
      actions.appendChild(mkBtn(doc, 'Close', 'ghost', 'zone-a-search-close', done));
      if (target) {
        actions.appendChild(
          mkBtn(doc, `Open ${effectiveDisplayName(target)}`, 'primary', 'zone-a-search-open', () => {
            void opts.controller.openInstance(target.pairing_id);
            done();
          }),
        );
      }
      dlg.appendChild(actions);
      dlg.addEventListener('imp-close', (ev) => {
        if (ev.target === dlg) done();
      });
      activeSearchDlg = dlg;
      hostEl().appendChild(dlg);
      dlg.open = true;
    } finally {
      opening = false;
    }
  };

  const handleAction = (action: NativeAction, source: NativeActionSource): void => {
    if (action.type === 'share') {
      void openShare(action, source);
      return;
    }
    if (action.action === 'record') void openRecorder();
    else if (action.action === 'capture') void openCapture();
    else if (action.action === 'search') openSearch();
  };

  const resolvedBridge =
    opts.intakeBridge !== undefined
      ? opts.intakeBridge
      : opts.bridge?.nativeIntake !== undefined
        ? opts.bridge.nativeIntake
        : undefined;

  const router = createNativeActionRouter({
    ...(opts.window !== undefined ? { window: opts.window } : {}),
    ...(resolvedBridge !== undefined ? { bridge: resolvedBridge } : {}),
    ...(opts.initialSearch !== undefined ? { initialSearch: opts.initialSearch } : {}),
    consumeUrl: true,
    shouldDefer: () => isZoneBBusy(),
    onAction: handleAction,
    signal: ac.signal,
  });

  // Keep the staged-captures banner mounted across Zone A re-renders, and if a
  // Zone B open attempt falls back to Zone A, drain any actions still buffered locally.
  let wasBusy = isZoneBBusy();
  const unsub = opts.controller.subscribe(() => {
    if (!disposed && stagedCount > 0) renderStagedBar();
    const busy = isZoneBBusy();
    if (wasBusy && !busy && !disposed) {
      pumpQueue();
      void router.drain();
    }
    wasBusy = busy;
  });

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    openGen += 1;
    clearQueuedShares();
    topbarObserver?.disconnect();
    topbarObserver = null;
    observedTopbar = null;
    stagedBar?.remove();
    unsub();
    activeRecorder?.close();
    activeShare?.close();
    closeSearch();
    router.dispose();
    ac.abort();
    opts.signal?.removeEventListener('abort', dispose);
  };

  if (opts.signal?.aborted) {
    dispose();
  } else {
    opts.signal?.addEventListener('abort', dispose, { once: true });
    void syncStagedCount();
    void router.start();
  }

  const openStagedCaptures = async (): Promise<void> => {
    if (disposed || activeStagedDlg) return;
    ensureStagedStyles(doc);
    defineButton();
    const items = await store.list();
    if (disposed || activeStagedDlg) return;
    const urls: string[] = [];
    const dlg = doc.createElement('imp-dialog') as ImpDialog;
    activeStagedDlg = dlg;
    dlg.dataset['testid'] = 'zone-a-staged-dialog';
    dlg.setAttribute('size', 'sm');
    dlg.setAttribute('title', `Saved captures (${items.length})`);
    const hasEphemeral = items.some((i) => i.ephemeral === true);
    dlg.setAttribute(
      'description',
      items.length === 0
        ? 'No locally staged captures.'
        : hasEphemeral
          ? 'Saved locally to export or copy (not uploaded automatically). Session-only items are cleared when the app closes.'
          : 'Saved locally on this device to export or copy (not uploaded automatically).',
    );
    const listEl = doc.createElement('div');
    listEl.className = 'imp-za-staged-list';
    const closeDlg = (): void => {
      ac.signal.removeEventListener('abort', closeDlg);
      if (activeStagedDlg === dlg) activeStagedDlg = null;
      for (const u of urls) {
        try { URL.revokeObjectURL(u); } catch { /* ignore */ }
      }
      urls.length = 0;
      if (dlg.open) dlg.open = false;
      dlg.remove();
    };
    for (const item of items) {
      const row = doc.createElement('div');
      row.className = 'imp-za-staged-row';
      row.dataset['captureId'] = item.id;
      const lbl = doc.createElement('span');
      lbl.className = 'imp-za-staged-row-label';
      const baseLabel = item.title || item.note || item.url || item.text || item.kind;
      lbl.textContent = item.ephemeral ? `${baseLabel} (session only)` : baseLabel;
      lbl.title = lbl.textContent;
      const btns = doc.createElement('div');
      btns.className = 'imp-za-staged-row-actions';
      item.files.forEach((file, idx) => {
        const expLabel = item.files.length === 1 ? 'Export' : `Export ${idx + 1}`;
        const expTestId = idx === 0 ? `za-staged-export-${item.id}` : `za-staged-export-${item.id}-${idx}`;
        const exp = mkBtn(doc, expLabel, 'ghost', expTestId, () => {
          const url = URL.createObjectURL(file.blob);
          urls.push(url);
          const a = doc.createElement('a');
          a.href = url;
          a.download = file.name;
          a.hidden = true;
          hostEl().appendChild(a);
          try {
            a.click();
          } finally {
            a.remove();
          }
        });
        exp.setAttribute('size', 'sm');
        exp.title = `Export ${file.name}`;
        exp.setAttribute('aria-label', `Export ${file.name}`);
        btns.appendChild(exp);
      });
      const text = [
        item.kind === 'recording' ? undefined : item.title,
        item.url,
        item.text,
        item.note,
      ].filter(Boolean).join('\n');
      if (text) {
        const copyBtn = mkBtn(doc, 'Copy', 'ghost', `za-staged-copy-${item.id}`, () => {
          void copyText(text);
        });
        copyBtn.setAttribute('size', 'sm');
        btns.appendChild(copyBtn);
      }
      const remBtn = mkBtn(doc, 'Remove', 'ghost', `za-staged-remove-${item.id}`, () => {
        void store.remove(item.id).then(async () => {
          row.remove();
          await syncStagedCount();
          dlg.title = `Saved captures (${listEl.childElementCount})`;
          if (listEl.childElementCount === 0) {
            dlg.setAttribute('description', 'No locally staged captures.');
          }
        });
      });
      remBtn.setAttribute('size', 'sm');
      btns.appendChild(remBtn);
      row.append(lbl, btns);
      listEl.appendChild(row);
    }
    const actions = doc.createElement('div');
    actions.className = 'imp-za-dialog-actions';
    actions.dataset['slot'] = 'actions';
    actions.appendChild(mkBtn(doc, 'Close', 'ghost', 'zone-a-staged-close', closeDlg));
    dlg.append(listEl, actions);
    dlg.addEventListener('imp-close', (ev) => {
      if (ev.target === dlg) closeDlg();
    });
    ac.signal.addEventListener('abort', closeDlg, { once: true });
    hostEl().appendChild(dlg);
    dlg.open = true;
  };

  return Object.freeze({
    router,
    store,
    openRecorder,
    openCapture,
    openShare,
    openSearch,
    openStagedCaptures,
    dispose,
  });
}
