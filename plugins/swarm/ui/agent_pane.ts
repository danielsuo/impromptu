// swarm.agent_detail — Collapsible Agent Detail side-pane host, single-controller dock & scoped L1 detail cache (specs/workbench.md).

import type { JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { movePaneElement } from '@imp/core/layout.js';
import { type ReadonlySignal, type Signal, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, JsonValue, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import type { AvatarStatus } from '@imp/components/avatar.js';
import type { BadgeTone } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { defineIcon } from '@imp/components/icon.js';
import type { AgentsApiClient } from './agent_crud.js';
import {
  type AgentDetailModel,
  type AgentDetailStatusLabel,
  type AgentDetailView,
  createAgentDetailView,
  normalizeAgentKey,
  projectAgentDetail,
  stripAgentId,
} from './agent_detail.js';
import { openAgentNavTarget } from './agent_detail_rows.js';
import { actorNodeKey, collectAgentDetailEdges } from './agent_sync.js';
import {
  SWARM_DETAIL_LRU_MAX,
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  cacheMatchesStore,
  createScopedLru,
  formatSwarmPartitionKey,
  getSharedOfflineCache,
  getSwarmWipeEpoch,
  isSwarmAuthBlocked,
  peekSwarmPage,
  peekSwarmSnap,
  putSwarmSnap,
  resolveSwarmPartition,
  syncClearFilterAction,
  watchSwarmCacheScope,
} from './channel_mute.js';
import {
  type AgentActiveThread,
  type AgentState,
  type ClassifiedAgent,
  type GraphMessage,
  ROLE_POOL_KEY_PREFIX,
  type RolePoolsSnapshot,
  normalizeUserHandle,
} from './graph.js';
import {
  type SwarmNetworkConnectionLike,
  type SwarmPrefetchTask,
  type SwarmPrefetcher,
  bindIntentPrefetch,
  createSwarmPrefetcher,
  getSwarmPrefetchPool,
} from './embed_pool.js';
import { SWARM_PREFETCH_FRESH_MS } from './mentions.js';
import {
  type SwarmRouteSnapshot,
  acquireSwarmBus,
  attachControlTooltip,
  makeIconEl,
  navigateSwarm,
  readRouteParam,
} from './message_body.js';
import { findRosterFocusTarget, parsePoolDetailKey, resolveRosterRow } from './role_pool.js';

export const SWARM_AGENT_DETAIL_KIND = 'swarm.agent_detail' as const;

export type AgentDetailLayoutMode = 'split' | 'drawer' | 'stack';
export type AgentsSurfaceMode = 'roster' | 'split' | 'detail';

export const SWARM_AGENT_DETAIL_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    agent: Object.freeze({ type: 'string', maxLength: 128 }),
    focus: Object.freeze({ type: 'string', maxLength: 128 }),
    human: Object.freeze({ type: 'string', maxLength: 128 }),
  }),
});

export const SWARM_AGENT_DETAIL_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_AGENT_DETAIL_KIND,
  title: 'Agent',
  description: 'Collapsible agent detail side pane docked beside the live Agents roster across desktop split, compact drawer, and mobile stack.',
  icon: 'bot',
  mode: 'module',
  entry: 'ui/dist/agent_pane.js',
  slot: 'main',
  order: 21,
  paramsSchema: SWARM_AGENT_DETAIL_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.select', 'state.read',
    ]),
    reads: Object.freeze(['*']),
  }),
});

/** Resolves the Agent Detail responsive band matching Workbench's 768/1120 px split breakpoints. */
export function resolveAgentDetailLayout(viewportWidth: number): AgentDetailLayoutMode {
  if (viewportWidth < 768) return 'stack';
  if (viewportWidth < 1120) return 'drawer';
  return 'split';
}

export interface AgentDetailIdentity {
  readonly id: string;
  readonly key: string;
  readonly isPool?: boolean | undefined;
  readonly isHuman?: boolean | undefined;
}

/** Resolves the roster `nodeId` matching an open agent detail without colliding `pool:<role>` and `agent:<role>`. */
export function resolveSelectedAgentNodeId(
  detail: AgentDetailIdentity | null,
  rosterAgents: readonly ClassifiedAgent[],
  poolRows: readonly ClassifiedAgent[],
): string | null {
  if (!detail || detail.isHuman) return null;
  if (detail.isPool) {
    const poolKey = detail.key.startsWith(ROLE_POOL_KEY_PREFIX)
      ? detail.key
      : `${ROLE_POOL_KEY_PREFIX}${detail.id}`;
    return resolveRosterRow(poolKey, rosterAgents, poolRows, actorNodeKey)?.nodeId ?? null;
  }
  const clean = stripAgentId(detail.id || detail.key);
  if (!clean) return null;
  return resolveRosterRow(`agent:${clean}`, rosterAgents, poolRows, actorNodeKey)?.nodeId ?? null;
}

/** Syncs `<imp-list>.selectedKeys` only when changed so live SSE ticks never repaint unchanged rows. */
export function syncRosterSelection(
  list: { selectedKeys: readonly string[] },
  selectedNodeId: string | null,
  visibleKeys: ReadonlySet<string>,
): void {
  const want = selectedNodeId && visibleKeys.has(selectedNodeId) ? selectedNodeId : null;
  const cur = list.selectedKeys;
  if (want === null) {
    if (cur.length > 0) list.selectedKeys = [];
  } else if (cur.length !== 1 || cur[0] !== want) {
    list.selectedKeys = [want];
  }
}

/** Restores keyboard focus to the originating roster control or matching agent/pool row after closing detail. */
export function scheduleRosterFocusRestore(
  wrap: HTMLElement,
  signal: AbortSignal,
  targetEl: HTMLElement | null,
  targetId: string,
): void {
  queueMicrotask(() => {
    if (signal.aborted || wrap.dataset['mode'] !== 'roster') return;
    if (targetEl && targetEl.isConnected && targetEl.offsetParent !== null) {
      targetEl.focus({ preventScroll: true });
      return;
    }
    if (targetId) {
      const row = findRosterFocusTarget(wrap, targetId);
      if (row && row.offsetParent !== null) row.focus({ preventScroll: true });
    }
  });
}

export interface AgentDetailHost {
  readonly element: HTMLElement;
  setTitle(agentId: string, isHuman?: boolean): void;
  setDocked?(docked: boolean): void;
}

interface AgentDetailSource {
  onClose(): void;
  release(host: AgentDetailHost | null): void;
}

export interface AgentDetailDock {
  readonly host: Signal<AgentDetailHost | null>;
  attachHost(host: AgentDetailHost, sig: AbortSignal): void;
  attachSource(source: AgentDetailSource, sig: AbortSignal): void;
  requestClose(): boolean;
}

const docks = new WeakMap<object, AgentDetailDock>();

/** Returns the shell-scoped (or document-scoped) dock linking `swarm.agents` to `swarm.agent_detail`. */
export function acquireAgentDetailDock(el: HTMLElement): AgentDetailDock {
  const scope: object = el.closest('[data-widget="workbench.shell"]') ?? el.ownerDocument;
  let dock = docks.get(scope);
  if (!dock) {
    const host = signal<AgentDetailHost | null>(null);
    let source: AgentDetailSource | null = null;
    dock = {
      host,
      attachHost(next, sig) {
        if (sig.aborted) return;
        const prev = host.peek();
        if (prev && prev !== next) source?.release(prev);
        host.value = next;
        sig.addEventListener('abort', () => {
          if (host.peek() !== next) return;
          source?.release(next);
          host.value = null;
        }, { once: true });
      },
      attachSource(next, sig) {
        if (sig.aborted) return;
        source = next;
        sig.addEventListener('abort', () => {
          if (source !== next) return;
          next.release(host.peek());
          source = null;
        }, { once: true });
      },
      requestClose() {
        if (!source) return false;
        source.onClose();
        return true;
      },
    };
    docks.set(scope, dock);
  }
  return dock;
}

export interface AgentDetailDockControllerOptions {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly detailEl: HTMLElement;
  readonly overlays: readonly HTMLElement[];
  readonly signal: AbortSignal;
  readonly onClose: () => void;
}

export interface AgentDetailDockSyncInput {
  readonly detail: AgentDetailIdentity | null;
  readonly humanRequested: string;
  readonly hasAgentParam: boolean;
  readonly mobile: boolean;
  readonly activeView: string;
}

export interface AgentDetailDockSyncResult {
  readonly mode: AgentsSurfaceMode;
  readonly keepRoster: boolean;
  readonly docked: boolean;
  readonly justClosed: boolean;
  readonly restoreFocus: boolean;
  readonly lastAgentId: string;
}

function moveIfNeeded(parent: HTMLElement, el: HTMLElement): void {
  if (el.parentElement !== parent) movePaneElement(parent, el);
}

/** Coordinates single-controller docking, mobile `<dialog>` placement, breadcrumbs, and close-focus tracking. */
export function createAgentDetailDockController(opts: AgentDetailDockControllerOptions): {
  readonly dock: AgentDetailDock;
  sync(input: AgentDetailDockSyncInput): AgentDetailDockSyncResult;
  visibleHost(): HTMLElement;
} {
  const { doc, wrap, detailEl, overlays, signal: sig, onClose } = opts;
  const dock = acquireAgentDetailDock(wrap);
  let wasOpen = false;
  let lastWasHuman = false;
  let lastAgentId = '';
  let releasedWithFocus = false;
  let lastCrumbSig = '';

  const moveOverlays = (parent: HTMLElement): void => {
    for (const ov of overlays) moveIfNeeded(parent, ov);
  };
  const returnHome = (hide: boolean): void => {
    moveIfNeeded(wrap, detailEl);
    moveOverlays(wrap);
    if (hide) detailEl.hidden = true;
  };
  const hasDetailFocus = (host: AgentDetailHost | null, includeBody: boolean): boolean => {
    const ae = doc.activeElement;
    if (!ae) return false;
    return detailEl.contains(ae)
      || Boolean(host && host.element.contains(ae))
      || (includeBody && ae === doc.body);
  };
  const emitCrumb = (agentId: string, agentKey: string, humanReq = ''): void => {
    const cleanId = agentId.trim();
    const sigKey = cleanId ? `${cleanId}\0${agentKey}\0${humanReq}` : '';
    if (sigKey === lastCrumbSig) return;
    lastCrumbSig = sigKey;
    const reqClean = humanReq
      ? (normalizeUserHandle(humanReq) || humanReq.replace(/^@+/, '').replace(/^human:/i, '').trim())
      : '';
    const keys = humanReq
      ? [agentKey, `human:${cleanId}`, reqClean ? `human:${reqClean}` : ''].filter(Boolean)
      : [cleanId, agentKey, `@${cleanId}`].filter(Boolean);
    wrap.dispatchEvent(new CustomEvent('imp-workbench-detail', {
      bubbles: true,
      detail: cleanId
        ? {
            view: 'agents',
            keys,
            ...(humanReq ? { rootLabel: 'Profile', rootTitle: 'previous view' } : {}),
            segments: [{ label: `@${cleanId}` }],
          }
        : { view: 'agents', segments: [] },
    }));
  };

  dock.attachSource({
    onClose,
    release(host) {
      if (wasOpen && hasDetailFocus(host, false)) releasedWithFocus = true;
      returnHome(true);
      host?.setDocked?.(false);
    },
  }, sig);

  return {
    dock,
    visibleHost() {
      return wrap.clientWidth > 0 ? wrap : (dock.host.peek()?.element ?? wrap);
    },
    sync(input) {
      const host = dock.host.value;
      const { detail, humanRequested, hasAgentParam, mobile, activeView } = input;
      if (!detail) {
        const justClosed = wasOpen;
        const restoreFocus = justClosed && !lastWasHuman && activeView === 'agents'
          && (releasedWithFocus || hasDetailFocus(host, true));
        wasOpen = false;
        lastWasHuman = false;
        releasedWithFocus = false;
        returnHome(true);
        host?.setDocked?.(false);
        emitCrumb('', '');
        return { mode: 'roster', keepRoster: true, docked: false, justClosed, restoreFocus, lastAgentId };
      }

      wasOpen = true;
      const isHuman = Boolean(detail.isHuman || humanRequested);
      lastWasHuman = isHuman;
      if (!isHuman) {
        lastAgentId = detail.isPool
          ? (detail.key.startsWith(ROLE_POOL_KEY_PREFIX) ? detail.key : `${ROLE_POOL_KEY_PREFIX}${detail.id}`)
          : detail.id;
      }
      const shell = wrap.closest('[data-widget="workbench.shell"]');
      const slot = shell?.querySelector(`[data-widget-slot="${SWARM_AGENT_DETAIL_KIND}"]`) ?? null;
      const slotPending = Boolean(slot && (hasAgentParam || isHuman || !slot.closest('imp-pane')?.hasAttribute('hidden')));
      const wantDock = Boolean(host) || slotPending;

      let docked = false;
      if (wantDock && host) {
        releasedWithFocus = false;
        host.setDocked?.(true);
        moveIfNeeded(host.element, detailEl);
        moveOverlays(mobile ? host.element : wrap);
        detailEl.hidden = false;
        host.setTitle(detail.id, isHuman);
        docked = true;
      } else if (wantDock) {
        returnHome(true);
      } else {
        releasedWithFocus = false;
        returnHome(false);
        detailEl.hidden = false;
      }

      emitCrumb(detail.id, detail.key, humanRequested);
      const keepRoster = wantDock && !mobile;
      return {
        mode: keepRoster ? 'split' : 'detail',
        keepRoster,
        docked,
        justClosed: false,
        restoreFocus: false,
        lastAgentId,
      };
    },
  };
}

/** Creates the `swarm.agent_detail` widget factory hosting `swarm.agents`'s docked detail view. */
export function createSwarmAgentDetailFactory(): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineButton();
    defineIcon();
    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const dock = acquireAgentDetailDock(root);

    const wrap = doc.createElement('aside');
    wrap.className = 'swarm-agents swarm-agent-pane';
    wrap.tabIndex = -1;
    wrap.dataset['surface'] = SWARM_AGENT_DETAIL_KIND;
    wrap.dataset['open'] = 'true';
    wrap.setAttribute('aria-label', 'Agent details');

    const header = doc.createElement('header');
    header.className = 'swarm-thread-header';
    const titleEl = Object.assign(doc.createElement('h2'), {
      className: 'swarm-thread-title',
      textContent: 'Agent',
      title: 'Agent',
    });
    const closeBtn = Object.assign(doc.createElement('imp-button') as ImpButton, {
      className: 'swarm-thread-close',
      variant: 'ghost' as const,
      size: 'sm' as const,
      iconOnly: true,
    });
    closeBtn.dataset['action'] = 'close-agent-detail';
    closeBtn.setAttribute('aria-label', 'Close agent details');
    closeBtn.appendChild(makeIconEl(doc, 'x'));
    header.append(titleEl, closeBtn);
    wrap.appendChild(header);
    attachControlTooltip(doc, wrap, closeBtn, 'Close agent details', 'Escape');

    const setTitle = (agentId: string, isHuman = false): void => {
      const clean = isHuman
        ? (normalizeUserHandle(agentId) || agentId.trim().replace(/^@+/, '').replace(/^human:/i, '').trim())
        : stripAgentId(agentId);
      const label = clean ? `@${clean}` : (isHuman ? 'Profile' : 'Agent');
      if (titleEl.textContent !== label) {
        titleEl.textContent = label;
        titleEl.title = label;
      }
      const noun = isHuman ? 'Profile' : 'Agent details';
      wrap.setAttribute('aria-label', clean ? `${noun} for ${label}` : noun);
      closeBtn.setAttribute('aria-label', isHuman ? 'Close profile' : 'Close agent details');
    };
    const readReq = (p: Readonly<Record<string, unknown>>) => {
      const human = typeof p['human'] === 'string' ? p['human'].trim() : '';
      const raw = human || (typeof p['agent'] === 'string' && p['agent'].trim()
        ? p['agent'].trim()
        : (typeof p['focus'] === 'string' ? p['focus'].trim() : ''));
      const sid = typeof p['store_id'] === 'string' ? p['store_id'].trim() : '';
      const selfId = typeof p['selfId'] === 'string' ? p['selfId'].trim() : '';
      return { raw, isHuman: Boolean(human), sid, selfId };
    };
    const reqSig = signal(readReq(ctx.params.peek()));
    const unsubParams = ctx.params.subscribe((next) => {
      const r = readReq(next);
      const cur = reqSig.peek();
      if (r.raw !== cur.raw || r.isHuman !== cur.isHuman || r.sid !== cur.sid || r.selfId !== cur.selfId) reqSig.value = r;
    });
    sig.addEventListener('abort', unsubParams, { once: true });

    let docked = false;
    let preview: AgentDetailView | null = null;
    const clearPreview = (): void => {
      if (!preview) return;
      preview.reset();
      preview.element.hidden = true;
      if (preview.element.parentNode) preview.element.remove();
    };
    const closePane = (): void => {
      if (!dock.requestClose()) {
        navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', human: '', focus: '' });
      }
    };
    const syncPreview = (): void => {
      const r = reqSig.peek();
      if (r.raw) setTitle(r.isHuman ? r.raw : r.raw.replace(/^pool:/i, ''), r.isHuman);
      if (docked || !r.raw || isSwarmAuthBlocked(ctx.state.sync?.peek())) { clearPreview(); return; }
      const sid = r.sid || ctx.state.sync?.peek().storeId || 'default';
      const warm = peekCachedAgentDetail(getSharedOfflineCache(), sid, r.raw, r.isHuman, r.selfId);
      if (!warm) { clearPreview(); return; }
      if (!preview) {
        preview = createAgentDetailView(doc, sig, {
          onBack: closePane,
          onMessage: (id) => {
            const clean = stripAgentId(id);
            if (clean) void ctx.dispatch('workbench.omnibox.insert', { mention: clean });
          },
          onOpenModel: (m) => navigateSwarm(doc, bus, ctx, { view: 'quota', tab: 'models', q: m, agent: '', human: '' }),
          onOpenTarget: (t) => openAgentNavTarget(doc, bus, ctx, t, {
            onOpenAgent: (id) => navigateSwarm(doc, bus, ctx, { view: 'agents', agent: stripAgentId(id), human: '', focus: '' }),
            onOpenHuman: (h) => navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', human: normalizeUserHandle(h), focus: '' }),
          }),
          onOpenAgent: (id) => navigateSwarm(doc, bus, ctx, { view: 'agents', agent: stripAgentId(id), human: '', focus: '' }),
          onOpenHuman: (h) => navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', human: normalizeUserHandle(h), focus: '' }),
        });
        preview.element.dataset['preview'] = 'true';
      }
      if (preview.element.parentNode !== wrap) wrap.appendChild(preview.element);
      preview.element.hidden = false;
      preview.update(warm, Date.now(), true);
      setTitle(warm.id, Boolean(warm.isHuman));
    };
    const initReq = reqSig.peek();
    if (initReq.raw) setTitle(initReq.isHuman ? initReq.raw : initReq.raw.replace(/^pool:/i, ''), initReq.isHuman);

    const updateLayout = (): void => {
      const layout = resolveAgentDetailLayout(win?.innerWidth ?? 1280);
      const inShell = Boolean(root.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['layout'] = layout;
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      wrap.toggleAttribute('data-side', layout !== 'stack');
      header.hidden = inShell && layout === 'stack';
    };
    updateLayout();
    win?.addEventListener('resize', updateLayout, { passive: true, signal: sig });

    closeBtn.addEventListener('click', closePane, { signal: sig });

    root.replaceChildren(wrap);
    dock.attachHost({
      element: wrap,
      setTitle,
      setDocked(next) {
        docked = next;
        if (next) clearPreview();
      },
    }, sig);
    effect(() => { void reqSig.value; syncPreview(); }, { signal: sig, owner: ctx.owner });
    watchSwarmCacheScope({
      sync: ctx.state.sync,
      getStoreId: () => reqSig.value.sid,
      getViewer: () => reqSig.value.selfId,
      signal: sig,
      owner: ctx.owner,
      onWipe: (reason) => {
        clearPreview();
        if (reason === 'scope') syncPreview();
      },
    });
  };
}

export const mountSwarmAgentDetail: WidgetFactory = createSwarmAgentDetailFactory();

// Partitioned 8-item L1 Agent Detail LRU, instant roster-row header seeding & `snap:swarm_agents` SWR.

const AGENTS_SNAP_NAME = 'swarm_agents';
const AGENTS_SNAP_KEY = `snap:${AGENTS_SNAP_NAME}`;
const MAX_CACHED_ACTORS = 64;

const SEED_AVATAR: Readonly<Record<AgentState, AvatarStatus>> = {
  error: 'busy', throttled: 'busy', blocked: 'busy', stale: 'idle',
  working: 'online', idle: 'idle', offline: 'offline',
};

function seedBadge(state: AgentState): { readonly label: AgentDetailStatusLabel; readonly tone: BadgeTone } {
  if (state === 'working') return { label: 'Working', tone: 'ok' };
  if (state === 'error' || state === 'throttled') return { label: 'Needs attention', tone: 'danger' };
  if (state === 'blocked' || state === 'stale') return { label: 'Needs attention', tone: 'warn' };
  if (state === 'idle') return { label: 'Idle', tone: 'neutral' };
  return { label: 'Offline', tone: 'neutral' };
}

function isRec(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

interface AgentsSnapPayload {
  readonly actors: readonly NodeRecord[];
  readonly details: ReadonlyArray<readonly [string, AgentDetailModel]>;
  readonly viewer: string;
}

function isValidActorNode(v: unknown): v is NodeRecord {
  return isRec(v) && typeof v['id'] === 'string' && v['id'].length > 0
    && v['deleted'] !== true && Array.isArray(v['tags']) && isRec(v['body'])
    && typeof v['version'] === 'number' && typeof v['updated_at'] === 'number';
}

function isValidDetailModel(v: unknown): v is AgentDetailModel {
  return isRec(v) && v['kind'] === 'ready'
    && typeof v['key'] === 'string' && v['key'].length > 0
    && typeof v['id'] === 'string' && v['id'].length > 0
    && typeof v['state'] === 'string' && Object.hasOwn(SEED_AVATAR, v['state'])
    && typeof v['statusLabel'] === 'string' && typeof v['statusTone'] === 'string'
    && Array.isArray(v['workingOn']) && Array.isArray(v['activity']);
}

function parseAgentsSnap(raw: unknown): AgentsSnapPayload | null {
  if (!isRec(raw) || raw['v'] !== 1) return null;
  const actors = Array.isArray(raw['actors'])
    ? raw['actors'].filter(isValidActorNode).slice(0, MAX_CACHED_ACTORS)
    : [];
  const details: Array<readonly [string, AgentDetailModel]> = [];
  if (Array.isArray(raw['details'])) {
    for (const pair of raw['details']) {
      if (!Array.isArray(pair) || pair.length !== 2) continue;
      const [k, m] = pair;
      if (typeof k === 'string' && k && isValidDetailModel(m)) {
        details.push([k, m]);
      }
    }
  }
  const viewer = typeof raw['viewer'] === 'string' ? raw['viewer'].trim().toLowerCase() : '';
  return { actors, details: details.slice(-SWARM_DETAIL_LRU_MAX), viewer };
}

/** Canonical cache key separating `human:*`, `pool:*`, and `agent:*` detail entries. */
export function agentDetailCacheKey(requested: string, isHuman = false, isPool = false): string {
  const clean = requested.trim();
  if (!clean) return '';
  if (isHuman) {
    const h = normalizeUserHandle(clean) || clean.replace(/^@+/, '').replace(/^human:/i, '').trim().toLowerCase();
    return h ? `human:${h}` : '';
  }
  const poolRole = parsePoolDetailKey(clean);
  if (poolRole) return `${ROLE_POOL_KEY_PREFIX}${poolRole}`;
  if (isPool) return `${ROLE_POOL_KEY_PREFIX}${stripAgentId(clean).toLowerCase()}`;
  const k = normalizeAgentKey(clean) || stripAgentId(clean).toLowerCase();
  return k ? `agent:${k}` : '';
}

/** Synchronously peeks a single cached `AgentDetailModel` from `snap:swarm_agents` L1. */
export function peekCachedAgentDetail(
  cache: SwarmOfflineCacheLike | null | undefined,
  storeId: string | undefined,
  requested: string,
  isHuman = false,
  viewer?: string,
): AgentDetailModel | null {
  const key = agentDetailCacheKey(requested, isHuman);
  if (!key) return null;
  const snap = peekSwarmSnap(cache, AGENTS_SNAP_NAME, storeId, parseAgentsSnap);
  if (!snap) return null;
  const wantV = (viewer ?? '').trim().toLowerCase();
  if (wantV && snap.viewer && snap.viewer !== wantV) return null;
  const poolAlt = !isHuman && key.startsWith('agent:') ? `${ROLE_POOL_KEY_PREFIX}${key.slice(6)}` : '';
  let alt: AgentDetailModel | null = null;
  for (let i = snap.details.length - 1; i >= 0; i--) {
    const [k, m] = snap.details[i]!;
    if (k === key) return m;
    if (!alt && poolAlt && k === poolAlt) alt = m;
  }
  return alt;
}

/** Builds an instant frame-0 header-seeded `AgentDetailModel` from a live roster row. */
export function seedAgentDetailFromRow(row: ClassifiedAgent, activeThread?: AgentActiveThread): AgentDetailModel {
  const badge = seedBadge(row.state);
  const isPool = row.isPool === true;
  const role = row.role || (isPool ? row.id : '');
  const key = isPool ? `${ROLE_POOL_KEY_PREFIX}${role.toLowerCase()}` : (normalizeAgentKey(row.id) || row.id.toLowerCase());
  const attnTone = row.state === 'error' || row.state === 'throttled' ? 'danger' : 'warning';
  const attnText = row.attention
    ? (row.attentionReason
      ? (row.attentionReason.toLowerCase().startsWith(row.stateLabel.toLowerCase()) ? row.attentionReason : `${row.stateLabel} · ${row.attentionReason}`)
      : row.stateLabel)
    : '';
  return {
    kind: 'ready',
    key,
    id: row.id,
    state: row.state,
    statusLabel: badge.label,
    statusTone: badge.tone,
    avatarStatus: SEED_AVATAR[row.state],
    avatar: row.avatar,
    retired: false,
    historicalOnly: false,
    ...(isPool ? { isPool: true } : {}),
    ...(row.poolLifecycle ? { poolLifecycle: row.poolLifecycle } : {}),
    ...(row.poolCommand ? { poolCommand: row.poolCommand } : {}),
    ...(row.poolWritable !== undefined ? { poolWritable: row.poolWritable } : {}),
    ...(row.forkOf ? { forkOf: row.forkOf } : {}),
    role,
    model: row.model,
    host: row.host,
    workspace: '',
    cwd: '',
    cwdCompact: '',
    ...(activeThread ? { activeThread } : {}),
    lastSeenMs: row.lastActiveMs,
    attentionText: attnText,
    attentionTone: attnTone,
    workingOn: [],
    workingEmptyText: row.state === 'idle' ? 'Idle — no active tasks or pending reviews.' : 'No active tasks or pending reviews.',
    activity: [],
    bodyLoading: true,
  };
}

export interface AgentDetailCache {
  readonly size: number;
  readonly scopeSig: ReadonlySignal<string>;
  readonly authBlockedSig: ReadonlySignal<boolean>;
  keys(): string[];
  hasFresh(requested: string, opts?: { readonly isHuman?: boolean; readonly isPool?: boolean; readonly rev?: string; readonly nowMs?: number }): boolean;
  seedRow(row: ClassifiedAgent, activeThread?: AgentActiveThread): void;
  resolveActors(items: readonly NodeRecord[], completeness: string): readonly NodeRecord[];
  resolveDetail(inp: {
    readonly detail: AgentDetailModel | null;
    readonly loading: boolean;
    readonly requested: string;
    readonly isHuman: boolean;
    readonly deletes: ReadonlyMap<string, number>;
    readonly rosterAgents: readonly ClassifiedAgent[];
    readonly poolRows: readonly ClassifiedAgent[];
    readonly activeThreads: ReadonlyMap<string, AgentActiveThread>;
  }): AgentDetailModel | null;
  record(inp: {
    readonly actors: readonly NodeRecord[];
    readonly actorsComplete: boolean;
    readonly detail: AgentDetailModel | null;
    readonly detailLoading: boolean;
    readonly requested: string;
    readonly isHuman: boolean;
    readonly rev?: string;
    readonly nowMs?: number;
  }): void;
  wipe(): void;
}

/** Creates a partitioned 8-item L1 Agent Detail LRU backed by `snap:swarm_agents` `peekPage` SWR. */
export function createAgentDetailCache(opts: {
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'>;
  readonly getStoreId: () => string;
  readonly getViewer?: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly cache?: SwarmOfflineCacheLike | null;
  readonly max?: number;
  readonly onWipe?: () => void;
}): AgentDetailCache {
  const { ctx } = opts;
  const sig = ctx.signal;
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.cache !== undefined ? opts.cache : getSharedOfflineCache();
  const epochSig = signal(0);
  const authBlockedSig = computed(() => isSwarmAuthBlocked(ctx.state.sync?.value));
  const scopeSig = computed(() => {
    const s = ctx.state.sync?.value;
    const c = cacheOf();
    const sid = opts.getStoreId().trim() || s?.storeId?.trim() || 'default';
    const part = resolveSwarmPartition(c, sid, opts.getPartition?.());
    return `${formatSwarmPartitionKey(part, opts.getViewer?.())}\0${authBlockedSig.value ? 1 : 0}\0${epochSig.value}`;
  });

  let persistedInCache = false;
  const droppedKeys = new Set<string>();
  const freshMeta = new Map<string, { readonly rev: string; readonly at: number }>();
  let lastSnapSig = '';
  let lastActors: readonly NodeRecord[] = [];
  const lru = createScopedLru<AgentDetailModel>({
    max: opts.max ?? SWARM_DETAIL_LRU_MAX,
    signal: sig,
    onWipe: () => freshMeta.clear(),
  });

  const envOf = () => untrack(() => {
    const raw = cacheOf();
    const sid = opts.getStoreId().trim() || ctx.state.sync?.peek().storeId?.trim() || 'default';
    const part = resolveSwarmPartition(raw, sid, opts.getPartition?.());
    const ok = cacheMatchesStore(raw, part.storeId)
      && (!raw?.partition || (raw.partition.instanceId === part.instanceId && raw.partition.principalHash === part.principalHash));
    const c = ok ? raw : null;
    const v = (opts.getViewer?.() ?? '').trim().toLowerCase();
    return { c, part, v, sid: part.storeId };
  });
  const resetMeta = (): void => {
    persistedInCache = false;
    droppedKeys.clear();
    freshMeta.clear();
    lastSnapSig = '';
    lastActors = [];
  };
  const syncHostFence = (c: SwarmOfflineCacheLike | null, part: SwarmCachePartition, v: string): void => {
    if (lru.syncPartition(part, v, c)) resetMeta();
    if (persistedInCache && c && typeof c.peekPage === 'function' && !peekSwarmPage(c, AGENTS_SNAP_KEY, part.storeId)) {
      lru.clear();
      resetMeta();
    }
  };
  const wipe = (bump = true): void => {
    lru.clear();
    resetMeta();
    if (bump && !sig.aborted) epochSig.value = epochSig.peek() + 1;
  };

  watchSwarmCacheScope({
    sync: ctx.state.sync,
    getStoreId: opts.getStoreId,
    ...(opts.getViewer ? { getViewer: opts.getViewer } : {}),
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getCache: cacheOf,
    signal: sig,
    owner: ctx.owner,
    onWipe: (reason) => {
      if (reason !== 'unmount') opts.onWipe?.();
      wipe(reason !== 'unmount');
    },
  });

  const lookup = (key: string, requested: string, isHuman: boolean, c: SwarmOfflineCacheLike | null, part: SwarmCachePartition, v: string): AgentDetailModel | null => {
    const poolAlt = !isHuman && key.startsWith('agent:') ? `${ROLE_POOL_KEY_PREFIX}${key.slice(6)}` : '';
    const hit = lru.get(key, part, v, c) ?? (poolAlt ? lru.get(poolAlt, part, v, c) : undefined);
    if (hit) return hit;
    const warm = peekCachedAgentDetail(c, part.storeId, requested, isHuman, v);
    if (warm) {
      const wk = agentDetailCacheKey(warm.isPool ? warm.role || warm.id : warm.id, warm.isHuman, warm.isPool) || key;
      lru.set(wk, warm, part, v, c);
      persistedInCache = true;
      return warm;
    }
    return null;
  };

  const persist = (c: SwarmOfflineCacheLike | null, sid: string, v: string): void => {
    if (!c || sig.aborted) return;
    let details: Array<readonly [string, AgentDetailModel]> = lru.entries().filter(([, m]) => !m.bodyLoading);
    if (details.length < SWARM_DETAIL_LRU_MAX) {
      const prior = peekSwarmSnap(c, AGENTS_SNAP_NAME, sid, parseAgentsSnap);
      if (prior && (!v || !prior.viewer || prior.viewer === v) && prior.details.length > 0) {
        const have = new Set(details.map(([k]) => k));
        const kept = prior.details.filter(([k]) => !have.has(k) && !droppedKeys.has(k));
        details = [...kept, ...details].slice(-SWARM_DETAIL_LRU_MAX);
      }
    }
    const aSig = lastActors.map((n) => `${n.id}:${n.version}:${n.updated_at}`).join(',');
    const dSig = details.map(([k, m]) => `${k}:${m.state}:${m.model}:${m.workingOn.length}:${m.activity.length}:${m.lastSeenMs ?? ''}:${m.attentionText}`).join(',');
    const nextSig = `${v}\0${aSig}\0${dSig}`;
    if (nextSig === lastSnapSig) return;
    lastSnapSig = nextSig;
    const payload = { v: 1, viewer: v, actors: lastActors, details } as unknown as JsonValue;
    const myEpoch = epochSig.peek();
    const saved = putSwarmSnap(c, AGENTS_SNAP_NAME, sid, payload);
    if (peekSwarmPage(c, AGENTS_SNAP_KEY, sid)) persistedInCache = true;
    void saved.then((ok) => {
      if (ok && !sig.aborted && epochSig.peek() === myEpoch && peekSwarmPage(c, AGENTS_SNAP_KEY, sid)) {
        persistedInCache = true;
      }
    });
  };

  return {
    get size() { return lru.size; },
    scopeSig,
    authBlockedSig,
    keys: () => lru.keys(),
    hasFresh(requested, fOpts) {
      if (sig.aborted || authBlockedSig.peek()) return false;
      const { c, part, v } = envOf();
      syncHostFence(c, part, v);
      const key = agentDetailCacheKey(requested, fOpts?.isHuman, fOpts?.isPool);
      if (!key) return false;
      const hit = lru.get(key, part, v, c);
      if (!hit || hit.kind !== 'ready' || hit.bodyLoading) return false;
      const meta = freshMeta.get(key);
      if (!meta) return fOpts?.rev === undefined;
      const age = (fOpts?.nowMs ?? Date.now()) - meta.at;
      if (age < 0 || age >= SWARM_PREFETCH_FRESH_MS) return false;
      return fOpts?.rev === undefined || meta.rev === fOpts.rev;
    },
    seedRow(row, activeThread) {
      if (sig.aborted || authBlockedSig.peek()) return;
      const { c, part, v } = envOf();
      syncHostFence(c, part, v);
      const seed = seedAgentDetailFromRow(row, activeThread);
      const key = agentDetailCacheKey(row.isPool ? row.role || row.id : row.id, false, row.isPool);
      if (!key) return;
      const prev = lru.get(key, part, v, c);
      if (prev && !prev.bodyLoading) {
        lru.set(key, {
          ...prev,
          state: seed.state,
          statusLabel: seed.statusLabel,
          statusTone: seed.statusTone,
          avatarStatus: seed.avatarStatus,
          model: seed.model || prev.model,
          role: seed.role || prev.role,
          host: seed.host || prev.host,
          avatar: seed.avatar || prev.avatar,
          lastSeenMs: seed.lastSeenMs ?? prev.lastSeenMs,
          attentionText: seed.attentionText,
          attentionTone: seed.attentionTone,
          ...(activeThread ? { activeThread } : {}),
        }, part, v, c);
      } else {
        lru.set(key, seed, part, v, c);
      }
    },
    resolveActors(items, completeness) {
      if (sig.aborted || authBlockedSig.peek() || items.length > 0 || completeness === 'complete') return items;
      const { c, part, v, sid } = envOf();
      syncHostFence(c, part, v);
      const snap = peekSwarmSnap(c, AGENTS_SNAP_NAME, sid, parseAgentsSnap);
      if (!snap || snap.actors.length === 0) return items;
      if (v && snap.viewer && snap.viewer !== v) return items;
      return snap.actors;
    },
    resolveDetail(inp) {
      const { detail, loading, requested, isHuman, deletes, rosterAgents, poolRows, activeThreads } = inp;
      if (!detail || sig.aborted) return detail;
      if (authBlockedSig.peek()) { lru.clear(); return detail; }
      const { c, part, v } = envOf();
      syncHostFence(c, part, v);
      const key = agentDetailCacheKey(
        detail.isPool ? (detail.role || detail.id) : (requested || detail.id),
        isHuman || detail.isHuman,
        detail.isPool,
      );
      if (!key) return detail;
      if (!isHuman && !detail.isPool) {
        const ak = actorNodeKey(detail.id || requested);
        if (ak && deletes.has(ak)) { lru.delete(key); freshMeta.delete(key); droppedKeys.add(key); return detail; }
      }
      if (detail.kind === 'not-found') { lru.delete(key); freshMeta.delete(key); droppedKeys.add(key); return detail; }
      if (detail.kind === 'ready' && !loading) return detail;
      const cached = lookup(key, requested, isHuman, c, part, v);
      if (detail.kind === 'ready') {
        if (cached && !cached.bodyLoading) {
          const base = detail.historicalOnly && !cached.historicalOnly ? cached : detail;
          const hasRealWork = detail.workingOn.some((w) => w.kind !== 'live-work');
          const workingOn = hasRealWork
            ? detail.workingOn
            : (cached.workingOn.some((w) => w.kind !== 'live-work')
              ? cached.workingOn
              : (detail.workingOn.length > 0 ? detail.workingOn : cached.workingOn));
          const hasRealAct = detail.activity.some((a) => a.kind !== 'live');
          const cachedRest = cached.activity.filter((a) => a.kind !== 'live');
          const activity = hasRealAct
            ? detail.activity
            : (detail.activity.length > 0
              ? (cachedRest.length > 0 ? [...detail.activity, ...cachedRest] : detail.activity)
              : (cached.activity.length > 0 ? cached.activity : detail.activity));
          return {
            ...base,
            workspace: detail.workspace || cached.workspace,
            cwd: detail.cwd || cached.cwd,
            cwdCompact: detail.cwdCompact || cached.cwdCompact,
            workingOn,
            activity,
            bodyLoading: false,
          };
        }
        return { ...detail, bodyLoading: true };
      }
      if (cached) return cached;
      if (!isHuman) {
        const row = resolveRosterRow(requested, rosterAgents, poolRows, actorNodeKey);
        if (row) return seedAgentDetailFromRow(row, activeThreads.get(row.nodeId));
      }
      return detail;
    },
    record(inp) {
      if (sig.aborted || authBlockedSig.peek()) return;
      const { c, part, v, sid } = envOf();
      syncHostFence(c, part, v);
      let dirty = false;
      if (inp.actorsComplete) {
        lastActors = inp.actors.filter((n) => !n.deleted).slice(0, MAX_CACHED_ACTORS);
        dirty = true;
      }
      const d = inp.detail;
      if (d && d.kind === 'ready' && !inp.detailLoading && !d.bodyLoading) {
        const key = agentDetailCacheKey(
          d.isPool ? (d.role || d.id) : (inp.requested || d.id),
          inp.isHuman || d.isHuman,
          d.isPool,
        );
        if (key) {
          droppedKeys.delete(key);
          lru.set(key, d, part, v, c);
          const seq = ctx.state.sync?.peek().storeEpoch ?? 0;
          freshMeta.delete(key);
          freshMeta.set(key, {
            rev: inp.rev ?? `${seq}:${d.state}:${d.model}:${d.lastSeenMs ?? ''}`,
            at: inp.nowMs ?? Date.now(),
          });
          while (freshMeta.size > SWARM_DETAIL_LRU_MAX * 2) {
            const first = freshMeta.keys().next().value;
            if (first === undefined) break;
            freshMeta.delete(first);
          }
          dirty = true;
        }
      }
      if (dirty) persist(c, sid, v);
    },
    wipe: () => wipe(true),
  };
}

/** Resolves 4-way Agents roster loading/empty flags (suppressing loader whenever cached rows exist). */
export function resolveAgentsRosterState(inp: {
  readonly hasRows: boolean;
  readonly visibleCount: number;
  readonly completeness: string;
  readonly syncPhase: string;
  readonly authBlocked: boolean;
  readonly poolsLoaded: boolean;
  readonly filtered: boolean;
}): { readonly offlineEmpty: boolean; readonly loading: boolean; readonly empty: boolean } {
  const isOff = inp.syncPhase === 'offline' || inp.completeness === 'stale-offline';
  const stalled = isOff || inp.authBlocked || inp.syncPhase === 'error' || inp.syncPhase === 'paused_auth';
  const offlineEmpty = !inp.hasRows && isOff;
  const pending = !stalled && (inp.completeness !== 'complete' || !inp.poolsLoaded);
  const loading = pending && (!inp.hasRows || (inp.filtered && inp.visibleCount === 0));
  const empty = !loading && !offlineEmpty && inp.visibleCount === 0;
  return { offlineEmpty, loading, empty };
}

/** Updates `swarm.agents`'s `<imp-state-card>` and mounts `Clear filter` strictly when filtered-empty. */
export function syncAgentsStateCard(
  card: HTMLElement & { kind: string; icon: string; description: string },
  clearBtn: HTMLElement,
  offlineEmpty: boolean,
  empty: boolean,
  filtered: boolean,
): void {
  syncClearFilterAction(card, clearBtn, empty && filtered);
  if (offlineEmpty) {
    card.kind = 'offline';
    card.icon = 'wifi-off';
    card.setAttribute('title', 'Offline');
    card.description = 'Live agent status resumes automatically when the connection returns.';
  } else if (empty) {
    card.kind = 'empty';
    card.icon = 'bot';
    card.setAttribute('title', filtered ? 'No matching agents' : 'No agents connected');
    card.description = filtered
      ? 'Adjust or clear the current filter to see all agents.'
      : 'Agents appear here automatically as they spawn or register in the Store.';
  }
  const wantHidden = !offlineEmpty && !empty;
  if (card.hidden !== wantHidden) card.hidden = wantHidden;
}

const AGENT_ROW_NESTED_SEL = '[data-action="agent-menu"],[data-action="open-model-quota"],[data-action="jump-agent-chat"],imp-select,select,input';
const AGENT_INACTIVE_SEL = '[hidden],[data-pane-inactive="true"],[data-detail-hidden="true"]';

/** Resolves a canonical `agent:<id>` or `pool:<role>` key from an Agents roster row event target. */
export function resolveAgentPrefetchTarget(target: EventTarget | null): string {
  if (!target || typeof target !== 'object') return '';
  const el = target as Partial<HTMLElement>;
  if (typeof el.closest !== 'function') return '';
  const row = el.closest<HTMLElement>('.swarm-agent-row');
  if (!row) return '';
  const nested = el.closest<HTMLElement>(AGENT_ROW_NESTED_SEL);
  if (nested && nested !== row && row.contains?.(nested) !== false) return '';
  const poolRole = row.dataset['pool'] === 'true' ? row.dataset['poolRole']?.trim() : '';
  if (poolRole) return agentDetailCacheKey(poolRole, false, true);
  return agentDetailCacheKey(row.dataset['agentId'] ?? '', false, false);
}

/** Snapshot inputs used by `attachAgentDetailPrefetch` to warm the 8-item L1 LRU + `snap:swarm_agents`. */
export interface AgentPrefetchSnapshot {
  readonly all: readonly ClassifiedAgent[];
  readonly rosterAgents: readonly ClassifiedAgent[];
  readonly poolRows: readonly ClassifiedAgent[];
  readonly actorNodes: readonly NodeRecord[];
  readonly rawActors: readonly NodeRecord[];
  readonly taskNodes: readonly NodeRecord[];
  readonly goalNodes: readonly NodeRecord[];
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly edges: readonly EdgeRecord[];
  readonly deletes: ReadonlyMap<string, number>;
  readonly rolePools: RolePoolsSnapshot | null;
  readonly rolePoolsLoaded: boolean;
  readonly catalogLoaded: boolean;
  readonly knownActorIds: ReadonlySet<string>;
  readonly activeThreads: ReadonlyMap<string, AgentActiveThread>;
  readonly actorsComplete: boolean;
  readonly queriesLoading: boolean;
  readonly selfId: string;
  readonly lookupNode: (id: string) => NodeRecord | undefined;
}

/** Reads `{ inAgents, detailKey }` for `attachAgentDetailPrefetch` from widget params and shared route. */
export function readAgentPrefetchRoute(
  params: Readonly<Record<string, JsonValue>>,
  route: SwarmRouteSnapshot,
): { readonly inAgents: boolean; readonly detailKey: string } {
  const v = readRouteParam(params, route, 'view', 'agents');
  const h = readRouteParam(params, route, 'human', '').trim();
  const a = h ? '' : (readRouteParam(params, route, 'agent', '') || (v === 'agents' ? readRouteParam(params, route, 'focus', '') : '')).trim();
  return { inAgents: v === 'agents', detailKey: agentDetailCacheKey(h || a, Boolean(h)) };
}

/** Wires `80 ms` hover/keyboard dwell and `0 ms` `pointerdown` agent-detail prefetch onto `swarm.agents`. */
export function attachAgentDetailPrefetch(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly list: HTMLElement;
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'>;
  readonly bus: object;
  readonly cache: AgentDetailCache;
  readonly api?: Pick<AgentsApiClient, 'getModelCatalog' | 'getRolePools' | 'peekModelCatalog'>;
  readonly autoLoad?: boolean;
  readonly onRolePools?: (next: RolePoolsSnapshot) => void;
  readonly filterEdges: (edges: readonly EdgeRecord[], deletes: ReadonlyMap<string, number>) => readonly EdgeRecord[];
  readonly getStoreId: () => string;
  readonly getViewer: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly getRoute: () => { readonly inAgents: boolean; readonly detailKey: string };
  readonly getSnapshot: () => AgentPrefetchSnapshot;
  readonly now?: () => number;
  readonly navYieldMs?: number;
  readonly getConnection?: () => SwarmNetworkConnectionLike | null | undefined;
}): SwarmPrefetcher {
  const { doc, wrap, list, ctx, bus, cache, api } = opts;
  const sig = ctx.signal;
  const autoLoad = opts.autoLoad !== false && Boolean(api);
  const now = opts.now ?? (() => Date.now());
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.getCache ? opts.getCache() : getSharedOfflineCache();

  const scopeOf = () => untrack(() => {
    const c = cacheOf();
    const sid = opts.getStoreId().trim() || ctx.state.sync?.peek().storeId?.trim() || 'default';
    const part = resolveSwarmPartition(c, sid, opts.getPartition?.());
    return { c, pKey: formatSwarmPartitionKey(part, opts.getViewer()) };
  });
  const revOf = (row: ClassifiedAgent): string =>
    `${ctx.state.sync?.peek().storeEpoch ?? 0}:${row.state}:${row.model}:${row.lastActiveMs ?? ''}`;
  const isInactive = (): boolean =>
    !untrack(opts.getRoute).inAgents || Boolean(wrap.hidden || list.hidden || wrap.closest?.(AGENT_INACTIVE_SEL));

  let catWarmed = false;
  const makeTask = (key: string): SwarmPrefetchTask | null => {
    if (!key || key === untrack(opts.getRoute).detailKey) return null;
    const snap0 = untrack(opts.getSnapshot);
    const row0 = resolveRosterRow(key, snap0.rosterAgents, snap0.poolRows, actorNodeKey);
    if (!row0) return null;
    const isFresh = (): boolean => {
      if (key === untrack(opts.getRoute).detailKey) return true;
      const s = untrack(opts.getSnapshot);
      const row = resolveRosterRow(key, s.rosterAgents, s.poolRows, actorNodeKey);
      if (!row) return true;
      const needCat = !s.catalogLoaded && !catWarmed && !api?.peekModelCatalog?.()?.loaded;
      if (autoLoad && ((api?.getRolePools && !s.rolePoolsLoaded) || needCat)) return false;
      return cache.hasFresh(key, { isPool: Boolean(row.isPool), rev: revOf(row), nowMs: now() });
    };
    return {
      key,
      isFresh,
      async run(reqSig) {
        const before = scopeOf();
        const myEpoch = getSwarmWipeEpoch();
        const stillValid = (): boolean => {
          if (reqSig.aborted || sig.aborted || getSwarmWipeEpoch() !== myEpoch || isSwarmAuthBlocked(ctx.state.sync?.peek())) return false;
          const after = scopeOf();
          return after.pKey === before.pKey && (before.c === null || after.c === before.c);
        };
        let s = untrack(opts.getSnapshot);
        const row = resolveRosterRow(key, s.rosterAgents, s.poolRows, actorNodeKey);
        if (!row) return;
        cache.seedRow(row, s.activeThreads.get(row.nodeId));
        let remoteOk = true;
        if (autoLoad && api) {
          if (api.getRolePools && !s.rolePoolsLoaded) {
            const r = await api.getRolePools(reqSig);
            if (!stillValid()) return;
            if (r.ok) opts.onRolePools?.(r.data);
            else remoteOk = false;
            s = untrack(opts.getSnapshot);
          }
          if (!s.catalogLoaded && !catWarmed && !api.peekModelCatalog?.()?.loaded) {
            const r = await api.getModelCatalog(reqSig);
            if (!stillValid()) return;
            if (r.ok) catWarmed = true;
            else remoteOk = false;
            s = untrack(opts.getSnapshot);
          }
        }
        if (!stillValid()) return;
        const curRow = resolveRosterRow(key, s.rosterAgents, s.poolRows, actorNodeKey);
        if (!curRow) return;
        const requested = curRow.isPool ? `${ROLE_POOL_KEY_PREFIX}${curRow.role || curRow.id}` : curRow.id;
        const dKey = normalizeAgentKey(requested);
        const rawId = dKey ? stripAgentId(requested) : '';
        const workNodes = s.goalNodes.length > 0 ? [...s.taskNodes, ...s.goalNodes] : s.taskNodes;
        const detailEdges = dKey
          ? opts.filterEdges(
              collectAgentDetailEdges(ctx.state, s.edges, new Set([`agent:${dKey}`, dKey, `agent:${rawId}`, rawId]), workNodes),
              s.deletes,
            )
          : s.edges;
        const reqPool = parsePoolDetailKey(requested);
        const hasActor = Boolean(dKey) && s.knownActorIds.has(dKey);
        const loading = s.queriesLoading || (!s.rolePoolsLoaded && (reqPool !== null || !hasActor));
        if (!loading) {
          const detail = projectAgentDetail({
            requested,
            agents: s.all,
            actorNodes: s.actorNodes,
            taskAndReviewNodes: workNodes,
            messagesById: s.messagesById,
            edges: detailEdges,
            loading: false,
            offline: false,
            selfId: s.selfId,
            rolePools: s.rolePools,
            actorsComplete: s.actorsComplete,
            knownActorIds: s.knownActorIds,
            lookupNode: s.lookupNode,
          });
          if (detail.kind === 'ready') {
            cache.record({
              actors: s.rawActors,
              actorsComplete: s.actorsComplete,
              detail,
              detailLoading: false,
              requested,
              isHuman: false,
              rev: revOf(curRow),
              nowMs: now(),
            });
          }
        }
        return remoteOk;
      },
    };
  };

  const pf = createSwarmPrefetcher({
    doc,
    sync: ctx.state.sync,
    getStoreId: opts.getStoreId,
    getViewer: opts.getViewer,
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getCache: cacheOf,
    isPaused: isInactive,
    pool: getSwarmPrefetchPool(bus),
    now,
    ...(opts.navYieldMs !== undefined ? { navYieldMs: opts.navYieldMs } : {}),
    ...(opts.getConnection ? { getConnection: opts.getConnection } : {}),
    signal: sig,
    ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}),
    onWipe: () => { catWarmed = false; },
  });

  bindIntentPrefetch({
    host: list,
    prefetcher: pf,
    resolve: (t) => resolveAgentPrefetchTarget(t),
    makeTask,
    signal: sig,
  });

  let prevIn: boolean | null = null;
  let prevKey: string | null = null;
  effect(() => {
    const { inAgents, detailKey } = opts.getRoute();
    const changed = prevIn !== null && (prevIn !== inAgents || prevKey !== detailKey);
    const keepKey = prevIn !== null && inAgents && detailKey && detailKey !== prevKey ? detailKey : undefined;
    prevIn = inAgents;
    prevKey = detailKey;
    untrack(() => {
      if (!inAgents) { pf.cancelAll(); return; }
      if (changed) pf.yieldToNavigation(keepKey ? { keepKey } : undefined);
    });
  }, { signal: sig, ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}) });

  return pf;
}
