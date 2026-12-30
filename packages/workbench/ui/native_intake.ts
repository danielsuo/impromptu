// Lazy Workbench adapter for the shared iOS/Android/PWA `ImpNativeIntake` contract.
// Kept strictly outside `boot.js`/`index.js` static closures and disjoint from `shell.ts`.
// Routes attachments, recordings, shares, and quick captures via Direct-Store (`/api/v1/*`),
// or stages them into the Omnibox draft when offline or when Direct-Store is unavailable
// (uploading blobs via HTTP when online).
// Note: `Permissions-Policy: microphone=(self)` on StaticUiHost intentionally remains gated
// by `speech2text`'s `[ui.capabilities]` (enabled by default; disabling `speech2text`
// enforces `microphone=()` per `clients/web/tests/speech2text_api_test.rs`), and the recorder shows
// its policy-disabled recovery state when microphone access is disallowed.

import {
  type ImpNativeIntakeBridge,
  NATIVE_INTAKE_LIMITS,
  type NativeAction,
  type NativeActionRouter,
  type NativeActionSource,
  type NativeIntakeWindowLike,
  type NativeShareAction,
  SAFE_PREVIEW_IMAGE_MIMES,
  clearNativeShare,
  createNativeActionRouter,
} from '@imp/components/native_intake';
import type { ShareIntakeHandle, ShareIntakeSubmission } from '@imp/components/share_intake';
import { createWorkingToasts } from '@imp/components/toast';
import type {
  IntakeDestination,
  IntakeSubmitResult,
  VoiceRecorderEnv,
  VoiceRecorderHandle,
  VoiceRecordingSubmission,
} from '@imp/components/voice_recorder';
import type { CommandSpec } from '@imp/core/dispatch';
import { getDefaultImpClient } from '@imp/core/host/client';

import type { DirectStoreBinding } from './direct_store';
import type { OmniboxAttachment, SlashAliasSpec } from './omnibox';
import { MAX_ATTACHMENT_BYTES, PRIMARY_SPACE_ID, loadOmniboxModule } from './omnibox_bar';
import type { WorkbenchHandle } from './shell';

export const RECORD_COMMAND_ID = 'workbench.record.start' as const;
export const CAPTURE_COMMAND_ID = 'workbench.capture.open' as const;

const SHARE_DESTINATIONS: readonly IntakeDestination[] = Object.freeze([
  { id: 'chat', label: 'Chat', submitLabel: 'Send to Chat', icon: 'message-circle' },
  { id: 'task', label: 'Task', submitLabel: 'Create Task', icon: 'check-square' },
  { id: 'omnibox', label: 'Omnibox', submitLabel: 'Open in Omnibox', icon: 'edit' },
]);

const RECORD_DESTINATIONS: readonly IntakeDestination[] = Object.freeze([
  { id: 'chat', label: 'Chat', submitLabel: 'Stop & Send', icon: 'message-circle' },
  { id: 'task', label: 'New task', submitLabel: 'Stop & Save', icon: 'check-square' },
]);

export interface WorkbenchNativeIntakeOptions {
  readonly initialSearch?: string;
  readonly window?: NativeIntakeWindowLike | null;
  readonly bridge?: ImpNativeIntakeBridge | null;
  readonly recorderEnv?: VoiceRecorderEnv;
  readonly chunkBytes?: number;
  readonly signal?: AbortSignal;
}

export interface WorkbenchNativeIntakeHandle {
  readonly router: NativeActionRouter;
  openRecorder(): Promise<void>;
  openCapture(): Promise<void>;
  openShare(share: NativeShareAction, source?: NativeActionSource): Promise<void>;
  openSearch(): void;
  dispose(): void;
}

type QueuedShare = { readonly share: NativeShareAction; readonly source: NativeActionSource };

let opSeq = 0;

function mintOpId(prefix: string): string {
  opSeq += 1;
  const rand =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '').slice(0, 16)
      : `${Date.now().toString(36)}-${opSeq.toString(36)}`;
  return `${prefix}-${rand}`;
}

function parseRetryAfterMs(raw: string | null): number | undefined {
  if (!raw) return undefined;
  const n = Number(raw.trim());
  return Number.isFinite(n) && n >= 0 ? Math.trunc(n * 1000) : undefined;
}

function isNetworkFailure(err: unknown): boolean {
  if (err instanceof TypeError) return true;
  if (err instanceof DOMException && err.name === 'NetworkError') return true;
  return Boolean(err && typeof err === 'object' && (err as { code?: unknown }).code === 'network_error');
}

function formatClockShort(ms: number): string {
  const sec = Math.max(0, Math.floor(ms / 1000));
  const m = Math.floor(sec / 60);
  const s = sec % 60;
  return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
}

/** Composes clean Markdown body text from a share or quick-capture submission. */
export function composeIntakeBody(input: {
  readonly note?: string;
  readonly title?: string;
  readonly url?: string;
  readonly text?: string;
}): string {
  const parts: string[] = [];
  const note = input.note?.trim() ?? '';
  const title = input.title?.trim() ?? '';
  const url = input.url?.trim() ?? '';
  const text = input.text?.trim() ?? '';
  if (note) parts.push(note);
  if (title && url) {
    const dest = /[()\s<>]/.test(url) ? `<${url.replace(/[<>]/g, encodeURIComponent)}>` : url;
    parts.push(`[${title.replace(/[\[\]]/g, '') || url}](${dest})`);
  }
  else if (title) parts.push(title);
  else if (url) parts.push(url);
  if (text && text !== url && text !== title) parts.push(text);
  return parts.join('\n\n');
}

/** Derives a concise task title (<= 120 chars) and description from intake fields. */
export function deriveTaskFields(input: {
  readonly note?: string;
  readonly title?: string;
  readonly url?: string;
  readonly text?: string;
  readonly fallbackTitle?: string;
}): { readonly title: string; readonly description: string } {
  const explicitTitle = input.title?.trim() ?? '';
  const note = input.note?.trim() ?? '';
  const text = input.text?.trim() ?? '';
  const url = input.url?.trim() ?? '';
  const firstLine = (s: string): string => (s.split(/\r?\n/, 1)[0] ?? '').trim();

  let rawTitle = explicitTitle || firstLine(note) || firstLine(text) || url || input.fallbackTitle || 'Quick capture';
  if (rawTitle.length > 120) rawTitle = `${rawTitle.slice(0, 117).trimEnd()}…`;

  const descParts: string[] = [];
  if (note && note !== rawTitle) descParts.push(note);
  if (explicitTitle && explicitTitle !== rawTitle) descParts.push(explicitTitle);
  if (url && url !== rawTitle) descParts.push(url);
  if (text && text !== rawTitle && text !== url) descParts.push(text);
  return { title: rawTitle, description: descParts.join('\n\n') };
}

function formatDirectAttachmentLines(renderBase: string, atts: readonly OmniboxAttachment[]): string[] {
  return atts.map((a) => {
    const url = `${renderBase}/api/v1/blobs/${encodeURIComponent(a.blobId)}`;
    const mime = (a.mime.split(';', 1)[0] ?? '').trim().toLowerCase();
    const safeName = a.name.replace(/[\[\]]/g, '_') || 'attachment';
    return SAFE_PREVIEW_IMAGE_MIMES.has(mime) ? `[![${safeName}](${url})](${url})` : `[${safeName}](${url})`;
  });
}

function readStaticShellMeta(doc: Document): boolean {
  const m = doc.querySelector('meta[name="imp-static-shell"]');
  return m?.getAttribute('content') === '1';
}

/**
 * Attaches the shared native-action router, `/record` + `/capture` commands,
 * Live Audio Recording sheet, and Share Intake composer to a mounted Workbench.
 */
export function attachWorkbenchNativeIntake(
  wb: WorkbenchHandle,
  initialSearchOrOpts?: string | WorkbenchNativeIntakeOptions,
): WorkbenchNativeIntakeHandle {
  const opts: WorkbenchNativeIntakeOptions =
    typeof initialSearchOrOpts === 'string'
      ? { initialSearch: initialSearchOrOpts }
      : (initialSearchOrOpts ?? {});
  const doc = wb.document;
  const ac = new AbortController();
  const toasts = createWorkingToasts(doc, ac.signal);

  let activeKind: 'record' | 'capture' | 'share' | null = null;
  let activeRecorder: VoiceRecorderHandle | null = null;
  let activeShare: ShareIntakeHandle | null = null;
  let opening = false;
  let openGen = 0;
  let pendingOmniboxFocus = false;
  const shareQueue: QueuedShare[] = [];
  let disposed = false;

  const mintDialogOpIds = () =>
    Object.freeze({
      taskOpId: mintOpId('intake-task'),
      taskId: mintOpId('task'),
      msgOpId: mintOpId('intake-msg'),
    });

  const hostEl = (): HTMLElement => doc.body ?? wb.shell;

  const resolveDirectStore = async (): Promise<{
    readonly mod: typeof import('./direct_store');
    readonly binding: DirectStoreBinding;
  } | null> => {
    const mod = await import('./direct_store');
    const existing =
      mod.getDirectStoreBinding(wb.client)
      ?? mod.getDirectStoreBinding(getDefaultImpClient());
    if (existing) return { mod, binding: existing };
    const shouldProbe = readStaticShellMeta(doc) || mod.getGlobalDirectStoreConfig() !== null;
    if (!shouldProbe) return null;
    const binding = await mod
      .resolveDirectStoreBinding(wb.client, { probe: true, basePath: wb.client.baseUrl }, ac.signal)
      .catch(() => null);
    return binding ? { mod, binding } : null;
  };

  const prepareFiles = async (
    files: readonly File[],
    draftKey: string,
    storeId: string,
    ds: { readonly mod: typeof import('./direct_store'); readonly binding: DirectStoreBinding } | null,
  ): Promise<{ readonly attachments: OmniboxAttachment[]; readonly stagedOffline: boolean }> => {
    if (files.length === 0) return { attachments: [], stagedOffline: false };
    const cache = wb.getSpaceCache(storeId) ?? wb.offlineCache;
    const attachments: OmniboxAttachment[] = [];
    let stagedOffline = false;

    const stageOne = async (file: File): Promise<OmniboxAttachment> => {
      if (!cache) throw new Error('Offline storage is unavailable for this attachment.');
      const omni = await loadOmniboxModule();
      stagedOffline = true;
      return omni.stageDraftAttachment({
        state: wb.state,
        cache,
        file,
        draftKey,
        maxBytes: MAX_ATTACHMENT_BYTES,
      });
    };

    for (const file of files) {
      if (file.size > MAX_ATTACHMENT_BYTES) {
        throw new Error(`${file.name || 'File'} exceeds the 8 MiB attachment limit.`);
      }
      if (wb.isOffline()) {
        attachments.push(await stageOne(file));
        continue;
      }
      try {
        if (ds) {
          const uploaded = await ds.mod.uploadBlobDirect(wb.client, ds.binding, file, {
            contentType: file.type || NATIVE_INTAKE_LIMITS.defaultMime,
            ...(storeId && storeId !== PRIMARY_SPACE_ID ? { storeId } : {}),
            signal: ac.signal,
          });
          attachments.push({
            blobId: uploaded.sha256,
            name: file.name || uploaded.sha256.slice(0, 12),
            mime: uploaded.mime_type || file.type || NATIVE_INTAKE_LIMITS.defaultMime,
            size: uploaded.size_bytes || file.size,
          });
        } else {
          const omni = await loadOmniboxModule();
          const uploaded = await omni.uploadBlobHttp(
            (p, init) => wb.client.fetch(p, init),
            file,
            parseRetryAfterMs,
            ac.signal,
          );
          attachments.push(uploaded);
        }
      } catch (err) {
        if (cache && isNetworkFailure(err)) {
          attachments.push(await stageOne(file));
        } else {
          throw err;
        }
      }
    }
    return { attachments, stagedOffline };
  };

  const routeToOmnibox = (body: string, attachments: readonly OmniboxAttachment[]): void => {
    const target = wb.omnibox.target.peek();
    wb.omnibox.restoreDraft(target, body, attachments);
    // Defer focus until after <imp-dialog> closes and removes itself so focus restoration
    // does not steal focus back from the Omnibox.
    pendingOmniboxFocus = true;
  };

  const flushOmniboxFocus = (outcome: 'sent' | 'cancelled' | 'switched'): void => {
    const shouldFocus = pendingOmniboxFocus;
    pendingOmniboxFocus = false;
    if (shouldFocus && outcome === 'sent' && !disposed) {
      wb.omnibox.focus(false);
    }
  };

  const submitPayload = async (args: {
    readonly destination: string;
    readonly body: string;
    readonly taskTitle: string;
    readonly taskDescription: string;
    readonly files: readonly File[];
    readonly workingLabel: string;
    readonly opIds: { readonly taskOpId: string; readonly taskId: string; readonly msgOpId: string };
  }): Promise<IntakeSubmitResult> => {
    const space = wb.targetSpace.peek();
    const storeId = space?.id || wb.activeSpaceId.peek() || PRIMARY_SPACE_ID;
    const storeUid = space?.storeUid;
    const draftKey = wb.omnibox.getActiveDraftKey() || 'omni';
    const toastEl = toasts.open(args.workingLabel);

    try {
      const ds = wb.isOffline() ? null : await resolveDirectStore();
      const { attachments, stagedOffline } = await prepareFiles(args.files, draftKey, storeId, ds);

      if (args.destination === 'omnibox') {
        routeToOmnibox(args.body, attachments);
        toasts.settle(toastEl, { title: 'Opened in Omnibox', tone: 'ok' });
        return { ok: true };
      }

      if (wb.isOffline() || stagedOffline || !ds) {
        const draftBody =
          args.destination === 'task'
            ? [`[Task] ${args.taskTitle}`, args.taskDescription].filter(Boolean).join('\n\n')
            : args.body;
        routeToOmnibox(draftBody, attachments);
        toasts.settle(toastEl, {
          title: wb.isOffline() || stagedOffline ? 'Saved to Omnibox draft' : 'Ready in Omnibox',
          description:
            wb.isOffline() || stagedOffline
              ? 'Offline — send once reconnected.'
              : 'Review and press Send to submit.',
          tone: 'info',
        });
        return { ok: true };
      }

      if (args.destination === 'task') {
        const clientOpId = args.opIds.taskOpId;
        const taskId = args.opIds.taskId;
        const nowMs = Date.now();
        const { renderBase } = ds.mod.resolveStoreEntry(ds.binding, storeId);
        const attLines = formatDirectAttachmentLines(renderBase, attachments);
        const description = [args.taskDescription, ...attLines].filter(Boolean).join('\n\n');
        const res = await ds.mod.directStoreCommit(wb.client, ds.binding, {
          clientOpId,
          ...(storeId && storeId !== PRIMARY_SPACE_ID ? { storeId } : {}),
          ...(storeUid ? { storeUid } : {}),
          ops: [
            {
              PutNode: {
                id: taskId,
                tags: ['task', 'status:todo', 'priority:2'],
                body: {
                  id: taskId,
                  title: args.taskTitle,
                  status: 'todo',
                  priority: 2,
                  created_ms: nowMs,
                  stage_entered_ms: nowMs,
                  ...(description ? { description } : {}),
                },
              },
            },
          ],
          signal: ac.signal,
        });
        if (!res.ok) {
          const errMsg = res.message ?? 'Task commit failed.';
          toasts.settle(toastEl, { title: 'Could not create task', description: errMsg, tone: 'danger' });
          return { ok: false, error: errMsg };
        }
        toasts.settle(toastEl, { title: 'Task created', description: args.taskTitle, tone: 'ok' });
        void wb.refreshTables(['tasks']).catch(() => {});
        return { ok: true };
      }

      // Default: send to Chat via Direct-Store.
      const target = wb.omnibox.target.peek();
      const params = wb.params.peek() as unknown as Record<string, unknown>;
      const channel = typeof params['channel'] === 'string' && params['channel'].trim()
        ? params['channel'].trim()
        : undefined;
      const res = await ds.mod.commitReplyDirect(
        wb.client,
        ds.binding,
        {
          clientOpId: args.opIds.msgOpId,
          target,
          body: args.body,
          mentions: [],
          attachments,
          ...(channel ? { channel } : {}),
          sourceView: wb.view.peek(),
          ...(storeId && storeId !== PRIMARY_SPACE_ID ? { storeId } : {}),
          ...(storeUid ? { storeUid } : {}),
        },
        ac.signal,
      );
      if (!res.ok) {
        toasts.settle(toastEl, { title: 'Could not send to Chat', description: res.message, tone: 'danger' });
        return { ok: false, error: res.message };
      }
      toasts.settle(toastEl, { title: 'Sent to Chat', tone: 'ok' });
      void wb.refreshTables(['messages']).catch(() => {});
      return { ok: true };
    } catch (err) {
      const msg = err instanceof Error && err.message ? err.message : 'Submission failed.';
      toasts.settle(toastEl, { title: 'Could not complete intake', description: msg, tone: 'danger' });
      return { ok: false, error: msg };
    }
  };

  const clearQueuedShares = (): void => {
    const dropped = shareQueue.splice(0, shareQueue.length);
    for (const entry of dropped) {
      if (entry.source === 'native') void clearNativeShare(router.bridge, entry.share.id);
    }
  };

  const pumpQueuedShare = (): void => {
    if (disposed || activeKind !== null || opening) return;
    const next = shareQueue.shift();
    if (next) void openShare(next.share, next.source);
  };

  const openRecorder = async (): Promise<void> => {
    if (disposed || activeKind === 'record' || opening) return;
    // Set `opening` before closing the active sheet so its synchronous `onClose`
    // cannot re-entrantly pump a queued share and mount an overlapping dialog.
    opening = true;
    const myGen = ++openGen;
    try {
      if (activeShare) activeShare.close();
      activeKind = 'record';
      const { openVoiceRecorderDialog } = await import('@imp/components/voice_recorder');
      if (disposed || myGen !== openGen) {
        if (myGen === openGen) activeKind = null;
        return;
      }
      const opIds = mintDialogOpIds();
      activeRecorder = openVoiceRecorderDialog({
        host: hostEl(),
        bridge: router.bridge,
        destinations: RECORD_DESTINATIONS,
        defaultDestination: 'chat',
        maxBytes: MAX_ATTACHMENT_BYTES,
        ...(wb.isOffline()
          ? { notice: 'Offline — your recording will be saved to your Omnibox draft.', noticeTone: 'warning' as const }
          : {}),
        ...(opts.recorderEnv ? { env: opts.recorderEnv } : {}),
        signal: ac.signal,
        onSubmit: (sub: VoiceRecordingSubmission) => {
          const label = `Voice recording (${formatClockShort(sub.durationMs)})`;
          return submitPayload({
            destination: sub.destination,
            body: label,
            taskTitle: label,
            taskDescription: `Recorded audio clip (${sub.file.name}).`,
            files: [sub.file],
            workingLabel: sub.destination === 'task' ? 'Saving recording as task…' : 'Sending recording…',
            opIds,
          });
        },
        onSwitchToCapture: () => {
          void openCapture();
        },
        onClose: (outcome) => {
          activeRecorder = null;
          if (activeKind === 'record') activeKind = null;
          router.releaseShortcut('record');
          flushOmniboxFocus(outcome);
          if (outcome !== 'switched') pumpQueuedShare();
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
        if (activeKind === null) pumpQueuedShare();
      }
    }
  };

  const openCapture = async (): Promise<void> => {
    if (disposed || activeKind === 'capture' || opening) return;
    opening = true;
    const myGen = ++openGen;
    try {
      if (activeRecorder) activeRecorder.close();
      if (activeShare) activeShare.close();
      activeKind = 'capture';
      const { openShareIntakeDialog } = await import('@imp/components/share_intake');
      if (disposed || myGen !== openGen) {
        if (myGen === openGen) activeKind = null;
        return;
      }
      const opIds = mintDialogOpIds();
      activeShare = openShareIntakeDialog({
        host: hostEl(),
        mode: 'capture',
        source: 'web',
        destinations: SHARE_DESTINATIONS,
        defaultDestination: 'task',
        maxAttachBytes: MAX_ATTACHMENT_BYTES,
        ...(wb.isOffline()
          ? { notice: 'Offline — captures are saved to your Omnibox draft.', noticeTone: 'warning' as const }
          : {}),
        signal: ac.signal,
        onSubmit: (sub: ShareIntakeSubmission) => {
          const body = composeIntakeBody(sub);
          const task = deriveTaskFields(sub);
          return submitPayload({
            destination: sub.destination,
            body,
            taskTitle: task.title,
            taskDescription: task.description,
            files: sub.files,
            workingLabel:
              sub.destination === 'task'
                ? 'Creating task…'
                : sub.destination === 'omnibox'
                  ? 'Opening in Omnibox…'
                  : 'Sending to Chat…',
            opIds,
          });
        },
        onClose: (outcome) => {
          activeShare = null;
          if (activeKind === 'capture') activeKind = null;
          router.releaseShortcut('capture');
          flushOmniboxFocus(outcome);
          pumpQueuedShare();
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
        if (activeKind === null) pumpQueuedShare();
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
      const opIds = mintDialogOpIds();
      activeShare = openShareIntakeDialog({
        host: hostEl(),
        mode: 'share',
        share,
        source,
        bridge: router.bridge,
        destinations: SHARE_DESTINATIONS,
        defaultDestination: 'chat',
        maxAttachBytes: MAX_ATTACHMENT_BYTES,
        ...(opts.chunkBytes !== undefined ? { chunkBytes: opts.chunkBytes } : {}),
        ...(wb.isOffline()
          ? { notice: 'Offline — shared items will be saved to your Omnibox draft.', noticeTone: 'warning' as const }
          : {}),
        signal: ac.signal,
        onSubmit: (sub: ShareIntakeSubmission) => {
          const body = composeIntakeBody(sub);
          const task = deriveTaskFields({
            ...sub,
            fallbackTitle: sub.files[0]?.name ? `Shared: ${sub.files[0].name}` : 'Shared item',
          });
          return submitPayload({
            destination: sub.destination,
            body,
            taskTitle: task.title,
            taskDescription: task.description,
            files: sub.files,
            workingLabel:
              sub.destination === 'task'
                ? 'Creating task…'
                : sub.destination === 'omnibox'
                  ? 'Opening in Omnibox…'
                  : 'Sending to Chat…',
            opIds,
          });
        },
        onClose: (outcome) => {
          activeShare = null;
          if (activeKind === 'share') activeKind = null;
          flushOmniboxFocus(outcome);
          pumpQueuedShare();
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
        if (activeKind === null) pumpQueuedShare();
      }
    }
  };

  const openSearch = (): void => {
    if (disposed) return;
    openGen += 1;
    opening = true;
    try {
      clearQueuedShares();
      if (activeRecorder) activeRecorder.close();
      if (activeShare) activeShare.close();
      activeKind = null;
    } finally {
      opening = false;
    }
    // openBrowse preserves any existing non-command draft in `_preCmd` while entering `?` search.
    wb.omnibox.element.openBrowse('?', '');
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

  const router = createNativeActionRouter({
    ...(opts.window !== undefined ? { window: opts.window } : {}),
    ...(opts.bridge !== undefined ? { bridge: opts.bridge } : {}),
    ...(opts.initialSearch !== undefined ? { initialSearch: opts.initialSearch } : {}),
    consumeUrl: true,
    onAction: handleAction,
    signal: ac.signal,
  });

  const commands: readonly CommandSpec[] = [
    {
      id: RECORD_COMMAND_ID,
      title: 'Start recording',
      description: 'Open the live audio recorder to capture and send a voice clip.',
      category: 'Capture',
      icon: 'mic',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      run: () => {
        if (activeKind === 'record' && activeRecorder) {
          activeRecorder.close();
          return { open: false };
        }
        void openRecorder();
        return { open: true };
      },
    },
    {
      id: CAPTURE_COMMAND_ID,
      title: 'Quick capture',
      description: 'Open the quick capture composer for a new task, message, or draft.',
      category: 'Capture',
      icon: 'check-square',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      run: () => {
        if (activeKind === 'capture' && activeShare) {
          activeShare.close();
          return { open: false };
        }
        void openCapture();
        return { open: true };
      },
    },
  ];

  const slashAliases: readonly SlashAliasSpec[] = [
    {
      slash: 'record',
      title: '/record',
      commandId: RECORD_COMMAND_ID,
      description: 'Start a live audio recording',
      icon: 'mic',
    },
    {
      slash: 'capture',
      title: '/capture',
      commandId: CAPTURE_COMMAND_ID,
      description: 'Open quick capture for a task or note',
      icon: 'check-square',
    },
  ];

  const unregister = wb.registerPlugin({
    plugin: 'workbench',
    commands,
    slashAliases,
  });

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    openGen += 1;
    pendingOmniboxFocus = false;
    clearQueuedShares();
    activeRecorder?.close();
    activeShare?.close();
    unregister();
    router.dispose();
    ac.abort();
    opts.signal?.removeEventListener('abort', dispose);
  };

  if (opts.signal?.aborted) {
    dispose();
  } else {
    opts.signal?.addEventListener('abort', dispose, { once: true });
    void router.start();
  }

  return Object.freeze({
    router,
    openRecorder,
    openCapture,
    openShare,
    openSearch,
    dispose,
  });
}
