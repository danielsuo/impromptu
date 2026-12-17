/**
 * Host-side Selection Bus bridge coordinating 1P `@imp/store` (`select` / `onSelect` /
 * `getSelection`) and sandboxed `/widget_frame` iframes with fail-closed `ui.select`
 * capability enforcement, `origin === 'null'` + `ev.source` checks, and host-pinned `surfaceId`.
 */
import {
  callTool,
  canSandboxCallTool,
  getAllSelections,
  getSelection,
  normalizeSelection,
  onSelect,
  parsePluginToolTarget,
  select,
  type SelectionPayload,
} from '../store_client';

interface SandboxFrameEntry {
  frame: HTMLIFrameElement;
  surfaceId: string;
  capabilities: readonly string[];
  allowMsg: () => boolean;
}

const sandboxFrames = new Map<string, SandboxFrameEntry>();
let listenersAttached = false;

/**
 * Check whether `ui.select` capability is granted.
 * @param {!Array<string>} caps Capabilities.
 * @return {boolean} Allowed.
 */
function hasSelectCap(caps: readonly string[]): boolean {
  return caps.includes('ui.select') || caps.includes('ui.*');
}

/**
 * Strip non-ACL `data` payload before forwarding selection across `/widget_frame`.
 * @param {!SelectionPayload} sel Payload.
 * @return {!SelectionPayload} Sandbox-safe payload.
 */
function sanitizeForSandbox(sel: SelectionPayload): SelectionPayload {
  const out: {kind: string; id: string; label?: string; surfaceId?: string; ts: number} = {
    kind: sel.kind,
    id: sel.id,
    ts: typeof sel.ts === 'number' && Number.isFinite(sel.ts) ? sel.ts : Date.now(),
  };
  if (sel.label) out.label = sel.label;
  if (sel.surfaceId) out.surfaceId = sel.surfaceId;
  return out;
}

/**
 * Fan out sandbox-safe selection event to authorized sandbox frames.
 * @param {!SelectionPayload} sel Payload.
 * @param {string=} excludeChannelId Source channel.
 */
function fanOutToFrames(sel: SelectionPayload, excludeChannelId?: string): void {
  const safeSel = sanitizeForSandbox(sel);
  for (const [cid, entry] of sandboxFrames.entries()) {
    if (!entry.frame.isConnected) {
      sandboxFrames.delete(cid);
      continue;
    }
    if (!hasSelectCap(entry.capabilities)) continue;
    if (excludeChannelId && cid === excludeChannelId) continue;
    entry.frame.contentWindow?.postMessage(
      {type: 'widget.selection', id: cid, selection: safeSel},
      '*',
    );
  }
}

/** Attach singleton host Selection Bus window listeners once. */
function ensureHostListeners(): void {
  if (listenersAttached || typeof window === 'undefined') return;
  listenersAttached = true;

  window.addEventListener('imp-selection', (ev: Event) => {
    const detail = (
      ev as CustomEvent<{selection?: SelectionPayload; originFrameId?: string}>
    ).detail;
    const sel = detail?.selection ? normalizeSelection(detail.selection) : null;
    if (!sel) return;
    fanOutToFrames(sel, detail?.originFrameId);
  });

  window.addEventListener('message', (ev: MessageEvent<unknown>) => {
    if (ev.origin !== 'null') return;
    const msg =
      ev.data && typeof ev.data === 'object'
        ? (ev.data as Record<string, unknown>)
        : null;
    if (!msg) return;
    const cid = typeof msg.id === 'string' ? msg.id : '';
    if (!cid) return;
    const entry = sandboxFrames.get(cid);
    if (!entry || !entry.frame.isConnected) {
      if (entry) sandboxFrames.delete(cid);
      return;
    }
    if (ev.source !== entry.frame.contentWindow) return;

    if (msg.type === 'widget.ready') {
      if (!hasSelectCap(entry.capabilities)) return;
      for (const sel of getAllSelections()) {
        entry.frame.contentWindow?.postMessage(
          {type: 'widget.selection', id: cid, selection: sanitizeForSandbox(sel)},
          '*',
        );
      }
      return;
    }
    if (msg.type !== 'widget.select') return;
    if (!entry.allowMsg()) return;
    if (!hasSelectCap(entry.capabilities)) {
      const err = 'Selection denied: missing ui.select capability';
      entry.frame.contentWindow?.postMessage(
        {type: 'widget.error', id: cid, error: err},
        '*',
      );
      window.dispatchEvent(
        new CustomEvent('imp-selection-denied', {
          detail: {channelId: cid, surfaceId: entry.surfaceId, error: err},
        }),
      );
      return;
    }
    const rawSel =
      msg.selection && typeof msg.selection === 'object'
        ? (msg.selection as SelectionPayload)
        : null;
    const norm = rawSel ? normalizeSelection(rawSel) : null;
    if (!norm) return;
    const pinned: SelectionPayload = sanitizeForSandbox({
      ...norm,
      surfaceId: entry.surfaceId,
    });
    window.dispatchEvent(
      new CustomEvent('imp-selection', {
        detail: {selection: pinned, originFrameId: cid},
      }),
    );
  });
}

/**
 * Wire `select`/`getSelection`/`onSelect` onto `window.IMP` and attach host Selection Bus listeners.
 * @param {?Object=} imp Host IMP API object.
 */
export function initSelectionHost(imp: Record<string, unknown> | undefined): void {
  ensureHostListeners();
  // Ensure `store_client.ts` singleton `imp-selection` listener is active before any sandbox `widget.select`.
  void getAllSelections();
  if (!imp || typeof imp !== 'object') return;
  imp.select = select;
  imp.getSelection = getSelection;
  imp.onSelect = onSelect;
  imp.callTool = callTool;
}

/**
 * Register a `/widget_frame` iframe with the host Selection Bus and replay active selections.
 * @param {!HTMLIFrameElement} frame Target iframe.
 * @param {string} channelId Channel ID.
 * @param {string} surfaceId Host-pinned surface ID.
 * @param {!Array<string>} capabilities Effective capabilities.
 * @param {function(): boolean=} allowMsg Rate limiter.
 */
export function registerSandboxSelectionFrame(
  frame: HTMLIFrameElement,
  channelId: string,
  surfaceId: string,
  capabilities: readonly string[],
  allowMsg?: () => boolean,
): void {
  ensureHostListeners();
  void getAllSelections();
  const timestamps: number[] = [];
  const defaultRate = (): boolean => {
    const now = Date.now();
    while (timestamps.length > 0 && now - timestamps[0] > 1000) timestamps.shift();
    if (timestamps.length >= 30) return false;
    timestamps.push(now);
    return true;
  };
  sandboxFrames.set(channelId, {
    frame,
    surfaceId,
    capabilities,
    allowMsg: allowMsg ?? defaultRate,
  });
  if (!hasSelectCap(capabilities)) return;
  for (const sel of getAllSelections()) {
    if (frame.isConnected) {
      frame.contentWindow?.postMessage(
        {type: 'widget.selection', id: channelId, selection: sanitizeForSandbox(sel)},
        '*',
      );
    }
  }
}

/** Host frame context passed into `handleSandboxCallTool`. */
export interface SandboxCallToolContext {
  surfaceId: string;
  effectiveCaps: readonly string[];
  tainted: boolean;
  pluginName: string;
  widgetKind: string;
  allowedCmds: ReadonlySet<string>;
  runCmd?: (req: Record<string, unknown>) => Promise<unknown>;
  api: (path: string, opts?: {method?: string; body?: unknown}) => Promise<{ok?: boolean; data?: unknown}>;
  msg: Record<string, unknown>;
  replyAction: (reqId: string, body: Record<string, unknown>) => void;
}

/**
 * Execute a capability-gated `widget.call_tool` message on behalf of a `/widget_frame` iframe.
 * @param {!SandboxCallToolContext} c Host frame context and message payload.
 * @return {!Promise<void>} Resolves once `replyAction` has posted the response envelope.
 */
export async function handleSandboxCallTool(c: SandboxCallToolContext): Promise<void> {
  const toolName = String(c.msg.tool || '').trim();
  const reqId = typeof c.msg.reqId === 'string' ? c.msg.reqId : '';
  const door = c.msg.door === 'two-way' ? 'two-way' : 'one-way';
  const args =
    c.msg.args && typeof c.msg.args === 'object'
      ? (c.msg.args as Record<string, unknown>)
      : {};
  if (c.tainted) {
    c.replyAction(reqId, {
      ok: false,
      door,
      error: 'Tool call denied: tainted surface is read-only',
    });
    return;
  }
  if (!canSandboxCallTool(toolName, c.effectiveCaps, c.tainted)) {
    c.replyAction(reqId, {
      ok: false,
      door,
      error: 'Tool call denied: missing tools.call capability',
    });
    return;
  }
  if (door === 'one-way') {
    const cf =
      c.msg.confirm && typeof c.msg.confirm === 'object'
        ? (c.msg.confirm as Record<string, unknown>)
        : {};
    const guestNote =
      typeof cf.summary === 'string' && cf.summary.trim()
        ? ` — ${cf.summary.trim().slice(0, 160)}`
        : '';
    const confirmed = await (
      import('/sdk/components.js' as string) as Promise<{
        openConfirmGate: (cfg: Record<string, unknown>) => Promise<boolean>;
      }>
    )
      .then((m) =>
        m.openConfirmGate({
          title: `Confirm tool "${toolName}"`,
          summary: `Allow surface "${c.surfaceId}" to invoke "${toolName}"${guestNote}`,
          target: `${c.surfaceId} -> ${toolName}`,
          actionLabel: 'Allow',
          cancelLabel: 'Cancel',
          tone: cf.tone === 'bad' ? 'bad' : 'warn',
          capabilities: c.effectiveCaps,
        }),
      )
      .catch(() => false);
    if (!confirmed) {
      c.replyAction(reqId, {
        ok: false,
        door,
        cancelled: true,
        error: 'Tool call cancelled',
      });
      return;
    }
  }
  if (toolName.startsWith('tmux.') && c.allowedCmds.has(toolName.slice(5)) && c.runCmd) {
    const req: Record<string, unknown> = {cmd: toolName.slice(5)};
    if (typeof args.target === 'string') req.target = args.target;
    if (args.dir === 'horizontal' || args.dir === 'vertical') req.dir = args.dir;
    if (typeof args.layout === 'string') req.layout = args.layout;
    if (typeof args.ratio === 'number') req.ratio = args.ratio;
    if (typeof args.zoom === 'boolean') req.zoom = args.zoom;
    await c.runCmd(req);
    c.replyAction(reqId, {ok: true, door, data: {ok: true}});
    return;
  }
  const reqTgt =
    c.msg.target && typeof c.msg.target === 'object'
      ? (c.msg.target as {plugin: string; kind: string})
      : undefined;
  let parsed: {plugin: string; kind: string; action: string} | null = null;
  if (c.pluginName && c.widgetKind) {
    if (reqTgt && (reqTgt.plugin !== c.pluginName || reqTgt.kind !== c.widgetKind)) {
      parsed = null;
    } else if (toolName.includes('.') || toolName.includes('/')) {
      const candidate = parsePluginToolTarget(toolName, reqTgt);
      if (candidate && candidate.plugin === c.pluginName && candidate.kind === c.widgetKind && candidate.action) {
        parsed = candidate;
      }
    } else if (toolName && !toolName.includes('..')) {
      parsed = {plugin: c.pluginName, kind: c.widgetKind, action: toolName};
    }
  } else {
    parsed = parsePluginToolTarget(toolName, reqTgt);
  }
  if (!parsed) {
    c.replyAction(reqId, {
      ok: false,
      door,
      error: 'Tool target denied or unsupported for sandbox widget',
    });
    return;
  }
  const r = await c.api(
    `/api/plugins/widgets/${encodeURIComponent(parsed.plugin)}/${encodeURIComponent(parsed.kind)}/action`,
    {
      method: 'POST',
      body: {
        action: parsed.action,
        payload: {
          ...args,
          _surface_id: c.surfaceId,
          _caller: `widget:${c.surfaceId}`,
        },
      },
    },
  );
  const d = r?.data as {error?: string} | null | undefined;
  c.replyAction(reqId, {
    ok: Boolean(r && r.ok),
    door,
    data: r ? r.data : null,
    error: d?.error ? d.error : r && !r.ok ? 'Tool call failed' : undefined,
  });
}
