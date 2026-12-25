// OSS-generic agent-model count indexing and model endpoint metadata parsing.
// Zero top-level DOM side effects so pure Node unit tests can import `quota_model.js` without HTMLElement.

import type { ProjectedModelEndpoint } from './quota_schema';
import {
  ACTIVE_AGENT_STATUSES,
  boolOf,
  cleanPercent,
  isRecord,
  nonNegNum,
  parseJsonRecord,
  posTimestamp,
  strOf,
  WINDOW_5M_MS,
} from './quota_schema';

const EXITED_AGENT_STATUSES = new Set(['retired', 'exited', 'dead', 'reaped', 'terminated']);
const OFFLINE_AGENT_STATUSES = new Set(['offline', 'stopped']);

function unwrapAgentRow(raw: Readonly<Record<string, unknown>>): Readonly<Record<string, unknown>> {
  const fields = raw['fields'];
  return isRecord(fields) ? fields : raw;
}

function stripModelPrefix(raw: string): string {
  return raw.replace(/^model:/, '');
}

/**
 * Indexes live assigned and active agent counts by canonical model ID (excluding human actors,
 * retired/exited agents, and offline/stale ephemeral agents) so both primary and `slot:*` buckets
 * match the server-side observatory join.
 */
export function indexAgentModelCounts(
  agents: readonly Readonly<Record<string, unknown>>[] | undefined,
  models: readonly Readonly<Record<string, unknown>>[] | undefined,
  nowMs: number,
): { readonly active: Map<string, number>; readonly assigned: Map<string, number> } {
  const active = new Map<string, number>();
  const assigned = new Map<string, number>();
  if (!agents?.length) return { active, assigned };

  const exactId = new Map<string, string>();
  const aliasToId = new Map<string, string>();
  const provBareToId = new Map<string, string>();
  for (const raw of models ?? []) {
    const r = unwrapAgentRow(raw);
    const id = stripModelPrefix(strOf(r['id']));
    if (!id) continue;
    exactId.set(id, id);
    const slug = strOf(r['slug']);
    if (slug && !exactId.has(slug)) exactId.set(slug, id);
    const prov = strOf(r['provider']).toLowerCase();
    if (prov) {
      const bare = id.includes(':') ? id.slice(id.indexOf(':') + 1) : id;
      provBareToId.set(`${prov}:${bare}`, id);
      provBareToId.set(`${prov}:${id}`, id);
    }
    const meta = parseJsonRecord(r['meta']);
    for (const src of [r['aliases'], meta['aliases']]) {
      if (!Array.isArray(src)) continue;
      for (const a of src) {
        const key = strOf(a);
        if (key && !aliasToId.has(key)) aliasToId.set(key, id);
      }
    }
  }

  const resolveModelId = (needleRaw: string): string | null => {
    const needle = stripModelPrefix(needleRaw.trim());
    if (!needle) return null;
    const hit = exactId.get(needle) ?? aliasToId.get(needle);
    if (hit) return hit;
    const colon = needle.indexOf(':');
    const prov = colon > 0 ? needle.slice(0, colon).toLowerCase() : '';
    const afterColon = colon > 0 ? needle.slice(colon + 1) : needle;
    if (prov) {
      const ph = provBareToId.get(`${prov}:${afterColon}`) ?? exactId.get(afterColon) ?? aliasToId.get(afterColon);
      if (ph) return ph;
    }
    const slash = afterColon.lastIndexOf('/');
    if (slash > 0 && slash + 1 < afterColon.length) {
      const bare = afterColon.slice(slash + 1);
      const sh = (prov ? provBareToId.get(`${prov}:${bare}`) : undefined) ?? exactId.get(bare) ?? aliasToId.get(bare);
      if (sh) return sh;
    }
    return null;
  };

  const candidatesOf = (r: Readonly<Record<string, unknown>>, tags: readonly string[]): string[] => {
    const spec = isRecord(r['spec']) ? r['spec'] : null;
    const meta = parseJsonRecord(r['meta']);
    const out: string[] = [];
    const push = (v: unknown) => {
      const s = strOf(v);
      if (s && !out.includes(s)) out.push(s);
    };
    push(meta['resolved_model']);
    push(r['resolved_model']);
    push(meta['runtime_model']);
    push(r['runtime_model']);
    push(meta['active_model']);
    push(r['active_model']);
    push(r['model']);
    push(meta['model']);
    if (spec) push(spec['model']);
    for (const t of tags) {
      if (t.startsWith('model:')) push(t.slice(6));
    }
    push(meta['last_model']);
    const prov = strOf(r['provider']) || strOf(meta['provider']) || (spec ? strOf(spec['provider']) : '');
    if (!prov) return out;
    const withProv: string[] = [];
    for (const c of out) {
      if (!c.includes(':')) {
        const p = `${prov}:${c}`;
        if (!withProv.includes(p)) withProv.push(p);
      }
      if (!withProv.includes(c)) withProv.push(c);
    }
    return withProv;
  };

  const rowsById = new Map<string, { r: Readonly<Record<string, unknown>>; tags: string[] }>();
  const parsed: Array<{ id: string; r: Readonly<Record<string, unknown>>; tags: string[] }> = [];
  for (const raw of agents) {
    const r = unwrapAgentRow(raw);
    const rawId = strOf(r['id']) || strOf(r['name']);
    if (!rawId || rawId.startsWith('human:')) continue;
    const id = rawId.replace(/^agent:/, '');
    const tags = Array.isArray(r['tags']) ? r['tags'].map((t) => strOf(t)).filter(Boolean) : [];
    if (!id || rowsById.has(id) || strOf(r['actor_kind']) === 'human' || tags.includes('human')) continue;
    const entry = { id, r, tags };
    parsed.push(entry);
    rowsById.set(id, entry);
  }

  for (const { r, tags } of parsed) {
    const aMeta = parseJsonRecord(r['meta']);
    const liveStatus = strOf(r['live_status']).toLowerCase();
    const rawStatus = (strOf(r['status']) || strOf(r['state'])).toLowerCase();
    const metaStatus = strOf(aMeta['status']).toLowerCase();
    const lifecycle = strOf(r['lifecycle']).toLowerCase();
    const retired =
      boolOf(r['retired']) === true ||
      boolOf(aMeta['retired']) === true ||
      tags.includes('retired') ||
      lifecycle === 'ephemeral_retired' ||
      EXITED_AGENT_STATUSES.has(liveStatus) ||
      EXITED_AGENT_STATUSES.has(rawStatus) ||
      EXITED_AGENT_STATUSES.has(metaStatus);
    if (retired) continue;

    const ephemeral =
      boolOf(r['ephemeral']) === true ||
      boolOf(aMeta['ephemeral']) === true ||
      tags.includes('ephemeral') ||
      lifecycle === 'ephemeral_active';
    const offline =
      boolOf(r['offline']) === true ||
      boolOf(aMeta['offline']) === true ||
      boolOf(aMeta['manually_stopped']) === true ||
      tags.includes('offline') ||
      OFFLINE_AGENT_STATUSES.has(liveStatus) ||
      OFFLINE_AGENT_STATUSES.has(rawStatus) ||
      OFFLINE_AGENT_STATUSES.has(metaStatus);
    const hbMs = posTimestamp(r['heartbeat_ms']) ?? posTimestamp(aMeta['heartbeat_ms']) ?? posTimestamp(aMeta['last_turn_ms']);
    const stale =
      boolOf(r['stale']) === true ||
      liveStatus === 'stale' ||
      (hbMs !== null && nowMs - hbMs > WINDOW_5M_MS);
    const onlineFlag = boolOf(r['online']);
    const pagedOut = boolOf(aMeta['paged_out']) === true || tags.includes('paged_out');
    if (ephemeral && !pagedOut && (offline || stale || onlineFlag === false)) continue;

    let cands = candidatesOf(r, tags);
    if (cands.length === 0) {
      const parentId =
        (strOf(r['parent_agent_id']) || strOf(aMeta['parent_agent_id']) || strOf(aMeta['parent_actor_id'])).replace(/^agent:/, '') ||
        (tags.find((t) => t.startsWith('fork_of:'))?.slice(8) ?? '');
      const parent = parentId ? rowsById.get(parentId) : undefined;
      if (parent) cands = candidatesOf(parent.r, parent.tags);
    }
    if (cands.length === 0) continue;
    let model = '';
    for (const c of cands) {
      const resolved = resolveModelId(c);
      if (resolved) {
        model = resolved;
        break;
      }
    }
    if (!model) model = stripModelPrefix(cands[0]!);
    if (!model) continue;

    assigned.set(model, (assigned.get(model) ?? 0) + 1);
    if (offline || stale || onlineFlag === false) continue;
    const status = liveStatus || rawStatus || metaStatus;
    const activeTurn = boolOf(aMeta['active_turn']);
    const hasWorkingOn = Boolean(strOf(r['working_on']));
    const isActive = status ? ACTIVE_AGENT_STATUSES.has(status) : hasWorkingOn || activeTurn === true;
    if (isActive) {
      active.set(model, (active.get(model) ?? 0) + 1);
    }
  }
  return { active, assigned };
}

function strList(raw: unknown): readonly string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    const s = strOf(item);
    if (s && !seen.has(s)) {
      seen.add(s);
      out.push(s);
    }
  }
  return out;
}

function parseArrowTarget(text: string | null): string | null {
  if (!text) return null;
  const match = /->\s*([^\s,;)]+)/.exec(text);
  const target = match?.[1]?.trim() ?? '';
  return target.length > 0 ? target : null;
}

/** Extracts generic endpoint, routing-rewrite, and aggregate rate metadata from a `models` Store row. */
export function parseModelEndpointMeta(
  row: Readonly<Record<string, unknown>>,
  meta: Readonly<Record<string, unknown>>,
): ProjectedModelEndpoint {
  const surfaces = strList(meta['surfaces']);
  const epSurfaces: string[] = [];
  const epSeen = new Set<string>();
  let endpointCount = 0;
  let epServing = '';
  let backingModel = '';
  let transport = '';
  if (Array.isArray(meta['endpoints'])) {
    for (const rawEp of meta['endpoints']) {
      if (!isRecord(rawEp)) continue;
      endpointCount += 1;
      const surf = strOf(rawEp['surface']);
      if (surf && !epSeen.has(surf)) {
        epSeen.add(surf);
        epSurfaces.push(surf);
      }
      if (!epServing) epServing = strOf(rawEp['serving_path']);
      if (!backingModel) backingModel = strOf(rawEp['backing_model']);
      if (!transport) transport = strOf(rawEp['transport']);
    }
  }
  const rewrites = strList(meta['rewrites']);
  const droppedFrom = strList(meta['dropped_from']);
  const probeDetail = strOf(row['probe_detail']) || null;
  const lastErr = strOf(row['last_error']) || null;
  const fallbackTarget =
    rewrites[0] ?? parseArrowTarget(probeDetail) ?? parseArrowTarget(lastErr);
  const isDropped =
    rewrites.length > 0 ||
    /\bdropped\s+(?:fallback|model|alias|in\s+favor)\b/i.test(
      probeDetail ?? '',
    ) ||
    (fallbackTarget !== null &&
      /\bdropped\b/i.test(`${probeDetail ?? ''} ${lastErr ?? ''}`));
  const servingPath =
    strOf(meta['serving_path_display']) ||
    strOf(meta['serving_path']) ||
    epServing ||
    null;

  return {
    surfaces,
    endpointSurfaces: epSurfaces,
    endpointCount,
    bucketDisplayName: strOf(row['bucket_display_name']) || null,
    metering: strOf(row['metering']) || null,
    probeDetail,
    rewrites,
    droppedFrom,
    fallbackTarget,
    isDropped,
    servingPath,
    backingModel: backingModel || null,
    transport: transport || null,
    aggregateRpm: nonNegNum(meta['aggregate_rpm']),
    aggregateThrottlePct: cleanPercent(meta['aggregate_throttle_pct']),
    sheddable: boolOf(meta['sheddable']) === true,
  };
}
