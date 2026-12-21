// Models & Quota UI entrypoint: registers `models.quota_pill`, `models.quota`, and `models.omnibox.models`
// over `ui/core/widgets` + `ui/core/mount` with zero direct fetch/storage/globals (todo/WORKBENCH.md §§1.2, 2.2, 4).

import type { JsonSchema } from '@imp/core/dispatch';
import type { Capability, CapabilityManifest } from '@imp/core/doors';
import type {
  ContributionContext,
  ContributionSpec,
  JsonObject,
  QueryResult,
  ReadonlySignal,
  TableQuerySpec,
  UiState,
} from '@imp/core/mount';
import { type Signal, batch, computed, effect, signal } from '@imp/core/reactive';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ImpOmnibox, OmniboxProvider } from '@imp/components/omnibox';
import { toast } from '@imp/components/toast';
import {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  ImpModelsQuotaDrawer,
  type ModelSetDefaultDetail,
  defineModelsQuotaDrawer,
} from './quota_drawer';
import {
  type QuotaDataInput,
  type QuotaHysteresisMap,
  type QuotaSeverity,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  type RoutingContext,
  evaluateQuotaRisk,
  hasSharedSlotDefault,
  isLegacyQuotaTab,
  isRecord,
  isSafeRecordKey,
  normalizeScopeFilter,
  normalizeWindowId,
} from './quota_model';
import { createModelsOmniboxProvider } from './quota_query';
import {
  IMP_MODELS_QUOTA_PILL_TAG,
  ImpModelsQuotaPill,
  type QuotaNavigateDetail,
  type QuotaRefreshDetail,
  buildQuotaViewUrl,
  defineModelsQuotaPill,
  formatDialPctNumber,
} from './quota_pill';
import {
  IMP_MODELS_QUOTA_VIEW_TAG,
  ImpModelsQuotaView,
  type QuotaRouteState,
  type QuotaWindowChangeDetail,
  defineModelsQuotaView,
  formatQuotaRoute,
  parseQuotaParams,
  parseQuotaRoute,
} from './quota';

export * from './quota_model';
export * from './quota_query';
export {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  IMP_MODELS_QUOTA_PILL_TAG,
  IMP_MODELS_QUOTA_VIEW_TAG,
  ImpModelsQuotaDrawer,
  ImpModelsQuotaPill,
  ImpModelsQuotaView,
  buildQuotaViewUrl,
  defineModelsQuotaDrawer,
  defineModelsQuotaPill,
  defineModelsQuotaView,
  formatDialPctNumber,
  formatQuotaRoute,
  parseQuotaParams,
  parseQuotaRoute,
};
export type {
  ModelSetDefaultDetail,
  QuotaNavigateDetail,
  QuotaRefreshDetail,
  QuotaRouteState,
  QuotaWindowChangeDetail,
};

export const MODELS_QUOTA_PILL_ID = 'models.quota_pill' as const;
export const MODELS_QUOTA_VIEW_ID = 'models.quota' as const;
export const MODELS_QUOTA_TICK_MS = 30_000;

const READ_TABLES = Object.freeze(['models', 'quota_buckets', 'quota_samples', 'usage', 'agents', 'agent', 'actor', 'config']);

export const MODELS_QUOTA_PILL_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: Object.freeze<readonly Capability[]>([
    'ui.read',
    'ui.navigate',
    'state.read:models',
    'state.read:quota_buckets',
    'state.read:quota_samples',
    'state.read:usage',
    'state.read:agents',
    'state.read:agent',
    'state.read:actor',
    'state.read:config',
    'plugin.action:models',
  ]),
  reads: READ_TABLES,
});

export const MODELS_QUOTA_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: Object.freeze<readonly Capability[]>([
    'ui.read',
    'ui.navigate',
    'state.read:models',
    'state.read:quota_buckets',
    'state.read:quota_samples',
    'state.read:usage',
    'state.read:agents',
    'state.read:agent',
    'state.read:actor',
    'state.read:config',
    'plugin.action:models',
  ]),
  reads: READ_TABLES,
});

export const MODELS_QUOTA_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    view: Object.freeze({ type: 'string' }),
    tab: Object.freeze({ type: 'string' }),
    scope: Object.freeze({ type: 'string' }),
    window: Object.freeze({ type: 'string', enum: ['5m', '1h', '6h', '24h', '7d'] }),
    status: Object.freeze({ type: 'string' }),
    focus: Object.freeze({ type: 'string' }),
    pool: Object.freeze({ type: 'string' }),
    model: Object.freeze({ type: 'string' }),
    q: Object.freeze({ type: 'string' }),
  }),
});

export const MODELS_QUOTA_PILL_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: MODELS_QUOTA_PILL_ID,
  title: 'Quota',
  description: 'Icon-only cap-proximity quota dial (or active [models].quota_dial plugin metric) with hover summary popover.',
  icon: 'gauge',
  mode: 'module',
  slot: 'bottom-nav',
  order: 10,
  capabilities: MODELS_QUOTA_PILL_CAPABILITIES,
});

export const MODELS_QUOTA_VIEW_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: MODELS_QUOTA_VIEW_ID,
  title: 'Quota',
  description: 'Unified model and shared-slot quota, guardrail, reset-countdown, verified-429, and freshness view.',
  icon: 'gauge',
  mode: 'module',
  slot: 'main',
  order: 20,
  paramsSchema: MODELS_QUOTA_PARAMS_SCHEMA,
  capabilities: MODELS_QUOTA_CAPABILITIES,
});

export interface QuotaTransport {
  load(window: QuotaWindowId, signal: AbortSignal): Promise<QuotaDataInput>;
  refresh(signal: AbortSignal): Promise<void>;
  setDefaultModel?(modelId: string, signal: AbortSignal): Promise<void>;
}

export interface RegisterModelsWidgetsOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly replace?: boolean;
  readonly signal?: AbortSignal;
  readonly omnibox?: ImpOmnibox | null;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly registerOmnibox?: boolean;
  readonly getRouting?: () => JsonObject | undefined;
  readonly routingVersion?: ReadonlySignal<number>;
  readonly readOnly?: boolean;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onRefresh?: () => Promise<void> | void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
}

/** Domain-free plugin widget host interface passed by any v2 shell (`ui/core/widgets.ts`). */
export interface ModelsPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly omnibox?: ImpOmnibox | null;
  readonly readOnly?: boolean;
  readonly routingVersion?: ReadonlySignal<number>;
  readonly getSetting?: (path: string) => unknown;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly registerChromeWidget?: (spec: {
    readonly id: 'quota';
    readonly widgetId: string;
    readonly slot?: string;
    readonly order: number;
    readonly icon: string;
    readonly ariaLabel: string;
    readonly viewId: string;
  }) => void;
  readonly navigate?: (params: Readonly<Record<string, string>>, opts?: { readonly replace?: boolean }) => void;
}

export interface ModelsQuotaControllerOptions {
  readonly transport: QuotaTransport;
  readonly now?: () => number;
  readonly initialWindow?: QuotaWindowId;
  readonly pollIntervalMs?: number;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
}

export interface ModelsQuotaController {
  readonly snapshot: Signal<QuotaSnapshot>;
  readonly loading: Signal<boolean>;
  readonly refreshing: Signal<boolean>;
  readonly error: Signal<string>;
  readonly window: Signal<QuotaWindowId>;
  readonly omniboxProvider: OmniboxProvider;
  reload(window?: QuotaWindowId): Promise<QuotaSnapshot>;
  refresh(): Promise<QuotaSnapshot>;
  setDefaultModel(modelId: string, previousModelId?: string | null): Promise<void>;
  navigate(detail: QuotaNavigateDetail): void;
  bindPill(pill: ImpModelsQuotaPill, signal: AbortSignal): void;
  bindView(view: ImpModelsQuotaView, signal: AbortSignal): void;
  dispose(): void;
}

export interface ModelsQuotaContributionOptions {
  readonly readOnly?: boolean;
  readonly id?: string;
  readonly transport?: QuotaTransport;
  readonly omnibox?: ImpOmnibox | null;
  readonly now?: () => number;
  readonly initialWindow?: QuotaWindowId;
  readonly tickMs?: number;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onRefresh?: () => Promise<void> | void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
}

/** Reactive chrome-slot indicator shape matching `todo/WORKBENCH.md` §2.2 for passive top-right `quota` slot. */
export interface QuotaChromeIndicator {
  readonly severity: QuotaSeverity;
  readonly marker: QuotaSnapshot['pill']['marker'];
  readonly label: string;
  readonly tooltip: string;
}

interface StateFeed {
  readonly snapshot: Signal<QuotaSnapshot>;
  readonly loading: Signal<boolean>;
  readonly error: Signal<string>;
  readonly window: Signal<QuotaWindowId>;
  setRefreshError(message: string): void;
  recompute(): QuotaSnapshot;
}

function safeQueryTable(
  state: UiState,
  table: string,
  signal: AbortSignal,
  extra?: Pick<TableQuerySpec, 'orderBy' | 'limit'>,
): () => QueryResult | null {
  if (!state.queryTable) return () => null;
  try {
    const sig = state.queryTable({ kind: 'table', table, ...extra }, { signal });
    return () => {
      try {
        return sig.value;
      } catch {
        return null;
      }
    };
  } catch {
    return () => null;
  }
}

function extractRoutingFromRow(row: JsonObject | undefined): RoutingContext | undefined {
  if (!row || !isRecord(row)) return undefined;
  const src = isRecord(row['models']) ? row['models'] : row;
  const defaultModel =
    typeof src['default'] === 'string'
      ? src['default']
      : typeof src['default_model'] === 'string'
        ? src['default_model']
        : typeof src['defaultModel'] === 'string'
          ? src['defaultModel']
          : null;
  const fallbacks = Array.isArray(src['fallbacks'])
    ? src['fallbacks'].filter((x): x is string => typeof x === 'string')
    : [];
  const disabledProviders = Array.isArray(src['disabled_providers'])
    ? src['disabled_providers'].filter((x): x is string => typeof x === 'string')
    : Array.isArray(src['blocked_providers'])
      ? src['blocked_providers'].filter((x): x is string => typeof x === 'string')
      : isRecord(src['policy']) && Array.isArray(src['policy']['blocked_providers'])
        ? src['policy']['blocked_providers'].filter((x): x is string => typeof x === 'string')
        : [];
  const vmRaw = isRecord(src['virtual_models'])
    ? src['virtual_models']
    : isRecord(src['virtualModels'])
      ? src['virtualModels']
      : null;
  let virtualTargets: string[] | undefined;
  if (vmRaw) {
    const set = new Set<string>();
    for (const v of Object.values(vmRaw)) {
      if (Array.isArray(v)) {
        for (const x of v) if (typeof x === 'string') set.add(x);
      }
    }
    if (set.size > 0) virtualTargets = [...set];
  }
  const rawDial = typeof src['quota_dial'] === 'string' ? src['quota_dial'].trim() : '';
  const quotaDial = rawDial || null;
  return {
    defaultModel,
    fallbacks,
    disabledProviders,
    ...(virtualTargets ? { virtualTargets } : {}),
    ...(quotaDial ? { quotaDial } : {}),
  };
}

function createStateFeed(
  state: UiState,
  lifeSignal: AbortSignal,
  opts: {
    readonly now: () => number;
    readonly tickMs: number;
    readonly initialWindow?: QuotaWindowId;
    readonly getRouting?: () => JsonObject | undefined;
    readonly routingVersion?: ReadonlySignal<number>;
  },
): StateFeed {
  const winSig = signal<QuotaWindowId>(opts.initialWindow ?? '24h');
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: opts.now(), window: winSig.value }));
  const loadingSig = signal<boolean>(false);
  const errorSig = signal<string>('');
  let refreshErr = '';
  let refreshErrSampleMs: number | null = null;
  let lastSyncErr = '';
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;

  const newestTs: Pick<TableQuerySpec, 'orderBy' | 'limit'> = {
    orderBy: [{ col: 'ts_ms', dir: 'desc' }],
    limit: 2000,
  };
  const qBuckets = safeQueryTable(state, 'quota_buckets', lifeSignal);
  const qModels = safeQueryTable(state, 'models', lifeSignal);
  const qSamples = safeQueryTable(state, 'quota_samples', lifeSignal, newestTs);
  const qUsage = safeQueryTable(state, 'usage', lifeSignal, newestTs);
  const qAgents = safeQueryTable(state, 'agents', lifeSignal);
  let qAgentNodes: () => QueryResult | null = () => null;
  if (state.query) {
    try {
      const sig = state.query({ kind: 'nodes', anyTags: ['agent', 'actor'] }, { signal: lifeSignal });
      qAgentNodes = () => {
        try {
          return sig.value;
        } catch {
          return null;
        }
      };
    } catch {
      // Optional when host omits graph node queries.
    }
  }
  let readConfig: () => JsonObject | undefined = () => undefined;
  if (state.row) {
    try {
      const cfgSig = state.row('config', 'models', { signal: lifeSignal });
      readConfig = () => {
        try {
          return cfgSig.value;
        } catch {
          return undefined;
        }
      };
    } catch {
      // Optional when host omits config read capability.
    }
  }

  const tickSig = signal<number>(0);
  if (opts.tickMs > 0 && !lifeSignal.aborted) {
    const timer = setInterval(() => {
      if (!lifeSignal.aborted) tickSig.value += 1;
    }, opts.tickMs);
    lifeSignal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  // Track only `sync.phase` (not `lastSeq` or outbox counts) so unrelated Store events such as
  // `models.refresh` and `quota.refresh.started` do not recompute snapshots or churn Quota DOM.
  const syncPhaseSig = computed(() => state.sync?.value?.phase);

  const compute = (): QuotaSnapshot => {
    void tickSig.value;
    void opts.routingVersion?.value;
    const win = winSig.value;
    const bRes = qBuckets();
    const mRes = qModels();
    const sRes = qSamples();
    const uRes = qUsage();
    const aRes = qAgents();
    const anRes = qAgentNodes();
    const cfg = readConfig() ?? opts.getRouting?.();

    const buckets = bRes?.items ?? [];
    const models = mRes?.items ?? [];
    const hasRows = buckets.length > 0 || models.length > 0;
    const syncPhase = hasRows ? undefined : syncPhaseSig.value;
    const isLoading =
      (!hasRows &&
        (bRes?.completeness === 'loading' ||
          mRes?.completeness === 'loading' ||
          syncPhase === 'hydrating' ||
          syncPhase === 'connecting')) ||
      (buckets.length === 0 && bRes?.completeness === 'loading');

    let syncErr = '';
    if (
      !hasRows &&
      !isLoading &&
      (syncPhase === 'offline' || syncPhase === 'error' || syncPhase === 'paused_auth')
    ) {
      syncErr =
        syncPhase === 'offline'
          ? 'Store connection is offline. Reconnect or retry to load quota telemetry.'
          : syncPhase === 'paused_auth'
            ? 'Authentication required to load quota telemetry.'
            : 'Unable to sync quota telemetry from Store.';
    }

    const mergedAgents: JsonObject[] = [...(aRes?.items ?? [])];
    if (anRes?.items.length) {
      const seenAgentIds = new Set<string>();
      for (const row of mergedAgents) {
        const rid = typeof row['id'] === 'string' ? row['id'] : (typeof row['agent_id'] === 'string' ? row['agent_id'] : '');
        if (rid) seenAgentIds.add(rid.replace(/^agent:/, ''));
      }
      for (const rawNode of anRes.items) {
        const rawId = typeof rawNode['id'] === 'string' ? rawNode['id'] : '';
        const cleanId = rawId.replace(/^agent:/, '');
        if (!cleanId || seenAgentIds.has(cleanId)) continue;
        const body = isRecord(rawNode['body']) ? (rawNode['body'] as JsonObject) : rawNode;
        seenAgentIds.add(cleanId);
        mergedAgents.push({ ...body, id: cleanId });
      }
    }

    const routing = extractRoutingFromRow(cfg);
    const next = evaluateQuotaRisk(
      {
        buckets,
        models,
        samples: sRes?.items ?? [],
        usage: uRes?.items ?? [],
        agents: mergedAgents,
        ...(routing ? { routing } : {}),
      },
      { nowMs: opts.now(), window: win, previous: prev },
    );
    prev = next.hysteresis;
    const newestMs = newestTelemetryStamp(next);
    if (
      refreshErr &&
      newestMs > 0 &&
      (refreshErrSampleMs === null || newestMs > refreshErrSampleMs)
    ) {
      refreshErr = '';
      refreshErrSampleMs = null;
    }
    lastSyncErr = syncErr;
    batch(() => {
      loadingSig.value = isLoading;
      errorSig.value = syncErr || refreshErr;
      snapSig.value = next;
    });
    return next;
  };

  const setRefreshError = (message: string): void => {
    const clean = message.trim();
    refreshErr = clean;
    const curMs = newestTelemetryStamp(snapSig.value);
    refreshErrSampleMs = clean && curMs > 0 ? curMs : null;
    errorSig.value = lastSyncErr || clean;
  };

  if (!lifeSignal.aborted) {
    const stop = effect(() => {
      compute();
    });
    lifeSignal.addEventListener('abort', stop, { once: true });
  }

  return {
    snapshot: snapSig,
    loading: loadingSig,
    error: errorSig,
    window: winSig,
    setRefreshError,
    recompute: compute,
  };
}

const QUOTA_OWNED_URL_KEYS: readonly string[] = Object.freeze([
  'tab',
  'scope',
  'window',
  'status',
  'focus',
  'pool',
  'model',
  'q',
  'section',
]);

function buildQuotaNavDetail(opts: {
  readonly scope?: QuotaScopeFilter;
  readonly focus?: string;
  readonly model?: string;
  readonly q?: string;
  readonly window?: QuotaWindowId;
  readonly replace?: boolean;
}): QuotaNavigateDetail {
  const params: Record<string, string> = { view: 'quota' };
  if (opts.scope === 'models') params['tab'] = 'models';
  else if (opts.scope === 'shared-slot') params['tab'] = 'slots';
  if (opts.window && opts.window !== '24h') params['window'] = opts.window;
  if (opts.q) params['q'] = opts.q;
  if (opts.focus) params['focus'] = opts.focus;
  if (opts.model) params['model'] = opts.model;
  return {
    url: formatQuotaRoute({
      ...(opts.scope ? { scope: opts.scope } : {}),
      ...(opts.window ? { window: opts.window } : {}),
      ...(opts.q ? { query: opts.q } : {}),
      ...(opts.focus ? { pool: opts.focus } : {}),
      ...(opts.model ? { model: opts.model } : {}),
    }),
    view: 'quota',
    params: Object.freeze(params),
    ...(opts.focus ? { pool: opts.focus } : {}),
    ...(opts.model ? { model: opts.model } : {}),
    ...(opts.replace ? { replace: true } : {}),
  };
}

// Syncs navigation params cleanly, clearing omitted quota-owned keys so filters/tabs/window never
// stick or snap back. Note guardState.local scopes widget keys under `widget:<kind>:url`; multi-view
// shells (e.g. workbench) pass `opts.onNavigate` to bind directly to the top-level URL router.
function applyNavigationToState(
  state: UiState,
  detail: QuotaNavigateDetail,
  onNavigate?: (detail: QuotaNavigateDetail) => void,
): void {
  if (onNavigate) {
    onNavigate(detail);
    return;
  }
  try {
    state.local<string>('url', 'view', '').value = detail.view;
    for (const k of QUOTA_OWNED_URL_KEYS) {
      const next =
        Object.hasOwn(detail.params, k) && typeof detail.params[k] === 'string' ? detail.params[k]! : '';
      state.local<string>('url', k, '').value = next;
    }
    for (const [k, v] of Object.entries(detail.params)) {
      if (k !== 'view' && !QUOTA_OWNED_URL_KEYS.includes(k) && isSafeRecordKey(k)) {
        state.local<string>('url', k, '').value = v;
      }
    }
  } catch {
    // Host is read-only / tainted; bubbling navigation event has already been dispatched.
  }
}

function watchRootTaint(
  root: HTMLElement,
  baseReadOnly: boolean,
  lifeSignal: AbortSignal,
  onChange?: (readOnly: boolean) => void,
): { readonly isReadOnly: () => boolean; readonly forceTaintClamp: () => void } {
  let forced = false;
  const compute = (): boolean =>
    baseReadOnly ||
    forced ||
    root.getAttribute('data-tainted') === 'true' ||
    Boolean(root.closest?.('[data-tainted="true"]'));
  let current = compute();
  onChange?.(current);
  const sync = (): void => {
    const next = compute();
    if (next !== current) {
      current = next;
      onChange?.(next);
    }
  };
  if (!lifeSignal.aborted && typeof MutationObserver === 'function') {
    const obs = new MutationObserver(sync);
    obs.observe(root, { attributes: true, attributeFilter: ['data-tainted'] });
    lifeSignal.addEventListener('abort', () => obs.disconnect(), { once: true });
  }
  return {
    isReadOnly: () => compute(),
    forceTaintClamp: () => {
      forced = true;
      sync();
    },
  };
}

function newestTelemetryStamp(snap: QuotaSnapshot): number {
  let hi = 0;
  for (const b of snap.buckets) {
    if (b.updatedMs !== null && b.updatedMs > hi) hi = b.updatedMs;
    const grMs = b.guardrail?.updatedMs ?? null;
    if (grMs !== null && grMs > hi) hi = grMs;
  }
  for (const s of snap.samples) {
    if (s.ts_ms > hi) hi = s.ts_ms;
  }
  return hi;
}

async function runDispatchRefresh(
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState },
  refreshing: Signal<boolean>,
  feed: Pick<StateFeed, 'snapshot' | 'setRefreshError' | 'recompute'>,
  opts: RegisterModelsWidgetsOptions | undefined,
): Promise<void> {
  if (refreshing.value || ctx.signal.aborted) return;
  const beforeStamp = newestTelemetryStamp(feed.snapshot.value);
  const beforePools = feed.snapshot.value.buckets.length;
  refreshing.value = true;
  try {
    let status: 'updated' | 'partial' | 'no_collector' = 'updated';
    let warnings: string[] = [];
    if (opts?.onRefresh) {
      await opts.onRefresh();
    } else {
      const res = await ctx.dispatch('models.refresh', {});
      if (!res.ok) throw new Error(res.message);
      if (isRecord(res.value)) {
        const rawStatus = res.value['status'];
        if (rawStatus === 'partial' || rawStatus === 'no_collector' || rawStatus === 'updated') {
          status = rawStatus;
        }
        const rawWarnings = res.value['warnings'];
        if (Array.isArray(rawWarnings)) {
          warnings = rawWarnings.filter((w): w is string => typeof w === 'string' && w.trim().length > 0);
        }
      }
    }
    if (!ctx.signal.aborted) {
      const next = feed.recompute();
      const advanced =
        newestTelemetryStamp(next) > beforeStamp || next.buckets.length !== beforePools;
      if (status === 'partial' && warnings.length > 0) {
        const detail = `Partial refresh (${warnings.slice(0, 2).join('; ')})`;
        feed.setRefreshError(detail);
        if (opts?.notify !== false) toast({ message: detail, tone: 'warn', duration: 4000 });
      } else if (status === 'no_collector' && !advanced) {
        const notice =
          warnings[0] ?? 'No active quota collector responded; showing stored telemetry.';
        if (next.buckets.length > 0) feed.setRefreshError(notice);
        if (opts?.notify !== false) toast({ message: notice, tone: 'warn', duration: 3600 });
      } else {
        feed.setRefreshError('');
        if (opts?.notify !== false) toast({ message: 'Quota refreshed', tone: 'neutral', duration: 2200 });
      }
    }
  } catch (err) {
    if (!ctx.signal.aborted) {
      const msg = err instanceof Error ? err.message : String(err);
      feed.setRefreshError(msg);
      if (opts?.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    }
  } finally {
    if (!ctx.signal.aborted) refreshing.value = false;
  }
}

async function applyDefaultModelChange(
  modelId: string,
  previousModelId: string | null,
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'>,
  opts: RegisterModelsWidgetsOptions | undefined,
  recompute: () => void,
  fromUndo = false,
  onTaintBlocked?: () => void,
): Promise<void> {
  const id = modelId.trim();
  if (!id || ctx.signal.aborted) return;
  if (opts?.onSetDefaultModel) {
    await opts.onSetDefaultModel(id, previousModelId);
  } else {
    let res = await ctx.dispatch('models.set_default', { model: id });
    if (!res.ok && res.code === 'E_NOT_FOUND') {
      res = await ctx.dispatch('workbench.model.set', { model: id });
    }
    if (!res.ok) {
      throw Object.assign(
        new Error(res.message || `Could not set default model to ${id}`),
        res.code ? { code: res.code } : {},
      );
    }
  }

  if (ctx.signal.aborted) return;
  recompute();
  if (opts?.notify !== false && !fromUndo) {
    toast({
      message: `Default model set to ${id}`,
      tone: 'ok',
      duration: 5000,
      ...(previousModelId && previousModelId !== id
        ? {
            undo: () => {
              runDefaultModelChangeSafely(previousModelId, id, ctx, opts, recompute, true, onTaintBlocked);
            },
          }
        : {}),
    });
  }
}

function runDefaultModelChangeSafely(
  modelId: string,
  previousModelId: string | null,
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'>,
  opts: RegisterModelsWidgetsOptions | undefined,
  recompute: () => void,
  fromUndo = false,
  onTaintBlocked?: () => void,
): void {
  void applyDefaultModelChange(modelId, previousModelId, ctx, opts, recompute, fromUndo, onTaintBlocked).catch(
    (err: unknown) => {
      if (ctx.signal.aborted) return;
      const code = (err as { code?: string } | null)?.code;
      if (code === 'E_TAINT_BLOCKED') onTaintBlocked?.();
      if (opts?.notify !== false) {
        toast({ message: err instanceof Error ? err.message : String(err), tone: 'danger', duration: 4000 });
      }
    },
  );
}

const activeOmniboxStacks = new WeakMap<ImpOmnibox, OmniboxProvider[]>();

function registerOmniboxOnMount(
  omnibox: ImpOmnibox | null | undefined,
  provider: OmniboxProvider,
  lifeSignal: AbortSignal,
): void {
  if (!omnibox || lifeSignal.aborted) return;
  let stack = activeOmniboxStacks.get(omnibox);
  if (!stack) {
    stack = [];
    activeOmniboxStacks.set(omnibox, stack);
  }
  stack.push(provider);
  omnibox.providers = [...omnibox.providers.filter((p) => p.id !== provider.id), provider];
  lifeSignal.addEventListener(
    'abort',
    () => {
      const idx = stack.indexOf(provider);
      if (idx >= 0) stack.splice(idx, 1);
      const fallback = stack.at(-1);
      const others = omnibox.providers.filter((p) => p.id !== provider.id);
      omnibox.providers = fallback ? [...others, fallback] : others;
    },
    { once: true },
  );
}

/**
 * Standard domain-free v2 plugin UI entrypoint invoked by any `ui/core/widgets.ts` shell host
 * (zero cross-plugin imports; `todo/WORKBENCH.md` §§1.2, 2.2, 4).
 */
export function registerWidgets(registry: WidgetRegistry, host?: ModelsPluginWidgetHost): void {
  const getRouting = host?.getSetting
    ? (): JsonObject | undefined => {
        const raw = host.getSetting!('models');
        return isRecord(raw) ? (raw as JsonObject) : undefined;
      }
    : undefined;
  registerModelsWidgets(registry, {
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    ...(host?.omnibox !== undefined ? { omnibox: host.omnibox } : {}),
    ...(host?.readOnly !== undefined ? { readOnly: host.readOnly } : {}),
    ...(host?.registerOmniboxProvider ? { registerOmniboxProvider: host.registerOmniboxProvider } : {}),
    ...(host?.omniboxConfig?.enabled === true ? {} : { registerOmnibox: false }),
    ...(getRouting ? { getRouting } : {}),
    ...(host?.routingVersion ? { routingVersion: host.routingVersion } : {}),
    ...(host?.navigate
      ? {
          onNavigate: (detail) => {
            // Explicitly clear omitted quota-owned URL keys (especially `focus`, `pool`, `model`,
            // `tab`, `scope`, `window`) so Workbench's merging `workbench.navigate` never carries a
            // stale `&focus=` across tab switches, window changes, or dial clicks.
            const next: Record<string, string> = { view: detail.view };
            if (detail.view === 'quota') {
              for (const k of QUOTA_OWNED_URL_KEYS) next[k] = '';
            }
            for (const [k, v] of Object.entries(detail.params)) {
              if (k !== 'view' && isSafeRecordKey(k)) next[k] = v;
            }
            host.navigate!(next, detail.replace ? { replace: true } : undefined);
          },
        }
      : {}),
  });
  host?.registerChromeWidget?.({
    id: 'quota',
    widgetId: MODELS_QUOTA_PILL_ID,
    slot: 'bottom-nav',
    order: 10,
    icon: 'gauge',
    ariaLabel: 'Quota',
    viewId: 'quota',
  });
}

/**
 * Registers first-party `models.quota_pill` and `models.quota` widgets (and `models.omnibox.models`
 * when `opts.omnibox` is provided) on a `ui/core/widgets.ts` `WidgetRegistry`.
 */
export function registerModelsWidgets(registry: WidgetRegistry, opts?: RegisterModelsWidgetsOptions): void {
  const now = opts?.now ?? Date.now;
  const tickMs = opts?.tickMs ?? MODELS_QUOTA_TICK_MS;
  const regShared = {
    trust: 'first-party' as const,
    ...(opts?.replace !== undefined ? { replace: opts.replace } : {}),
    ...(opts?.signal !== undefined ? { signal: opts.signal } : {}),
  };

  registry.register(MODELS_QUOTA_PILL_MANIFEST, {
    ...regShared,
    slot: 'bottom-nav',
    order: 10,
    factory(root, ctx) {
      defineModelsQuotaPill();
      const initWin = parseQuotaParams(ctx.params.value).window;
      const feed = createStateFeed(ctx.state, ctx.signal, {
        now,
        tickMs,
        ...(initWin ? { initialWindow: initWin } : {}),
        ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
        ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
      });
      const unsubParams = ctx.params.subscribe((params) => {
        const nextWin = parseQuotaParams(params).window ?? '24h';
        if (nextWin !== feed.window.value) feed.window.value = nextWin;
      });
      const refreshing = signal(false);
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal);

      const pill = root.ownerDocument.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
      root.replaceChildren(pill);

      const stop = effect(() => {
        pill.snapshot = feed.snapshot.value;
        pill.refreshing = refreshing.value;
      });
      ctx.signal.addEventListener(
        'abort',
        () => {
          unsubParams();
          stop();
          pill.closePopover();
          root.replaceChildren();
        },
        { once: true },
      );

      const pillProvider = createModelsOmniboxProvider(() => feed.snapshot.value, {
        isReadOnly: taint.isReadOnly,
        onSelectModel: (id) => {
          if (!taint.isReadOnly()) {
            runDefaultModelChangeSafely(
              id,
              feed.snapshot.value.defaultModel,
              ctx,
              opts,
              feed.recompute,
              false,
              taint.forceTaintClamp,
            );
          }
        },
        onOpenQuota: (scope, focus) => {
          applyNavigationToState(
            ctx.state,
            buildQuotaNavDetail({
              ...(scope ? { scope } : {}),
              ...(focus ? { focus } : {}),
            }),
            opts?.onNavigate,
          );
        },
        onRefresh: () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
      });
      if (opts?.registerOmnibox !== false) {
        if (opts?.registerOmniboxProvider) {
          opts.registerOmniboxProvider(pillProvider, ctx.signal);
        } else {
          registerOmniboxOnMount(opts?.omnibox, pillProvider, ctx.signal);
        }
      }

      pill.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
        { signal: ctx.signal },
      );
      pill.addEventListener(
        'imp-quota-navigate',
        (ev) => applyNavigationToState(ctx.state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
        { signal: ctx.signal },
      );
    },
  });

  registry.register(MODELS_QUOTA_VIEW_MANIFEST, {
    ...regShared,
    slot: 'main',
    order: 20,
    factory(root, ctx) {
      defineModelsQuotaView();
      const initRoute = parseQuotaParams(ctx.params.value);
      const feed = createStateFeed(ctx.state, ctx.signal, {
        now,
        tickMs,
        ...(initRoute.window ? { initialWindow: initRoute.window } : {}),
        ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
        ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
      });
      const refreshing = signal(false);

      const view = root.ownerDocument.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal, (ro) => {
        view.readOnly = ro;
      });
      root.replaceChildren(view);

      let explicitRouteScope: QuotaScopeFilter | undefined = initRoute.scope;
      let routeHasFilterOrFocus = Boolean(initRoute.query || initRoute.pool || initRoute.model);
      let appliedSlotDefault = false;
      let appliedModelsDefault = false;
      let userSelectedScope = false;
      const defaultScopeFor = (
        snap: QuotaSnapshot,
        route: { readonly query?: string; readonly pool?: string | null; readonly model?: string | null },
        isLoading: boolean,
      ): QuotaScopeFilter => {
        if (route.model) return 'models';
        if (route.pool) {
          const hit = snap.buckets.find((b) => b.bucketKey === route.pool || b.bucketId === route.pool);
          if (hit) return hit.scopeCategory === 'shared-slot' ? 'shared-slot' : 'models';
        }
        if (route.query) return 'models';
        if (hasSharedSlotDefault(snap)) return 'shared-slot';
        if (!isLoading && snap.models.length > 0) return 'models';
        return 'shared-slot';
      };

      const stopSync = effect(() => {
        const snap = feed.snapshot.value;
        const isLoading = feed.loading.value;
        view.refreshing = refreshing.value;
        view.error = feed.error.value;
        view.window = feed.window.value;
        if (explicitRouteScope === undefined && !routeHasFilterOrFocus && !userSelectedScope) {
          if (!appliedSlotDefault && hasSharedSlotDefault(snap)) {
            appliedSlotDefault = true;
            view.scope = 'shared-slot';
          } else if (!appliedSlotDefault && !appliedModelsDefault && !isLoading && snap.models.length > 0) {
            appliedModelsDefault = true;
            view.scope = 'models';
          }
        }
        // Populate snapshot before clearing `loading` so initial hydration never flashes `empty`.
        if (isLoading) {
          view.loading = true;
          view.snapshot = snap;
        } else {
          view.snapshot = snap;
          view.loading = false;
        }
      });

      const applyParams = (params: JsonObject): void => {
        const route = parseQuotaParams(params);
        explicitRouteScope = route.scope;
        routeHasFilterOrFocus = Boolean(route.query || route.pool || route.model);
        const snap = feed.snapshot.value;
        const isLoading = feed.loading.value;
        const nextScope = route.scope ?? defaultScopeFor(snap, route, isLoading);
        userSelectedScope = route.scope !== undefined;
        appliedSlotDefault = route.scope === undefined && !routeHasFilterOrFocus && hasSharedSlotDefault(snap);
        appliedModelsDefault = route.scope === undefined && !routeHasFilterOrFocus && nextScope === 'models';
        if (route.window && route.window !== feed.window.value) feed.window.value = route.window;
        view.applyRoute({
          scope: nextScope,
          window: route.window ?? feed.window.value,
          query: route.query ?? '',
          ...(route.pool ? { pool: route.pool } : {}),
          ...(route.model ? { model: route.model } : {}),
        });
        if (isLegacyQuotaTab(params['tab']) || isLegacyQuotaTab(params['scope']) || params['view'] === 'guardrails') {
          const normalized = buildQuotaNavDetail({
            scope: nextScope,
            ...(route.window ? { window: route.window } : {}),
            ...(route.query ? { q: route.query } : {}),
            ...(route.pool ? { focus: route.pool } : {}),
            ...(route.model ? { model: route.model } : {}),
            replace: true,
          });
          queueMicrotask(() => {
            if (ctx.signal.aborted || ctx.params.value !== params) return;
            applyNavigationToState(ctx.state, normalized, opts?.onNavigate);
          });
        }
      };
      applyParams(ctx.params.value);
      const unsubParams = ctx.params.subscribe(applyParams);
      view.addEventListener(
        'imp-quota-navigate',
        (ev) => {
          const detail = (ev as CustomEvent<QuotaNavigateDetail>).detail;
          if (detail.view === 'quota') {
            const parsed = parseQuotaParams(detail.params);
            if (parsed.scope !== undefined) {
              explicitRouteScope = parsed.scope;
              userSelectedScope = true;
            }
          }
        },
        { signal: ctx.signal },
      );

      try {
        ctx.registerCommand<{ scope?: string; q?: string; focus?: string }>({
          id: 'models.quota.open',
          title: 'Open Quota',
          description: 'Open the Quota view (Slots & Models)',
          door: 'read',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: {
              scope: { type: 'string', enum: ['shared-slot', 'models'] },
              q: { type: 'string' },
              focus: { type: 'string' },
            },
          },
          run: (args) => {
            const scope = args.scope ? normalizeScopeFilter(args.scope) : undefined;
            applyNavigationToState(
              ctx.state,
              buildQuotaNavDetail({
                ...(scope ? { scope } : {}),
                ...(args.q ? { q: args.q } : {}),
                ...(args.focus ? { focus: args.focus } : {}),
              }),
              opts?.onNavigate,
            );
          },
        });
      } catch {
        // Ignore duplicate command registration when multiple quota panes are split.
      }
      try {
        ctx.registerCommand<{ focus?: string }>({
          id: 'models.guardrails.open',
          title: 'Open Slots',
          description: 'Open shared-slot pools, guardrails, and telemetry',
          door: 'read',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: { focus: { type: 'string' } },
          },
          run: (args) => {
            applyNavigationToState(
              ctx.state,
              buildQuotaNavDetail({
                scope: 'shared-slot',
                ...(args.focus ? { focus: args.focus } : {}),
              }),
              opts?.onNavigate,
            );
          },
        });
      } catch {
        // Ignore duplicate command registration when multiple quota panes are split.
      }

      if (opts?.onRefresh) {
        try {
          ctx.registerCommand({
            id: 'models.refresh',
            title: 'Refresh quota',
            description: 'Refresh model catalog and quota telemetry',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: { type: 'object', additionalProperties: false },
            run: async () => {
              await runDispatchRefresh(ctx, refreshing, feed, opts);
            },
          });
        } catch {
          // Tainted or duplicate registration.
        }
      }

      if (opts?.onSetDefaultModel && !taint.isReadOnly()) {
        try {
          ctx.registerCommand<{ model: string }>({
            id: 'models.set_default',
            title: 'Set default model',
            description: 'Switch the active default completion model',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: {
              type: 'object',
              additionalProperties: false,
              required: ['model'],
              properties: { model: { type: 'string' } },
            },
            run: async (args) => {
              await applyDefaultModelChange(
                args.model,
                feed.snapshot.value.defaultModel,
                ctx,
                opts,
                feed.recompute,
                false,
                taint.forceTaintClamp,
              );
            },
          });
        } catch (err) {
          const code = (err as { code?: string })?.code;
          if (code === 'E_TAINT_BLOCKED') taint.forceTaintClamp();
        }
      }

      const provider = createModelsOmniboxProvider(() => feed.snapshot.value, {
        isReadOnly: taint.isReadOnly,
        onSelectModel: (id) => {
          if (!taint.isReadOnly()) {
            runDefaultModelChangeSafely(
              id,
              feed.snapshot.value.defaultModel,
              ctx,
              opts,
              feed.recompute,
              false,
              taint.forceTaintClamp,
            );
          }
        },
        onOpenQuota: (scope, focus) => {
          applyNavigationToState(
            ctx.state,
            buildQuotaNavDetail({
              ...(scope ? { scope } : {}),
              ...(focus ? { focus } : {}),
            }),
            opts?.onNavigate,
          );
        },
        onRefresh: () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
      });
      if (opts?.registerOmnibox !== false) {
        if (opts?.registerOmniboxProvider) {
          opts.registerOmniboxProvider(provider, ctx.signal);
        } else {
          registerOmniboxOnMount(opts?.omnibox, provider, ctx.signal);
        }
      }

      view.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-window-change',
        (ev) => {
          feed.window.value = normalizeWindowId((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window);
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-navigate',
        (ev) => applyNavigationToState(ctx.state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-model-set-default',
        (ev) => {
          if (taint.isReadOnly()) return;
          const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
          runDefaultModelChangeSafely(
            d.modelId,
            d.previousModelId,
            ctx,
            opts,
            feed.recompute,
            false,
            taint.forceTaintClamp,
          );
        },
        { signal: ctx.signal },
      );

      ctx.signal.addEventListener(
        'abort',
        () => {
          stopSync();
          unsubParams();
          view.drawerElement?.close();
          root.replaceChildren();
        },
        { once: true },
      );
    },
  });
}

/** Standalone controller backed by an injected `QuotaTransport` (for isolated embedding and unit tests). */
export function createModelsQuotaController(opts: ModelsQuotaControllerOptions): ModelsQuotaController {
  const now = opts.now ?? Date.now;
  const winSig = signal<QuotaWindowId>(opts.initialWindow ?? '24h');
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: now(), window: winSig.value }));
  const loadingSig = signal<boolean>(true);
  const refreshingSig = signal<boolean>(false);
  const errorSig = signal<string>('');
  const lifeAc = new AbortController();
  let loadSeq = 0;
  let loadAc: AbortController | null = null;
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;

  const navigate = (detail: QuotaNavigateDetail): void => {
    opts.onNavigate?.(detail);
  };

  const reload = async (nextWin?: QuotaWindowId): Promise<QuotaSnapshot> => {
    if (lifeAc.signal.aborted) return snapSig.value;
    const win = nextWin ?? winSig.value;
    winSig.value = win;
    const seq = ++loadSeq;
    loadAc?.abort();
    const ac = new AbortController();
    loadAc = ac;
    const onAbort = (): void => ac.abort();
    lifeAc.signal.addEventListener('abort', onAbort, { once: true });
    try {
      const data = await opts.transport.load(win, ac.signal);
      if (seq !== loadSeq || lifeAc.signal.aborted) return snapSig.value;
      const snap = evaluateQuotaRisk(data, { nowMs: now(), window: win, previous: prev });
      prev = snap.hysteresis;
      snapSig.value = snap;
      errorSig.value = '';
      loadingSig.value = false;
      return snap;
    } catch (err) {
      if (!ac.signal.aborted && seq === loadSeq && !lifeAc.signal.aborted) {
        errorSig.value = err instanceof Error ? err.message : String(err);
        loadingSig.value = false;
      }
      return snapSig.value;
    } finally {
      lifeAc.signal.removeEventListener('abort', onAbort);
    }
  };

  const refresh = async (): Promise<QuotaSnapshot> => {
    if (refreshingSig.value || lifeAc.signal.aborted) return snapSig.value;
    refreshingSig.value = true;
    try {
      await opts.transport.refresh(lifeAc.signal);
      const snap = await reload();
      if (opts.notify && !lifeAc.signal.aborted) {
        toast({ message: 'Quota refreshed', tone: 'neutral', duration: 2200 });
      }
      return snap;
    } catch (err) {
      if (!lifeAc.signal.aborted) {
        const msg = err instanceof Error ? err.message : String(err);
        errorSig.value = msg;
        if (opts.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
      }
      return snapSig.value;
    } finally {
      if (!lifeAc.signal.aborted) refreshingSig.value = false;
    }
  };

  const triggerSetDefault = (id: string, prev?: string | null, fromUndo = false): void => {
    void setDefaultModel(id, prev, fromUndo).catch((err: unknown) => {
      if (lifeAc.signal.aborted) return;
      const msg = err instanceof Error ? err.message : String(err);
      errorSig.value = msg;
      if (opts.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    });
  };

  const setDefaultModel = async (
    modelId: string,
    previousModelId: string | null = snapSig.value.defaultModel,
    fromUndo = false,
  ): Promise<void> => {
    const id = modelId.trim();
    if (!id || lifeAc.signal.aborted) return;
    if (opts.onSetDefaultModel) {
      await opts.onSetDefaultModel(id, previousModelId);
    } else if (opts.transport.setDefaultModel) {
      await opts.transport.setDefaultModel(id, lifeAc.signal);
    } else {
      return;
    }
    if (lifeAc.signal.aborted) return;
    await reload();
    if (opts.notify !== false && !fromUndo) {
      toast({
        message: `Default model set to ${id}`,
        tone: 'ok',
        duration: 5000,
        ...(previousModelId && previousModelId !== id
          ? {
              undo: () => {
                triggerSetDefault(previousModelId, id, true);
              },
            }
          : {}),
      });
    }
  };

  if (opts.pollIntervalMs && opts.pollIntervalMs > 0) {
    const timer = setInterval(() => {
      if (!lifeAc.signal.aborted) void reload();
    }, opts.pollIntervalMs);
    lifeAc.signal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  const omniboxProvider = createModelsOmniboxProvider(() => snapSig.value, {
    onSelectModel: (id) => {
      triggerSetDefault(id);
    },
    onOpenQuota: (scope, focus) => {
      navigate(
        buildQuotaNavDetail({
          ...(scope ? { scope } : {}),
          ...(focus ? { focus } : {}),
        }),
      );
    },
    onRefresh: () => {
      void refresh();
    },
  });

  const bindPill = (pill: ImpModelsQuotaPill, signal: AbortSignal): void => {
    const stop = effect(() => {
      pill.snapshot = snapSig.value;
      pill.refreshing = refreshingSig.value;
    });
    signal.addEventListener('abort', stop, { once: true });
    pill.addEventListener('imp-quota-refresh', () => void refresh(), { signal });
    pill.addEventListener(
      'imp-quota-navigate',
      (ev) => navigate((ev as CustomEvent<QuotaNavigateDetail>).detail),
      { signal },
    );
  };

  const bindView = (view: ImpModelsQuotaView, signal: AbortSignal): void => {
    const stop = effect(() => {
      view.loading = loadingSig.value;
      view.refreshing = refreshingSig.value;
      view.error = errorSig.value;
      view.window = winSig.value;
      view.snapshot = snapSig.value;
    });
    signal.addEventListener('abort', stop, { once: true });
    view.addEventListener('imp-quota-refresh', () => void refresh(), { signal });
    view.addEventListener(
      'imp-quota-window-change',
      (ev) => void reload((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window),
      { signal },
    );
    view.addEventListener(
      'imp-quota-navigate',
      (ev) => navigate((ev as CustomEvent<QuotaNavigateDetail>).detail),
      { signal },
    );
    view.addEventListener(
      'imp-model-set-default',
      (ev) => {
        const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
        triggerSetDefault(d.modelId, d.previousModelId);
      },
      { signal },
    );
  };

  return {
    snapshot: snapSig,
    loading: loadingSig,
    refreshing: refreshingSig,
    error: errorSig,
    window: winSig,
    omniboxProvider,
    reload,
    refresh,
    setDefaultModel: (id, prevId) => setDefaultModel(id, prevId),
    navigate,
    bindPill,
    bindView,
    dispose(): void {
      loadAc?.abort();
      lifeAc.abort();
    },
  };
}

/** Creates a capability-checked `ContributionSpec` compatible with `ui/core/mount.ts`. */
export function createModelsQuotaContribution(opts?: ModelsQuotaContributionOptions): ContributionSpec {
  const id = opts?.id ?? MODELS_QUOTA_VIEW_ID;
  const now = opts?.now ?? Date.now;
  const tickMs = opts?.tickMs ?? MODELS_QUOTA_TICK_MS;

  return {
    id,
    manifest: MODELS_QUOTA_CAPABILITIES,
    trust: 'first-party',
    mount(ctx: ContributionContext): void {
      if (typeof document === 'undefined') return;
      defineModelsQuotaPill();
      defineModelsQuotaView();

      const tryMount = (slots: readonly string[], el: HTMLElement): boolean => {
        for (const s of slots) {
          try {
            ctx.mountSlot(s, el);
            return true;
          } catch {
            // Try next slot alias.
          }
        }
        return false;
      };

      if (opts?.transport) {
        const ctrl = createModelsQuotaController({
          transport: opts.transport,
          now,
          ...(opts.initialWindow ? { initialWindow: opts.initialWindow } : {}),
          ...(opts.onNavigate ? { onNavigate: opts.onNavigate } : {}),
          ...(opts.onSetDefaultModel ? { onSetDefaultModel: opts.onSetDefaultModel } : {}),
          ...(opts.notify !== undefined ? { notify: opts.notify } : {}),
        });
        ctx.signal.addEventListener('abort', () => ctrl.dispose(), { once: true });

        const pill = document.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
        if (tryMount(['top-status', 'topbar.actions'], pill)) ctrl.bindPill(pill, ctx.signal);

        const view = document.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
        if (tryMount(['main', 'route.quota'], view)) ctrl.bindView(view, ctx.signal);

        registerOmniboxOnMount(opts.omnibox, ctrl.omniboxProvider, ctx.signal);
        void ctrl.reload();
        return;
      }

      if (!ctx.state) return;
      const state = ctx.state;
      const feed = createStateFeed(state, ctx.signal, {
        now,
        tickMs,
        ...(opts?.initialWindow ? { initialWindow: opts.initialWindow } : {}),
      });
      const refreshing = signal(false);
      const bridge = { dispatch: ctx.dispatch.bind(ctx), state, signal: ctx.signal };

      const pill = document.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
      if (tryMount(['top-status', 'topbar.actions'], pill)) {
        const stop = effect(() => {
          pill.snapshot = feed.snapshot.value;
          pill.refreshing = refreshing.value;
        });
        pill.addEventListener(
          'imp-quota-refresh',
          () => void runDispatchRefresh(bridge, refreshing, feed, opts),
          { signal: ctx.signal },
        );
        pill.addEventListener(
          'imp-quota-navigate',
          (ev) => applyNavigationToState(state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
          { signal: ctx.signal },
        );
        ctx.signal.addEventListener(
          'abort',
          () => {
            stop();
            pill.closePopover();
          },
          { once: true },
        );
      }

      const view = document.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
      view.readOnly = Boolean(opts?.readOnly);
      if (tryMount(['main', 'route.quota'], view)) {
        if (view.parentElement) {
          watchRootTaint(view.parentElement, Boolean(opts?.readOnly), ctx.signal, (ro) => {
            view.readOnly = ro;
          });
        }
        const stop = effect(() => {
          view.loading = feed.loading.value;
          view.refreshing = refreshing.value;
          view.error = feed.error.value;
          view.window = feed.window.value;
          view.snapshot = feed.snapshot.value;
        });
        view.addEventListener(
          'imp-quota-refresh',
          () => void runDispatchRefresh(bridge, refreshing, feed, opts),
          { signal: ctx.signal },
        );
        view.addEventListener(
          'imp-quota-window-change',
          (ev) => {
            feed.window.value = normalizeWindowId((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window);
          },
          { signal: ctx.signal },
        );
        view.addEventListener(
          'imp-quota-navigate',
          (ev) => applyNavigationToState(state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
          { signal: ctx.signal },
        );
        view.addEventListener(
          'imp-model-set-default',
          (ev) => {
            if (view.readOnly) return;
            const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
            runDefaultModelChangeSafely(
              d.modelId,
              d.previousModelId,
              bridge,
              opts,
              feed.recompute,
              false,
              () => {
                view.readOnly = true;
              },
            );
          },
          { signal: ctx.signal },
        );
        ctx.signal.addEventListener(
          'abort',
          () => {
            stop();
            view.drawerElement?.close();
          },
          { once: true },
        );
      }

      const provider = createModelsOmniboxProvider(() => feed.snapshot.value, {
        isReadOnly: () => view.readOnly,
        onSelectModel: (modelId) => {
          if (view.readOnly) return;
          runDefaultModelChangeSafely(
            modelId,
            feed.snapshot.value.defaultModel,
            bridge,
            opts,
            feed.recompute,
            false,
            () => {
              view.readOnly = true;
            },
          );
        },
        onOpenQuota: (scope, focus) => {
          applyNavigationToState(
            state,
            buildQuotaNavDetail({
              ...(scope ? { scope } : {}),
              ...(focus ? { focus } : {}),
            }),
            opts?.onNavigate,
          );
        },
        onRefresh: () => {
          void runDispatchRefresh(bridge, refreshing, feed, opts);
        },
      });
      registerOmniboxOnMount(opts?.omnibox, provider, ctx.signal);
    },
  };
}
