import {
  type ImpStateCard,
  createBadge,
  createBanner,
  createButton,
  createCard,
  createField,
  createPopup,
  createSkeleton,
  createStateCard,
  createTabs,
  createToolbar,
} from '@imp/components';
import { TwoWay, confirmOneWay, propose } from '@imp/doors';
import {
  animateEnter,
  animateIconAction,
  isConstructionModeEnabled,
  setConstructionModeEnabled,
} from '@imp/motion';
import type { createGraphTabController } from './graph_tab';
import type {
  createInspectorTabController,
  InspectorTabController,
} from './inspector_tab';
import type { InspectStoreEvent, InspectTraceEntry, parseInspectorTarget as ParseInspectorTargetFn } from './inspector_types';
import type { createPluginsTabController } from './plugins_tab';
import { ensureSettingsStyles } from './styles';
import {
  cloneJson,
  fileNameFromPath,
  formatUptime,
  humanizeSettingsError,
  isPlainObject,
  mkSettingsBtn,
  reconcileKeyed,
  renderTomlFromObject,
  shortenHomePath,
} from './toml';
import {
  buildSectionTreeNode,
  collectAllPaths,
  ensureDraftPath,
  formatSectionSummary,
  getDraftValAtPath,
  reconcileFieldGrid,
  validateNewKeyName,
} from './tree';
import type {
  ConfigResponse,
  ConfigSectionSchema,
  DirtyGuardEntry,
  EditorMode,
  RawFormat,
  SectionTreeNode,
  SettingsBannerState,
  SettingsHostAdapter,
} from './types';

export type {
  ConfigFieldSchema,
  ConfigResponse,
  ConfigSectionSchema,
  ConfigSourceDesc,
  DirtyGuardEntry,
  EditorMode,
  PluginGraphAdapter,
  RawFormat,
  SectionTreeNode,
  SettingsBannerState,
  SettingsHostAdapter,
  SkillsPathsAdapter,
} from './types';

function isInspectorTarget(raw: string): boolean {
  const lower = String(raw || '').trim().toLowerCase();
  return (
    lower === 'inspector' ||
    lower === 'inspect' ||
    lower === 'scratch' ||
    lower === '*scratch*' ||
    lower.startsWith('inspector:')
  );
}

let cachedParseInspectorTarget: typeof ParseInspectorTargetFn | null = null;
function loadInspectorTargetParser(): Promise<typeof ParseInspectorTargetFn> {
  if (cachedParseInspectorTarget) return Promise.resolve(cachedParseInspectorTarget);
  const url = '/widgets/settings/inspector_types.js';
  return (import(url) as Promise<{ parseInspectorTarget: typeof ParseInspectorTargetFn }>).then((mod) => {
    cachedParseInspectorTarget = mod.parseInspectorTarget;
    return cachedParseInspectorTarget;
  });
}

export interface SettingsFeatureHandle {
  openSettingsLayout: (force?: boolean) => Promise<boolean>;
  openSettingsSection: (section: string) => Promise<boolean>;
  renderSettingsButton: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
  renderSettingsPane: (body: HTMLElement, pane?: TmuxPane) => void;
  hasAnyDirtySettings: () => boolean;
}

const META_CACHE_TTL_MS = 30_000;
const cachedRoots = new Map<string, HTMLElement>();
const cachedRefreshers = new Map<string, () => void>();
const cachedKeySetters = new Map<string, (nextKey: string) => void>();
const dirtyGuards = new Set<DirtyGuardEntry>();
const registeredHosts = new WeakSet<SettingsHostAdapter>();
let settingsPromptPopup: ImpPopupElement | null = null;
let settingsConfirmPopup: ImpPopupElement | null = null;
let settingsNavInFlight: Promise<boolean> | null = null;
let settingsNavStartedAt = 0;
let settingsConfirmOpen = false;
let lastNonSettingsWinId = '';
let queuedSettingsNav: { wantOpen: boolean; force: boolean; rollback?: () => void } | null = null;
let pendingFocusSection = '';
let beforeUnloadBound = false;
const prefetchedConfigByHost = new WeakMap<SettingsHostAdapter, { data: ConfigResponse; json: string }>();
const inflightConfigByHost = new WeakMap<SettingsHostAdapter, Promise<ApiResponse<ConfigResponse>>>();
const scheduledPrefetchByHost = new WeakSet<SettingsHostAdapter>();
const SETTINGS_CONFIG_CACHE_KEY = 'imp_settings_config_cache_v1';
const CONFIG_FETCH_TIMEOUT_MS = 8000;
const SKELETON_SETTLE_MAX_MS = 650;

function readCachedConfig(host: SettingsHostAdapter): { data: ConfigResponse; json: string } | null {
  const mem = prefetchedConfigByHost.get(host);
  if (mem) return mem;
  if (typeof window === 'undefined') return null;
  try {
    const raw = window.sessionStorage?.getItem(SETTINGS_CONFIG_CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as unknown;
    if (!isPlainObject(parsed) || parsed.ok !== true || !isPlainObject(parsed.config)) return null;
    const entry = { data: parsed as unknown as ConfigResponse, json: raw };
    prefetchedConfigByHost.set(host, entry);
    return entry;
  } catch {
    return null;
  }
}

function writeCachedConfig(host: SettingsHostAdapter, data: ConfigResponse, json: string): void {
  prefetchedConfigByHost.set(host, { data, json });
  if (typeof window === 'undefined') return;
  try {
    window.sessionStorage?.setItem(SETTINGS_CONFIG_CACHE_KEY, json);
  } catch {
    // Ignore sessionStorage quota/security errors.
  }
}

function ensureConfigPrefetch(host: SettingsHostAdapter): Promise<ApiResponse<ConfigResponse>> {
  const cached = readCachedConfig(host);
  if (cached) return Promise.resolve({ ok: true, status: 200, data: cached.data });
  const existing = inflightConfigByHost.get(host);
  if (existing) return existing;
  const p = host
    .api<ConfigResponse>('/api/config', { timeoutMs: CONFIG_FETCH_TIMEOUT_MS })
    .then((res) => {
      if (res.ok && res.data?.ok) {
        writeCachedConfig(host, res.data, JSON.stringify(res.data));
      }
      return res;
    })
    .catch((err) => ({
      ok: false,
      status: 0,
      data: { ok: false, error: err instanceof Error ? err.message : String(err) } as ConfigResponse,
    }))
    .finally(() => {
      if (inflightConfigByHost.get(host) === p) inflightConfigByHost.delete(host);
    });
  inflightConfigByHost.set(host, p);
  return p;
}

function scheduleIdleConfigPrefetch(host: SettingsHostAdapter): void {
  if (scheduledPrefetchByHost.has(host) || readCachedConfig(host) || typeof window === 'undefined') return;
  scheduledPrefetchByHost.add(host);
  window.setTimeout(() => {
    if (!readCachedConfig(host) && !inflightConfigByHost.has(host)) {
      void ensureConfigPrefetch(host);
    }
  }, 0);
}

export function hasAnyDirtySettings(): boolean {
  for (const g of dirtyGuards) if (g.isDirty()) return true;
  return false;
}

function discardAllDirtySettings(): void {
  for (const g of Array.from(dirtyGuards)) if (g.isDirty()) g.discardDraft();
}

function isSettingsWindowActive(host: SettingsHostAdapter, win: TmuxWindowRef | undefined): boolean {
  if (!win) return false;
  if (typeof win.name === 'string' && win.name.trim().toLowerCase() === 'settings') return true;
  if (!win.root) return false;
  return host.extractPanes(win.root).some((p) => p.kind === 'settings');
}

function openConfirmPopup(
  host: SettingsHostAdapter,
  opts: {
    title: string;
    message: string;
    confirmLabel: string;
    cancelLabel?: string;
    variant?: 'default' | 'danger';
    anchor?: HTMLElement | null;
    onConfirm: () => void | Promise<void>;
    onCancel?: () => void;
  },
): void {
  let confirmed = false;
  const body = host.el('div', { class: 'w-settings-dialog-body' });
  body.appendChild(host.el('div', { class: 'w-settings-desc' }, opts.message));
  const close = (): void => { settingsConfirmPopup?.close(); };
  const cancelBtn = createButton({
    label: opts.cancelLabel || 'Stay',
    variant: 'outlined',
    size: 'sm',
    onClick: close,
  });
  (cancelBtn.querySelector('button') || cancelBtn).setAttribute('data-action', 'settings-confirm-cancel');
  const okBtn = createButton({
    label: opts.confirmLabel,
    variant: opts.variant === 'danger' ? 'danger' : 'filled',
    size: 'sm',
    onClick: async () => {
      confirmed = true;
      const okInner = okBtn.querySelector('button');
      if (okInner) okInner.disabled = true;
      close();
      await opts.onConfirm();
    },
  });
  (okBtn.querySelector('button') || okBtn).setAttribute('data-action', 'settings-confirm-ok');
  const actions = createToolbar([], [cancelBtn, okBtn], { ariaLabel: 'Confirmation actions' });
  actions.classList.add('w-settings-prompt-actions');
  body.appendChild(actions);

  const cfg: PopupConfig = {
    id: 'settingsConfirmModal',
    title: opts.title,
    variant: opts.variant === 'danger' ? 'danger' : 'modal',
    width: 'min(420px, 100%)',
    open: false,
    content: body,
    onClose: () => { if (!confirmed) opts.onCancel?.(); },
  };
  if (!settingsConfirmPopup || !settingsConfirmPopup.isConnected) {
    const popup = createPopup(cfg);
    settingsConfirmPopup = popup;
    document.body.appendChild(popup);
  } else {
    settingsConfirmPopup.config = cfg;
  }
  settingsConfirmPopup.open(opts.anchor || null);
}

function openTextPromptPopup(
  host: SettingsHostAdapter,
  opts: {
    title: string;
    label: string;
    placeholder?: string;
    hint?: string;
    confirmLabel?: string;
    anchor?: HTMLElement | null;
    validate: (val: string) => string | null;
    onConfirm: (val: string) => void;
  },
): void {
  const body = host.el('form', { class: 'w-settings-dialog-body' });
  const field = createField({
    label: opts.label,
    type: 'text',
    placeholder: opts.placeholder || '',
    hint: opts.hint || '',
    required: true,
    value: '',
    onInput: () => field.setError(''),
  });
  const cancelBtn = createButton({
    label: 'Cancel',
    variant: 'outlined',
    size: 'sm',
    onClick: () => settingsPromptPopup?.close(),
  });
  (cancelBtn.querySelector('button') || cancelBtn).setAttribute('data-action', 'settings-prompt-cancel');
  const submitBtn = createButton({
    label: opts.confirmLabel || 'Add',
    variant: 'filled',
    size: 'sm',
    type: 'submit',
  });
  (submitBtn.querySelector('button') || submitBtn).setAttribute('data-action', 'settings-prompt-ok');
  const actions = createToolbar([], [cancelBtn, submitBtn], { ariaLabel: 'Prompt actions' });
  actions.classList.add('w-settings-prompt-actions');
  body.onsubmit = (e: SubmitEvent) => {
    e.preventDefault();
    const val = field.value.trim();
    const err = opts.validate(val);
    if (err) {
      field.setError(err);
      (field.controlEl as HTMLInputElement | null)?.focus();
      return;
    }
    settingsPromptPopup?.close();
    opts.onConfirm(val);
  };
  body.append(field, actions);

  const cfg: PopupConfig = { id: 'settingsTextPromptModal', title: opts.title, width: 'min(420px, 100%)', open: false, content: body };
  if (!settingsPromptPopup || !settingsPromptPopup.isConnected) {
    const popup = createPopup(cfg);
    settingsPromptPopup = popup;
    document.body.appendChild(popup);
  } else {
    settingsPromptPopup.config = cfg;
  }
  settingsPromptPopup.open(opts.anchor || null);
  window.setTimeout(() => (field.controlEl as HTMLInputElement | null)?.focus(), 0);
}

async function leaveSettingsLayout(host: SettingsHostAdapter): Promise<boolean> {
  const activePane = document.querySelector<HTMLElement>('#stage [data-pane-kind="settings"]');
  if (activePane) {
    const paneId = activePane.dataset.paneId;
    const tmuxState = host.tmuxState()?.state;
    const sessions = Array.isArray(tmuxState?.sessions) ? tmuxState.sessions : [];
    const sess = sessions.find((s) => s.id === tmuxState?.active_session) || sessions[0];
    const wins = Array.isArray(sess?.windows) ? sess.windows : [];
    const activeWin = wins.find((w) => w.id === sess?.active_window) || wins[0];
    const tabs = document.querySelectorAll('.w-window-bar .w-win-tab[data-window-id]');
    const hasOtherWindows = wins.length > 1 || tabs.length > 1;
    if (hasOtherWindows) {
      if (activeWin && isSettingsWindowActive(host, activeWin)) {
        const retId =
          typeof activeWin.params?.return_to === 'string' ? activeWin.params.return_to : '';
        const targetWin =
          (retId && wins.find((w) => w.id === retId && w.id !== activeWin.id)) ||
          wins.find((w) => w.id !== activeWin.id);
        if (targetWin) lastNonSettingsWinId = targetWin.id;
        const rollback = targetWin ? host.optimisticSelectWindow?.(targetWin.id) : undefined;
        try {
          await host.runTmuxCmd({ cmd: 'kill-window', target: activeWin.id });
          return true;
        } catch (err) {
          rollback?.();
          throw err;
        }
      }
      if (paneId) {
        await host.runTmuxCmd({ cmd: 'kill-pane', target: paneId });
        return true;
      }
    }
    return await host.activateWindow('preset:default');
  }
  return false;
}

function findExistingSettingsWin(host: SettingsHostAdapter): TmuxWindowRef | undefined {
  const tmuxState = host.tmuxState()?.state;
  const sessions = Array.isArray(tmuxState?.sessions) ? tmuxState.sessions : [];
  const sess = sessions.find((s) => s.id === tmuxState?.active_session) || sessions[0];
  const wins = Array.isArray(sess?.windows) ? sess.windows : [];
  return wins.find((w) => isSettingsWindowActive(host, w));
}

async function runOpenSettingsLayout(host: SettingsHostAdapter, force = false): Promise<boolean> {
  const activePane = document.querySelector<HTMLElement>('#stage [data-pane-kind="settings"]');
  const isRealActivePane = Boolean(activePane && activePane.dataset.paneId !== '__opt_settings_pane__');
  const existingSettingsWin = findExistingSettingsWin(host);
  const tmuxState = host.tmuxState()?.state;
  const sessions = Array.isArray(tmuxState?.sessions) ? tmuxState.sessions : [];
  const sess = sessions.find((s) => s.id === tmuxState?.active_session) || sessions[0];
  const activeWin = (sess?.windows || []).find((w) => w.id === sess?.active_window);
  if (isRealActivePane || isSettingsWindowActive(host, activeWin)) {
    if (!force && hasAnyDirtySettings()) {
      settingsConfirmOpen = true;
      return new Promise<boolean>((resolve) => {
        openConfirmPopup(host, {
          title: 'Discard unsaved configuration?',
          message: 'You have unsaved changes in Settings. Leaving now will discard unsaved edits.',
          confirmLabel: 'Discard & leave',
          cancelLabel: 'Stay in Settings',
          variant: 'danger',
          anchor: document.getElementById('settingsBtn'),
          onConfirm: async () => {
            settingsConfirmOpen = false;
            discardAllDirtySettings();
            try {
              resolve(await leaveSettingsLayout(host));
            } finally {
              settingsNavInFlight = null;
            }
          },
          onCancel: () => {
            settingsConfirmOpen = false;
            settingsNavInFlight = null;
            resolve(false);
          },
        });
      });
    }
    return leaveSettingsLayout(host);
  }
  if (activeWin && !isSettingsWindowActive(host, activeWin)) {
    lastNonSettingsWinId = activeWin.id;
  }
  void ensureConfigPrefetch(host);
  if (existingSettingsWin) {
    const rollback = host.optimisticSelectWindow?.(existingSettingsWin.id);
    try {
      await host.runTmuxCmd({ cmd: 'select-window', target: existingSettingsWin.id });
      return true;
    } catch (err) {
      rollback?.();
      throw err;
    }
  }
  const rollback = host.optimisticSelectWindow?.('__opt_settings__');
  const activated = await host.activateWindow('preset:settings');
  if (activated) return true;
  const r = await host.api<{ state?: unknown; error?: string }>('/api/windows/activate', {
    body: { id: 'preset:settings' },
  });
  if (r.ok && r.data?.state) {
    host.applySnapshot(r.data, true);
    return true;
  }
  rollback?.();
  return false;
}

function serverSettingsActive(host: SettingsHostAdapter): boolean {
  const tmuxState = host.tmuxState()?.state;
  const sessions = Array.isArray(tmuxState?.sessions) ? tmuxState.sessions : [];
  const sess = sessions.find((s) => s.id === tmuxState?.active_session) || sessions[0];
  const activeWin = (sess?.windows || []).find((w) => w.id === sess?.active_window);
  return isSettingsWindowActive(host, activeWin);
}

function runQueuedSettingsLoop(host: SettingsHostAdapter, initialForce: boolean): Promise<boolean> {
  const step = async (force: boolean): Promise<boolean> => {
    const ok = await runOpenSettingsLayout(host, force);
    while (queuedSettingsNav) {
      const next = queuedSettingsNav;
      queuedSettingsNav = null;
      const srvOpen = serverSettingsActive(host);
      if (next.wantOpen !== srvOpen) {
        try {
          const nextOk = await runOpenSettingsLayout(host, next.force);
          if (!nextOk) next.rollback?.();
        } catch (err) {
          next.rollback?.();
          throw err;
        }
      }
    }
    return ok;
  };
  const p = step(initialForce).finally(() => {
    if (settingsNavInFlight === p) {
      settingsNavInFlight = null;
      settingsNavStartedAt = 0;
      queuedSettingsNav = null;
    }
  });
  settingsNavInFlight = p;
  settingsNavStartedAt = typeof performance !== 'undefined' ? performance.now() : Date.now();
  return p;
}

export function openSettingsLayout(host: SettingsHostAdapter, force = false): Promise<boolean> {
  if (settingsNavInFlight) {
    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    if (settingsConfirmOpen || now - settingsNavStartedAt < 10) return settingsNavInFlight;
    const domOpen = Boolean(document.querySelector('#stage [data-pane-kind="settings"]'));
    const wantOpen = !domOpen;
    let rollback: (() => void) | undefined;
    if (wantOpen) {
      rollback = host.optimisticSelectWindow?.('__opt_settings__');
    } else if (force || !hasAnyDirtySettings()) {
      if (lastNonSettingsWinId) {
        rollback = host.optimisticSelectWindow?.(lastNonSettingsWinId);
      } else {
        const tmuxState = host.tmuxState()?.state;
        const sessions = Array.isArray(tmuxState?.sessions) ? tmuxState.sessions : [];
        const sess = sessions.find((s) => s.id === tmuxState?.active_session) || sessions[0];
        const fallback = (sess?.windows || []).find((w) => !isSettingsWindowActive(host, w));
        if (fallback) {
          lastNonSettingsWinId = fallback.id;
          rollback = host.optimisticSelectWindow?.(fallback.id);
        }
      }
    }
    settingsNavStartedAt = now;
    queuedSettingsNav = {
      wantOpen,
      force: force || Boolean(queuedSettingsNav?.force),
      rollback: rollback || queuedSettingsNav?.rollback,
    };
    return settingsNavInFlight;
  }
  return runQueuedSettingsLoop(host, force);
}

function settingsGearSvg(): SVGSVGElement {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  const circle = document.createElementNS(ns, 'circle');
  circle.setAttribute('cx', '12');
  circle.setAttribute('cy', '12');
  circle.setAttribute('r', '3');
  circle.setAttribute('fill', 'none');
  circle.setAttribute('stroke', 'currentColor');
  circle.setAttribute('stroke-width', '2');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute(
    'd',
    'M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z',
  );
  path.setAttribute('fill', 'none');
  path.setAttribute('stroke', 'currentColor');
  path.setAttribute('stroke-width', '1.8');
  path.setAttribute('stroke-linecap', 'round');
  path.setAttribute('stroke-linejoin', 'round');
  svg.append(circle, path);
  return svg;
}

export function renderSettingsButton(
  host: SettingsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const primary = pane.spec?.primary === true;
  const active = isSettingsWindowActive(host, ctx.win);
  let btn = body.querySelector('button.w-settings-btn') as HTMLButtonElement | null;
  if (!btn) {
    body.dataset.preserveDom = 'settings-btn';
    body.innerHTML = '';
    btn = host.el('button', {
      type: 'button',
      class: 'hdr-icon-btn w-settings-btn',
      'data-widget': 'settings-btn',
      'data-action': 'open-settings',
      'aria-label': 'Settings',
      title: 'Open Settings (combined editable config)',
      ...(primary ? { id: 'settingsBtn' } : {}),
    });
    btn.appendChild(settingsGearSvg());
    btn.onclick = () => {
      const spinHandle = animateIconAction(btn!, 'gear-spin', { mode: 'busy', minDurationMs: 360 });
      void openSettingsLayout(host).finally(() => spinHandle?.stop());
    };
    body.appendChild(btn);
  } else if (primary) {
    btn.id = 'settingsBtn';
  }
  const chord = host.openSettingsChordHint();
  const hint = chord ? ` (${chord})` : '';
  btn.classList.toggle('active', active);
  btn.setAttribute('aria-pressed', active ? 'true' : 'false');
  btn.title = active ? `Close Settings${hint}` : `Open Settings${hint}`;
}

export function renderSettingsPane(host: SettingsHostAdapter, body: HTMLElement, pane?: TmuxPane): void {
  ensureSettingsStyles();
  const paneKey = pane?.id || 'settings';
  let existing = cachedRoots.get(paneKey);
  if (!existing) {
    const adoptKey = cachedRoots.has('__opt_settings_pane__')
      ? '__opt_settings_pane__'
      : Array.from(cachedRoots.entries()).find(([, el]) => !el.isConnected)?.[0];
    if (adoptKey) {
      existing = cachedRoots.get(adoptKey);
      if (existing) {
        cachedRoots.delete(adoptKey);
        cachedRoots.set(paneKey, existing);
        const ref = cachedRefreshers.get(adoptKey);
        if (ref) {
          cachedRefreshers.delete(adoptKey);
          cachedRefreshers.set(paneKey, ref);
        }
        const setKey = cachedKeySetters.get(adoptKey);
        if (setKey) {
          cachedKeySetters.delete(adoptKey);
          cachedKeySetters.set(paneKey, setKey);
          setKey(paneKey);
        }
      }
    }
  }
  if (existing) {
    body.dataset.preserveDom = 'settings';
    if (existing.parentElement !== body || body.children.length !== 1) {
      body.innerHTML = '';
      body.appendChild(existing);
    }
    cachedRefreshers.get(paneKey)?.();
    return;
  }

  body.dataset.preserveDom = 'settings';
  body.innerHTML = '';
  const root = host.el('div', { class: 'w-settings-pane', 'data-widget': 'settings' });
  body.appendChild(root);
  let activePaneKey = paneKey;
  cachedRoots.set(activePaneKey, root);
  cachedKeySetters.set(activePaneKey, (nextKey: string) => {
    activePaneKey = nextKey;
  });

  let mode: EditorMode = 'structured';
  let rawFormat: RawFormat = 'toml';
  let loaded: ConfigResponse | null = null;
  let draftConfig: Record<string, unknown> = {};
  let rawText = '';
  let rawDirty = false;
  let dirty = false;
  let saving = false;
  let switching = false;
  let loading = false;
  let configFetchGen = 0;
  let skeletonTimedOut = false;
  let skeletonTimer: number | null = null;
  let structuredBatchGen = 0;
  let structuredBatchRaf: number | null = null;
  let structuredBatchTimer: number | null = null;
  let configError = '';
  let refreshThemesFn: (() => Promise<void>) | null = null;
  let cachedDevSchemaChk: HTMLInputElement | null = null;
  let cachedConstructionSchemaChk: HTMLInputElement | null = null;
  let pluginDraft = '';
  let pluginsData: PluginRecordRow[] | null = null;
  let pluginsGraphData: PluginGraphPayload | null = null;
  let selectedGraphNodeId: string | null = null;
  let graphFilterKind = 'all';
  let graphSearchQuery = '';
  let skillPathsData: SkillPathRow[] | null = null;
  let pluginHostLockHeld = false;
  let pluginsFetchedAt = 0;
  let skillPathsFetchedAt = 0;
  let metaStale = true;
  let inFlightMetaRefresh: Promise<void> | null = null;
  let forceFieldSync = false;
  let pendingForceSync = false;
  let forceRawSync = false;
  let structuredPanelDirty = true;
  let pluginsPanelDirty = true;
  let settingsSearchQuery = '';
  const expandedNodes = new Set<string>();
  const searchExpandOverrides = new Map<string, boolean>();
  let lastSourcesSig = '';
  let lastBannerSig = '';
  const pendingPlugins = new Set<string>();
  let banner: SettingsBannerState | null = null;
  let dirtyPill: HTMLElement | null = null;
  let saveBtnEl: HTMLButtonElement | null = null;
  let discardBtnEl: HTMLElement | null = null;

  function clearSkeletonTimer(): void {
    if (skeletonTimer !== null && typeof window !== 'undefined') {
      window.clearTimeout(skeletonTimer);
    }
    skeletonTimer = null;
  }

  function clearStructuredBatch(): void {
    structuredBatchGen++;
    if (typeof window !== 'undefined') {
      if (structuredBatchRaf !== null && typeof window.cancelAnimationFrame === 'function') {
        window.cancelAnimationFrame(structuredBatchRaf);
      }
      if (structuredBatchTimer !== null) {
        window.clearTimeout(structuredBatchTimer);
      }
    }
    structuredBatchRaf = null;
    structuredBatchTimer = null;
  }

  function discardDraft(): void {
    clearSkeletonTimer();
    clearStructuredBatch();
    dirty = false;
    rawDirty = false;
    draftConfig = cloneJson(loaded?.config || {});
    rawText = '';
    banner = null;
    cachedRoots.delete(activePaneKey);
    cachedRefreshers.delete(activePaneKey);
    cachedKeySetters.delete(activePaneKey);
    dirtyGuards.delete(guardEntry);
  }

  const guardEntry: DirtyGuardEntry = {
    isDirty: () => cachedRoots.get(activePaneKey) === root && root.isConnected && (dirty || rawDirty),
    discardDraft,
  };
  dirtyGuards.add(guardEntry);

  function markDirty(): void {
    dirty = true;
    if (dirtyPill) dirtyPill.hidden = false;
    if (discardBtnEl) discardBtnEl.hidden = false;
    if (saveBtnEl) {
      saveBtnEl.disabled = saving || loaded?.writable === false;
      saveBtnEl.title = loaded?.writable === false ? 'Config is read-only' : 'Save configuration changes to disk';
    }
  }

  function syncRawFromDraft(fmt: RawFormat): void {
    rawText = fmt === 'json'
      ? `${JSON.stringify(draftConfig, null, 2)}\n`
      : !dirty && loaded?.toml
        ? loaded.toml
        : renderTomlFromObject(draftConfig);
    rawDirty = false;
    forceRawSync = true;
  }

  async function validateRawIntoDraft(): Promise<boolean> {
    if (!rawDirty) return true;
    if (rawFormat === 'json') {
      try {
        const parsed = JSON.parse(rawText) as unknown;
        if (!isPlainObject(parsed)) {
          banner = { kind: 'err', text: 'JSON root must be an object.' };
          renderView();
          return false;
        }
        draftConfig = parsed;
        rawDirty = false;
        structuredPanelDirty = true;
        forceFieldSync = true;
        return true;
      } catch (err) {
        banner = { kind: 'err', text: `Invalid JSON: ${String(err)}` };
        renderView();
        return false;
      }
    }
    switching = true;
    const res = await host.api<ConfigResponse>('/api/config', { body: { raw: rawText, format: 'toml', validate_only: true } });
    switching = false;
    if (!res.ok || !res.data?.ok) {
      banner = { kind: 'err', text: humanizeSettingsError(res.status, res.data?.error, 'Validate TOML') };
      renderView();
      return false;
    }
    draftConfig = cloneJson(res.data.config || {});
    rawText = res.data.toml || rawText;
    rawDirty = false;
    structuredPanelDirty = true;
    forceFieldSync = true;
    return true;
  }

  async function switchRawFormat(nextFmt: RawFormat): Promise<void> {
    if (nextFmt === rawFormat || switching) return;
    if (rawDirty && !(await validateRawIntoDraft())) return;
    banner = null;
    rawFormat = nextFmt;
    syncRawFromDraft(rawFormat);
    renderView();
  }

  async function switchMode(nextMode: EditorMode): Promise<void> {
    if (nextMode === mode || switching) return;
    if (mode === 'raw' && rawDirty && !(await validateRawIntoDraft())) return;
    if (nextMode !== 'structured' && (structuredBatchRaf !== null || structuredBatchTimer !== null)) {
      structuredPanelDirty = true;
      forceFieldSync = forceFieldSync || pendingForceSync;
      clearStructuredBatch();
    }
    banner = null;
    mode = nextMode;
    if (mode === 'raw') syncRawFromDraft(rawFormat);
    if (mode === 'plugins') {
      void ensurePluginsCtrl()
        .then(() => {
          if (mode === 'plugins') renderView();
        })
        .catch(() => undefined);
      void refreshPluginsAndSkillPaths(false);
    } else if (mode === 'graph') {
      void ensureGraphCtrl()
        .then(() => {
          if (mode === 'graph') renderView();
        })
        .catch(() => undefined);
      void refreshPluginsAndSkillPaths(false);
    } else if (mode === 'inspector') {
      void ensureInspectorCtrl()
        .then((ctrl) => {
          void ctrl.refresh(false);
          if (mode === 'inspector') renderView();
        })
        .catch(() => undefined);
    }
    renderView();
  }

  async function refreshPluginsAndSkillPaths(force = false): Promise<void> {
    const now = Date.now();
    const needPlugins = force || metaStale || pluginsData === null || pluginsGraphData === null || now - pluginsFetchedAt > META_CACHE_TTL_MS;
    const needSkills = force || metaStale || skillPathsData === null || now - skillPathsFetchedAt > META_CACHE_TTL_MS;
    if (!needPlugins && !needSkills) return;
    if (inFlightMetaRefresh && !force) return inFlightMetaRefresh;

    const task = (async () => {
      const [pRes, sRes] = await Promise.all([
        needPlugins
          ? host.api<{ ok?: boolean; plugins?: PluginRecordRow[]; graph?: PluginGraphPayload | null; lock_held?: boolean }>('/api/plugins')
          : Promise.resolve(null),
        needSkills ? host.api<{ ok?: boolean; skill_paths?: SkillPathRow[] }>('/api/skills/paths') : Promise.resolve(null),
      ]);
      if (pRes) {
        if (pRes.ok && Array.isArray(pRes.data?.plugins)) {
          pluginsData = pRes.data.plugins;
          pluginsFetchedAt = Date.now();
        }
        if (pRes.ok && pRes.data?.graph !== undefined) pluginsGraphData = pRes.data.graph;
        if (pRes.ok && typeof pRes.data?.lock_held === 'boolean') pluginHostLockHeld = pRes.data.lock_held;
      }
      if (sRes && sRes.ok && Array.isArray(sRes.data?.skill_paths)) {
        skillPathsData = sRes.data.skill_paths;
        skillPathsFetchedAt = Date.now();
      }
      if ((!needPlugins || (pRes && pRes.ok)) && (!needSkills || (sRes && sRes.ok))) metaStale = false;
      pluginsPanelDirty = true;
      graphCtrl?.invalidate();
      if (mode === 'plugins' || mode === 'graph') renderView();
    })();
    inFlightMetaRefresh = task;
    try {
      await task;
    } finally {
      if (inFlightMetaRefresh === task) inFlightMetaRefresh = null;
    }
  }

  function mutatePlugin(
    name: string,
    action: string,
    path: string,
    opts: ApiRequestOptions,
    okText: string,
    onFail?: () => void,
    onDoneOk?: () => void,
  ): void {
    pendingPlugins.add(name);
    pluginsPanelDirty = true;
    graphCtrl?.invalidate();
    renderView();
    void (async () => {
      try {
        const door = TwoWay<void, ApiResponse<{ ok?: boolean; error?: string }>>({
          id: `plugin.${action}`,
          label: action,
          capabilities: ['store.write'],
          run: () => host.api<{ ok?: boolean; error?: string }>(path, opts),
        });
        const outcome = await propose(door, undefined);
        if (!outcome.ok) return;
        const res = outcome.value;
        if (!res.ok || !res.data?.ok) {
          onFail?.();
          banner = { kind: 'err', text: humanizeSettingsError(res.status, res.data?.error, action) };
          return;
        }
        onDoneOk?.();
        banner = { kind: 'ok', text: okText };
        metaStale = true;
        await refreshPluginsAndSkillPaths(true);
        void host.refresh();
      } finally {
        pendingPlugins.delete(name);
        pluginsPanelDirty = true;
        graphCtrl?.invalidate();
        if (mode === 'plugins' || mode === 'graph') renderView();
      }
    })();
  }

  function togglePluginByName(name: string, nextEnabled: boolean): void {
    let prevEnabled: boolean | null = null;
    const target = pluginsData?.find((p) => p.name === name);
    if (target) {
      prevEnabled = Boolean(target.enabled);
      target.enabled = nextEnabled;
    }
    mutatePlugin(
      name,
      'Toggle plugin',
      `/api/plugins/${encodeURIComponent(name)}/toggle`,
      { body: { enabled: nextEnabled } },
      `Plugin '${name}' ${nextEnabled ? 'enabled' : 'disabled'}.`,
      () => {
        if (prevEnabled !== null && target) target.enabled = prevEnabled;
      },
    );
  }

  interface GroupToggleApiPayload {
    ok?: boolean;
    error?: string;
    blocking?: boolean;
    requires_confirmation?: boolean;
    connected_group?: string[];
    toggled_groups?: string[];
    impact?: PluginGroupToggleImpact;
  }

  function toggleGroupById(
    groupId: string,
    nextEnabled: boolean,
    opts?: { scope?: string; coToggle?: boolean; force?: boolean },
  ): void {
    const verb = nextEnabled ? 'Enable' : 'Disable';
    const actionLabel = opts?.coToggle
      ? `Co-toggle ${verb.toLowerCase()} plugin group`
      : `${verb} plugin group`;
    const url = `/api/plugins/groups/${encodeURIComponent(groupId)}/toggle`;
    const body: Record<string, unknown> = {
      enabled: nextEnabled,
      co_toggle: Boolean(opts?.coToggle),
      force: Boolean(opts?.force),
    };
    if (opts?.scope) body.scope = opts.scope;

    pendingPlugins.add(groupId);
    pluginsPanelDirty = true;
    graphCtrl?.invalidate();
    renderView();
    void (async () => {
      let followUp: { coToggle: boolean; force: boolean } | null = null;
      try {
        const door = TwoWay<void, ApiResponse<GroupToggleApiPayload>>({
          id: `plugin_group.${opts?.coToggle ? 'cascade' : 'toggle'}`,
          label: actionLabel,
          capabilities: ['store.write'],
          run: () => host.api<GroupToggleApiPayload>(url, { body }),
        });
        const outcome = await propose(door, undefined);
        if (!outcome.ok) return;
        const res = outcome.value;
        if (
          res.status === 409 &&
          res.data?.requires_confirmation &&
          !opts?.coToggle &&
          !opts?.force
        ) {
          const coupled = Array.isArray(res.data.connected_group)
            ? res.data.connected_group
            : [groupId];
          const canCascade = coupled.length > 1;
          const details: DetailKVPair[] = [];
          if (opts?.scope) details.push({ label: 'Scope', value: opts.scope });
          if (canCascade) {
            details.push({ label: 'Coupled set', value: coupled.join(', ') });
          }
          const confirmed = await confirmOneWay({
            id: 'plugin_graph.confirm_cascade_toggle',
            title: canCascade
              ? `${verb} Coupled Plugin Groups (${coupled.length})?`
              : `Force ${verb} '${groupId}'?`,
            bannerTitle: 'Contract Dependency Impact',
            summary:
              res.data.error ||
              `${verb} '${groupId}' leaves dependent plugin contracts incomplete.`,
            target: canCascade ? coupled.join(', ') : groupId,
            actionLabel: canCascade ? `${verb} Coupled (${coupled.length})` : `Force ${verb}`,
            cancelLabel: 'Cancel',
            confirmAction: 'confirm-cascade-toggle',
            cancelAction: 'cancel-cascade-toggle',
            popupAttrs: { 'data-cascade-toggle-modal': groupId },
            tone: res.data.blocking ? 'bad' : 'warn',
            capabilities: ['store.write'],
            details,
          });
          if (confirmed) {
            followUp = { coToggle: canCascade, force: !canCascade };
          }
          return;
        }
        if (!res.ok || !res.data?.ok) {
          banner = {
            kind: 'err',
            text: humanizeSettingsError(res.status, res.data?.error, actionLabel),
          };
          return;
        }
        const applied = res.data.toggled_groups;
        banner = {
          kind: 'ok',
          text:
            applied && applied.length > 1
              ? `Groups [${applied.join(', ')}] ${nextEnabled ? 'enabled' : 'disabled'} atomically.`
              : `Group '${groupId}' ${nextEnabled ? 'enabled' : 'disabled'}.`,
        };
        metaStale = true;
        await refreshPluginsAndSkillPaths(true);
        void host.refresh();
      } finally {
        pendingPlugins.delete(groupId);
        pluginsPanelDirty = true;
        graphCtrl?.invalidate();
        if ((mode === 'plugins' || mode === 'graph') && cachedRoots.get(activePaneKey) === root) renderView();
        if (followUp) {
          toggleGroupById(groupId, nextEnabled, {
            scope: opts?.scope,
            coToggle: followUp.coToggle,
            force: followUp.force,
          });
        }
      }
    })();
  }

  function saveGroupConfigById(
    groupId: string,
    scope: string,
    patch: Record<string, unknown>,
  ): void {
    mutatePlugin(
      groupId,
      'Save plugin group config',
      `/api/plugins/groups/${encodeURIComponent(groupId)}/config`,
      { method: 'PATCH', body: { scope, config: patch } },
      `Saved config for group '${groupId}'.`,
    );
  }

  function runContractCheck(): void {
    void (async () => {
      const res = await host.api<{
        ok?: boolean;
        passed?: boolean;
        error?: string;
        groups_checked?: number;
        checks?: PluginContractCheckSummary[];
        report?: { errors?: number | string[]; warnings?: number | string[] };
      }>('/api/plugin_graph/check');
      if (!res.ok || !res.data?.ok) {
        const msg = humanizeSettingsError(res.status, res.data?.error, 'Contract check');
        banner = { kind: 'err', text: msg };
        host.toast(msg, 'err');
      } else if (res.data.passed) {
        const n = res.data.checks?.length || 6;
        const g = res.data.groups_checked ?? 0;
        const msg = `All ${n} contract checks passed across ${g} groups (0 errors, 0 warnings).`;
        banner = { kind: 'ok', text: msg };
        host.toast(msg, 'ok');
      } else {
        const rawErrs = res.data.report?.errors;
        const rawWarns = res.data.report?.warnings;
        const errs = Array.isArray(rawErrs) ? rawErrs.length : (rawErrs ?? 0);
        const warns = Array.isArray(rawWarns) ? rawWarns.length : (rawWarns ?? 0);
        const msg = `Contract audit: ${errs} error(s), ${warns} warning(s).`;
        banner = { kind: 'err', text: msg };
        host.toast(msg, 'warn');
      }
      const gRes = await host.api<{ ok?: boolean; graph?: PluginGraphPayload | null }>('/api/plugin_graph');
      if (gRes.ok && gRes.data?.graph !== undefined) {
        pluginsGraphData = gRes.data.graph;
      } else {
        metaStale = true;
        await refreshPluginsAndSkillPaths(true);
      }
      graphCtrl?.invalidate();
      if (mode === 'graph') renderView();
    })();
  }

  function restartPluginByName(name: string): void {
    mutatePlugin(name, 'Restart plugin', `/api/plugins/${encodeURIComponent(name)}/restart`, { method: 'POST', body: {} }, `Restarted plugin '${name}'.`);
  }

  function removePluginByName(name: string): void {
    mutatePlugin(
      name,
      'Remove plugin',
      `/api/plugins/${encodeURIComponent(name)}`,
      { method: 'DELETE' },
      `Removed plugin '${name}'.`,
      undefined,
      () => {
        if (selectedGraphNodeId === `plugin:${name}`) selectedGraphNodeId = null;
      },
    );
  }

  async function fetchConfig(): Promise<void> {
    const gen = ++configFetchGen;
    clearSkeletonTimer();
    const cached = readCachedConfig(host);
    if (!loaded && cached) {
      loaded = cached.data;
      configError = '';
      skeletonTimedOut = false;
      draftConfig = cloneJson(cached.data.config || {});
      rawText = rawFormat === 'json' ? `${JSON.stringify(draftConfig, null, 2)}\n` : cached.data.toml || renderTomlFromObject(draftConfig);
      rawDirty = false;
      dirty = false;
      structuredPanelDirty = true;
      forceFieldSync = true;
      forceRawSync = true;
      if (cachedRoots.get(activePaneKey) === root) renderView();
    } else if (!loaded) {
      loading = true;
      skeletonTimedOut = false;
      configError = '';
      banner = null;
      structuredPanelDirty = true;
      if (typeof window !== 'undefined') {
        skeletonTimer = window.setTimeout(() => {
          skeletonTimer = null;
          if (gen !== configFetchGen || loaded || !loading) return;
          skeletonTimedOut = true;
          structuredPanelDirty = true;
          if (cachedRoots.get(activePaneKey) === root) renderView();
        }, SKELETON_SETTLE_MAX_MS);
      }
      if (cachedRoots.get(activePaneKey) === root) renderView();
    }

    let res: ApiResponse<ConfigResponse>;
    try {
      res = !cached
        ? await ensureConfigPrefetch(host)
        : await host.api<ConfigResponse>('/api/config', { timeoutMs: CONFIG_FETCH_TIMEOUT_MS });
    } catch (err) {
      res = {
        ok: false,
        status: 0,
        data: { ok: false, error: err instanceof Error ? err.message : String(err) } as ConfigResponse,
      };
    }

    if (gen !== configFetchGen) return;
    loading = false;
    skeletonTimedOut = false;
    clearSkeletonTimer();

    if (!res.ok || !res.data?.ok) {
      if (!loaded) {
        configError = humanizeSettingsError(res.status, res.data?.error, 'Load config');
        banner = { kind: 'err', text: configError };
        structuredPanelDirty = true;
        if (cachedRoots.get(activePaneKey) === root) renderView();
      }
      return;
    }

    configError = '';
    const nextJson = JSON.stringify(res.data);
    writeCachedConfig(host, res.data, nextJson);
    if (refreshThemesFn) void refreshThemesFn();
    if (cached && nextJson === cached.json && !dirty && !rawDirty) {
      return;
    }
    if (dirty || rawDirty) return;
    loaded = res.data;
    draftConfig = cloneJson(res.data.config || {});
    rawText = rawFormat === 'json' ? `${JSON.stringify(draftConfig, null, 2)}\n` : res.data.toml || renderTomlFromObject(draftConfig);
    rawDirty = false;
    dirty = false;
    structuredPanelDirty = true;
    forceFieldSync = true;
    forceRawSync = true;
    if (cachedRoots.get(activePaneKey) === root) renderView();
  }

  async function saveConfig(): Promise<void> {
    if (saving) return;
    banner = null;
    let payload: Record<string, unknown>;
    if (mode === 'raw' && rawFormat === 'toml') {
      payload = { raw: rawText, format: 'toml' };
    } else if (mode === 'raw' && rawFormat === 'json') {
      try {
        const parsed = JSON.parse(rawText) as unknown;
        if (!isPlainObject(parsed)) {
          banner = { kind: 'err', text: 'JSON root must be an object' };
          renderView();
          return;
        }
        draftConfig = parsed;
        payload = { config: draftConfig };
      } catch (err) {
        banner = { kind: 'err', text: `Invalid JSON: ${String(err)}` };
        renderView();
        return;
      }
    } else {
      payload = { config: draftConfig };
    }

    saving = true;
    renderView();
    const saveDoor = TwoWay<void, ApiResponse<ConfigResponse>>({
      id: 'settings.save',
      label: 'Save configuration',
      capabilities: ['config.write'],
      run: () => host.api<ConfigResponse>('/api/config', { body: payload }),
    });
    const outcome = await propose(saveDoor, undefined);
    saving = false;
    if (!outcome.ok) {
      renderView();
      return;
    }
    const res = outcome.value;
    if (!res.ok || !res.data?.ok) {
      const msg = humanizeSettingsError(res.status, res.data?.error, 'Save config');
      banner = { kind: 'err', text: msg };
      host.toast(msg, 'err');
      renderView();
      return;
    }
    loaded = res.data;
    writeCachedConfig(host, res.data, JSON.stringify(res.data));
    draftConfig = cloneJson(res.data.config || {});
    rawText = rawFormat === 'json' ? `${JSON.stringify(draftConfig, null, 2)}\n` : res.data.toml || renderTomlFromObject(draftConfig);
    rawDirty = false;
    dirty = false;
    metaStale = true;
    structuredPanelDirty = true;
    forceFieldSync = true;
    forceRawSync = true;
    const uiCfg = isPlainObject(draftConfig.ui) ? draftConfig.ui : null;
    if (uiCfg && isPlainObject(uiCfg.shortcuts)) host.setShortcuts(uiCfg.shortcuts as Partial<UiShortcutsMap>);
    if (uiCfg && typeof uiCfg.developer_mode === 'boolean') host.setDevMode(uiCfg.developer_mode);
    if (uiCfg && typeof uiCfg.construction_mode === 'boolean') {
      setConstructionModeEnabled(uiCfg.construction_mode);
    }
    void host.refresh();
    const restartNote =
      Array.isArray(res.data.restart_required_keys) && res.data.restart_required_keys.length
        ? ' Saved to disk (restart UI server to apply bind/port/store.path changes).'
        : ' Saved to disk.';
    banner = { kind: 'ok', text: `${res.data.config_path || 'config.toml'}:${restartNote}` };
    host.toast('Saved configuration', 'ok');
    renderView();
  }

  function isNodeExpanded(node: SectionTreeNode, hasQuery: boolean): boolean {
    if (hasQuery) return searchExpandOverrides.has(node.path) ? Boolean(searchExpandOverrides.get(node.path)) : node.anyMatch;
    return expandedNodes.has(node.path);
  }

  function setSubtreeExpanded(node: SectionTreeNode, expand: boolean, hasQuery: boolean): void {
    const paths = [node.path, ...node.descendantPaths];
    if (hasQuery) for (const p of paths) searchExpandOverrides.set(p, expand);
    else if (expand) for (const p of paths) expandedNodes.add(p);
    else for (const p of paths) expandedNodes.delete(p);
    structuredPanelDirty = true;
    renderView();
  }

  function toggleSingleNode(node: SectionTreeNode, hasQuery: boolean): void {
    if (isNodeExpanded(node, hasQuery)) {
      setSubtreeExpanded(node, false, hasQuery);
      return;
    }
    if (hasQuery) searchExpandOverrides.set(node.path, true);
    else expandedNodes.add(node.path);
    structuredPanelDirty = true;
    renderView();
  }

  interface SectionRefs {
    node: SectionTreeNode;
    hasQuery: boolean;
    bodyHydrated: boolean;
    toggleBtn: HTMLButtonElement;
    titleEl: HTMLElement;
    metaEl: HTMLElement;
    expandSubBtn: HTMLElement;
    collapseSubBtn: HTMLElement;
    addBtn: HTMLElement;
    bodyEl: HTMLElement;
    grid: HTMLElement;
    subHost: HTMLElement;
    emptyEl: ImpStateCard | null;
  }
  const sectionCardMap = new WeakMap<HTMLElement, SectionRefs>();

  function ensureSectionEmptyEl(refs: SectionRefs, node: SectionTreeNode): ImpStateCard {
    if (!refs.emptyEl) {
      refs.emptyEl = createStateCard({
        state: 'empty',
        title: node.path === 'stores' ? 'No mounted stores configured' : 'Empty table',
        message:
          node.path === 'stores'
            ? 'Click + Store to mount another workspace database.'
            : 'Use + Key or Raw Config to add entries.',
      });
      refs.bodyEl.appendChild(refs.emptyEl);
    }
    return refs.emptyEl;
  }

  function patchStoresBody(refs: SectionRefs, node: SectionTreeNode, hasQuery: boolean): void {
    reconcileFieldGrid(refs.grid, 'root', [], markDirty, () => loaded, forceFieldSync);
    refs.grid.hidden = true;
    refs.subHost.className = 'w-settings-stores';
    reconcileKeyed<HTMLElement>(
      refs.subHost,
      node.storesArr.map((entry, idx) => ({
        key: `store-${idx}`,
        create: () => {
          const rmBtn = mkSettingsBtn(host, 'Remove', { class: 'w-settings-remove-btn', 'data-action': 'store-remove' }, () => {
            const cur = Array.isArray(draftConfig.stores) ? [...(draftConfig.stores as Array<Record<string, unknown>>)] : [];
            cur.splice(idx, 1);
            draftConfig.stores = cur;
            structuredPanelDirty = true;
            markDirty();
            renderView();
          });
          const aliasF = createField({
            label: 'alias',
            type: 'text',
            value: String(entry?.alias || ''),
            placeholder: 'e.g. primary',
            onInput: (next: string) => {
              const arr = Array.isArray(draftConfig.stores) ? (draftConfig.stores as Array<Record<string, unknown>>) : [];
              if (arr[idx]) {
                arr[idx].alias = next;
                const titleNode = sc.querySelector<HTMLElement>('.imp-card-title');
                if (titleNode) titleNode.textContent = next || `Store #${idx + 1}`;
                markDirty();
              }
            },
          });
          const pathF = createField({
            label: 'path',
            type: 'text',
            value: String(entry?.path || ''),
            placeholder: '~/path/to/store.db',
            onInput: (next: string) => {
              const arr = Array.isArray(draftConfig.stores) ? (draftConfig.stores as Array<Record<string, unknown>>) : [];
              if (arr[idx]) {
                arr[idx].path = next;
                markDirty();
              }
            },
          });
          const sc = createCard({
            elevation: 'low',
            className: 'w-settings-store-card',
            title: String(entry?.alias || '') || `Store #${idx + 1}`,
            actions: [rmBtn],
            body: [aliasF, pathF],
          });
          sc.dataset.storeCard = String(idx);
          return sc;
        },
        update: (sc) => {
          sc.hidden = Boolean(hasQuery && !node.selfOrTitleMatch && !node.matchedStores.has(idx));
          const sTitle = sc.querySelector<HTMLElement>('.imp-card-title');
          const label = String(entry?.alias || '') || `Store #${idx + 1}`;
          if (sTitle && sTitle.textContent !== label) sTitle.textContent = label;
          const inputs = sc.querySelectorAll<HTMLInputElement>('input');
          if (inputs[0] && document.activeElement !== inputs[0]) inputs[0].value = String(entry?.alias || '');
          if (inputs[1] && document.activeElement !== inputs[1]) inputs[1].value = String(entry?.path || '');
        },
      })),
    );
    refs.subHost.hidden = node.storesArr.length === 0;
    if (node.storesArr.length === 0) {
      ensureSectionEmptyEl(refs, node).hidden = false;
    } else if (refs.emptyEl) {
      refs.emptyEl.hidden = true;
    }
  }

  interface PendingSectionBody {
    refs: SectionRefs;
    node: SectionTreeNode;
    forceSync: boolean;
  }

  function patchSectionBody(
    refs: SectionRefs,
    node: SectionTreeNode,
    hasQuery: boolean,
    pendingBodies?: PendingSectionBody[],
    batchForceSync = forceFieldSync,
  ): void {
    refs.bodyHydrated = true;
    if (node.isObjSection) {
      const objVal = getDraftValAtPath(draftConfig, node.parts);
      const objRec = isPlainObject(objVal) ? objVal : undefined;
      reconcileFieldGrid(
        refs.grid,
        node.path,
        node.scalarKeys.map((k) => {
          const fSchema = node.schemaFields.get(k);
          const v = objRec && k in objRec ? objRec[k] : fSchema?.default;
          return {
            key: k,
            val: v,
            schema: fSchema,
            onUpdate: (next: unknown) => {
              const target = ensureDraftPath(draftConfig, node.parts);
              if (next === undefined) delete target[k];
              else target[k] = next;
              if (node.path === 'ui' && k === 'developer_mode' && typeof next === 'boolean') host.setDevMode(next);
              if (node.path === 'ui' && k === 'construction_mode' && typeof next === 'boolean') setConstructionModeEnabled(next);
              if (node.path === 'ui' || node.path === 'upgrade') syncQuickRuntimeToggles();
              markDirty();
            },
          };
        }),
        markDirty,
        () => loaded,
        batchForceSync,
      );
      const wasQuery = refs.grid.dataset.wasQuery === '1';
      if (hasQuery || wasQuery) {
        refs.grid.dataset.wasQuery = hasQuery ? '1' : '0';
        Array.from(refs.grid.children).forEach((child) => {
          const el = child as HTMLElement;
          const fk = el.dataset.rkey || '';
          el.hidden = Boolean(hasQuery && !node.selfOrTitleMatch && !node.matchedFields.has(fk));
        });
      }
      const anyVisibleField = hasQuery
        ? Array.from(refs.grid.children).some((c) => !(c as HTMLElement).hidden)
        : refs.grid.children.length > 0;
      refs.grid.hidden = node.scalarKeys.length === 0 || !anyVisibleField;
      refs.subHost.className = 'w-settings-subhost';
      reconcileKeyed<HTMLElement>(
        refs.subHost,
        node.children.map((ch) => ({
          key: ch.path,
          create: () => host.el('section', {}),
          update: (subEl) => patchSectionNode(subEl, ch, hasQuery, pendingBodies, batchForceSync),
        })),
      );
      refs.subHost.hidden = node.children.length === 0 || (hasQuery && !node.children.some((c) => c.anyMatch));
      const isEmpty = node.scalarKeys.length === 0 && node.children.length === 0;
      if (isEmpty) {
        ensureSectionEmptyEl(refs, node).hidden = false;
      } else if (refs.emptyEl) {
        refs.emptyEl.hidden = true;
      }
    } else if (node.isStoreArray) {
      patchStoresBody(refs, node, hasQuery);
    } else {
      const secVal = getDraftValAtPath(draftConfig, node.parts);
      reconcileFieldGrid(
        refs.grid,
        'root',
        [
          {
            key: node.path,
            val: secVal ?? [],
            schema: { key: node.path, type: 'array', nullable: true },
            onUpdate: (next: unknown) => {
              draftConfig[node.path] = next;
              markDirty();
            },
          },
        ],
        markDirty,
        () => loaded,
        batchForceSync,
      );
      refs.grid.hidden = false;
      refs.subHost.className = 'w-settings-subhost';
      reconcileKeyed<HTMLElement>(refs.subHost, []);
      refs.subHost.hidden = true;
      if (refs.emptyEl) refs.emptyEl.hidden = true;
    }
  }

  function patchSectionNode(
    card: HTMLElement,
    node: SectionTreeNode,
    hasQuery: boolean,
    pendingBodies?: PendingSectionBody[],
    batchForceSync = forceFieldSync,
  ): void {
    let refs = sectionCardMap.get(card);
    if (!refs) {
      card.className = 'w-settings-section';
      card.setAttribute('data-config-section', node.path);
      const hdr = host.el('div', { class: 'w-settings-section-hdr' });
      const toggleBtn = host.el('button', {
        type: 'button',
        class: 'w-settings-section-toggle',
        'data-action': 'section-toggle',
        'data-section-path': node.path,
        'aria-expanded': 'false',
      }) as HTMLButtonElement;
      const chev = host.el('span', { class: 'w-settings-section-chev', 'aria-hidden': 'true' }, '▸');
      const titleEl = host.el('span', { class: 'w-settings-section-title' }, '');
      toggleBtn.append(chev, titleEl);
      const metaEl = createBadge('', { variant: 'pill' });
      metaEl.classList.add('w-settings-section-meta');
      const actionsEl = host.el('div', { class: 'w-settings-section-actions' });
      const expandSubBtn = mkSettingsBtn(
        host,
        'Expand all',
        { 'data-action': 'section-expand-subtree', 'data-section-path': node.path, title: `Expand ${node.title} and all subsections` },
        () => setSubtreeExpanded(refs!.node, true, refs!.hasQuery),
      );
      const collapseSubBtn = mkSettingsBtn(
        host,
        'Collapse all',
        { 'data-action': 'section-collapse-subtree', 'data-section-path': node.path, title: `Collapse ${node.title} and all subsections` },
        () => setSubtreeExpanded(refs!.node, false, refs!.hasQuery),
      );
      const addBtn = mkSettingsBtn(host, node.path === 'stores' ? '+ Store' : '+ Key', { 'data-action': `add-key-${node.path}` }, () => {
        const cur = refs!.node;
        if (cur.path === 'stores') {
          const arr = Array.isArray(draftConfig.stores) ? [...(draftConfig.stores as Array<Record<string, unknown>>)] : [];
          arr.push({ alias: `store_${arr.length + 1}`, path: '' });
          draftConfig.stores = arr;
          expandedNodes.add('stores');
          structuredPanelDirty = true;
          markDirty();
          renderView();
          return;
        }
        const target = ensureDraftPath(draftConfig, cur.parts);
        openTextPromptPopup(host, {
          title: `Add Key to ${cur.title}`,
          label: 'Key Name',
          placeholder: 'e.g. default_model',
          confirmLabel: 'Add Key',
          anchor: addBtn,
          validate: (val) => validateNewKeyName(val, target),
          onConfirm: (newKey) => {
            target[newKey] = '';
            expandedNodes.add(cur.path);
            dirty = true;
            structuredPanelDirty = true;
            renderView();
          },
        });
      });
      [expandSubBtn, collapseSubBtn, addBtn].forEach((b) => b.addEventListener('click', (ev) => ev.stopPropagation()));
      toggleBtn.addEventListener('click', (ev) => {
        ev.stopPropagation();
        toggleSingleNode(refs!.node, refs!.hasQuery);
      });
      hdr.addEventListener('click', () => toggleSingleNode(refs!.node, refs!.hasQuery));
      actionsEl.append(expandSubBtn, collapseSubBtn, addBtn);
      hdr.append(toggleBtn, metaEl, actionsEl);

      const bodyEl = host.el('div', { class: 'w-settings-section-body' });
      const grid = host.el('div', { class: 'w-settings-fields' });
      const subHost = host.el('div', { class: 'w-settings-subhost' });
      bodyEl.append(grid, subHost);
      card.append(hdr, bodyEl);
      refs = { node, hasQuery, bodyHydrated: false, toggleBtn, titleEl, metaEl, expandSubBtn, collapseSubBtn, addBtn, bodyEl, grid, subHost, emptyEl: null };
      sectionCardMap.set(card, refs);
    }

    refs.node = node;
    refs.hasQuery = hasQuery;
    card.setAttribute('data-config-section', node.path);
    card.hidden = Boolean(hasQuery && !node.anyMatch);
    const expanded = isNodeExpanded(node, hasQuery);
    card.setAttribute('data-collapsed', expanded ? '0' : '1');
    refs.toggleBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false');
    refs.bodyEl.hidden = !expanded;
    if (refs.titleEl.textContent !== node.title) refs.titleEl.textContent = node.title;
    const summaryTxt = formatSectionSummary(node);
    if (refs.metaEl.textContent !== summaryTxt) refs.metaEl.textContent = summaryTxt;

    const hasSubsections = node.children.length > 0;
    refs.expandSubBtn.hidden = !hasSubsections;
    refs.collapseSubBtn.hidden = !hasSubsections;
    refs.addBtn.hidden = !node.isObjSection && !node.isStoreArray;

    const eager = expanded || hasQuery || node.path === 'ui' || node.path.startsWith('ui.');
    if (!eager && pendingBodies && (!refs.bodyHydrated || batchForceSync)) {
      refs.bodyHydrated = false;
      pendingBodies.push({ refs, node, forceSync: batchForceSync });
      return;
    }
    patchSectionBody(refs, node, hasQuery, pendingBodies, batchForceSync);
  }

  let structuredRefs: {
    toolbarEl: HTMLElement;
    searchInput: HTMLInputElement;
    searchClearBtn: HTMLElement;
    searchMetaEl: HTMLElement;
    skeletonEl: HTMLElement;
    emptyStateEl: ImpStateCard;
    noMatchesEl: HTMLElement;
    sectionsHost: HTMLElement;
    addRow: HTMLElement;
    renderedNodes: SectionTreeNode[];
  } | null = null;

  function clearSettingsSearch(): void {
    settingsSearchQuery = '';
    searchExpandOverrides.clear();
    if (structuredRefs) structuredRefs.searchInput.value = '';
    structuredPanelDirty = true;
    renderView();
  }

  function patchStructuredPanel(panel: HTMLElement): void {
    if (!structuredRefs) {
      const searchField = createField({
        label: 'Search settings',
        type: 'search',
        placeholder: 'Search settings…',
        onInput: (val) => {
          settingsSearchQuery = val;
          searchExpandOverrides.clear();
          structuredPanelDirty = true;
          renderView();
        },
      });
      searchField.classList.add('w-settings-sr-label', 'w-settings-search-field');
      const searchInput = searchField.controlEl as HTMLInputElement;
      searchInput.setAttribute('aria-label', 'Search settings');
      searchInput.title = 'Search settings (section, key, description)';
      searchInput.dataset.settingsSearch = '1';
      const searchClearBtn = mkSettingsBtn(host, 'Clear', { 'data-action': 'settings-search-clear', title: 'Clear settings search' }, clearSettingsSearch);
      const searchMetaEl = host.el('span', { class: 'w-settings-search-meta imp-num' }, '');
      searchInput.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key === 'Escape' && settingsSearchQuery) {
          ev.preventDefault();
          clearSettingsSearch();
        }
      });

      const expandAllBtn = mkSettingsBtn(host, 'Expand All', { 'data-action': 'settings-expand-all', title: 'Expand all sections and subsections' }, () => {
        const hasQ = Boolean(settingsSearchQuery.trim());
        for (const p of collectAllPaths(structuredRefs?.renderedNodes || [])) {
          if (hasQ) searchExpandOverrides.set(p, true);
          else expandedNodes.add(p);
        }
        structuredPanelDirty = true;
        renderView();
      });
      const collapseAllBtn = mkSettingsBtn(host, 'Collapse All', { 'data-action': 'settings-collapse-all', title: 'Collapse all sections and subsections recursively' }, () => {
        const hasQ = Boolean(settingsSearchQuery.trim());
        if (hasQ) for (const p of collectAllPaths(structuredRefs?.renderedNodes || [])) searchExpandOverrides.set(p, false);
        else expandedNodes.clear();
        structuredPanelDirty = true;
        renderView();
      });
      const toolbarEl = createToolbar(
        [searchField, searchClearBtn],
        [searchMetaEl, expandAllBtn, collapseAllBtn],
        { ariaLabel: 'Structured settings toolbar' },
      );
      toolbarEl.classList.add('w-settings-toolbar');
      toolbarEl.dataset.settingsToolbar = '1';

      const skeletonEl = createSkeleton({ variant: 'kv', lines: 6 });
      const emptyStateEl = createStateCard({ state: 'empty', title: 'No configuration keys loaded', message: 'Reload config or add a section below.' });
      const noMatchesEl = createStateCard({
        state: 'empty',
        title: 'No matching settings',
        message: 'Try a different section, key, or description query.',
        actionLabel: 'Clear search',
        onAction: clearSettingsSearch,
      });
      noMatchesEl.setAttribute('data-settings-search-empty', '1');
      noMatchesEl.hidden = true;
      const sectionsHost = host.el('div', { class: 'w-settings-panel' });
      const addSecBtn = mkSettingsBtn(host, '+ Add Section', { 'data-action': 'add-config-section' }, () => {
        openTextPromptPopup(host, {
          title: 'Add Configuration Section',
          label: 'Section Name',
          placeholder: 'e.g. models, skills, swarm',
          hint: 'Creates a new top-level [section] table in the draft configuration.',
          confirmLabel: 'Add Section',
          anchor: addSecBtn,
          validate: (val) => {
            if (!val) return 'Enter a section name.';
            if (/\s/.test(val)) return 'Section name cannot contain spaces.';
            if (val in draftConfig) return `Section '${val}' already exists.`;
            return null;
          },
          onConfirm: (sec) => {
            draftConfig[sec] = {};
            expandedNodes.add(sec);
            if (settingsSearchQuery.trim()) searchExpandOverrides.set(sec, true);
            dirty = true;
            structuredPanelDirty = true;
            renderView();
          },
        });
      });
      const addRow = createToolbar([addSecBtn], [], { ariaLabel: 'Add configuration section' });
      panel.append(toolbarEl, skeletonEl, emptyStateEl, noMatchesEl, sectionsHost, addRow);
      structuredRefs = { toolbarEl, searchInput, searchClearBtn, searchMetaEl, skeletonEl, emptyStateEl, noMatchesEl, sectionsHost, addRow, renderedNodes: [] };
    }

    const showSkeleton = loading && !loaded && !skeletonTimedOut;
    structuredRefs.skeletonEl.hidden = !showSkeleton;
    structuredRefs.sectionsHost.hidden = showSkeleton;
    structuredRefs.addRow.hidden = showSkeleton || (loading && !loaded);
    if (showSkeleton) {
      structuredRefs.toolbarEl.hidden = true;
      structuredRefs.emptyStateEl.hidden = true;
      structuredRefs.noMatchesEl.hidden = true;
      return;
    }

    const schemaList = Array.isArray(loaded?.schema) ? loaded.schema : [];
    const schemaBySection = new Map<string, ConfigSectionSchema>();
    const topSections: string[] = [];
    for (const s of schemaList) {
      schemaBySection.set(s.section, s);
      if (!s.section.includes('.') && !topSections.includes(s.section)) topSections.push(s.section);
    }
    for (const k of Object.keys(draftConfig)) if (!topSections.includes(k)) topSections.push(k);

    const q = settingsSearchQuery.trim().toLowerCase();
    const hasQuery = Boolean(q);
    const nodes = topSections.map((secKey) => buildSectionTreeNode([secKey], q, draftConfig, schemaList, schemaBySection));
    structuredRefs.renderedNodes = nodes;

    const hasSections = nodes.length > 0;
    const matchedNodes = nodes.filter((n) => n.anyMatch);
    structuredRefs.toolbarEl.hidden = !hasSections;
    if (!hasSections) {
      if (configError) {
        structuredRefs.emptyStateEl.config = {
          state: 'error',
          title: 'Unable to load configuration',
          message: configError,
          actionLabel: 'Retry',
          onAction: () => {
            void fetchConfig();
          },
        };
      } else if (loading && skeletonTimedOut) {
        structuredRefs.emptyStateEl.config = {
          state: 'empty',
          title: 'Syncing configuration',
          message: 'Waiting for full configuration schema from server.',
          actionLabel: 'Retry',
          onAction: () => {
            void fetchConfig();
          },
        };
      } else {
        structuredRefs.emptyStateEl.config = {
          state: 'empty',
          title: 'No configuration keys loaded',
          message: 'Reload config or add a section below.',
          actionLabel: 'Reload',
          onAction: () => {
            void fetchConfig();
          },
        };
      }
    }
    structuredRefs.emptyStateEl.hidden = hasSections;
    structuredRefs.noMatchesEl.hidden = !hasSections || !hasQuery || matchedNodes.length > 0;
    structuredRefs.searchClearBtn.hidden = !settingsSearchQuery;
    if (structuredRefs.searchInput.value !== settingsSearchQuery) structuredRefs.searchInput.value = settingsSearchQuery;
    const totalMatches = matchedNodes.reduce((acc, n) => acc + n.matchCount, 0);
    structuredRefs.searchMetaEl.textContent = hasQuery ? `${totalMatches} match${totalMatches === 1 ? '' : 'es'}` : `${nodes.length} sections`;

    const batchForceSync = forceFieldSync || pendingForceSync;
    pendingForceSync = batchForceSync;
    clearStructuredBatch();
    const pendingBodies: PendingSectionBody[] = [];
    reconcileKeyed<HTMLElement>(
      structuredRefs.sectionsHost,
      nodes.map((node) => ({
        key: node.path,
        create: () => host.el('section', {}),
        update: (card) => patchSectionNode(card, node, hasQuery, pendingBodies, batchForceSync),
      })),
    );
    cachedDevSchemaChk = structuredRefs.sectionsHost.querySelector<HTMLInputElement>(
      '[data-config-field="ui.developer_mode"]',
    );
    cachedConstructionSchemaChk = structuredRefs.sectionsHost.querySelector<HTMLInputElement>(
      '[data-config-field="ui.construction_mode"]',
    );
    if (pendingBodies.length > 0) {
      const gen = structuredBatchGen;
      let idx = 0;
      const markAborted = (): void => {
        if (gen === structuredBatchGen && idx < pendingBodies.length) {
          structuredPanelDirty = true;
          if (pendingBodies.slice(idx).some((item) => item.forceSync)) {
            forceFieldSync = true;
            pendingForceSync = true;
          }
        }
      };
      const pump = (): void => {
        structuredBatchTimer = null;
        if (gen !== structuredBatchGen) return;
        if (!root.isConnected || mode !== 'structured') {
          markAborted();
          return;
        }
        const end = Math.min(idx + 3, pendingBodies.length);
        for (; idx < end; idx++) {
          const item = pendingBodies[idx];
          if (!item.refs.bodyHydrated || item.forceSync) {
            patchSectionBody(item.refs, item.node, false, pendingBodies, item.forceSync);
          }
        }
        if (idx < pendingBodies.length && typeof window !== 'undefined') {
          structuredBatchTimer = window.setTimeout(pump, 0);
        } else {
          pendingForceSync = false;
        }
      };
      if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') {
        structuredBatchRaf = window.requestAnimationFrame(() => {
          structuredBatchRaf = null;
          if (gen !== structuredBatchGen) return;
          if (!root.isConnected || mode !== 'structured') {
            markAborted();
            return;
          }
          structuredBatchTimer = window.setTimeout(pump, 0);
        });
      } else {
        pump();
      }
    } else {
      pendingForceSync = false;
    }
    structuredPanelDirty = false;
    forceFieldSync = false;
  }

  const resolvedPlugins = (): PluginRecordRow[] => {
    const st = host.state();
    const statusMap = st.plugin_statuses || {};
    return (pluginsData ?? st.plugins ?? []).map((p) => {
      const live = statusMap[p.name];
      return live ? { ...p, runtime: live } : p;
    });
  };

  type PluginsCtrl = ReturnType<typeof createPluginsTabController>;
  type GraphCtrl = ReturnType<typeof createGraphTabController>;
  let inspectorCtrl: InspectorTabController | null = null;
  let inspectorCtrlLoading: Promise<InspectorTabController> | null = null;
  let pluginsCtrl: PluginsCtrl | null = null;
  let pluginsCtrlLoading: Promise<PluginsCtrl> | null = null;
  let graphCtrl: GraphCtrl | null = null;
  let graphCtrlLoading: Promise<GraphCtrl> | null = null;
  const bufferedStoreEvents: InspectStoreEvent[] = [];
  const bufferedTraceEntries: InspectTraceEntry[] = [];

  const ensureInspectorCtrl = (): Promise<InspectorTabController> => {
    if (inspectorCtrl) return Promise.resolve(inspectorCtrl);
    if (!inspectorCtrlLoading) {
      const url = '/widgets/settings/inspector_tab.js';
      inspectorCtrlLoading = (
        import(url) as Promise<{ createInspectorTabController: typeof createInspectorTabController }>
      )
        .then((mod) => {
          const ctrl = mod.createInspectorTabController({
            host,
            onRenderView: () => renderView(),
          });
          inspectorCtrl = ctrl;
          for (const ev of bufferedStoreEvents.splice(0)) ctrl.pushStoreEvent(ev);
          for (const tr of bufferedTraceEntries.splice(0)) ctrl.pushTraceEntry(tr);
          return ctrl;
        })
        .catch((err) => {
          inspectorCtrlLoading = null;
          throw err;
        });
    }
    return inspectorCtrlLoading;
  };

  const ensurePluginsCtrl = (): Promise<PluginsCtrl> => {
    if (pluginsCtrl) return Promise.resolve(pluginsCtrl);
    if (!pluginsCtrlLoading) {
      const url = '/widgets/settings/plugins_tab.js';
      pluginsCtrlLoading = (
        import(url) as Promise<{ createPluginsTabController: typeof createPluginsTabController }>
      )
        .then((mod) => {
          const ctrl = mod.createPluginsTabController({
            host,
            getPlugins: resolvedPlugins,
            getSkillPaths: () => skillPathsData ?? host.state().skill_paths ?? [],
            getLockHeld: () => pluginHostLockHeld || Boolean(host.state().plugin_host_lock_held),
            getSelectedGraphNodeId: () => selectedGraphNodeId,
            setSelectedGraphNodeId: (id) => { selectedGraphNodeId = id; },
            getPendingPlugins: () => pendingPlugins,
            getPluginDraft: () => pluginDraft,
            setPluginDraft: (s) => { pluginDraft = s; },
            onSwitchMode: switchMode,
            onRefreshMeta: refreshPluginsAndSkillPaths,
            onBanner: (b) => { banner = b; },
            onRenderView: () => renderView(),
            onMarkMetaStale: () => { metaStale = true; },
            onTogglePlugin: togglePluginByName,
            onRestartPlugin: restartPluginByName,
            onRemovePlugin: removePluginByName,
          });
          pluginsCtrl = ctrl;
          return ctrl;
        })
        .catch((err) => {
          pluginsCtrlLoading = null;
          throw err;
        });
    }
    return pluginsCtrlLoading;
  };

  const ensureGraphCtrl = (): Promise<GraphCtrl> => {
    if (graphCtrl) return Promise.resolve(graphCtrl);
    if (!graphCtrlLoading) {
      const url = '/widgets/settings/graph_tab.js';
      graphCtrlLoading = (
        import(url) as Promise<{ createGraphTabController: typeof createGraphTabController }>
      )
        .then((mod) => {
          const ctrl = mod.createGraphTabController({
            host,
            getPlugins: resolvedPlugins,
            getGraph: () => pluginsGraphData,
            getSelectedNodeId: () => selectedGraphNodeId,
            setSelectedNodeId: (id) => { selectedGraphNodeId = id; },
            getFilterKind: () => graphFilterKind,
            setFilterKind: (k) => { graphFilterKind = k; },
            getSearchQuery: () => graphSearchQuery,
            setSearchQuery: (q) => { graphSearchQuery = q; },
            getPendingPlugins: () => pendingPlugins,
            onSwitchMode: switchMode,
            onRefreshMeta: refreshPluginsAndSkillPaths,
            onMarkPluginsDirty: () => { pluginsPanelDirty = true; },
            onRenderView: () => renderView(),
            onTogglePlugin: togglePluginByName,
            onToggleGroup: toggleGroupById,
            onSaveGroupConfig: saveGroupConfigById,
            onRunCheck: runContractCheck,
            onRestartPlugin: restartPluginByName,
            onRemovePlugin: removePluginByName,
          });
          graphCtrl = ctrl;
          return ctrl;
        })
        .catch((err) => {
          graphCtrlLoading = null;
          throw err;
        });
    }
    return graphCtrlLoading;
  };

  let rawRefs: { descEl: HTMLElement; fmtTabs: ImpTabsElement; ta: HTMLTextAreaElement } | null = null;
  function patchRawPanel(panel: HTMLElement): void {
    if (!rawRefs) {
      const descEl = host.el('span', { class: 'w-settings-desc' }, '');
      const fmtTabs = createTabs({
        variant: 'pills',
        items: [
          { id: 'toml', label: 'TOML' },
          { id: 'json', label: 'JSON' },
        ],
        activeId: rawFormat,
        ariaLabel: 'Raw config format',
        onSelect: (id: string) => {
          void switchRawFormat(id as RawFormat);
        },
      });
      fmtTabs.classList.add('w-settings-tabs');
      fmtTabs.querySelectorAll<HTMLButtonElement>('[role="tab"][data-tab-id]').forEach((tabBtn) => {
        const fmt = tabBtn.dataset.tabId || '';
        tabBtn.setAttribute('data-settings-raw-fmt', fmt);
        tabBtn.setAttribute('aria-pressed', fmt === rawFormat ? 'true' : 'false');
      });
      const rawBar = createToolbar([descEl], [fmtTabs], { ariaLabel: 'Raw configuration format' });
      rawBar.classList.add('w-settings-raw-bar');

      const rawField = createField({
        label: `Settings raw config (${rawFormat.toUpperCase()})`,
        type: 'textarea',
        rows: 16,
        value: rawText,
        onInput: (val) => {
          rawText = val;
          rawDirty = true;
          markDirty();
        },
      });
      rawField.classList.add('w-settings-sr-label', 'w-settings-raw-field');
      const ta = rawField.controlEl as HTMLTextAreaElement;
      ta.classList.add('w-settings-raw');
      ta.setAttribute('data-settings-raw', rawFormat);
      ta.setAttribute('aria-label', `Settings raw config (${rawFormat.toUpperCase()})`);
      ta.spellcheck = false;
      panel.append(rawBar, rawField);
      rawRefs = { descEl, fmtTabs, ta };
    }
    const nextDesc = `Edit configuration directly as ${rawFormat.toUpperCase()} (${loaded?.config_path || 'config.toml'}).`;
    if (rawRefs.descEl.textContent !== nextDesc) rawRefs.descEl.textContent = nextDesc;
    rawRefs.fmtTabs.setActive(rawFormat);
    rawRefs.fmtTabs.querySelectorAll<HTMLButtonElement>('[role="tab"][data-tab-id]').forEach((tabBtn) => {
      tabBtn.setAttribute('aria-pressed', tabBtn.dataset.tabId === rawFormat ? 'true' : 'false');
    });
    rawRefs.ta.setAttribute('data-settings-raw', rawFormat);
    rawRefs.ta.setAttribute('aria-label', `Settings raw config (${rawFormat.toUpperCase()})`);
    if ((document.activeElement !== rawRefs.ta || forceRawSync) && rawRefs.ta.value !== rawText) rawRefs.ta.value = rawText;
    forceRawSync = false;
  }

  let shellRefs: {
    pathBadge: HTMLElement;
    tabsEl: ImpTabsElement;
    hdrActions: HTMLElement;
    sourcesRow: HTMLElement;
    devRow: HTMLElement;
    devField: ImpFieldElement;
    quickFields: Array<{
      section: string;
      key: string;
      fallback: boolean;
      field: ImpFieldElement;
    }>;
    bannerHost: HTMLElement;
    structuredPanel: HTMLElement;
    pluginsPanel: HTMLElement;
    graphPanel: HTMLElement;
    inspectorPanel: HTMLElement;
    rawPanel: HTMLElement;
  } | null = null;

  function buildShell(): void {
    const hdr = host.el('div', { class: 'w-settings-hdr' });
    const pathBadge = host.el('span', { class: 'w-settings-path', 'data-settings-path': '1' }, 'Loading…');
    dirtyPill = createBadge('Unsaved changes', { variant: 'state', state: 'warn' });
    dirtyPill.setAttribute('data-settings-dirty', '1');
    dirtyPill.hidden = true;
    const tabsEl = createTabs({
      items: [
        { id: 'structured', label: 'General' },
        { id: 'plugins', label: 'Plugins & Skills' },
        { id: 'graph', label: 'Dependency Graph' },
        { id: 'inspector', label: 'Inspector' },
        { id: 'raw', label: 'Raw Config' },
      ],
      activeId: mode,
      ariaLabel: 'Settings view mode',
      onSelect: (id: string) => { void switchMode(id as EditorMode); },
    });
    tabsEl.classList.add('w-settings-tabs');
    tabsEl.querySelectorAll<HTMLButtonElement>('[role="tab"][data-tab-id]').forEach((tabBtn) => {
      tabBtn.setAttribute('data-settings-mode', tabBtn.dataset.tabId || '');
    });

    const reloadBtn = mkSettingsBtn(host, 'Reload', { 'data-action': 'settings-reload' }, () => {
      if (dirty || rawDirty) {
        openConfirmPopup(host, {
          title: 'Reload configuration from disk?',
          message: 'Reloading will discard your unsaved configuration edits.',
          confirmLabel: 'Discard & Reload',
          cancelLabel: 'Keep Editing',
          variant: 'danger',
          anchor: reloadBtn,
          onConfirm: async () => { await fetchConfig(); },
        });
        return;
      }
      void fetchConfig();
    });
    discardBtnEl = mkSettingsBtn(host, 'Discard', { 'data-action': 'settings-discard' }, () => {
      dirty = false;
      rawDirty = false;
      draftConfig = cloneJson(loaded?.config || {});
      rawText = rawFormat === 'json' ? `${JSON.stringify(draftConfig, null, 2)}\n` : loaded?.toml || renderTomlFromObject(draftConfig);
      banner = { kind: 'info', text: 'Discarded unsaved edits.' };
      structuredPanelDirty = true;
      forceFieldSync = true;
      forceRawSync = true;
      renderView();
    });
    discardBtnEl.hidden = true;

    const saveHost = mkSettingsBtn(host, 'Save config', { class: 'active', 'data-action': 'settings-save', disabled: 'disabled' }, () => {
      void saveConfig();
    });
    saveBtnEl = (saveHost.querySelector('button') || saveHost) as HTMLButtonElement;
    const hdrTop = host.el('div', { class: 'w-settings-hdr-top' });
    hdrTop.append(host.el('h1', { class: 'w-settings-h1' }, 'Settings'), pathBadge, dirtyPill);
    const onboardingBtn = mkSettingsBtn(host, 'Getting Started', { 'data-action': 'settings-onboarding' }, () => {
      window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: {} }));
    });
    const hdrActions = host.el('div', { class: 'w-settings-hdr-actions' });
    hdrActions.append(onboardingBtn, reloadBtn, discardBtnEl, saveHost);
    const hdrBar = host.el('div', { class: 'w-settings-hdr-bar' });
    hdrBar.append(tabsEl, hdrActions);
    hdr.append(hdrTop, hdrBar);

    const sourcesRow = host.el('div', { class: 'w-settings-sources', hidden: 'hidden' });
    const devRow = host.el('div', { class: 'w-settings-hdr', 'data-settings-devmode-row': '1' });
    const devTop = host.el('div', { class: 'w-settings-hdr-top' });
    const devField = createField({
      label: 'Developer Mode',
      type: 'checkbox',
      checked: false,
      onChange: () => {
        const next = devField.checked;
        ensureDraftPath(draftConfig, ['ui']).developer_mode = next;
        host.setDevMode(next);
        if (!dirty && !rawDirty && loaded?.writable) void saveConfig();
        else markDirty();
      },
    });
    devField.controlEl?.setAttribute('data-settings-devmode', '1');
    devTop.append(devField, host.el('span', { class: 'w-settings-desc' }, 'Enable developer-mode feedback shortcut (Mod+Shift+F) and diagnostic tools.'));

    interface ThemeOption {
      id: string;
      title: string;
      description?: string | null;
      mode?: string;
      href?: string | null;
    }
    let themeOptions: ThemeOption[] = [{ id: 'default', title: 'Default (Impromptu)', href: null }];
    const themeRow = host.el('div', {
      class: 'w-settings-hdr-top w-settings-theme-row',
      'data-settings-theme-row': '1',
    });
    const themeField = createField({
      label: 'Theme',
      type: 'select',
      options: [],
    });
    themeField.classList.add('w-settings-theme-field');
    const themeSel = themeField.controlEl as HTMLSelectElement;
    themeSel.classList.add('imp-select');
    themeSel.dataset.settingsThemeSelect = '1';
    themeSel.setAttribute('aria-label', 'Active UI theme');
    const themeDesc = host.el('span', { class: 'w-settings-desc', 'data-settings-theme-desc': '1' }, 'Built-in Impromptu light and dark design tokens.');
    const getActivePluginTheme = () =>
      (document.documentElement.getAttribute('data-theme-plugin') || 'default').trim() || 'default';
    const applyPluginTheme = (id: string | null, href: string | null) => {
      document.dispatchEvent(new CustomEvent('imp:theme-plugin', { detail: { id, href } }));
    };
    let lastThemeSelSig = '';
    const renderThemeSelect = (selectedId?: string) => {
      const want = (selectedId || getActivePluginTheme()).trim() || 'default';
      const sig = `${want}\0${themeOptions.map((o) => `${o.id}:${o.title}:${o.mode || ''}:${o.description || ''}`).join('|')}`;
      if (sig === lastThemeSelSig) return;
      lastThemeSelSig = sig;
      themeSel.replaceChildren();
      for (const opt of themeOptions) {
        const o = document.createElement('option');
        o.value = opt.id;
        o.textContent = opt.mode && opt.mode !== 'both' ? `${opt.title} (${opt.mode})` : opt.title;
        if (opt.id === want) o.selected = true;
        themeSel.appendChild(o);
      }
      const cur = themeOptions.find((t) => t.id === themeSel.value) || themeOptions[0];
      themeDesc.textContent = cur?.description || 'Plugin CSS token override loaded live without reload.';
    };
    const refreshThemes = async () => {
      try {
        const res = await host.api<{ active_theme?: string; themes?: ThemeOption[] }>('/api/themes');
        if (!res.ok || !res.data) return;
        const data = res.data;
        if (Array.isArray(data.themes) && data.themes.length) themeOptions = data.themes;
        const serverActive = typeof data.active_theme === 'string' && data.active_theme.trim() ? data.active_theme.trim() : 'default';
        const curLocal = getActivePluginTheme();
        const localValid = curLocal !== 'default' && themeOptions.some((t) => t.id === curLocal && t.href);
        if (curLocal !== 'default' && !localValid) {
          applyPluginTheme(null, null);
        }
        const effective = localValid ? curLocal : serverActive;
        const matched = themeOptions.find((t) => t.id === effective);
        if (matched && matched.id !== 'default' && matched.href && getActivePluginTheme() !== matched.id) {
          applyPluginTheme(matched.id, matched.href);
        }
        renderThemeSelect(matched ? effective : 'default');
      } catch {
        // Ignore transient theme discovery errors.
      }
    };
    themeSel.onchange = () => {
      const nextId = themeSel.value || 'default';
      const opt = themeOptions.find((t) => t.id === nextId);
      applyPluginTheme(nextId === 'default' ? null : nextId, opt?.href ?? null);
      renderThemeSelect(nextId);
      ensureDraftPath(draftConfig, ['ui']).theme = nextId === 'default' ? null : nextId;
      if (!dirty && !rawDirty && loaded?.writable) void saveConfig();
      else markDirty();
    };
    refreshThemesFn = refreshThemes;
    renderThemeSelect();
    if (loaded) void refreshThemes();
    themeRow.append(themeField, themeDesc);

    const quickRow = host.el('div', {
      class: 'w-settings-quick-toggles',
      'data-settings-runtime-toggles': '1',
    });
    const quickSpecs: Array<{
      section: string;
      key: string;
      label: string;
      fallback: boolean;
      title: string;
    }> = [
      {
        section: 'ui',
        key: 'construction_mode',
        label: 'Construction Mode',
        fallback: true,
        title: '[ui].construction_mode — enable staged UI construction choreography (default on)',
      },
      {
        section: 'ui',
        key: 'hot_reload',
        label: 'Hot Reload',
        fallback: true,
        title: '[ui].hot_reload — auto-reload frontend & binary changes (default on)',
      },
      {
        section: 'ui',
        key: 'allow_restart',
        label: 'Allow UI Restart',
        fallback: true,
        title: '[ui].allow_restart — allow in-UI server hot restart via POST /api/restart (default on)',
      },
      {
        section: 'upgrade',
        key: 'enabled',
        label: 'In-UI Upgrade',
        fallback: true,
        title: '[upgrade].enabled — enable in-UI update checks & upgrades (default on)',
      },
      {
        section: 'upgrade',
        key: 'allow_remote',
        label: 'Allow Remote Upgrade (non-loopback security opt-in)',
        fallback: false,
        title: '[upgrade].allow_remote — security opt-in for non-loopback upgrade/restart requests (default off)',
      },
    ];
    const quickFields = quickSpecs.map((spec) => {
      const f = createField({
        label: spec.label,
        type: 'checkbox',
        checked: spec.fallback,
        onChange: () => {
          const next = f.checked;
          ensureDraftPath(draftConfig, [spec.section])[spec.key] = next;
          const schemaChk = root.querySelector<HTMLInputElement>(
            `[data-config-field="${spec.section}.${spec.key}"]`,
          );
          if (schemaChk && schemaChk.checked !== next) schemaChk.checked = next;
          if (spec.section === 'ui' && spec.key === 'construction_mode') {
            setConstructionModeEnabled(next);
          }
          markDirty();
        },
      });
      f.title = spec.title;
      f.controlEl?.setAttribute('data-settings-quick-toggle', `${spec.section}.${spec.key}`);
      quickRow.appendChild(f);
      return { section: spec.section, key: spec.key, fallback: spec.fallback, field: f };
    });
    devRow.append(devTop, themeRow, quickRow);

    const bannerHost = host.el('div', { 'data-settings-banner-host': '1', hidden: 'hidden' });
    const scroll = host.el('div', { class: 'w-settings-scroll' });
    const structuredPanel = host.el('div', { class: 'w-settings-panel', 'data-settings-panel': 'structured' });
    const pluginsPanel = host.el('div', { class: 'w-settings-panel', 'data-settings-panel': 'plugins', hidden: 'hidden' });
    const graphPanel = host.el('div', { class: 'w-settings-panel', 'data-settings-panel': 'graph', hidden: 'hidden' });
    const inspectorPanel = host.el('div', { class: 'w-settings-panel', 'data-settings-panel': 'inspector', hidden: 'hidden' });
    const rawPanel = host.el('div', { class: 'w-settings-panel', 'data-settings-panel': 'raw', hidden: 'hidden' });
    scroll.append(structuredPanel, pluginsPanel, graphPanel, inspectorPanel, rawPanel);
    root.append(hdr, sourcesRow, devRow, bannerHost, scroll);
    shellRefs = { pathBadge, tabsEl, hdrActions, sourcesRow, devRow, devField, quickFields, bannerHost, structuredPanel, pluginsPanel, graphPanel, inspectorPanel, rawPanel };
  }

  function patchSourcesRow(): void {
    if (!shellRefs) return;
    const show = mode !== 'plugins' && mode !== 'graph' && mode !== 'inspector' && Boolean(loaded?.sources?.length || loaded?.runtime_summary);
    shellRefs.sourcesRow.hidden = !show;
    if (!show || !loaded) return;

    const stSkills = host.state()?.skills;
    const rs = loaded.runtime_summary || {};
    const liveSkillsCount = Array.isArray(stSkills) ? stSkills.length : typeof rs.skills_count === 'number' ? rs.skills_count : null;
    const stUpd = host.state()?.update_status;
    const sig = JSON.stringify({ s: loaded.sources || [], r: loaded.runtime_summary || {}, liveSkillsCount, upd: stUpd ? [stUpd.available, stUpd.latest, stUpd.status] : null });
    if (sig === lastSourcesSig) return;
    lastSourcesSig = sig;
    shellRefs.sourcesRow.innerHTML = '';
    const pluginRoots: string[] = [];
    for (const src of loaded.sources || []) {
      const isConfigFile = src.kind === 'config_file' || src.id === 'config_file';
      if (src.kind === 'plugins' && String(src.id || '').startsWith('plugin_root:')) {
        pluginRoots.push(shortenHomePath(src.path || String(src.id).replace(/^plugin_root:/, '')));
        continue;
      }
      const srcLabel = isConfigFile ? `Source: ${fileNameFromPath(src.path) || 'live_swarm.toml'}` : `${src.kind}: ${shortenHomePath(src.id)}`;
      const srcTitle = shortenHomePath(`${src.summary || ''}${src.path ? ` (${src.path})` : ''}`.trim());
      const srcChip = createBadge(`${srcLabel}${src.loaded ? '' : ' (not created)'}`, {
        variant: 'pill',
        title: srcTitle,
      });
      srcChip.classList.add('w-settings-chip');
      shellRefs.sourcesRow.appendChild(srcChip);
    }
    const sourcesHost = shellRefs.sourcesRow;
    const addSourceChip = (label: string, title?: string): void => {
      const chip = createBadge(label, { variant: 'pill', title });
      chip.classList.add('w-settings-chip');
      sourcesHost.appendChild(chip);
    };
    if (pluginRoots.length > 0) addSourceChip(`plugins: ${pluginRoots.length} root${pluginRoots.length === 1 ? '' : 's'}`, pluginRoots.join('\n'));
    if (typeof rs.models_count === 'number') addSourceChip(`models: ${rs.models_count}${rs.default_model ? ` (default ${String(rs.default_model)})` : ''}`);
    if (typeof liveSkillsCount === 'number') addSourceChip(`skills: ${liveSkillsCount}`);
    if (rs.auth_configured === true) addSourceChip('auth: enabled (runtime)');
    if (stUpd && (stUpd.available || stUpd.status === 'updating' || stUpd.status === 'restarting')) {
      const updBtn = createButton({
        label: stUpd.status === 'updating' ? 'Updating…' : stUpd.status === 'restarting' ? 'Restarting…' : `↑ Update: ${stUpd.latest || 'available'}`,
        variant: 'tonal',
        size: 'sm',
        className: 'w-settings-chip w-settings-update-chip',
        title: stUpd.summary || 'Open Update & Hot-Restart options',
        onClick: () => host.openUpdateDialog({ mode: 'inspect', anchor: updBtn }),
      });
      updBtn.dataset.settingsUpdateChip = '1';
      shellRefs.sourcesRow.appendChild(updBtn);
    }
  }

  function patchBanner(): void {
    if (!shellRefs) return;
    const sig = banner ? `${banner.kind}\0${banner.text}` : '';
    if (sig === lastBannerSig) return;
    lastBannerSig = sig;
    shellRefs.bannerHost.innerHTML = '';
    shellRefs.bannerHost.hidden = !banner;
    if (!banner) return;
    const bEl = createBanner({ tone: banner.kind === 'err' ? 'bad' : banner.kind === 'ok' ? 'ok' : 'info', message: banner.text });
    bEl.classList.add('w-settings-banner', banner.kind);
    bEl.setAttribute('data-settings-banner', banner.kind);
    shellRefs.bannerHost.appendChild(bEl);
  }

  function syncQuickRuntimeToggles(): void {
    const s = shellRefs;
    if (!s || mode !== 'structured') return;
    for (const qf of s.quickFields) {
      const rawVal = getDraftValAtPath(draftConfig, [qf.section, qf.key]);
      const val =
        qf.section === 'ui' && qf.key === 'construction_mode'
          ? (!dirty && !rawDirty) || typeof rawVal !== 'boolean'
            ? isConstructionModeEnabled()
            : rawVal
          : typeof rawVal === 'boolean'
            ? rawVal
            : qf.fallback;
      const chk = qf.field.controlEl as HTMLInputElement | null;
      if (chk && chk.checked !== val) chk.checked = val;
      if (qf.section === 'ui' && qf.key === 'construction_mode' && !dirty && !rawDirty) {
        const fieldChk = cachedConstructionSchemaChk?.isConnected ? cachedConstructionSchemaChk : null;
        if (fieldChk && fieldChk.checked !== val) fieldChk.checked = val;
      }
    }
  }

  function syncTopDevCheckbox(): void {
    const s = shellRefs;
    if (!s || mode !== 'structured') return;
    const devOn = host.isDevMode();
    const chk = s.devField.controlEl as HTMLInputElement | null;
    if (chk && chk.checked !== devOn) chk.checked = devOn;
    if (!dirty && !rawDirty) {
      const fieldChk = cachedDevSchemaChk?.isConnected ? cachedDevSchemaChk : null;
      if (fieldChk && fieldChk.checked !== devOn) fieldChk.checked = devOn;
    }
    syncQuickRuntimeToggles();
  }

  function renderView(): void {
    if (!shellRefs) buildShell();
    const s = shellRefs!;
    const isDirty = dirty || rawDirty;
    const pathText = loaded?.config_path
      ? `${shortenHomePath(loaded.config_path)}${loaded.exists ? '' : ' (new)'}`
      : loading
        ? skeletonTimedOut
          ? 'Syncing config…'
          : 'Loading…'
        : configError
          ? 'Config unavailable'
          : 'Runtime-only (no config_path)';
    if (s.pathBadge.textContent !== pathText) s.pathBadge.textContent = pathText;
    if (dirtyPill) dirtyPill.hidden = !isDirty;
    if (discardBtnEl) discardBtnEl.hidden = !isDirty;
    if (saveBtnEl) {
      const lbl = saveBtnEl.querySelector<HTMLElement>('.imp-btn-label');
      const saveTxt = saving ? 'Saving…' : 'Save config';
      if (lbl && lbl.textContent !== saveTxt) lbl.textContent = saveTxt;
      saveBtnEl.disabled = saving || loaded?.writable === false || !isDirty;
      saveBtnEl.title = loaded?.writable === false ? 'Config is read-only' : !isDirty ? 'No unsaved changes' : 'Save configuration changes to disk';
    }
    s.tabsEl.setActive(mode);
    const isConfigTab = mode === 'structured' || mode === 'raw';
    s.hdrActions.hidden = !isConfigTab && !isDirty;
    const showDev = mode === 'structured';
    s.devRow.hidden = !showDev;
    if (showDev) syncTopDevCheckbox();
    patchSourcesRow();
    patchBanner();

    const prevMode = s.structuredPanel.dataset.activeSettingsMode || '';
    s.structuredPanel.dataset.activeSettingsMode = mode;
    s.structuredPanel.hidden = mode !== 'structured';
    s.pluginsPanel.hidden = mode !== 'plugins';
    s.graphPanel.hidden = mode !== 'graph';
    s.inspectorPanel.hidden = mode !== 'inspector';
    s.rawPanel.hidden = mode !== 'raw';
    if (prevMode && prevMode !== mode) {
      const tablist = s.tabsEl.querySelector<HTMLElement>('.imp-tablist') || s.tabsEl;
      const activeTabBtn = tablist.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
      if (activeTabBtn && tablist.scrollWidth > tablist.clientWidth + 1) {
        const ensureTabVisible = (): void => {
          if (!activeTabBtn.isConnected || !tablist.isConnected) return;
          const lr = tablist.getBoundingClientRect();
          const tr = activeTabBtn.getBoundingClientRect();
          if (tr.right > lr.right) {
            tablist.scrollLeft += tr.right - lr.right + 8;
          } else if (tr.left < lr.left) {
            tablist.scrollLeft -= lr.left - tr.left + 8;
          }
        };
        ensureTabVisible();
        requestAnimationFrame(ensureTabVisible);
      }
      const activePanel = mode === 'structured' ? s.structuredPanel : mode === 'plugins' ? s.pluginsPanel : mode === 'graph' ? s.graphPanel : mode === 'inspector' ? s.inspectorPanel : s.rawPanel;
      animateEnter(activePanel, 'fade', { durationMs: 60 });
    }
    if (mode === 'structured' && structuredPanelDirty) patchStructuredPanel(s.structuredPanel);
    else if (mode === 'plugins' && pluginsPanelDirty) {
      if (pluginsCtrl) {
        pluginsCtrl.patch(s.pluginsPanel);
        pluginsPanelDirty = false;
      } else {
        void ensurePluginsCtrl()
          .then(() => {
            if (mode === 'plugins' && cachedRoots.get(activePaneKey) === root) renderView();
          })
          .catch(() => undefined);
      }
    } else if (mode === 'graph') {
      if (graphCtrl) graphCtrl.patch(s.graphPanel);
      else {
        void ensureGraphCtrl()
          .then(() => {
            if (mode === 'graph' && cachedRoots.get(activePaneKey) === root) renderView();
          })
          .catch(() => undefined);
      }
    } else if (mode === 'inspector') {
      if (inspectorCtrl) inspectorCtrl.patch(s.inspectorPanel);
      else {
        void ensureInspectorCtrl()
          .then(() => {
            if (mode === 'inspector' && cachedRoots.get(activePaneKey) === root) renderView();
          })
          .catch(() => undefined);
      }
    } else if (mode === 'raw') patchRawPanel(s.rawPanel);
  }

  const isTypingInSettingsInput = (): boolean => {
    const activeEl = document.activeElement;
    if (!activeEl || !root.contains(activeEl)) return false;
    if (activeEl.tagName === 'TEXTAREA') return true;
    if (activeEl.tagName === 'INPUT') {
      const ty = ((activeEl as HTMLInputElement).type || 'text').toLowerCase();
      return !['checkbox', 'radio', 'button', 'submit'].includes(ty);
    }
    return false;
  };

  let lastRefreshedMetaSig = '';
  let lastStateSkillsSig = '';
  let updateStatusDirty = false;
  cachedRefreshers.set(activePaneKey, () => {
    if (!shellRefs) {
      renderView();
      return;
    }
    syncTopDevCheckbox();
    if (mode === 'structured' && structuredRefs && (structuredPanelDirty || (!loading && !structuredRefs.skeletonEl.hidden))) {
      patchStructuredPanel(shellRefs.structuredPanel);
    }
    if (updateStatusDirty) {
      updateStatusDirty = false;
      patchSourcesRow();
    }
    if (mode === 'inspector') {
      inspectorCtrl?.flushDeferredTrace();
      return;
    }
    if (mode !== 'plugins' && mode !== 'graph') return;
    if (isTypingInSettingsInput()) return;
    const st = host.state();
    const nextSkillsSig = JSON.stringify(
      (st.skill_paths || []).map((sp) => [sp.id, sp.enabled, sp.skills_count, sp.version]),
    );
    const nextMetaSig = JSON.stringify({
      p: (st.plugins || []).map((p) => [p.name, p.enabled, Boolean(p.config_disabled), p.runtime?.state, p.version]),
      s: nextSkillsSig,
      l: st.plugin_host_lock_held ?? null,
    });
    if (nextMetaSig === lastRefreshedMetaSig && !pluginsPanelDirty) return;
    lastRefreshedMetaSig = nextMetaSig;
    let needsGraphRefresh = !pluginsGraphData;
    if (Array.isArray(st.plugins)) {
      const prevByName = new Map<string, PluginRecordRow>((pluginsData || []).map((p) => [p.name, p]));
      if (st.plugins.length !== prevByName.size) needsGraphRefresh = true;
      pluginsData = st.plugins.map((p) => {
        const prev = prevByName.get(p.name);
        if (!prev) {
          needsGraphRefresh = true;
          return p;
        }
        if (
          prev.enabled !== p.enabled ||
          Boolean(prev.config_disabled) !== Boolean(p.config_disabled) ||
          prev.version !== p.version ||
          prev.runtime?.state !== p.runtime?.state
        ) {
          needsGraphRefresh = true;
        }
        return { ...p, description: p.description || prev.description, details: p.details ?? prev.details ?? null, impact: p.impact ?? prev.impact ?? null };
      });
    }
    if (Array.isArray(st.skill_paths)) {
      const skillsStateChanged = nextSkillsSig !== lastStateSkillsSig;
      lastStateSkillsSig = nextSkillsSig;
      if (skillsStateChanged) needsGraphRefresh = true;
      const curSkillsSig = JSON.stringify(
        (skillPathsData || []).map((sp) => [sp.id, sp.enabled, sp.skills_count, sp.version]),
      );
      if (skillPathsData === null) {
        skillPathsData = st.skill_paths;
      } else if (skillsStateChanged && nextSkillsSig !== curSkillsSig) {
        if (Date.now() - skillPathsFetchedAt > 1500) {
          skillPathsData = st.skill_paths;
        } else {
          void refreshPluginsAndSkillPaths(true);
        }
      }
    }
    if (needsGraphRefresh) void refreshPluginsAndSkillPaths(true);
    if (typeof st.plugin_host_lock_held === 'boolean') pluginHostLockHeld = st.plugin_host_lock_held;
    pluginsPanelDirty = true;
    graphCtrl?.invalidate();
    renderView();
  });

  const onPluginStatus = (ev: Event): void => {
    if (cachedRoots.get(activePaneKey) !== root) {
      window.removeEventListener('imp-plugin-status', onPluginStatus);
      return;
    }
    const d = (ev as CustomEvent<{ statuses?: Record<string, PluginRuntimeStatus>; lock_held?: boolean }>).detail;
    if (!d) return;
    let lockChanged = false;
    if (typeof d.lock_held === 'boolean' && d.lock_held !== pluginHostLockHeld) {
      pluginHostLockHeld = d.lock_held;
      lockChanged = true;
    }
    let stateChanged = false;
    let runtimeChanged = false;
    if (pluginsData && d.statuses) {
      pluginsData = pluginsData.map((p) => {
        const live = d.statuses?.[p.name];
        if (!live) return p;
        if (live.state !== p.runtime?.state) stateChanged = true;
        if (
          live.state !== p.runtime?.state ||
          live.pid !== p.runtime?.pid ||
          live.last_error !== p.runtime?.last_error ||
          live.restarts !== p.runtime?.restarts
        ) {
          runtimeChanged = true;
        }
        return { ...p, runtime: live };
      });
      if (stateChanged && mode === 'graph') void refreshPluginsAndSkillPaths(true);
    }
    if (!lockChanged && !runtimeChanged) return;
    pluginsPanelDirty = true;
    graphCtrl?.invalidate();
    if ((mode === 'plugins' || mode === 'graph') && root.isConnected && !isTypingInSettingsInput()) renderView();
  };
  window.addEventListener('imp-plugin-status', onPluginStatus);

  const onDevSync = (): void => {
    if (cachedRoots.get(activePaneKey) !== root) {
      document.removeEventListener('imp:state', onDevSync);
      window.removeEventListener('imp-dev-mode-change', onDevSync);
      window.removeEventListener('imp-construction-mode-change', onDevSync);
      return;
    }
    if (!root.isConnected) return;
    syncTopDevCheckbox();
  };
  document.addEventListener('imp:state', onDevSync);
  window.addEventListener('imp-dev-mode-change', onDevSync);
  window.addEventListener('imp-construction-mode-change', onDevSync);

  const uptimeTimer = window.setInterval(() => {
    if (cachedRoots.get(activePaneKey) !== root) {
      window.clearInterval(uptimeTimer);
      return;
    }
    if ((mode !== 'plugins' && mode !== 'graph') || !root.isConnected) return;
    root.querySelectorAll<HTMLElement>('[data-plugin-uptime][data-started-at-ms]').forEach((el) => {
      const raw = Number(el.dataset.startedAtMs || '0');
      if (raw > 0) el.textContent = `up ${formatUptime(raw)}`;
    });
  }, 1000);

  const onInspectStoreEv = (ev: Event): void => {
    if (cachedRoots.get(activePaneKey) !== root) {
      window.removeEventListener('imp-store-event', onInspectStoreEv);
      return;
    }
    const detail = (ev as CustomEvent<InspectStoreEvent>).detail;
    if (!detail) return;
    if (inspectorCtrl) inspectorCtrl.pushStoreEvent(detail);
    else {
      bufferedStoreEvents.push(detail);
      if (bufferedStoreEvents.length > 200) bufferedStoreEvents.shift();
    }
  };
  const onInspectTraceEv = (ev: Event): void => {
    if (cachedRoots.get(activePaneKey) !== root) {
      window.removeEventListener('imp-trace-delta', onInspectTraceEv);
      return;
    }
    const detail = (ev as CustomEvent<InspectTraceEntry & { entries?: InspectTraceEntry[] }>).detail;
    if (!detail) return;
    const pushTrace = (item: InspectTraceEntry): void => {
      if (inspectorCtrl) inspectorCtrl.pushTraceEntry(item);
      else {
        bufferedTraceEntries.push(item);
        if (bufferedTraceEntries.length > 200) bufferedTraceEntries.shift();
      }
    };
    if (Array.isArray(detail.entries)) {
      for (const item of detail.entries) pushTrace(item);
    } else if (typeof detail.kind === 'string') {
      pushTrace(detail);
    }
  };
  window.addEventListener('imp-store-event', onInspectStoreEv);
  window.addEventListener('imp-trace-delta', onInspectTraceEv);

  const focusSettingsSection = (secRaw: string): void => {
    const sec = String(secRaw || '').trim();
    if (!sec) return;
    if (isInspectorTarget(sec)) {
      pendingFocusSection = '';
      mode = 'inspector';
      renderView();
      void Promise.all([loadInspectorTargetParser(), ensureInspectorCtrl()])
        .then(([parseFn, ctrl]) => {
          const inspTarget = parseFn(sec);
          if (inspTarget) ctrl.navigate(inspTarget.facet, inspTarget.query);
        })
        .catch(() => undefined);
      return;
    }
    if (loaded) pendingFocusSection = '';
    settingsSearchQuery = sec;
    searchExpandOverrides.clear();
    expandedNodes.add(sec);
    searchExpandOverrides.set(sec, true);
    if (mode !== 'structured') mode = 'structured';
    structuredPanelDirty = true;
    renderView();
    if (structuredRefs?.searchInput && structuredRefs.searchInput.value !== sec) structuredRefs.searchInput.value = sec;
    window.requestAnimationFrame(() => {
      const secEl = Array.from(root.querySelectorAll<HTMLElement>('[data-config-section]')).find((el) => el.dataset.configSection === sec);
      secEl?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    });
  };

  const onFocusSectionEv = (ev: Event): void => {
    if (cachedRoots.get(activePaneKey) !== root) {
      window.removeEventListener('imp-settings-focus-section', onFocusSectionEv);
      return;
    }
    const sec = (ev as CustomEvent<{ section?: string }>).detail?.section;
    if (sec) focusSettingsSection(sec);
  };
  window.addEventListener('imp-settings-focus-section', onFocusSectionEv);

  const onUpdateStatusEv = (): void => {
    if (cachedRoots.get(activePaneKey) !== root) {
      window.removeEventListener('imp-update-status', onUpdateStatusEv);
      return;
    }
    if (!root.isConnected) {
      updateStatusDirty = true;
      return;
    }
    updateStatusDirty = false;
    patchSourcesRow();
  };
  window.addEventListener('imp-update-status', onUpdateStatusEv);

  if (pendingFocusSection && isInspectorTarget(pendingFocusSection)) {
    focusSettingsSection(pendingFocusSection);
  }
  void fetchConfig().then(() => {
    if (pendingFocusSection && cachedRoots.get(activePaneKey) === root) focusSettingsSection(pendingFocusSection);
  });
}

export function registerSettingsFeature(host: SettingsHostAdapter): SettingsFeatureHandle {
  ensureSettingsStyles();
  if (!beforeUnloadBound && typeof window !== 'undefined') {
    beforeUnloadBound = true;
    window.addEventListener('beforeunload', (e: BeforeUnloadEvent) => {
      if (hasAnyDirtySettings()) {
        e.preventDefault();
        e.returnValue = '';
      }
    });
  }
  if (!registeredHosts.has(host)) {
    registeredHosts.add(host);
    scheduleIdleConfigPrefetch(host);
    host.registerWidget({
      kind: 'settings-btn',
      title: 'Settings',
      splitMenu: false,
      preserveDom: true,
      ariaLabel: 'Settings',
      render: (body, pane, ctx) => renderSettingsButton(host, body, pane, ctx),
    });
    host.registerWidget({
      kind: 'settings',
      title: 'Settings',
      splitMenu: true,
      preserveDom: true,
      render: (body, pane) => renderSettingsPane(host, body, pane),
    });
  }
  return {
    openSettingsLayout: (force = false) => openSettingsLayout(host, force),
    openSettingsSection: async (section: string) => {
      const clean = String(section || '').trim();
      pendingFocusSection = clean;
      const alreadyOpen = Boolean(document.querySelector('#stage [data-pane-kind="settings"]'));
      const ok = alreadyOpen ? true : await openSettingsLayout(host, true);
      if (clean) window.dispatchEvent(new CustomEvent('imp-settings-focus-section', { detail: { section: clean } }));
      return ok;
    },
    renderSettingsButton: (body, pane, ctx) => renderSettingsButton(host, body, pane, ctx),
    renderSettingsPane: (body, pane) => renderSettingsPane(host, body, pane),
    hasAnyDirtySettings,
  };
}
