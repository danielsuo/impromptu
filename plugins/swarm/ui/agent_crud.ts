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
import {showToast} from '@imp/components/toast.js';
import type {JsonObject, JsonValue, NodeRecord} from '@imp/core/state.js';

import type {ClassifiedAgent, RolePoolsSnapshot} from './graph.js';
import {
  type RolePoolMutationPayload,
  parseRolePoolMutation,
  parseRolePools,
} from './role_pool.js';

export type {RolePoolMutationPayload};

/** Canonical selectable agent roles matching backend `AgentRole`. */
export const AGENT_ROLES = Object.freeze(['worker', 'lead', 'reviewer', 'chat', 'service'] as const);
/** Canonical selectable agent role identifier. */
export type AgentRole = (typeof AGENT_ROLES)[number];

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

/** Client snapshot of the aggregated plugin model catalog. */
export interface ModelCatalogSnapshot {
  readonly models: readonly RegisteredModelOption[];
  readonly defaultModel: string | null;
  readonly sourcePlugins: readonly string[];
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
  readonly role: AgentRole;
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
  readonly role?: AgentRole;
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

/** Response payload returned by `DELETE /api/agents/{id}`. */
export interface AgentDeletePayload {
  readonly deleted: boolean;
  readonly was_active?: boolean;
  readonly was_online?: boolean;
  readonly cleaned_edges?: number;
}

/** Discriminated HTTP result returned by `AgentsApiClient` methods. */
export type AgentsApiResult<T> =
  | { readonly ok: true; readonly status: number; readonly data: T }
  | { readonly ok: false; readonly status: number; readonly error: string };

/** Transport interface for Agents CRUD, role-pool state, and plugin model-catalog queries. */
export interface AgentsApiClient {
  getModelCatalog(signal?: AbortSignal): Promise<AgentsApiResult<ModelCatalogSnapshot>>;
  createAgent(input: AgentCreateInput, signal?: AbortSignal): Promise<AgentsApiResult<AgentMutationPayload>>;
  updateAgent(id: string, patch: AgentUpdateInput, signal?: AbortSignal): Promise<AgentsApiResult<AgentMutationPayload>>;
  setAgentModel(id: string, model: string, signal?: AbortSignal): Promise<AgentsApiResult<AgentMutationPayload>>;
  deleteAgent(id: string, opts?: { readonly force?: boolean }, signal?: AbortSignal): Promise<AgentsApiResult<AgentDeletePayload>>;
  getRolePools?(signal?: AbortSignal): Promise<AgentsApiResult<RolePoolsSnapshot>>;
  setRolePoolModel?(role: string, model: string, signal?: AbortSignal): Promise<AgentsApiResult<RolePoolMutationPayload>>;
}

/** Column identifiers rendered by the responsive `swarm.agents` table. */
export type AgentColumnId = 'agent' | 'role' | 'state' | 'model' | 'activity' | 'lastActive' | 'actions';
/** Action-column density mode chosen from available width and pointer type. */
export type AgentRowActionMode = 'full' | 'compact' | 'menu-only';

/** Computed pixel width and minimum width for one table column. */
export interface AgentColumnSpec {
  readonly id: AgentColumnId;
  readonly width: number;
  readonly minWidth: number;
}

/** Responsive column layout, row height, and action density for `swarm.agents`. */
export interface AgentColumnPlan {
  readonly columns: readonly AgentColumnSpec[];
  readonly totalWidth: number;
  readonly rowHeight: number;
  readonly showRoleInAgent: boolean;
  readonly showQuotaButton: boolean;
  readonly compactDensity: boolean;
  readonly actionMode: AgentRowActionMode;
  readonly key: string;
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
  readonly role: AgentRole;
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

/** Returns true when `raw` is a canonical `AgentRole`. */
export function isAgentRole(raw: string): raw is AgentRole {
  return (AGENT_ROLES as readonly string[]).includes(raw.trim());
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
    const g = m.provider && m.provider !== m.source_plugin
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

function makeCol(id: AgentColumnId, width: number): AgentColumnSpec {
  const w = Math.max(28, Math.floor(width));
  return { id, width: w, minWidth: Math.max(28, Math.min(w, 48)) };
}

/**
 * Computes exact integer `<imp-table>` column widths summing to `<= availWidth - 2` (guarding
 * subpixel rounding at fractional DPR such as `2.44`) so `scrollWidth <= clientWidth` across
 * foldable (`851x785`), tablet (`768px`), and desktop (`1280px`/`1440px`) viewports for both
 * fine and coarse (`>= 44px` icon-button) pointers.
 */
export function computeAgentColumnPlan(availWidth: number, coarse: boolean): AgentColumnPlan {
  const budget = Math.max(240, Math.floor(Number.isFinite(availWidth) ? availWidth : 1024) - 2);
  let columns: AgentColumnSpec[];
  let showRoleInAgent = false;
  let showQuotaButton = false;
  let actionMode: AgentRowActionMode;

  if (budget >= 960) {
    actionMode = coarse ? 'compact' : 'full';
    const actions = coarse ? 112 : 124;
    const lastActive = 120;
    const role = 96;
    const state = budget >= 1120 ? 176 : 140;
    const baseAgent = 148;
    const baseModel = 188;
    const baseAct = 160;
    const extra = Math.max(0, budget - (actions + lastActive + role + state + baseAgent + baseModel + baseAct));
    const addAgent = Math.min(64, Math.floor(extra * 0.18));
    const addModel = Math.min(96, Math.floor(extra * 0.27));
    const agent = baseAgent + addAgent;
    const model = baseModel + addModel;
    const activity = budget - (actions + lastActive + role + state + agent + model);
    showQuotaButton = !coarse;
    columns = [
      makeCol('agent', agent),
      makeCol('role', role),
      makeCol('state', state),
      makeCol('model', model),
      makeCol('activity', activity),
      makeCol('lastActive', lastActive),
      makeCol('actions', actions),
    ];
  } else if (budget >= 720) {
    showRoleInAgent = true;
    actionMode = 'compact';
    const actions = coarse ? 112 : 88;
    const lastActive = 120;
    const state = budget >= 820 ? 124 : 100;
    const rem = budget - (actions + lastActive + state);
    const agent = Math.max(128, Math.floor(rem * 0.31));
    const model = Math.max(148, Math.floor(rem * 0.37));
    const activity = rem - agent - model;
    showQuotaButton = !coarse && model >= 176;
    columns = [
      makeCol('agent', agent),
      makeCol('state', state),
      makeCol('model', model),
      makeCol('activity', activity),
      makeCol('lastActive', lastActive),
      makeCol('actions', actions),
    ];
  } else {
    showRoleInAgent = true;
    actionMode = coarse && budget < 620 ? 'menu-only' : 'compact';
    const actions = actionMode === 'menu-only' ? 64 : (coarse ? 112 : 88);
    const lastActive = budget >= 560 ? 118 : (budget >= 480 ? 96 : 76);
    const state = budget >= 540 ? 104 : 84;
    const rem = Math.max(120, budget - (actions + lastActive + state));
    const agent = Math.floor(rem * 0.45);
    const model = rem - agent;
    columns = [
      makeCol('agent', agent),
      makeCol('state', state),
      makeCol('model', model),
      makeCol('lastActive', lastActive),
      makeCol('actions', actions),
    ];
    // If very narrow (< 420px), proportionally clamp non-action columns so total <= budget.
    const sum = columns.reduce((n, c) => n + c.width, 0);
    if (sum > budget) {
      let over = sum - budget;
      columns = columns.map((c) => {
        if (c.id === 'actions' || over <= 0) return c;
        const cut = Math.min(over, Math.max(0, c.width - 36));
        over -= cut;
        return makeCol(c.id, c.width - cut);
      });
    }
  }

  const totalWidth = columns.reduce((n, c) => n + c.width, 0);
  const compactDensity = budget < 960;
  const rowHeight = coarse ? 54 : (showRoleInAgent ? 48 : 44);
  const key = `${coarse ? 'c' : 'f'}:${actionMode}:${showQuotaButton ? 1 : 0}:${rowHeight}:${columns.map((c) => `${c.id}=${c.width}`).join(',')}`;
  return { columns, totalWidth, rowHeight, showRoleInAgent, showQuotaButton, compactDensity, actionMode, key };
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

/** Builds an inline `<imp-select>` that persists model changes immediately. */
export function createInlineModelSelect(
  doc: Document,
  sig: AbortSignal,
  row: ClassifiedAgent,
  cat: ModelCatalogSnapshot,
  api: AgentsApiClient,
  getCurrentModel: () => string,
  onSaved: (payload: AgentMutationPayload) => void,
  onPoolSaved?: (payload: RolePoolMutationPayload) => void,
): ImpSelect {
  const built = buildModelSelectEntries(cat.models, row.model, '', true);
  const externalNoModel = Boolean(row.isPool && row.poolCommand && !row.model);
  const poolReadOnly = Boolean(
    row.isPool && (row.poolModelEditable === false || row.poolWritable === false || externalNoModel || !api.setRolePoolModel),
  );
  const isDisabled = built.emptyCatalog || poolReadOnly;
  const sel = doc.createElement('imp-select') as ImpSelect;
  sel.size = 'sm';
  sel.dataset['action'] = 'change-agent-model';
  sel.dataset['agentId'] = row.id;
  if (row.isPool) {
    sel.dataset['pool'] = 'true';
    sel.dataset['poolRole'] = row.role;
  }
  sel.dataset['emptyCatalog'] = built.emptyCatalog ? 'true' : 'false';
  sel.setAttribute('aria-label', row.isPool ? `Default model for @${row.role} pool` : `Model for @${row.id}`);
  sel.placeholder = externalNoModel
    ? 'External command'
    : (built.emptyCatalog ? 'No models registered' : 'Select model');
  sel.options = built.entries;
  sel.value = row.model;
  sel.disabled = isDisabled;
  const readonlyReason = row.poolReadonlyReason
    || (externalNoModel ? 'External command pool has no configured model' : 'Config file is read-only');
  sel.title = externalNoModel
    ? readonlyReason
    : (built.emptyCatalog
      ? (row.model ? `${row.model} — no enabled plugin registers models` : 'No enabled plugin registers models')
      : (poolReadOnly
        ? (row.model ? `${row.model} — ${readonlyReason}` : readonlyReason)
        : (built.hasCurrentUnregistered ? `${row.model} (unregistered)` : (row.model || 'Select model'))));
  const stop = (ev: Event): void => { ev.stopPropagation(); };
  sel.addEventListener('click', stop, { signal: sig });
  sel.addEventListener('dblclick', stop, { signal: sig });
  sel.addEventListener('keydown', (ev) => {
    if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp' || ev.key === 'Enter' || ev.key === ' ' || ev.key === 'Escape') {
      ev.stopPropagation();
    }
  }, { signal: sig });
  sel.addEventListener('imp-change', (ev) => {
    ev.stopPropagation();
    const nextModel = String((ev as CustomEvent<{ value?: string }>).detail?.value ?? sel.value).trim();
    const curModel = getCurrentModel();
    if (!nextModel || nextModel === curModel || isDisabled) { sel.value = curModel; return; }
    sel.loading = true;
    sel.disabled = true;
    const finish = (err: string | null, label: string): boolean => {
      if (sig.aborted) return false;
      sel.loading = false;
      sel.disabled = isDisabled;
      if (err !== null) {
        sel.value = curModel;
        showToast({ document: doc, tone: 'danger', message: `Could not update ${label} for @${row.id}: ${err}` });
        return false;
      }
      return true;
    };
    if (row.isPool && api.setRolePoolModel) {
      api.setRolePoolModel(row.role, nextModel, sig).then((res) => {
        if (finish(res.ok ? null : res.error, 'default model') && res.ok) onPoolSaved?.(res.data);
      });
    } else {
      api.setAgentModel(row.id, nextModel, sig).then((res) => {
        if (finish(res.ok ? null : res.error, 'model') && res.ok) onSaved(res.data);
      });
    }
  }, { signal: sig });
  return sel;
}

/** Converts an `/api/agents*` record into a `NodeRecord` for immediate UI sync. */
export function agentRecordToNode(rec: AgentApiRecord): NodeRecord | null {
  const id = asStr(rec.id).replace(/^agent:/, '');
  if (!id) return null;
  const body: Record<string, JsonValue> = {
    spec: isObj(rec.spec) ? (rec.spec as JsonObject) : {},
    meta: isObj(rec.meta) ? (rec.meta as JsonObject) : {},
  };
  if (Array.isArray(rec.endpoints) && rec.endpoints.length > 0) {
    body['endpoints'] = rec.endpoints.map(String);
  }
  if (typeof rec.heartbeat_ms === 'number' && Number.isFinite(rec.heartbeat_ms)) {
    body['heartbeat_ms'] = rec.heartbeat_ms;
  }
  return {
    id: asStr(rec.actor_id) || `agent:${id}`,
    tags: Array.isArray(rec.tags) ? rec.tags.map(String) : ['actor', 'agent'],
    owner: 'human:owner',
    body,
    version: typeof rec.version === 'number' && Number.isFinite(rec.version) ? rec.version : 1,
    updated_at: typeof rec.updated_at === 'number' && Number.isFinite(rec.updated_at) ? rec.updated_at : Date.now(),
    deleted: false,
  };
}

/** Extracts editable agent fields preferring `spec` over runtime `meta`. */
export function readAgentEditableFields(agent: ClassifiedAgent, rawNode: NodeRecord | null): AgentEditableFields {
  const spec = rawNode && isObj(rawNode.body['spec']) ? rawNode.body['spec'] : null;
  const meta = rawNode && isObj(rawNode.body['meta']) ? rawNode.body['meta'] : null;
  const role: AgentRole = isAgentRole(agent.role) ? agent.role : 'worker';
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
  const def = asStr(obj['default_model']);
  return { models, defaultModel: def || null, sourcePlugins: srcPlugins, loaded: true, error: null };
}

/** Creates a `fetch`-backed `AgentsApiClient` honoring optional `store_id`. */
export function createHttpAgentsApi(opts: {
  readonly fetch?: typeof globalThis.fetch;
  readonly getStoreId?: () => string;
} = {}): AgentsApiClient {
  const withStore = (path: string, extra?: Record<string, string>): string => {
    const sp = new URLSearchParams(extra);
    const sid = opts.getStoreId?.().trim() ?? '';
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
    const doFetch = opts.fetch ?? (typeof globalThis.fetch === 'function' ? globalThis.fetch.bind(globalThis) : null);
    if (!doFetch) return { ok: false, status: 0, error: 'HTTP transport unavailable.' };
    try {
      const init: RequestInit = {
        method,
        credentials: 'same-origin',
        cache: 'no-store',
        ...(signal ? { signal } : {}),
        headers: body !== undefined
          ? { 'content-type': 'application/json', accept: 'application/json' }
          : { accept: 'application/json' },
        ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
      };
      const res = await doFetch(url, init);
      const text = await res.text();
      let json: unknown = null;
      if (text) {
        try { json = JSON.parse(text); } catch { json = null; }
      }
      if (!res.ok) {
        const msg = (isObj(json) && asStr(json['error'])) || text.trim() || `Request failed (HTTP ${res.status})`;
        return { ok: false, status: res.status, error: msg };
      }
      return { ok: true, status: res.status, data: map(json) };
    } catch (err: unknown) {
      const msg = err instanceof Error ? err.message : String(err);
      return { ok: false, status: 0, error: msg };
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
  return {
    getModelCatalog: (signal) => call('GET', withStore('/api/models/catalog'), undefined, signal, parseCatalogResponse),
    createAgent: (input, signal) => call('POST', withStore('/api/agents'), input, signal, mapMutation),
    updateAgent: (id, patch, signal) => call('PATCH', withStore(`/api/agents/${encodeURIComponent(id)}`), patch, signal, mapMutation),
    setAgentModel: (id, model, signal) => call('POST', withStore(`/api/agents/${encodeURIComponent(id)}/model`), { model }, signal, mapMutation),
    deleteAgent: (id, delOpts, signal) => call(
      'DELETE',
      withStore(`/api/agents/${encodeURIComponent(id)}`, delOpts?.force ? { force: 'true' } : undefined),
      undefined,
      signal,
      (v) => {
        const o = isObj(v) ? v : {};
        return {
          deleted: o['deleted'] !== false,
          ...(typeof o['was_active'] === 'boolean' ? { was_active: o['was_active'] } : {}),
          ...(typeof o['was_online'] === 'boolean' ? { was_online: o['was_online'] } : {}),
          ...(typeof o['cleaned_edges'] === 'number' ? { cleaned_edges: o['cleaned_edges'] } : {}),
        };
      },
    ),
    getRolePools: (signal) => call('GET', withStore('/api/roles/pools'), undefined, signal, parseRolePools),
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
  readonly onUpserted: (payload: AgentMutationPayload, mode: 'create' | 'edit' | 'model') => void;
  readonly onPoolUpdated?: (payload: RolePoolMutationPayload) => void;
  readonly onDeleted: (agentId: string, prevVersion: number, result: AgentDeletePayload) => void;
  readonly onInspect: (agentId: string) => void;
  readonly onMention: (agentId: string) => void;
  readonly onOpenQuota: (model: string) => void;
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
  roleSelect.options = AGENT_ROLES.map((r) => ({ value: r, label: r }));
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
  modelStack.append(modelFilter, modelSelect);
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

  const setFormError = (msg: string): void => {
    errText.textContent = msg;
    errBox.hidden = !msg;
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
        ? 'No enabled plugin registers models. Enable a model plugin to choose a model.'
        : 'No enabled plugin registers models. Existing model is preserved.';
    } else {
      modelSelect.placeholder = 'Select a model';
      modelSelect.value = clampModelSelection(cat, preferred, mode, editing?.model ?? '');
      const srcNote = cat.sourcePlugins.length ? `Registered by: ${cat.sourcePlugins.join(', ')}.` : '';
      modelField.hint = built.hasCurrentUnregistered
        ? `Current model is no longer registered. ${srcNote}`.trim()
        : srcNote;
    }
    if (mode === 'model') submitBtn.disabled = busy || built.emptyCatalog;
  };

  const setBusy = (next: boolean): void => {
    busy = next;
    formDlg.loading = next;
    submitBtn.loading = next;
    submitBtn.disabled = next || (mode === 'model' && modelSelect.dataset['emptyCatalog'] === 'true');
    cancelBtn.disabled = next;
  };

  const openForm = (nextMode: FormMode, initial: AgentEditableFields | null, poolRole: string | null = null): void => {
    mode = nextMode;
    editing = initial;
    editingPoolRole = nextMode === 'model' && poolRole ? poolRole : null;
    formDlg.dataset['mode'] = nextMode;
    formDlg.dataset['pool'] = editingPoolRole ? 'true' : 'false';
    formDlg.dataset['poolRole'] = editingPoolRole ?? '';
    setFormError('');
    idField.error = '';
    tagsField.error = '';
    modelFilter.value = '';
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
      roleSelect.value = 'worker';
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
      roleSelect.value = initial.role;
      nameInput.value = initial.displayName;
      descInput.value = initial.description;
      cwdInput.value = initial.cwd;
      hostInput.value = initial.host;
      tagsInput.value = initial.tags.join(', ');
      keepAliveChk.checked = initial.keepAlive;
    }

    const cat = deps.getCatalog();
    applyModelOptions(cat, initial?.model ?? '');
    formDlg.open = true;
    void deps.refreshCatalog().then((fresh) => {
      if (!sig.aborted && formDlg.open && mode === nextMode && editing?.id === initial?.id) {
        applyModelOptions(fresh, modelSelect.value || initial?.model || '');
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

  form.addEventListener('submit', (ev) => {
    ev.preventDefault();
    if (busy) return;
    setFormError('');
    idField.error = '';
    tagsField.error = '';

    const submit = async (): Promise<void> => {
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
      if (!isAgentRole(roleRaw)) {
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
      const patch: AgentUpdateInput = {
        role: roleRaw,
        ...(!emptyCat && chosenModel && chosenModel !== editing.model ? { model: chosenModel } : {}),
        display_name: nameInput.value.trim(),
        description: descInput.value.trim(),
        cwd: cwdInput.value.trim(),
        host: hostInput.value.trim(),
        tags: parsedTags.tags,
        keep_alive: keepAliveChk.checked,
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

  // --- Delete Confirmation Dialog ---
  const delDlg = doc.createElement('imp-dialog') as ImpDialog;
  delDlg.dataset['part'] = 'agent-delete-dialog';
  delDlg.size = 'sm';

  const delBody = doc.createElement('imp-stack') as ImpStack;
  delBody.gap = '3';
  const delErr = doc.createElement('imp-callout') as ImpCallout;
  delErr.tone = 'danger';
  delErr.dataset['part'] = 'delete-error';
  delErr.hidden = true;
  const delErrText = doc.createElement('span');
  delErr.appendChild(delErrText);

  const delWarn = doc.createElement('imp-callout') as ImpCallout;
  delWarn.tone = 'warning';
  delWarn.dataset['part'] = 'active-warning';
  delWarn.hidden = true;
  const delWarnText = doc.createElement('span');
  delWarn.appendChild(delWarnText);

  const delForceChk = doc.createElement('imp-checkbox') as ImpCheckbox;
  delForceChk.dataset['part'] = 'confirm-active';
  delForceChk.hidden = true;
  delForceChk.appendChild(doc.createTextNode('Stop and delete this active agent'));

  const delCancel = doc.createElement('imp-button') as ImpButton;
  delCancel.variant = 'ghost';
  delCancel.size = 'sm';
  delCancel.dataset['action'] = 'cancel-delete-agent';
  delCancel.textContent = 'Cancel';

  const delConfirm = doc.createElement('imp-button') as ImpButton;
  delConfirm.variant = 'danger';
  delConfirm.size = 'sm';
  delConfirm.dataset['action'] = 'confirm-delete-agent';
  delConfirm.textContent = 'Delete agent';

  delBody.append(delErr, delWarn, delForceChk, mkActions(doc, delCancel, delConfirm));
  delDlg.appendChild(delBody);

  let delTarget: { readonly id: string; readonly version: number; requireForce: boolean } | null = null;
  let delBusy = false;

  const syncDelConfirm = (): void => {
    delConfirm.loading = delBusy;
    delConfirm.disabled = delBusy || Boolean(delTarget?.requireForce && !delForceChk.checked);
    delCancel.disabled = delBusy;
  };
  delForceChk.addEventListener('imp-change', syncDelConfirm, { signal: sig });
  delCancel.addEventListener('click', () => { if (!delBusy) delDlg.open = false; }, { signal: sig });
  delConfirm.addEventListener('click', () => {
    if (delBusy || !delTarget) return;
    const target = delTarget;
    if (target.requireForce && !delForceChk.checked) return;
    delErr.hidden = true;
    delBusy = true;
    syncDelConfirm();
    void deps.api.deleteAgent(target.id, { force: target.requireForce || delForceChk.checked }, sig).then((res) => {
      if (sig.aborted) return;
      delBusy = false;
      if (!res.ok) {
        if (res.status === 409) {
          target.requireForce = true;
          delWarnText.textContent = `@${target.id} is currently active. Deleting it requests a stop and clears its active assignment and review edges.`;
          delWarn.hidden = false;
          delForceChk.hidden = false;
        }
        delErrText.textContent = res.error;
        delErr.hidden = false;
        syncDelConfirm();
        return;
      }
      delDlg.open = false;
      syncDelConfirm();
      deps.onDeleted(target.id, target.version, res.data);
    });
  }, { signal: sig });

  // --- Shared Row Overflow Menu ---
  const rowMenu = doc.createElement('imp-menu') as ImpMenu;
  rowMenu.dataset['part'] = 'agent-row-menu';
  rowMenu.placement = 'bottom-end';
  // Detach the shared menu's trigger listener when closed so subsequent clicks on any row button
  // go solely through `openRowMenu` without double-toggling against `ImpMenu._bindTrigger`.
  rowMenu.addEventListener('imp-close', () => { rowMenu.anchor = null; }, { signal: sig });

  const openDelete = (agent: ClassifiedAgent, rawNode: NodeRecord | null): void => {
    const active = isAgentActive(agent, rawNode);
    const online = agent.state !== 'offline';
    delTarget = { id: agent.id, version: rawNode?.version ?? 1, requireForce: active };
    delBusy = false;
    delErr.hidden = true;
    delForceChk.checked = false;
    delForceChk.hidden = !active;
    delDlg.title = `Delete @${agent.id}?`;
    delDlg.description = 'This removes the agent record and cleans up its assignment and review edges.';
    delWarn.hidden = !active && !online;
    delWarnText.textContent = active
      ? `@${agent.id} is currently active (${agent.stateLabel.toLowerCase()}). Confirm below to request a stop and remove it.`
      : (online ? `@${agent.id} appears online (${agent.stateLabel.toLowerCase()}). A delete signal will be sent to its supervisor.` : '');
    syncDelConfirm();
    delDlg.open = true;
  };

  return {
    elements: [formDlg, delDlg, rowMenu],
    openCreate: () => openForm('create', null),
    openEdit: (agent, rawNode) => openForm('edit', readAgentEditableFields(agent, rawNode)),
    openModel: (agent, rawNode) => openForm('model', readAgentEditableFields(agent, rawNode), agent.isPool ? agent.role : null),
    openDelete,
    openRowMenu: (anchor, agent, rawNode) => {
      if (rowMenu.open && rowMenu.anchor === anchor) {
        rowMenu.hide();
        return;
      }
      if (agent.isPool) {
        const poolItems: MenuItem[] = [
          { id: 'inspect', label: `Inspect @${agent.id}`, onSelect: () => deps.onInspect(agent.nodeId) },
        ];
        if (agent.poolModelEditable !== false && agent.poolWritable !== false && deps.api.setRolePoolModel) {
          poolItems.push({
            id: 'model',
            label: 'Change model…',
            onSelect: () => openForm('model', readAgentEditableFields(agent, null), agent.role),
          });
        }
        if (agent.model) {
          poolItems.push({ id: 'quota', label: 'View model quota', onSelect: () => deps.onOpenQuota(agent.model) });
        }
        rowMenu.items = poolItems;
        rowMenu.show(anchor);
        return;
      }
      const items: MenuItem[] = [
        { id: 'inspect', label: `Inspect @${agent.id}`, onSelect: () => deps.onInspect(agent.id) },
        { id: 'mention', label: `Mention @${agent.id}`, onSelect: () => deps.onMention(agent.id) },
        { id: 'model', label: 'Change model…', onSelect: () => openForm('model', readAgentEditableFields(agent, rawNode)) },
        { id: 'edit', label: 'Edit agent…', onSelect: () => openForm('edit', readAgentEditableFields(agent, rawNode)) },
      ];
      if (agent.model) {
        items.push({ id: 'quota', label: 'View model quota', onSelect: () => deps.onOpenQuota(agent.model) });
      }
      items.push(
        { kind: 'separator' },
        { id: 'delete', label: 'Delete agent…', tone: 'danger', onSelect: () => openDelete(agent, rawNode) },
      );
      rowMenu.items = items;
      rowMenu.show(anchor);
    },
    syncCatalog: (catalog) => {
      if (formDlg.open) applyModelOptions(catalog, modelSelect.value);
    },
  };
}
