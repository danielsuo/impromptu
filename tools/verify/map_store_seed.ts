// Demo workspace for `map.ts --explore`, written into a real Store.
//
// Node bodies shared with the visual matrix come from visual_matrix_seed.mjs;
// this file adds the records only the Store-backed UI reads (edges, tables,
// decision packets, view classes, provider setup) plus the replies an agent
// host would send for queued `agent_command` nodes, since none is running.
// Runtime: Node.js >= 22.18 (native erasable TypeScript).

import {DatabaseSync} from 'node:sqlite';

import {
  type ColSpec,
  dsCommit,
  dsEnsureTables,
  dsPatchSettings,
  dsSeedReply,
  dsSeedTask,
  MODELS_TABLE_SPEC,
  QUOTA_PROFILES_TABLE_SPEC,
  QUOTA_SNAPSHOTS_TABLE_SPEC,
  type TableSpec,
} from '../../clients/web/tests/direct_store_seed.ts';

type Json = Record<string, unknown>;
interface SeedNode {
  readonly id: string;
  readonly tags: readonly string[];
  readonly owner?: string;
  readonly body: Json;
}

/** The subset of createSeededApi used as a source of shared fixture records. */
export interface SeedSource {
  handle(
    path: string,
    method: string,
    body: unknown,
    params: URLSearchParams,
  ): {payload: unknown} | null;
}

const isObj = (v: unknown): v is Json => typeof v === 'object' && v !== null && !Array.isArray(v);
const list = (v: unknown): Json[] => (Array.isArray(v) ? v.filter(isObj) : []);

function sqlRow(spec: TableSpec, row: Json): Json {
  const out: Json = {};
  for (const c of spec.columns as readonly ColSpec[]) {
    const v = row[c.name];
    if (v === undefined || v === null) {
      if (c.nullable) out[c.name] = 'Null';
    } else {
      out[c.name] = {[c.ty]: c.ty === 'Int' ? Math.trunc(Number(v)) : v};
    }
  }
  return out;
}

const put = (spec: TableSpec, row: Json): unknown => ({
  TablePut: {
    table: spec.name,
    pk: {Text: String(row[spec.primary_key])},
    values: sqlRow(spec, row),
  },
});

const INT = (name: string): ColSpec => ({name, ty: 'Int', nullable: false});
const TEXT = (name: string): ColSpec => ({name, ty: 'Text', nullable: true});
const ROLLUP: TableSpec = {
  name: 'usage_rollup_1m',
  primary_key: 'row_key',
  versioned: false,
  columns: [
    {name: 'row_key', ty: 'Text', nullable: false},
    INT('bucket_ts_ms'),
    ...['provider', 'endpoint', 'bucket_key', 'model', 'context_tier', 'source_id', 'host', 'agent_id'].map(TEXT),
    ...[
      'http_attempts', 'completed_turns', 'errors_429', 'errors_other', 'requests_429_tracked', 'latency_count',
      'latency_sum_ms', 'latency_min_ms', 'latency_max_ms', 'ttft_count', 'ttft_sum_ms', 'input_uncached',
      'cache_read', 'cache_write_5m', 'cache_write_1h', 'cache_write_other', 'input_tool_use', 'output_visible',
      'output_thought',
    ].map(INT),
    ...['billed_usd', 'shadow_usd', 'weighted_units'].map((name): ColSpec => ({name, ty: 'Real', nullable: false})),
    ...[
      'unpriced_requests', 'calls_in_long_tier', 'calls_above_80pct_ctx', 'context_in_count', 'context_in_sum',
      'last_ts_ms', 'store_local_requests',
    ].map(INT),
    ...['latency_hist', 'ttft_hist', 'context_in_hist'].map((name): ColSpec => ({name, ty: 'Json', nullable: true})),
  ],
  indexes: [{name: 'idx_usage_rollup_1m_ts', columns: ['bucket_ts_ms', 'row_key']}],
};

interface Pool {
  readonly key: string;
  readonly provider: string;
  readonly surface: string;
  readonly name: string;
  readonly slot: boolean;
  readonly window: number;
  readonly left: number | null;
  readonly models: readonly string[];
  readonly ageMs: number;
}
const H = 3_600_000;
const POOLS: readonly Pool[] = [
  {key: 'anthropic:api:sonnet', provider: 'anthropic', surface: 'api', name: 'Claude Sonnet', slot: false, window: 5 * H, left: 0.07, models: ['claude-sonnet-4-6'], ageMs: 25_000},
  {key: 'anthropic:api:opus', provider: 'anthropic', surface: 'api', name: 'Claude Opus', slot: false, window: 5 * H, left: 0.74, models: ['claude-opus-4-7'], ageMs: 30_000},
  {key: 'openai:slot:codex', provider: 'openai', surface: 'slot', name: 'Codex Shared Pool', slot: true, window: 24 * H, left: 0.62, models: ['gpt-5-codex'], ageMs: 20_000},
  {key: 'local:local:local', provider: 'local', surface: 'local', name: 'Local Workstation', slot: false, window: 0, left: null, models: ['local-coder'], ageMs: 15_000},
];

function quotaOps(now: number): unknown[] {
  const ops: unknown[] = [];
  for (const p of POOLS) {
    const [, , bucketId] = p.key.split(':');
    const limit = 2000;
    for (const m of p.models) {
      ops.push(put(MODELS_TABLE_SPEC, {
        id: m, provider: p.provider, tier: 'flagship', display_name: m, status: 'ready', available: true,
        quota_pct: p.left === null ? null : p.left * 100, bucket_id: bucketId, bucket_display_name: p.name,
        surface: p.surface, sharing_scope: p.slot ? 'shared_pool' : 'isolated', capacity: limit,
        capacity_unit: 'requests', window: '5h', no_limit: p.left === null, max_tokens: 200_000,
        meta: {context_window: 200_000, bucket_key: p.key}, updated_at: now, source_plugin: 'models',
      }));
    }
    ops.push(put(QUOTA_PROFILES_TABLE_SPEC, {
      bucket_key: p.key, provider: p.provider, surface: p.surface, bucket_id: bucketId, display_name: p.name,
      pool_kind: p.slot ? 'slot' : 'model', sharing_scope: p.slot ? 'shared_pool' : 'isolated',
      stale_after_ms: 900_000, errors_429_tracked: true, updated_ms: now - p.ageMs,
      constraints: p.left === null
        ? [{kind: 'unmetered', id: 'unmetered', reason: 'local_hardware'}]
        : [{
            kind: 'rolling_budget', id: 'primary', window_ms: p.window, unit: 'requests', limit_units: limit,
            remaining_units: Math.round(limit * p.left), remaining_fraction: p.left, reset_at_ms: now + 3 * H,
            burn_pct_per_hr: 6.4,
          }],
      health_signals: {errors_429_tracked: true, user_quota_429_count_1h: p.left === 0.07 ? 3 : 0},
      meta: {member_models: p.models},
    }));
    for (let i = 0; p.left !== null && i < 8; i += 1) {
      const frac = Number(Math.min(1, p.left + (7 - i) * 0.03).toFixed(3));
      const ts = now - (7 - i) * 30 * 60_000;
      const row = {
        id: `smp-${bucketId}-${i}`, bucket_key: p.key, constraint_id: 'primary', ts_ms: ts,
        remaining_fraction: frac, remaining_units: Math.round(frac * limit), limit_units: limit,
        reset_at_ms: now + 3 * H, errors_429: 0, latency_p50_ms: 800,
      };
      ops.push(put(QUOTA_SNAPSHOTS_TABLE_SPEC, {...row, payload: row}));
    }
    for (let i = 0; i < 6; i += 1) {
      const ts = now - i * 9 * 60_000 - 60_000;
      const zero = Object.fromEntries(ROLLUP.columns.filter((c) => c.ty === 'Int' || c.ty === 'Real').map((c) => [c.name, 0]));
      ops.push(put(ROLLUP, {
        ...zero, row_key: `rk:${bucketId}:${i}`, bucket_ts_ms: Math.floor(ts / 60_000) * 60_000, provider: p.provider,
        endpoint: p.surface, bucket_key: p.key, model: p.models[0], context_tier: 'standard', source_id: 'live',
        host: 'local', agent_id: i % 2 ? 'lead' : 'worker-1', http_attempts: 12 + i, completed_turns: 12 + i,
        requests_429_tracked: 12 + i, latency_count: 12, latency_sum_ms: 9600, latency_min_ms: 500, latency_max_ms: 1200,
        input_uncached: 48_000, cache_read: 21_000, output_visible: 6_400, output_thought: 1_200, last_ts_ms: ts,
        store_local_requests: 12 + i, latency_hist: [], ttft_hist: [], context_in_hist: [],
      }));
    }
  }
  return ops;
}

const RICH_TEXT = [
  'Gate results for **v1.2.0**, see task-1 and aux://kn-design:', '',
  '| Suite | Result |', '| --- | --- |', '| Web | pass |', '| iOS | pass |', '',
  '```ts', 'export const ready = (suites: readonly string[]): boolean => suites.length > 0;', '```', '',
  '- [x] Smoke suite', '- [ ] Release notes', '', '[Runbook](https://example.test/runbook)',
].join('\n');

/** Extra nodes that only the Store-backed UI reads. */
function extraNodes(now: number, src: SeedSource): SeedNode[] {
  const get = (path: string): Json => {
    const p = src.handle(path, 'GET', {}, new URLSearchParams())?.payload;
    return isObj(p) ? p : {};
  };
  const nodes: SeedNode[] = [];
  for (const p of [
    ...list(get('/api/plugins/setup')['plugins']),
    {
      plugin: 'gemini', name: 'gemini', display_name: 'Gemini', enabled: true, installed: true, ready: false,
      state: 'needs_auth', badge: 'Sign in', has_setup: true, summary: 'Add an API key to finish setup.',
      binaries: [], auth: {label: 'API key', authenticated: false, satisfied_by_secret: false},
      secrets: [{name: 'GEMINI_API_KEY', label: 'Gemini API key', required: true, present: false}], models: [],
    } as Json,
  ]) {
    nodes.push({id: `plugin_setup:${String(p['plugin'])}`, tags: ['plugin_setup'], owner: 'agent:lead', body: p});
  }
  for (const r of list(get('/api/agents/runtimes')['runtimes'])) {
    nodes.push({id: `agent_runtime:${String(r['runtime_id'])}`, tags: ['agent_runtime'], owner: 'agent:agents', body: r});
  }
  for (const s of list(get('/api/agents/sessions')['sessions'])) {
    nodes.push({
      id: `agent_session:${String(s['session_id'])}`, tags: ['agent_session', `status:${String(s['status'])}`],
      owner: 'agent:agents', body: {...s, created_at_ms: now - H, updated_at_ms: now - 60_000},
    });
  }
  for (const s of list(get('/api/flywheel/health')['suites'])) {
    nodes.push({
      id: `flywheel_health:${String(s['suite_id'])}`, tags: ['flywheel_health_snapshot', `suite:${String(s['suite_id'])}`],
      owner: 'agent:flywheel', body: s,
    });
  }
  const binding = (id: string, tags: string[], body: Json): SeedNode => ({
    id: `flywheel_binding:${id}`, tags: ['flywheel_binding', ...tags], owner: 'agent:flywheel',
    body: {
      binding_id: `flywheel_binding:${id}`, source_item_id: id, dedup_key: id, trusted_author: true, priority: 1,
      executor_name: 'impromptu', revision_fingerprint: `sha256:${id}`, file_scopes: ['packages/tasks/ui/index.ts'],
      labels: [], metadata: {}, created_at_ms: now - 2 * H, updated_at_ms: now - 10 * 60_000, ...body,
    },
  });
  nodes.push(
    binding('fb-1', ['source:feedback', 'triage:pending', 'phase:awaiting_triage'], {
      source_name: 'feedback', item_kind: 'feedback', author: 'human:tester', status: 'pending',
      title: 'Drawer loses scroll position after refresh', body: 'Open a task, scroll, then refresh.',
    }),
    binding('arch-1', ['source:health:arch-oss', 'triage:pending', 'phase:awaiting_triage'], {
      source_name: 'health:arch-oss', item_kind: {custom: 'health_violation'}, author: 'system:health',
      status: 'pending', title: 'Helper complexity above target in route adapter', body: 'G10 is above its limit.',
    }),
    binding('done-1', ['source:feedback', 'triage:resolved', 'phase:landed'], {
      source_name: 'feedback', item_kind: 'feedback', status: 'accepted', execution_phase: 'landed',
      title: 'Trim landscape bottom bar padding', task_id: 'task-7',
    }),
    {
      id: 'state:store:flywheel.promote_train.state', tags: ['state'], owner: 'agent:flywheel',
      body: {last_promoted_rev: 512, target_tip: 513, status: 'idle', updated_at_ms: now - 120_000},
    },
  );
  const classes = list(get('/api/views/classes')['classes']);
  for (const row of classes) {
    const c = isObj(row['class']) ? row['class'] : {};
    const md = c['paradigm'] === 'imp.markdown@1';
    const spec = md
      ? {title: c['title'], content: '# Incident runbook\n\n1. Check the Store.\n2. Restart the peer.'}
      : {
          schema: 'imp.view@1', id: c['slug'], title: c['title'],
          sources: {items: {read: {Nodes: {tags: ['task'], limit: 20}}}},
          blocks: [
            {kind: 'kpi', label: 'Open tasks', value: {source: 'items', agg: 'count'}},
            {kind: 'table', source: 'items', columns: [{key: 'title', label: 'Task'}, {key: 'status', label: 'Status'}]},
          ],
        };
    const id = String(c['id']);
    nodes.push(
      {
        id, tags: ['view_class', 'status:active', `view:slug:${String(c['slug'])}`, `origin:${String(c['origin'])}`],
        body: {...c, spec},
      },
      {
        id: `vi_${String(c['slug'])}`,
        tags: ['view_instance', 'status:active', `view:class:${id}`, 'view:surface:grid'],
        body: {
          id: `vi_${String(c['slug'])}`, class_id: id, upgrade_policy: 'follow_latest', surface: 'grid',
          placement: {workbench_id: 'default', workbench_scope: 'personal', order: nodes.length, size_slot: 'md', pinned: false},
          param_values: {}, filter_state: {}, lifecycle: 'active',
        },
      },
    );
  }
  const decision = (id: string, title: string, target: string, kind: string, options: Json[]): SeedNode => ({
    id, owner: 'agent:lead',
    tags: ['inbox', 'status:pending', `attention:${kind}`, 'decision:v1', 'waiting:human:owner', 'channel:main'],
    body: {
      inbox_kind: 'decision_request', status: 'pending', attention_reason: kind, blocked_kind: 'decision_request',
      decision_status: 'open', requested_by: 'agent:lead', target_ref: `node:${target}`, title, prompt: title,
      context: 'Both options keep the current data.', channel: 'main', created_at: now - 20 * 60_000,
      decision_packet: {
        headline: title, context: 'Both options keep the current data.', technical_details: 'The table has 40k rows.',
        options, recommended_option_id: options[0]?.['id'],
      },
    },
  });
  nodes.push(
    decision('inb-dec-1', 'Choose the migration path', 'task-21', 'decision', [
      {id: 'online', label: 'Backfill while online', door: 'two_way'},
      {id: 'window', label: 'Use a maintenance window', door: 'one_way'},
    ]),
    decision('inb-dec-2', 'Allow git push to origin', 'task-1', 'approval', [
      {id: 'approve', label: 'Approve', door: 'one_way'},
      {id: 'deny', label: 'Deny', door: 'two_way'},
    ]),
    {
      id: 'kn-design', tags: ['artifact', 'knowledge', 'doc', 'kind:doc'],
      body: {
        kind: 'doc', title: 'Release design', summary: 'How v1.2.0 rolls out.', format: 'markdown', author: 'lead',
        version: 2, body: '# Release design\n\nShip to one host, then all hosts.', updated_at: now - 180_000,
      },
    },
    {
      id: 'cu:cs-0123456789ab', tags: ['computer_session', 'status:takeover'], owner: 'agent:computer',
      body: {
        session_id: 'cs-0123456789ab', backend: 'browser', mode: 'isolated', state: 'takeover', tainted: false,
        target: {url: 'https://example.test/releases', title: 'Release verification'}, host_scope: 'isolated',
        action_log: [{seq: 1, kind: 'navigate', summary: 'Open the release page'}], updated_at_ms: now - 5_000,
      },
    },
    {
      id: 'attachment_source:files:workspace', tags: ['attachment_source'], owner: 'agent:lead',
      body: {plugin: 'files', id: 'workspace', label: 'Workspace files', icon: 'folder', can_upload: true},
    },
  );
  return nodes;
}

/** Writes the demo workspace through the public Store API of `origin`. */
export async function seedExploreStore(origin: string, src: SeedSource, now: number): Promise<Map<string, string>> {
  await dsEnsureTables(origin, [MODELS_TABLE_SPEC, QUOTA_PROFILES_TABLE_SPEC, QUOTA_SNAPSHOTS_TABLE_SPEC, ROLLUP, PLUGINS]);
  const owners = new Map<string, string>();
  const shared = src.handle('/api/v1/query', 'POST', {query: {}}, new URLSearchParams())?.payload as
    | {result?: {items?: Array<{node: SeedNode}>}}
    | undefined;
  const nodes = [...(shared?.result?.items ?? []).map((i) => i.node), ...extraNodes(now, src)];
  for (const n of nodes) if (n.owner) owners.set(n.id, n.owner);
  const ops = nodes.map((n) => ({PutNode: {id: n.id, tags: n.tags, body: n.body}}));
  ops.push(...(quotaOps(now) as typeof ops));
  for (const n of nodes) {
    if (!n.tags.includes('plugin_setup')) continue;
    ops.push(put(PLUGINS, {
      name: n.body['plugin'], path: `packages/${String(n.body['plugin'])}`, enabled: n.body['enabled'] !== false, removed: false,
      source: 'builtin', description: String(n.body['summary'] ?? ''), capabilities: [],
      widgets_count: 0, layouts_count: 0, tools_count: 0, skills_count: 0,
    }) as (typeof ops)[number]);
  }
  for (let i = 0; i < ops.length; i += 40) await dsCommit(origin, ops.slice(i, i + 40));

  const api = (path: string): Json => {
    const p = src.handle(path, 'GET', {}, new URLSearchParams())?.payload;
    return isObj(p) ? p : {};
  };
  const tasks = list(api('/api/tasks')['tasks']);
  for (const t of tasks) {
    await dsSeedTask(origin, {
      id: String(t['id']), title: String(t['title']), status: String(t['status']), priority: Number(t['priority']),
      owner: `agent:${String(t['owner'])}`, channel: 'main',
      summary: 'Keeps the release on schedule.', description: 'Acceptance: the suite passes on web and iOS.',
      acceptance: ['Suite passes', 'Notes updated'],
    });
  }
  await dsSeedTask(origin, {id: 'task-20', title: 'Cut the v1.2.0 release', status: 'todo', priority: 0, channel: 'main'});
  await dsSeedTask(origin, {id: 'task-21', title: 'Migrate run history', status: 'blocked', priority: 1, parent_id: 'task-20', depends_on: ['task-1'], origin_message_id: 'msg-1', channel: 'main', tags: ['waiting:human:owner', 'attention:decision']});
  await dsSeedTask(origin, {id: 'task-22', title: 'Pick a retention period', status: 'needs_decision', priority: 1, parent_id: 'task-20', channel: 'eng', tags: ['waiting:human:owner']});

  const params = new URLSearchParams({channel: 'main'});
  const feed = src.handle('/api/messages', 'GET', {}, params)?.payload;
  const posts = isObj(feed) ? list(feed['messages'] ?? feed['items'] ?? feed['posts'] ?? feed['nodes']) : [];
  for (const raw of posts) {
    const m = isObj(raw['node']) ? raw['node'] : raw;
    const b = isObj(m['body']) ? m['body'] : m;
    await dsSeedReply(origin, {
      id: String(m['id']), body: String(b['text'] ?? b['body'] ?? ''), channel: 'main',
      author: String(b['author'] ?? 'agent:lead'), created_at: Number(b['created_at'] ?? now),
    });
  }
  const say = (id: string, body: string, ago: number, over: Json = {}): Promise<unknown> =>
    dsSeedReply(origin, {id, body, channel: 'main', author: 'agent:lead', created_at: now - ago, ...over});
  await say('msg-rich', RICH_TEXT, 100_000);
  await say('msg-ask', '@tester can you confirm the rollout window?', 80_000, {tags: ['waiting:human:owner'], mentions: ['human:owner']});
  await say('msg-rep-1', 'Smoke suite passed on both platforms.', 70_000, {thread_id: 'msg-1', author: 'agent:worker-1'});
  await say('msg-rep-2', 'Proceed once the push approval clears.', 60_000, {thread_id: 'msg-1', author: 'human:owner'});
  await say('msg-eng', 'Reconnect jitter is in review.', 50_000, {channel: 'eng'});
  await dsPatchSettings(origin, {'ui.theme': 'terminal-one-dark'});
  return owners;
}

/** Restores agent ownership, which the public API assigns to the caller. */
export function applyOwners(storePath: string, owners: ReadonlyMap<string, string>): void {
  const db = new DatabaseSync(storePath);
  try {
    const st = db.prepare('UPDATE nodes SET owner = ? WHERE id = ?');
    for (const [id, owner] of owners) st.run(owner, id);
  } finally {
    db.close();
  }
}

const DIFF_FILES: readonly Json[] = [
  {path: 'src/reconnect.ts', status: 'modified', category: 'source', added: 2, deleted: 1, file_hash: 'fh-1', is_file_only: false, hunk_ids: ['h1', 'h2']},
  {path: 'src/jitter.ts', status: 'added', category: 'source', added: 1, deleted: 0, file_hash: 'fh-2', is_file_only: false, hunk_ids: ['h3']},
  {path: 'assets/shot.png', status: 'modified', category: 'image', added: 0, deleted: 0, file_hash: 'fh-3', is_file_only: true, size_bytes: 68, hunk_ids: []},
];
const hunk = (id: string, at: number, lines: Json[]): Json => ({
  hunk_id: id, old_start: at, old_count: 2, new_start: at, new_count: 3, header_symbol: 'reconnect()',
  content_hash: `c-${id}`, context_before_hash: 'b', context_after_hash: 'a', lines,
});
const DIFF_HUNKS: Readonly<Record<string, readonly Json[]>> = {
  'src/reconnect.ts': [
    hunk('h1', 10, [
      {kind: 'context', old_line: 10, new_line: 10, text: 'export function reconnect(): void {'},
      {kind: 'del', old_line: 11, text: '  schedule(1000);'},
      {kind: 'add', new_line: 11, text: '  schedule(backoff(attempt));'},
    ]),
    hunk('h2', 40, [{kind: 'add', new_line: 40, text: 'const MAX_WAIT_MS = 30_000;'}]),
  ],
  'src/jitter.ts': [hunk('h3', 1, [{kind: 'add', new_line: 1, text: 'export const jitter = (ms: number): number => ms * 0.5;'}])],
};

/** The registry the real host fills at startup, one row per plugin it finds. */
const PLUGINS: TableSpec = {
  name: 'plugins',
  primary_key: 'name',
  versioned: true,
  columns: [
    ...['name', 'path'].map((name) => ({name, ty: 'Text' as const, nullable: false})),
    ...['enabled', 'removed'].map((name) => ({name, ty: 'Bool' as const, nullable: false})),
    {name: 'source', ty: 'Text', nullable: false},
    TEXT('plugin_version'),
    {name: 'description', ty: 'Text', nullable: false},
    {name: 'capabilities', ty: 'Json', nullable: false},
    ...['widgets_count', 'layouts_count', 'tools_count', 'skills_count'].map(INT),
    TEXT('manifest_error'),
  ],
};

/**
 * Reply an agent host would give to one queued command. Commands without a
 * fixture fail visibly, as they would when no agent host is connected.
 */
export function replyToCommand(op: string, params: Json, now: number): {ok: boolean; result?: unknown; error?: string} {
  const ok = (result: unknown): {ok: true; result: unknown} => ({ok: true, result});
  const ref = typeof params['change_ref'] === 'string' ? params['change_ref'] : 'git:HEAD~0';
  const rev = {rev_id: '2', ordinal: 2, snapshot_hash: 'sh-2'};
  switch (op) {
    case 'diff.changes':
      return ok({
        schema_version: 1, providers: [], review_providers: [],
        page: {
          items: ['Tighten reconnect backoff', 'Add the coverage gate', 'Trim bottom bar padding'].map((title, i) => ({
            change_ref: `git:HEAD~${i}`, title, state: 'open', author: 'tester', latest_rev: '2',
            updated_at_ms: now - i * 60_000, stats: {added: 3, deleted: 1},
          })),
        },
      });
    case 'diff.snapshot':
      return ok({
        schema_version: 1, change_ref: ref, change_key: `ck-${ref}`, provider: 'git', title: 'Tighten reconnect backoff',
        description: 'Adds jitter to the reconnect timer.', state: 'pending', mutable: true, rev,
        revisions: [{rev_id: '1', ordinal: 1, snapshot_hash: 'sh-1', label: 'rev 1'}, {...rev, label: 'rev 2'}],
        stats: {files: 3, added: 3, deleted: 1, hunks: 3, file_only: 1},
        caps: {context: true, blame: true, interdiff: true, blobs: true, stack: true, ignore_whitespace: true},
        files: DIFF_FILES,
      });
    case 'diff.tour':
      return ok({
        tour_id: 'tour-1', change_key: `ck-${ref}`, snapshot_hash: 'sh-2', schema_version: 1, source: 'synthesized',
        ordering: 'contract-first', overview: 'Start with the timer, then check the helper.',
        slices: [
          {
            slice_id: 's-core', title: 'Backoff timer', role: 'core', rationale: 'Uses the new helper.',
            hunk_refs: ['h1', 'h3'], file_only_refs: [], default_expanded: true,
            callouts: [{kind: 'risk', text: 'The cap must stay below the server timeout.', hunk_id: 'h1'}],
            symbol_links: [{from_hunk: 'h1', to_hunk: 'h3', label: 'backoff', line: 1}],
          },
          {slice_id: 's-rest', title: 'Remaining', role: 'remaining', rationale: 'Constants and assets.', hunk_refs: ['h2'], file_only_refs: ['assets/shot.png'], default_expanded: false},
        ],
        coverage: {total_hunks: 3, covered_hunks: 3, remaining_hunks: 1, generated_hunks: 0, total_file_only: 1, covered_file_only: 1, total_changed_lines: 4, covered_changed_lines: 4, verified: true},
      });
    case 'diff.file': {
      const path = String(params['path'] ?? '');
      if (params['kind'] === 'context') {
        const start = Number(params['start'] ?? 1);
        return ok({schema_version: 1, side: 'new', start, end: start + 2, total_lines: 60, lines: [0, 1, 2].map((i) => ({line: start + i, text: `// line ${start + i}`}))});
      }
      if (params['kind'] === 'blame') return ok([{side: 'new', start: 1, end: 50, commit: 'abc1234', author: 'tester', summary: 'Initial version'}]);
      return ok({
        schema_version: 1, change_ref: ref, snapshot_hash: 'sh-2', path, language: 'typescript', hunks: DIFF_HUNKS[path] ?? [],
        ...(DIFF_HUNKS[path] ? {} : {binary: {mime_type: 'image/png', new_size_bytes: 68, safe_inline_image: false}}),
      });
    }
    case 'diff.review':
      return ok({
        change_key: `ck-${ref}`,
        progress: {id: 'pr-1', version: 1, change_key: `ck-${ref}`, principal: 'human:owner', last_seen_rev: '1', reviewed_hashes: [], updated_at_ms: now},
        comments: [{
          id: 'c-1', version: 1, change_ref: ref, change_key: `ck-${ref}`, kind: 'action', status: 'open',
          publish_state: 'published', is_reply: false, body: 'Confirm the maximum wait.',
          anchor: {kind: 'line', path: 'src/reconnect.ts', side: 'new', line: 11, hunk_id: 'h1', rev_id: '2', snapshot_hash: 'sh-2', quote: 'schedule(backoff(attempt));'},
          author: {id: 'tester', display_name: 'Tester', kind: 'human'}, linked_task_ids: [], created_at_ms: now - 60_000, updated_at_ms: now - 60_000,
        }],
      });
    default:
      if (/^(diff|automation|task|tasks|flywheel|cos|wait|decision)\./.test(op)) return ok({ok: true});
      return {ok: false, error: 'No agent host is connected to this workspace.'};
  }
}
