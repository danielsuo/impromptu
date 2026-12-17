/**
 * @fileoverview Live server->UI construction pane (`ui-construct` widget).
 *
 * Receives real-time `imp-ui-construct` events (pushed from Store `ui.construct` via
 * `/api/events` SSE `event: ui_construct` and hydrated from durable `ui_construction` nodes),
 * opens/focuses a split pane on desktop (or foreground pane on mobile), and choreographs the
 * 4-stage visual build (`shell` -> `skeleton` -> `controls` -> `live`, plus `error` recovery)
 * before morphing in-place into a verified Tier-2 `mountViewSpec` widget.
 */

import {animateConstructionStage, animateEnter} from '@imp/motion';

/** Lifecycle stage emitted by the `ui_construct` tool. */
export type UiConstructStage = 'shell' | 'skeleton' | 'controls' | 'live' | 'error';

/** Single structural skeleton region rendered during `stage = 'skeleton'`. */
export interface UiConstructRegion {
  id: string;
  kind: 'kpi' | 'list' | 'table' | 'board' | 'chart' | 'detail';
  label?: string;
}

/** Single preview toolbar control rendered during `stage = 'controls'`. */
export interface UiConstructControl {
  id: string;
  label: string;
  door?: 'two_way' | 'one_way';
}

/** Snapshot payload persisted in Store and pushed over SSE `event: ui_construct`. */
export interface UiConstructSnapshot {
  session_id: string;
  stage: UiConstructStage;
  title?: string;
  status_text?: string;
  target?: 'split' | 'tab';
  agent?: string;
  regions?: UiConstructRegion[];
  controls?: UiConstructControl[];
  view_spec?: Record<string, unknown>;
  saved_path?: string;
  saved_widget_kind?: string;
  source_message_id?: string;
  updated_at?: number;
}

interface StoreConstructNode {
  id?: string;
  tags?: string[];
  deleted?: boolean;
  updated_at?: number;
  body?: unknown;
}

interface ConstructPaneRef {
  id?: string;
  title?: string;
  spec?: Record<string, unknown> | null;
}

/** Typed host adapter supplied by `runtime.ts` when registering `ui-construct`. */
export interface LiveConstructHost {
  el: (tag: string, attrs?: Record<string, string>, ...children: Array<Node | string | null | undefined>) => HTMLElement;
  registerWidget: (def: {
    kind: string;
    title?: string;
    preserveDom?: boolean;
    render: (el: HTMLElement, pane?: ConstructPaneRef) => void;
  }) => void;
  ensureSplitKind?: (kind: string, title?: string) => void;
  runCmd?: (payload: Record<string, unknown>) => Promise<unknown>;
  state?: () => {
    nodes?: StoreConstructNode[];
    ui_constructions?: StoreConstructNode[];
  };
}

interface ViewSpecModule {
  mountViewSpec: (
    container: HTMLElement,
    opts: { spec: Record<string, unknown>; tainted?: boolean },
  ) => { destroy?: () => void };
}

const STYLE_ID = 'imp-live-construct-styles';
const DISMISSED_STORAGE_KEY = 'imp_ui_construct_dismissed_v1';
const STAGE_ORDER: readonly UiConstructStage[] = ['shell', 'skeleton', 'controls', 'live'];

let boundHost: LiveConstructHost | null = null;
let activeSessionId: string | null = null;
const sessions = new Map<string, UiConstructSnapshot>();
const dismissedSessions = new Set<string>(loadDismissedSessions());
const mountedContainers = new Map<HTMLElement, string | null>();
const activeViewHandles = new WeakMap<HTMLElement, { key: string; handle: { destroy?: () => void } }>();
const renderedStages = new WeakMap<HTMLElement, string>();

function loadDismissedSessions(): string[] {
  try {
    if (typeof window === 'undefined' || !window.sessionStorage) return [];
    const raw = window.sessionStorage.getItem(DISMISSED_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === 'string' && x.length > 0) : [];
  } catch {
    return [];
  }
}

function persistDismissedSessions(): void {
  try {
    if (typeof window === 'undefined' || !window.sessionStorage) return;
    const list = Array.from(dismissedSessions).slice(-32);
    window.sessionStorage.setItem(DISMISSED_STORAGE_KEY, JSON.stringify(list));
  } catch {
    // Ignore storage quota/privacy restrictions.
  }
}

function imp(): LiveConstructHost {
  if (!boundHost) throw new Error('LiveConstructHost not initialized');
  return boundHost;
}

function ensureLiveConstructStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(STYLE_ID)) return;
  const st = document.createElement('style');
  st.id = STYLE_ID;
  st.textContent = `
    .imp-cb-root {
      display: flex;
      flex-direction: column;
      height: 100%;
      min-height: 0;
      gap: 10px;
      padding: 12px 14px;
      box-sizing: border-box;
      border-radius: var(--imp-r-md, 10px);
      background: var(--imp-surface-low, var(--bg));
      color: var(--fg);
      transition: background 220ms ease, border-color 220ms ease;
    }
    .imp-cb-root.is-blueprint {
      background-image: radial-gradient(color-mix(in oklch, var(--accent) 18%, transparent) 1px, transparent 1px);
      background-size: 16px 16px;
    }
    .imp-cb-hdr {
      display: flex;
      flex-direction: column;
      gap: 8px;
      padding: 9px 11px;
      border-radius: var(--imp-r-sm, 8px);
      border: 1px solid var(--bd);
      background: var(--surface);
    }
    .imp-cb-hdr-top {
      display: flex;
      align-items: center;
      gap: 8px;
      min-width: 0;
    }
    .imp-cb-root.is-live .imp-cb-hdr {
      padding: 8px 11px;
      background: var(--surface);
    }
    .imp-cb-dot {
      width: 8px;
      height: 8px;
      border-radius: 999px;
      background: var(--accent);
      box-shadow: 0 0 0 3px color-mix(in oklch, var(--accent) 22%, transparent);
      flex-shrink: 0;
      animation: imp-cb-pulse 1.3s ease-in-out infinite;
    }
    .imp-cb-root.is-live .imp-cb-dot {
      background: var(--ok);
      box-shadow: 0 0 0 3px color-mix(in oklch, var(--ok) 22%, transparent);
      animation: none;
    }
    .imp-cb-root.is-error .imp-cb-dot {
      background: var(--err);
      box-shadow: 0 0 0 3px color-mix(in oklch, var(--err) 22%, transparent);
      animation: none;
    }
    @keyframes imp-cb-pulse {
      0%, 100% { transform: scale(1); opacity: 1; }
      50% { transform: scale(1.25); opacity: 0.65; }
    }
    .imp-cb-title-wrap {
      display: flex;
      flex-direction: column;
      min-width: 0;
      flex: 1 1 auto;
      gap: 2px;
    }
    .imp-cb-title-row {
      display: flex;
      align-items: center;
      gap: 6px;
      min-width: 0;
    }
    .imp-cb-title {
      font-size: var(--imp-fs-sm, 13px);
      font-weight: 600;
      color: var(--fg);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .imp-cb-agent {
      font-size: var(--imp-fs-2xs, 11px);
      font-family: var(--mono, monospace);
      padding: 1px 7px;
      border-radius: 999px;
      background: var(--imp-accent-container);
      color: var(--imp-on-accent-container);
      flex-shrink: 0;
    }
    .imp-cb-status {
      font-size: var(--imp-fs-xs, 12px);
      color: var(--muted);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .imp-cb-steps {
      display: flex;
      align-items: center;
      flex-wrap: wrap;
      gap: 5px;
    }
    .imp-cb-step {
      font-size: 10px;
      font-weight: 600;
      letter-spacing: 0.03em;
      text-transform: uppercase;
      padding: 2px 8px;
      border-radius: 999px;
      border: 1px solid var(--bd);
      color: var(--muted);
      background: var(--soft);
      transition: background 180ms ease, color 180ms ease, border-color 180ms ease;
    }
    .imp-cb-step.is-done {
      border-color: color-mix(in oklch, var(--ok) 45%, transparent);
      background: var(--imp-ok-container);
      color: var(--imp-on-ok-container);
    }
    .imp-cb-step.is-active {
      border-color: color-mix(in oklch, var(--accent) 65%, transparent);
      background: var(--imp-accent-container);
      color: var(--imp-on-accent-container);
    }
    .imp-cb-hdr-actions {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      flex-shrink: 0;
    }
    .imp-cb-saved-pill {
      font-size: var(--imp-fs-2xs, 11px);
      font-family: var(--mono, monospace);
      padding: 2px 7px;
      border-radius: 999px;
      border: 1px solid color-mix(in oklch, var(--ok) 45%, transparent);
      background: var(--imp-ok-container);
      color: var(--imp-on-ok-container);
      max-width: 180px;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .imp-cb-save-btn {
      border: 1px solid var(--bd);
      background: var(--soft);
      color: var(--fg);
      cursor: pointer;
      height: 24px;
      padding: 0 9px;
      border-radius: 6px;
      font-size: var(--imp-fs-2xs, 11px);
      font-weight: 500;
      display: inline-flex;
      align-items: center;
      gap: 4px;
      flex-shrink: 0;
    }
    .imp-cb-save-btn:hover:not(:disabled) {
      background: var(--imp-state-hover);
      border-color: color-mix(in oklch, var(--accent) 55%, transparent);
    }
    .imp-cb-save-btn:disabled {
      opacity: 0.65;
      cursor: default;
    }
    .imp-cb-close {
      border: 0;
      background: transparent;
      color: var(--muted);
      cursor: pointer;
      width: 24px;
      height: 24px;
      border-radius: 6px;
      font-size: 15px;
      line-height: 1;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      flex-shrink: 0;
    }
    .imp-cb-close:hover {
      background: var(--imp-state-hover);
      color: var(--fg);
    }
    .imp-cb-controls {
      display: flex;
      align-items: center;
      flex-wrap: wrap;
      gap: 6px;
      padding: 7px 9px;
      border-radius: var(--imp-r-sm, 8px);
      border: 1px dashed color-mix(in oklch, var(--accent) 45%, transparent);
      background: var(--surface);
    }
    .imp-cb-ctrl-chip {
      display: inline-flex;
      align-items: center;
      gap: 5px;
      padding: 4px 10px;
      border-radius: 7px;
      font-size: var(--imp-fs-xs, 12px);
      font-weight: 500;
      border: 1px solid color-mix(in oklch, var(--accent) 48%, transparent);
      background: var(--imp-accent-container);
      color: var(--imp-on-accent-container);
    }
    .imp-cb-ctrl-chip.is-one-way {
      border-color: color-mix(in oklch, var(--warn) 55%, transparent);
      background: var(--imp-warn-container);
      color: var(--imp-on-warn-container);
    }
    .imp-cb-ctrl-dot {
      width: 6px;
      height: 6px;
      border-radius: 999px;
      background: var(--accent);
    }
    .imp-cb-ctrl-chip.is-one-way .imp-cb-ctrl-dot {
      background: var(--warn);
    }
    .imp-cb-canvas {
      flex: 1 1 auto;
      min-height: 0;
      overflow: auto;
      display: flex;
      flex-direction: column;
      gap: 10px;
    }
    .imp-cb-shell-card {
      flex: 1 1 auto;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: 8px;
      padding: 24px 16px;
      border-radius: var(--imp-r-md, 10px);
      border: 1.5px dashed color-mix(in oklch, var(--accent) 48%, transparent);
      background: color-mix(in oklch, var(--accent) 5%, var(--surface));
      text-align: center;
    }
    .imp-cb-shell-badge {
      font-size: 11px;
      font-weight: 600;
      letter-spacing: 0.06em;
      text-transform: uppercase;
      color: var(--accent);
    }
    .imp-cb-shell-note {
      font-size: var(--imp-fs-xs, 12px);
      color: var(--muted);
      max-width: 340px;
    }
    .imp-cb-regions {
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
      gap: 10px;
    }
    .imp-cb-region {
      display: flex;
      flex-direction: column;
      gap: 8px;
      padding: 10px 12px;
      border-radius: var(--imp-r-md, 10px);
      border: 1px solid var(--bd);
      background: var(--surface);
    }
    .imp-cb-region.is-wide {
      grid-column: 1 / -1;
    }
    .imp-cb-region-lbl {
      display: flex;
      align-items: center;
      justify-content: space-between;
      font-size: 11px;
      font-weight: 600;
      color: var(--muted);
      text-transform: uppercase;
      letter-spacing: 0.04em;
    }
    .imp-cb-shimmer {
      border-radius: 6px;
      background: linear-gradient(
        90deg,
        color-mix(in oklch, var(--fg) 8%, transparent) 25%,
        color-mix(in oklch, var(--accent) 18%, transparent) 50%,
        color-mix(in oklch, var(--fg) 8%, transparent) 75%
      );
      background-size: 220% 100%;
      animation: imp-cb-shimmer 1.35s ease-in-out infinite;
    }
    @keyframes imp-cb-shimmer {
      0% { background-position: 200% 0; }
      100% { background-position: -200% 0; }
    }
    .imp-cb-skel-kpi { display: grid; grid-template-columns: repeat(3, 1fr); gap: 8px; }
    .imp-cb-skel-kpi-box { height: 42px; }
    .imp-cb-skel-row { display: flex; align-items: center; gap: 8px; }
    .imp-cb-skel-avatar { width: 22px; height: 22px; border-radius: 999px; flex-shrink: 0; }
    .imp-cb-skel-line { height: 11px; flex: 1; }
    .imp-cb-skel-line.is-short { max-width: 58%; }
    .imp-cb-skel-bars { display: flex; align-items: flex-end; gap: 6px; height: 64px; padding-top: 4px; }
    .imp-cb-skel-bar { flex: 1; border-radius: 4px 4px 0 0; }
    .imp-cb-live-host {
      flex: 1 1 auto;
      min-height: 0;
      overflow: auto;
    }
    .imp-cb-error-card {
      padding: 14px;
      border-radius: var(--imp-r-md, 10px);
      border: 1px solid color-mix(in oklch, var(--err) 45%, transparent);
      background: var(--imp-bad-container);
      display: flex;
      flex-direction: column;
      gap: 6px;
    }
    .imp-cb-error-title {
      font-size: var(--imp-fs-sm, 13px);
      font-weight: 600;
      color: var(--imp-on-bad-container);
    }
    .imp-cb-error-body {
      font-size: var(--imp-fs-xs, 12px);
      color: var(--fg);
      line-height: 1.45;
    }
    @media (max-width: 768px) {
      .imp-cb-root { padding: 8px 10px; gap: 8px; }
      .imp-cb-skel-kpi { grid-template-columns: repeat(2, 1fr); }
    }
    @media (prefers-reduced-motion: reduce) {
      .imp-cb-dot, .imp-cb-shimmer { animation: none; }
    }
  `;
  document.head.appendChild(st);
}

function buildRegionSkeleton(region: UiConstructRegion, idx: number): HTMLElement {
  const el = imp().el;
  const isWide = region.kind === 'list' || region.kind === 'table' || region.kind === 'board';
  const card = el('div', {
    class: `imp-cb-region${isWide ? ' is-wide' : ''}`,
    'data-construct-region': region.id,
    'data-construct-region-kind': region.kind,
  });
  card.appendChild(
    el(
      'div',
      { class: 'imp-cb-region-lbl' },
      el('span', {}, region.label || region.id),
      el('span', {}, region.kind),
    ),
  );
  if (region.kind === 'kpi') {
    const kpi = el('div', { class: 'imp-cb-skel-kpi' });
    for (let i = 0; i < 3; i++) kpi.appendChild(el('div', { class: 'imp-cb-shimmer imp-cb-skel-kpi-box' }));
    card.appendChild(kpi);
  } else if (region.kind === 'chart') {
    const bars = el('div', { class: 'imp-cb-skel-bars' });
    for (const pct of [38, 66, 52, 84, 61, 92, 48]) {
      const b = el('div', { class: 'imp-cb-shimmer imp-cb-skel-bar' });
      b.style.height = `${pct}%`;
      bars.appendChild(b);
    }
    card.appendChild(bars);
  } else {
    const count = region.kind === 'detail' ? 2 : 3;
    for (let i = 0; i < count; i++) {
      const row = el('div', { class: 'imp-cb-skel-row' });
      if (region.kind === 'list' || region.kind === 'board') {
        row.appendChild(el('div', { class: 'imp-cb-shimmer imp-cb-skel-avatar' }));
      }
      row.appendChild(el('div', { class: `imp-cb-shimmer imp-cb-skel-line${i === count - 1 ? ' is-short' : ''}` }));
      card.appendChild(row);
    }
  }
  void animateEnter(card, 'pop', { delayMs: idx * 45, durationMs: 160 });
  return card;
}

function extractPaneSessionId(pane?: ConstructPaneRef): string | null {
  const raw = pane?.spec?.session_id;
  return typeof raw === 'string' && raw.trim() ? raw.trim() : null;
}

function hydrateFromState(host: LiveConstructHost | null): boolean {
  if (!host || typeof host.state !== 'function') return false;
  const st = host.state();
  const candidates: StoreConstructNode[] = [];
  if (Array.isArray(st?.ui_constructions)) candidates.push(...st.ui_constructions);
  if (Array.isArray(st?.nodes)) candidates.push(...st.nodes);
  const persisted = candidates
    .filter((n) =>
      Boolean(
        n &&
          !n.deleted &&
          Array.isArray(n.tags) &&
          n.tags.includes('ui_construction') &&
          n.body &&
          typeof n.body === 'object',
      ),
    )
    .sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0));

  let changed = false;
  for (const node of persisted) {
    const snap = node.body as unknown as UiConstructSnapshot;
    if (!snap || typeof snap.session_id !== 'string' || !snap.session_id) continue;
    if (dismissedSessions.has(snap.session_id)) continue;
    const prev = sessions.get(snap.session_id);
    const prevTs = prev?.updated_at || 0;
    const nextTs = snap.updated_at || node.updated_at || 0;
    if (!prev || nextTs > prevTs || (nextTs === prevTs && prev.stage !== snap.stage)) {
      sessions.set(snap.session_id, snap);
      changed = true;
    }
  }

  if ((!activeSessionId || !sessions.has(activeSessionId)) && sessions.size > 0) {
    let newest: UiConstructSnapshot | null = null;
    for (const s of sessions.values()) {
      if (!newest || (s.updated_at || 0) > (newest.updated_at || 0)) newest = s;
    }
    if (newest && newest.session_id !== activeSessionId) {
      activeSessionId = newest.session_id;
      changed = true;
    }
  }
  return changed;
}

function resolveSnapshotForContainer(container: HTMLElement): UiConstructSnapshot | null {
  const boundId = mountedContainers.get(container) || null;
  if (boundId && !dismissedSessions.has(boundId)) {
    const bound = sessions.get(boundId);
    if (bound) return bound;
  }
  return activeSessionId ? sessions.get(activeSessionId) || null : null;
}

function savedFileLabel(savedPath: string): string {
  const parts = savedPath.split(/[/\\]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : savedPath;
}

async function saveConstructedWindow(
  snap: UiConstructSnapshot,
  btn: HTMLButtonElement,
): Promise<void> {
  if (!snap.view_spec || btn.disabled) return;
  const impWin = window as unknown as {
    IMP?: {
      api?: <T = Record<string, unknown>>(
        path: string,
        opts?: { method?: string; body?: unknown },
      ) => Promise<{ ok: boolean; status: number; data: T }>;
      toast?: (msg: string, kind?: string, ms?: number) => void;
    };
  };
  if (typeof impWin.IMP?.api !== 'function') return;
  btn.disabled = true;
  btn.textContent = 'Saving…';
  try {
    const title = (snap.title || (snap.view_spec.title as string) || 'Saved View').trim() || 'Saved View';
    const res = await impWin.IMP.api<{
      ok?: boolean;
      id?: string;
      window?: { id?: string };
      error?: string;
    }>('/api/windows', {
      method: 'POST',
      body: {
        title,
        panes: [{ kind: 'view-spec', title, spec: { view_spec: snap.view_spec } }],
        activate: false,
      },
    });
    const data = res.data || {};
    if (!res.ok || data.ok === false) {
      throw new Error(data.error || `HTTP ${res.status}`);
    }
    const winId = data.window?.id || data.id || '';
    if (winId) btn.dataset.savedWindowId = winId;
    btn.textContent = 'Saved ✓';
    impWin.IMP.toast?.(`Saved window "${title}"`, 'ok', 3000);
  } catch (err) {
    btn.disabled = false;
    btn.textContent = 'Save Window';
    btn.title = `Save failed: ${String(err)}`;
    impWin.IMP.toast?.(`Save Window failed: ${String(err)}`, 'err', 4000);
  }
}

function renderContainer(container: HTMLElement): void {
  ensureLiveConstructStyles();
  const snap = resolveSnapshotForContainer(container);
  const el = imp().el;
  if (!snap) {
    renderedStages.delete(container);
    container.innerHTML = '';
    const empty = el(
      'div',
      { class: 'imp-cb-root is-blueprint', 'data-ui-construct-stage': 'idle' },
      el(
        'div',
        { class: 'imp-cb-shell-card' },
        el('div', { class: 'imp-cb-shell-badge' }, 'Live UI Builder'),
        el('div', { class: 'imp-cb-shell-note' }, 'Waiting for an agent to start a live `ui_construct` session.'),
      ),
    );
    container.appendChild(empty);
    return;
  }

  const stageKey = `${snap.session_id}:${snap.stage}:${snap.updated_at || 0}:${snap.saved_path || ''}`;
  if (renderedStages.get(container) === stageKey && container.childElementCount > 0) return;
  renderedStages.set(container, stageKey);

  const prevLive = activeViewHandles.get(container);
  if (prevLive && (snap.stage !== 'live' || prevLive.key !== stageKey)) {
    try {
      prevLive.handle.destroy?.();
    } catch {
      // Ignore cleanup errors on stale view handles.
    }
    activeViewHandles.delete(container);
  }

  container.innerHTML = '';
  const isBlueprint = snap.stage === 'shell' || snap.stage === 'skeleton' || snap.stage === 'controls';
  const root = el('div', {
    class: `imp-cb-root${isBlueprint ? ' is-blueprint' : ''}${snap.stage === 'live' ? ' is-live' : ''}${snap.stage === 'error' ? ' is-error' : ''}`,
    'data-ui-construct-session': snap.session_id,
    'data-ui-construct-stage': snap.stage,
  });

  // Top live construction header (row 1: dot + title + actions; row 2: 4-stage stepper).
  const hdr = el('div', { class: 'imp-cb-hdr' });
  const hdrTop = el('div', { class: 'imp-cb-hdr-top' });
  hdrTop.appendChild(el('span', { class: 'imp-cb-dot', 'aria-hidden': 'true' }));
  const titleWrap = el('div', { class: 'imp-cb-title-wrap' });
  const titleRow = el('div', { class: 'imp-cb-title-row' });
  titleRow.appendChild(el('span', { class: 'imp-cb-title' }, snap.title || 'Constructing View'));
  if (snap.agent) {
    titleRow.appendChild(el('span', { class: 'imp-cb-agent' }, `@${snap.agent.replace(/^agent:/, '')}`));
  }
  titleWrap.appendChild(titleRow);
  if (snap.status_text) {
    titleWrap.appendChild(el('div', { class: 'imp-cb-status' }, snap.status_text));
  }
  hdrTop.appendChild(titleWrap);

  const hdrActions = el('div', { class: 'imp-cb-hdr-actions' });
  if (snap.stage === 'live' && snap.saved_path) {
    hdrActions.appendChild(
      el(
        'span',
        {
          class: 'imp-cb-saved-pill',
          title: `Saved to ${snap.saved_path}`,
          'data-construct-saved-path': snap.saved_path,
        },
        savedFileLabel(snap.saved_path),
      ),
    );
  }
  if (snap.stage === 'live' && snap.view_spec) {
    const saveBtn = el(
      'button',
      {
        type: 'button',
        class: 'imp-cb-save-btn',
        title: 'Save this live view as a reusable Workspace Window',
        'data-construct-save-window': '1',
      },
      'Save Window',
    ) as HTMLButtonElement;
    saveBtn.onclick = () => {
      void saveConstructedWindow(snap, saveBtn);
    };
    hdrActions.appendChild(saveBtn);
  }

  const closeBtn = el(
    'button',
    {
      type: 'button',
      class: 'imp-cb-close',
      title: 'Dismiss constructing pane',
      'aria-label': 'Dismiss constructing pane',
    },
    '×',
  );
  closeBtn.onclick = () => {
    dismissedSessions.add(snap.session_id);
    persistDismissedSessions();
    sessions.delete(snap.session_id);
    if (activeSessionId === snap.session_id) {
      activeSessionId = null;
      for (const s of sessions.values()) {
        if (!activeSessionId || (s.updated_at || 0) > (sessions.get(activeSessionId)?.updated_at || 0)) {
          activeSessionId = s.session_id;
        }
      }
    }
    const closePane = container.closest('.w-pane')?.querySelector<HTMLButtonElement>('[data-pane-act="close"]');
    if (closePane) {
      closePane.click();
    } else {
      renderContainer(container);
    }
  };
  hdrActions.appendChild(closeBtn);
  hdrTop.appendChild(hdrActions);
  hdr.appendChild(hdrTop);

  const steps = el('div', { class: 'imp-cb-steps', 'aria-label': 'Construction progress' });
  const curIdx = STAGE_ORDER.indexOf(snap.stage);
  for (let i = 0; i < STAGE_ORDER.length; i++) {
    const s = STAGE_ORDER[i];
    const cls =
      snap.stage === 'error'
        ? 'imp-cb-step'
        : i < curIdx || (snap.stage === 'live' && s === 'live')
          ? 'imp-cb-step is-done'
          : i === curIdx
            ? 'imp-cb-step is-active'
            : 'imp-cb-step';
    steps.appendChild(el('span', { class: cls, 'data-construct-step': s }, s));
  }
  hdr.appendChild(steps);
  root.appendChild(hdr);

  // Stage 3 (`controls`): affix interactive toolbar controls with semantic two-way / one-way rings.
  const ctrls = Array.isArray(snap.controls) ? snap.controls : [];
  if (ctrls.length > 0 && (snap.stage === 'controls' || snap.stage === 'skeleton')) {
    const ctrlBar = el('div', { class: 'imp-cb-controls', 'data-construct-controls': '1' });
    ctrls.forEach((c, i) => {
      const chip = el(
        'span',
        {
          class: `imp-cb-ctrl-chip${c.door === 'one_way' ? ' is-one-way' : ''}`,
          'data-construct-control': c.id,
          'data-door-class': c.door || 'two_way',
        },
        el('span', { class: 'imp-cb-ctrl-dot', 'aria-hidden': 'true' }),
        el('span', {}, c.label),
      );
      ctrlBar.appendChild(chip);
      if (snap.stage === 'controls') {
        void animateEnter(chip, 'pop', { delayMs: i * 40, durationMs: 150 });
      }
    });
    root.appendChild(ctrlBar);
    if (snap.stage === 'controls') {
      void animateConstructionStage(ctrlBar, 'controls', {
        door: ctrls.some((c) => c.door === 'one_way') ? 'one-way' : 'two-way',
      });
    }
  }

  const canvas = el('div', { class: 'imp-cb-canvas' });
  if (snap.stage === 'shell') {
    const shellCard = el(
      'div',
      { class: 'imp-cb-shell-card', 'data-construct-shell': '1' },
      el('div', { class: 'imp-cb-shell-badge' }, 'Stage 1 · Shell'),
      el('div', { class: 'imp-cb-shell-note' }, snap.status_text || 'Drafting live layout frame…'),
    );
    canvas.appendChild(shellCard);
    void animateConstructionStage(root, 'shell');
  } else if (snap.stage === 'skeleton' || snap.stage === 'controls') {
    const regions = Array.isArray(snap.regions) && snap.regions.length > 0
      ? snap.regions
      : [
          { id: 'overview', kind: 'kpi' as const, label: 'Summary' },
          { id: 'feed', kind: 'list' as const, label: 'Items' },
        ];
    const grid = el('div', { class: 'imp-cb-regions', 'data-construct-skeleton': '1' });
    regions.forEach((r, idx) => grid.appendChild(buildRegionSkeleton(r, idx)));
    canvas.appendChild(grid);
    void animateConstructionStage(grid, 'skeleton');
  } else if (snap.stage === 'live' && snap.view_spec) {
    const liveHost = el('div', { class: 'imp-cb-live-host', 'data-construct-live': '1' });
    canvas.appendChild(liveHost);
    const spec = snap.view_spec;
    void (import('/core/view_spec.js' as string) as Promise<ViewSpecModule>)
      .then((mod) => {
        if (!liveHost.isConnected) return;
        const handle = mod.mountViewSpec(liveHost, { spec });
        activeViewHandles.set(container, { key: stageKey, handle });
        void animateConstructionStage(liveHost, 'live');
      })
      .catch((err) => {
        if (!liveHost.isConnected) return;
        liveHost.textContent = `Unable to mount live ViewSpec: ${String(err)}`;
      });
  } else if (snap.stage === 'error') {
    const errCard = el(
      'div',
      { class: 'imp-cb-error-card', 'data-construct-error': '1' },
      el('div', { class: 'imp-cb-error-title' }, 'Construction paused'),
      el('div', { class: 'imp-cb-error-body' }, snap.status_text || 'The agent could not finish building this view.'),
    );
    canvas.appendChild(errCard);
    void animateEnter(errCard, 'fade', { durationMs: 160 });
  }

  root.appendChild(canvas);
  container.appendChild(root);
}

function rerenderAllMounted(): void {
  for (const el of Array.from(mountedContainers.keys())) {
    if (!el.isConnected) {
      mountedContainers.delete(el);
      continue;
    }
    renderContainer(el);
  }
}

let openingPanePromise: Promise<void> | null = null;
let listenersBound = false;

function openConstructPane(snap: UiConstructSnapshot): void {
  const runtime = imp();
  const title = snap.title || 'Live Builder';
  runtime.ensureSplitKind?.('ui-construct', title);
  const connected = Array.from(mountedContainers.entries()).filter(([el]) => el.isConnected);
  if (connected.length > 0) {
    const exact = connected.find(([, sid]) => sid === snap.session_id);
    if (!exact) {
      // Reuse the latest connected builder pane for a new live session.
      mountedContainers.set(connected[connected.length - 1][0], snap.session_id);
    }
    rerenderAllMounted();
    return;
  }
  if (!openingPanePromise && typeof runtime.runCmd === 'function') {
    const paneSpec = { session_id: snap.session_id };
    const cmdPayload: Record<string, unknown> =
      snap.target === 'tab'
        ? { cmd: 'new-window', name: title, pane_kind: 'ui-construct', pane_title: title, pane_spec: paneSpec }
        : {
            cmd: 'split-window',
            target: null,
            dir: 'horizontal',
            ratio: 0.48,
            pane_kind: 'ui-construct',
            pane_title: title,
            pane_spec: paneSpec,
          };
    openingPanePromise = Promise.resolve(runtime.runCmd(cmdPayload))
      .then(() => {
        rerenderAllMounted();
      })
      .catch(() => {})
      .finally(() => {
        openingPanePromise = null;
      });
  }
}

/** Handles one live or hydrated `ui_construct` snapshot payload. */
export function handleUiConstructSnapshot(snap: UiConstructSnapshot, opts?: { autoOpen?: boolean }): void {
  if (!snap || typeof snap.session_id !== 'string' || !snap.session_id) return;
  if (dismissedSessions.has(snap.session_id)) return;
  const prev = sessions.get(snap.session_id);
  const prevTs = prev?.updated_at || 0;
  const nextTs = snap.updated_at || 0;
  if (prev && nextTs > 0 && nextTs < prevTs) return;

  sessions.set(snap.session_id, snap);
  activeSessionId = snap.session_id;
  if (opts?.autoOpen !== false) {
    openConstructPane(snap);
  } else {
    rerenderAllMounted();
  }
}

/** Registers the `ui-construct` widget and binds `imp-ui-construct` SSE + Store hydration listeners. */
export function registerLiveConstructionBuilder(host: LiveConstructHost): void {
  boundHost = host;
  host.registerWidget({
    kind: 'ui-construct',
    title: 'Live Builder',
    preserveDom: true,
    render(el: HTMLElement, pane?: ConstructPaneRef) {
      hydrateFromState(boundHost);
      const paneSessionId = extractPaneSessionId(pane);
      if (!mountedContainers.has(el)) {
        mountedContainers.set(el, paneSessionId);
      }
      renderContainer(el);
    },
  });

  if (typeof window !== 'undefined') {
    if (!listenersBound) {
      listenersBound = true;
      window.addEventListener('imp-ui-construct', (ev: Event) => {
        const detail = (ev as CustomEvent<UiConstructSnapshot>).detail;
        if (detail) handleUiConstructSnapshot(detail, { autoOpen: true });
      });
      window.addEventListener('imp-store-state', () => {
        const hydrated = hydrateFromState(boundHost);
        const hasIdle = Array.from(mountedContainers.keys()).some(
          (el) => el.isConnected && Boolean(el.querySelector('[data-ui-construct-stage="idle"]')),
        );
        if (hydrated || hasIdle) {
          rerenderAllMounted();
        }
      });
    }

    hydrateFromState(host);
    rerenderAllMounted();
    // If a persisted `ui-construct` pane rendered before this async module loaded, re-mount it now.
    if (typeof document !== 'undefined' && document.querySelector('[data-pane-kind="ui-construct"]')) {
      (window as unknown as { TMUX_RERENDER?: () => void }).TMUX_RERENDER?.();
    }
  }
}
