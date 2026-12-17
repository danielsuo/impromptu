import {
  confirmOneWay,
  type DoorClass,
  type OneWayConfirmRequest,
} from './doors';

export type SqlVal =
  | 'Null'
  | {Text: string}
  | {Int: number}
  | {Real: number}
  | {Bool: boolean}
  | {Blob: number[]}
  | {Json: unknown};

export type SqlValInput = SqlVal | string | number | boolean;

export interface TableFilter {
  column: string;
  op:
    | {Eq: SqlVal}
    | {Ne: SqlVal}
    | {Gt: SqlVal}
    | {Gte: SqlVal}
    | {Lt: SqlVal}
    | {Lte: SqlVal}
    | {In: SqlVal[]}
    | 'IsNull'
    | 'IsNotNull';
}

export interface TableOrderBy {
  column: string;
  desc: boolean;
}

export interface TableQuery {
  filters?: TableFilter[];
  order_by?: TableOrderBy[];
  limit?: number | null;
}

export type StoreReadRequest =
  | {Node: {id: string}}
  | {
      Nodes: {
        owner?: string | null;
        tags?: string[];
        limit?: number | null;
      };
    }
  | {Edges: {src?: string | null; dst?: string | null}}
  | {EventsSince: {since_seq: number; limit?: number | null}}
  | 'HeadSeq'
  | {TableGet: {table: string; pk: SqlVal}}
  | {TableQuery: {table: string; query: TableQuery}};

export interface StoreFilter {
  nodeId?: string;
  tags?: string[];
  owner?: string;
  limit?: number;
  table?: string;
  pk?: SqlValInput | null;
  where?: Record<string, SqlValInput | null>;
  eventsSince?: number;
  storeId?: string;
}

export type CommitOp =
  | {
      PutNode: {
        id?: string | null;
        tags?: string[];
        owner?: string;
        body: Record<string, unknown>;
      };
    }
  | {AddTags: {id: string; tags: string[]; actor?: string}}
  | {RemoveTags: {id: string; tags: string[]; actor?: string}}
  | {DeleteNode: {id: string; actor?: string}}
  | {PutEdge: {actor?: string; src: string; dst: string}}
  | {DeleteEdge: {actor?: string; src: string; dst: string}}
  | {
      EmitEvent: {
        kind: string;
        actor?: string;
        target: string;
        payload?: Record<string, unknown>;
      };
    }
  | {
      TablePut: {
        table: string;
        pk: SqlVal;
        values: Record<string, SqlVal>;
        actor?: string;
        silent?: boolean;
      };
    }
  | {
      TablePatch: {
        table: string;
        pk: SqlVal;
        fields: Record<string, SqlVal>;
        actor?: string;
        silent?: boolean;
      };
    }
  | {
      TableDelete: {
        table: string;
        pk: SqlVal;
        actor?: string;
        silent?: boolean;
      };
    };

export type Precondition =
  | {NodeVersion: {id: string; expected: number}}
  | {EdgeExists: {src: string; dst: string; exists: boolean}}
  | {TableVersion: {table: string; pk: SqlVal; expected: number}};

export interface CommitOptions {
  storeId?: string;
  preconditions?: readonly Precondition[];
  door?: DoorClass;
  confirm?: OneWayConfirmRequest;
}

export interface CommitResult {
  ok: boolean;
  seq?: number;
  cancelled?: boolean;
  door: DoorClass;
  raw?: unknown;
}

/** Plugin/kind target identifying a widget action endpoint in 1P shell mode. */
export interface WidgetActionTarget {
  readonly plugin: string;
  readonly kind: string;
}

/** Options controlling target routing and DoorClass confirmation for `widgetAction`. */
export interface WidgetActionOptions {
  readonly target?: WidgetActionTarget;
  readonly door?: DoorClass;
  readonly confirm?: OneWayConfirmRequest;
}

/** Structured result returned by `widgetAction` across 1P fetch and `/widget_frame`. */
export interface WidgetActionResult<T = unknown> {
  readonly ok: boolean;
  readonly data?: T;
  readonly error?: string;
  readonly cancelled?: boolean;
  readonly door: DoorClass;
  readonly raw?: unknown;
}

/** Selection Bus event payload. */
export interface SelectionPayload {
  readonly kind: string;
  readonly id: string;
  readonly label?: string;
  readonly surfaceId?: string;
  readonly data?: unknown;
  readonly ts?: number;
}

/** Subscription filter for `onSelect`. */
export interface SelectionFilter {
  readonly kind?: string;
  readonly replayLatest?: boolean;
}

/** Target plugin widget identifier for `callTool`. */
export interface CallToolTarget {
  readonly plugin: string;
  readonly kind: string;
}

/** Options controlling door classification, target, and confirmation for `callTool`. */
export interface CallToolOptions {
  readonly target?: CallToolTarget;
  readonly door?: DoorClass;
  readonly confirm?: OneWayConfirmRequest;
  readonly storeId?: string;
}

/** Structured result returned by `callTool` across 1P fetch and `/widget_frame`. */
export interface CallToolResult<T = unknown> {
  readonly ok: boolean;
  readonly tool: string;
  readonly data?: T;
  readonly error?: string;
  readonly cancelled?: boolean;
  readonly door: DoorClass;
  readonly raw?: unknown;
}

export interface StoreTransport {
  readonly mode: '1p-fetch' | 'widget-sandbox';
  read: (req: StoreReadRequest, storeId?: string) => Promise<unknown>;
  commit: (
    ops: readonly CommitOp[],
    preconditions: readonly Precondition[],
    storeId?: string,
  ) => Promise<unknown>;
  widgetAction: (
    action: string,
    payload?: unknown,
    target?: WidgetActionTarget,
  ) => Promise<unknown>;
  callTool?: <T = unknown>(
    tool: string,
    args?: unknown,
    opts?: CallToolOptions,
  ) => Promise<CallToolResult<T>>;
  subscribe: (
    filter: StoreReadRequest | StoreFilter,
    cb: (data: unknown) => void,
    storeId?: string,
  ) => () => void;
  getState?: () => Record<string, unknown>;
  setState?: (patch: Record<string, unknown>) => void;
  onTheme?: (cb: (theme: 'light' | 'dark') => void) => () => void;
  select?: (sel: SelectionPayload) => void;
  getSelection?: (kind?: string) => SelectionPayload | null;
  onSelect?: (
    cb: (sel: SelectionPayload) => void,
    filter?: SelectionFilter | string,
  ) => () => void;
}

interface WidgetBridgeStoreHost {
  IMP_WIDGET?: {
    action?: (cmd: string, payload?: unknown) => Promise<unknown>;
    store?: (action: string, params?: unknown) => Promise<unknown>;
    onUpdate?: (cb: (payload: unknown) => void) => () => void;
    getState?: () => Record<string, unknown>;
    setState?: (patch: Record<string, unknown>) => void;
    onTheme?: (cb: (theme: 'light' | 'dark') => void) => () => void;
    select?: (sel: SelectionPayload) => void;
    getSelection?: (kind?: string) => SelectionPayload | null;
    onSelect?: (
      cb: (sel: SelectionPayload) => void,
      filter?: SelectionFilter | string,
    ) => () => void;
    callTool?: (
      tool: string,
      args?: unknown,
      opts?: CallToolOptions,
    ) => Promise<unknown>;
  };
}

const DENIED_TOOL_PREFIXES = ['shell', 'bash', 'sh', 'exec', 'fs.write', 'web.fetch'];

/** Check whether a tool name is forbidden on UI surfaces. */
export function isDeniedToolName(name: string): boolean {
  const s = typeof name === 'string' ? name.trim().toLowerCase() : '';
  if (!s || s.length > 128 || /\s/.test(s)) return true;
  return DENIED_TOOL_PREFIXES.some(
    (p) => s === p || s.startsWith(`${p}.`) || s.startsWith(`${p}:`) || s.startsWith(`${p}/`),
  );
}

/** Enforce fail-closed `tools.call` capability and tainted-surface rules. */
export function canSandboxCallTool(
  toolName: string,
  caps: readonly string[],
  tainted: boolean,
): boolean {
  const t = typeof toolName === 'string' ? toolName.trim() : '';
  if (tainted || isDeniedToolName(t)) return false;
  return caps.includes('tools.call') || caps.includes('tools.call:*') || caps.includes(`tools.call:${t}`);
}

/** Parse a plugin tool target (`opts.target` + action or `<plugin>.<kind>.<action>`). */
export function parsePluginToolTarget(
  toolName: string,
  target?: CallToolTarget,
): {plugin: string; kind: string; action: string} | null {
  const t = typeof toolName === 'string' ? toolName.trim() : '';
  if (!t) return null;
  try {
    if (target?.plugin && target?.kind) {
      if (t.includes('..') || t.includes('/')) return null;
      return {
        plugin: validateWidgetPathSegment(target.plugin, 'plugin'),
        kind: validateWidgetPathSegment(target.kind, 'kind'),
        action: t,
      };
    }
    const parts = t.includes('/') ? t.split('/') : t.split('.');
    if (parts.length >= 3 && parts[0] && parts[1]) {
      const action = parts.slice(2).join('.');
      if (!action || action.includes('..') || action.includes('/')) return null;
      return {
        plugin: validateWidgetPathSegment(parts[0], 'plugin'),
        kind: validateWidgetPathSegment(parts[1], 'kind'),
        action,
      };
    }
  } catch {
    return null;
  }
  return null;
}

/** Normalize a Selection Bus payload. */
export function normalizeSelection(
  kindOrSel: SelectionPayload | string,
  id?: string,
  extra?: Omit<SelectionPayload, 'kind' | 'id'>,
): SelectionPayload | null {
  const raw = typeof kindOrSel === 'string' ? {kind: kindOrSel, id: id ?? '', ...extra} : kindOrSel;
  const kind = typeof raw?.kind === 'string' ? raw.kind.trim().slice(0, 64) : '';
  if (!kind) return null;
  const out: {kind: string; id: string; label?: string; surfaceId?: string; data?: unknown; ts: number} = {
    kind,
    id: String(raw.id ?? '').slice(0, 256),
    ts: typeof raw.ts === 'number' && Number.isFinite(raw.ts) ? raw.ts : Date.now(),
  };
  if (typeof raw.label === 'string' && raw.label) out.label = raw.label.slice(0, 256);
  if (typeof raw.surfaceId === 'string' && raw.surfaceId) out.surfaceId = raw.surfaceId.slice(0, 128);
  if (raw.data !== undefined) out.data = raw.data;
  return out;
}

const hostSel = new Map<string, SelectionPayload>();
let lastSel: SelectionPayload | null = null;
let hostBusListening = false;

function recSel(sel: SelectionPayload): void {
  if (sel.id) {
    hostSel.set(sel.kind, sel);
    lastSel = sel;
  } else {
    hostSel.delete(sel.kind);
    if (lastSel?.kind === sel.kind) lastSel = [...hostSel.values()].pop() ?? null;
  }
}

function ensureSelSync(): void {
  if (hostBusListening || typeof window === 'undefined') return;
  hostBusListening = true;
  window.addEventListener('imp-selection', (ev: Event): void => {
    const raw = (ev as CustomEvent<{selection?: SelectionPayload}>).detail?.selection;
    const sel = raw ? normalizeSelection(raw) : null;
    if (sel) recSel(sel);
  });
}

/** Read all active Selection Bus entries. */
export function getAllSelections(): SelectionPayload[] {
  ensureSelSync();
  return [...hostSel.values()];
}

/** Convert a primitive JS value (or pass through an existing `SqlVal`) into a Store wire `SqlVal`. */
export function toSqlVal(v: SqlValInput | null): SqlVal {
  if (v === null) return 'Null';
  if (v === 'Null') return 'Null';
  if (typeof v === 'string') return {Text: v};
  if (typeof v === 'boolean') return {Bool: v};
  if (typeof v === 'number') {
    return Number.isInteger(v) ? {Int: v} : {Real: v};
  }
  return v;
}

function isStoreReadRequest(
  val: StoreReadRequest | StoreFilter,
): val is StoreReadRequest {
  if (val === 'HeadSeq') return true;
  if (!val || typeof val !== 'object') return false;
  return (
    'Node' in val ||
    'Nodes' in val ||
    'Edges' in val ||
    'EventsSince' in val ||
    'TableGet' in val ||
    'TableQuery' in val
  );
}

/** Normalize a concise `StoreFilter` or raw `StoreReadRequest` into the wire `StoreReadRequest`. */
export function normalizeStoreRead(input: StoreReadRequest | StoreFilter): {
  request: StoreReadRequest;
  storeId?: string;
} {
  if (isStoreReadRequest(input)) {
    return {request: input};
  }
  const f = input || {};
  if (f.nodeId) {
    return {request: {Node: {id: f.nodeId}}, storeId: f.storeId};
  }
  if (f.table && f.pk !== undefined) {
    return {
      request: {TableGet: {table: f.table, pk: toSqlVal(f.pk)}},
      storeId: f.storeId,
    };
  }
  if (f.table) {
    const filters: TableFilter[] = [];
    if (f.where) {
      for (const [col, val] of Object.entries(f.where)) {
        filters.push(
          val === null
            ? {column: col, op: 'IsNull'}
            : {column: col, op: {Eq: toSqlVal(val)}},
        );
      }
    }
    return {
      request: {
        TableQuery: {
          table: f.table,
          query: {
            filters,
            order_by: [],
            limit: f.limit ?? null,
          },
        },
      },
      storeId: f.storeId,
    };
  }
  if (typeof f.eventsSince === 'number') {
    return {
      request: {
        EventsSince: {since_seq: f.eventsSince, limit: f.limit ?? null},
      },
      storeId: f.storeId,
    };
  }
  return {
    request: {
      Nodes: {
        owner: f.owner ?? null,
        tags: f.tags ?? [],
        limit: f.limit ?? null,
      },
    },
    storeId: f.storeId,
  };
}

function resolveDocumentTheme(): 'light' | 'dark' {
  if (typeof document !== 'undefined') {
    const explicit = document.documentElement?.getAttribute('data-theme');
    if (explicit === 'dark' || explicit === 'light') return explicit;
  }
  if (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function'
  ) {
    return window.matchMedia('(prefers-color-scheme: dark)').matches
      ? 'dark'
      : 'light';
  }
  return 'light';
}

function createFetchTransport(): StoreTransport {
  let sharedSse: EventSource | null = null;
  let sseRefCount = 0;
  const listeners = new Set<() => void>();

  const attachSharedSse = (es: EventSource): void => {
    if (sseRefCount === 0) {
      es.close();
      return;
    }
    sharedSse = es;
    const notify = (): void => {
      for (const fn of Array.from(listeners)) {
        try {
          fn();
        } catch {
          // Isolate subscriber errors.
        }
      }
    };
    es.addEventListener('store_event', notify);
    es.addEventListener('store_changed', notify);
    es.addEventListener('resync', notify);
    es.addEventListener('delta', notify);
    es.addEventListener('message', notify);
  };
  let sseConnecting = false;
  const acquireSse = (cb: () => void): (() => void) => {
    listeners.add(cb);
    sseRefCount += 1;
    if (!sharedSse && !sseConnecting && typeof EventSource !== 'undefined') {
      sseConnecting = true;
      const muxUrl = '/core/sse_mux/index.js';
      void (
        import(muxUrl) as Promise<{ openMuxEventSource: () => EventSource }>
      )
        .then((m) => {
          sseConnecting = false;
          if (!sharedSse && sseRefCount > 0) attachSharedSse(m.openMuxEventSource());
        })
        .catch(() => {
          sseConnecting = false;
          if (!sharedSse && sseRefCount > 0) attachSharedSse(new EventSource('/api/events'));
        });
    }
    return () => {
      listeners.delete(cb);
      sseRefCount = Math.max(0, sseRefCount - 1);
      if (sseRefCount === 0 && sharedSse) {
        sharedSse.close();
        sharedSse = null;
      }
    };
  };

  const fetchPost = (url: string, body: unknown): Promise<Response> =>
    fetch(url, {
      method: 'POST',
      headers: {'content-type': 'application/json'},
      credentials: 'same-origin',
      body: JSON.stringify(body),
    });

  const postJson = async (url: string, body: unknown, errLabel: string): Promise<unknown> => {
    const res = await fetchPost(url, body);
    if (!res.ok) {
      const text = await res.text().catch(() => '');
      throw new Error(text || `${errLabel} (${res.status})`);
    }
    return res.json();
  };

  return {
    mode: '1p-fetch',
    read(req: StoreReadRequest, storeId?: string): Promise<unknown> {
      const qs = storeId ? `?store=${encodeURIComponent(storeId)}` : '';
      return postJson(`/api/read${qs}`, req, 'Store read failed');
    },
    commit(
      ops: readonly CommitOp[],
      preconditions: readonly Precondition[],
      storeId?: string,
    ): Promise<unknown> {
      const qs = storeId ? `?store=${encodeURIComponent(storeId)}` : '';
      return postJson(`/api/commit${qs}`, {preconditions, ops}, 'Store commit failed');
    },
    async widgetAction(
      action: string,
      payload?: unknown,
      target?: WidgetActionTarget,
    ): Promise<unknown> {
      const plugin = validateWidgetPathSegment(target?.plugin, 'plugin');
      const kind = validateWidgetPathSegment(target?.kind, 'kind');
      const url = `/api/plugins/widgets/${encodeURIComponent(plugin)}/${encodeURIComponent(kind)}/action`;
      const body = await postJson(url, {action, payload: payload ?? {}}, `Widget action '${action}' failed`);
      return unwrapActionEnvelope(body, action);
    },
    async callTool<T = unknown>(
      tool: string,
      args?: unknown,
      opts?: CallToolOptions,
    ): Promise<CallToolResult<T>> {
      const door: DoorClass = opts?.door === 'two-way' ? 'two-way' : 'one-way';
      const parsed = parsePluginToolTarget(tool, opts?.target);
      if (!parsed) {
        return {ok: false, tool, door, error: `Unsupported 1P tool target '${tool}'`};
      }
      const url = `/api/plugins/widgets/${encodeURIComponent(parsed.plugin)}/${encodeURIComponent(parsed.kind)}/action`;
      const res = await fetchPost(url, {action: parsed.action, payload: args ?? {}});
      const raw: unknown = await res.json().catch(() => null);
      if (!res.ok) {
        const msg = (raw as {error?: string} | null)?.error || `Tool '${tool}' failed (${res.status})`;
        return {ok: false, tool, door, error: msg, raw};
      }
      const env = raw as {ok?: unknown; data?: unknown; error?: unknown; result?: unknown} | null;
      if (env && env.ok === false) {
        return {ok: false, tool, door, error: String(env.error || `Tool '${tool}' failed`), raw};
      }
      const data = env && 'result' in env ? env.result : env && 'data' in env ? env.data : raw;
      return {ok: true, tool, data: data as T, door, raw};
    },
    subscribe(
      filter: StoreReadRequest | StoreFilter,
      cb: (data: unknown) => void,
      storeId?: string,
    ): () => void {
      let active = true;
      let timer: number | null = null;
      const {request, storeId: resolvedStore} = normalizeStoreRead(filter);
      const effectiveStore = storeId ?? resolvedStore;

      const refresh = (): void => {
        if (!active) return;
        void this.read(request, effectiveStore)
          .then((data) => {
            if (active) cb(data);
          })
          .catch(() => {});
      };

      const schedule = (): void => {
        if (!active || timer !== null) return;
        timer = window.setTimeout(() => {
          timer = null;
          refresh();
        }, 40);
      };

      refresh();
      const release = acquireSse(schedule);
      return () => {
        active = false;
        if (timer !== null) {
          window.clearTimeout(timer);
          timer = null;
        }
        release();
      };
    },
    onTheme(cb: (theme: 'light' | 'dark') => void): () => void {
      cb(resolveDocumentTheme());
      if (
        typeof document === 'undefined' ||
        typeof MutationObserver === 'undefined'
      ) {
        return () => {};
      }
      const root = document.documentElement;
      const obs = new MutationObserver(() => cb(resolveDocumentTheme()));
      obs.observe(root, {attributes: true, attributeFilter: ['data-theme']});
      const mq =
        typeof window !== 'undefined' && typeof window.matchMedia === 'function'
          ? window.matchMedia('(prefers-color-scheme: dark)')
          : null;
      const onMedia = (): void => cb(resolveDocumentTheme());
      mq?.addEventListener('change', onMedia);
      return () => {
        obs.disconnect();
        mq?.removeEventListener('change', onMedia);
      };
    },
    select(sel: SelectionPayload): void {
      ensureSelSync();
      recSel(sel);
      if (typeof window !== 'undefined' && typeof CustomEvent === 'function') {
        window.dispatchEvent(new CustomEvent('imp-selection', {detail: {selection: sel}}));
      }
    },
    getSelection(kind?: string): SelectionPayload | null {
      ensureSelSync();
      const k = typeof kind === 'string' ? kind.trim() : '';
      return k ? (hostSel.get(k) ?? null) : lastSel;
    },
    onSelect(
      cb: (sel: SelectionPayload) => void,
      filter?: SelectionFilter | string,
    ): () => void {
      ensureSelSync();
      const k = (typeof filter === 'string' ? filter : filter?.kind || '').trim();
      const replay = typeof filter === 'object' ? filter?.replayLatest !== false : true;
      if (replay) {
        const cur = k ? hostSel.get(k) : lastSel;
        if (cur) cb(cur);
      }
      if (typeof window === 'undefined') return () => {};
      const onEv = (ev: Event): void => {
        const raw = (ev as CustomEvent<{selection?: SelectionPayload}>).detail?.selection;
        const sel = raw ? normalizeSelection(raw) : null;
        if (!sel) return;
        if (!k || sel.kind === k) cb(sel);
      };
      window.addEventListener('imp-selection', onEv);
      return () => window.removeEventListener('imp-selection', onEv);
    },
  };
}

function validateWidgetPathSegment(
  raw: string | undefined,
  field: 'plugin' | 'kind',
): string {
  const seg = typeof raw === 'string' ? raw.trim() : '';
  if (!seg || seg === '.' || seg.includes('..') || /[/\\?#]/.test(seg)) {
    throw new Error(`widgetAction requires a valid ${field} identifier in 1P mode`);
  }
  return seg;
}

function unwrapEnvelope(raw: unknown, key: 'result' | 'data', fallback: string): unknown {
  if (raw && typeof raw === 'object') {
    const obj = raw as Record<string, unknown>;
    if (obj.ok === false) {
      throw new Error(typeof obj.error === 'string' && obj.error ? obj.error : fallback);
    }
    if (key in obj) return obj[key];
  }
  return raw;
}

function unwrapActionEnvelope(raw: unknown, action: string): unknown {
  return unwrapEnvelope(raw, 'result', `Widget action '${action}' failed`);
}

function unwrapWidgetBridgeResponse(resp: unknown, op: string): unknown {
  return resp && typeof resp === 'object' && 'ok' in resp
    ? unwrapEnvelope(resp, 'data', `IMP_WIDGET.${op} failed`)
    : resp;
}

function createWidgetBridgeTransport(): StoreTransport {
  const getBridge = () =>
    typeof window !== 'undefined'
      ? (window as unknown as WidgetBridgeStoreHost).IMP_WIDGET
      : undefined;

  return {
    mode: 'widget-sandbox',
    async read(req: StoreReadRequest, storeId?: string): Promise<unknown> {
      const bridge = getBridge();
      if (!bridge?.store) {
        throw new Error('IMP_WIDGET.store bridge unavailable inside sandbox');
      }
      const resp = await bridge.store(
        'read',
        storeId ? {req, store: storeId} : req,
      );
      return unwrapWidgetBridgeResponse(resp, 'read');
    },
    async commit(
      ops: readonly CommitOp[],
      preconditions: readonly Precondition[],
      storeId?: string,
    ): Promise<unknown> {
      const bridge = getBridge();
      if (!bridge?.store) {
        throw new Error('IMP_WIDGET.store bridge unavailable inside sandbox');
      }
      const resp = await bridge.store('commit', {
        preconditions,
        ops,
        ...(storeId ? {store: storeId} : {}),
      });
      return unwrapWidgetBridgeResponse(resp, 'commit');
    },
    async widgetAction(
      action: string,
      payload?: unknown,
      _target?: WidgetActionTarget,
    ): Promise<unknown> {
      const bridge = getBridge();
      if (!bridge?.action) {
        throw new Error('IMP_WIDGET.action bridge unavailable inside sandbox');
      }
      // Inside /widget_frame the parent shell binds (plugin, kind) for this iframe;
      // any guest-supplied target is ignored so a sandboxed widget cannot cross plugins.
      const resp = await bridge.action(action, payload ?? {});
      const unwrapped = unwrapWidgetBridgeResponse(resp, `action(${action})`);
      return unwrapActionEnvelope(unwrapped, action);
    },
    async callTool<T = unknown>(
      tool: string,
      args?: unknown,
      opts?: CallToolOptions,
    ): Promise<CallToolResult<T>> {
      const door: DoorClass = opts?.door === 'two-way' ? 'two-way' : 'one-way';
      const bridge = getBridge();
      if (!bridge?.callTool) {
        return {ok: false, tool, door, error: 'IMP_WIDGET.callTool bridge unavailable inside sandbox'};
      }
      const resp = (await bridge.callTool(tool, args ?? {}, opts)) as Record<string, unknown> | null;
      const effDoor: DoorClass = resp?.door === 'two-way' ? 'two-way' : door;
      if (!resp || resp.ok === false) {
        return {
          ok: false,
          tool,
          door: effDoor,
          cancelled: Boolean(resp?.cancelled),
          error: typeof resp?.error === 'string' && resp.error ? resp.error : `Tool '${tool}' failed`,
          raw: resp,
        };
      }
      return {ok: true, tool, data: resp.data as T, door: effDoor, raw: resp};
    },
    subscribe(
      filter: StoreReadRequest | StoreFilter,
      cb: (data: unknown) => void,
      storeId?: string,
    ): () => void {
      let active = true;
      const bridge = getBridge();
      const {request, storeId: resolvedStore} = normalizeStoreRead(filter);
      const effectiveStore = storeId ?? resolvedStore;

      const refresh = (): void => {
        if (!active || !bridge?.store) return;
        void this.read(request, effectiveStore)
          .then((data) => {
            if (active) cb(data);
          })
          .catch(() => {});
      };

      refresh();
      const unsub = bridge?.onUpdate
        ? bridge.onUpdate(() => refresh())
        : () => {};
      return () => {
        active = false;
        unsub();
      };
    },
    getState(): Record<string, unknown> {
      return getBridge()?.getState?.() ?? {};
    },
    setState(patch: Record<string, unknown>): void {
      getBridge()?.setState?.(patch);
    },
    onTheme(cb: (theme: 'light' | 'dark') => void): () => void {
      const bridge = getBridge();
      if (bridge?.onTheme) return bridge.onTheme(cb);
      cb(resolveDocumentTheme());
      return () => {};
    },
    select(sel: SelectionPayload): void {
      getBridge()?.select?.(sel);
    },
    getSelection(kind?: string): SelectionPayload | null {
      return getBridge()?.getSelection?.(kind) ?? null;
    },
    onSelect(
      cb: (sel: SelectionPayload) => void,
      filter?: SelectionFilter | string,
    ): () => void {
      const bridge = getBridge();
      if (bridge?.onSelect) return bridge.onSelect(cb, filter);
      return () => {};
    },
  };
}

let defaultFetchTransport: StoreTransport | null = null;
let defaultWidgetTransport: StoreTransport | null = null;

function detectDefaultTransport(): StoreTransport {
  if (
    typeof window !== 'undefined' &&
    (window as unknown as WidgetBridgeStoreHost).IMP_WIDGET
  ) {
    defaultWidgetTransport ??= createWidgetBridgeTransport();
    return defaultWidgetTransport;
  }
  defaultFetchTransport ??= createFetchTransport();
  return defaultFetchTransport;
}

export interface StoreClient {
  readonly mode: '1p-fetch' | 'widget-sandbox';
  read: <T = unknown>(filter: StoreReadRequest | StoreFilter) => Promise<T>;
  commit: (
    opOrOps: CommitOp | readonly CommitOp[],
    opts?: CommitOptions,
  ) => Promise<CommitResult>;
  widgetAction: <T = unknown>(
    action: string,
    payload?: unknown,
    opts?: WidgetActionOptions,
  ) => Promise<WidgetActionResult<T>>;
  callTool: <T = unknown>(
    tool: string,
    args?: unknown,
    opts?: CallToolOptions,
  ) => Promise<CallToolResult<T>>;
  subscribe: (
    filter: StoreReadRequest | StoreFilter,
    cb: (data: unknown) => void,
  ) => () => void;
  getState: () => Record<string, unknown>;
  setState: (patch: Record<string, unknown>) => void;
  onTheme: (cb: (theme: 'light' | 'dark') => void) => () => void;
  select: (
    kindOrSel: SelectionPayload | string,
    id?: string,
    extra?: Omit<SelectionPayload, 'kind' | 'id'>,
  ) => void;
  getSelection: (kind?: string) => SelectionPayload | null;
  onSelect: (
    cb: (sel: SelectionPayload) => void,
    filter?: SelectionFilter | string,
  ) => () => void;
}

/**
 * Create a typed Store client over either an explicit transport or auto-detected
 * 1P `fetch`/SSE vs `/widget_frame` `IMP_WIDGET` postMessage transport.
 */
export function createStoreClient(transport?: StoreTransport): StoreClient {
  const resolveTransport = (): StoreTransport =>
    transport ?? detectDefaultTransport();

  return {
    get mode() {
      return resolveTransport().mode;
    },
    async read<T = unknown>(
      filter: StoreReadRequest | StoreFilter,
    ): Promise<T> {
      const t = resolveTransport();
      const {request, storeId} = normalizeStoreRead(filter);
      return (await t.read(request, storeId)) as T;
    },
    async commit(
      opOrOps: CommitOp | readonly CommitOp[],
      opts: CommitOptions = {},
    ): Promise<CommitResult> {
      const door: DoorClass = opts.door ?? 'two-way';
      const ops = Array.isArray(opOrOps) ? opOrOps : [opOrOps];
      if (door === 'one-way') {
        const confirmed = await confirmOneWay(
          opts.confirm ?? {
            title: 'Confirm store mutation',
            summary: `Apply ${ops.length} store operation${ops.length === 1 ? '' : 's'}?`,
            capabilities: ['store.write'],
          },
        );
        if (!confirmed) {
          return {ok: false, cancelled: true, door};
        }
      }
      const t = resolveTransport();
      const raw = await t.commit(ops, opts.preconditions ?? [], opts.storeId);
      let seq: number | undefined;
      if (raw && typeof raw === 'object') {
        const obj = raw as {
          seq?: unknown;
          head_seq?: unknown;
          data?: {head_seq?: unknown};
        };
        if (typeof obj.head_seq === 'number') seq = obj.head_seq;
        else if (typeof obj.seq === 'number') seq = obj.seq;
        else if (typeof obj.data?.head_seq === 'number')
          seq = obj.data.head_seq;
      }
      return {ok: true, seq, door, raw};
    },
    async widgetAction<T = unknown>(
      action: string,
      payload?: unknown,
      opts: WidgetActionOptions = {},
    ): Promise<WidgetActionResult<T>> {
      const name = typeof action === 'string' ? action.trim() : '';
      if (!name) {
        throw new Error('widgetAction requires a non-empty action name');
      }
      const door: DoorClass = opts.door ?? 'two-way';
      if (door === 'one-way') {
        const confirmed = await confirmOneWay(
          opts.confirm ?? {
            title: `Confirm action "${name}"`,
            summary: `Invoke plugin widget action "${name}"?`,
            capabilities: ['rpc.call'],
          },
        );
        if (!confirmed) {
          return {ok: false, cancelled: true, door};
        }
      }
      const t = resolveTransport();
      const raw = await t.widgetAction(name, payload ?? {}, opts.target);
      return {ok: true, data: raw as T, door, raw};
    },
    async callTool<T = unknown>(
      tool: string,
      args?: unknown,
      opts: CallToolOptions = {},
    ): Promise<CallToolResult<T>> {
      const name = typeof tool === 'string' ? tool.trim() : '';
      const door: DoorClass = opts.door === 'two-way' ? 'two-way' : 'one-way';
      if (!name || isDeniedToolName(name)) {
        return {ok: false, tool: name, door, error: `Tool call denied: '${name || 'empty'}' is forbidden`};
      }
      const t = resolveTransport();
      if (t.mode === '1p-fetch' && door === 'one-way') {
        const confirmed = await confirmOneWay(
          opts.confirm ?? {
            title: `Confirm tool "${name}"`,
            summary: `Invoke tool "${name}"?`,
            capabilities: [`tools.call:${name}`],
          },
        );
        if (!confirmed) return {ok: false, tool: name, cancelled: true, door};
      }
      if (!t.callTool) {
        return {ok: false, tool: name, door, error: 'callTool transport unavailable'};
      }
      return t.callTool<T>(name, args ?? {}, {...opts, door});
    },
    subscribe(
      filter: StoreReadRequest | StoreFilter,
      cb: (data: unknown) => void,
    ): () => void {
      const t = resolveTransport();
      const {storeId} = normalizeStoreRead(filter);
      return t.subscribe(filter, cb, storeId);
    },
    getState(): Record<string, unknown> {
      return resolveTransport().getState?.() ?? {};
    },
    setState(patch: Record<string, unknown>): void {
      resolveTransport().setState?.(patch);
    },
    onTheme(cb: (theme: 'light' | 'dark') => void): () => void {
      return resolveTransport().onTheme?.(cb) ?? (() => {});
    },
    select(
      kindOrSel: SelectionPayload | string,
      id?: string,
      extra?: Omit<SelectionPayload, 'kind' | 'id'>,
    ): void {
      const norm = normalizeSelection(kindOrSel, id, extra);
      if (norm) resolveTransport().select?.(norm);
    },
    getSelection(kind?: string): SelectionPayload | null {
      return resolveTransport().getSelection?.(kind) ?? null;
    },
    onSelect(
      cb: (sel: SelectionPayload) => void,
      filter?: SelectionFilter | string,
    ): () => void {
      return resolveTransport().onSelect?.(cb, filter) ?? (() => {});
    },
  };
}

export const defaultStoreClient = createStoreClient();
export const read = defaultStoreClient.read.bind(defaultStoreClient);
export const commit = defaultStoreClient.commit.bind(defaultStoreClient);
/** Invoke a plugin `widget/action` RPC via `IMP_WIDGET.action` (sandbox) or 1P `fetch`. */
export const widgetAction =
  defaultStoreClient.widgetAction.bind(defaultStoreClient);
/** Invoke a capability-gated tool via `IMP_WIDGET.callTool` (sandbox) or 1P `fetch`. */
export const callTool = defaultStoreClient.callTool.bind(defaultStoreClient);
export const subscribe = defaultStoreClient.subscribe.bind(defaultStoreClient);
export const getState = defaultStoreClient.getState.bind(defaultStoreClient);
export const setState = defaultStoreClient.setState.bind(defaultStoreClient);
export const onTheme = defaultStoreClient.onTheme.bind(defaultStoreClient);
/** Broadcast a Selection Bus change. */
export const select = defaultStoreClient.select.bind(defaultStoreClient);
/** Read latest Selection Bus state. */
export const getSelection = defaultStoreClient.getSelection.bind(defaultStoreClient);
/** Subscribe to Selection Bus updates. */
export const onSelect = defaultStoreClient.onSelect.bind(defaultStoreClient);
