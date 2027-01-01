// Typed Agents CRUD client, plugin-registered model picker helpers, responsive column planner,
// and Create/Edit/Model/Delete dialogs for `swarm.agents` (zero hardcoded model/provider lists).

import '@imp/components/dialog.js';
import '@imp/components/menu.js';
import '@imp/components/select.js';

import {defineButton, type ImpButton} from '@imp/components/button.js';
import {defineCallout, type ImpCallout} from '@imp/components/callout.js';
import {defineCheckbox, type ImpCheckbox} from '@imp/components/checkbox.js';
import type {ImpDialog} from '@imp/components/dialog.js';
import {defineField, type ImpField} from '@imp/components/field.js';
import {defineInput, type ImpInput, type InputValueDetail} from '@imp/components/input.js';
import type {ImpMenu, MenuItem} from '@imp/components/menu.js';
import type {ImpSelect, SelectEntry, SelectOption} from '@imp/components/select.js';
import {defineStack, type ImpStack} from '@imp/components/stack.js';
import {defineTextarea, type ImpTextarea} from '@imp/components/textarea.js';
import {type ToastOptions, createWorkingToasts, showToast} from '@imp/components/toast.js';
import {type ImpClient, createImpClient, getDefaultImpClient} from '@imp/core/host/client.js';
import type {JsonObject, JsonValue, NodeRecord} from '@imp/core/state.js';

import {type AgentLifecyclePayload, agentOrPoolApiPath, createAgentDeleteDialog, parseAgentLifecycle} from './agent_lifecycle.js';
import {hasNonActorTag} from './bus.js';
import {
  type SwarmOfflineCacheLike,
  fetchSwarmSnap,
  getSharedOfflineCache,
  invalidateSwarmGet,
  peekSwarmSnap,
  singleFlightGet,
  swarmFetch,
  wipeSwarmAuth,
} from './channel_mute.js';
import type {ClassifiedAgent, RolePoolsSnapshot} from './graph.js';
import {
  type RolePoolMutationPayload,
  parseRolePoolMutation,
  parseRolePools,
} from './role_pool.js';

export type {RolePoolMutationPayload};

/** Built-in fallback agent types matching `AgentTypeId::BUILTIN`, ordered by `(ui_order, id)`. */
export const BUILTIN_AGENT_TYPES = Object.freeze(['lead', 'chat', 'reviewer', 'service', 'worker'] as const);
/** Validated open-ended agent type identifier matching backend `AgentTypeId`. */
export type AgentTypeId = string;

/** Metadata for a root-visible registered agent type returned by `GET /api/agents`. */
export interface RegisteredAgentType {
  readonly id: AgentTypeId;
  readonly ui_order: number;
  readonly supervisor: boolean;
  readonly builtin: boolean;
}

/** Reserved agent IDs rejected on create to match server validation. */
export const RESERVED_AGENT_IDS: ReadonlySet<string> = new Set([
  'admin', 'agent', 'all', 'any', 'auto', 'bulk', 'default', 'editor', 'human', 'me', 'new',
  'none', 'null', 'owner', 'role', 'root', 'self', 'store', 'supervisor', 'system', 'unknown', 'user',
]);

const MANAGED_TAGS: ReadonlySet<string> = new Set([
  'actor', 'agent', 'human', 'offline', 'retired', 'standing', 'user_created', 'ephemeral',
  'tool', 'disabled', 'pinned',
]);
const MANAGED_TAG_PREFIXES = ['role:', 'model:', 'host:', 'ephemeral_for:', 'spawned_by:', 'status:'] as const;
const MAX_AGENT_ID_LEN = 64;
const MAX_AGENT_TYPE_DEPTH = 8;
const MAX_AGENT_TYPE_ID_LEN = 123;
const DEFAULT_AGENT_TYPE_UI_ORDER = 100;
const AGENT_TYPE_SEG_RE = /^[a-z][a-z0-9_-]{0,63}$/;
const RESERVED_AGENT_TYPE_IDS: ReadonlySet<string> = new Set(['owner', 'admin', 'editor', 'revoked']);
const MAX_CUSTOM_TAGS = 32;
const MODEL_FILTER_THRESHOLD = 10;

/** Single model option contributed by an enabled plugin. */
export interface RegisteredModelOption {
  readonly id: string;
  readonly label: string;
  readonly source_plugin: string;
  readonly provider?: string;
  readonly tier?: string;
  readonly status?: string;
  readonly available?: boolean;
  readonly aliases?: readonly string[];
  readonly sources?: readonly string[];
}

/** Ready provider entry capable of registering custom model IDs via `setup.models`. */
export interface ReadyModelProvider {
  readonly id: string;
  readonly label: string;
}

/** Client snapshot of the aggregated plugin model catalog. */
export interface ModelCatalogSnapshot {
  readonly models: readonly RegisteredModelOption[];
  readonly defaultModel: string | null;
  readonly sourcePlugins: readonly string[];
  readonly providers?: readonly ReadyModelProvider[];
  readonly loaded: boolean;
  readonly error: string | null;
}

/** Default empty model catalog snapshot before loading or when none exist. */
export const EMPTY_MODEL_CATALOG: ModelCatalogSnapshot = Object.freeze({
  models: Object.freeze([]),
  defaultModel: null,
  sourcePlugins: Object.freeze([]),
  loaded: false,
  error: null,
});

/** Payload for creating a persisted agent via `POST /api/agents`. */
export interface AgentCreateInput {
  readonly id: string;
  readonly role: AgentTypeId;
  readonly model?: string;
  readonly display_name?: string;
  readonly description?: string;
  readonly cwd?: string;
  readonly host?: string;
  readonly tags?: readonly string[];
  readonly keep_alive?: boolean;
  readonly spawn?: boolean;
}

/** Partial payload for updating an agent via `PATCH /api/agents/{id}`. */
export interface AgentUpdateInput {
  readonly role?: AgentTypeId;
  readonly model?: string;
  readonly display_name?: string;
  readonly description?: string;
  readonly cwd?: string;
  readonly host?: string;
  readonly tags?: readonly string[];
  readonly keep_alive?: boolean;
  readonly expected_version?: number;
}

/** Wire representation of an agent returned by `/api/agents*`. */
export interface AgentApiRecord {
  readonly id: string;
  readonly actor_id?: string;
  readonly owner?: string;
  readonly role?: string;
  readonly model?: string;
  readonly status?: string;
  readonly tags?: readonly string[];
  readonly endpoints?: readonly string[];
  readonly spec?: JsonObject;
  readonly meta?: JsonObject;
  readonly heartbeat_ms?: number | null;
  readonly updated_at?: number;
  readonly version?: number;
  readonly offline?: boolean;
}

/** Response payload returned by agent create, update, and model endpoints. */
export interface AgentMutationPayload {
  readonly agent: AgentApiRecord;
  readonly spawned?: boolean;
  readonly warning?: string;
}

/** Response payload returned by `GET /api/agents/{id}` (full `spec` + optional `agent_types`). */
export interface AgentDetailPayload {
  readonly agent: AgentApiRecord;
  readonly agentTypes?: readonly RegisteredAgentType[];
}

/** Response payload returned by `DELETE /api/agents/{id}` or `DELETE /api/roles/pools/{role}`. */
export interface AgentDeletePayload {
  readonly deleted: boolean;
  readonly was_active?: boolean;
  readonly was_online?: boolean;
  readonly cleaned_edges?: number;
  readonly snapshot?: RolePoolsSnapshot;
}

/** Discriminated HTTP result returned by `AgentsApiClient` methods. */
export type AgentsApiResult<T> =
  | { readonly ok: true; readonly status: number; readonly data: T }
  | { readonly ok: false; readonly status: number; readonly error: string; readonly code?: string };

/** Transport interface for Agents CRUD, role-pool state, and plugin model-catalog queries. */
export interface AgentsApiClient {
  peekModelCatalog?(): ModelCatalogSnapshot | null;
  getModelCatalog(
    signal?: AbortSignal,
    fetch?: (path: string, init?: RequestInit) => Promise<Response>,
    onPromote?: () => void,
  ): Promise<AgentsApiResult<ModelCatalogSnapshot>>;
  getAgent?(id: string, signal?: AbortSignal): Promise<AgentsApiResult<AgentDetailPayload>>;
  listAgents?(signal?: AbortSignal): Promise<AgentsApiResult<readonly NodeRecord[]>>;
  getAgentTypes?(signal?: AbortSignal): Promise<AgentsApiResult<readonly RegisteredAgentType[]>>;
  createAgent(input: AgentCreateInput, signal?: AbortSignal): Promise<AgentsApiResult<AgentMutationPayload>>;
  updateAgent(id: string, patch: AgentUpdateInput, signal?: AbortSignal): Promise<AgentsApiResult<AgentMutationPayload>>;
  setAgentModel(id: string, model: string, signal?: AbortSignal): Promise<AgentsApiResult<AgentMutationPayload>>;
  addProviderModel?(plugin: string, model: string, signal?: AbortSignal): Promise<AgentsApiResult<{ readonly plugin: string; readonly model: string }>>;
  deleteAgent(id: string, opts?: { readonly force?: boolean }, signal?: AbortSignal): Promise<AgentsApiResult<AgentDeletePayload>>;
  stopAgent?(id: string, opts?: { readonly reason?: string }, signal?: AbortSignal): Promise<AgentsApiResult<AgentLifecyclePayload>>;
  resumeAgent?(id: string, signal?: AbortSignal): Promise<AgentsApiResult<AgentLifecyclePayload>>;
  peekRolePools?(): RolePoolsSnapshot | null;
  getRolePools?(
    signal?: AbortSignal,
    fetch?: (path: string, init?: RequestInit) => Promise<Response>,
    onPromote?: () => void,
  ): Promise<AgentsApiResult<RolePoolsSnapshot>>;
  setRolePoolModel?(role: string, model: string, signal?: AbortSignal): Promise<AgentsApiResult<RolePoolMutationPayload>>;
}

/** Grouped `<imp-select>` entries and unregistered-current-model metadata. */
export interface ModelSelectBuild {
  readonly entries: readonly SelectEntry[];
  readonly hasCurrentUnregistered: boolean;
  readonly emptyCatalog: boolean;
  readonly selectableCount: number;
}

/** Editable configuration fields loaded into the Create/Edit agent dialog. */
export interface AgentEditableFields {
  readonly id: string;
  readonly role: AgentTypeId;
  readonly model: string;
  readonly displayName: string;
  readonly description: string;
  readonly cwd: string;
  readonly host: string;
  readonly tags: readonly string[];
  readonly keepAlive: boolean;
  readonly version: number | null;
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function asStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

/** Returns true when `raw` satisfies backend `AgentTypeId::parse` (no trimming or case-folding). */
export function isAgentTypeId(raw: string): raw is AgentTypeId {
  if (!raw || raw.length > MAX_AGENT_TYPE_ID_LEN || RESERVED_AGENT_TYPE_IDS.has(raw)) return false;
  const segs = raw.split('/');
  return segs.length <= MAX_AGENT_TYPE_DEPTH && segs.every((s) => AGENT_TYPE_SEG_RE.test(s));
}

function normalizeAgentTypes(items: readonly unknown[]): RegisteredAgentType[] {
  const byId = new Map<string, RegisteredAgentType>();
  for (const item of items) {
    if (!isObj(item) || typeof item['id'] !== 'string') continue;
    const id = item['id'];
    if (!isAgentTypeId(id) || byId.has(id)) continue;
    const ord = item['ui_order'];
    byId.set(id, {
      id,
      ui_order: typeof ord === 'number' && Number.isFinite(ord) ? ord : (id === 'lead' ? 0 : DEFAULT_AGENT_TYPE_UI_ORDER),
      supervisor: item['supervisor'] === true,
      builtin: item['builtin'] === true,
    });
  }
  return [...byId.values()].sort((a, b) =>
    a.ui_order !== b.ui_order ? (a.ui_order < b.ui_order ? -1 : 1) : (a.id < b.id ? -1 : 1));
}

/** Parses root-visible `agent_types` from `GET /api/agents` without scraping `agents` or `roles`. */
export function parseAgentTypesResponse(raw: unknown): RegisteredAgentType[] {
  return isObj(raw) && Array.isArray(raw['agent_types']) ? normalizeAgentTypes(raw['agent_types']) : [];
}

/** Builds `<imp-select>` options from `agent_types` (built-in fallback when empty), keeping `currentType` on edit. */
export function buildAgentTypeOptions(
  agentTypes: readonly RegisteredAgentType[],
  currentType = '',
): SelectOption[] {
  const registered = normalizeAgentTypes(agentTypes).map((t) => t.id);
  const base: readonly string[] = registered.length > 0 ? registered : BUILTIN_AGENT_TYPES;
  const cur = currentType.trim();
  const opts: SelectOption[] = isAgentTypeId(cur) && !base.includes(cur)
    ? [{ value: cur, label: `${cur} (current)` }]
    : [];
  for (const id of base) opts.push({ value: id, label: id });
  return opts;
}

/** Returns true for system-managed actor tags excluded from custom tag edits. */
export function isManagedAgentTag(tag: string): boolean {
  const low = tag.trim().toLowerCase();
  return MANAGED_TAGS.has(low) || MANAGED_TAG_PREFIXES.some((p) => low.startsWith(p));
}

/** Returns non-managed user-editable tags from an actor's tag list. */
export function extractCustomTags(tags: readonly string[]): string[] {
  return tags.map((t) => t.trim()).filter((t) => t.length > 0 && !isManagedAgentTag(t));
}

/** Parses and validates a comma-separated custom tag input string. */
export function parseCustomTags(raw: string): { readonly tags: string[]; readonly error: string | null } {
  const seen = new Set<string>();
  const parts = raw.split(',');
  for (const part of parts) {
    const t = part.trim();
    if (!t) continue;
    if (t.length > 64) return { tags: [], error: `Tag '${t}' exceeds 64 characters.` };
    if (/\s/.test(t)) return { tags: [], error: `Tag '${t}' must not contain whitespace.` };
    if (isManagedAgentTag(t)) return { tags: [], error: `Tag '${t}' is reserved and managed by the system.` };
    seen.add(t.toLowerCase());
  }
  if (seen.size > MAX_CUSTOM_TAGS) return { tags: [], error: `Maximum ${MAX_CUSTOM_TAGS} custom tags allowed.` };
  return { tags: [...seen].sort(), error: null };
}

/** Mirrors `impromptu_swarm::validate_new_agent_id` for immediate inline validation. */
export function validateAgentId(raw: string, existingIds: readonly string[] = []): string | null {
  if (!raw) return 'Agent ID is required.';
  if (/\s/.test(raw)) return 'Agent ID must not contain whitespace.';
  if (raw.startsWith('@')) return "Omit the leading '@' prefix.";
  if (raw.includes(':')) return "Omit namespace prefixes such as 'agent:' and ':' characters.";
  if (raw.length > MAX_AGENT_ID_LEN) return `Agent ID must be ${MAX_AGENT_ID_LEN} characters or fewer.`;
  if (!/^[A-Za-z0-9]/.test(raw)) return 'Agent ID must start with an ASCII letter or digit.';
  if (!/^[A-Za-z0-9_-]+$/.test(raw)) return "Use only ASCII letters, digits, '-' and '_'.";
  const low = raw.toLowerCase();
  if (RESERVED_AGENT_IDS.has(low)) return `Agent ID '${raw}' is reserved.`;
  if (existingIds.some((id) => id.toLowerCase() === low)) return `Agent '${raw}' already exists.`;
  return null;
}

/** Returns true when an agent is online/running or has an active turn or task. */
export function isAgentActive(agent: ClassifiedAgent, rawNode?: NodeRecord | null): boolean {
  if (agent.state === 'offline') return false;
  const meta = rawNode && isObj(rawNode.body['meta']) ? rawNode.body['meta'] : null;
  return agent.state === 'working'
    || Boolean(agent.activeForm)
    || Boolean(agent.workingOn)
    || meta?.['active_turn'] === true;
}

/** Deterministically deduplicates plugin-registered models by `id` (available only). */
export function dedupeModelOptions(raw: readonly RegisteredModelOption[]): RegisteredModelOption[] {
  const byId = new Map<string, RegisteredModelOption>();
  for (const item of raw) {
    const id = asStr(item.id);
    if (!id || item.available === false) continue;
    const source = asStr(item.source_plugin) || 'plugin';
    const label = asStr(item.label) || id;
    const provider = asStr(item.provider);
    const prev = byId.get(id);
    const srcSet = new Set<string>([...(prev?.sources ?? []), ...(item.sources ?? []), source]);
    if (prev && prev.source_plugin <= source) {
      byId.set(id, {
        ...prev,
        label: prev.label === prev.id && label !== id ? label : prev.label,
        ...(prev.provider ? {} : (provider ? { provider } : {})),
        sources: [...srcSet].sort(),
      });
    } else {
      byId.set(id, {
        id,
        label: label === id && prev && prev.label !== prev.id ? prev.label : label,
        source_plugin: source,
        ...(provider ? { provider } : (prev?.provider ? { provider: prev.provider } : {})),
        ...(item.tier ? { tier: item.tier } : {}),
        ...(item.status ? { status: item.status } : {}),
        available: true,
        sources: [...srcSet].sort(),
      });
    }
  }
  return [...byId.values()].sort((a, b) => {
    const pa = (a.provider ?? a.source_plugin).toLowerCase();
    const pb = (b.provider ?? b.source_plugin).toLowerCase();
    return pa.localeCompare(pb) || a.label.toLowerCase().localeCompare(b.label.toLowerCase()) || a.id.localeCompare(b.id);
  });
}

function formatOptionLabel(m: RegisteredModelOption, compact: boolean, dupLabels: ReadonlySet<string>): string {
  if (!m.label || m.label === m.id) return m.id;
  if (compact && !dupLabels.has(m.label.toLowerCase())) return m.label;
  return `${m.label} (${m.id})`;
}

/** Builds grouped `<imp-select>` entries from plugin-registered models, preserving an unregistered current model. */
export function buildModelSelectEntries(
  models: readonly RegisteredModelOption[],
  currentModel: string,
  filterQuery = '',
  compact = false,
): ModelSelectBuild {
  const deduped = dedupeModelOptions(models);
  const labelCounts = new Map<string, number>();
  for (const m of deduped) {
    const k = m.label.toLowerCase();
    labelCounts.set(k, (labelCounts.get(k) ?? 0) + 1);
  }
  const dupLabels = new Set([...labelCounts].filter(([, n]) => n > 1).map(([k]) => k));
  const cur = currentModel.trim();
  const q = filterQuery.trim().toLowerCase();
  const inCatalog = cur.length > 0 && deduped.some((m) => m.id === cur);
  const hasCurrentUnregistered = cur.length > 0 && !inCatalog;

  const matched = q
    ? deduped.filter((m) =>
        m.id === cur
        || m.id.toLowerCase().includes(q)
        || m.label.toLowerCase().includes(q)
        || (m.provider ?? '').toLowerCase().includes(q)
        || m.source_plugin.toLowerCase().includes(q))
    : deduped;

  const groups = new Map<string, SelectOption[]>();
  for (const m of matched) {
    const g = m.provider && m.provider.toLowerCase() !== m.source_plugin.toLowerCase()
      ? `${m.provider} · ${m.source_plugin}`
      : (m.provider || m.source_plugin);
    const list = groups.get(g) ?? [];
    list.push({ value: m.id, label: formatOptionLabel(m, compact, dupLabels) });
    groups.set(g, list);
  }

  const entries: SelectEntry[] = [];
  if (hasCurrentUnregistered) {
    entries.push({
      label: 'Current',
      options: [{ value: cur, label: `${cur} (unregistered)` }],
    });
  }
  for (const [label, options] of groups) {
    if (groups.size === 1 && !hasCurrentUnregistered) {
      entries.push(...options);
    } else {
      entries.push({ label, options });
    }
  }
  return {
    entries,
    hasCurrentUnregistered,
    emptyCatalog: deduped.length === 0,
    selectableCount: deduped.length,
  };
}

/** Clamps a dialog's selected model ID to selectable catalog entries (plus `preservedModel` when editing). */
export function clampModelSelection(
  cat: ModelCatalogSnapshot,
  preferred: string,
  mode: 'create' | 'edit' | 'model',
  preservedModel = '',
): string {
  const deduped = dedupeModelOptions(cat.models);
  const preserved = mode === 'create' ? '' : preservedModel.trim();
  if (deduped.length === 0) return preserved;
  const allowed = new Set(deduped.map((m) => m.id));
  if (preserved) allowed.add(preserved);
  const pref = preferred.trim();
  if (pref && allowed.has(pref)) return pref;
  if (mode !== 'create') return preserved;
  const def = (cat.defaultModel ?? '').trim();
  if (def && allowed.has(def)) return def;
  return deduped[0]?.id ?? '';
}

const latestInlineModel = new WeakMap<ImpSelect, string>();

/** Updates an inline `<imp-select>` in place for `row` and returns its base disabled state. */
export function syncInlineModelSelect(
  sel: ImpSelect,
  row: ClassifiedAgent,
  cat: ModelCatalogSnapshot,
  api: AgentsApiClient,
  offline = false,
): boolean {
  const built = buildModelSelectEntries(cat.models, row.model, '', true);
  const externalNoModel = Boolean(row.isPool && row.poolCommand && !row.model);
  const poolReadOnly = Boolean(
    row.isPool && (row.poolModelEditable === false || row.poolWritable === false || externalNoModel || !api.setRolePoolModel),
  );
  const isDisabled = built.emptyCatalog || poolReadOnly || offline;
  sel.size = 'sm';
  sel.dataset['action'] = 'change-agent-model';
  sel.dataset['agentId'] = row.id;
  if (row.isPool) {
    sel.dataset['pool'] = 'true';
    sel.dataset['poolRole'] = row.role;
  } else {
    delete sel.dataset['pool'];
    delete sel.dataset['poolRole'];
  }
  sel.dataset['emptyCatalog'] = built.emptyCatalog ? 'true' : 'false';
  sel.setAttribute('aria-label', row.isPool ? `Default model for @${row.role} pool` : `Model for @${row.id}`);
  sel.placeholder = externalNoModel
    ? 'External command'
    : (built.emptyCatalog ? 'No models registered' : 'Select model');
  sel.options = built.entries;
  latestInlineModel.set(sel, row.model);
  if (!sel.loading) sel.value = row.model;
  sel.disabled = isDisabled || sel.loading;
  const readonlyReason = row.poolReadonlyReason
    || (externalNoModel ? 'External command pool has no configured model' : 'Config file is read-only');
  sel.title = offline
    ? 'Unavailable offline'
    : externalNoModel
      ? readonlyReason
    : (built.emptyCatalog
      ? (row.model ? `${row.model} — no enabled plugin registers models` : 'No enabled plugin registers models')
      : (poolReadOnly
        ? (row.model ? `${row.model} — ${readonlyReason}` : readonlyReason)
        : (built.hasCurrentUnregistered ? `${row.model} (unregistered)` : (row.model || 'Select model'))));
  return isDisabled;
}

/** Persists an inline `<imp-select>` model change for an agent or role-pool row. */
export function commitInlineModelChange(
  sel: ImpSelect,
  ev: Event,
  sig: AbortSignal,
  row: ClassifiedAgent,
  api: AgentsApiClient,
  curModel: string,
  isDisabled: boolean,
  onSaved: (payload: AgentMutationPayload, settle?: (o: ToastOptions) => void) => void,
  onPoolSaved?: (payload: RolePoolMutationPayload, settle?: (o: ToastOptions) => void) => void,
): void {
  if (sel.loading || sig.aborted) return;
  const nextModel = String((ev as CustomEvent<{ value?: string }>).detail?.value ?? sel.value).trim();
  if (!nextModel || nextModel === curModel || isDisabled) { sel.value = curModel; return; }
  const isPool = Boolean(row.isPool && api.setRolePoolModel);
  const label = isPool ? 'default model' : 'model';
  const target = isPool ? row.role : row.id;
  const toasts = createWorkingToasts(sel.ownerDocument, sig);
  const wt = toasts.open(`Updating ${label} for @${target}\u2026`, nextModel);
  latestInlineModel.set(sel, curModel);
  sel.value = nextModel;
  sel.loading = true;
  sel.disabled = true;
  const finish = (err: string | null, status = 0): boolean => {
    if (sig.aborted) { toasts.dismiss(wt); return false; }
    sel.loading = false;
    sel.disabled = isDisabled;
    if (err !== null) {
      sel.value = latestInlineModel.get(sel) ?? curModel;
      toasts.settle(wt, { tone: status === 409 ? 'warn' : 'danger', message: `Could not update ${label} for @${row.id}: ${err}` });
      return false;
    }
    return true;
  };
  let settled = false;
  const settle = (o: ToastOptions): void => { settled = true; toasts.settle(wt, o); };
  const onErr = (e: unknown): void => { finish(e instanceof Error ? e.message : String(e)); };
  if (isPool) {
    api.setRolePoolModel!(row.role, nextModel, sig).then((res) => {
      if (finish(res.ok ? null : res.error, res.status) && res.ok) {
        onPoolSaved?.(res.data, settle);
        if (!settled) settle({ tone: 'ok', message: `Updated default model for @${row.role} to ${nextModel}` });
      }
    }, onErr);
  } else {
    api.setAgentModel(row.id, nextModel, sig).then((res) => {
      if (finish(res.ok ? null : res.error, res.status) && res.ok) {
        onSaved(res.data, settle);
        if (!settled) settle({ tone: 'ok', message: `Updated model for @${row.id}` });
      }
    }, onErr);
  }
}

/** Stable digest of a model catalog snapshot for row-sync memoization. */
export function catalogDigest(cat: ModelCatalogSnapshot): string {
  return `${cat.loaded ? 1 : 0}:${cat.models.map((m) => `${m.id}\x01${m.label}\x01${m.source_plugin}`).join('\x02')}`;
}

/** Reuses a row's inline `<imp-select>` and optional quota button in place. */
export function syncRowModelControls(
  doc: Document,
  slot: { modelSel?: ImpSelect; modelDis?: boolean; quotaBtn?: ImpButton },
  row: ClassifiedAgent,
  cat: ModelCatalogSnapshot,
  api: AgentsApiClient,
  offline: boolean,
  mkQuota: (agentId: string, label: string) => ImpButton,
): readonly HTMLElement[] {
  const sel = (slot.modelSel ??= doc.createElement('imp-select') as ImpSelect);
  slot.modelDis = syncInlineModelSelect(sel, row, cat, api, offline);
  if (!row.model) return [sel];
  const lbl = `View quota for ${row.model}`;
  let qBtn = slot.quotaBtn;
  if (!qBtn) {
    qBtn = slot.quotaBtn = mkQuota(row.id, lbl);
    qBtn.className = 'swarm-agent-model-link';
  } else {
    qBtn.dataset['agentId'] = row.id;
    qBtn.setAttribute('aria-label', lbl);
    qBtn.title = lbl;
  }
  qBtn.dataset['model'] = row.model;
  qBtn.tone = row.poolRisk ?? 'neutral';
  return [sel, qBtn];
}

/** Builds an inline `<imp-select>` model switcher for an agent or role-pool row. */
export function createInlineModelSelect(
  doc: Document,
  sig: AbortSignal,
  row: ClassifiedAgent,
  cat: ModelCatalogSnapshot,
  api: AgentsApiClient,
  getCurrentModel: () => string,
  onSaved: (payload: AgentMutationPayload) => void,
  onPoolSaved?: (payload: RolePoolMutationPayload) => void,
  offline = false,
): ImpSelect {
  const sel = doc.createElement('imp-select') as ImpSelect;
  const isDisabled = syncInlineModelSelect(sel, row, cat, api, offline);
  const stop = (ev: Event): void => { ev.stopPropagation(); };
  sel.addEventListener('click', stop, { signal: sig });
  sel.addEventListener('dblclick', stop, { signal: sig });
  sel.addEventListener('keydown', (ev) => {
    if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp' || ev.key === 'Enter' || ev.key === ' ' || (ev.key === 'Escape' && sel.open)) {
      ev.stopPropagation();
    }
  }, { signal: sig });
  sel.addEventListener('imp-change', (ev) => {
    ev.stopPropagation();
    commitInlineModelChange(sel, ev, sig, row, api, getCurrentModel(), isDisabled, onSaved, onPoolSaved);
  }, { signal: sig });
  return sel;
}

/** Converts an `/api/agents*` record into a `NodeRecord` for immediate UI sync. */
export function agentRecordToNode(rec: AgentApiRecord): NodeRecord | null {
  const id = asStr(rec.id).replace(/^agent:/, '');
  if (!id) return null;
  const spec: Record<string, JsonValue> = isObj(rec.spec) ? { ...(rec.spec as JsonObject) } : {};
  const flatModel = asStr(rec.model);
  if (flatModel && !asStr(spec['model'])) spec['model'] = flatModel;
  const flatRole = asStr(rec.role);
  if (flatRole && !asStr(spec['role'])) spec['role'] = flatRole;
  const meta: JsonObject = isObj(rec.meta) ? (rec.meta as JsonObject) : {};
  const body: Record<string, JsonValue> = { spec, meta };
  const flatStatus = asStr(rec.status);
  if (flatStatus && flatStatus !== 'idle' && !asStr(meta['status'])) {
    body['status'] = flatStatus;
  }
  if (Array.isArray(rec.endpoints) && rec.endpoints.length > 0) {
    body['endpoints'] = rec.endpoints.map(String);
  }
  if (typeof rec.heartbeat_ms === 'number' && Number.isFinite(rec.heartbeat_ms)) {
    body['heartbeat_ms'] = rec.heartbeat_ms;
  }
  return {
    id: asStr(rec.actor_id) || `agent:${id}`,
    tags: Array.isArray(rec.tags) ? rec.tags.map(String) : ['actor', 'agent'],
    owner: asStr(rec.owner) || 'human:owner',
    body,
    version: typeof rec.version === 'number' && Number.isFinite(rec.version) ? rec.version : 1,
    updated_at: typeof rec.updated_at === 'number' && Number.isFinite(rec.updated_at) ? rec.updated_at : Date.now(),
    deleted: false,
  };
}

/** Extracts editable agent fields preferring `spec` over runtime `meta`. */
export function readAgentEditableFields(
  agent: Pick<ClassifiedAgent, 'id' | 'role' | 'model' | 'host' | 'tags'>,
  rawNode: NodeRecord | null,
): AgentEditableFields {
  const spec = rawNode && isObj(rawNode.body['spec']) ? rawNode.body['spec'] : null;
  const meta = rawNode && isObj(rawNode.body['meta']) ? rawNode.body['meta'] : null;
  const role: AgentTypeId = [asStr(spec?.['role']), agent.role.trim()].find(isAgentTypeId) ?? 'worker';
  const keepAlive = typeof spec?.['keep_alive'] === 'boolean'
    ? spec['keep_alive']
    : (rawNode ? rawNode.tags.includes('standing') || !rawNode.tags.includes('ephemeral') : true);
  return {
    id: agent.id,
    role,
    model: agent.model,
    displayName: asStr(spec?.['display_name'] ?? meta?.['display_name']),
    description: asStr(spec?.['description'] ?? meta?.['description']),
    cwd: asStr(spec?.['cwd'] ?? meta?.['cwd']),
    host: asStr(spec?.['host']) || agent.host,
    tags: extractCustomTags(rawNode ? rawNode.tags : agent.tags),
    keepAlive,
    version: rawNode ? rawNode.version : null,
  };
}

function parseCatalogResponse(raw: unknown): ModelCatalogSnapshot {
  const obj = isObj(raw) ? raw : {};
  const list = Array.isArray(obj['models']) ? obj['models'] : [];
  const parsed: RegisteredModelOption[] = [];
  for (const item of list) {
    if (!isObj(item)) continue;
    const id = asStr(item['id']);
    if (!id) continue;
    const provider = asStr(item['provider']);
    const tier = asStr(item['tier']);
    const status = asStr(item['status']);
    const sources = Array.isArray(item['sources']) ? item['sources'].map(asStr).filter(Boolean) : [];
    parsed.push({
      id,
      label: asStr(item['label']) || id,
      source_plugin: asStr(item['source_plugin']) || 'plugin',
      ...(provider ? { provider } : {}),
      ...(tier ? { tier } : {}),
      ...(status ? { status } : {}),
      available: item['available'] !== false,
      ...(sources.length ? { sources } : {}),
    });
  }
  const models = dedupeModelOptions(parsed);
  const srcPlugins = Array.isArray(obj['source_plugins'])
    ? obj['source_plugins'].map(asStr).filter(Boolean)
    : [...new Set(models.map((m) => m.source_plugin))].sort();
  const providers: ReadyModelProvider[] = [];
  if (Array.isArray(obj['providers'])) {
    for (const p of obj['providers']) {
      if (!isObj(p)) continue;
      const pid = asStr(p['id']);
      if (pid) providers.push({ id: pid, label: asStr(p['label']) || pid });
    }
  }
  const def = asStr(obj['default_model']);
  return {
    models,
    defaultModel: def || null,
    sourcePlugins: srcPlugins,
    ...(providers.length ? { providers } : {}),
    loaded: true,
    error: null,
  };
}

/** Creates an `ImpClient`-backed `AgentsApiClient` honoring optional `store_id`. */
export function createHttpAgentsApi(opts: {
  readonly client?: ImpClient;
  readonly fetch?: typeof globalThis.fetch;
  readonly cache?: SwarmOfflineCacheLike | null;
  readonly getStoreId?: () => string;
  readonly isOffline?: () => boolean;
} = {}): AgentsApiClient {
  const client = opts.client ?? (opts.fetch ? createImpClient({ fetch: opts.fetch }) : null);
  const getCl = (): ImpClient | null => client ?? (typeof globalThis.fetch === 'function' ? getDefaultImpClient() : null);
  const getSid = (): string => opts.getStoreId?.().trim() ?? '';
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.cache !== undefined ? opts.cache : (opts.fetch ? null : getSharedOfflineCache());
  const withStore = (path: string, extra?: Record<string, string>): string => {
    const sp = new URLSearchParams(extra);
    const sid = getSid();
    if (sid && sid !== 'default') sp.set('store_id', sid);
    const qs = sp.toString();
    return qs ? `${path}?${qs}` : path;
  };
  const call = async <T>(
    method: string,
    url: string,
    body: unknown,
    signal: AbortSignal | undefined,
    map: (v: unknown) => T,
  ): Promise<AgentsApiResult<T>> => {
    if (method !== 'GET' && opts.isOffline?.()) {
      return { ok: false, status: 0, error: 'Unavailable offline', code: 'E_OFFLINE_ONE_WAY' };
    }
    const activeClient = getCl();
    if (!activeClient) return { ok: false, status: 0, error: 'HTTP transport unavailable.' };
    const sid = getSid(), cache = cacheOf();
    try {
      let ok: boolean, status: number, text: string, json: unknown = null;
      if (method === 'GET') {
        const r = await singleFlightGet(activeClient, url, { storeId: sid, signal, cache });
        ok = r.ok; status = r.status; text = r.text; json = r.json;
      } else {
        const res = await swarmFetch(activeClient, url, {
          method,
          cache: 'no-store',
          ...(signal ? { signal } : {}),
          headers: body !== undefined
            ? { 'content-type': 'application/json', accept: 'application/json' }
            : { accept: 'application/json' },
          ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
        });
        ok = res.ok; status = res.status;
        if (status === 401) wipeSwarmAuth(cache, sid);
        text = await res.text();
        if (text) { try { json = JSON.parse(text); } catch { json = null; } }
        if (ok) {
          invalidateSwarmGet(activeClient, '/api/agents');
          invalidateSwarmGet(activeClient, '/api/roles/pools');
          if (url.includes('/setup/models') || url.includes('/model')) {
            invalidateSwarmGet(activeClient, '/api/models/catalog');
          }
        }
      }
      if (!ok) {
        const msg = (isObj(json) && asStr(json['error'])) || text.trim() || `Request failed (HTTP ${status})`;
        return { ok: false, status, error: msg };
      }
      return { ok: true, status, data: map(json) };
    } catch (err: unknown) {
      return { ok: false, status: 0, error: err instanceof Error ? err.message : String(err) };
    }
  };
  const mapMutation = (v: unknown): AgentMutationPayload => {
    const o = isObj(v) ? v : {};
    const ag = isObj(o['agent']) ? (o['agent'] as unknown as AgentApiRecord) : { id: asStr(o['principal']) };
    const warning = asStr(o['warning']);
    return {
      agent: ag,
      ...(typeof o['spawned'] === 'boolean' ? { spawned: o['spawned'] } : {}),
      ...(warning ? { warning } : {}),
    };
  };
  const callSnap = <T>(
    snapName: string,
    path: string,
    signal: AbortSignal | undefined,
    map: (v: unknown) => T,
    fetch?: (path: string, init?: RequestInit) => Promise<Response>,
    onPromote?: () => void,
  ) => fetchSwarmSnap({ client: getCl(), url: withStore(path), snapName, storeId: getSid(), cache: cacheOf(), signal, fetch, onPromote, map });
  return {
    peekModelCatalog: () => peekSwarmSnap(cacheOf(), 'models_catalog', getSid(), parseCatalogResponse),
    getModelCatalog: (signal, fetch, onPromote) => callSnap('models_catalog', '/api/models/catalog', signal, parseCatalogResponse, fetch, onPromote),
    getAgent: (id, signal) => call('GET', withStore(`/api/agents/${encodeURIComponent(id)}`), undefined, signal, (v) => ({
      agent: mapMutation(v).agent,
      ...(isObj(v) && Array.isArray(v['agent_types']) ? { agentTypes: parseAgentTypesResponse(v) } : {}),
    })),
    listAgents: (signal) => call('GET', withStore('/api/agents'), undefined, signal, (v) => {
      if (!isObj(v) || !Array.isArray(v['agents'])) {
        throw new Error('Malformed /api/agents response');
      }
      const out: NodeRecord[] = [];
      for (const item of v['agents']) {
        if (!isObj(item)) continue;
        const node = agentRecordToNode(item as unknown as AgentApiRecord);
        if (node && !hasNonActorTag(node.tags)) out.push(node);
      }
      return out;
    }),
    getAgentTypes: (signal) => call('GET', withStore('/api/agents'), undefined, signal, parseAgentTypesResponse),
    createAgent: (input, signal) => call('POST', withStore('/api/agents'), input, signal, mapMutation),
    updateAgent: (id, patch, signal) => call('PATCH', withStore(`/api/agents/${encodeURIComponent(id)}`), patch, signal, mapMutation),
    setAgentModel: (id, model, signal) => call('POST', withStore(`/api/agents/${encodeURIComponent(id)}/model`), { model }, signal, mapMutation),
    addProviderModel: (plugin, model, signal) => call(
      'POST',
      withStore(`/api/plugins/${encodeURIComponent(plugin.trim())}/setup/models`),
      { action: 'add', model: model.trim() },
      signal,
      (v) => {
        const o = isObj(v) ? v : {};
        const p = asStr(o['plugin']) || plugin.trim();
        const m = asStr(o['model']) || model.trim();
        return { plugin: p, model: m };
      },
    ),
    deleteAgent: (id, delOpts, signal) => call(
      'DELETE',
      withStore(agentOrPoolApiPath(id), delOpts?.force ? { force: 'true' } : undefined),
      undefined,
      signal,
      (v) => {
        const o = isObj(v) ? v : {};
        return {
          deleted: o['deleted'] !== false,
          ...(typeof o['was_active'] === 'boolean' ? { was_active: o['was_active'] } : {}),
          ...(typeof o['was_online'] === 'boolean' ? { was_online: o['was_online'] } : {}),
          ...(typeof o['cleaned_edges'] === 'number' ? { cleaned_edges: o['cleaned_edges'] } : {}),
          ...(isObj(o['snapshot']) ? { snapshot: parseRolePools(o['snapshot']) } : {}),
        };
      },
    ),
    stopAgent: (id, stopOpts, signal) => call(
      'POST',
      withStore(`${agentOrPoolApiPath(id)}/stop`),
      stopOpts?.reason ? { reason: stopOpts.reason } : {},
      signal,
      (v) => parseAgentLifecycle(v, id, 'stop'),
    ),
    resumeAgent: (id, signal) => call(
      'POST',
      withStore(`${agentOrPoolApiPath(id)}/resume`),
      {},
      signal,
      (v) => parseAgentLifecycle(v, id, 'resume'),
    ),
    peekRolePools: () => peekSwarmSnap(cacheOf(), 'role_pools', getSid(), parseRolePools),
    getRolePools: (signal, fetch, onPromote) => callSnap('role_pools', '/api/roles/pools', signal, parseRolePools, fetch, onPromote),
    setRolePoolModel: (role, model, signal) => call(
      'POST',
      withStore(`/api/roles/pools/${encodeURIComponent(role.trim())}/model`),
      { model },
      signal,
      (v) => parseRolePoolMutation(v, role, model),
    ),
  };
}

/** Callbacks and state readers wired into `createAgentCrudController`. */
export interface AgentCrudDeps {
  readonly api: AgentsApiClient;
  readonly getCatalog: () => ModelCatalogSnapshot;
  readonly refreshCatalog: () => Promise<ModelCatalogSnapshot>;
  readonly getExistingIds: () => readonly string[];
  readonly getStoreId?: () => string;
  readonly isOffline?: () => boolean;
  readonly onUpserted: (payload: AgentMutationPayload, mode: 'create' | 'edit' | 'model') => void;
  readonly onPoolUpdated?: (payload: RolePoolMutationPayload) => void;
  readonly onDeleted: (agentId: string, prevVersion: number, result: AgentDeletePayload) => void;
  readonly onInspect: (agentId: string) => void;
  readonly onMention: (agentId: string) => void;
  readonly onOpenQuota: (model: string) => void;
  readonly onOpenProviders?: () => void;
  readonly getLifecycleMenuItems?: (agent: ClassifiedAgent, rawNode: NodeRecord | null) => readonly MenuItem[];
}

/** Controller exposing Create, Edit, Delete, and row-menu triggers plus teardown. */
export interface AgentCrudController {
  readonly elements: readonly HTMLElement[];
  openCreate(): void;
  openEdit(agent: ClassifiedAgent, rawNode: NodeRecord | null): void;
  openModel(agent: ClassifiedAgent, rawNode: NodeRecord | null): void;
  openDelete(agent: ClassifiedAgent, rawNode: NodeRecord | null): void;
  openRowMenu(anchor: HTMLElement, agent: ClassifiedAgent, rawNode: NodeRecord | null): void;
  syncCatalog(catalog: ModelCatalogSnapshot): void;
  syncOffline(): void;
}

type FormMode = 'create' | 'edit' | 'model';

function mkField(doc: Document, label: string, control: HTMLElement, hint = ''): ImpField {
  const f = doc.createElement('imp-field') as ImpField;
  f.label = label;
  if (hint) f.hint = hint;
  f.appendChild(control);
  return f;
}

function mkInput(doc: Document, name: string, placeholder: string): ImpInput {
  const el = doc.createElement('imp-input') as ImpInput;
  el.name = name;
  el.size = 'sm';
  el.placeholder = placeholder;
  el.dataset['field'] = name;
  return el;
}

function mkActions(doc: Document, ...btns: HTMLElement[]): ImpStack {
  const row = doc.createElement('imp-stack') as ImpStack;
  row.direction = 'row';
  row.gap = '2';
  row.justify = 'end';
  row.wrap = true;
  row.append(...btns);
  return row;
}

/** Mounts reusable Create/Edit, Delete-confirm, and overflow-menu UI for agents. */
export function createAgentCrudController(
  doc: Document,
  sig: AbortSignal,
  deps: AgentCrudDeps,
): AgentCrudController {
  defineButton(); defineCallout(); defineCheckbox(); defineField();
  defineInput(); defineStack(); defineTextarea();

  // --- Shared Create / Edit / Change-Model Dialog ---
  const formDlg = doc.createElement('imp-dialog') as ImpDialog;
  formDlg.dataset['part'] = 'agent-form-dialog';
  formDlg.size = 'md';

  const form = doc.createElement('form');
  form.noValidate = true;
  const fields = doc.createElement('imp-stack') as ImpStack;
  fields.gap = '2';

  const errBox = doc.createElement('imp-callout') as ImpCallout;
  errBox.tone = 'danger';
  errBox.dataset['part'] = 'form-error';
  errBox.hidden = true;
  const errText = doc.createElement('span');
  errBox.appendChild(errText);

  const idInput = mkInput(doc, 'id', 'e.g. worker-docs');
  const idField = mkField(doc, 'Agent ID', idInput, "Letters, digits, '-' or '_'; no '@' or 'agent:' prefix.");
  idField.required = true;

  const roleSelect = doc.createElement('imp-select') as ImpSelect;
  roleSelect.name = 'role';
  roleSelect.size = 'sm';
  roleSelect.dataset['field'] = 'role';
  roleSelect.setAttribute('aria-label', 'Role');
  const roleField = mkField(doc, 'Role', roleSelect);

  const modelStack = doc.createElement('imp-stack') as ImpStack;
  modelStack.gap = '1';
  const modelFilter = mkInput(doc, 'model-filter', 'Filter registered models…');
  modelFilter.type = 'search';
  modelFilter.clearable = true;
  modelFilter.hidden = true;
  modelFilter.setAttribute('aria-label', 'Filter models');
  const modelSelect = doc.createElement('imp-select') as ImpSelect;
  modelSelect.name = 'model';
  modelSelect.size = 'sm';
  modelSelect.dataset['field'] = 'model';
  modelSelect.setAttribute('aria-label', 'Model');
  const cfgProvidersBtn = doc.createElement('imp-button') as ImpButton;
  cfgProvidersBtn.variant = 'secondary';
  cfgProvidersBtn.size = 'sm';
  cfgProvidersBtn.type = 'button';
  cfgProvidersBtn.dataset['action'] = 'configure-model-providers';
  cfgProvidersBtn.textContent = 'Configure Model Providers';
  cfgProvidersBtn.hidden = !deps.onOpenProviders;
  cfgProvidersBtn.addEventListener('click', () => {
    if (busy || !deps.onOpenProviders) return;
    formDlg.open = false;
    deps.onOpenProviders();
  }, { signal: sig });
  const addCustomToggleBtn = doc.createElement('imp-button') as ImpButton;
  addCustomToggleBtn.variant = 'ghost';
  addCustomToggleBtn.size = 'sm';
  addCustomToggleBtn.type = 'button';
  addCustomToggleBtn.dataset['action'] = 'toggle-add-custom-model';
  addCustomToggleBtn.textContent = '+ Add custom model';
  addCustomToggleBtn.hidden = true;
  addCustomToggleBtn.setAttribute('aria-expanded', 'false');
  const customProvSelect = doc.createElement('imp-select') as ImpSelect;
  customProvSelect.name = 'custom_model_provider';
  customProvSelect.size = 'sm';
  customProvSelect.dataset['field'] = 'custom-model-provider';
  customProvSelect.setAttribute('aria-label', 'Provider for custom model');
  customProvSelect.hidden = true;
  const customModelInput = mkInput(doc, 'custom_model_id', 'Model ID (e.g. my-model)');
  customModelInput.dataset['field'] = 'custom-model-id';
  customModelInput.setAttribute('aria-label', 'Custom model ID');
  const customModelAddBtn = doc.createElement('imp-button') as ImpButton;
  customModelAddBtn.variant = 'secondary';
  customModelAddBtn.size = 'sm';
  customModelAddBtn.type = 'button';
  customModelAddBtn.dataset['action'] = 'add-custom-model';
  customModelAddBtn.textContent = 'Add';
  const customModelRow = doc.createElement('imp-stack') as ImpStack;
  customModelRow.direction = 'row';
  customModelRow.gap = '2';
  customModelRow.align = 'center';
  customModelRow.wrap = true;
  customModelRow.dataset['part'] = 'add-custom-model-row';
  customModelRow.hidden = true;
  customModelRow.append(customProvSelect, customModelInput, customModelAddBtn);
  let readyProviders: ReadyModelProvider[] = [];
  let addingCustom = false;
  let suppressOwnRev = false;
  const setCustomOpen = (open: boolean): void => {
    customModelRow.hidden = !open;
    addCustomToggleBtn.setAttribute('aria-expanded', String(open));
    addCustomToggleBtn.textContent = open ? 'Cancel custom model' : '+ Add custom model';
    if (open) customModelInput.focus?.();
  };
  addCustomToggleBtn.addEventListener('imp-action', () => {
    if (busy || addingCustom) return;
    setCustomOpen(Boolean(customModelRow.hidden));
  }, { signal: sig });
  const cfgProvidersRow = doc.createElement('imp-stack') as ImpStack;
  cfgProvidersRow.direction = 'row';
  cfgProvidersRow.gap = '2';
  cfgProvidersRow.wrap = true;
  cfgProvidersRow.justify = 'start';
  cfgProvidersRow.hidden = !deps.onOpenProviders;
  cfgProvidersRow.append(addCustomToggleBtn, cfgProvidersBtn);
  modelStack.append(modelFilter, modelSelect, customModelRow, cfgProvidersRow);
  const modelField = mkField(doc, 'Model', modelStack);

  const nameInput = mkInput(doc, 'display_name', 'Optional human-friendly name');
  const nameField = mkField(doc, 'Display name', nameInput);

  const descInput = doc.createElement('imp-textarea') as ImpTextarea;
  descInput.name = 'description';
  descInput.rows = 2;
  descInput.placeholder = 'Optional purpose or specialty notes';
  descInput.dataset['field'] = 'description';
  const descField = mkField(doc, 'Description', descInput);

  const cwdInput = mkInput(doc, 'cwd', 'Optional working directory path');
  const cwdField = mkField(doc, 'Working directory', cwdInput);

  const hostInput = mkInput(doc, 'host', 'Optional host label');
  const hostField = mkField(doc, 'Host', hostInput);

  const tagsInput = mkInput(doc, 'tags', 'Comma-separated, e.g. rust, ui');
  const tagsField = mkField(doc, 'Tags', tagsInput);

  const keepAliveChk = doc.createElement('imp-checkbox') as ImpCheckbox;
  keepAliveChk.dataset['field'] = 'keep_alive';
  keepAliveChk.appendChild(doc.createTextNode('Keep alive (standing agent)'));

  const spawnChk = doc.createElement('imp-checkbox') as ImpCheckbox;
  spawnChk.dataset['field'] = 'spawn';
  spawnChk.appendChild(doc.createTextNode('Start agent now (if a supervisor is online)'));

  const cancelBtn = doc.createElement('imp-button') as ImpButton;
  cancelBtn.variant = 'ghost';
  cancelBtn.size = 'sm';
  cancelBtn.type = 'button';
  cancelBtn.dataset['action'] = 'cancel-agent-form';
  cancelBtn.textContent = 'Cancel';

  const submitBtn = doc.createElement('imp-button') as ImpButton;
  submitBtn.variant = 'primary';
  submitBtn.size = 'sm';
  submitBtn.type = 'submit';
  submitBtn.dataset['action'] = 'submit-agent-form';
  submitBtn.textContent = 'Save';

  const metaFields = [nameField, descField, cwdField, hostField, tagsField, keepAliveChk];
  fields.append(errBox, idField, roleField, modelField, ...metaFields, spawnChk, mkActions(doc, cancelBtn, submitBtn));
  form.appendChild(fields);
  formDlg.appendChild(form);

  let mode: FormMode = 'create';
  let editing: AgentEditableFields | null = null;
  let editingPoolRole: string | null = null;
  let busy = false;
  let agentTypes: readonly RegisteredAgentType[] = [];
  let agentTypesStore = '';
  let roleFetchSeq = 0;
  let specFetchSeq = 0;
  let specHydrated = true;
  let specPending: Promise<void> | null = null;
  let editSeed: AgentEditableFields | null = null;
  let editSeedModelSel = '';
  let roleOptions: readonly SelectOption[] = [];
  let roleOptionsKey = '';
  const readStoreKey = (): string => deps.getStoreId?.().trim() || 'default';

  const applyRoleOptions = (preferred: string): void => {
    const preserved = mode === 'edit' ? (editing?.role ?? '') : '';
    const opts = buildAgentTypeOptions(agentTypes, preserved);
    const key = opts.map((o) => `${o.value}\0${o.label}`).join('\n');
    roleOptions = opts;
    if (key !== roleOptionsKey) {
      roleOptionsKey = key;
      roleSelect.options = opts;
    }
    const has = (v: string): boolean => Boolean(v) && opts.some((o) => o.value === v);
    roleSelect.value = [preferred.trim(), preserved, 'worker'].find(has) ?? opts[0]?.value ?? '';
  };
  applyRoleOptions('worker');

  const setFormError = (msg: string): void => {
    errText.textContent = msg;
    errBox.hidden = !msg;
  };

  const resolveReadyProviders = (cat: ModelCatalogSnapshot): ReadyModelProvider[] => {
    if (cat.providers && cat.providers.length > 0) return [...cat.providers];
    const map = new Map<string, string>();
    for (const m of cat.models) {
      const p = m.source_plugin.trim();
      if (!p || p === 'models' || p === 'agents' || p === 'plugin' || map.has(p)) continue;
      map.set(p, m.provider?.trim() || p);
    }
    return [...map.entries()].map(([id, label]) => ({ id, label }));
  };

  const applyModelOptions = (cat: ModelCatalogSnapshot, preferred: string): void => {
    const built = buildModelSelectEntries(cat.models, mode === 'create' ? '' : (editing?.model ?? ''), modelFilter.value);
    modelFilter.hidden = built.selectableCount <= MODEL_FILTER_THRESHOLD;
    modelSelect.options = built.entries;
    modelSelect.disabled = busy || built.emptyCatalog;
    modelSelect.dataset['emptyCatalog'] = built.emptyCatalog ? 'true' : 'false';
    if (built.emptyCatalog) {
      modelSelect.placeholder = 'No models registered';
      modelSelect.value = mode === 'create' ? '' : (editing?.model ?? '');
      modelField.hint = mode === 'create'
        ? 'No provider models are ready yet. Enable and sign in to a provider to choose a model.'
        : 'No provider models are ready yet. Existing model is preserved.';
      cfgProvidersBtn.variant = 'secondary';
    } else {
      modelSelect.placeholder = 'Select a model';
      modelSelect.value = clampModelSelection(cat, preferred, mode, editing?.model ?? '');
      const srcNote = cat.sourcePlugins.length ? `Registered by: ${cat.sourcePlugins.join(', ')}.` : '';
      modelField.hint = built.hasCurrentUnregistered
        ? `Current model is no longer registered. ${srcNote}`.trim()
        : srcNote;
      cfgProvidersBtn.variant = 'ghost';
    }
    readyProviders = deps.api.addProviderModel ? resolveReadyProviders(cat) : [];
    const canAddCustom = readyProviders.length > 0;
    addCustomToggleBtn.hidden = !canAddCustom;
    cfgProvidersRow.hidden = !deps.onOpenProviders && !canAddCustom;
    if (canAddCustom) {
      const prevProv = customProvSelect.value.trim();
      customProvSelect.options = readyProviders.map((p) => ({ value: p.id, label: p.label }));
      customProvSelect.hidden = readyProviders.length <= 1;
      const curScheme = modelSelect.value.split(/[/:]/)[0] ?? '';
      customProvSelect.value = readyProviders.some((p) => p.id === prevProv)
        ? prevProv
        : (readyProviders.some((p) => p.id === curScheme) ? curScheme : readyProviders[0]!.id);
    } else if (!customModelRow.hidden) {
      setCustomOpen(false);
    }
    if (mode === 'model') submitBtn.disabled = busy || built.emptyCatalog || Boolean(deps.isOffline?.());
  };

  const setBusy = (next: boolean): void => {
    busy = next;
    const off = Boolean(deps.isOffline?.());
    formDlg.loading = next;
    submitBtn.loading = next;
    submitBtn.disabled = next || off || (mode === 'model' && modelSelect.dataset['emptyCatalog'] === 'true');
    submitBtn.title = off ? 'Unavailable offline' : '';
    cancelBtn.disabled = next;
    cfgProvidersBtn.disabled = next;
    const cDis = next || off || addingCustom;
    addCustomToggleBtn.disabled = cDis;
    customProvSelect.disabled = cDis;
    customModelInput.disabled = cDis;
    customModelAddBtn.disabled = cDis;
  };

  const submitCustomModel = (): void => {
    if (busy || addingCustom || !deps.api.addProviderModel || !readyProviders.length) return;
    if (deps.isOffline?.()) {
      setFormError('Unavailable offline.');
      return;
    }
    const raw = customModelInput.value.trim();
    if (!raw) {
      modelField.error = 'Enter a model ID to add.';
      return;
    }
    modelField.error = '';
    setFormError('');
    const sep = raw.search(/[/:]/);
    const prefixed = sep > 0 ? raw.slice(0, sep).trim() : '';
    const plugin = readyProviders.some((p) => p.id === prefixed)
      ? prefixed
      : (customProvSelect.value.trim() || readyProviders[0]!.id);
    addingCustom = true;
    customModelAddBtn.loading = true;
    customModelAddBtn.disabled = true;
    customModelInput.disabled = true;
    customProvSelect.disabled = true;
    addCustomToggleBtn.disabled = true;
    const curSeq = specFetchSeq;
    void (async () => {
      try {
        const res = await deps.api.addProviderModel!(plugin, raw, sig);
        if (sig.aborted || !formDlg.open || curSeq !== specFetchSeq) return;
        if (!res.ok) {
          modelField.error = res.error;
          return;
        }
        const addedId = res.data.model;
        customModelInput.value = '';
        setCustomOpen(false);
        const fresh = await deps.refreshCatalog();
        if (sig.aborted || !formDlg.open || curSeq !== specFetchSeq) return;
        const provLabel = readyProviders.find((p) => p.id === plugin)?.label ?? plugin;
        const effective = fresh.models.some((m) => m.id === addedId)
          ? fresh
          : {
              ...fresh,
              models: [...fresh.models, { id: addedId, label: addedId, provider: provLabel, source_plugin: plugin, available: true }],
            };
        applyModelOptions(effective, addedId);
        if (typeof CustomEvent === 'function' && typeof doc.dispatchEvent === 'function') {
          suppressOwnRev = true;
          try {
            doc.dispatchEvent(new CustomEvent('imp-domain-rev', {
              detail: { storeId: readStoreKey(), domains: ['models', 'plugins'], resync: false },
            }));
          } catch { /* non-browser DOM shim */ } finally {
            suppressOwnRev = false;
          }
        }
        if (doc.body) showToast({ document: doc, tone: 'ok', message: `Added model ${addedId}` });
      } catch (err: unknown) {
        if (!sig.aborted && formDlg.open && curSeq === specFetchSeq) {
          modelField.error = err instanceof Error ? err.message : String(err);
        }
      } finally {
        addingCustom = false;
        customModelAddBtn.loading = false;
        const cDis = busy || Boolean(deps.isOffline?.());
        customModelAddBtn.disabled = cDis;
        customModelInput.disabled = cDis;
        customProvSelect.disabled = cDis;
        addCustomToggleBtn.disabled = cDis;
      }
    })();
  };
  customModelAddBtn.addEventListener('click', submitCustomModel, { signal: sig });
  customModelInput.addEventListener('imp-input', () => { if (modelField.error) modelField.error = ''; }, { signal: sig });
  customModelInput.addEventListener('keydown', (ev) => {
    if (ev.key === 'Enter' && !ev.isComposing && ev.keyCode !== 229) {
      ev.preventDefault();
      ev.stopPropagation();
      submitCustomModel();
    }
  }, { signal: sig });

  const openForm = (nextMode: FormMode, initial: AgentEditableFields | null, poolRole: string | null = null): void => {
    if (deps.isOffline?.()) {
      showToast({ document: doc, tone: 'warn', message: 'Unavailable offline' });
      return;
    }
    mode = nextMode;
    editing = initial;
    editingPoolRole = nextMode === 'model' && poolRole ? poolRole : null;
    formDlg.dataset['mode'] = nextMode;
    formDlg.dataset['pool'] = editingPoolRole ? 'true' : 'false';
    formDlg.dataset['poolRole'] = editingPoolRole ?? '';
    setFormError('');
    idField.error = '';
    modelField.error = '';
    tagsField.error = '';
    modelFilter.value = '';
    customModelInput.value = '';
    setCustomOpen(false);
    setBusy(false);

    const isCreate = nextMode === 'create';
    const isModelOnly = nextMode === 'model';
    idField.hidden = isModelOnly;
    idInput.disabled = !isCreate;
    roleField.hidden = isModelOnly;
    for (const el of metaFields) el.hidden = isModelOnly;
    spawnChk.hidden = !isCreate;

    if (isCreate) {
      formDlg.title = 'Add agent';
      formDlg.description = 'Register a new agent in the Store.';
      submitBtn.textContent = 'Create agent';
      idInput.value = '';
      nameInput.value = '';
      descInput.value = '';
      cwdInput.value = '';
      hostInput.value = '';
      tagsInput.value = '';
      keepAliveChk.checked = true;
      spawnChk.checked = false;
    } else if (initial) {
      formDlg.title = isModelOnly
        ? (editingPoolRole ? `Change default model for @${editingPoolRole}` : `Change model for @${initial.id}`)
        : `Edit @${initial.id}`;
      formDlg.description = isModelOnly
        ? (editingPoolRole
          ? `Updates the default model for newly spawned @${editingPoolRole} pool instances (hot-reloaded).`
          : 'Updates the configured model immediately without resetting live status.')
        : 'Update role, model, or configuration metadata.';
      submitBtn.textContent = isModelOnly ? 'Save model' : 'Save changes';
      idInput.value = initial.id;
      nameInput.value = initial.displayName;
      descInput.value = initial.description;
      cwdInput.value = initial.cwd;
      hostInput.value = initial.host;
      tagsInput.value = initial.tags.join(', ');
      keepAliveChk.checked = initial.keepAlive;
    }

    const storeKey = readStoreKey();
    if (storeKey !== agentTypesStore) {
      agentTypes = [];
      agentTypesStore = storeKey;
      roleFetchSeq++;
    }
    if (!isModelOnly) applyRoleOptions(isCreate ? 'worker' : (initial?.role ?? 'worker'));
    const cat = deps.getCatalog();
    applyModelOptions(cat, initial?.model ?? '');
    const mySpecSeq = ++specFetchSeq;
    specPending = null;
    specHydrated = true;
    editSeed = initial;
    editSeedModelSel = modelSelect.value.trim();
    formDlg.open = true;
    const stillOpen = (): boolean =>
      !sig.aborted && mySpecSeq === specFetchSeq && readStoreKey() === storeKey
      && formDlg.open && mode === nextMode && editing?.id === initial?.id;
    const loadAgentTypes = (): void => {
      if (!deps.api.getAgentTypes) return;
      const seq = ++roleFetchSeq;
      void deps.api.getAgentTypes(sig).then((res) => {
        if (sig.aborted || seq !== roleFetchSeq || readStoreKey() !== storeKey || !res.ok) return;
        agentTypes = res.data;
        if (stillOpen()) applyRoleOptions(roleSelect.value || editing?.role || 'worker');
      });
    };
    if (nextMode === 'edit' && initial && deps.api.getAgent) {
      // List reads omit heavy `body.spec` fields; lazily load full `spec` before overwriting.
      specHydrated = false;
      const seed = initial;
      const seedTags = seed.tags.join(', ');
      const p = deps.api.getAgent(seed.id, sig).then((res) => {
        if (!stillOpen()) return;
        if (!res.ok) { loadAgentTypes(); return; }
        const fullNode = agentRecordToNode(res.data.agent);
        if (!fullNode) { loadAgentTypes(); return; }
        const fullSpec = isObj(fullNode.body['spec']) ? fullNode.body['spec'] : null;
        const fullMeta = isObj(fullNode.body['meta']) ? fullNode.body['meta'] : null;
        const fullModel = asStr(fullSpec?.['model'] ?? fullMeta?.['model']) || seed.model;
        const full = readAgentEditableFields({ id: seed.id, role: seed.role, model: fullModel, host: seed.host, tags: fullNode.tags }, fullNode);
        const roleUntouched = roleSelect.value.trim() === seed.role;
        const curModel = modelSelect.value.trim();
        const modelUntouched = curModel === seed.model || curModel === editSeedModelSel;
        if (nameInput.value === seed.displayName) nameInput.value = full.displayName;
        if (descInput.value === seed.description) descInput.value = full.description;
        if (cwdInput.value === seed.cwd) cwdInput.value = full.cwd;
        if (hostInput.value === seed.host) hostInput.value = full.host;
        if (tagsInput.value === seedTags) tagsInput.value = full.tags.join(', ');
        if (keepAliveChk.checked === seed.keepAlive) keepAliveChk.checked = full.keepAlive;
        editing = full;
        specHydrated = true;
        if (res.data.agentTypes) {
          roleFetchSeq++;
          agentTypes = res.data.agentTypes;
        } else {
          loadAgentTypes();
        }
        applyRoleOptions(roleUntouched ? full.role : (roleSelect.value || full.role));
        applyModelOptions(deps.getCatalog(), modelUntouched ? full.model : (modelSelect.value || full.model));
        editSeedModelSel = modelSelect.value.trim();
      }).catch(() => {
        if (stillOpen()) loadAgentTypes();
      }).finally(() => {
        if (specPending === p) specPending = null;
      });
      specPending = p;
    } else if (!isModelOnly) {
      loadAgentTypes();
    }
    void deps.refreshCatalog().then((fresh) => {
      if (!sig.aborted && mySpecSeq === specFetchSeq && formDlg.open && mode === nextMode && editing?.id === initial?.id) {
        const wasSeedModel = !specHydrated && modelSelect.value.trim() === editSeedModelSel;
        applyModelOptions(fresh, modelSelect.value || editing?.model || '');
        if (wasSeedModel) editSeedModelSel = modelSelect.value.trim();
      }
    });
  };

  const onModelFilter = (e: Event): void => {
    const d = (e as CustomEvent<InputValueDetail>).detail;
    if (typeof d?.value === 'string' && modelFilter.value !== d.value) modelFilter.value = d.value;
    applyModelOptions(deps.getCatalog(), modelSelect.value);
  };
  modelFilter.addEventListener('imp-input', onModelFilter, { signal: sig });
  idInput.addEventListener('imp-input', () => { if (idField.error) idField.error = ''; }, { signal: sig });
  tagsInput.addEventListener('imp-input', () => { if (tagsField.error) tagsField.error = ''; }, { signal: sig });
  cancelBtn.addEventListener('click', () => { if (!busy) formDlg.open = false; }, { signal: sig });
  doc.addEventListener?.('imp-domain-rev', (ev: Event) => {
    if (sig.aborted || !formDlg.open || suppressOwnRev) return;
    const d = (ev as CustomEvent<{ readonly storeId?: string; readonly domains?: readonly string[]; readonly resync?: boolean } | null>).detail;
    if (!d || typeof d !== 'object') return;
    const evSid = typeof d.storeId === 'string' ? d.storeId.trim() : '';
    if (evSid && evSid !== readStoreKey()) return;
    if (d.resync !== true && !(Array.isArray(d.domains) && (d.domains.includes('models') || d.domains.includes('plugins')))) return;
    const curSeq = specFetchSeq;
    void deps.refreshCatalog().then((fresh) => {
      if (!sig.aborted && formDlg.open && curSeq === specFetchSeq) {
        applyModelOptions(fresh, modelSelect.value || editing?.model || '');
      }
    });
  }, { signal: sig });

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (busy) return;
    if (deps.isOffline?.()) { setFormError('Unavailable offline'); return; }
    setFormError('');
    idField.error = '';
    tagsField.error = '';

    const submit = async (): Promise<void> => {
      if (mode === 'edit' && specPending) {
        const pending = specPending;
        const curSeq = specFetchSeq;
        setBusy(true);
        await pending;
        if (sig.aborted || curSeq !== specFetchSeq) return;
        setBusy(false);
        modelSelect.disabled = modelSelect.dataset['emptyCatalog'] === 'true';
        if (!formDlg.open || mode !== 'edit') return;
      }
      const emptyCat = modelSelect.dataset['emptyCatalog'] === 'true';
      const chosenModel = modelSelect.value.trim();

      if (mode === 'model' && editing) {
        if (emptyCat || !chosenModel) {
          setFormError('No registered model selected.');
          return;
        }
        if (chosenModel === editing.model) {
          formDlg.open = false;
          return;
        }
        if (editingPoolRole) {
          if (!deps.api.setRolePoolModel) {
            setFormError('Role pool model updates are unavailable.');
            return;
          }
          setBusy(true);
          const res = await deps.api.setRolePoolModel(editingPoolRole, chosenModel, sig);
          if (sig.aborted) return;
          setBusy(false);
          if (!res.ok) { setFormError(res.error); return; }
          formDlg.open = false;
          deps.onPoolUpdated?.(res.data);
          return;
        }
        setBusy(true);
        const res = await deps.api.setAgentModel(editing.id, chosenModel, sig);
        if (sig.aborted) return;
        setBusy(false);
        if (!res.ok) { setFormError(res.error); return; }
        formDlg.open = false;
        deps.onUpserted(res.data, 'model');
        return;
      }

      const roleRaw = roleSelect.value.trim();
      if (!isAgentTypeId(roleRaw) || !roleOptions.some((o) => o.value === roleRaw)) {
        setFormError(`Unknown agent role '${roleRaw}'.`);
        return;
      }
      const parsedTags = parseCustomTags(tagsInput.value);
      if (parsedTags.error) {
        tagsField.error = parsedTags.error;
        setFormError(parsedTags.error);
        return;
      }

      if (mode === 'create') {
        const rawId = idInput.value;
        const idErr = validateAgentId(rawId, deps.getExistingIds());
        if (idErr) {
          idField.error = idErr;
          setFormError(idErr);
          return;
        }
        const payload: AgentCreateInput = {
          id: rawId,
          role: roleRaw,
          ...(!emptyCat && chosenModel ? { model: chosenModel } : {}),
          ...(nameInput.value.trim() ? { display_name: nameInput.value.trim() } : {}),
          ...(descInput.value.trim() ? { description: descInput.value.trim() } : {}),
          ...(cwdInput.value.trim() ? { cwd: cwdInput.value.trim() } : {}),
          ...(hostInput.value.trim() ? { host: hostInput.value.trim() } : {}),
          ...(parsedTags.tags.length ? { tags: parsedTags.tags } : {}),
          keep_alive: keepAliveChk.checked,
          spawn: spawnChk.checked,
        };
        setBusy(true);
        const res = await deps.api.createAgent(payload, sig);
        if (sig.aborted) return;
        setBusy(false);
        if (!res.ok) {
          if (res.status === 409) idField.error = res.error;
          setFormError(res.error);
          return;
        }
        formDlg.open = false;
        deps.onUpserted(res.data, 'create');
        return;
      }

      if (!editing) return;
      const seed = editSeed ?? editing;
      const keep = (changed: boolean): boolean => specHydrated || changed;
      const nextName = nameInput.value.trim();
      const nextDesc = descInput.value.trim();
      const nextCwd = cwdInput.value.trim();
      const nextHost = hostInput.value.trim();
      const nextKa = keepAliveChk.checked;
      const patch: AgentUpdateInput = {
        ...(keep(roleRaw !== seed.role) ? { role: roleRaw } : {}),
        ...(!emptyCat && chosenModel && chosenModel !== editing.model && keep(chosenModel !== editSeedModelSel) ? { model: chosenModel } : {}),
        ...(keep(nextName !== seed.displayName) ? { display_name: nextName } : {}),
        ...(keep(nextDesc !== seed.description) ? { description: nextDesc } : {}),
        ...(keep(nextCwd !== seed.cwd) ? { cwd: nextCwd } : {}),
        ...(keep(nextHost !== seed.host) ? { host: nextHost } : {}),
        tags: parsedTags.tags,
        ...(keep(nextKa !== seed.keepAlive) ? { keep_alive: nextKa } : {}),
      };
      setBusy(true);
      const res = await deps.api.updateAgent(editing.id, patch, sig);
      if (sig.aborted) return;
      setBusy(false);
      if (!res.ok) { setFormError(res.error); return; }
      formDlg.open = false;
      deps.onUpserted(res.data, 'edit');
    };
    void submit();
  }, { signal: sig });

  const delCtl = createAgentDeleteDialog(doc, sig, {
    isActive: isAgentActive,
    ...(deps.isOffline ? { isOffline: deps.isOffline } : {}),
    deleteAgent: (id, delOpts, s) => deps.api.deleteAgent(id, delOpts, s),
    onDeleted: deps.onDeleted,
  });
  const openDelete = (agent: ClassifiedAgent, rawNode: NodeRecord | null): void => {
    if (deps.isOffline?.()) {
      showToast({ document: doc, tone: 'warn', message: 'Unavailable offline' });
      return;
    }
    delCtl.open(agent, rawNode);
  };

  // --- Shared Row Overflow Menu ---
  const rowMenu = doc.createElement('imp-menu') as ImpMenu;
  rowMenu.dataset['part'] = 'agent-row-menu';
  rowMenu.placement = 'bottom-end';
  rowMenu.trigger = 'manual';
  // Clear the shared menu's anchor owner on close so stale `data-anchor-owner` links do not linger.
  rowMenu.addEventListener('imp-close', () => { rowMenu.anchor = null; }, { signal: sig });

  return {
    elements: [formDlg, delCtl.element, rowMenu],
    openCreate: () => openForm('create', null),
    openEdit: (agent, rawNode) => openForm('edit', readAgentEditableFields(agent, rawNode)),
    openModel: (agent, rawNode) => openForm('model', readAgentEditableFields(agent, rawNode), agent.isPool ? agent.role : null),
    openDelete,
    openRowMenu: (anchor, agent, rawNode) => {
      if (rowMenu.open && rowMenu.anchor === anchor) {
        rowMenu.hide();
        return;
      }
      const off = Boolean(deps.isOffline?.());
      const offLbl = (s: string): string => off ? `${s} (Unavailable offline)` : s;
      if (agent.isPool) {
        const poolItems: MenuItem[] = [
          { id: 'inspect', label: `Inspect @${agent.id}`, onSelect: () => deps.onInspect(agent.nodeId) },
          ...(deps.getLifecycleMenuItems?.(agent, null) ?? []),
        ];
        if (agent.poolModelEditable !== false && agent.poolWritable !== false && deps.api.setRolePoolModel) {
          poolItems.push({
            id: 'model',
            label: offLbl('Change model…'),
            ...(off ? { disabled: true } : { onSelect: () => openForm('model', readAgentEditableFields(agent, null), agent.role) }),
          });
        }
        if (agent.model) {
          poolItems.push({ id: 'quota', label: 'View model quota', onSelect: () => deps.onOpenQuota(agent.model) });
        }
        poolItems.push(
          { kind: 'separator' },
          {
            id: 'delete',
            label: offLbl('Delete pool…'),
            tone: 'danger',
            ...(off || agent.poolWritable === false ? { disabled: true } : { onSelect: () => openDelete(agent, null) }),
          },
        );
        rowMenu.items = poolItems;
        rowMenu.show(anchor);
        return;
      }
      const canMutate = !agent.isEphemeral || Boolean(rawNode);
      const items: MenuItem[] = [
        { id: 'inspect', label: `Inspect @${agent.id}`, onSelect: () => deps.onInspect(agent.id) },
        { id: 'mention', label: `Mention @${agent.id}`, onSelect: () => deps.onMention(agent.id) },
        ...(deps.getLifecycleMenuItems?.(agent, rawNode) ?? []),
      ];
      if (canMutate) {
        items.push(
          { id: 'model', label: offLbl('Change model…'), ...(off ? { disabled: true } : { onSelect: () => openForm('model', readAgentEditableFields(agent, rawNode)) }) },
          { id: 'edit', label: offLbl('Edit agent…'), ...(off ? { disabled: true } : { onSelect: () => openForm('edit', readAgentEditableFields(agent, rawNode)) }) },
        );
      }
      if (agent.model) {
        items.push({ id: 'quota', label: 'View model quota', onSelect: () => deps.onOpenQuota(agent.model) });
      }
      if (canMutate) {
        items.push(
          { kind: 'separator' },
          { id: 'delete', label: offLbl('Delete agent…'), tone: 'danger', ...(off ? { disabled: true } : { onSelect: () => openDelete(agent, rawNode) }) },
        );
      }
      rowMenu.items = items;
      rowMenu.show(anchor);
    },
    syncCatalog: (catalog) => {
      if (formDlg.open) applyModelOptions(catalog, modelSelect.value);
    },
    syncOffline: () => {
      if (formDlg.open) setBusy(busy);
      delCtl.sync();
    },
  };
}
