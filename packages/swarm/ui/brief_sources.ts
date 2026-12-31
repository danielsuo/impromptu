// Opt-in Brief source registry, user-from-chat task filter, canonical dismissal check,
// and Direct-Store protocol-verb handlers for Brief/waiting/task mutations
// (specs/canonical-view-state.md). Excluded from swarm index.js static closure.

import { type ProtocolVerbTransport, dispatchProtocolVerb } from '@imp/core/commands.js';
import type { CommitOp, JsonObject, NodeRecord, Precondition } from '@imp/core/idb.js';
import { effect, untrack } from '@imp/core/reactive.js';
import type { JsonValue } from '@imp/core/state.js';
import type { ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpIcon } from '@imp/components/icon.js';
import type { PageSearchItem, PageSearchTag } from '@imp/components/omnibox_helpers.js';
import type { ImpPopover } from '@imp/components/popover.js';
import type { ImpSwitch, SwitchChangeDetail } from '@imp/components/switch.js';
import type { BriefDecideItem, BriefPlugins, BriefSnapshot } from './brief.js';
import {
  type ChannelMuteStateHost, type SwarmOfflineCacheLike, type WaitingStoreDeltaEvent,
  cacheMatchesStore, getSharedOfflineCache, peekSwarmSnapRaw,
} from './channel_mute.js';
import type { StoreRawNode } from './swarm_aux.js';

const isRec = (v: unknown): v is Record<string, unknown> => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
const strOf = (v: unknown, fb = ''): string => (typeof v === 'string' ? v : fb);
const numOf = (v: unknown, fb = 0): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
const strArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
const jsonResp = (status: number, body: unknown): Response =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

/** Centralized Brief labels kept consistent with Chat (`Needs you`). */
export const BRIEF_WAITING_LABEL = 'Needs you' as const;
export const BRIEF_ACTIVE_LABEL = 'Active' as const;
export const BRIEF_EMPTY_TITLE = 'Nothing needs you' as const;
/** Persisted `ctx.state.local('persisted', ...)` key for per-store Brief source selection. */
export const BRIEF_SOURCES_STORAGE_KEY = 'swarm.brief.sources' as const;
/** Shared cross-plugin registry symbol so opt-in sources register with zero cross-plugin TS imports. */
export const BRIEF_SOURCES_SYMBOL = Symbol.for('imp.briefSources.v1');
/** Default Brief surfaces strictly user-from-chat tasks; extra sources opt in explicitly. */
export const DEFAULT_BRIEF_SOURCES: readonly string[] = Object.freeze(['chat_tasks']);

export type BriefSourceContributor = (ctx: {
  readonly tasks: readonly StoreRawNode[];
  readonly bindings: readonly StoreRawNode[];
  readonly inbox: readonly StoreRawNode[];
  readonly now: number;
  readonly principal: string;
  readonly storeId: string;
}) => readonly BriefDecideItem[];

export interface BriefSourceRegistration {
  readonly label?: string;
  readonly description?: string;
  /** Optional owning plugin/package ID; when set, the source is hidden & blocked unless that plugin is enabled. */
  readonly plugin?: string;
  /** Retained for caller compatibility; registered sources stay OFF until explicitly enabled by user pref or config. */
  readonly enabled?: boolean;
  readonly contribute?: BriefSourceContributor;
}

export interface BriefSourceDescriptor {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly enabled: boolean;
  readonly builtin: boolean;
}

export type BriefActiveTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
export interface BriefActiveItem {
  readonly id: string;
  readonly title: string;
  readonly status: string;
  readonly status_label: string;
  readonly tone: BriefActiveTone;
  readonly source: string;
  readonly priority: number;
  readonly updated_at_ms: number;
  readonly route: string;
  readonly note?: string;
  readonly channel?: string;
  readonly thread_id?: string;
}

const SRC_ID_RE = /^[a-z0-9][a-z0-9._:-]{0,63}$/;
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const normSrcId = (raw: string): string => {
  const k = raw.trim().toLowerCase();
  return k && k !== 'none' && !PROTO_KEYS.has(k) && SRC_ID_RE.test(k) ? k : '';
};
const normSrcList = (xs: readonly unknown[]): string[] => {
  const s = new Set<string>();
  for (const x of xs) if (typeof x === 'string') { const k = normSrcId(x); if (k) s.add(k); }
  return [...s].sort().slice(0, 32);
};
export const sameSourceList = (a: readonly string[] | null | undefined, b: readonly string[] | null | undefined): boolean =>
  a == null || b == null ? a == null && b == null : a.length === b.length && a.every((v, i) => v === b[i]);

const registrySubs = new Set<() => void>();
function getRegistry(): Map<string, BriefSourceRegistration> {
  const g = globalThis as Record<symbol, unknown>;
  const cur = g[BRIEF_SOURCES_SYMBOL];
  if (cur instanceof Map) return cur as Map<string, BriefSourceRegistration>;
  const next = new Map<string, BriefSourceRegistration>();
  g[BRIEF_SOURCES_SYMBOL] = next;
  return next;
}
const notifyRegistry = (): void => { for (const fn of registrySubs) fn(); };

const CHAT_NATIVE_SOURCES = new Set(
  'chat user_chat chat_tasks swarm swarm.reply tasks human user manual thread message ui web brief'.split(' '),
);
const AUTO_BARE_TAGS = new Set(['flywheel', 'cos', 'synthetic', 'automated', 'health_finding']);
const NON_BINDING_SOURCES = new Set(['chat_tasks', 'inbox', 'cos', 'tasks', 'all_tasks']);
const OPT_IN_DEFAULT_OFF_PLUGINS = new Set(['flywheel', 'cos']);
const BUILTIN_OPT_IN_SOURCES: readonly (readonly [string, string, string])[] = [
  ['cos', 'Chief of Staff', 'Loops, commitments, and staged drafts'],
  ['flywheel', 'Flywheel', 'Triage, health findings, and landing gates'],
];

/** Registers an available opt-in Brief source (always OFF by default until the user or config enables it). */
export function registerBriefSource(id: string, opts?: BriefSourceRegistration): () => void {
  const key = normSrcId(id);
  if (!key || key === 'chat_tasks') return () => {};
  const label = strOf(opts?.label).trim();
  const description = strOf(opts?.description).trim();
  const plugin = strOf(opts?.plugin).trim().toLowerCase();
  const entry: BriefSourceRegistration = {
    enabled: false,
    ...(label ? { label } : {}),
    ...(description ? { description } : {}),
    ...(plugin ? { plugin } : {}),
    ...(opts?.contribute ? { contribute: opts.contribute } : {}),
  };
  const reg = getRegistry();
  reg.set(key, entry);
  notifyRegistry();
  return () => { if (reg.get(key) === entry) { reg.delete(key); notifyRegistry(); } };
}

export function readBootPluginsRaw(): unknown {
  let raw: unknown = (globalThis as Record<string, unknown>)['__impBootPlugins'];
  if (raw === undefined && typeof document !== 'undefined') {
    try {
      const el = document.getElementById?.('imp-mvp-plugins');
      const txt = el?.tagName === 'SCRIPT' ? el.textContent?.trim() : '';
      if (txt) raw = JSON.parse(txt);
    } catch { /* ignore */ }
  }
  if (raw === undefined) {
    try {
      const hit = peekSwarmSnapRaw(getSharedOfflineCache(), 'mvp_plugins');
      if (hit && isRec(hit.payload)) raw = hit.payload;
    } catch { /* ignore */ }
  }
  return raw;
}

const BRIEF_PLUGIN_KEYS = ['swarm', 'tasks', 'flywheel', 'models', 'diff', 'views'] as const;

export function isBriefPluginEnabled(name: string, plugins?: BriefPlugins | null, rawOverride?: unknown): boolean {
  const k = name.trim().toLowerCase();
  if (!k) return false;
  if (plugins && Object.hasOwn(plugins, k) && typeof (plugins as unknown as Record<string, unknown>)[k] === 'boolean') {
    return (plugins as unknown as Record<string, boolean>)[k] === true;
  }
  const raw = rawOverride !== undefined ? rawOverride : readBootPluginsRaw();
  if (isRec(raw)) {
    const en = Array.isArray(raw['enabled'])
      ? new Set(raw['enabled'].map((e) => (typeof e === 'string' ? e : isRec(e) ? strOf(e['name'], strOf(e['id'])) : '').trim().toLowerCase()).filter(Boolean))
      : null;
    const dis = new Set(strArr(raw['disabled']).map((s) => s.trim().toLowerCase()).filter(Boolean));
    if (en || dis.size) return !dis.has(k) && (en ? en.has(k) : !OPT_IN_DEFAULT_OFF_PLUGINS.has(k));
    if (typeof raw[k] === 'boolean') return raw[k] === true;
    if (BRIEF_PLUGIN_KEYS.some((pk) => typeof raw[pk] === 'boolean')) return false;
  }
  return !OPT_IN_DEFAULT_OFF_PLUGINS.has(k);
}

export function readBriefPlugins(): BriefPlugins {
  const raw = readBootPluginsRaw();
  const has = (k: string): boolean => isBriefPluginEnabled(k, null, raw);
  return { swarm: has('swarm'), tasks: has('tasks'), flywheel: has('flywheel'), models: has('models'), diff: has('diff'), views: has('views') };
}

export function buildModelCatalogPayload(
  rows: readonly Record<string, unknown>[],
  runtimes: readonly StoreRawNode[],
  setups: readonly StoreRawNode[] = [],
): {
  readonly models: Record<string, unknown>[];
  readonly default_model?: string;
  readonly providers?: readonly { readonly id: string; readonly label: string }[];
} {
  const byId = new Map<string, Record<string, unknown>>();
  const disabledProviders = new Set<string>();
  const disabledModels = new Set<string>();
  const readyProviders: Array<{ readonly id: string; readonly label: string; readonly order: number }> = [];
  const readySetups: Array<{ readonly plugin: string; readonly provider: string; readonly order: number; readonly models: readonly unknown[] }> = [];
  for (const n of setups) {
    if (n.owner.trim() !== 'agent:lead' || !n.id.startsWith('plugin_setup:')) continue;
    const b = n.body;
    if (b['body_truncated'] === true) continue;
    const idName = n.id.slice('plugin_setup:'.length).trim();
    const plugin = strOf(b['plugin'], idName).trim();
    if (!plugin || plugin !== idName) continue;
    if (b['enabled'] !== true) {
      if (plugin !== 'models') disabledProviders.add(plugin);
      continue;
    }
    if (Array.isArray(b['models'])) {
      for (const raw of b['models']) {
        if (isRec(raw) && raw['enabled'] === false) {
          const id = strOf(raw['id']).trim();
          if (id) disabledModels.add(id);
        }
      }
    }
    if (b['state'] !== 'ready') continue;
    const provider = strOf(b['display_name']).trim() || plugin;
    const order = typeof b['sort_order'] === 'number' && Number.isFinite(b['sort_order']) ? b['sort_order'] : Number.MAX_SAFE_INTEGER;
    if (b['is_harness_provider'] === true || Array.isArray(b['models'])) {
      readyProviders.push({ id: plugin, label: provider, order });
    }
    if (b['models_exposed'] === false || !Array.isArray(b['models'])) continue;
    readySetups.push({ plugin, provider, order, models: b['models'] });
  }
  readyProviders.sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
  readySetups.sort((a, b) => a.order - b.order);
  const addSource = (prev: Record<string, unknown>, src: string): void => {
    const srcs = Array.isArray(prev['sources']) ? prev['sources'] as string[] : [strOf(prev['source_plugin'], src)];
    if (!srcs.includes(src)) prev['sources'] = [...srcs, src];
  };
  for (const r of rows) {
    const id = strOf(r['id']).trim();
    if (!id || disabledModels.has(id)) continue;
    const meta = isRec(r['meta']) ? r['meta'] : null;
    const label = strOf(r['display_name']).trim() || strOf(r['label']).trim() || id;
    const provider = strOf(r['provider']).trim();
    const tier = strOf(r['tier']).trim();
    const status = strOf(r['status']).trim();
    const src = strOf(r['source_plugin']).trim() || strOf(meta?.['source_plugin']).trim() || 'models';
    if (disabledProviders.has(src)) continue;
    const av = r['available'];
    byId.set(id, {
      id, label, source_plugin: src,
      ...(provider ? { provider } : {}),
      ...(tier ? { tier } : {}),
      ...(status ? { status } : {}),
      available: av !== false && av !== 0,
      sources: [src],
    });
  }
  for (const n of runtimes) {
    const src = strOf(n.body['plugin_id'], 'agents').trim() || 'agents';
    if (disabledProviders.has(src)) continue;
    for (const raw of strArr(n.body['models'])) {
      const id = raw.trim();
      if (!id || disabledModels.has(id)) continue;
      const prev = byId.get(id);
      if (prev) addSource(prev, src);
      else byId.set(id, { id, label: id, source_plugin: src, available: true, sources: [src] });
    }
  }
  let activeDefault = '';
  let fallbackDefault = '';
  for (const s of readySetups) {
    for (const raw of s.models) {
      if (!isRec(raw) || raw['enabled'] === false) continue;
      const id = strOf(raw['id']).trim();
      if (!id) continue;
      if (!activeDefault && raw['is_active_default'] === true) activeDefault = id;
      if (!fallbackDefault && raw['is_default'] === true) fallbackDefault = id;
      const label = strOf(raw['label']).trim() || id;
      const prev = byId.get(id);
      if (prev) {
        addSource(prev, s.plugin);
        if (!prev['provider']) prev['provider'] = s.provider;
        if (prev['label'] === id && label !== id) prev['label'] = label;
      } else {
        byId.set(id, { id, label, provider: s.provider, source_plugin: s.plugin, available: true, sources: [s.plugin] });
      }
    }
  }
  const defaultModel = activeDefault || fallbackDefault;
  return {
    models: [...byId.values()],
    ...(defaultModel ? { default_model: defaultModel } : {}),
    ...(readyProviders.length ? { providers: readyProviders.map(({ id, label }) => ({ id, label })) } : {}),
  };
}

export function buildModelCatalog(
  rows: readonly Record<string, unknown>[],
  runtimes: readonly StoreRawNode[],
  setups: readonly StoreRawNode[] = [],
): Record<string, unknown>[] {
  return buildModelCatalogPayload(rows, runtimes, setups).models;
}

const humanizeId = (id: string): string =>
  id.replace(/[._:-]+/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());

export function resolveBriefSources(
  explicit?: readonly string[] | null,
  cfgSources?: readonly string[] | null,
  opts?: { readonly plugins?: BriefPlugins | null },
): ReadonlySet<string> {
  const out = new Set<string>();
  const addAll = (xs: readonly string[] | null | undefined): void => {
    for (const s of xs ?? []) { const k = normSrcId(s); if (k) out.add(k); }
  };
  const raw = readBootPluginsRaw();
  if (explicit != null) {
    addAll(explicit);
  } else {
    addAll(DEFAULT_BRIEF_SOURCES);
    addAll(cfgSources);
    if (isRec(raw)) addAll(strArr(raw['brief_sources']));
  }
  // Plugin-gated sources (including default-disabled flywheel/cos) require BOTH an enabled package AND opt-in.
  for (const pkg of OPT_IN_DEFAULT_OFF_PLUGINS) {
    if (out.has(pkg) && !isBriefPluginEnabled(pkg, opts?.plugins, raw)) out.delete(pkg);
  }
  for (const [rawId, ent] of getRegistry()) {
    const id = normSrcId(rawId);
    const pkg = isRec(ent) ? strOf(ent.plugin).trim().toLowerCase() : '';
    if (id && pkg && out.has(id) && !isBriefPluginEnabled(pkg, opts?.plugins, raw)) out.delete(id);
  }
  return out;
}

/** Appends `?sources=` only when the user has an explicit override (`none` encodes an explicit empty set). */
export function withBriefSources(url: string, sources: readonly string[] | null | undefined): string {
  if (sources == null) return url;
  const list = normSrcList(sources);
  const val = list.length ? list.map(encodeURIComponent).join(',') : 'none';
  return `${url}${url.includes('?') ? '&' : '?'}sources=${val}`;
}

/** Lists `Chat` plus enabled/registered opt-in Brief sources (strictly OFF unless present in `selected`). */
export function listBriefSources(
  selected: ReadonlySet<string>,
  plugins?: BriefPlugins | null,
): BriefSourceDescriptor[] {
  const raw = readBootPluginsRaw();
  const byId = new Map<string, BriefSourceDescriptor>();
  byId.set('chat_tasks', {
    id: 'chat_tasks',
    label: 'Chat',
    description: 'Tasks and decisions you started in Chat',
    enabled: selected.has('chat_tasks'),
    builtin: true,
  });
  for (const [id, label, description] of BUILTIN_OPT_IN_SOURCES) {
    if (isBriefPluginEnabled(id, plugins, raw)) {
      byId.set(id, { id, label, description, enabled: selected.has(id), builtin: false });
    }
  }
  for (const [rawId, ent] of getRegistry()) {
    const id = normSrcId(rawId);
    if (!id || id === 'chat_tasks' || !isRec(ent)) continue;
    const pkg = strOf(ent.plugin).trim().toLowerCase() || (OPT_IN_DEFAULT_OFF_PLUGINS.has(id) ? id : '');
    if (pkg && !isBriefPluginEnabled(pkg, plugins, raw)) continue;
    const prev = byId.get(id);
    byId.set(id, {
      id,
      label: strOf(ent.label).trim() || prev?.label || humanizeId(id),
      description: strOf(ent.description).trim() || prev?.description || 'Opt-in source',
      enabled: selected.has(id),
      builtin: false,
    });
  }
  for (const id of selected) {
    if (!byId.has(id) && !(OPT_IN_DEFAULT_OFF_PLUGINS.has(id) && !isBriefPluginEnabled(id, plugins, raw))) {
      byId.set(id, { id, label: humanizeId(id), description: 'Configured source', enabled: true, builtin: false });
    }
  }
  return [...byId.values()];
}

export function wantsBriefBindings(sources: ReadonlySet<string>): boolean {
  for (const s of sources) if (!NON_BINDING_SOURCES.has(s)) return true;
  return false;
}

function chOf(n: StoreRawNode): string {
  const b = strOf(n.body['channel']).trim();
  if (b) return b;
  const t = n.tags.find((x) => x.startsWith('channel:') && x.length > 8);
  return t ? t.slice(8) : '';
}

export function isFlywheelTask(n: StoreRawNode): boolean {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  const s = strOf(b['source'], strOf(b['source_plugin'], strOf(m?.['source']))).trim().toLowerCase();
  return s.startsWith('flywheel') || Boolean(strOf(b['binding_id'], strOf(b['flywheel_binding_id'], strOf(m?.['binding_id']))).trim())
    || n.tags.some((t) => { const l = t.toLowerCase(); return l === 'flywheel' || l.startsWith('flywheel:') || l.startsWith('binding:') || l === 'source:flywheel' || l === 'origin:flywheel'; });
}

export function isCosTask(n: StoreRawNode): boolean {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  const s = strOf(b['source'], strOf(b['source_plugin'], strOf(m?.['source']))).trim().toLowerCase();
  return s === 'cos' || s.startsWith('cos.') || Boolean(strOf(b['loop_run_id'], strOf(b['loop_def_id'], strOf(b['draft_id']))).trim())
    || n.tags.some((t) => { const l = t.toLowerCase(); return l === 'cos' || l.startsWith('cos.') || l.startsWith('cos:') || l.startsWith('loop:') || l === 'source:cos' || l === 'origin:cos'; });
}

/** Returns the first non-chat source/origin identifier declared on a task, or `''` for chat-native/unset tasks. */
export function externalTaskSource(n: StoreRawNode): string {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  for (const raw of [b['source'], b['source_plugin'], b['origin'], b['origin_kind'], m?.['source'], m?.['origin']]) {
    const s = strOf(raw).trim().toLowerCase();
    if (s && !CHAT_NATIVE_SOURCES.has(s)) return s;
  }
  for (const t of n.tags) {
    const l = t.toLowerCase();
    if (l.startsWith('source:') || l.startsWith('origin:')) {
      const v = l.slice(7).trim();
      if (v && !CHAT_NATIVE_SOURCES.has(v)) return v;
    }
  }
  return '';
}

/** True strictly for tasks originated by a human user from Chat (fail-closed against exogenous/plugin/automated sources). */
export function isUserChatTask(n: StoreRawNode): boolean {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  if (b['synthetic'] === true || b['automated'] === true || b['external'] === true) return false;
  if (isFlywheelTask(n) || isCosTask(n) || externalTaskSource(n)) return false;
  if (strOf(b['trigger_id'], strOf(b['source_item_id'], strOf(m?.['source_item_id']))).trim()) return false;
  const tagsLc = n.tags.map((t) => t.toLowerCase());
  if (tagsLc.some((t) => AUTO_BARE_TAGS.has(t) || t.startsWith('channel:imp::'))) return false;
  const ch = chOf(n).toLowerCase();
  if (ch.startsWith('imp::') || ch === 'flywheel' || ch === 'cos') return false;
  const creator = strOf(b['created_by'], strOf(b['requested_by'], strOf(b['requester'], strOf(b['author'], n.owner)))).trim().toLowerCase();
  if (creator === 'agent:flywheel' || creator === 'agent:cos' || creator === 'system' || creator.startsWith('system:')) return false;
  const originAuthor = strOf(b['origin_author'], strOf(m?.['origin_author'])).trim().toLowerCase();
  if (originAuthor && !originAuthor.startsWith('human:')) return false;
  const originMsg = strOf(b['origin_message_id']).trim();
  const originThread = strOf(b['origin_thread_id']).trim();
  const threadId = strOf(b['thread_id']).trim();
  const src = strOf(b['source'], strOf(m?.['source'], strOf(b['origin']))).trim().toLowerCase();
  const srcView = strOf(b['source_view'], strOf(m?.['source_view'])).trim().toLowerCase();
  if (srcView && srcView !== 'chat' && !originMsg && !originThread && !threadId) return false;
  const isExplicitChat = src === 'chat' || src === 'user_chat' || srcView === 'chat' || tagsLc.includes('origin:chat') || tagsLc.includes('source:chat') || tagsLc.includes('origin:user_chat');
  if (originMsg || src === 'user_chat' || tagsLc.includes('origin:user_chat')) return true;
  return creator.startsWith('human:') && Boolean(originThread || threadId || isExplicitChat || ch);
}

export function isInternalPermissionActor(raw: string): boolean {
  const s = raw.trim().toLowerCase();
  if (!s) return false;
  if (s === 'system' || s.startsWith('system:')) return true;
  const bare = s.startsWith('agent:') ? s.slice(6) : s;
  return bare === 'system' || bare.startsWith('system:')
    || bare === 'flywheel' || bare.startsWith('flywheel-') || bare.startsWith('flywheel:')
    || bare === 'fw' || bare.startsWith('fw-')
    || bare === 'lead-flywheel' || bare.startsWith('lead-flywheel-')
    || bare === 'cos' || bare.startsWith('cos-') || bare.startsWith('cos:')
    || bare === 'lead-cos' || bare.startsWith('lead-cos-');
}

export function isStandingLeadActor(raw: string): boolean {
  const s = raw.trim().toLowerCase();
  if (!s || isInternalPermissionActor(s)) return false;
  const bare = s.startsWith('agent:') ? s.slice(6) : (s.includes(':') ? '' : s);
  return bare === 'lead' || bare.startsWith('lead-');
}

/** True for genuine tool-access / agent-permission inbox prompts eligible under `chat_tasks`. */
export function isChatPermissionInbox(n: StoreRawNode, kind: string, hasTaskId: boolean, allowPlainDecision = false): boolean {
  const b = n.body;
  const m = isRec(b['metadata']) ? b['metadata'] : null;
  const ik = (
    strOf(b['inbox_kind']).trim()
    || n.tags.find((t) => t.startsWith('inbox_kind:'))?.slice(11).trim()
    || strOf(b['kind']).trim()
    || ''
  ).toLowerCase();
  const bk = strOf(b['blocked_kind']).trim().toLowerCase();
  const isPerm = (kind === 'decision' && ik === 'decision_request' && (bk === 'tool_access_request' || allowPlainDecision))
    || (kind === 'approval' && (ik === 'tool_access_request' || ik === 'agent_permission'));
  if (!isPerm) return false;
  if (b['synthetic'] === true || b['automated'] === true || b['external'] === true) return false;
  if (isFlywheelTask(n) || isCosTask(n)) return false;
  for (const rawSrc of [b['source'], b['source_plugin'], m?.['source']]) {
    const s = strOf(rawSrc).trim().toLowerCase();
    if (s && s !== 'inbox' && !CHAT_NATIVE_SOURCES.has(s)) return false;
  }
  for (const rawOrigin of [b['origin'], m?.['origin']]) {
    const origin = strOf(rawOrigin).trim().toLowerCase();
    // InboxBroker stamps `origin: "agent:<runtime_id>"` (e.g. `agent:acp`) on live session prompts.
    if (origin && !CHAT_NATIVE_SOURCES.has(origin) && (!origin.startsWith('agent:') || origin.length <= 6 || isInternalPermissionActor(origin))) {
      return false;
    }
  }
  for (const t of n.tags) {
    const l = t.toLowerCase();
    if (AUTO_BARE_TAGS.has(l) || l.startsWith('channel:imp::')) return false;
    if (l.startsWith('source:') || l.startsWith('origin:')) {
      const v = l.slice(7).trim();
      if (v && v !== 'inbox' && !CHAT_NATIVE_SOURCES.has(v)) return false;
    }
  }
  const ch = chOf(n).toLowerCase();
  if (ch.startsWith('imp::') || ch === 'flywheel' || ch === 'cos') return false;
  const agentId = strOf(b['agent_id']).trim() || strOf(m?.['agent_id']).trim();
  const reqBy = strOf(b['requested_by']).trim();
  const requester = strOf(b['requester']).trim();
  const principal = strOf(b['principal']).trim();
  if ([agentId, strOf(m?.['agent_id']), reqBy, requester, principal, n.owner].some(isInternalPermissionActor)) return false;
  if (hasTaskId) return true;
  if (strOf(b['thread_id']).trim() || strOf(b['origin_thread_id']).trim() || strOf(b['origin_message_id']).trim() || ch) {
    return true;
  }
  return isStandingLeadActor(agentId || reqBy || requester || principal || n.owner);
}

export function allowBriefInbox(
  sources: ReadonlySet<string>,
  chatTaskIds: ReadonlySet<string>,
  n: StoreRawNode,
  kind: string,
  src: string,
  taskId: string,
  bindingId: string,
  targetRef: string,
): boolean {
  const b = n.body, srcLc = src.toLowerCase();
  const isFw = srcLc === 'flywheel' || Boolean(bindingId) || n.id.startsWith('inbox_decision_fw_') || targetRef.startsWith('lane:');
  const isCos = srcLc === 'cos' || Boolean(strOf(b['draft_id']) || strOf(b['loop_run_id'])) || targetRef.startsWith('cos:');
  const chatSrc = !isFw && !isCos && (!srcLc || srcLc === 'inbox' || CHAT_NATIVE_SOURCES.has(srcLc));
  const gatesChat = chatSrc && (
    taskId
      ? chatTaskIds.has(taskId) && (kind === 'decision' || isChatPermissionInbox(n, kind, true))
      : isChatPermissionInbox(n, kind, false)
  );
  return (sources.has('chat_tasks') && gatesChat)
    || (isFw && sources.has('flywheel'))
    || (isCos && sources.has('cos'))
    || (!isFw && !isCos && sources.has('inbox'))
    || (!isFw && !isCos && srcLc !== 'chat_tasks' && sources.has(srcLc));
}

export function allowBriefTask(sources: ReadonlySet<string>, chatTaskIds: ReadonlySet<string>, tn: StoreRawNode): boolean {
  if (isFlywheelTask(tn)) return sources.has('flywheel');
  if (isCosTask(tn)) return sources.has('cos');
  const ext = externalTaskSource(tn);
  return sources.has('all_tasks')
    || sources.has('tasks')
    || (sources.has('chat_tasks') && chatTaskIds.has(tn.id))
    || (Boolean(ext) && sources.has(ext));
}

export function allowBriefBinding(sources: ReadonlySet<string>, src: string, isFlywheel = false): boolean {
  const lc = src.toLowerCase();
  if (isFlywheel || lc === 'flywheel' || lc.startsWith('flywheel.')) return sources.has('flywheel');
  return sources.has('flywheel') || sources.has('triage') || (lc !== 'chat_tasks' && sources.has(lc));
}

export function appendBriefContributors(
  decide: BriefDecideItem[],
  sources: ReadonlySet<string>,
  isSnoozed: (itemId: string, rawId: string) => boolean,
  ctx: Parameters<BriefSourceContributor>[0],
): void {
  const reg = getRegistry();
  if (reg.size === 0) return;
  const seen = new Set(decide.map((d) => d.id));
  for (const [rawId, ent] of reg) {
    const id = normSrcId(rawId);
    if (!id || !isRec(ent) || typeof ent.contribute !== 'function' || !sources.has(id)) continue;
    for (const it of ent.contribute(ctx)) {
      if (!seen.has(it.id) && !isSnoozed(it.id, it.links.node_id ?? it.id)) {
        seen.add(it.id);
        decide.push(it);
      }
    }
  }
}

/** Revision-fenced canonical dismissal check matching `packages/swarm/src/waiting.rs::is_notice_dismissed`. */
export function isNoticeDismissed(body: Record<string, unknown>, version: number): boolean {
  const at = body['dismissed_at_ms'], rev = body['dismissed_rev'];
  if (typeof at !== 'number' || !Number.isSafeInteger(at) || at <= 0) return false;
  if (typeof rev !== 'number' || !Number.isSafeInteger(rev) || rev < 1) return false;
  if (version > rev) return false;
  const se = body['stage_entered_ms'];
  return typeof se !== 'number' || !Number.isFinite(se) || se <= at;
}

/** Extracts the canonical Store node ID from a Brief `item_id` (`<kind>:<entity>:<id>`) or raw ID. */
export function canonicalIdFromBriefItemId(itemId: string): string {
  const t = itemId.trim().replace(/^node:/, '');
  const m = /^(?:decision|approval|review|blocked|triage):(?:inbox|task|binding|message|draft|commitment):(.+)$/.exec(t);
  return (m ? m[1]! : t).trim();
}

export interface SwarmVerbIo {
  readonly storeId: string;
  readonly principal: string;
  readonly clientOpId: string;
  readonly tsMs: number;
  readonly signal: AbortSignal;
  readNode(id: string, sig: AbortSignal): Promise<{ readonly resp: Response; readonly data: Record<string, unknown>; readonly node: StoreRawNode | null }>;
  commit(body: Record<string, unknown>, sig: AbortSignal): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }>;
}

function mkTx(io: SwarmVerbIo) {
  let last: { readonly resp: Response; readonly data: Record<string, unknown> } | null = null;
  const tx: ProtocolVerbTransport = {
    async commit(cr, cs) {
      last = await io.commit({ preconditions: cr.preconditions, ops: cr.ops, client_op_id: cr.clientOpId }, cs);
      if (last.resp.ok) return { ok: true, headSeq: numOf(last.data['head_seq'], 0), ...(last.data['deduped'] === true ? { deduplicated: true } : {}) };
      const st = last.resp.status;
      return {
        ok: false,
        kind: st === 409 ? 'precondition' : st === 403 ? 'permission' : st === 400 ? 'validation' : 'backend',
        code: strOf(last.data['code'], `HTTP_${st}`),
        message: strOf(last.data['error'], `HTTP ${st}`),
        sent: true,
      };
    },
    async read(_s, q, rs) {
      const r = q.kind === 'node' ? await io.readNode(q.id, rs) : null;
      return { kind: 'node', node: (r?.node ?? null) as unknown as NodeRecord | null, asOfSeq: 0 } as never;
    },
  };
  const fail = (vr: { readonly status: number; readonly code: string; readonly message: string }): Response =>
    last && !last.resp.ok ? jsonResp(last.resp.status, last.data) : jsonResp(vr.status, { ok: false, code: vr.code, error: vr.message });
  return { tx, fail };
}

/** Commits `wait.clear` with the fail-closed linked-decision guard (specs/canonical-view-state.md). */
export async function commitWaitClear(
  io: SwarmVerbIo,
  node: StoreRawNode,
  body: Record<string, unknown>,
  ops: Record<string, unknown>[],
  hasRemovedWait: boolean,
  nextVersion: number,
  nextWaits: readonly Record<string, unknown>[],
): Promise<Response> {
  const extraPre: Record<string, unknown>[] = [];
  const linkedDecId = strOf(node.body['decision_id']).trim().replace(/^node:/, '');
  if (linkedDecId && hasRemovedWait) {
    const decRd = await io.readNode(linkedDecId, io.signal);
    if (!decRd.resp.ok) return jsonResp(decRd.resp.status, decRd.data);
    const dn = decRd.node;
    if (dn) {
      const db = dn.body, dm = isRec(db['metadata']) ? db['metadata'] : null;
      const dSt = strOf(db['status'], 'pending').trim().toLowerCase();
      const dDs = strOf(db['decision_status']).trim().toLowerCase();
      const dMsg = strOf(dm?.['message_id']).trim().replace(/^node:/, '');
      const hasTermTag = dn.tags.some((t) => t === 'status:responded' || t === 'status:resolved' || t === 'status:cancelled' || t === 'status:archived');
      const isOpen = !hasTermTag && dSt === 'pending' && db['resolved'] !== true && (dDs === '' || dDs === 'open' || dDs === 'clarifying');
      if (isOpen && (!dMsg || dMsg === node.id)) {
        if (body['cancel_linked_decision'] !== true) {
          return jsonResp(409, {
            ok: false,
            code: 'E_LINKED_DECISION_OPEN',
            error: `Cannot clear wait while linked decision '${linkedDecId}' is open`,
            decision_id: linkedDecId,
          });
        }
        if (!io.principal.startsWith('human:')) {
          return jsonResp(403, { ok: false, code: 'E_FORBIDDEN', error: 'Only a human principal may cancel a linked decision' });
        }
        const cancelReason = strOf(body['reason']).trim();
        if (!cancelReason) {
          return jsonResp(400, { ok: false, code: 'E_VALIDATION', error: 'reason is required when cancel_linked_decision is true' });
        }
        const dcMod = await import('@imp/components/decision_card.js');
        const built = dcMod.buildCanonicalDecisionRespondCommit(
          dn, { action: 'cancel', reason: cancelReason, expected_version: dn.version }, io.principal, io.tsMs,
        );
        if (!built.ok) return jsonResp(built.status, { ok: false, code: built.code, error: built.error });
        if (built.changed) {
          extraPre.push(...(built.preconditions as unknown as Record<string, unknown>[]));
          ops.push(...(built.ops as unknown as Record<string, unknown>[]));
        }
      }
    }
  }
  const { tx, fail } = mkTx(io);
  const vr = await dispatchProtocolVerb(tx, {
    storeId: io.storeId || 'default',
    verb: 'wait.clear',
    target_ref: node.id,
    expected_rev: node.version,
    door: 'two_way',
    actor: io.principal,
    clientOpId: io.clientOpId,
    preconditions: extraPre as unknown as readonly Precondition[],
    ops: ops as unknown as readonly CommitOp[],
  }, io.signal);
  if (!vr.ok) return fail(vr);
  return jsonResp(200, { ok: true, version: nextVersion, changed: true, waiting_on: nextWaits });
}

/** Routes Brief snooze/unsnooze/dismiss/undismiss to canonical entity protocol verbs (zero overlay-silo writes). */
export async function commitBriefCanonicalAction(
  io: SwarmVerbIo,
  action: 'dismiss' | 'undismiss' | 'snooze' | 'unsnooze',
  itemId: string,
  body: Record<string, unknown>,
): Promise<Response> {
  const targetRef = canonicalIdFromBriefItemId(strOf(body['target_ref'], itemId));
  if (!targetRef) return jsonResp(400, { ok: false, code: 'E_INVALID_TARGET', error: 'Missing canonical target_ref/item_id' });
  const rd = await io.readNode(targetRef, io.signal);
  if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
  const n = rd.node;
  if (!n) return jsonResp(404, { ok: false, code: 'E_NOT_FOUND', error: `Node '${targetRef}' not found` });
  const expRev = typeof body['expected_rev'] === 'number'
    ? body['expected_rev']
    : (typeof body['expected_version'] === 'number' ? body['expected_version'] : n.version);
  const untilMs = numOf(body['until_ms'], io.tsMs + 86_400_000);
  const reason = strOf(body['reason']).trim() || 'dismissed from brief';
  const isInbox = n.tags.includes('inbox') || n.tags.includes('decision:v1') || /^(?:decision|approval):inbox:/.test(itemId);
  const isBinding = n.tags.includes('flywheel_binding') || n.tags.some((t) => t.startsWith('triage:')) || itemId.startsWith('triage:binding:');
  const isDraft = n.tags.includes('cos.draft') || targetRef.startsWith('cos:draft:');
  const isCommit = n.tags.includes('cos.commitment') || targetRef.startsWith('cos:commitment:');
  const { tx, fail } = mkTx(io);
  const base = { storeId: io.storeId || 'default', target_ref: n.id, expected_rev: expRev, actor: io.principal, clientOpId: io.clientOpId, nowMs: io.tsMs };
  let vr;
  if (isInbox) {
    if (action === 'undismiss') return jsonResp(400, { ok: false, code: 'E_UNSUPPORTED_ACTION', error: 'Cancelled decisions cannot be undismissed' });
    if (action === 'dismiss') {
      const dcMod = await import('@imp/components/decision_card.js');
      const linkedMessage = await readLinkedDecisionMessage(io, n);
      vr = await dispatchProtocolVerb(tx, {
        ...base, verb: 'decision.cancel', door: 'two_way', node: n, params: { reason },
        ...(linkedMessage ? {
          buildCommit: () => {
            const r = dcMod.buildCanonicalDecisionRespondCommit(
              n, { action: 'cancel', reason, expected_version: expRev }, io.principal, io.tsMs, { linkedMessage },
            );
            return r.ok
              ? { ok: true as const, changed: r.changed, ops: r.ops as unknown as readonly CommitOp[], preconditions: r.preconditions as unknown as readonly Precondition[] }
              : { ok: false as const, status: r.status, code: r.code, error: r.error };
          },
        } : {}),
      }, io.signal);
    } else {
      vr = await dispatchProtocolVerb(tx, { ...base, verb: 'decision.snooze', door: 'two_way', params: { snoozed_until_ms: action === 'snooze' ? untilMs : null } }, io.signal);
    }
  } else if (isBinding) {
    const fwAct = action === 'snooze' ? 'defer' : action === 'dismiss' ? 'reject' : 'reopen';
    const isExt = Boolean(n.body['external']) || (strOf(n.body['executor']) !== '' && strOf(n.body['executor']) !== 'impromptu');
    const door = fwAct === 'reject' && isExt ? 'one_way' : 'two_way';
    const params: JsonObject = {
      binding_id: n.id,
      action: fwAct,
      expected_version: expRev,
      ...(fwAct === 'defer' ? { until_ms: untilMs, snoozed_until_ms: untilMs } : {}),
      ...(fwAct === 'reject' ? { reason } : {}),
    };
    vr = await dispatchProtocolVerb(tx, {
      ...base, verb: 'flywheel.triage', door, assignee: 'agent:flywheel', params,
      ...(door === 'one_way' && body['confirmed'] === true ? { confirmed: true, approval: { approvedBy: io.principal, approvedAtMs: io.tsMs } } : {}),
    }, io.signal);
  } else if (isDraft) {
    if (action === 'dismiss') {
      vr = await dispatchProtocolVerb(tx, {
        ...base, verb: 'cos.control', door: 'two_way', assignee: 'agent:cos',
        params: { action: 'reject_draft', draft_id: n.id, caller_principal: io.principal, provenance: 'directive', expected_version: expRev, reason },
      }, io.signal);
    } else if (action === 'snooze' || action === 'unsnooze') {
      vr = await dispatchProtocolVerb(tx, {
        ...base, verb: 'decision.snooze', door: 'two_way',
        params: { snoozed_until_ms: action === 'snooze' ? untilMs : null },
      }, io.signal);
    } else {
      return jsonResp(400, { ok: false, code: 'E_UNSUPPORTED_ACTION', error: 'Rejected drafts cannot be undismissed' });
    }
  } else if (isCommit) {
    vr = await dispatchProtocolVerb(tx, {
      ...base, verb: 'cos.commitment.update', door: 'two_way', assignee: 'agent:cos',
      params: {
        commitment_id: n.id,
        caller_principal: io.principal,
        provenance: 'directive',
        expected_version: expRev,
        ...(action === 'snooze' || action === 'unsnooze'
          ? { snoozed_until_ms: action === 'snooze' ? untilMs : null }
          : { resolved_at_ms: action === 'dismiss' ? io.tsMs : null }),
      },
    }, io.signal);
  } else {
    const params: JsonObject = action === 'snooze'
      ? { snoozed_until_ms: untilMs }
      : action === 'unsnooze'
        ? { snoozed_until_ms: null }
        : action === 'dismiss'
          ? { dismissed_at_ms: io.tsMs, dismissed_rev: expRev + 1 }
          : { dismissed_at_ms: null, dismissed_rev: null };
    vr = await dispatchProtocolVerb(tx, { ...base, verb: 'task.snooze', door: 'two_way', params }, io.signal);
  }
  if (!vr.ok) return fail(vr);
  return jsonResp(200, { ok: true, head_seq: vr.commit.ok ? vr.commit.headSeq : 0, ...(vr.commandId ? { command_id: vr.commandId } : {}) });
}

/** Routes `PATCH /api/tasks/:id` through `task.transition`, keeping `body.status` and `status:*` tags in sync. */
export async function commitTaskPatchTransition(
  io: SwarmVerbIo,
  tid: string,
  body: Record<string, unknown>,
): Promise<Response> {
  const rd = await io.readNode(tid, io.signal);
  if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
  if (!rd.node) return jsonResp(404, { error: `Task '${tid}' not found` });
  const expRev = typeof body['expected_rev'] === 'number'
    ? body['expected_rev']
    : (typeof body['expected_version'] === 'number' ? body['expected_version'] : rd.node.version);
  const cleanBody = { ...body };
  delete cleanBody['expected_rev'];
  delete cleanBody['expected_version'];
  delete cleanBody['client_op_id'];
  const nextStatus = typeof cleanBody['status'] === 'string' ? cleanBody['status'].trim().toLowerCase() : '';
  const nextTags = nextStatus
    ? [...rd.node.tags.filter((t) => !t.startsWith('status:')), `status:${nextStatus}`]
    : rd.node.tags;
  const nextBody = { ...rd.node.body, ...cleanBody, ...(nextStatus ? { status: nextStatus } : {}), updated_at_ms: io.tsMs };
  const { tx, fail } = mkTx(io);
  const vr = await dispatchProtocolVerb(tx, {
    storeId: io.storeId || 'default',
    verb: 'task.transition',
    target_ref: rd.node.id,
    expected_rev: expRev,
    door: 'two_way',
    actor: io.principal,
    clientOpId: io.clientOpId,
    ops: [{ PutNode: { id: rd.node.id, ...(rd.node.owner ? { owner: rd.node.owner } : {}), tags: nextTags, body: nextBody } }] as unknown as readonly CommitOp[],
  }, io.signal);
  if (!vr.ok) return fail(vr);
  return jsonResp(200, { ok: true, head_seq: vr.commit.ok ? vr.commit.headSeq : 0 });
}

async function readLinkedDecisionMessage(io: SwarmVerbIo, n: StoreRawNode | null): Promise<StoreRawNode | null> {
  if (!n) return null;
  const meta = isRec(n.body['metadata']) ? n.body['metadata'] : null;
  const mid = strOf(meta?.['message_id']).trim().replace(/^node:/, '')
    || n.outEdges.find((e) => e.kind === 'inbox_for' && e.dst.trim().replace(/^node:/, '').startsWith('msg-'))?.dst.trim().replace(/^node:/, '')
    || '';
  if (!mid || mid === n.id) return null;
  const mrd = await io.readNode(mid, io.signal);
  return mrd.resp.ok ? mrd.node : null;
}

/** Handles `POST /api/inbox/:id/respond`, co-clearing `waiting:*` on the linked Chat message when safe. */
export async function commitInboxDecisionRespond(
  io: SwarmVerbIo,
  path: string,
  body: Record<string, unknown>,
): Promise<Response> {
  const dcMod = await import('@imp/components/decision_card.js');
  const inboxId = dcMod.parseCanonicalDecisionRespondPath(path);
  if (!inboxId) return jsonResp(400, { ok: false, code: 'E_VALIDATION', error: 'Invalid decision inbox path' });
  const rd = await io.readNode(inboxId, io.signal);
  if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
  if (rd.node && strOf(body['decision']).trim()) {
    const ik = (strOf(rd.node.body['inbox_kind']) || rd.node.tags.find((t) => t.startsWith('inbox_kind:'))?.slice(11) || strOf(rd.node.body['kind'])).trim().toLowerCase();
    if (ik === 'tool_access_request' || ik === 'agent_permission') {
      return (await import('./swarm_aux.js')).commitToolAccessRespond(io, rd.node, body);
    }
  }
  const action = strOf(body['action'], 'decide').trim().toLowerCase();
  const opId = strOf(body['client_op_id']).trim() || io.clientOpId;
  const effBody = action === 'decide' && opId && !strOf(body['client_op_id']).trim()
    ? { ...body, client_op_id: opId }
    : body;
  const linkedMessage = action === 'start_discussion' ? null : await readLinkedDecisionMessage(io, rd.node);
  const baseOpts = { allowLegacy: true, ...(linkedMessage ? { linkedMessage } : {}) };
  const withExistingChannel = async (
    resBody: Readonly<Record<string, unknown>>,
    tid: string | undefined,
    deduped = false,
  ): Promise<Response> => {
    let ch = strOf(resBody['channel']).trim();
    if (tid) {
      const trd = await io.readNode(tid, io.signal);
      const saved = trd.resp.ok && trd.node ? strOf(trd.node.body['channel']).trim() : '';
      if (saved) ch = saved;
    }
    return jsonResp(200, { ...resBody, ...(ch ? { channel: ch } : {}), ...(deduped ? { deduped: true } : {}) });
  };
  let built = dcMod.buildCanonicalDecisionRespondCommit(rd.node, effBody, io.principal, io.tsMs, baseOpts);
  if (!built.ok && built.code === 'E_POLICY_NODE_REQUIRED') {
    const prd = await io.readNode(dcMod.PROTECTED_ROOT_APPROVALS_NODE_ID, io.signal);
    if (!prd.resp.ok) return jsonResp(prd.resp.status, prd.data);
    built = dcMod.buildCanonicalDecisionRespondCommit(rd.node, effBody, io.principal, io.tsMs, { ...baseOpts, policyNode: prd.node });
  }
  if (!built.ok) return jsonResp(built.status, { ok: false, code: built.code, error: built.error });
  if (!built.changed) {
    return action === 'start_discussion'
      ? withExistingChannel(built.responseBody, built.discussionThreadId)
      : jsonResp(200, built.responseBody);
  }
  const { resp, data } = await io.commit({
    preconditions: built.preconditions,
    ops: built.ops,
    client_op_id: opId,
  }, io.signal);
  if (!resp.ok) {
    if (resp.status === 409 && (action === 'start_discussion' || (action === 'decide' && Boolean(opId)))) {
      const fresh = await io.readNode(inboxId, io.signal);
      if (fresh.resp.ok && fresh.node) {
        const retry = dcMod.buildCanonicalDecisionRespondCommit(fresh.node, effBody, io.principal, io.tsMs, baseOpts);
        if (retry.ok && !retry.changed) {
          return withExistingChannel(retry.responseBody, retry.discussionThreadId, true);
        }
      }
    }
    return jsonResp(resp.status, data);
  }
  const headSeq = numOf(data['head_seq'], 0);
  return jsonResp(200, { ...built.responseBody, seq: headSeq, head_seq: headSeq, deduped: data['deduped'] === true });
}

const ACTIVE_STATUS_META: Readonly<Record<string, readonly [string, BriefActiveTone, number]>> = {
  in_progress: ['In progress', 'accent', 0],
  running: ['In progress', 'accent', 0],
  in_review: ['In review', 'warn', 1],
  approved: ['Approved', 'ok', 2],
  submitted: ['Submitted', 'ok', 3],
  blocked: ['Blocked', 'danger', 4],
  needs_decision: ['Pending', 'warn', 4],
  todo: ['Queued', 'neutral', 5],
  queued: ['Queued', 'neutral', 5],
  ready: ['Queued', 'neutral', 5],
};
const activeRank = (st: string): number => ACTIVE_STATUS_META[st]?.[2] ?? 6;

/** Projects an open, non-waiting task into a compact high-level Brief `Active` status row. */
export function projectBriefActiveTask(tn: StoreRawNode, status: string, ch: string): BriefActiveItem {
  const b = tn.body;
  const [status_label, tone] = ACTIVE_STATUS_META[status] ?? [humanizeId(status || 'open'), 'neutral'];
  const tid = strOf(b['origin_thread_id'], strOf(b['thread_id'])).trim();
  const route = tid
    ? `/?view=chat&thread=${encodeURIComponent(tid)}${ch ? `&channel=${encodeURIComponent(ch)}` : ''}`
    : `/?view=tasks&task=${encodeURIComponent(tn.id)}`;
  const note = strOf(b['active_form']).trim();
  const src = externalTaskSource(tn) || 'chat_tasks';
  return {
    id: tn.id,
    title: strOf(b['title'], tn.id).trim() || tn.id,
    status,
    status_label,
    tone,
    source: src,
    priority: numOf(b['priority'], 2),
    updated_at_ms: Math.max(0, numOf(b['updated_at_ms'], numOf(b['updated_at'], tn.updated_at))),
    route,
    ...(note ? { note } : {}),
    ...(ch ? { channel: ch } : {}),
    ...(tid ? { thread_id: tid } : {}),
  };
}

export function sortBriefActive(items: BriefActiveItem[]): BriefActiveItem[] {
  return items
    .sort((a, b) => activeRank(a.status) - activeRank(b.status) || a.priority - b.priority || b.updated_at_ms - a.updated_at_ms)
    .slice(0, 50);
}

export const activeItemTags = (a: BriefActiveItem): string[] =>
  ['active', a.status, `p${a.priority}`, a.source, ...(a.channel ? [a.channel] : [])];

export function filterBriefActive(
  items: readonly BriefActiveItem[] | undefined,
  tags: readonly string[],
  needle: string,
  matchTags: (itemTags: readonly string[], queryTags: readonly string[]) => boolean,
): readonly BriefActiveItem[] {
  if (!items?.length) return [];
  if (!tags.length && !needle) return items;
  return items.filter((a) => {
    if (tags.length && !matchTags(activeItemTags(a), tags)) return false;
    if (!needle) return true;
    return [a.title, a.status_label, a.note, a.channel, a.source].some((p) => typeof p === 'string' && p.toLowerCase().includes(needle));
  });
}

const normSid = (raw?: string): string => {
  const s = raw?.trim() || 'default';
  return PROTO_KEYS.has(s) ? 'default' : s.slice(0, 128);
};

function parseSourcesPref(raw: unknown): Record<string, string[]> {
  if (!isRec(raw) || raw['v'] !== 1 || !isRec(raw['s'])) return {};
  const out: Record<string, string[]> = {};
  for (const [k, v] of Object.entries(raw['s']).slice(0, 32)) {
    if (!k || PROTO_KEYS.has(k) || !Array.isArray(v)) continue;
    out[k] = normSrcList(v);
  }
  return out;
}

/** Binds per-store Brief `Sources` overrides to `ctx.state.local('persisted', 'swarm.brief.sources', null)`. */
export function bindBriefSourcesPref(
  state: unknown,
  getStoreId: () => string,
  onApply: (next: readonly string[] | null, initial: boolean) => void,
  sig: AbortSignal,
): (next: readonly string[]) => void {
  const host = state as Partial<ChannelMuteStateHost> | null | undefined;
  let slot: { value: JsonValue; peek(): JsonValue } | null = null;
  if (host && typeof host.local === 'function') {
    try { slot = host.local<JsonValue>('persisted', BRIEF_SOURCES_STORAGE_KEY, null); } catch { slot = null; }
  }
  let byStore: Record<string, string[]> = {};
  let writing = false;
  let first = true;
  if (slot) {
    const s = slot;
    effect(() => {
      const raw = s.value;
      const sid = normSid(host?.sync?.value.storeId || getStoreId());
      if (writing) return;
      byStore = parseSourcesPref(raw);
      const cur = Object.hasOwn(byStore, sid) ? byStore[sid]! : null;
      const isInit = first;
      first = false;
      untrack(() => onApply(cur, isInit));
    }, { signal: sig });
  }
  return (next: readonly string[]): void => {
    const sid = normSid(getStoreId());
    const list = normSrcList(next);
    const copy: Record<string, string[]> = { ...byStore, [sid]: list };
    const ks = Object.keys(copy);
    if (ks.length > 32) {
      const drop = ks.find((k) => k !== sid);
      if (drop) delete copy[drop];
    }
    byStore = copy;
    if (slot) {
      writing = true;
      try { slot.value = { v: 1, s: copy }; } catch { /* tainted widget */ }
      finally { writing = false; }
    }
    onApply(list, false);
  };
}

const BRIEF_SRC_CSS = `@layer widgets{
.swarm-br>.sb-scr>.sb-head{display:flex;align-items:center;justify-content:space-between;gap:var(--imp-space-2);min-inline-size:0;min-block-size:var(--imp-control-sm);margin-block-start:0;padding-inline:var(--imp-space-1)}
.sb-head>[data-part='brief-summary']{flex:1 1 0%;min-inline-size:0}
.sb-head>imp-button{flex:none}
.sb-src-hint{color:var(--imp-fg-muted);font-weight:var(--imp-fw-medium)}
imp-popover.sb-src-pop{inline-size:20rem;max-inline-size:calc(100% - var(--imp-space-4));padding:var(--imp-space-3);gap:var(--imp-space-2);scrollbar-gutter:auto;box-sizing:border-box}
.sb-src-hd{display:flex;flex-direction:column;gap:var(--imp-space-1);padding-block-end:var(--imp-space-2);border-block-end:var(--imp-border-width) solid var(--imp-border-subtle)}
.sb-src-title{margin:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-semibold);color:var(--imp-fg)}
.sb-src-list{display:flex;flex-direction:column;gap:var(--imp-space-1);min-inline-size:0}
.sb-src-row{display:flex;align-items:center;justify-content:space-between;gap:var(--imp-space-3);min-block-size:2.5rem;padding:var(--imp-space-1) var(--imp-space-2);border-radius:var(--imp-radius-sm);cursor:pointer;box-sizing:border-box}
.sb-src-row:hover{background:var(--imp-state-hover)}
.sb-src-txt{display:flex;flex-direction:column;min-inline-size:0;flex:1 1 0%}
.sb-src-name{font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium);color:var(--imp-fg);line-height:1.3}
.sb-src-desc{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);line-height:1.35;overflow-wrap:anywhere}
.sb-src-row>imp-switch{flex:none}
.sb-src-foot{padding-block-start:var(--imp-space-1);border-block-start:var(--imp-border-width) solid var(--imp-border-subtle)}
.sb-act-list{display:flex;flex-direction:column;min-inline-size:0;border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-md);background:var(--imp-surface-2);overflow:hidden}
.sb-act-row{display:flex;align-items:center;gap:var(--imp-space-2);inline-size:100%;min-inline-size:0;min-block-size:2.375rem;padding:var(--imp-space-1) var(--imp-space-3);margin:0;border:0;border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);background:transparent;color:var(--imp-fg);font:inherit;text-align:start;cursor:pointer;box-sizing:border-box}
.sb-act-row:first-child{border-block-start:0}
.sb-act-row:hover{background:var(--imp-state-hover)}
.sb-act-row:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
.sb-act-title{flex:0 1 auto;min-inline-size:0;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium);color:var(--imp-fg)}
.sb-act-meta{flex:1 1 0%;min-inline-size:0;font-size:var(--imp-fs-xs);color:var(--imp-fg-muted)}
.sb-act-age{flex:none;margin-inline-start:auto;font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);white-space:nowrap}
.sb-act-chev{flex:none;color:var(--imp-fg-muted)}
@media (max-width:600px){
.sb-act-row{display:grid;grid-template-columns:auto minmax(0,1fr) auto auto;row-gap:var(--imp-space-1);padding:var(--imp-space-2)}
.sb-act-meta{grid-column:1/-1;grid-row:2}
.sb-act-age{grid-column:3;grid-row:1}
.sb-act-chev{grid-column:4;grid-row:1}
}
@media (any-pointer:coarse){
.sb-head,.sb-src-row,.sb-act-row{min-block-size:var(--imp-touch-min)}
}
@media (forced-colors:active){
.sb-act-list,.sb-act-row{border-color:CanvasText}
}}`;

const srcStyledDocs = new WeakSet<Document>();
let srcElsLoaded = false;
function ensureSourcesUi(doc: Document): void {
  if (!srcElsLoaded && typeof HTMLElement !== 'undefined' && typeof customElements !== 'undefined') {
    srcElsLoaded = true;
    void import('@imp/components/popover.js').catch(() => { srcElsLoaded = false; });
    void import('@imp/components/switch.js').catch(() => { srcElsLoaded = false; });
  }
  if (srcStyledDocs.has(doc)) return;
  const C = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!C || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const s = new C(); s.replaceSync(BRIEF_SRC_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, s]; srcStyledDocs.add(doc);
  } catch { /* shim */ }
}

const el = <T extends HTMLElement = HTMLDivElement>(doc: Document, tag: string, cls = '', part = ''): T => {
  const n = doc.createElement(tag) as T;
  if (cls) n.className = cls;
  if (part) n.dataset['part'] = part;
  return n;
};
const setTxt = (n: Node, s: string): void => { if (n.textContent !== s) n.textContent = s; };

export interface BriefSourcesBar {
  readonly bar: HTMLDivElement;
  readonly pop: ImpPopover;
  sync(summary: string, selected: ReadonlySet<string>, plugins?: BriefPlugins | null): void;
  close(): void;
}

/** Builds the quiet Brief summary + `Sources` trigger and `<imp-popover>` of `<imp-switch>` toggles. */
export function mountBriefSourcesBar(
  doc: Document,
  opts: {
    readonly signal: AbortSignal;
    readonly onChange: (next: readonly string[]) => void;
    readonly onOpen?: () => void;
  },
): BriefSourcesBar {
  ensureSourcesUi(doc);
  const { signal: sig } = opts;
  const bar = el(doc, 'div', 'sb-head', 'brief-header');
  const sum = el<HTMLSpanElement>(doc, 'span', 'sb-meta sb-ell', 'brief-summary');
  const btn = el<ImpButton>(doc, 'imp-button');
  btn.size = 'sm'; btn.variant = 'ghost'; btn.dataset['action'] = 'brief-sources';
  const ic = el<ImpIcon>(doc, 'imp-icon'); ic.name = 'sliders'; ic.size = 'sm';
  const lbl = el<HTMLSpanElement>(doc, 'span', 'sb-ell'); lbl.textContent = 'Sources';
  const hint = el<HTMLSpanElement>(doc, 'span', 'sb-src-hint', 'brief-sources-hint');
  btn.append(ic, lbl, hint);
  bar.append(sum, btn);

  const pop = el<ImpPopover>(doc, 'imp-popover', 'sb-src-pop', 'brief-sources-popover');
  pop.setAttribute('placement', 'bottom-end');
  pop.setAttribute('trigger', 'click');
  pop.setAttribute('aria-label', 'Brief sources');
  pop.anchor = btn;
  const hd = el(doc, 'div', 'sb-src-hd');
  const title = el<HTMLHeadingElement>(doc, 'h3', 'sb-src-title'); title.textContent = 'Sources';
  const sub = el<HTMLSpanElement>(doc, 'span', 'sb-meta'); sub.textContent = 'Only selected sources appear in Brief.';
  hd.append(title, sub);
  const list = el(doc, 'div', 'sb-src-list', 'brief-sources-list');
  const foot = el(doc, 'div', 'sb-meta sb-src-foot', 'brief-sources-empty-note');
  foot.textContent = 'No extra source plugins enabled.';
  foot.hidden = true;
  pop.append(hd, list, foot);

  let lastSel: ReadonlySet<string> = new Set(DEFAULT_BRIEF_SOURCES);
  let lastPlugins: BriefPlugins | null | undefined;
  let lastSum = '';
  const rows = new Map<string, { row: HTMLDivElement; name: HTMLSpanElement; desc: HTMLSpanElement; sw: ImpSwitch }>();

  const render = (): void => {
    setTxt(sum, lastSum);
    const items = listBriefSources(lastSel, lastPlugins);
    const on = items.filter((d) => d.enabled);
    const hText = on.length === 0 ? 'None' : on.length === 1 ? on[0]!.label : String(on.length);
    setTxt(hint, `\u00b7 ${hText}`);
    btn.setAttribute('aria-label', `Brief sources (${hText})`);
    const keep = new Set<string>();
    const ordered: HTMLElement[] = [];
    for (const d of items) {
      keep.add(d.id);
      let r = rows.get(d.id);
      if (!r) {
        const row = el(doc, 'div', 'sb-src-row'); row.dataset['sourceId'] = d.id;
        const txt = el(doc, 'div', 'sb-src-txt');
        const name = el<HTMLSpanElement>(doc, 'span', 'sb-src-name');
        const desc = el<HTMLSpanElement>(doc, 'span', 'sb-src-desc');
        txt.append(name, desc);
        const sw = el<ImpSwitch>(doc, 'imp-switch');
        sw.size = 'sm'; sw.dataset['sourceToggle'] = d.id;
        sw.addEventListener('imp-change', (ev) => {
          const det = (ev as CustomEvent<SwitchChangeDetail>).detail;
          const checked = typeof det?.checked === 'boolean' ? det.checked : Boolean(sw.checked);
          const next = new Set(lastSel);
          if (checked) next.add(d.id); else next.delete(d.id);
          opts.onChange([...next].sort());
        }, { signal: sig });
        row.addEventListener('click', (ev) => {
          const t = ev.target as Element | null;
          if (t?.closest?.('imp-switch')) return;
          if (typeof sw.toggle === 'function') { sw.toggle(); sw.focus?.(); }
        }, { signal: sig });
        row.append(txt, sw);
        r = { row, name, desc, sw };
        rows.set(d.id, r);
      }
      setTxt(r.name, d.label);
      setTxt(r.desc, d.description);
      r.sw.setAttribute('aria-label', d.label);
      if (Boolean(r.sw.checked) !== d.enabled) r.sw.checked = d.enabled;
      r.row.dataset['enabled'] = String(d.enabled);
      ordered.push(r.row);
    }
    for (const [id, r] of rows) if (!keep.has(id)) { r.row.remove(); rows.delete(id); }
    for (let i = 0; i < ordered.length; i++) if (list.children[i] !== ordered[i]) list.insertBefore(ordered[i]!, list.children[i] ?? null);
    foot.hidden = items.length > 1;
  };

  pop.addEventListener('imp-open-change', (ev) => {
    if ((ev as CustomEvent<{ open?: boolean }>).detail?.open) { opts.onOpen?.(); render(); }
  }, { signal: sig });
  registrySubs.add(render);
  sig.addEventListener('abort', () => { registrySubs.delete(render); if (pop.open) pop.hide?.(); }, { once: true });
  render();

  return {
    bar,
    pop,
    sync(summary, selected, plugins) { lastSum = summary; lastSel = selected; lastPlugins = plugins; render(); },
    close() { if (pop.open) pop.hide?.(); },
  };
}

const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

export const BRIEF_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze(([
  ['waiting', 'Items that need you', 'message-circle'],
  ['active', 'Active work in progress', 'arrow-right'],
  ['attention', 'Blocked work and intake triage', 'alert-circle'],
  ['approval', 'Pending approvals', 'shield-alert'],
  ['decision', 'Questions and decisions', 'message-circle'],
  ['review', 'Reviews awaiting verdict', 'eye'],
  ['blocked', 'Halted work and failing gates', 'alert-circle'],
  ['triage', 'Manual intake triage', 'inbox'],
] as const).map(([tag, description, icon]) => ({ tag, description, icon })));

export function parseBriefResponse(r: unknown): BriefSnapshot | null {
  if (
    !isRec(r) || r['ok'] !== true || r['schema_version'] !== 1
    || !isFin(r['decide_count']) || !isFin(r['now_ms']) || !isFin(r['head_seq'])
    || !isRec(r['plugins']) || !Array.isArray(r['decide'])
  ) return null;
  return r as unknown as BriefSnapshot;
}

export function pickNextDecideId(ids: readonly string[], id: string): string {
  const i = ids.indexOf(id);
  return i < 0 || ids.length < 2 ? '' : (ids[i + 1] ?? ids[i - 1] ?? '');
}

export const isBriefDelta = (ev: WaitingStoreDeltaEvent): boolean => ev.kind === 'resync' || !!ev.ops?.some((op) => {
  if (op.kind === 'put_node') {
    const id = op.node.id;
    if (id.startsWith('blob:') || id.startsWith('lock-')) return false;
    if (id.startsWith('agent:')) return op.node.tags.some((t) => t.startsWith('waiting:') || t.startsWith('attention:'));
    return !id.startsWith('state:') || /flywheel|merge_train|promote_train|task_dispatch/.test(id);
  }
  if (op.kind === 'set_tags' || op.kind === 'delete_node') return !op.id.startsWith('blob:') && !op.id.startsWith('lock-');
  return op.kind === 'emit_event' && /^(?:wait|flywheel|task|review|plugin|decision)\./.test(op.eventKind);
});

export function resolveBriefMountRefresh(
  hydrated: boolean,
  snap: BriefSnapshot | null,
  cache: SwarmOfflineCacheLike | null,
  storeId: string,
  nowMs: number,
  offline = false,
  sources?: readonly string[] | null,
): 'skip' | 'refresh' | 'invalidate' {
  if (!hydrated || !snap) return 'refresh';
  if (offline) return 'skip';
  if (isFin(snap.next_expiry_ms) && snap.next_expiry_ms <= nowMs) return 'invalidate';
  const cExt = cache as (SwarmOfflineCacheLike & { readonly isUrlFresh?: (u: string) => boolean }) | null;
  if (cacheMatchesStore(cache, storeId) && typeof cExt?.isUrlFresh === 'function') {
    const s = storeId.trim();
    const base = !s || s === 'default' ? '/api/brief' : `/api/brief?store_id=${encodeURIComponent(s)}`;
    try { if (cExt.isUrlFresh(withBriefSources(base, sources))) return 'skip'; } catch {}
  }
  return 'refresh';
}

export const activeSearchItems = (
  items: readonly BriefActiveItem[] | undefined,
  onOpen: (a: BriefActiveItem) => void,
  map: ReadonlyMap<string, BriefActiveRow>,
): PageSearchItem[] => (items ?? []).map((a) => ({
  id: a.id, label: a.title, description: a.note ?? '',
  category: BRIEF_ACTIVE_LABEL, badge: a.status_label, icon: 'arrow-right', tags: activeItemTags(a),
  onSelect: () => onOpen(a), resolveTarget: () => map.get(a.id)?.btn ?? null,
}));

export const formatBriefSummary = (waiting: number, active: number, snoozed: number): string =>
  [waiting ? `${waiting} ${waiting === 1 ? 'needs' : 'need'} you` : '', active ? `${active} active` : '', snoozed ? `${snoozed} snoozed` : ''].filter(Boolean).join(' \u00b7 ') || 'All clear';

export const formatBriefZeroDesc = (selSize: number, snoozed: number): string =>
  selSize === 0
    ? 'All sources are off. Open Sources to choose what appears in Brief.'
    : snoozed
      ? `${snoozed} snoozed item${snoozed === 1 ? '' : 's'} will return when due.`
      : 'All decisions and active work are clear.';

export interface BriefActiveRow {
  readonly btn: HTMLButtonElement;
  readonly badge: ImpBadge;
  readonly title: HTMLSpanElement;
  readonly meta: HTMLSpanElement;
  readonly age: HTMLSpanElement;
  item: BriefActiveItem;
}

/** Reconciles compact 1-line high-level `Active` task status rows in Brief. */
export function syncBriefActiveList(
  doc: Document,
  parent: HTMLElement,
  map: Map<string, BriefActiveRow>,
  items: readonly BriefActiveItem[],
  nowMs: number,
  relTime: (ms: number, nowMs: number) => string,
  onOpen: (item: BriefActiveItem) => void,
  sig: AbortSignal,
): void {
  const keep = new Set<string>();
  const ordered: HTMLElement[] = [];
  for (const it of items) {
    keep.add(it.id);
    let r = map.get(it.id);
    if (!r) {
      const btn = el<HTMLButtonElement>(doc, 'button', 'sb-act-row', 'active-row');
      btn.type = 'button';
      const badge = el<ImpBadge>(doc, 'imp-badge'); badge.size = 'sm';
      const title = el<HTMLSpanElement>(doc, 'span', 'sb-act-title sb-ell');
      const meta = el<HTMLSpanElement>(doc, 'span', 'sb-act-meta sb-ell');
      const age = el<HTMLSpanElement>(doc, 'span', 'sb-act-age');
      const chev = el<ImpIcon>(doc, 'imp-icon', 'sb-act-chev');
      chev.name = 'chevron-right'; chev.size = 'sm'; chev.setAttribute('aria-hidden', 'true');
      btn.append(badge, title, meta, age, chev);
      const entry: BriefActiveRow = { btn, badge, title, meta, age, item: it };
      btn.addEventListener('click', () => { if (btn.isConnected) onOpen(entry.item); }, { signal: sig });
      map.set(it.id, entry);
      r = entry;
    }
    r.item = it;
    r.btn.dataset['taskId'] = it.id;
    r.btn.dataset['status'] = it.status;
    if (r.badge.tone !== it.tone) r.badge.tone = it.tone;
    setTxt(r.badge, it.status_label);
    setTxt(r.title, it.title); r.title.title = it.title;
    const m = [it.note, it.channel ? `#${it.channel}` : ''].filter(Boolean).join(' \u00b7 ');
    setTxt(r.meta, m); r.meta.title = m; r.meta.hidden = !m;
    const ageStr = relTime(it.updated_at_ms, nowMs);
    setTxt(r.age, ageStr);
    r.btn.setAttribute('aria-label', [it.status_label, it.title, m, ageStr].filter(Boolean).join(', '));
    ordered.push(r.btn);
  }
  for (const [id, r] of map) if (!keep.has(id)) { r.btn.remove(); map.delete(id); }
  for (let i = 0; i < ordered.length; i++) if (parent.children[i] !== ordered[i]) parent.insertBefore(ordered[i]!, parent.children[i] ?? null);
}
