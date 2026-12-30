// Isolated W3C WebMCP browser leaf — sole module referencing modelContext/toolManager (clients/web/SPEC.md).

import { type DispatchResult, type JsonSchema, mintClientOpId } from '../dispatch';
import { type CapabilityManifest, FIRST_PARTY_MANIFEST, clampTaintedManifest } from '../doors';
import { dict, own } from '../mount';
import { type ProjectedTool, type ToolAnnotations, type WebMcpRegistry, isValidToolName, sanitizeToolInput } from './registry';

export interface ModelContextClient { readonly requestUserInteraction?: <T>(cb: () => Promise<T>) => Promise<T>; }
export interface ModelContextToolDef { readonly name: string; readonly description: string; readonly inputSchema: JsonSchema; readonly annotations: ToolAnnotations; readonly execute: (input: unknown, client?: ModelContextClient) => Promise<DispatchResult>; }
export type ModelContextUnregister = void | (() => void) | { readonly unregister: () => void };
export interface ModelContextLike { registerTool(tool: ModelContextToolDef, opts?: { readonly signal?: AbortSignal }): ModelContextUnregister; unregisterTool?(name: string): void; }
export interface BrowserWebMcpOptions { readonly signal: AbortSignal; readonly enabled?: boolean; readonly isSecureContext?: boolean; readonly manifest?: CapabilityManifest; readonly context?: ModelContextLike | null; }
export interface BrowserWebMcpHandle { readonly active: boolean; registeredNames(): readonly string[]; isSessionTainted(): boolean; clearSessionTaint(): void; sync(): void; }

const isCtx = (v: unknown): v is ModelContextLike => typeof v === 'object' && v !== null && typeof (v as ModelContextLike).registerTool === 'function';
const OFF: BrowserWebMcpHandle = Object.freeze({ active: false, registeredNames: () => [], isSessionTainted: () => false, clearSessionTaint() {}, sync() {} });

export function attachBrowserWebMcp(reg: WebMcpRegistry, opts: BrowserWebMcpOptions): BrowserWebMcpHandle {
  const g = globalThis as { navigator?: { modelContext?: unknown }; toolManager?: unknown; document?: { modelContext?: unknown } };
  const ctx = opts.context !== undefined ? opts.context : ([g.navigator?.modelContext, g.toolManager, g.document?.modelContext].find(isCtx) ?? null);
  if (opts.enabled === false || opts.signal.aborted || !(opts.isSecureContext ?? globalThis.isSecureContext === true) || !isCtx(ctx)) return OFF;

  const [base, slots] = [opts.manifest ?? FIRST_PARTY_MANIFEST, dict<{ ac: AbortController; u: ModelContextUnregister; t: ProjectedTool }>()];
  let [on, st, q] = [true, Boolean(base.tainted), false];
  const wake = (): void => { if (on && !q) { q = true; queueMicrotask(() => { q = false; sync(); }); } };
  const drop = (n: string): void => {
    if (!own(slots, n)) return;
    const s = slots[n]!; delete slots[n]; s.ac.abort();
    try { if (typeof s.u === 'function') s.u(); else if (s.u && typeof s.u.unregister === 'function') s.u.unregister(); else ctx.unregisterTool?.(n); } catch { /* isolated teardown */ }
  };
  const sync = (): void => {
    if (!on) return;
    const [nx, cl] = [dict<ProjectedTool>(), st || reg.isSurfaceTainted()];
    for (const t of reg.tools.value) if (isValidToolName(t.name) && !own(nx, t.name) && (!cl || t.annotations.door === 'read')) nx[t.name] = t;
    for (const n of Object.keys(slots)) {
      const a = slots[n]!.t, b = nx[n];
      if (!b || a.description !== b.description || a.annotations.door !== b.annotations.door || a.annotations.readOnlyHint !== b.annotations.readOnlyHint || a.annotations.idempotentHint !== b.annotations.idempotentHint || JSON.stringify(a.inputSchema) !== JSON.stringify(b.inputSchema)) drop(n);
      else slots[n]!.t = b;
    }
    for (const n of Object.keys(nx)) if (!own(slots, n)) {
      const [t, ac] = [nx[n]!, new AbortController()];
      const s = { ac, u: undefined as ModelContextUnregister, t };
      const err = (code: 'E_ABORTED' | 'E_INVALID_ARGS' | 'E_TAINT_BLOCKED'): DispatchResult => ({ ok: false, code, message: n, clientOpId: mintClientOpId() });
      s.u = ctx.registerTool({
        name: n, description: t.description, inputSchema: t.inputSchema, annotations: t.annotations,
        execute: async (raw, cli) => {
          if (!on || ac.signal.aborted) return err('E_ABORTED');
          const a = sanitizeToolInput(raw); if (!a) return err('E_INVALID_ARGS');
          const pre = st || reg.isSurfaceTainted();
          if (pre && s.t.annotations.door !== 'read') return err('E_TAINT_BLOCKED');
          const go = async (): Promise<DispatchResult> => {
            if (!on || ac.signal.aborted) return err('E_ABORTED');
            const bad = st || reg.isSurfaceTainted();
            if (bad && s.t.annotations.door !== 'read') return err('E_TAINT_BLOCKED');
            return s.t.execute(a, { source: 'webmcp', actorLabel: 'Browser Agent (WebMCP)', manifest: bad ? clampTaintedManifest({ ...base, tainted: true }) : base, signal: ac.signal });
          };
          const r = s.t.annotations.door === 'one-way' && cli?.requestUserInteraction ? await cli.requestUserInteraction(go) : await go();
          const post = pre || st || reg.isSurfaceTainted() || Boolean(r.ok && (r.value as { surfaceTainted?: unknown } | null)?.surfaceTainted === true);
          if (post && !st) { st = true; wake(); }
          if (!r.ok && r.code === 'E_ABORTED' && on && s.t.annotations.door !== 'read' && (st || reg.isSurfaceTainted())) return err('E_TAINT_BLOCKED');
          return r;
        },
      }, { signal: ac.signal });
      slots[n] = s;
    }
  };
  try { sync(); } catch (e) { on = false; Object.keys(slots).forEach(drop); throw e; }
  const un = reg.tools.subscribe(wake);
  opts.signal.addEventListener('abort', () => { on = false; un(); Object.keys(slots).forEach(drop); }, { once: true });
  return { get active() { return on; }, registeredNames: () => Object.keys(slots), isSessionTainted: () => st, clearSessionTaint() { st = Boolean(base.tainted); sync(); }, sync };
}
