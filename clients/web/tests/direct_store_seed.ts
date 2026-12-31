// Shared Direct-Store (`/stores/<storeId>/api/v1/*`) test-seeding helpers for
// real-server `StaticUiHost` + colocated `store_http` headless Chrome CDP suites.
//
// Keeps canonical node/edge/table shapes aligned with:
//   - `packages/workbench/ui/direct_store.ts` (`commitReplyDirect`, `policy:store.settings`, `ui.prefs`)
//   - `packages/swarm/ui/swarm_direct.ts` (messages, `user_channel`, `replies_to`)
//   - `packages/tasks/ui/index.ts` (tasks, `subtask_of`, `depends_on`, `derived_from`)
//   - `packages/models/src/{models,quota_io}.rs` (`models`, `quota_profiles`, `quota_snapshots`)

import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

/** Supported Store v1 relational column value types. */
export type ColType = 'Text' | 'Int' | 'Real' | 'Bool' | 'Blob' | 'Json';

/** Column descriptor passed to `/api/v1/tables/ensure`. */
export interface ColSpec {
  readonly name: string;
  readonly ty: ColType;
  readonly nullable: boolean;
}

/** Secondary index descriptor passed to `/api/v1/tables/ensure`. */
export interface IndexSpec {
  readonly name: string;
  readonly columns: readonly string[];
}

/** Table schema descriptor passed to `/api/v1/tables/ensure`. */
export interface TableSpec {
  readonly name: string;
  readonly primary_key: string;
  readonly columns: readonly ColSpec[];
  readonly indexes?: readonly IndexSpec[];
  readonly versioned?: boolean;
}

/** Optional routing, idempotency, and precondition overrides for Store v1 calls. */
export interface StoreReqOpts {
  readonly storeId?: string;
  readonly clientOpId?: string;
  readonly preconditions?: readonly unknown[];
  readonly headers?: Readonly<Record<string, string>>;
}

/** Input fields for seeding a canonical chat message or thread reply node. */
export interface SeedReplyInput {
  readonly id?: string;
  readonly body: string;
  readonly channel?: string;
  readonly thread_id?: string;
  readonly node_id?: string;
  readonly author?: string;
  readonly tags?: readonly string[];
  readonly mentions?: readonly string[];
  readonly attachments?: readonly unknown[];
  readonly created_at?: number;
}

/** Input fields for seeding a canonical task node and its graph edges. */
export interface SeedTaskInput {
  readonly id?: string;
  readonly title: string;
  readonly status?: string;
  readonly priority?: number;
  readonly summary?: string;
  readonly description?: string;
  readonly channel?: string;
  readonly owner?: string;
  readonly parent_id?: string;
  readonly depends_on?: readonly string[];
  readonly origin_message_id?: string;
  readonly origins?: readonly string[];
  readonly tags?: readonly string[];
  readonly acceptance?: readonly unknown[];
  readonly steps?: readonly unknown[];
  readonly blocked_kind?: string;
  readonly blocked_reason?: string;
  readonly created_by?: string;
  readonly extraBody?: Readonly<Record<string, unknown>>;
}

/** Input fields for seeding a canonical `user_channel` node. */
export interface SeedChannelInput {
  readonly name: string;
  readonly description?: string;
  readonly created_by?: string;
  readonly idempotent?: boolean;
}

function col(name: string, ty: ColType, nullable = false): ColSpec {
  return { name, ty, nullable };
}

/** Matches `packages/models/src/models.rs` (`table: "models"`). */
export const MODELS_TABLE_SPEC: TableSpec = {
  name: 'models',
  primary_key: 'id',
  versioned: true,
  columns: [
    col('id', 'Text'),
    col('provider', 'Text'),
    col('tier', 'Text'),
    col('display_name', 'Text'),
    col('status', 'Text'),
    col('available', 'Bool'),
    col('cooldown_until', 'Int', true),
    col('last_error', 'Text', true),
    col('quota_pct', 'Real', true),
    col('bucket_id', 'Text', true),
    col('bucket_display_name', 'Text', true),
    col('surface', 'Text', true),
    col('sharing_scope', 'Text', true),
    col('reset_time', 'Text', true),
    col('capacity', 'Int', true),
    col('capacity_unit', 'Text', true),
    col('window', 'Text', true),
    col('no_limit', 'Bool'),
    col('remaining_units_est', 'Int', true),
    col('max_tokens', 'Int', true),
    col('max_output_tokens', 'Int', true),
    col('metering', 'Text', true),
    col('probe_detail', 'Text', true),
    col('ttl_ms', 'Int', true),
    col('meta', 'Json'),
  ],
  indexes: [
    { name: 'idx_models_provider', columns: ['provider', 'available'] },
    { name: 'idx_models_available_tier', columns: ['available', 'tier'] },
    { name: 'idx_models_bucket', columns: ['bucket_id'] },
  ],
};

/** Matches `packages/models/src/quota_io.rs` (`table: "quota_profiles"`). */
export const QUOTA_PROFILES_TABLE_SPEC: TableSpec = {
  name: 'quota_profiles',
  primary_key: 'bucket_key',
  versioned: true,
  columns: [
    col('bucket_key', 'Text'),
    col('provider', 'Text', true),
    col('surface', 'Text', true),
    col('bucket_id', 'Text', true),
    col('rollup_group', 'Text', true),
    col('display_name', 'Text'),
    col('pool_kind', 'Text'),
    col('sharing_scope', 'Text'),
    col('stale_after_ms', 'Int'),
    col('updated_ms', 'Int'),
    col('errors_429_tracked', 'Bool'),
    col('circuit_open_until_ms', 'Int', true),
    col('constraints', 'Json'),
    col('health_signals', 'Json', true),
    col('meta', 'Json', true),
  ],
  indexes: [
    { name: 'idx_quota_profiles_pool', columns: ['pool_kind', 'bucket_key'] },
    { name: 'idx_quota_profiles_provider', columns: ['provider', 'surface', 'bucket_key'] },
  ],
};

/** Matches `packages/models/src/quota_io.rs` (`table: "quota_snapshots"`). */
export const QUOTA_SNAPSHOTS_TABLE_SPEC: TableSpec = {
  name: 'quota_snapshots',
  primary_key: 'id',
  versioned: false,
  columns: [
    col('id', 'Text'),
    col('bucket_key', 'Text'),
    col('constraint_id', 'Text'),
    col('ts_ms', 'Int'),
    col('remaining_fraction', 'Real', true),
    col('remaining_units', 'Real', true),
    col('limit_units', 'Real', true),
    col('reset_at_ms', 'Int', true),
    col('local_mine', 'Real', true),
    col('account_mine', 'Real', true),
    col('pool_total', 'Real', true),
    col('errors_429', 'Int'),
    col('latency_p50_ms', 'Int', true),
    col('payload', 'Json'),
  ],
  indexes: [
    { name: 'idx_quota_snapshots_bucket_ts', columns: ['bucket_key', 'ts_ms', 'id'] },
    { name: 'idx_quota_snapshots_bucket_constraint_ts', columns: ['bucket_key', 'constraint_id', 'ts_ms', 'id'] },
    { name: 'idx_quota_snapshots_ts', columns: ['ts_ms', 'id'] },
  ],
};

let seqCounter = 0;
function nextToken(prefix: string): string {
  return `${prefix}-${++seqCounter}-${randomUUID().slice(0, 8)}`;
}

function stripNodePrefix(raw: string | undefined): string {
  const s = (raw ?? '').trim();
  return s.startsWith('node:') ? s.slice(5) : s;
}

function toNodeHandle(raw: string): string {
  return raw.startsWith('node:') ? raw : `node:${raw}`;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

/** Builds a `/stores/<storeId>/api/v1/<endpoint>` URL for the given base URL. */
export function storeV1Url(baseUrl: string, endpoint: string, storeId = 'default'): string {
  const clean = endpoint.replace(/^\/+/, '');
  return `${baseUrl}/stores/${encodeURIComponent(storeId)}/api/v1/${clean}`;
}

async function postStoreJson(
  baseUrl: string,
  endpoint: string,
  payload: unknown,
  opts?: StoreReqOpts,
): Promise<Record<string, unknown>> {
  const url = storeV1Url(baseUrl, endpoint, opts?.storeId);
  const res = await fetch(url, {
    method: 'POST',
    headers: {
      Origin: new URL(baseUrl).origin,
      'Content-Type': 'application/json',
      Accept: 'application/json',
      ...opts?.headers,
    },
    body: JSON.stringify(payload),
  });
  const text = await res.text();
  assert.ok(res.ok, `POST ${new URL(url).pathname} failed (${res.status}): ${text}`);
  return (text ? JSON.parse(text) : {}) as Record<string, unknown>;
}

/** Commits `ops` to `POST /stores/<storeId>/api/v1/commit`. */
export async function dsCommit(
  baseUrl: string,
  ops: readonly unknown[],
  opts?: StoreReqOpts,
): Promise<Record<string, unknown>> {
  return postStoreJson(
    baseUrl,
    'commit',
    {
      client_op_id: opts?.clientOpId ?? nextToken('cdp-op'),
      preconditions: opts?.preconditions ?? [],
      ops,
    },
    opts,
  );
}

/** Executes a `StoreRead` via `POST /stores/<storeId>/api/v1/read` and returns `result`. */
export async function dsRead<T = Record<string, unknown>>(
  baseUrl: string,
  read: unknown,
  opts?: StoreReqOpts,
): Promise<T> {
  const body = await postStoreJson(baseUrl, 'read', { op: 'read', read }, opts);
  return (body['result'] ?? body) as T;
}

/** Reads a single node by ID (or `null` when absent). */
export async function dsReadNode(
  baseUrl: string,
  id: string,
  opts?: StoreReqOpts,
): Promise<Record<string, unknown> | null> {
  const res = await dsRead<{ Node?: Record<string, unknown> | null }>(baseUrl, { Node: { id } }, opts);
  return res.Node ?? null;
}

/** Idempotently ensures ORM table schemas via `POST /stores/<storeId>/api/v1/tables/ensure`. */
export async function dsEnsureTables(
  baseUrl: string,
  tables: readonly TableSpec[],
  opts?: StoreReqOpts,
): Promise<void> {
  await postStoreJson(baseUrl, 'tables/ensure', { tables }, opts);
}

/** Seeds a canonical message/reply node (plus `replies_to` edge when replying to a thread/node). */
export async function dsSeedReply(
  baseUrl: string,
  input: SeedReplyInput,
  opts?: StoreReqOpts,
): Promise<{ id: string; messageId: string; seq: number; message: Record<string, unknown> }> {
  const id = input.id?.trim() || nextToken('msg-seed');
  const channel = (input.channel ?? 'main').trim() || 'main';
  const threadId = stripNodePrefix(input.thread_id);
  const replyTo = stripNodePrefix(input.node_id) || threadId;
  const now = input.created_at ?? Date.now();
  const extraTags = (input.tags ?? []).filter((t) => t && t !== 'message' && t !== `channel:${channel}`);
  const tags = ['message', `channel:${channel}`, ...extraTags];
  const nodeBody: Record<string, unknown> = {
    text: input.body,
    body: input.body,
    author: input.author ?? 'human:owner',
    channel,
    created_at: now,
    ...(threadId ? { thread_id: threadId } : {}),
    ...(replyTo ? { reply_to: replyTo } : {}),
    ...(input.mentions ? { mentions: [...input.mentions], to: [...input.mentions] } : {}),
    ...(input.attachments ? { attachments: [...input.attachments] } : {}),
  };
  const ops: unknown[] = [{ PutNode: { id, tags, body: nodeBody } }];
  if (replyTo) {
    ops.push({ PutEdge: { src: id, dst: toNodeHandle(replyTo), kind: 'replies_to' } });
  }
  const res = await dsCommit(baseUrl, ops, {
    ...opts,
    preconditions: opts?.preconditions ?? [{ NodeVersion: { id, expected: 0 } }],
  });
  const seq = typeof res['head_seq'] === 'number' ? res['head_seq'] : 0;
  return { id, messageId: id, seq, message: { id, tags, body: nodeBody, version: 1, updated_at: now } };
}

/** Seeds a canonical task node (plus `subtask_of`, `depends_on`, and `derived_from` edges). */
export async function dsSeedTask(
  baseUrl: string,
  input: SeedTaskInput,
  opts?: StoreReqOpts,
): Promise<{ id: string; seq: number; task: Record<string, unknown> }> {
  const id = input.id?.trim() || nextToken('task-seed');
  const status = (input.status ?? 'todo').trim() || 'todo';
  const priority = typeof input.priority === 'number' && Number.isFinite(input.priority)
    ? Math.min(4, Math.max(0, Math.trunc(input.priority)))
    : 2;
  const now = Date.now();
  const extraTags = (input.tags ?? []).filter(
    (t) => t && t !== 'task' && !t.startsWith('status:') && !t.startsWith('priority:'),
  );
  const tags = ['task', `status:${status}`, `priority:${priority}`, ...extraTags];
  const originMsgId = stripNodePrefix(input.origin_message_id);
  const body: Record<string, unknown> = {
    id,
    title: input.title,
    status,
    priority,
    created_ms: now,
    stage_entered_ms: now,
    updated_at_ms: now,
    ...(input.summary !== undefined ? { summary: input.summary } : {}),
    ...(input.description !== undefined ? { description: input.description } : {}),
    ...(input.channel !== undefined ? { channel: input.channel } : {}),
    ...(input.owner !== undefined ? { owner: input.owner } : {}),
    ...(input.created_by !== undefined ? { created_by: input.created_by } : {}),
    ...(input.blocked_kind !== undefined ? { blocked_kind: input.blocked_kind } : {}),
    ...(input.blocked_reason !== undefined ? { blocked_reason: input.blocked_reason } : {}),
    ...(originMsgId ? { origin_message_id: originMsgId } : {}),
    ...(input.acceptance ? { acceptance: [...input.acceptance] } : {}),
    ...(input.steps ? { steps: [...input.steps] } : {}),
    ...input.extraBody,
  };
  const ops: unknown[] = [{ PutNode: { id, tags, body } }];
  const parentId = stripNodePrefix(input.parent_id);
  if (parentId) ops.push({ PutEdge: { src: id, dst: toNodeHandle(parentId), kind: 'subtask_of' } });
  for (const dep of input.depends_on ?? []) {
    const depId = stripNodePrefix(dep);
    if (depId) ops.push({ PutEdge: { src: id, dst: toNodeHandle(depId), kind: 'depends_on' } });
  }
  const derived = new Set<string>((input.origins ?? []).map(stripNodePrefix).filter(Boolean));
  if (originMsgId) derived.add(originMsgId);
  for (const oid of derived) {
    ops.push({ PutEdge: { src: id, dst: toNodeHandle(oid), kind: 'derived_from' } });
  }
  const res = await dsCommit(baseUrl, ops, {
    ...opts,
    preconditions: opts?.preconditions ?? [{ NodeVersion: { id, expected: 0 } }],
  });
  const seq = typeof res['head_seq'] === 'number' ? res['head_seq'] : 0;
  return { id, seq, task: { ...body, tags, version: 1, updated_at: now } };
}

/** Seeds a canonical `user_channel` node (`channel:<name>`). */
export async function dsSeedChannel(
  baseUrl: string,
  input: SeedChannelInput,
  opts?: StoreReqOpts,
): Promise<{ id: string; seq: number; channel: Record<string, unknown> }> {
  const name = input.name.trim().toLowerCase().replace(/^#/, '');
  const nodeId = `channel:${name}`;
  if (input.idempotent) {
    const existing = await dsReadNode(baseUrl, nodeId, opts);
    if (existing) {
      return { id: name, seq: 0, channel: isRecord(existing['body']) ? existing['body'] : { name } };
    }
  }
  const now = Date.now();
  const body: Record<string, unknown> = {
    name,
    label: name,
    description: (input.description ?? '').trim(),
    source: 'user',
    created_by: input.created_by ?? 'human:owner',
    created_at: now,
    updated_at: now,
  };
  const res = await dsCommit(
    baseUrl,
    [{ PutNode: { id: nodeId, tags: ['channel', 'user_channel', nodeId], body } }],
    { ...opts, preconditions: opts?.preconditions ?? [{ NodeVersion: { id: nodeId, expected: 0 } }] },
  );
  const seq = typeof res['head_seq'] === 'number' ? res['head_seq'] : 0;
  return { id: name, seq, channel: body };
}

function setGroupedSetting(root: Record<string, unknown>, path: string, value: unknown): void {
  // Matches `SettingsValuesResponse.values` (`{ [prefix]: { [leaf]: value } }`)
  // consumed by `packages/workbench/ui/shell.ts` `buildSparseValuesSnapshot`.
  const dot = path.lastIndexOf('.');
  const pref = dot >= 0 ? path.slice(0, dot) : '';
  const leaf = dot >= 0 ? path.slice(dot + 1) : path;
  if (!leaf) return;
  const existing = root[pref];
  if (!isRecord(existing)) {
    if (value === undefined) return;
    root[pref] = { [leaf]: value };
    return;
  }
  const copy = { ...existing };
  if (value === undefined) delete copy[leaf];
  else copy[leaf] = value;
  if (Object.keys(copy).length === 0) delete root[pref];
  else root[pref] = copy;
}

/**
 * Applies dotted-path updates to `policy:store.settings` (`undefined` unsets)
 * and emits `config.updated` so live Workbench tabs refresh `settingsSnapshot`.
 */
export async function dsPatchSettings(
  baseUrl: string,
  changes: Readonly<Record<string, unknown>>,
  opts?: StoreReqOpts & { readonly emitEvent?: boolean },
): Promise<{ version: number; body: Record<string, unknown> }> {
  const nodeId = 'policy:store.settings';
  const cur = await dsReadNode(baseUrl, nodeId, opts);
  const expected = typeof cur?.['version'] === 'number' ? cur['version'] : 0;
  const body: Record<string, unknown> = isRecord(cur?.['body']) ? { ...cur['body'] } : {};
  const changedPaths = Object.keys(changes);
  for (const [path, value] of Object.entries(changes)) {
    setGroupedSetting(body, path, value);
  }
  const ops: unknown[] = [{ PutNode: { id: nodeId, tags: ['kind:policy'], body } }];
  if (opts?.emitEvent !== false) {
    ops.push({
      EmitEvent: {
        kind: 'config.updated',
        target: nodeId,
        payload: { changed_paths: changedPaths },
      },
    });
  }
  await dsCommit(baseUrl, ops, {
    ...opts,
    preconditions: opts?.preconditions ?? [{ NodeVersion: { id: nodeId, expected } }],
  });
  return { version: expected + 1, body };
}

/** Writes `state:<principal>:ui.prefs` (e.g. `{ nav_rail: { order: [...] } }`). */
export async function dsPutUserPrefs(
  baseUrl: string,
  body: Record<string, unknown>,
  opts?: StoreReqOpts & { readonly principal?: string },
): Promise<void> {
  const principal = opts?.principal ?? 'human:owner';
  const nodeId = `state:${principal}:ui.prefs`;
  const cur = await dsReadNode(baseUrl, nodeId, opts);
  const expected = typeof cur?.['version'] === 'number' ? cur['version'] : 0;
  await dsCommit(
    baseUrl,
    [{ PutNode: { id: nodeId, tags: ['state', 'visibility:self'], owner: principal, body } }],
    { ...opts, preconditions: opts?.preconditions ?? [{ NodeVersion: { id: nodeId, expected } }] },
  );
}

/** Returns the set of enabled plugin names advertised by `GET /api/mvp/plugins`. */
export async function dsEnabledPlugins(baseUrl: string): Promise<Set<string>> {
  const res = await fetch(`${baseUrl}/api/mvp/plugins`, { headers: { Accept: 'application/json' } });
  const text = await res.text();
  assert.ok(res.ok, `GET /api/mvp/plugins failed (${res.status}): ${text}`);
  const data = JSON.parse(text) as { enabled?: Array<{ name?: string }> };
  return new Set(
    (data.enabled ?? [])
      .map((e) => (typeof e.name === 'string' ? e.name : ''))
      .filter(Boolean),
  );
}

/** Normalized attachment metadata parsed from a Direct-Store feedback commit. */
export interface ParsedFeedbackAttachment {
  readonly name: string;
  readonly filename: string;
  readonly mime_type: string;
  readonly sha256: string;
  readonly url: string;
  readonly size_bytes: number;
}

/** Normalized feedback submission parsed from a Direct-Store feedback commit. */
export interface ParsedFeedbackCommit {
  readonly id: string;
  readonly title: string;
  readonly body: string;
  readonly channel: string;
  readonly attachments: readonly ParsedFeedbackAttachment[];
}

/**
 * Extracts a `submitFeedbackDirect` `PutNode` (tagged `'feedback'`) from a
 * `POST /stores/<id>/api/v1/commit` JSON request body, or returns `null` for
 * unrelated commits (so CDP `Fetch.requestPaused` handlers can continue them).
 */
export function dsParseFeedbackCommit(postData: string | undefined): ParsedFeedbackCommit | null {
  if (!postData) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(postData);
  } catch {
    return null;
  }
  if (!isRecord(parsed) || !Array.isArray(parsed['ops'])) return null;
  for (const op of parsed['ops']) {
    if (!isRecord(op) || !isRecord(op['PutNode'])) continue;
    const node = op['PutNode'];
    const tags = Array.isArray(node['tags']) ? node['tags'] : [];
    if (!tags.includes('feedback') || !isRecord(node['body'])) continue;
    const b = node['body'];
    const rawAtts = Array.isArray(b['attachments']) ? b['attachments'] : [];
    const attachments: ParsedFeedbackAttachment[] = [];
    for (const a of rawAtts) {
      if (!isRecord(a)) continue;
      const filename = typeof a['filename'] === 'string' ? a['filename'] : '';
      attachments.push({
        name: filename,
        filename,
        mime_type: typeof a['mime_type'] === 'string' ? a['mime_type'] : '',
        sha256: typeof a['sha256'] === 'string' ? a['sha256'] : '',
        url: typeof a['url'] === 'string' ? a['url'] : '',
        size_bytes: typeof a['size_bytes'] === 'number' ? a['size_bytes'] : 0,
      });
    }
    return {
      id: typeof node['id'] === 'string' ? node['id'] : '',
      title: typeof b['title'] === 'string' ? b['title'] : '',
      body: typeof b['body'] === 'string' ? b['body'] : '',
      channel: typeof b['channel'] === 'string' ? b['channel'] : '',
      attachments,
    };
  }
  return null;
}

function mkSampleSettingField(
  path: string,
  control: string,
  over: Record<string, unknown>,
): Record<string, unknown> {
  const key = path.split('.').at(-1) ?? path;
  const def = over['defaultValue'];
  const eff = over['effectiveValue'] !== undefined ? over['effectiveValue'] : def;
  const modified = over['modified'] === true;
  return {
    path,
    key,
    title: over['title'] ?? key,
    description: over['description'] ?? `Controls ${path} for this workbench.`,
    owner: over['owner'] ?? { kind: 'core', id: 'ui' },
    control,
    schema: over['schema'] ?? { type: control === 'boolean' ? 'boolean' : control === 'integer' ? 'integer' : 'string' },
    defaultValue: def,
    effectiveValue: eff,
    ...(modified ? { userValue: eff } : {}),
    source: over['source'] ?? (modified ? 'user' : 'default'),
    locked: over['locked'] === true,
    modified,
    reload: over['reload'] ?? 'hot',
    pendingRestart: false,
    door: 'two-way',
    ...(typeof over['lockReason'] === 'string' ? { lockReason: over['lockReason'] } : {}),
  };
}

/**
 * Representative `SettingsSnapshot.sections` catalog for CDP suites exercising
 * `workbench.settings` schema rows on `StaticUiHost` (where Direct-Store
 * `fetchSettingsSnapshotDirect` returns `sections: []` without a running agent
 * publishing a `config.toml` schema).
 */
export function dsSampleSettingsSections(
  overrides: Readonly<Record<string, unknown>> = {},
): Array<Record<string, unknown>> {
  const field = (path: string, control: string, over: Record<string, unknown>): Record<string, unknown> => {
    if (Object.hasOwn(overrides, path) && overrides[path] !== undefined) {
      return mkSampleSettingField(path, control, {
        ...over,
        effectiveValue: overrides[path],
        source: 'user',
        modified: true,
      });
    }
    return mkSampleSettingField(path, control, over);
  };
  return [
    {
      id: 'ui',
      category: 'appearance',
      title: 'Appearance',
      description: 'Theme, color scheme, logo, and workbench display settings.',
      order: 0,
      fields: [
        field('ui.theme', 'enum', {
          title: 'Theme',
          schema: { type: 'string', enum: ['default', 'warm-paper', 'terminal', 'terminal-one-dark'] },
          defaultValue: 'terminal-one-dark',
        }),
        field('ui.color_scheme', 'enum', {
          title: 'Color scheme',
          schema: { type: 'string', enum: ['system', 'dark', 'light'] },
          defaultValue: 'dark',
        }),
        field('ui.contrast', 'enum', {
          title: 'Contrast',
          schema: { type: 'string', enum: ['system', 'normal', 'more'] },
          defaultValue: 'system',
        }),
        field('ui.density', 'enum', {
          title: 'Density',
          schema: { type: 'string', enum: ['compact', 'default', 'comfortable'] },
          defaultValue: 'default',
        }),
        field('ui.logo_fg', 'string', { title: 'Logo foreground', defaultValue: '#fafaf9' }),
        field('ui.logo_bg', 'string', { title: 'Logo background', defaultValue: '#18181b' }),
        field('ui.logo_accent', 'string', { title: 'Logo accent', defaultValue: '#fafaf9' }),
        field('ui.developer_mode', 'boolean', { title: 'Developer mode', defaultValue: false }),
        field('ui.bind', 'string', { title: 'Bind address', defaultValue: '127.0.0.1', reload: 'restart' }),
        field('ui.port', 'integer', { title: 'Port', defaultValue: 7700, reload: 'restart' }),
        field('ui.feedback.channel', 'string', { title: 'Feedback channel', defaultValue: '' }),
        field('ui.user_name', 'string', { title: 'User name', defaultValue: 'tester' }),
      ],
    },
    {
      id: 'runtime',
      category: 'runtime',
      title: 'Runtime',
      description: 'Execution defaults and concurrency limits.',
      order: 10,
      fields: [
        field('runtime.max_turns', 'integer', {
          title: 'Max turns',
          owner: { kind: 'core', id: 'runtime' },
          defaultValue: 64,
        }),
      ],
    },
  ];
}
