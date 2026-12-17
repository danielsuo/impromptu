/** Typed contracts and pure schema helpers for the Live Runtime Inspector & `*scratch*` pane. */

export type InspectorFacet =
  | 'plugins'
  | 'hooks'
  | 'tools'
  | 'methods'
  | 'config'
  | 'tables'
  | 'trace'
  | 'scratch';

export type ScratchMode = 'rpc' | 'tool' | 'commit';

export const INSPECTOR_FACETS: ReadonlyArray<{
  id: InspectorFacet;
  label: string;
  chord: string;
}> = [
  { id: 'plugins', label: 'Plugins', chord: 'C-h p' },
  { id: 'hooks', label: 'Hooks', chord: 'C-h h' },
  { id: 'tools', label: 'Tools', chord: 'C-h f' },
  { id: 'methods', label: 'Methods', chord: 'C-h m' },
  { id: 'config', label: 'Config', chord: 'C-h c' },
  { id: 'tables', label: 'Tables', chord: '' },
  { id: 'trace', label: 'Live Trace', chord: 'C-h t' },
  { id: 'scratch', label: '*scratch*', chord: 'C-h s' },
];

export interface InspectPluginEntry {
  name: string;
  version?: string | null;
  rpc_version: number;
  enabled: boolean;
  source: string;
  path: string;
  cmd: string[];
  allowed_capabilities: string[];
  allow_in_subagent: boolean;
  emit_allow: string[];
  has_background_source: boolean;
  live_probed: boolean;
  runtime?: {
    state?: string;
    pid?: number | null;
    started_at_ms?: number | null;
    restart_count?: number;
    last_error?: string | null;
  } | null;
  tools_count: number;
  hooks_count: number;
  tables_count: number;
  widgets_count: number;
  layouts_count: number;
  skills_count: number;
  models_count: number;
  warnings?: string[];
  error?: string | null;
}

export interface InspectHookEntry {
  order: number;
  plugin: string;
  pattern: string;
  mode: string;
  priority: number;
  state: string;
  delivery: string;
  on_timeout: string;
  timeout_ms: number;
  one_shot: boolean;
  enabled: boolean;
  permitted: boolean;
}

export interface InspectToolEntry {
  name: string;
  source: string;
  source_kind: string;
  description: string;
  door: string;
  timeout_ms?: number | null;
  enabled: boolean;
  permitted: boolean;
  live_verified: boolean;
  parameters: Record<string, unknown> | null;
}

export interface InspectMethodEntry {
  method: string;
  mode: string;
  category: string;
  providers: string[];
  live_verified: boolean;
  input_schema: Record<string, unknown> | null;
  output_schema?: Record<string, unknown> | null;
  chunk_schema?: Record<string, unknown> | null;
}

export interface InspectTableEntry {
  name: string;
  core_table: boolean;
  owner?: string | null;
  primary_key?: string | null;
  versioned: boolean;
  columns: Array<Record<string, unknown>>;
  readers: string[];
  writers: string[];
}

export interface InspectConfigLayer {
  id: string;
  kind: string;
  label: string;
  path?: string | null;
  loaded: boolean;
  precedence: number;
  key_count: number;
}

export interface InspectConfigOverride {
  layer_id: string;
  layer_kind: string;
  value: unknown;
}

export interface InspectConfigKey {
  key: string;
  value: unknown;
  source_id: string;
  source_kind: string;
  source_path?: string | null;
  overridden?: InspectConfigOverride[];
  is_override: boolean;
  restart_required: boolean;
  redacted: boolean;
}

export interface InspectConfigPayload {
  config_path?: string | null;
  exists: boolean;
  effective: Record<string, unknown>;
  layers: InspectConfigLayer[];
  entries: InspectConfigKey[];
  override_count: number;
}

export interface InspectSummary {
  plugins_total: number;
  plugins_active: number;
  plugins_running: number;
  hooks_total: number;
  hooks_active: number;
  tools_total: number;
  tools_active: number;
  methods_total: number;
  tables_total: number;
  config_keys: number;
  config_overrides: number;
  warnings_count: number;
}

export interface InspectStoreEvent {
  seq: number;
  kind: string;
  actor: string;
  target: string;
  payload?: unknown;
  created_at?: number;
}

export interface InspectTraceEntry {
  seq?: number;
  ts_ms?: number;
  agent_id?: string;
  session?: string;
  turn?: number;
  kind: string;
  payload?: unknown;
}

export interface InspectPayload {
  imp_version: string;
  rpc_version: number;
  live: boolean;
  store_id?: string;
  head_seq?: number;
  plugin_host_lock_held?: boolean;
  summary: InspectSummary;
  plugins: InspectPluginEntry[];
  hooks: InspectHookEntry[];
  tools: InspectToolEntry[];
  methods: InspectMethodEntry[];
  tables: InspectTableEntry[];
  config: InspectConfigPayload;
  contract_warnings: string[];
  store?: Record<string, unknown> | null;
  recent_events?: InspectStoreEvent[];
  recent_traces?: InspectTraceEntry[];
}

export interface UnifiedTraceItem {
  id: string;
  stream: 'turn' | 'store';
  seq: number;
  tsMs: number;
  kind: string;
  actor: string;
  target: string;
  payload: unknown;
}

export interface DryRunApiResponse {
  ok: boolean;
  kind: 'rpc' | 'tool';
  dry_run: boolean;
  persisted: boolean;
  error?: string;
  report?: {
    valid: boolean;
    method?: string;
    mode?: string | null;
    category?: string | null;
    providers?: string[];
    request?: unknown;
    tool?: string;
    source?: string | null;
    door?: string | null;
    enabled?: boolean;
    permitted?: boolean;
    timeout_ms?: number | null;
    args?: unknown;
    errors: string[];
    input_schema?: unknown;
    parameters?: unknown;
    simulated_result?: unknown;
  };
}

export interface ScratchApiResponse {
  ok: boolean;
  rolled_back: boolean;
  precondition_count: number;
  op_count: number;
  fork: {
    seeded_from_store: boolean;
    source_head_seq: number;
    nodes_cloned: number;
    edges_cloned: number;
    tables_cloned: number;
    table_rows_cloned: number;
    truncated: boolean;
  };
  error_kind?: string | null;
  error?: string | null;
  result?: unknown;
  events: InspectStoreEvent[];
  diff: {
    nodes_created: Array<Record<string, unknown>>;
    nodes_updated: Array<{ before: Record<string, unknown>; after: Record<string, unknown> }>;
    nodes_deleted: Array<Record<string, unknown>>;
    edges_added: Array<Record<string, unknown>>;
    edges_removed: Array<Record<string, unknown>>;
    table_rows_upserted: Array<{
      table: string;
      pk: string;
      before?: Record<string, unknown> | null;
      after: Record<string, unknown>;
    }>;
    table_rows_deleted: Array<{
      table: string;
      pk: string;
      before: Record<string, unknown>;
    }>;
  };
  reads?: Array<{ query: unknown; result?: unknown; error?: string | null }>;
}

/** Mirrors `impromptu_core::matches_event_pattern` (`*`, `prefix.*`, or exact). */
export function matchesEventPattern(pattern: string, eventKind: string): boolean {
  const p = pattern.trim();
  const k = eventKind.trim();
  if (!p || !k) return false;
  if (p === '*' || p === k) return true;
  if (p.endsWith('.*')) {
    const prefix = p.slice(0, -2);
    return k === prefix || k.startsWith(`${prefix}.`);
  }
  return false;
}

export function isInspectorFacet(raw: string): raw is InspectorFacet {
  return INSPECTOR_FACETS.some((f) => f.id === raw);
}

/** Parses `inspector[:<facet>[:<query>]]` navigation targets. */
export function parseInspectorTarget(raw: string): {
  facet: InspectorFacet;
  query: string;
} | null {
  const clean = String(raw || '').trim();
  if (!clean) return null;
  const lower = clean.toLowerCase();
  if (lower === 'inspector' || lower === 'inspect') {
    return { facet: 'plugins', query: '' };
  }
  if (lower === 'scratch' || lower === '*scratch*') {
    return { facet: 'scratch', query: '' };
  }
  if (!lower.startsWith('inspector:')) return null;
  const rest = clean.slice('inspector:'.length);
  const sep = rest.indexOf(':');
  const facetRaw = (sep >= 0 ? rest.slice(0, sep) : rest).trim().toLowerCase();
  const query = (sep >= 0 ? rest.slice(sep + 1) : '').trim();
  const aliases: Record<string, InspectorFacet> = {
    plugin: 'plugins',
    hook: 'hooks',
    callbacks: 'hooks',
    tool: 'tools',
    fn: 'tools',
    functions: 'tools',
    method: 'methods',
    rpc: 'methods',
    cfg: 'config',
    provenance: 'config',
    table: 'tables',
    events: 'trace',
    logs: 'trace',
    '*scratch*': 'scratch',
    eval: 'scratch',
  };
  const resolved = isInspectorFacet(facetRaw) ? facetRaw : aliases[facetRaw];
  return { facet: resolved || 'plugins', query: resolved ? query : facetRaw };
}

export function formatInlineValue(val: unknown, maxLen = 76): string {
  let out: string;
  if (typeof val === 'string') out = JSON.stringify(val);
  else if (val === undefined) out = 'null';
  else {
    try {
      out = JSON.stringify(val);
    } catch {
      out = String(val);
    }
  }
  return out.length > maxLen ? `${out.slice(0, maxLen - 1)}…` : out;
}

export function formatPrettyJson(val: unknown): string {
  try {
    return JSON.stringify(val ?? null, null, 2);
  } catch {
    return String(val);
  }
}

export function doorBadgeState(door: string): string {
  if (door === 'read') return 'ok';
  if (door === 'one_way') return 'warn';
  return 'idle';
}

/** Synthesizes a minimal required-fields JSON template from a JSON Schema object. */
export function synthesizeSchemaTemplate(
  schema: Record<string, unknown> | null | undefined,
  depth = 0,
): unknown {
  if (!schema || typeof schema !== 'object' || depth > 3) return {};
  const defs =
    (schema.$defs as Record<string, Record<string, unknown>> | undefined) ||
    (schema.definitions as Record<string, Record<string, unknown>> | undefined);
  if (typeof schema.$ref === 'string' && defs) {
    const key = schema.$ref.replace(/^#\/(?:\$defs|definitions)\//, '');
    if (defs[key]) {
      return synthesizeSchemaTemplate({ ...defs[key], $defs: defs }, depth + 1);
    }
  }
  if (Array.isArray(schema.enum) && schema.enum.length > 0) return schema.enum[0];
  if ('const' in schema) return schema.const;
  if ('default' in schema && schema.default !== undefined) return schema.default;
  const rawType = Array.isArray(schema.type)
    ? schema.type.find((t) => t !== 'null')
    : schema.type;
  if (rawType === 'string') return '';
  if (rawType === 'integer' || rawType === 'number') return 0;
  if (rawType === 'boolean') return false;
  if (rawType === 'array') return [];
  if (rawType === 'null') return null;
  if (rawType === 'object' || schema.properties) {
    const props = (schema.properties as Record<string, Record<string, unknown>> | undefined) || {};
    const required = Array.isArray(schema.required) ? (schema.required as string[]) : [];
    const keys = required.length > 0 ? required : Object.keys(props).slice(0, 3);
    const out: Record<string, unknown> = {};
    for (const k of keys) {
      if (props[k]) {
        out[k] = synthesizeSchemaTemplate({ ...props[k], $defs: defs }, depth + 1);
      }
    }
    return out;
  }
  if (Array.isArray(schema.oneOf) && schema.oneOf.length > 0) {
    const first = schema.oneOf[0] as Record<string, unknown>;
    return synthesizeSchemaTemplate({ ...first, $defs: defs }, depth + 1);
  }
  if (Array.isArray(schema.anyOf) && schema.anyOf.length > 0) {
    const nonNull =
      (schema.anyOf as Array<Record<string, unknown>>).find((s) => s.type !== 'null') ||
      (schema.anyOf[0] as Record<string, unknown>);
    return synthesizeSchemaTemplate({ ...nonNull, $defs: defs }, depth + 1);
  }
  return {};
}
